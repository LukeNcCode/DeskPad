use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicIsize, Ordering};

use windows::core::PWSTR;
use windows::Win32::Foundation::{BOOL, CloseHandle, HWND, LPARAM, MAX_PATH, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, BringWindowToTop, DeregisterShellHookWindow, EnumWindows,
    GA_ROOTOWNER, GCLP_HICON, GCLP_HICONSM, GW_OWNER, GWL_EXSTYLE, GetAncestor, GetClassNameW,
    GetClassLongPtrW, GetForegroundWindow, GetLastActivePopup, GetWindow, GetWindowLongPtrW,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, HICON,
    HWND_TOP, ICON_BIG, ICON_SMALL2, IsIconic, IsWindow, IsWindowVisible, PostMessageW,
    RegisterShellHookWindow, RegisterWindowMessageW, SMTO_ABORTIFHUNG, SWP_NOMOVE, SWP_NOSIZE,
    SWP_SHOWWINDOW, SW_MINIMIZE, SW_RESTORE, SendMessageTimeoutW, SetForegroundWindow,
    SetWindowPos, ShowWindowAsync, SwitchToThisWindow, WM_APP, WM_CLOSE, WM_GETICON,
    WS_EX_APPWINDOW, WS_EX_TOOLWINDOW, EVENT_OBJECT_CREATE, EVENT_OBJECT_DESTROY,
    EVENT_OBJECT_HIDE, EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_SHOW, EVENT_SYSTEM_FOREGROUND,
    EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS,
};

use crate::icon_loader::{self, IconPixels};
use crate::shortcuts::IconSource;

pub const WM_DOCK_WINDOWS_CHANGED: u32 = WM_APP + 20;

static NOTIFY_HWND: AtomicIsize = AtomicIsize::new(0);

#[derive(Debug, Clone)]
pub struct TrackedWindow {
    pub hwnd: HWND,
    pub title: String,
    #[allow(dead_code)]
    pub minimized: bool,
    #[allow(dead_code)]
    pub is_foreground: bool,
}

#[derive(Debug, Clone)]
pub struct RunningAppGroup {
    pub match_key: String,
    pub name: String,
    pub exe_path: Option<PathBuf>,
    pub windows: Vec<TrackedWindow>,
    pub is_foreground: bool,
}

pub struct WindowTracker {
    notify_hwnd: HWND,
    pub shell_hook_msg: u32,
    hooks: Vec<HWINEVENTHOOK>,
    shell_registered: bool,
}

impl WindowTracker {
    pub fn start(notify_hwnd: HWND) -> Self {
        NOTIFY_HWND.store(notify_hwnd.0 as isize, Ordering::SeqCst);
        let mut hooks = Vec::new();
        let shell_hook_msg = unsafe { RegisterWindowMessageW(windows::core::w!("SHELLHOOK")) };
        let shell_registered = unsafe { RegisterShellHookWindow(notify_hwnd).as_bool() };

        let ranges = [
            (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND),
            (EVENT_SYSTEM_MINIMIZESTART, EVENT_SYSTEM_MINIMIZEEND),
            (EVENT_OBJECT_CREATE, EVENT_OBJECT_DESTROY),
            (EVENT_OBJECT_SHOW, EVENT_OBJECT_HIDE),
            (EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_NAMECHANGE),
        ];

        unsafe {
            for (min_ev, max_ev) in ranges {
                let h = SetWinEventHook(
                    min_ev,
                    max_ev,
                    None,
                    Some(window_event_proc),
                    0,
                    0,
                    WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                );
                if !h.is_invalid() {
                    hooks.push(h);
                }
            }
        }

        Self {
            notify_hwnd,
            shell_hook_msg,
            hooks,
            shell_registered,
        }
    }
}

impl Drop for WindowTracker {
    fn drop(&mut self) {
        NOTIFY_HWND.store(0, Ordering::SeqCst);
        unsafe {
            for h in self.hooks.drain(..) {
                let _ = UnhookWinEvent(h);
            }
            if self.shell_registered && !self.notify_hwnd.is_invalid() {
                let _ = DeregisterShellHookWindow(self.notify_hwnd);
            }
        }
    }
}

unsafe extern "system" fn window_event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    // Only react to top-level window object events (OBJID_WINDOW == 0, CHILDID_SELF == 0)
    if id_object != 0 || id_child != 0 || hwnd.is_invalid() {
        return;
    }
    if event == EVENT_OBJECT_NAMECHANGE && !IsWindowVisible(hwnd).as_bool() {
        return;
    }
    let target = NOTIFY_HWND.load(Ordering::Relaxed);
    if target != 0 {
        let _ = PostMessageW(
            HWND(target as *mut _),
            WM_DOCK_WINDOWS_CHANGED,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

/// Enumerates all Win11 taskbar-eligible application windows, accurately filtering out
/// cloaked UWP hosts, tool windows, shell windows, and DeskPad itself.
pub fn enumerate_running_apps(own_pid: u32) -> Vec<RunningAppGroup> {
    struct EnumCtx {
        own_pid: u32,
        fg_hwnd: HWND,
        groups: Vec<RunningAppGroup>,
        key_to_idx: HashMap<String, usize>,
    }

    let mut ctx = EnumCtx {
        own_pid,
        fg_hwnd: unsafe { GetForegroundWindow() },
        groups: Vec::new(),
        key_to_idx: HashMap::new(),
    };

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut EnumCtx);
        if !is_taskbar_window(hwnd, ctx.own_pid) {
            return BOOL(1);
        }

        let title = get_window_title(hwnd);
        if title.is_empty() {
            return BOOL(1);
        }

        let exe_path = get_window_exe_path(hwnd);
        let match_key = exe_path
            .as_ref()
            .map(|p| p.to_string_lossy().to_lowercase())
            .unwrap_or_else(|| format!("hwnd:{}", hwnd.0 as usize));

        let app_name = exe_path
            .as_ref()
            .and_then(|p| p.file_stem().and_then(|s| s.to_str()).map(String::from))
            .unwrap_or_else(|| title.clone());

        let is_fg = hwnd == ctx.fg_hwnd;
        let minimized = IsIconic(hwnd).as_bool();
        let tw = TrackedWindow {
            hwnd,
            title,
            minimized,
            is_foreground: is_fg,
        };

        if let Some(&idx) = ctx.key_to_idx.get(&match_key) {
            let g = &mut ctx.groups[idx];
            if is_fg {
                g.is_foreground = true;
            }
            g.windows.push(tw);
        } else {
            let idx = ctx.groups.len();
            ctx.key_to_idx.insert(match_key.clone(), idx);
            ctx.groups.push(RunningAppGroup {
                match_key,
                name: app_name,
                exe_path,
                windows: vec![tw],
                is_foreground: is_fg,
            });
        }

        BOOL(1)
    }

    unsafe {
        let _ = EnumWindows(
            Some(enum_proc),
            LPARAM(&mut ctx as *mut EnumCtx as isize),
        );
    }

    ctx.groups
}

fn is_taskbar_window(hwnd: HWND, own_pid: u32) -> bool {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() {
            return false;
        }
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 || pid == own_pid {
            return false;
        }

        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if (ex_style & WS_EX_TOOLWINDOW.0) != 0 {
            return false;
        }

        // Owned windows only appear on taskbar if they explicitly set WS_EX_APPWINDOW
        let owner = GetWindow(hwnd, GW_OWNER).unwrap_or_default();
        if !owner.is_invalid() && (ex_style & WS_EX_APPWINDOW.0) == 0 {
            return false;
        }

        // Filter out Win11 cloaked UWP / virtual desktop hidden windows
        let mut cloaked: u32 = 0;
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut _,
            std::mem::size_of::<u32>() as u32,
        )
        .is_ok()
            && cloaked != 0
        {
            return false;
        }

        // Filter out core shell classes
        let mut cls_buf = [0u16; 64];
        let cls_len = GetClassNameW(hwnd, &mut cls_buf) as usize;
        let cls = String::from_utf16_lossy(&cls_buf[..cls_len]);
        if matches!(
            cls.as_str(),
            "Progman"
                | "WorkerW"
                | "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "Windows.UI.Core.CoreWindow"
                | "ApplicationFrameWindow"
        ) {
            // Note: ApplicationFrameWindow hosts UWP apps like Settings/Store/Calculator!
            // Keep ApplicationFrameWindow ONLY if it is uncloaked and has a real non-zero rect.
            if cls != "ApplicationFrameWindow" {
                return false;
            }
        }

        let mut rc = RECT::default();
        if GetWindowRect(hwnd, &mut rc).is_ok() {
            if !IsIconic(hwnd).as_bool() && (rc.right - rc.left <= 0 || rc.bottom - rc.top <= 0) {
                return false;
            }
        }

        true
    }
}

fn get_window_title(hwnd: HWND) -> String {
    unsafe {
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return String::new();
        }
        let mut buf = vec![0u16; len as usize + 1];
        let got = GetWindowTextW(hwnd, &mut buf) as usize;
        String::from_utf16_lossy(&buf[..got]).trim().to_string()
    }
}

pub fn get_window_exe_path(hwnd: HWND) -> Option<PathBuf> {
    unsafe {
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return None;
        }
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; MAX_PATH as usize * 2];
        let mut size = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if ok && size > 0 {
            Some(PathBuf::from(String::from_utf16_lossy(&buf[..size as usize])))
        } else {
            None
        }
    }
}

/// Loads a high-resolution icon for a running application group (exe first, then live window HICON).
pub fn load_running_app_icon(group: &RunningAppGroup) -> IconPixels {
    if let Some(ref exe) = group.exe_path {
        let lower = exe.to_string_lossy().to_lowercase();
        // Skip generic ApplicationFrameHost.exe icon for UWP apps; query window icon instead
        if !lower.ends_with("applicationframehost.exe") {
            return icon_loader::load_shortcut_icon(exe, &IconSource::ShortcutFile(exe.clone()));
        }
    }
    if let Some(win) = group.windows.first() {
        if let Some(px) = extract_hwnd_icon(win.hwnd) {
            return px;
        }
    }
    if let Some(ref exe) = group.exe_path {
        return icon_loader::load_shortcut_icon(exe, &IconSource::ShortcutFile(exe.clone()));
    }
    icon_loader::make_fallback_icon(64)
}

pub fn extract_hwnd_icon(hwnd: HWND) -> Option<IconPixels> {
    unsafe {
        let mut res: usize = 0;
        for kind in [ICON_BIG as usize, ICON_SMALL2 as usize] {
            if SendMessageTimeoutW(
                hwnd,
                WM_GETICON,
                WPARAM(kind),
                LPARAM(0),
                SMTO_ABORTIFHUNG,
                120,
                Some(&mut res),
            )
            .0 != 0
                && res != 0
            {
                if let Some(px) = icon_loader::pixels_from_hicon(HICON(res as *mut _)) {
                    return Some(px);
                }
            }
        }
        for idx in [GCLP_HICON, GCLP_HICONSM] {
            let h = GetClassLongPtrW(hwnd, idx);
            if h != 0 {
                if let Some(px) = icon_loader::pixels_from_hicon(HICON(h as *mut _)) {
                    return Some(px);
                }
            }
        }
        None
    }
}

/// Checks whether `fg` belongs to `target` (direct match, owned modal/popup, or same UWP root owner).
fn is_window_active_foreground(target: HWND, fg: HWND) -> bool {
    if fg.is_invalid() || target.is_invalid() {
        return false;
    }
    if fg == target {
        return true;
    }
    unsafe {
        let fg_root = GetAncestor(fg, GA_ROOTOWNER);
        let target_root = GetAncestor(target, GA_ROOTOWNER);
        if !fg_root.is_invalid() && (fg_root == target || fg_root == target_root) {
            return true;
        }
        let popup = GetLastActivePopup(target);
        if !popup.is_invalid() && popup == fg {
            return true;
        }
    }
    false
}

/// Smart taskbar click handler for an app group:
/// - If any window in the group is currently foreground and visible -> minimizes it cleanly (works even on
///   frameless/borderless/no-minBox players like Quark/Flutter/Electron/Qt).
/// - Otherwise -> restores (if iconic) and forcefully brings the top window to the foreground, bypassing
///   Windows Foreground Lock even from a `WS_EX_NOACTIVATE` Dock!
pub fn activate_or_toggle_app_group(windows: &[TrackedWindow]) {
    if windows.is_empty() {
        return;
    }
    let fg = unsafe { GetForegroundWindow() };

    // 1. If a window in this app group is currently foreground & not minimized -> minimize it!
    for w in windows {
        unsafe {
            if IsWindow(w.hwnd).as_bool()
                && !IsIconic(w.hwnd).as_bool()
                && is_window_active_foreground(w.hwnd, fg)
            {
                let _ = ShowWindowAsync(w.hwnd, SW_MINIMIZE);
                return;
            }
        }
    }

    // 2. Otherwise prefer the top-most non-minimized window in the group, or restore the top minimized one.
    let target = windows
        .iter()
        .find(|w| unsafe { IsWindow(w.hwnd).as_bool() && !IsIconic(w.hwnd).as_bool() })
        .or_else(|| windows.iter().find(|w| unsafe { IsWindow(w.hwnd).as_bool() }))
        .map(|w| w.hwnd);

    if let Some(hwnd) = target {
        activate_window(hwnd);
    }
}

pub fn activate_window(hwnd: HWND) {
    unsafe {
        if !IsWindow(hwnd).as_bool() {
            return;
        }
        let popup = GetLastActivePopup(hwnd);
        let target = if !popup.is_invalid() && IsWindow(popup).as_bool() && IsWindowVisible(popup).as_bool() {
            popup
        } else {
            hwnd
        };

        let _ = AllowSetForegroundWindow(ASFW_ANY);

        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindowAsync(hwnd, SW_RESTORE);
        }
        if target != hwnd && IsIconic(target).as_bool() {
            let _ = ShowWindowAsync(target, SW_RESTORE);
        }

        // Attach to current foreground thread briefly so BringWindowToTop + SetForegroundWindow bypass Foreground Lock
        let cur_tid = GetCurrentThreadId();
        let fg = GetForegroundWindow();
        let fg_tid = if !fg.is_invalid() {
            GetWindowThreadProcessId(fg, None)
        } else {
            0
        };
        let target_tid = GetWindowThreadProcessId(target, None);

        let attached_fg = fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
        let attached_tgt = target_tid != 0
            && target_tid != cur_tid
            && target_tid != fg_tid
            && AttachThreadInput(cur_tid, target_tid, true).as_bool();

        let _ = SetWindowPos(
            target,
            HWND_TOP,
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        let _ = BringWindowToTop(target);
        let _ = SetForegroundWindow(target);
        // Shell Alt+Tab style activation: reliably brings up Chromium, Qt (WeChat), Tauri (Clash), Flutter & Explorer!
        SwitchToThisWindow(target, true);

        if attached_tgt {
            let _ = AttachThreadInput(cur_tid, target_tid, false);
        }
        if attached_fg {
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }
    }
}

pub fn close_window(hwnd: HWND) {
    unsafe {
        if IsWindow(hwnd).as_bool() {
            let _ = PostMessageW(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
}
