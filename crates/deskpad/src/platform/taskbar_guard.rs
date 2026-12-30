use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{BOOL, CloseHandle, FILETIME, HWND, LPARAM};
use windows::Win32::System::SystemInformation::GetSystemTimeAsFileTime;
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::{
    ABM_GETSTATE, ABM_SETSTATE, ABS_AUTOHIDE, APPBARDATA, SHAppBarMessage,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId, IsWindowVisible,
    SW_HIDE, SW_SHOW, SetForegroundWindow, EVENT_OBJECT_SHOW, EVENT_SYSTEM_FOREGROUND,
    WINEVENT_OUTOFCONTEXT, WINEVENT_SKIPOWNPROCESS,
};

use crate::platform::desktop_icons;
use crate::features::dock::config::DockConfig;

static SUPPRESS_ACTIVE: AtomicBool = AtomicBool::new(false);
static TRAY_PEEK_ACTIVE: AtomicBool = AtomicBool::new(false);
/// Lock-free cache of `DockConfig::original_taskbar_autohide` for zero-alloc / zero-lock
/// emergency restoration inside panic hooks and Win32 SEH crash filters:
/// `0 = unknown/none`, `1 = Some(false)`, `2 = Some(true)`.
static CACHED_ORIG_AUTOHIDE: AtomicU8 = AtomicU8::new(0);

pub fn cache_original_taskbar_autohide(orig: Option<bool>) {
    let encoded = match orig {
        None => 0,
        Some(false) => 1,
        Some(true) => 2,
    };
    CACHED_ORIG_AUTOHIDE.store(encoded, Ordering::Release);
}

pub struct TaskbarGuard {
    hook_show: HWINEVENTHOOK,
    hook_fg: HWINEVENTHOOK,
    tray_peek_since: Option<Instant>,
    active: bool,
}

impl TaskbarGuard {
    pub fn new() -> Self {
        Self {
            hook_show: HWINEVENTHOOK::default(),
            hook_fg: HWINEVENTHOOK::default(),
            tray_peek_since: None,
            active: false,
        }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn is_tray_peeking(&self) -> bool {
        TRAY_PEEK_ACTIVE.load(Ordering::SeqCst)
    }

    /// Cleanly suppresses Windows 11 built-in Taskbar without touching `SPI_SETWORKAREA`:
    /// 1. Saves original taskbar autohide preference (once).
    /// 2. Switches native taskbar to `ABS_AUTOHIDE` so Windows itself expands WorkArea cleanly.
    /// 3. Hides `Shell_TrayWnd` + secondary taskbars & hooks `EVENT_OBJECT_SHOW` to keep it hidden.
    pub fn enable(&mut self, cfg: &mut DockConfig) {
        if self.active {
            hide_all_native_taskbars();
            return;
        }

        if cfg.original_taskbar_autohide.is_none() {
            cfg.original_taskbar_autohide = Some(get_native_taskbar_autohide());
            cfg.save();
        }
        cache_original_taskbar_autohide(cfg.original_taskbar_autohide);

        set_native_taskbar_autohide(true);
        SUPPRESS_ACTIVE.store(true, Ordering::SeqCst);
        TRAY_PEEK_ACTIVE.store(false, Ordering::SeqCst);
        hide_all_native_taskbars();

        unsafe {
            self.hook_show = SetWinEventHook(
                EVENT_OBJECT_SHOW,
                EVENT_OBJECT_SHOW,
                None,
                Some(taskbar_win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
            self.hook_fg = SetWinEventHook(
                EVENT_SYSTEM_FOREGROUND,
                EVENT_SYSTEM_FOREGROUND,
                None,
                Some(taskbar_win_event_proc),
                0,
                0,
                WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
            );
        }
        self.active = true;
    }

    /// Temporarily reveals the REAL native Windows 11 taskbar/system tray so the user can click
    /// Admin-elevated tray icons (e.g. EcoPaste) with ZERO Explorer DLL injection!
    #[allow(dead_code)]
    pub fn peek_native_tray(&mut self) {
        if !self.active {
            return;
        }
        TRAY_PEEK_ACTIVE.store(true, Ordering::SeqCst);
        self.tray_peek_since = Some(Instant::now());
        // Temporarily turn off ABS_AUTOHIDE so the native taskbar rises visibly instead of hiding offscreen!
        set_native_taskbar_autohide(false);
        show_all_native_taskbars();
        if let Some(tray) = find_primary_explorer_taskbar() {
            unsafe {
                let _ = SetForegroundWindow(tray);
            }
        }
    }

    /// Polled gently while `tray_peek_active` so as soon as user clicks away from the native tray,
    /// suppression smoothly re-engages.
    pub fn tick_tray_peek(&mut self) {
        if !self.active || !TRAY_PEEK_ACTIVE.load(Ordering::SeqCst) {
            return;
        }
        let Some(since) = self.tray_peek_since else {
            return;
        };
        if since.elapsed() < Duration::from_millis(800) {
            return;
        }
        let fg = unsafe { GetForegroundWindow() };
        if !is_native_taskbar_or_tray_popup(fg) {
            TRAY_PEEK_ACTIVE.store(false, Ordering::SeqCst);
            self.tray_peek_since = None;
            set_native_taskbar_autohide(true);
            hide_all_native_taskbars();
        }
    }

    /// Re-applies suppression cleanly after `explorer.exe` restarts (`TaskbarCreated`).
    pub fn on_explorer_restarted(&mut self) {
        if self.active && !TRAY_PEEK_ACTIVE.load(Ordering::SeqCst) {
            set_native_taskbar_autohide(true);
            hide_all_native_taskbars();
        }
    }

    /// Guaranteed clean restoration of the native Windows 11 Taskbar & user's original autohide preference.
    pub fn restore(&mut self, cfg: &mut DockConfig) {
        SUPPRESS_ACTIVE.store(false, Ordering::SeqCst);
        TRAY_PEEK_ACTIVE.store(false, Ordering::SeqCst);
        self.tray_peek_since = None;

        unsafe {
            if !self.hook_show.is_invalid() {
                let _ = UnhookWinEvent(self.hook_show);
                self.hook_show = HWINEVENTHOOK::default();
            }
            if !self.hook_fg.is_invalid() {
                let _ = UnhookWinEvent(self.hook_fg);
                self.hook_fg = HWINEVENTHOOK::default();
            }
        }

        show_all_native_taskbars();
        if let Some(orig_autohide) = cfg.original_taskbar_autohide.take() {
            set_native_taskbar_autohide(orig_autohide);
            cfg.save();
        }
        cache_original_taskbar_autohide(None);
        self.active = false;
    }
}

impl Drop for TaskbarGuard {
    fn drop(&mut self) {
        if self.active {
            let mut cfg = DockConfig::load();
            self.restore(&mut cfg);
        }
    }
}

/// Zero-allocation, lock-free emergency taskbar restoration safe to invoke from Rust panic hooks
/// and Win32 SEH `SetUnhandledExceptionFilter` (never touches `DockConfig::load()`, `serde_json`,
/// heap allocators, or logger mutexes!).
pub fn restore_native_taskbar_lock_free() {
    SUPPRESS_ACTIVE.store(false, Ordering::SeqCst);
    TRAY_PEEK_ACTIVE.store(false, Ordering::SeqCst);
    show_all_native_taskbars();
    match CACHED_ORIG_AUTOHIDE.swap(0, Ordering::AcqRel) {
        1 => set_native_taskbar_autohide(false),
        2 => set_native_taskbar_autohide(true),
        _ => {}
    }
}

/// Static emergency/uninstall restore callable even without an active `TaskbarGuard`.
pub fn restore_native_taskbar_from_saved_config() {
    SUPPRESS_ACTIVE.store(false, Ordering::SeqCst);
    TRAY_PEEK_ACTIVE.store(false, Ordering::SeqCst);
    show_all_native_taskbars();
    let mut cfg = DockConfig::load();
    if let Some(orig) = cfg.original_taskbar_autohide.take() {
        set_native_taskbar_autohide(orig);
        cfg.save();
    }
    cache_original_taskbar_autohide(None);
}

/// Waits passively (0% CPU / 0% GPU / 0 COM / 0 SendMessage) during Windows logon until
/// Explorer has ACTUALLY finished initializing the Desktop (`Shell_TrayWnd` + visible
/// `SHELLDLL_DefView` + `explorer.exe` alive >= 2.2s) so DeskPad NEVER stalls the Welcome screen.
/// Returns in 0ms immediately whenever Explorer has already been running!
pub fn wait_for_explorer_shell(timeout: Duration) {
    let start = Instant::now();
    while start.elapsed() < timeout {
        if let Some(tray) = find_primary_explorer_taskbar() {
            let defview_ready = desktop_icons::find_desktop_defview()
                .map(|(dv, _)| unsafe { IsWindowVisible(dv).as_bool() })
                .unwrap_or(false);
            let explorer_settled = explorer_process_age_ms(tray)
                .map(|ms| ms >= 2200)
                .unwrap_or(true);
            if defview_ready && explorer_settled {
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(120));
    }
}

fn explorer_process_age_ms(hwnd: HWND) -> Option<u64> {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let hproc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let ok = GetProcessTimes(hproc, &mut creation, &mut exit, &mut kernel, &mut user).is_ok();
        let _ = CloseHandle(hproc);
        if !ok {
            return None;
        }
        let now = GetSystemTimeAsFileTime();
        let c_u64 = ((creation.dwHighDateTime as u64) << 32) | (creation.dwLowDateTime as u64);
        let n_u64 = ((now.dwHighDateTime as u64) << 32) | (now.dwLowDateTime as u64);
        Some(n_u64.saturating_sub(c_u64) / 10_000)
    }
}

unsafe extern "system" fn taskbar_win_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if !SUPPRESS_ACTIVE.load(Ordering::Relaxed) || hwnd.is_invalid() {
        return;
    }
    if event == EVENT_OBJECT_SHOW && id_object == 0 {
        if !TRAY_PEEK_ACTIVE.load(Ordering::Relaxed) && is_native_taskbar_hwnd(hwnd) {
            let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(hwnd, SW_HIDE);
        }
    } else if event == EVENT_SYSTEM_FOREGROUND && TRAY_PEEK_ACTIVE.load(Ordering::Relaxed) {
        if !is_native_taskbar_or_tray_popup(hwnd) {
            TRAY_PEEK_ACTIVE.store(false, Ordering::SeqCst);
            hide_all_native_taskbars();
            // Dispatch SHAppBarMessage off the WinEvent callback so it never synchronously
            // re-enters TrayProxy or stalls the UI thread while Explorer is busy!
            std::thread::spawn(|| {
                set_native_taskbar_autohide(true);
            });
        }
    }
}

fn get_native_taskbar_autohide() -> bool {
    unsafe {
        let mut abd = APPBARDATA {
            cbSize: std::mem::size_of::<APPBARDATA>() as u32,
            hWnd: find_primary_explorer_taskbar().unwrap_or_default(),
            ..Default::default()
        };
        let state = SHAppBarMessage(ABM_GETSTATE, &mut abd);
        (state & ABS_AUTOHIDE as usize) != 0
    }
}

fn set_native_taskbar_autohide(enable: bool) {
    unsafe {
        // CRITICAL: Always target Explorer's real Shell_TrayWnd — NEVER DeskPad's own TrayProxy!
        let tray = find_primary_explorer_taskbar().unwrap_or_default();
        let mut abd = APPBARDATA {
            cbSize: std::mem::size_of::<APPBARDATA>() as u32,
            hWnd: tray,
            lParam: LPARAM(if enable { ABS_AUTOHIDE as isize } else { 0 }),
            ..Default::default()
        };
        SHAppBarMessage(ABM_SETSTATE, &mut abd);
    }
}

const SHELL_TRAY_WND_UTF16: &[u16] = &[
    b'S' as u16, b'h' as u16, b'e' as u16, b'l' as u16, b'l' as u16, b'_' as u16, b'T' as u16,
    b'r' as u16, b'a' as u16, b'y' as u16, b'W' as u16, b'n' as u16, b'd' as u16,
];
const SHELL_SECONDARY_TRAY_WND_UTF16: &[u16] = &[
    b'S' as u16, b'h' as u16, b'e' as u16, b'l' as u16, b'l' as u16, b'_' as u16, b'S' as u16,
    b'e' as u16, b'c' as u16, b'o' as u16, b'n' as u16, b'd' as u16, b'a' as u16, b'r' as u16,
    b'y' as u16, b'T' as u16, b'r' as u16, b'a' as u16, b'y' as u16, b'W' as u16, b'n' as u16,
    b'd' as u16,
];

fn hwnd_class_equals_utf16(hwnd: HWND, expected: &[u16]) -> bool {
    if hwnd.is_invalid() {
        return false;
    }
    let mut buf = [0u16; 96];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    len == expected.len() && &buf[..len] == expected
}

/// Zero-allocation, lock-free primary Explorer `Shell_TrayWnd` lookup safe inside SEH crash filters.
fn find_primary_explorer_taskbar() -> Option<HWND> {
    struct SearchCtx {
        own_pid: u32,
        found: HWND,
    }
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut SearchCtx);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != 0 && pid != ctx.own_pid && hwnd_class_equals_utf16(hwnd, SHELL_TRAY_WND_UTF16) {
            ctx.found = hwnd;
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut ctx = SearchCtx {
        own_pid: unsafe { GetCurrentProcessId() },
        found: HWND::default(),
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_proc),
            LPARAM(&mut ctx as *mut SearchCtx as isize),
        );
    }
    if ctx.found.is_invalid() {
        None
    } else {
        Some(ctx.found)
    }
}

fn set_all_native_taskbars_visibility_lock_free(cmd: windows::Win32::UI::WindowsAndMessaging::SHOW_WINDOW_CMD) {
    struct ShowCtx {
        own_pid: u32,
        cmd: windows::Win32::UI::WindowsAndMessaging::SHOW_WINDOW_CMD,
    }
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &*(lparam.0 as *const ShowCtx);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid != 0
            && pid != ctx.own_pid
            && (hwnd_class_equals_utf16(hwnd, SHELL_TRAY_WND_UTF16)
                || hwnd_class_equals_utf16(hwnd, SHELL_SECONDARY_TRAY_WND_UTF16))
        {
            let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindowAsync(hwnd, ctx.cmd);
        }
        BOOL(1)
    }
    let ctx = ShowCtx {
        own_pid: unsafe { GetCurrentProcessId() },
        cmd,
    };
    unsafe {
        let _ = EnumWindows(
            Some(enum_proc),
            LPARAM(&ctx as *const ShowCtx as isize),
        );
    }
}

fn hide_all_native_taskbars() {
    set_all_native_taskbars_visibility_lock_free(SW_HIDE);
}

fn show_all_native_taskbars() {
    set_all_native_taskbars_visibility_lock_free(SW_SHOW);
}

fn window_class_name(hwnd: HWND) -> String {
    if hwnd.is_invalid() {
        return String::new();
    }
    let mut buf = [0u16; 96];
    let len = unsafe { GetClassNameW(hwnd, &mut buf) } as usize;
    String::from_utf16_lossy(&buf[..len])
}

fn is_native_taskbar_hwnd(hwnd: HWND) -> bool {
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 || pid == unsafe { GetCurrentProcessId() } {
        return false;
    }
    hwnd_class_equals_utf16(hwnd, SHELL_TRAY_WND_UTF16)
        || hwnd_class_equals_utf16(hwnd, SHELL_SECONDARY_TRAY_WND_UTF16)
}

fn is_native_taskbar_or_tray_popup(hwnd: HWND) -> bool {
    let cls = window_class_name(hwnd);
    matches!(
        cls.as_str(),
        "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
            | "NotifyIconOverflowWindow"
            | "TopLevelWindowForOverflowXamlIsland"
            | "ControlCenterWindow"
            | "Windows.UI.Core.CoreWindow"
            | "Xaml_WindowedPopupClass"
            | "#32768"
    )
}
