use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::PCWSTR;
use windows::Win32::Foundation::{CloseHandle, SYSTEMTIME};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_APPEND_DATA, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_ALWAYS, WriteFile,
};
use windows::Win32::System::Diagnostics::Debug::{EXCEPTION_POINTERS, SetUnhandledExceptionFilter};
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};

use crate::core::win32_util;

/// Maximum size of the active runtime log (`deskpad.log`) before rotating to `deskpad.1.log`.
/// Keeps total runtime log footprint strictly bounded at <= 4 MiB on disk.
const MAX_RUNTIME_LOG_BYTES: u64 = 2 * 1024 * 1024;
/// Maximum size of the dedicated crash/panic log (`crash.log`) before rotating to `crash.1.log`.
const MAX_CRASH_LOG_BYTES: u64 = 1024 * 1024;
/// Cooldown after a failed rename (e.g., log open in editor/AV) to prevent per-line rotation thrash.
const ROTATE_FAILURE_COOLDOWN: Duration = Duration::from_secs(30);

static LOGGER: OnceLock<Mutex<RotatingFileLogger>> = OnceLock::new();
static CRASH_LOGGER: OnceLock<Mutex<RotatingFileLogger>> = OnceLock::new();
/// Pre-computed UTF-16 crash log path for zero-allocation SEH writes.
static SEH_CRASH_PATH_W: OnceLock<Vec<u16>> = OnceLock::new();
static SEH_RESTORE_ARMED: AtomicBool = AtomicBool::new(false);
static SEH_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

struct RotatingFileLogger {
    path: PathBuf,
    backup_path: PathBuf,
    max_bytes: u64,
    file: Option<File>,
    cur_bytes: u64,
    rotate_blocked_until: Option<Instant>,
}

impl RotatingFileLogger {
    fn open(path: PathBuf, backup_path: PathBuf, max_bytes: u64) -> Self {
        let mut s = Self {
            path,
            backup_path,
            max_bytes: max_bytes.max(1024),
            file: None,
            cur_bytes: 0,
            rotate_blocked_until: None,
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
        if win32_util::safe_create_dir_all(parent).is_err() {
            return false;
        }
        if win32_util::has_reparse_point_in_ancestors(&self.path) {
            return false;
        }
        let cur_len = fs::metadata(&self.path).map(|m| m.len()).unwrap_or(0);
        if cur_len >= self.max_bytes && self.can_attempt_rotate() {
            self.rotate_closed();
        }
        use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
        const FILE_FLAG_OPEN_REPARSE_POINT_RAW: u32 = 0x0020_0000;
        const FILE_ATTRIBUTE_REPARSE_POINT_RAW: u32 = 0x0400;
        match OpenOptions::new()
            .create(true)
            .append(true)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT_RAW)
            .open(&self.path)
        {
            Ok(f) => {
                if let Ok(meta) = f.metadata() {
                    if (meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT_RAW) != 0 {
                        return false;
                    }
                    self.cur_bytes = meta.len();
                } else {
                    self.cur_bytes = 0;
                }
                self.file = Some(f);
                true
            }
            Err(_) => false,
        }
    }

    fn can_attempt_rotate(&self) -> bool {
        self.rotate_blocked_until
            .map(|until| Instant::now() >= until)
            .unwrap_or(true)
    }

    fn rotate_closed(&mut self) {
        self.file = None;
        self.cur_bytes = 0;
        if win32_util::has_reparse_point_in_ancestors(&self.backup_path)
            || win32_util::has_reparse_point_in_ancestors(&self.path)
        {
            self.rotate_blocked_until = Some(Instant::now() + ROTATE_FAILURE_COOLDOWN);
            return;
        }
        let _ = fs::remove_file(&self.backup_path);
        if fs::rename(&self.path, &self.backup_path).is_err() {
            self.rotate_blocked_until = Some(Instant::now() + ROTATE_FAILURE_COOLDOWN);
        } else {
            self.rotate_blocked_until = None;
        }
    }

    fn write_bytes(&mut self, bytes: &[u8], flush_now: bool) {
        if !self.ensure_open() {
            return;
        }
        if self.cur_bytes.saturating_add(bytes.len() as u64) > self.max_bytes
            && self.cur_bytes > 0
            && self.can_attempt_rotate()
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

/// Arms lock-free taskbar/desktop restoration inside the SEH filter (only called by the primary
/// daemon instance after acquiring `SingleInstanceGuard`).
pub fn arm_crash_taskbar_restore() {
    SEH_RESTORE_ARMED.store(true, Ordering::Release);
}

/// Initializes DeskPad's local rotating runtime logger and registers the Win32 SEH crash filter.
/// Safe to call once near process startup; unit tests that never call `init()` stay silent on disk.
pub fn init(mode_label: &str) {
    let dir = logs_dir();
    let _ = win32_util::safe_create_dir_all(&dir);
    let _ = SEH_CRASH_PATH_W.get_or_init(|| win32_util::path_to_wide(&dir.join("crash.log")));
    let _ = LOGGER.get_or_init(|| {
        Mutex::new(RotatingFileLogger::open(
            dir.join("deskpad.log"),
            dir.join("deskpad.1.log"),
            MAX_RUNTIME_LOG_BYTES,
        ))
    });
    let _ = CRASH_LOGGER.get_or_init(|| {
        Mutex::new(RotatingFileLogger::open(
            dir.join("crash.log"),
            dir.join("crash.1.log"),
            MAX_CRASH_LOG_BYTES,
        ))
    });
    install_seh_crash_handler();
    log_info(
        "app",
        &format!(
            "DeskPad v{} starting | pid={} | mode={}",
            crate::features::updater::CURRENT_VERSION,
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
    let cell = CRASH_LOGGER.get_or_init(|| {
        Mutex::new(RotatingFileLogger::open(
            crash_log_path(),
            logs_dir().join("crash.1.log"),
            MAX_CRASH_LOG_BYTES,
        ))
    });
    if let Ok(mut g) = cell.try_lock() {
        g.write_bytes(report.as_bytes(), true);
    }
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
        crate::features::updater::CURRENT_VERSION,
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

/// Stack-only ASCII formatter used inside `unhandled_seh_filter` (zero heap allocations, zero locks!).
struct StackBuf<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> StackBuf<N> {
    const fn new() -> Self {
        Self {
            buf: [0u8; N],
            len: 0,
        }
    }

    fn push_str(&mut self, s: &str) {
        let bytes = s.as_bytes();
        let take = bytes.len().min(N.saturating_sub(self.len));
        self.buf[self.len..self.len + take].copy_from_slice(&bytes[..take]);
        self.len += take;
    }

    fn push_u32_dec(&mut self, mut v: u32) {
        let mut tmp = [0u8; 10];
        let mut n = 0;
        if v == 0 {
            self.push_str("0");
            return;
        }
        while v > 0 {
            tmp[n] = b'0' + (v % 10) as u8;
            v /= 10;
            n += 1;
        }
        while n > 0 {
            n -= 1;
            if self.len < N {
                self.buf[self.len] = tmp[n];
                self.len += 1;
            }
        }
    }

    fn push_u32_2(&mut self, v: u16) {
        if self.len + 2 <= N {
            self.buf[self.len] = b'0' + ((v / 10) % 10) as u8;
            self.buf[self.len + 1] = b'0' + (v % 10) as u8;
            self.len += 2;
        }
    }

    fn push_u32_4(&mut self, v: u16) {
        if self.len + 4 <= N {
            self.buf[self.len] = b'0' + ((v / 1000) % 10) as u8;
            self.buf[self.len + 1] = b'0' + ((v / 100) % 10) as u8;
            self.buf[self.len + 2] = b'0' + ((v / 10) % 10) as u8;
            self.buf[self.len + 3] = b'0' + (v % 10) as u8;
            self.len += 4;
        }
    }

    fn push_hex(&mut self, val: u64, digits: usize) {
        const HEX: &[u8; 16] = b"0123456789ABCDEF";
        self.push_str("0x");
        for i in (0..digits).rev() {
            if self.len < N {
                self.buf[self.len] = HEX[((val >> (i * 4)) & 0xF) as usize];
                self.len += 1;
            }
        }
    }

    fn as_slice(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

/// Zero-allocation, lock-free Win32 SEH filter: never touches heap allocators, `DockConfig::load()`,
/// `GetModuleHandleExW` (Loader Lock), or logger mutexes — safe even under heap corruption or
/// `STATUS_STACK_OVERFLOW` (`0xC00000FD`).
unsafe extern "system" fn unhandled_seh_filter(info: *const EXCEPTION_POINTERS) -> i32 {
    const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
    const STATUS_STACK_OVERFLOW: u32 = 0xC000_00FD;

    if SEH_IN_PROGRESS.swap(true, Ordering::AcqRel) {
        return EXCEPTION_CONTINUE_SEARCH;
    }

    let (code, addr): (u32, usize) =
        if !info.is_null() && !(*info).ExceptionRecord.is_null() {
            let rec = &*(*info).ExceptionRecord;
            (rec.ExceptionCode.0 as u32, rec.ExceptionAddress as usize)
        } else {
            (0u32, 0usize)
        };

    // Write minimal stack-formatted record via raw Win32 CreateFileW/WriteFile (zero heap/locks!)
    if let Some(path_w) = SEH_CRASH_PATH_W.get() {
        let st: SYSTEMTIME = GetLocalTime();
        let pid = GetCurrentProcessId();
        let tid = GetCurrentThreadId();
        let mut out = StackBuf::<384>::new();
        out.push_str("================ SEH EXCEPTION ================\r\nTime    : ");
        out.push_u32_4(st.wYear);
        out.push_str("-");
        out.push_u32_2(st.wMonth);
        out.push_str("-");
        out.push_u32_2(st.wDay);
        out.push_str(" ");
        out.push_u32_2(st.wHour);
        out.push_str(":");
        out.push_u32_2(st.wMinute);
        out.push_str(":");
        out.push_u32_2(st.wSecond);
        out.push_str("\r\nVersion : DeskPad v");
        out.push_str(crate::features::updater::CURRENT_VERSION);
        out.push_str("\r\nProcess : pid=");
        out.push_u32_dec(pid);
        out.push_str(" tid=");
        out.push_u32_dec(tid);
        out.push_str("\r\nCode    : ");
        out.push_hex(code as u64, 8);
        out.push_str("\r\nAddress : ");
        out.push_hex(addr as u64, 16);
        out.push_str("\r\n===============================================\r\n");

        if let Ok(h) = CreateFileW(
            PCWSTR(path_w.as_ptr()),
            FILE_APPEND_DATA.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_ALWAYS,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        ) {
            if !h.is_invalid() {
                let mut written: u32 = 0;
                let _ = WriteFile(h, Some(out.as_slice()), Some(&mut written), None);
                let _ = CloseHandle(h);
            }
        }
    }

    // Lock-free taskbar & desktop-icon restoration (skipped on stack overflow to stay within guard page)
    if code != STATUS_STACK_OVERFLOW && SEH_RESTORE_ARMED.load(Ordering::Acquire) {
        crate::platform::taskbar_guard::restore_native_taskbar_lock_free();
        crate::platform::desktop_icons::set_desktop_icons_visible(true);
    }

    EXCEPTION_CONTINUE_SEARCH
}

/// Opens DeskPad's local log directory in File Explorer (selecting `deskpad.log` when present).
pub fn open_logs_folder() {
    let dir = logs_dir();
    if win32_util::safe_create_dir_all(&dir).is_err() {
        return;
    }
    flush();
    let main_log = main_log_path();
    if main_log.exists() {
        crate::platform::system_status::reveal_in_explorer(&main_log);
    } else {
        crate::platform::shortcuts::launch_shortcut(&dir, false);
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
