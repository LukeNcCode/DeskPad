use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{HMODULE, SYSTEMTIME};
use windows::Win32::System::Diagnostics::Debug::{EXCEPTION_POINTERS, SetUnhandledExceptionFilter};
use windows::Win32::System::LibraryLoader::{
    GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
    GetModuleFileNameW, GetModuleHandleExW,
};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::GetCurrentThreadId;

use crate::win32_util;

/// Maximum size of the active runtime log (`deskpad.log`) before rotating to `deskpad.1.log`.
/// Keeps total runtime log footprint strictly bounded at <= 4 MiB on disk.
const MAX_RUNTIME_LOG_BYTES: u64 = 2 * 1024 * 1024;
/// Maximum size of the dedicated crash/panic log (`crash.log`) before rotating to `crash.1.log`.
const MAX_CRASH_LOG_BYTES: u64 = 1024 * 1024;

static LOGGER: OnceLock<Mutex<RotatingFileLogger>> = OnceLock::new();
static SEH_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

struct RotatingFileLogger {
    path: PathBuf,
    backup_path: PathBuf,
    max_bytes: u64,
    file: Option<File>,
    cur_bytes: u64,
}

impl RotatingFileLogger {
    fn open(path: PathBuf, backup_path: PathBuf, max_bytes: u64) -> Self {
        let mut s = Self {
            path,
            backup_path,
            max_bytes: max_bytes.max(1024),
            file: None,
            cur_bytes: 0,
        };
        s.ensure_open();
        s
    }

    fn ensure_open(&mut self) -> bool {
        if self.file.is_some() {
            return true;
        }
        let Some(parent) = self.path.parent() else {
            return false;
        };
        if fs::create_dir_all(parent).is_err() {
            return false;
        }
        if win32_util::is_reparse_point(parent) || win32_util::is_reparse_point(&self.path) {
            return false;
        }
        let cur_len = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        if cur_len >= self.max_bytes {
            self.rotate_closed();
        }
        match OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            Ok(f) => {
                self.cur_bytes = f.metadata().map(|m| m.len()).unwrap_or(0);
                self.file = Some(f);
                true
            }
            Err(_) => false,
        }
    }

    fn rotate_closed(&mut self) {
        self.file = None;
        self.cur_bytes = 0;
        if win32_util::is_reparse_point(&self.backup_path) {
            return;
        }
        let _ = fs::remove_file(&self.backup_path);
        let _ = fs::rename(&self.path, &self.backup_path);
    }

    fn write_bytes(&mut self, bytes: &[u8], flush_now: bool) {
        if !self.ensure_open() {
            return;
        }
        if self.cur_bytes.saturating_add(bytes.len() as u64) > self.max_bytes && self.cur_bytes > 0
        {
            self.rotate_closed();
            if !self.ensure_open() {
                return;
            }
        }
        if let Some(ref mut f) = self.file {
            if f.write_all(bytes).is_ok() {
                self.cur_bytes = self.cur_bytes.saturating_add(bytes.len() as u64);
                if flush_now {
                    let _ = f.flush();
                }
            } else {
                // Reopen on transient handle error
                self.file = None;
            }
        }
    }

    fn flush(&mut self) {
        if let Some(ref mut f) = self.file {
            let _ = f.flush();
        }
    }
}

/// Directory storing DeskPad's local runtime & crash logs (`%LocalAppData%\DeskPad\Logs`).
pub fn logs_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("DeskPad").join("Logs")
}

pub fn main_log_path() -> PathBuf {
    logs_dir().join("deskpad.log")
}

pub fn crash_log_path() -> PathBuf {
    logs_dir().join("crash.log")
}

/// Returns total disk usage in bytes across DeskPad's log files (fast metadata-only sum).
pub fn total_logs_bytes() -> u64 {
    let dir = logs_dir();
    ["deskpad.log", "deskpad.1.log", "crash.log", "crash.1.log"]
        .iter()
        .filter_map(|name| fs::metadata(dir.join(name)).ok())
        .map(|m| m.len())
        .sum()
}

/// Initializes DeskPad's local rotating runtime logger and registers the Win32 SEH crash filter.
/// Safe to call once near process startup; unit tests that never call `init()` stay silent on disk.
pub fn init(mode_label: &str) {
    let dir = logs_dir();
    let _ = fs::create_dir_all(&dir);
    let _ = LOGGER.get_or_init(|| {
        Mutex::new(RotatingFileLogger::open(
            dir.join("deskpad.log"),
            dir.join("deskpad.1.log"),
            MAX_RUNTIME_LOG_BYTES,
        ))
    });
    install_seh_crash_handler();
    log_info(
        "app",
        &format!(
            "DeskPad v{} starting | pid={} | mode={}",
            crate::updater::CURRENT_VERSION,
            std::process::id(),
            mode_label
        ),
    );
}

pub fn flush() {
    if let Some(cell) = LOGGER.get() {
        if let Ok(mut g) = cell.lock() {
            g.flush();
        }
    }
}

pub fn log_info(tag: &str, msg: &str) {
    write_entry("INFO", tag, msg, false);
}

pub fn log_warn(tag: &str, msg: &str) {
    write_entry("WARN", tag, msg, true);
}

pub fn log_error(tag: &str, msg: &str) {
    write_entry("ERROR", tag, msg, true);
}

fn format_local_timestamp() -> String {
    let st: SYSTEMTIME = unsafe { GetLocalTime() };
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
        st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond, st.wMilliseconds
    )
}

fn sanitize_single_line(msg: &str) -> String {
    msg.chars()
        .map(|c| match c {
            '\r' | '\n' => ' ',
            c if c.is_control() && c != '\t' => ' ',
            other => other,
        })
        .collect()
}

fn format_log_line(ts: &str, level: &str, tag: &str, tid: u32, msg: &str) -> String {
    format!(
        "[{}] [{:<5}] [{}] [tid={}] {}\r\n",
        ts,
        level,
        tag,
        tid,
        sanitize_single_line(msg)
    )
}

fn write_entry(level: &str, tag: &str, msg: &str, flush_now: bool) {
    let Some(cell) = LOGGER.get() else {
        return;
    };
    let ts = format_local_timestamp();
    let tid = unsafe { GetCurrentThreadId() };
    let line = format_log_line(&ts, level, tag, tid, msg);
    if let Ok(mut g) = cell.lock() {
        g.write_bytes(line.as_bytes(), flush_now);
    }
}

fn append_crash_report(report: &str) {
    let main = crash_log_path();
    let backup = logs_dir().join("crash.1.log");
    let mut crash_log = RotatingFileLogger::open(main, backup, MAX_CRASH_LOG_BYTES);
    crash_log.write_bytes(report.as_bytes(), true);
}

/// Records a Rust panic with location, thread name, and full stack backtrace into both
/// `crash.log` and `deskpad.log` (never deadlocks even if the panic occurred inside the logger).
pub fn log_panic(info: &std::panic::PanicHookInfo<'_>) {
    let ts = format_local_timestamp();
    let pid = std::process::id();
    let tid = unsafe { GetCurrentThreadId() };
    let thread_name = std::thread::current()
        .name()
        .unwrap_or("unnamed")
        .to_string();

    let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = info.payload().downcast_ref::<String>() {
        s.clone()
    } else {
        "<non-string panic payload>".to_string()
    };

    let loc = info
        .location()
        .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
        .unwrap_or_else(|| "<unknown location>".to_string());

    let bt = std::backtrace::Backtrace::force_capture();
    let report = format!(
        "==================== PANIC ====================\r\n\
         Time    : {}\r\n\
         Version : DeskPad v{}\r\n\
         Process : pid={} tid={} thread={}\r\n\
         Location: {}\r\n\
         Message : {}\r\n\
         Backtrace:\r\n{}\r\n\
         ===============================================\r\n",
        ts,
        crate::updater::CURRENT_VERSION,
        pid,
        tid,
        thread_name,
        loc,
        payload,
        bt
    );

    append_crash_report(&report);

    if let Some(cell) = LOGGER.get() {
        if let Ok(mut g) = cell.try_lock() {
            let summary = format_log_line(
                &ts,
                "CRASH",
                "panic",
                tid,
                &format!("{} at {} (details in crash.log)", payload, loc),
            );
            g.write_bytes(summary.as_bytes(), true);
        }
    }
}

/// Installs a Win32 unhandled SEH exception filter to capture native GPU/FFI/Win32 faults
/// (e.g. `0xC0000005` access violation) into `crash.log` and restore the native taskbar before exit.
pub fn install_seh_crash_handler() {
    unsafe {
        let _ = SetUnhandledExceptionFilter(Some(unhandled_seh_filter));
    }
}

fn describe_fault_module(addr: *const core::ffi::c_void) -> String {
    if addr.is_null() {
        return "<null>".to_string();
    }
    unsafe {
        let mut hmod = HMODULE::default();
        let flags =
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT;
        if GetModuleHandleExW(flags, PCWSTR(addr as *const u16), &mut hmod).is_ok()
            && !hmod.is_invalid()
        {
            let mut buf = [0u16; 260];
            let len = GetModuleFileNameW(hmod, &mut buf) as usize;
            let name = if len > 0 {
                let full = String::from_utf16_lossy(&buf[..len.min(buf.len())]);
                Path::new(&full)
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or(&full)
                    .to_string()
            } else {
                "<unknown-module>".to_string()
            };
            let offset = (addr as usize).saturating_sub(hmod.0 as usize);
            format!("{}+0x{:X}", name, offset)
        } else {
            format!("0x{:016X}", addr as usize)
        }
    }
}

unsafe extern "system" fn unhandled_seh_filter(info: *const EXCEPTION_POINTERS) -> i32 {
    const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
    if SEH_IN_PROGRESS.swap(true, Ordering::AcqRel) {
        return EXCEPTION_CONTINUE_SEARCH;
    }

    let (code, addr): (u32, *const core::ffi::c_void) =
        if !info.is_null() && !(*info).ExceptionRecord.is_null() {
            let rec = &*(*info).ExceptionRecord;
            (
                rec.ExceptionCode.0 as u32,
                rec.ExceptionAddress as *const core::ffi::c_void,
            )
        } else {
            (0u32, std::ptr::null())
        };

    // Always restore native taskbar & desktop icons before terminating on a native crash
    let _ = std::panic::catch_unwind(|| {
        crate::taskbar_guard::restore_native_taskbar_from_saved_config();
        crate::desktop_icons::set_desktop_icons_visible(true);
    });

    let _ = std::panic::catch_unwind(|| {
        let ts = format_local_timestamp();
        let pid = std::process::id();
        let tid = GetCurrentThreadId();
        let module_loc = describe_fault_module(addr);
        let report = format!(
            "================ SEH EXCEPTION ================\r\n\
             Time    : {}\r\n\
             Version : DeskPad v{}\r\n\
             Process : pid={} tid={}\r\n\
             Code    : 0x{:08X}\r\n\
             Address : 0x{:016X} ({})\r\n\
             ===============================================\r\n",
            ts,
            crate::updater::CURRENT_VERSION,
            pid,
            tid,
            code,
            addr as usize,
            module_loc
        );
        append_crash_report(&report);
        if let Some(cell) = LOGGER.get() {
            if let Ok(mut g) = cell.try_lock() {
                let summary = format_log_line(
                    &ts,
                    "CRASH",
                    "seh",
                    tid,
                    &format!("exception 0x{:08X} at {} (details in crash.log)", code, module_loc),
                );
                g.write_bytes(summary.as_bytes(), true);
            }
        }
    });

    EXCEPTION_CONTINUE_SEARCH
}

/// Opens DeskPad's local log directory in File Explorer (selecting `deskpad.log` when present).
pub fn open_logs_folder() {
    let dir = logs_dir();
    let _ = fs::create_dir_all(&dir);
    flush();
    let main_log = main_log_path();
    if main_log.exists() {
        crate::system_status::reveal_in_explorer(&main_log);
    } else {
        crate::shortcuts::launch_shortcut(&dir, false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotating_logger_bounds_size_and_sanitizes_control_chars() {
        let dir = std::env::temp_dir().join(format!(
            "deskpad_logger_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let main = dir.join("deskpad.log");
        let backup = dir.join("deskpad.1.log");
        let mut lg = RotatingFileLogger::open(main.clone(), backup.clone(), 1024);

        // Sanitizer collapses newlines/control characters to single-line safe log entries
        let line = format_log_line(
            "2026-12-28 15:30:00.123",
            "WARN",
            "test",
            42,
            "first line\r\n[FAKE] injected\x07",
        );
        assert!(line.ends_with("\r\n"));
        assert_eq!(line.matches('\n').count(), 1);
        assert!(!line.contains('\x07'));

        // Writing > 1024 bytes triggers automatic rotation into deskpad.1.log
        let chunk = format!("{}\r\n", "A".repeat(250));
        for _ in 0..8 {
            lg.write_bytes(chunk.as_bytes(), true);
        }
        drop(lg);

        assert!(main.exists(), "active log must exist");
        assert!(backup.exists(), "rotated backup log must exist");
        let main_len = fs::metadata(&main).unwrap().len();
        let bak_len = fs::metadata(&backup).unwrap().len();
        assert!(main_len <= 1024, "active log should stay within max_bytes ({})", main_len);
        assert!(bak_len <= 1024, "backup log should stay within max_bytes ({})", bak_len);

        let _ = fs::remove_dir_all(&dir);
    }
}
