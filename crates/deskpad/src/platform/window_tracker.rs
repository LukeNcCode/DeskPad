use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::core::PWSTR;
use windows::Win32::Foundation::{BOOL, CloseHandle, HANDLE, HWND, LPARAM, MAX_PATH, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};

#[link(name = "kernel32")]
extern "system" {
    fn GetApplicationUserModelId(
        hprocess: HANDLE,
        application_user_model_id_length: *mut u32,
        application_user_model_id: *mut u16,
    ) -> i32;
}
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, BringWindowToTop, DeregisterShellHookWindow, EnumWindows,
    GA_ROOTOWNER, GCLP_HICON, GCLP_HICONSM, GW_OWNER, GWL_EXSTYLE, GetAncestor, GetClassNameW,
    GetClassLongPtrW, GetForegroundWindow, GetLastActivePopup, GetWindow, GetWindowLongPtrW,
    GetWindowRect, GetWindowTextLengthW, GetWindowTextW, GetWindowThreadProcessId, HICON,
    HWND_TOP, ICON_BIG, ICON_SMALL2, IsHungAppWindow, IsIconic, IsWindow, IsWindowVisible,
    PostMessageW, RegisterShellHookWindow, RegisterWindowMessageW, SMTO_ABORTIFHUNG,
    SWP_ASYNCWINDOWPOS, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_MINIMIZE, SW_RESTORE,
    SendMessageTimeoutW, SetForegroundWindow, SetWindowPos, ShowWindowAsync, SwitchToThisWindow,
    WM_APP, WM_CLOSE, WM_GETICON,
    WS_EX_APPWINDOW, WS_EX_TOOLWINDOW, EVENT_OBJECT_CREATE, EVENT_OBJECT_DESTROY,
    EVENT_OBJECT_HIDE, EVENT_OBJECT_NAMECHANGE, EVENT_OBJECT_SHOW, EVENT_SYSTEM_FOREGROUND,
    EVENT_SYSTEM_MINIMIZEEND, EVENT_SYSTEM_MINIMIZESTART, WINEVENT_OUTOFCONTEXT,
    WINEVENT_SKIPOWNPROCESS,
};

use crate::graphics::icon_loader::{self, IconPixels};
use crate::platform::shortcuts::IconSource;

pub const WM_DOCK_WINDOWS_CHANGED: u32 = WM_APP + 20;

static NOTIFY_HWND: AtomicIsize = AtomicIsize::new(0);
/// Coalesces WinEvent storms during heavy app launches so `WM_DOCK_WINDOWS_CHANGED` can NEVER
/// flood the message queue and starve lower-priority `WM_TIMER` (edge watch / 65ms arming dwell).
static PENDING_WINDOW_EVENT: AtomicBool = AtomicBool::new(false);

/// Acknowledges consumption of a queued `WM_DOCK_WINDOWS_CHANGED` notification so subsequent
/// WinEvents may post the next coalesced update.
pub fn ack_window_event() {
    PENDING_WINDOW_EVENT.store(false, Ordering::Release);
}

fn try_mark_window_event_pending() -> bool {
    !PENDING_WINDOW_EVENT.swap(true, Ordering::AcqRel)
}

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
    /// Native lowercase Windows `AppUserModelID` (`SHGetPropertyStoreForWindow` / MSIX process AUMID),
    /// used to unify launcher+child processes and separate distinct PWAs / UWP apps cleanly.
    pub aumid: Option<String>,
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
        PENDING_WINDOW_EVENT.store(false, Ordering::SeqCst);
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
        PENDING_WINDOW_EVENT.store(false, Ordering::SeqCst);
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
    if target != 0 && try_mark_window_event_pending() {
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
/// Automatically unifies simultaneous launcher + runtime processes of the same app (e.g.
/// `douyin_launcher.exe` + `4.8.0\douyin.exe`, `Steam.exe` + `steamwebhelper.exe`) via AUMID
/// and canonical app-root identity while keeping distinct PWAs and UWP apps cleanly separated!
pub fn enumerate_running_apps(own_pid: u32) -> Vec<RunningAppGroup> {
    struct EnumCtx {
        own_pid: u32,
        fg_hwnd: HWND,
        groups: Vec<RunningAppGroup>,
    }

    let mut ctx = EnumCtx {
        own_pid,
        fg_hwnd: unsafe { GetForegroundWindow() },
        groups: Vec::new(),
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
        let aumid = get_window_aumid(hwnd, exe_path.as_deref());
        let is_fg = hwnd == ctx.fg_hwnd;
        let minimized = IsIconic(hwnd).as_bool();
        let tw = TrackedWindow {
            hwnd,
            title,
            minimized,
            is_foreground: is_fg,
        };

        insert_window_into_groups(&mut ctx.groups, tw, exe_path, aumid);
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

fn is_multi_app_host_exe(path: &Path) -> bool {
    path.file_name()
        .and_then(|n| n.to_str())
        .map(|n| {
            let l = n.to_ascii_lowercase();
            l == "applicationframehost.exe" || l == "wwahost.exe"
        })
        .unwrap_or(false)
}

fn is_browser_pwa_aumid(aumid: &str) -> bool {
    aumid.contains("._crx_") || aumid.contains("_crx_")
}

/// Inserts a discovered taskbar window into `groups`, unifying multi-process windows belonging
/// to the same application (same AUMID, same exe, or same app install root + launcher/helper)
/// while keeping distinct PWAs and UWP apps cleanly separated.
pub(crate) fn insert_window_into_groups(
    groups: &mut Vec<RunningAppGroup>,
    tw: TrackedWindow,
    exe_path: Option<PathBuf>,
    aumid: Option<String>,
) {
    let exe_lower = exe_path
        .as_ref()
        .map(|p| p.to_string_lossy().to_lowercase());
    let w_multi_host = exe_path
        .as_deref()
        .map(is_multi_app_host_exe)
        .unwrap_or(false);

    let matched_idx = groups.iter().position(|g| {
        // 1. Explicit AppUserModelID match/conflict check (Gold Standard)
        if let (Some(ga), Some(wa)) = (g.aumid.as_deref(), aumid.as_deref()) {
            return ga == wa;
        }
        // Protect distinct browser PWAs from merging into the host browser (or vice versa)
        if aumid.as_deref().map(is_browser_pwa_aumid).unwrap_or(false)
            || g.aumid.as_deref().map(is_browser_pwa_aumid).unwrap_or(false)
        {
            return false;
        }
        // Protect distinct UWP apps under ApplicationFrameHost when only one side has AUMID
        let g_multi_host = g
            .exe_path
            .as_deref()
            .map(is_multi_app_host_exe)
            .unwrap_or(false);
        if (w_multi_host || g_multi_host) && (g.aumid.is_some() != aumid.is_some()) {
            return false;
        }
        // 2. Exact executable path match
        if let (Some(ref gl), Some(wl)) = (
            g.exe_path
                .as_ref()
                .map(|p| p.to_string_lossy().to_lowercase()),
            exe_lower.as_deref(),
        ) {
            if gl == wl {
                return true;
            }
        }
        // 3. Universal multi-process same-app match (e.g. douyin_launcher.exe + 4.8.0\douyin.exe,
        //    Steam.exe + steamwebhelper.exe, Update.exe + Discord.exe)
        if let (Some(ge), Some(we)) = (g.exe_path.as_deref(), exe_path.as_deref()) {
            return crate::features::dock::config::are_same_app_exes(
                ge,
                g.aumid.as_deref(),
                we,
                aumid.as_deref(),
            );
        }
        false
    });

    if let Some(idx) = matched_idx {
        let g = &mut groups[idx];
        if tw.is_foreground {
            g.is_foreground = true;
        }
        if g.aumid.is_none() && aumid.is_some() {
            g.aumid = aumid;
        }
        // If this group was created from a launcher/helper window (e.g. douyin_launcher.exe)
        // and the real main app window (e.g. 4.8.0\douyin.exe) just arrived, promote the main exe!
        if let (Some(cur_exe), Some(new_exe)) = (g.exe_path.as_deref(), exe_path.as_deref()) {
            if crate::features::dock::config::is_launcher_or_helper_exe(cur_exe)
                && !crate::features::dock::config::is_launcher_or_helper_exe(new_exe)
            {
                if !g.match_key.starts_with("aumid:") {
                    g.match_key = new_exe.to_string_lossy().to_lowercase();
                }
                if let Some(stem) = new_exe.file_stem().and_then(|s| s.to_str()) {
                    g.name = stem.to_string();
                }
                g.exe_path = Some(new_exe.to_path_buf());
            }
        }
        g.windows.push(tw);
        return;
    }

    let use_aumid_key = aumid
        .as_deref()
        .map(|a| w_multi_host || is_browser_pwa_aumid(a))
        .unwrap_or(false);
    let match_key = if use_aumid_key {
        format!("aumid:{}", aumid.as_deref().unwrap_or_default())
    } else {
        exe_lower.unwrap_or_else(|| format!("hwnd:{}", tw.hwnd.0 as usize))
    };

    let app_name = if use_aumid_key && !tw.title.is_empty() {
        tw.title.clone()
    } else {
        exe_path
            .as_ref()
            .and_then(|p| p.file_stem().and_then(|s| s.to_str()).map(String::from))
            .unwrap_or_else(|| tw.title.clone())
    };

    let is_fg = tw.is_foreground;
    groups.push(RunningAppGroup {
        match_key,
        name: app_name,
        exe_path,
        aumid,
        windows: vec![tw],
        is_foreground: is_fg,
    });
}

/// Queries the native Windows 11 `AppUserModelID` for a window with per-window caching &
/// hung-window immunity:
/// 1. Window-level `SHGetPropertyStoreForWindow` (`PKEY_APP_USER_MODEL_ID`) — skipped immediately
///    if `IsHungAppWindow(hwnd)` is true so a stalled/starting app NEVER stalls DeskPad's UI thread!
/// 2. Process-level `GetApplicationUserModelId` fallback — covers packaged MSIX/Store Win32 apps.
pub fn get_window_aumid(hwnd: HWND, exe_path: Option<&Path>) -> Option<String> {
    static CACHE: OnceLock<Mutex<HashMap<(isize, u32), (Option<String>, Instant)>>> =
        OnceLock::new();

    unsafe {
        let mut pid: u32 = 0;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let key = (hwnd.0 as isize, pid);
        let is_hung = IsHungAppWindow(hwnd).as_bool();

        let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
        if pid != 0 {
            if let Ok(guard) = cache.lock() {
                if let Some((cached, at)) = guard.get(&key) {
                    // Positive AUMIDs stay valid for the window's lifetime; negative lookups are
                    // cached for 3s so burst events never hammer COM while still catching late-set AUMIDs.
                    if cached.is_some() || at.elapsed() < Duration::from_secs(3) {
                        return cached.clone();
                    }
                }
            }
        }

        let mut found: Option<String> = None;
        if !is_hung {
            if let Ok(store) = SHGetPropertyStoreForWindow::<_, IPropertyStore>(hwnd) {
                if let Ok(pv) = store.GetValue(&crate::features::dock::config::PKEY_APP_USER_MODEL_ID) {
                    let s = pv.to_string().trim().to_ascii_lowercase();
                    if !s.is_empty() {
                        found = Some(s);
                    }
                }
            }
        }

        // Skip process-level AUMID for ApplicationFrameHost (shared UWP shell host)
        if found.is_none() && pid != 0 && !exe_path.map(is_multi_app_host_exe).unwrap_or(false) {
            if let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                let mut len: u32 = 0;
                let rc = GetApplicationUserModelId(handle, &mut len, std::ptr::null_mut());
                // ERROR_INSUFFICIENT_BUFFER (122) returns the required character count including NUL
                if rc == 122 && len > 1 && len <= 512 {
                    let mut buf = vec![0u16; len as usize];
                    if GetApplicationUserModelId(handle, &mut len, buf.as_mut_ptr()) == 0 {
                        let nul = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                        let s = String::from_utf16_lossy(&buf[..nul]).trim().to_ascii_lowercase();
                        if !s.is_empty() {
                            found = Some(s);
                        }
                    }
                }
                let _ = CloseHandle(handle);
            }
        }

        if pid != 0 && (!is_hung || found.is_some()) {
            if let Ok(mut guard) = cache.lock() {
                if guard.len() > 256 {
                    guard.retain(|&(h_raw, _), _| IsWindow(HWND(h_raw as *mut _)).as_bool());
                }
                guard.insert(key, (found.clone(), Instant::now()));
            }
        }
        found
    }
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

/// Loads a high-resolution icon for a running app from `Send`-safe `(exe_path, first_hwnd_raw)`
/// components so callers can safely decode icons on a background STA thread without blocking Dock UI.
pub fn load_running_app_icon_by_parts(
    exe_path: Option<&Path>,
    first_hwnd_raw: isize,
) -> IconPixels {
    if let Some(exe) = exe_path {
        let lower = exe.to_string_lossy().to_lowercase();
        // Skip generic ApplicationFrameHost.exe icon for UWP apps; query window icon instead
        if !lower.ends_with("applicationframehost.exe") {
            return icon_loader::load_shortcut_icon(exe, &IconSource::ShortcutFile(exe.to_path_buf()));
        }
    }
    if first_hwnd_raw != 0 {
        let hwnd = HWND(first_hwnd_raw as *mut _);
        if unsafe { IsWindow(hwnd).as_bool() } {
            if let Some(px) = extract_hwnd_icon(hwnd) {
                return px;
            }
        }
    }
    if let Some(exe) = exe_path {
        return icon_loader::load_shortcut_icon(exe, &IconSource::ShortcutFile(exe.to_path_buf()));
    }
    icon_loader::make_fallback_icon(64)
}

pub fn extract_hwnd_icon(hwnd: HWND) -> Option<IconPixels> {
    unsafe {
        if !IsHungAppWindow(hwnd).as_bool() {
            let mut res: usize = 0;
            for kind in [ICON_BIG as usize, ICON_SMALL2 as usize] {
                if SendMessageTimeoutW(
                    hwnd,
                    WM_GETICON,
                    WPARAM(kind),
                    LPARAM(0),
                    SMTO_ABORTIFHUNG,
                    35,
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

        let was_iconic = IsIconic(hwnd).as_bool();
        if was_iconic {
            // Single clean restore: let DWM play ONE uninterrupted restore animation and let
            // Chromium/Electron/Qt wake its DirectComposition surface cleanly without firing a
            // competing SetWindowPos(SWP_SHOWWINDOW) or SwitchToThisWindow right on top of it!
            let _ = ShowWindowAsync(hwnd, SW_RESTORE);
        }
        if target != hwnd && IsIconic(target).as_bool() {
            let _ = ShowWindowAsync(target, SW_RESTORE);
        }

        // Attach to current foreground thread briefly so SetForegroundWindow bypasses Foreground Lock,
        // NEVER attaching to a hung/stalling app thread (which would freeze DeskPad's own input queue!).
        let cur_tid = GetCurrentThreadId();
        let fg = GetForegroundWindow();
        let fg_hung = !fg.is_invalid() && IsHungAppWindow(fg).as_bool();
        let target_hung = IsHungAppWindow(target).as_bool();
        let fg_tid = if !fg.is_invalid() && !fg_hung {
            GetWindowThreadProcessId(fg, None)
        } else {
            0
        };
        let target_tid = if !target_hung {
            GetWindowThreadProcessId(target, None)
        } else {
            0
        };

        let attached_fg = fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
        let attached_tgt = target_tid != 0
            && target_tid != cur_tid
            && target_tid != fg_tid
            && AttachThreadInput(cur_tid, target_tid, true).as_bool();

        if !was_iconic {
            // Only explicitly nudge Z-order for already-restored background windows; calling
            // SetWindowPos(SWP_SHOWWINDOW) + BringWindowToTop + SwitchToThisWindow on a freshly
            // SW_RESTORE'd window cancels/restarts DWM's zoom transition and flashes unpainted Chromium boxes!
            let _ = SetWindowPos(
                target,
                HWND_TOP,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW | SWP_ASYNCWINDOWPOS,
            );
            if !target_hung {
                let _ = BringWindowToTop(target);
            }
        }
        let fg_ok = SetForegroundWindow(target).as_bool();
        // Fallback Shell Alt+Tab style activation ONLY when SetForegroundWindow was rejected on a
        // non-minimized background window (e.g. stubborn Qt/Tauri/Flutter window under Foreground Lock).
        if !fg_ok && !was_iconic {
            SwitchToThisWindow(target, true);
        }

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coalesces_window_event_bursts_until_acknowledged() {
        ack_window_event();
        assert!(try_mark_window_event_pending());
        assert!(!try_mark_window_event_pending());
        assert!(!try_mark_window_event_pending());
        ack_window_event();
        assert!(try_mark_window_event_pending());
        ack_window_event();
    }
}
