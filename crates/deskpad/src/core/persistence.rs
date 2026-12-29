use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde::Serialize;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, GetLastError,
};
use windows::Win32::Storage::FileSystem::{
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};

use crate::core::win32_util;

static TMP_SEQ: AtomicU64 = AtomicU64::new(1);

/// Result of loading a JSON configuration or state file from disk.
#[derive(Debug)]
pub enum LoadOutcome<T> {
    Loaded(T),
    NotFound,
    /// File existed on disk but failed to deserialize; original file was backed up when possible.
    Corrupt {
        #[allow(dead_code)]
        backup_path: Option<PathBuf>,
    },
    /// Transient or permission I/O error; callers must NOT overwrite the existing file!
    IoError,
}

fn is_transient_sharing_err(err: &io::Error) -> bool {
    if err.kind() == ErrorKind::PermissionDenied {
        return true;
    }
    matches!(err.raw_os_error(), Some(5 | 32 | 33))
}

const MAX_JSON_FILE_BYTES: u64 = 16 * 1024 * 1024;

fn read_string_with_retry(path: &Path) -> io::Result<String> {
    if win32_util::has_reparse_point_in_ancestors(path) {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "refusing to read JSON through a reparse point",
        ));
    }
    let delays = [15u64, 30, 60, 100];
    let mut last_err = None;
    for attempt in 0..=delays.len() {
        match fs::metadata(path) {
            Ok(meta) if meta.len() > MAX_JSON_FILE_BYTES => {
                return Err(io::Error::new(
                    ErrorKind::InvalidData,
                    "JSON file exceeds 16 MiB safety limit",
                ));
            }
            Err(e) if e.kind() == ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        match fs::read_to_string(path) {
            Ok(s) => return Ok(s),
            Err(e) if e.kind() == ErrorKind::NotFound => return Err(e),
            Err(e) if is_transient_sharing_err(&e) && attempt < delays.len() => {
                last_err = Some(e);
                thread::sleep(Duration::from_millis(delays[attempt]));
            }
            Err(e) => return Err(e),
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::new(ErrorKind::Other, "read retry exhausted")))
}

fn backup_corrupt_file(path: &Path) -> Option<PathBuf> {
    if win32_util::has_reparse_point_in_ancestors(path) {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    if bytes.len() as u64 > MAX_JSON_FILE_BYTES {
        return None;
    }
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let fname = path.file_name()?.to_string_lossy();
    let backup = path.with_file_name(format!("{}.corrupt.{}.{}.bak", fname, ts, seq));
    if win32_util::is_reparse_point(&backup) {
        return None;
    }
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&backup)
        .ok()?;
    f.write_all(&bytes).ok()?;
    let _ = f.sync_all();
    Some(backup)
}

/// Loads and deserializes a JSON file without silently conflating missing files, transient sharing
/// locks, and corrupted JSON. On corruption, preserves a `.corrupt.<ts>.bak` backup copy first.
pub fn load_json_with_backup<T: DeserializeOwned>(path: &Path) -> LoadOutcome<T> {
    match read_string_with_retry(path) {
        Ok(text) => match serde_json::from_str::<T>(&text) {
            Ok(val) => LoadOutcome::Loaded(val),
            Err(err) => {
                let backup_path = backup_corrupt_file(path);
                let fname = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("unknown");
                crate::core::logger::log_warn(
                    "config",
                    &format!(
                        "corrupt JSON in {} (err={}), backed_up={}",
                        fname,
                        err,
                        backup_path.is_some()
                    ),
                );
                LoadOutcome::Corrupt { backup_path }
            }
        },
        Err(e) if e.kind() == ErrorKind::NotFound => LoadOutcome::NotFound,
        Err(e) => {
            let fname = path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or("unknown");
            crate::core::logger::log_warn("config", &format!("failed to read {}: {}", fname, e));
            LoadOutcome::IoError
        }
    }
}

/// Durably and atomically writes `bytes` to `path`:
/// 1. Writes a unique `<name>.<pid>.<seq>.tmp` sibling file,
/// 2. Flushes data to disk via `File::sync_all()` (`FlushFileBuffers`),
/// 3. Replaces `path` via `MoveFileExW(MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH)`
///    with brief retries on transient AV/indexer sharing locks,
/// 4. Never truncates `path` in-place on failure.
pub fn atomic_write_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            win32_util::safe_create_dir_all(parent)?;
        }
    }
    if win32_util::has_reparse_point_in_ancestors(path) {
        return Err(io::Error::new(
            ErrorKind::PermissionDenied,
            "refusing to overwrite reparse-point file or ancestor",
        ));
    }

    let pid = std::process::id();
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let fname = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "data".to_string());
    let tmp_path = path.with_file_name(format!("{}.{}.{}.tmp", fname, pid, seq));

    let write_res = (|| -> io::Result<()> {
        let mut f = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }

    let tmp_w = win32_util::path_to_wide(&tmp_path);
    let dst_w = win32_util::path_to_wide(path);
    let delays = [15u64, 30, 50, 80, 120];

    for attempt in 0..=delays.len() {
        let ok = unsafe {
            MoveFileExW(
                PCWSTR(tmp_w.as_ptr()),
                PCWSTR(dst_w.as_ptr()),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
            .is_ok()
        };
        if ok {
            return Ok(());
        }
        let code = unsafe { GetLastError() };
        let retryable = code == ERROR_ACCESS_DENIED
            || code == ERROR_SHARING_VIOLATION
            || code == ERROR_LOCK_VIOLATION;
        if retryable && attempt < delays.len() {
            thread::sleep(Duration::from_millis(delays[attempt]));
            continue;
        }
        let _ = fs::remove_file(&tmp_path);
        return Err(io::Error::from_raw_os_error(code.0 as i32));
    }

    let _ = fs::remove_file(&tmp_path);
    Err(io::Error::new(ErrorKind::Other, "atomic replace failed"))
}

pub fn atomic_write_json<T: Serialize>(path: &Path, value: &T, pretty: bool) -> io::Result<()> {
    let json = if pretty {
        serde_json::to_string_pretty(value)
    } else {
        serde_json::to_string(value)
    }
    .map_err(|e| io::Error::new(ErrorKind::InvalidData, e))?;
    atomic_write_bytes(path, json.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::{Deserialize, Serialize};

    #[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
    struct SampleCfg {
        name: String,
        count: u32,
    }

    #[test]
    fn atomic_write_and_load_roundtrip_and_corrupt_backup() {
        let dir = std::env::temp_dir().join(format!(
            "deskpad_persistence_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("cfg.json");

        assert!(matches!(
            load_json_with_backup::<SampleCfg>(&path),
            LoadOutcome::NotFound
        ));

        let orig = SampleCfg {
            name: "DeskPad".to_string(),
            count: 42,
        };
        atomic_write_json(&path, &orig, true).unwrap();
        match load_json_with_backup::<SampleCfg>(&path) {
            LoadOutcome::Loaded(v) => assert_eq!(v, orig),
            other => panic!("expected Loaded, got {:?}", other),
        }

        // Corrupt the JSON and verify backup is created and original is preserved!
        fs::write(&path, "{truncated").unwrap();
        match load_json_with_backup::<SampleCfg>(&path) {
            LoadOutcome::Corrupt { backup_path } => {
                let bak = backup_path.expect("corrupt backup should be created");
                assert!(bak.exists());
                assert_eq!(fs::read_to_string(&bak).unwrap(), "{truncated");
            }
            other => panic!("expected Corrupt, got {:?}", other),
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
