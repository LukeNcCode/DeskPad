use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{w, GUID, PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    BOOL, CloseHandle, HWND, LPARAM, LRESULT, MAX_PATH, POINT, RECT, WPARAM,
};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId, OpenProcess, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, ChangeWindowMessageFilterEx, CreateWindowExW,
    DefWindowProcW, DestroyWindow, EnumWindows, FindWindowW, GetClassNameW, GetCursorPos,
    GetForegroundWindow, GetPropW, GetWindowThreadProcessId, HICON, HWND_BROADCAST, HWND_TOPMOST,
    IsHungAppWindow, IsWindow, MSGFLT_ALLOW, PostMessageW, RegisterClassW, RegisterWindowMessageW,
    RemovePropW, SMTO_ABORTIFHUNG, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SendMessageTimeoutW,
    SendNotifyMessageW, SetPropW, SetWindowPos, UnregisterClassW, WM_APP, WM_COMMAND,
    WM_CONTEXTMENU, WM_COPYDATA, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_RBUTTONDOWN,
    WM_RBUTTONUP, WM_USER, WNDCLASSW, WS_CHILD, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP,
};

use crate::graphics::icon_loader::{self, IconPixels};
use crate::platform::shortcuts::IconSource;

/// Posted to `dock_hwnd` whenever system tray icons are added, modified, or removed.
pub const WM_TRAY_ICONS_CHANGED: u32 = WM_APP + 26;
/// Posted to `dock_hwnd` whenever a tray app signals an unread message (blank-frame blink,
/// 2-frame A↔B ping-pong blink like QQ NT / WeChat, or `NIF_INFO` balloon notification).
pub const WM_TRAY_ALERT: u32 = WM_APP + 45;

const SHELLTRAYDATA_SIGNATURE: u32 = 0x3475_3423;
const NIM_ADD: u32 = 0;
const NIM_MODIFY: u32 = 1;
const NIM_DELETE: u32 = 2;
const NIM_SETVERSION: u32 = 4;

const NIF_MESSAGE: u32 = 0x01;
const NIF_ICON: u32 = 0x02;
const NIF_TIP: u32 = 0x04;
const NIF_STATE: u32 = 0x08;
const NIF_INFO: u32 = 0x10;
const NIF_GUID: u32 = 0x20;
const NIF_SHOWTIP: u32 = 0x80;
const NIS_HIDDEN: u32 = 0x01;

const NIN_SELECT: u32 = 0x0400;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct TrayIconId {
    pub hwnd_raw: isize,
    pub uid: u32,
}

/// Authentic 1:1 physical mouse event transitions forwarded directly like `explorer.exe`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayMouseEvent {
    LeftDown,
    LeftUp,
    LeftDoubleClick,
    RightDown,
    RightUp,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayClickResult {
    Sent,
    ElevationBlocked,
    DeadWindow,
}

#[derive(Debug, Clone)]
pub struct TrayAlertEvent {
    pub id: TrayIconId,
    pub pin_key: String,
    pub exe_path: Option<PathBuf>,
    /// True when this alert represents a genuinely new message event (balloon, unread tooltip
    /// change, or newly seen icon bitmap) rather than a repetitive 400ms blink loop.
    pub is_fresh_event: bool,
}

#[derive(Debug, Clone)]
pub struct TrayIconItem {
    pub id: TrayIconId,
    /// Stable cross-reboot persistence key used for pinning tray icons onto the Dock bar.
    pub pin_key: String,
    pub target_hwnd: HWND,
    pub uid: u32,
    pub callback_msg: u32,
    pub version: u32,
    pub guid: Option<GUID>,
    pub tooltip: String,
    pub proc_name: String,
    pub exe_path: Option<PathBuf>,
    pub hidden: bool,
    pub pixels: Option<IconPixels>,
    /// Last non-blank icon pixels remembered across blank-frame message blinks (WeChat/QQ/TIM).
    pub last_valid_pixels: Option<IconPixels>,
    /// True while the app is currently displaying the "off" half of a blank/null-HICON message blink.
    pub blink_dimmed: bool,
    pub icon_version: u64,
    pub order_seq: u64,
}

impl TrayIconItem {
    pub fn display_label(&self) -> String {
        let t = self.tooltip.trim();
        if !t.is_empty() {
            t.to_string()
        } else if !self.proc_name.is_empty() {
            self.proc_name.clone()
        } else {
            "后台程序".to_string()
        }
    }

    pub fn bitmap_key(&self) -> String {
        format!("tray:{:x}:{}", self.id.hwnd_raw, self.id.uid)
    }
}

#[derive(Default)]
struct BlinkTracker {
    recent_hashes: Vec<(u64, Instant)>,
    last_fired: Option<Instant>,
}

impl BlinkTracker {
    /// Returns true if `hash` was already observed within the recent blink window (`<= 3.5s`),
    /// distinguishing repetitive `A <-> B` blinking from a genuinely new badge/avatar icon `C`.
    fn recently_saw_hash(&self, hash: u64, now: Instant) -> bool {
        self.recent_hashes
            .iter()
            .any(|&(h, t)| h == hash && now.saturating_duration_since(t) <= Duration::from_millis(3500))
    }

    /// Records an icon pixel hash update and returns `true` if an `A -> B -> A` blink cycle is
    /// detected within 4.5 seconds (triggers on the very first blink cycle for QQ NT / WeChat /
    /// Feishu / DingTalk without false-triggering on monotonic `A -> B -> C -> D` status meters!).
    fn record_and_check_pingpong(&mut self, hash: u64, now: Instant) -> bool {
        // Ignore duplicate consecutive identical frames
        if self.recent_hashes.last().map(|(h, _)| *h) == Some(hash) {
            return false;
        }
        self.recent_hashes.push((hash, now));
        if self.recent_hashes.len() > 6 {
            let excess = self.recent_hashes.len() - 6;
            self.recent_hashes.drain(0..excess);
        }
        if self.recent_hashes.len() >= 3 {
            let n = self.recent_hashes.len();
            let (h0, t0) = self.recent_hashes[n - 3];
            let (h1, _) = self.recent_hashes[n - 2];
            let (h2, t2) = self.recent_hashes[n - 1];
            let elapsed = t2.duration_since(t0);
            if h0 == h2
                && h0 != h1
                && elapsed <= Duration::from_millis(4500)
                && elapsed >= Duration::from_millis(180)
            {
                let cooldown_ok = self
                    .last_fired
                    .map(|prev| now.duration_since(prev) >= Duration::from_millis(800))
                    .unwrap_or(true);
                if cooldown_ok {
                    self.last_fired = Some(now);
                    return true;
                }
            }
        }
        false
    }
}

const MAX_PENDING_ALERTS: usize = 64;
const MAX_REENTRANT_COPY_DATA_DEPTH: u32 = 6;
const MAX_REENTRANT_FORWARD_DEPTH: u32 = 4;
const MAX_SHELL_TRAY_PROBE_BYTES: usize = 4096;
const EXPLORER_TIMEOUT_BACKOFF: Duration = Duration::from_millis(500);
const EXPLORER_TIMEOUT_BACKOFF_THRESHOLD: u32 = 2;

struct DepthGuard<'a>(&'a AtomicU32);

impl<'a> DepthGuard<'a> {
    fn try_enter(counter: &'a AtomicU32, max_depth: u32) -> Option<Self> {
        let mut cur = counter.load(Ordering::Acquire);
        loop {
            if cur >= max_depth {
                return None;
            }
            match counter.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Acquire,
            ) {
                Ok(_) => return Some(Self(counter)),
                Err(next) => cur = next,
            }
        }
    }
}

impl Drop for DepthGuard<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Release);
    }
}

#[derive(Default)]
struct TrayStore {
    items: HashMap<TrayIconId, TrayIconItem>,
    last_anchor_rects: HashMap<TrayIconId, RECT>,
    blink_trackers: HashMap<TrayIconId, BlinkTracker>,
    last_icon_hashes: HashMap<TrayIconId, u64>,
    /// Tracks icons whose background exe fallback extraction is currently in flight (prevents thread spam!).
    fallback_icon_in_flight: HashSet<TrayIconId>,
    /// Rate-limits targeted single-HWND `TaskbarCreated` replay requests when we catch an
    /// icon via `NIM_MODIFY` whose initial `NIM_ADD` (and `callback_msg`) happened before DeskPad.
    replay_requested_at: HashMap<isize, Instant>,
    /// Tracks icons whose valid `NIM_ADD` was rejected by real Explorer (e.g. broken post-restart
    /// `Shell_TrayWnd` state) so DeskPad hosts their full `NIM_MODIFY` / `NIM_SETVERSION` /
    /// `NIM_DELETE` lifecycle locally and prevents apps like Wallpaper Engine from looping retries.
    locally_hosted: HashSet<TrayIconId>,
    /// Monotonic mutation sequence recorded per `(hwnd, uid)` and `GUID` while `WM_COPYDATA`
    /// frames are suspended inside outbound `SendMessageTimeoutW`, preventing stale outer
    /// snapshots from overwriting newer updates or resurrecting icons deleted re-entrantly.
    mutation_seq: u64,
    key_mutation_seq: HashMap<TrayIconId, u64>,
    guid_mutation_seq: HashMap<GUID, u64>,
    pending_alerts: Vec<TrayAlertEvent>,
    next_seq: u64,
    next_icon_ver: u64,
}

impl TrayStore {
    fn record_mutation(&mut self, keys: &[TrayIconId], guids: &[Option<GUID>]) {
        self.mutation_seq = self.mutation_seq.wrapping_add(1).max(1);
        let seq = self.mutation_seq;
        for &k in keys {
            self.key_mutation_seq.insert(k, seq);
        }
        for g in guids.iter().flatten() {
            self.guid_mutation_seq.insert(*g, seq);
        }
    }

    fn has_conflicting_mutation_since(
        &self,
        since_seq: u64,
        incoming_key: TrayIconId,
        guid: Option<GUID>,
        snapshot_key: Option<TrayIconId>,
    ) -> bool {
        if self
            .key_mutation_seq
            .get(&incoming_key)
            .is_some_and(|&s| s > since_seq)
        {
            return true;
        }
        if let Some(sk) = snapshot_key {
            if self
                .key_mutation_seq
                .get(&sk)
                .is_some_and(|&s| s > since_seq)
            {
                return true;
            }
        }
        if let Some(g) = guid {
            if self
                .guid_mutation_seq
                .get(&g)
                .is_some_and(|&s| s > since_seq)
            {
                return true;
            }
        }
        false
    }
}

#[derive(Debug, Clone, Copy)]
struct TrackedIconSnapshot {
    already_tracked: bool,
    was_locally_hosted: bool,
    needs_full_add: bool,
    guid_conflict: bool,
    matched_key: Option<TrayIconId>,
    mutation_seq: u64,
}

#[derive(Debug)]
struct ParsedTrayPacket {
    nim: u32,
    target_hwnd: HWND,
    uid: u32,
    flags: u32,
    callback_msg: u32,
    hicon: HICON,
    tooltip: Option<String>,
    has_balloon_info: bool,
    state: u32,
    state_mask: u32,
    version: u32,
    guid: Option<GUID>,
}

/// Zero-injection transparent `Shell_TrayWnd` proxy implementing the authentic Windows 11
/// `Shell_NotifyIconW` (`dwData=1`) & `Shell_NotifyIconGetRect` (`dwData=3`) wire protocols:
/// - Captures live third-party tray icons (`HICON`, tooltips, `uVersion`, `GUID`, callback handles)
///   while transparently forwarding 100% of packets to real `explorer.exe`.
/// - Zero DLL injection into `explorer.exe`; clean restoration on `Drop`.
/// Cross-process-safe shell properties on real Explorer's `Shell_TrayWnd` that Windows DLLs
/// (especially `explorerframe.dll`'s `ITaskbarList::HrInit()`, WPF `TaskbarItemInfo`, Squirrel /
/// Discord / Electron installers, and DPI/monitor queries) read directly via `GetPropW`.
const MIRRORED_TRAY_PROPS: &[PCWSTR] = &[
    w!("TaskbandHWND"),
    w!("TaskbarMonitor"),
    w!("TaskbarDPI_NotificationArea"),
    w!("TaskbarDPI_Deskband"),
    w!("TaskbarDPI_AllTaskbars"),
    w!("AllowConsentToStealFocus"),
    w!("IsAutoHideEnabled"),
    w!("LastAutoHideBarStuckMonitor"),
];

pub struct TrayProxy {
    pub proxy_hwnd: HWND,
    inner: Arc<TrayProxyInner>,
}

struct TrayProxyInner {
    proxy_hwnd: HWND,
    child_notify_hwnd: HWND,
    real_explorer_tray: AtomicIsize,
    real_explorer_pid: AtomicU32,
    notify_hwnd: HWND,
    store: Arc<Mutex<TrayStore>>,
    pending_fallback_icons: Arc<Mutex<Vec<(TrayIconId, Option<IconPixels>)>>>,
    last_self_broadcast: Mutex<Option<Instant>>,
    explorer_backoff_until: Mutex<Option<Instant>>,
    consecutive_explorer_timeouts: AtomicU32,
    own_pid: u32,
    /// Bounded re-entrancy counters (NOT 1-bit booleans!): Win32 dispatches incoming cross-process
    /// `WM_COPYDATA` messages re-entrantly while our STA thread is blocked inside an outbound
    /// `SendMessageTimeoutW` to Explorer. Allowing bounded nesting ensures simultaneous `TaskbarCreated`
    /// replies from WeChat, QQ, Wallpaper Engine, Clash, etc. are NEVER dropped without risking
    /// multi-second UI thread stalls if Explorer hangs.
    forward_depth: AtomicU32,
    copy_data_depth: AtomicU32,
    taskbar_created_msg: u32,
}

impl TrayProxy {
    /// Creates the proxy window WITHOUT immediately broadcasting `TaskbarCreated`, so callers
    /// can finish blocking initialization & `SHAppBarMessage` first before triggering `request_refresh()`.
    pub fn start(notify_hwnd: HWND) -> windows::core::Result<Box<Self>> {
        unsafe {
            let own_pid = GetCurrentProcessId();
            let real_explorer_tray = find_explorer_shell_tray(own_pid).unwrap_or_default();
            let hinst = GetModuleHandleW(None)?;
            let taskbar_created_msg = RegisterWindowMessageW(w!("TaskbarCreated"));

            let wc = WNDCLASSW {
                lpfnWndProc: Some(proxy_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: w!("Shell_TrayWnd"),
                ..Default::default()
            };
            RegisterClassW(&wc);

            let child_wc = WNDCLASSW {
                lpfnWndProc: Some(child_def_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: w!("TrayNotifyWnd"),
                ..Default::default()
            };
            RegisterClassW(&child_wc);

            let owned_proxy = crate::core::win32_util::OwnedHwnd::new(CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                w!("Shell_TrayWnd"),
                w!(""),
                WS_POPUP,
                0,
                0,
                0,
                0,
                None,
                None,
                hinst,
                None,
            )?);
            let proxy_hwnd = owned_proxy.raw();

            let child_notify_hwnd = CreateWindowExW(
                Default::default(),
                w!("TrayNotifyWnd"),
                w!(""),
                WS_CHILD,
                0,
                0,
                0,
                0,
                proxy_hwnd,
                None,
                hinst,
                None,
            )
            .unwrap_or_default();

            let _ = SetWindowPos(
                proxy_hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            );
            // Allow cross-integrity apps (Medium & Admin) to deliver tray WM_COPYDATA packets
            // (do NOT allow cross-IL WM_COMMAND forwarding so lower-IL processes cannot bridge
            // arbitrary WM_COMMAND messages into explorer.exe through an elevated TrayProxy).
            let _ = ChangeWindowMessageFilterEx(proxy_hwnd, WM_COPYDATA, MSGFLT_ALLOW, None);

            let real_explorer_pid = if !real_explorer_tray.is_invalid() {
                let mut pid = 0u32;
                GetWindowThreadProcessId(real_explorer_tray, Some(&mut pid));
                pid
            } else {
                0
            };
            let inner = Arc::new(TrayProxyInner {
                proxy_hwnd,
                child_notify_hwnd,
                real_explorer_tray: AtomicIsize::new(real_explorer_tray.0 as isize),
                real_explorer_pid: AtomicU32::new(real_explorer_pid),
                notify_hwnd,
                store: Arc::new(Mutex::new(TrayStore::default())),
                pending_fallback_icons: Arc::new(Mutex::new(Vec::new())),
                last_self_broadcast: Mutex::new(None),
                explorer_backoff_until: Mutex::new(None),
                consecutive_explorer_timeouts: AtomicU32::new(0),
                own_pid,
                forward_depth: AtomicU32::new(0),
                copy_data_depth: AtomicU32::new(0),
                taskbar_created_msg,
            });

            let proxy_hwnd = owned_proxy.disarm();
            crate::core::win32_util::bind_wnd_arc(proxy_hwnd, &inner);
            inner.sync_explorer_props();
            Ok(Box::new(Self { proxy_hwnd, inner }))
        }
    }

    pub fn sync_explorer_props(&mut self) {
        self.inner.sync_explorer_props();
    }

    pub fn ensure_topmost(&self) {
        self.inner.ensure_topmost();
    }

    pub fn ensure_topmost_if_needed(&self) -> bool {
        self.inner.ensure_topmost_if_needed()
    }

    pub fn is_self_broadcast_active(&self) -> bool {
        self.inner.is_self_broadcast_active()
    }

    pub fn request_refresh(&mut self) {
        self.inner.request_refresh();
    }

    pub fn on_explorer_restarted(&mut self) {
        self.inner.on_explorer_restarted();
    }

    pub fn clear_blink_for_tray(&self, id: TrayIconId) {
        self.inner.clear_blink_for_tray(id);
    }

    pub fn take_alert_events(&self) -> Vec<TrayAlertEvent> {
        self.inner.take_alert_events()
    }

    pub fn find_tray_id_for_exe(&self, exe_lower: &str) -> Option<TrayIconId> {
        self.inner.find_tray_id_for_exe(exe_lower)
    }

    pub fn snapshot_visible_icons(&self) -> Vec<TrayIconItem> {
        self.inner.snapshot_visible_icons()
    }

    pub fn send_mouse_event(
        &self,
        id: TrayIconId,
        ev: TrayMouseEvent,
        anchor_rect: Option<RECT>,
    ) -> TrayClickResult {
        self.inner.send_mouse_event(id, ev, anchor_rect)
    }
}

impl TrayProxyInner {
    #[inline]
    fn explorer_tray_hwnd(&self) -> HWND {
        HWND(self.real_explorer_tray.load(Ordering::Acquire) as *mut _)
    }

    #[inline]
    fn set_explorer_tray_hwnd(&self, h: HWND) {
        let pid = if !h.is_invalid() {
            let mut p = 0u32;
            unsafe {
                GetWindowThreadProcessId(h, Some(&mut p));
            }
            p
        } else {
            0
        };
        self.real_explorer_tray.store(h.0 as isize, Ordering::Release);
        self.real_explorer_pid.store(pid, Ordering::Release);
    }

    /// Validates that `hwnd` is still a live foreign `Shell_TrayWnd` owned by the expected PID
    /// (prevents forwarding messages to an unrelated window after HWND reuse on Explorer crash!).
    fn is_valid_explorer_tray(&self, hwnd: HWND) -> bool {
        if hwnd.is_invalid() || hwnd == self.proxy_hwnd {
            return false;
        }
        unsafe {
            if !IsWindow(hwnd).as_bool() {
                return false;
            }
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 || pid == self.own_pid {
                return false;
            }
            let expected_pid = self.real_explorer_pid.load(Ordering::Acquire);
            if expected_pid != 0 && pid != expected_pid {
                return false;
            }
            let mut cls = [0u16; 32];
            let len = GetClassNameW(hwnd, &mut cls) as usize;
            len == 13 && String::from_utf16_lossy(&cls[..len]) == "Shell_TrayWnd"
        }
    }

    fn clear_mirrored_props(&self) {
        unsafe {
            for &prop in MIRRORED_TRAY_PROPS {
                let _ = RemovePropW(self.proxy_hwnd, prop);
            }
        }
    }

    fn mirror_props_from(&self, tray: HWND) {
        unsafe {
            for &prop in MIRRORED_TRAY_PROPS {
                let val = GetPropW(tray, prop);
                if !val.is_invalid() {
                    let _ = SetPropW(self.proxy_hwnd, prop, val);
                } else {
                    let _ = RemovePropW(self.proxy_hwnd, prop);
                }
            }
        }
    }

    /// Resolves and caches real Explorer's `Shell_TrayWnd`, syncing mirrored properties on new
    /// binding and clearing stale properties if Explorer has exited.
    fn resolve_explorer_tray(&self) -> Option<HWND> {
        let cached = self.explorer_tray_hwnd();
        if self.is_valid_explorer_tray(cached) {
            return Some(cached);
        }
        if let Some(h) = find_explorer_shell_tray(self.own_pid) {
            if h != self.proxy_hwnd {
                self.set_explorer_tray_hwnd(h);
                self.mirror_props_from(h);
                return Some(h);
            }
        }
        self.set_explorer_tray_hwnd(HWND::default());
        self.clear_mirrored_props();
        None
    }

    fn sync_explorer_props(&self) {
        if let Some(tray) = self.resolve_explorer_tray() {
            self.mirror_props_from(tray);
        }
    }

    fn ensure_topmost(&self) {
        unsafe {
            let _ = SetWindowPos(
                self.proxy_hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            );
        }
    }

    fn ensure_topmost_if_needed(&self) -> bool {
        unsafe {
            let top = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).unwrap_or_default();
            let was_stolen = !top.is_invalid() && top != self.proxy_hwnd;
            if was_stolen {
                self.ensure_topmost();
            }
            let tb_prop = GetPropW(self.proxy_hwnd, w!("TaskbandHWND"));
            let tb_stale = tb_prop.is_invalid() || !IsWindow(HWND(tb_prop.0)).as_bool();
            if tb_stale {
                self.sync_explorer_props();
            }
            was_stolen
        }
    }

    fn explorer_identity_changed(&self) -> bool {
        let cached = self.explorer_tray_hwnd();
        if !self.is_valid_explorer_tray(cached) {
            return true;
        }
        if let Some(live) = find_explorer_shell_tray(self.own_pid) {
            if live != cached {
                return true;
            }
        }
        false
    }

    fn is_self_broadcast_active(&self) -> bool {
        let within_window = self
            .last_self_broadcast
            .lock()
            .ok()
            .and_then(|g| *g)
            .map(|t| t.elapsed() < Duration::from_millis(2000))
            .unwrap_or(false);
        if !within_window {
            return false;
        }
        // Never swallow a genuine Explorer crash+restart that happened during our 2s discovery window!
        !self.explorer_identity_changed()
    }

    fn request_refresh(&self) {
        if let Ok(mut g) = self.last_self_broadcast.lock() {
            *g = Some(Instant::now());
        }
        self.ensure_topmost();
        unsafe {
            let msg = if self.taskbar_created_msg != 0 {
                self.taskbar_created_msg
            } else {
                RegisterWindowMessageW(w!("TaskbarCreated"))
            };
            if msg != 0 {
                let _ = SendNotifyMessageW(HWND_BROADCAST, msg, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn is_explorer_backed_off(&self, now: Instant) -> bool {
        self.explorer_backoff_until
            .lock()
            .ok()
            .and_then(|g| *g)
            .is_some_and(|until| now < until)
    }

    fn record_explorer_timeout(&self, now: Instant) {
        let count = self
            .consecutive_explorer_timeouts
            .fetch_add(1, Ordering::AcqRel)
            + 1;
        if count >= EXPLORER_TIMEOUT_BACKOFF_THRESHOLD {
            if let Ok(mut g) = self.explorer_backoff_until.lock() {
                *g = Some(now + EXPLORER_TIMEOUT_BACKOFF);
            }
        }
    }

    fn clear_explorer_timeout(&self) {
        self.consecutive_explorer_timeouts.store(0, Ordering::Release);
        if let Ok(mut g) = self.explorer_backoff_until.lock() {
            *g = None;
        }
    }

    fn on_explorer_restarted(&self) {
        self.clear_explorer_timeout();
        if let Some(h) = find_explorer_shell_tray(self.own_pid) {
            if h != self.proxy_hwnd {
                self.set_explorer_tray_hwnd(h);
                self.mirror_props_from(h);
            }
        } else {
            self.set_explorer_tray_hwnd(HWND::default());
            self.clear_mirrored_props();
        }
        self.ensure_topmost();
    }

    fn clear_mutation_log_if_idle(&self) {
        if let Ok(mut st) = self.store.lock() {
            if self.copy_data_depth.load(Ordering::Acquire) == 0 {
                st.key_mutation_seq.clear();
                st.guid_mutation_seq.clear();
            }
        }
    }

    fn has_conflicting_mutation_since(
        &self,
        since_seq: u64,
        target_hwnd: HWND,
        uid: u32,
        guid: Option<GUID>,
        snapshot_key: Option<TrayIconId>,
    ) -> bool {
        let Ok(st) = self.store.lock() else {
            return false;
        };
        let incoming_key = TrayIconId {
            hwnd_raw: target_hwnd.0 as isize,
            uid,
        };
        st.has_conflicting_mutation_since(since_seq, incoming_key, guid, snapshot_key)
    }

    fn prune_dead_icons(&self) -> bool {
        let Ok(mut st) = self.store.lock() else {
            return false;
        };
        let before = st.items.len();
        st.items
            .retain(|_, item| unsafe { IsWindow(item.target_hwnd).as_bool() });
        let changed = st.items.len() != before;
        if changed {
            let TrayStore {
                ref items,
                ref mut last_anchor_rects,
                ref mut blink_trackers,
                ref mut last_icon_hashes,
                ref mut fallback_icon_in_flight,
                ref mut replay_requested_at,
                ref mut locally_hosted,
                ..
            } = *st;
            last_anchor_rects.retain(|k, _| items.contains_key(k));
            blink_trackers.retain(|k, _| items.contains_key(k));
            last_icon_hashes.retain(|k, _| items.contains_key(k));
            fallback_icon_in_flight.retain(|k| items.contains_key(k));
            locally_hosted.retain(|k| items.contains_key(k));
            replay_requested_at.retain(|&h, _| unsafe { IsWindow(HWND(h as *mut _)).as_bool() });
        }
        if self.copy_data_depth.load(Ordering::Acquire) == 0 {
            st.key_mutation_seq.clear();
            st.guid_mutation_seq.clear();
        }
        changed
    }

    /// Clears transient blank-frame blink dimming immediately when the user clicks a tray icon.
    pub fn clear_blink_for_tray(&self, id: TrayIconId) {
        if let Ok(mut st) = self.store.lock() {
            if let Some(item) = st.items.get_mut(&id) {
                item.blink_dimmed = false;
            }
        }
    }

    pub fn take_alert_events(&self) -> Vec<TrayAlertEvent> {
        let Ok(mut st) = self.store.lock() else {
            return Vec::new();
        };
        std::mem::take(&mut st.pending_alerts)
    }

    pub fn find_tray_id_for_exe(&self, exe_lower: &str) -> Option<TrayIconId> {
        let st = self.store.lock().ok()?;
        st.items
            .values()
            .find(|it| {
                !it.hidden
                    && it
                        .exe_path
                        .as_ref()
                        .map(|p| p.to_string_lossy().to_lowercase() == exe_lower)
                        .unwrap_or(false)
            })
            .map(|it| it.id)
    }

    pub fn snapshot_visible_icons(&self) -> Vec<TrayIconItem> {
        // Drain any asynchronously extracted exe fallback icons on the UI thread (zero cross-thread
        // `TrayStore` lock contention and zero Shell COM inside `WM_COPYDATA`!)
        let ready = self
            .pending_fallback_icons
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default();
        if !ready.is_empty() {
            if let Ok(mut st) = self.store.lock() {
                for (icon_key, maybe_px) in ready {
                    st.fallback_icon_in_flight.remove(&icon_key);
                    let Some(px) = maybe_px else {
                        continue;
                    };
                    let next_ver = st.next_icon_ver.wrapping_add(1).max(1);
                    let mut bumped = false;
                    if let Some(entry) = st.items.get_mut(&icon_key) {
                        if entry.pixels.is_none() {
                            entry.last_valid_pixels = Some(px.clone());
                            entry.pixels = Some(px);
                            entry.icon_version = next_ver;
                            bumped = true;
                        }
                    }
                    if bumped {
                        st.next_icon_ver = next_ver;
                    }
                }
            }
        }
        self.prune_dead_icons();
        let Ok(st) = self.store.lock() else {
            return Vec::new();
        };
        let mut list: Vec<TrayIconItem> = st
            .items
            .values()
            .filter(|it| !it.hidden)
            .cloned()
            .collect();
        list.sort_by_key(|it| it.order_seq);
        list
    }

    pub fn set_icon_anchor_rect(&self, id: TrayIconId, rc: RECT) {
        if let Ok(mut st) = self.store.lock() {
            st.last_anchor_rects.insert(id, rc);
        }
    }

    /// Forwards an authentic 1:1 physical mouse event to the owning tray app matching real `explorer.exe`:
    /// - Re-asserts Z-rank #1 first so any `Shell_NotifyIconGetRect` (`dwData=3`) lands on our proxy.
    /// - Grants foreground permission via `AllowSetForegroundWindow` WITHOUT calling `SetForegroundWindow(target_hwnd)`
    ///   (avoids the cross-process async activation race that immediately closes WPF/Hardcodet/XAML/Qt popups!).
    /// - Delivers via `PostMessageW` (`InSendMessage() == FALSE`, FIFO-ordered, safe for modal menus & WPF capture).
    pub fn send_mouse_event(
        &self,
        id: TrayIconId,
        ev: TrayMouseEvent,
        anchor_rect: Option<RECT>,
    ) -> TrayClickResult {
        self.ensure_topmost_if_needed();
        if let Some(rc) = anchor_rect {
            self.set_icon_anchor_rect(id, rc);
        }
        let item = {
            let Ok(st) = self.store.lock() else {
                return TrayClickResult::DeadWindow;
            };
            st.items.get(&id).cloned()
        };
        let Some(item) = item else {
            return TrayClickResult::DeadWindow;
        };

        unsafe {
            if !IsWindow(item.target_hwnd).as_bool() {
                self.prune_dead_icons();
                return TrayClickResult::DeadWindow;
            }

            let msg_id = item.callback_msg;
            if !is_valid_tray_callback_msg(msg_id) {
                return TrayClickResult::Sent;
            }

            // Grant foreground activation permission to the owning app AND companion processes
            // (e.g. LZTray -> LegionZone, Electron/WinUI popup hosts). NEVER call SetForegroundWindow(target_hwnd)
            // directly here: the target app calls SetForegroundWindow on its own menu/popup HWND, and an async
            // SetForegroundWindow(hidden_sink_hwnd) steals focus right back from WPF/XAML/Qt popups and closes them!
            let mut target_pid: u32 = 0;
            GetWindowThreadProcessId(item.target_hwnd, Some(&mut target_pid));

            let fg = GetForegroundWindow();
            let mut fg_pid: u32 = 0;
            let fg_tid = if !fg.is_invalid() && !IsHungAppWindow(fg).as_bool() {
                GetWindowThreadProcessId(fg, Some(&mut fg_pid))
            } else {
                0
            };
            let cur_tid = GetCurrentThreadId();
            let attached = fg_pid != 0
                && fg_pid != self.own_pid
                && fg_tid != 0
                && fg_tid != cur_tid
                && AttachThreadInput(cur_tid, fg_tid, true).as_bool();

            if target_pid != 0 {
                let _ = AllowSetForegroundWindow(target_pid);
            }
            let _ = AllowSetForegroundWindow(ASFW_ANY);

            if attached {
                let _ = AttachThreadInput(cur_tid, fg_tid, false);
            }

            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);

            let deliver = |mouse_msg: u32| -> windows::core::Result<()> {
                let (wp, lp) = if item.version >= 4 {
                    let w = (((pt.y as i16) as u16 as usize) << 16)
                        | ((pt.x as i16) as u16 as usize);
                    let l = (((item.uid & 0xFFFF) as usize) << 16)
                        | ((mouse_msg & 0xFFFF) as usize);
                    (WPARAM(w), LPARAM(l as isize))
                } else {
                    (WPARAM(item.uid as usize), LPARAM(mouse_msg as isize))
                };
                // PostMessageW matches explorer.exe: FIFO-ordered, non-blocking, InSendMessage()==FALSE!
                PostMessageW(item.target_hwnd, msg_id, wp, lp)
            };

            let res = match ev {
                TrayMouseEvent::LeftDown => deliver(WM_LBUTTONDOWN),
                TrayMouseEvent::LeftUp => {
                    let r = deliver(WM_LBUTTONUP);
                    if item.version >= 4 {
                        let _ = deliver(NIN_SELECT);
                    }
                    r
                }
                TrayMouseEvent::LeftDoubleClick => deliver(WM_LBUTTONDBLCLK),
                TrayMouseEvent::RightDown => deliver(WM_RBUTTONDOWN),
                TrayMouseEvent::RightUp => {
                    let r = deliver(WM_RBUTTONUP);
                    if item.version >= 4 {
                        let _ = deliver(WM_CONTEXTMENU);
                    }
                    r
                }
            };

            if let Err(e) = res {
                let code = e.code().0 as u32;
                if code == 0x8007_0005 || code == 5 {
                    return TrayClickResult::ElevationBlocked;
                }
            }
            TrayClickResult::Sent
        }
    }

    fn handle_copy_data(&self, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let Some(guard) =
            DepthGuard::try_enter(&self.copy_data_depth, MAX_REENTRANT_COPY_DATA_DEPTH)
        else {
            return LRESULT(0);
        };
        struct MutationLogCleanup<'a> {
            guard: Option<DepthGuard<'a>>,
            inner: &'a TrayProxyInner,
        }
        impl Drop for MutationLogCleanup<'_> {
            fn drop(&mut self) {
                drop(self.guard.take());
                self.inner.clear_mutation_log_if_idle();
            }
        }
        let _cleanup = MutationLogCleanup {
            guard: Some(guard),
            inner: self,
        };

        let mut handled_rect_reply: Option<LRESULT> = None;
        let mut parsed_pkt: Option<ParsedTrayPacket> = None;
        let mut raw_bytes_len: usize = 0;
        let mut raw_bytes_ptr: *const u8 = std::ptr::null();
        let mut allow_explorer_forward = false;

        unsafe {
            let cds_ptr = lparam.0 as *const COPYDATASTRUCT;
            if !cds_ptr.is_null() {
                let cds = &*cds_ptr;
                // Only proxy recognized Shell_TrayWnd WM_COPYDATA protocols (0 = SHAppBarMessage,
                // 1 = Shell_NotifyIcon, 3 = Shell_NotifyIconGetRect); drop unknown dwData payloads
                // so lower-IL callers cannot use an elevated TrayProxy as an arbitrary WM_COPYDATA bridge.
                allow_explorer_forward = matches!(cds.dwData, 0 | 1 | 3);
                if !cds.lpData.is_null() && cds.cbData > 0 {
                    let bytes = std::slice::from_raw_parts(
                        cds.lpData as *const u8,
                        cds.cbData as usize,
                    );
                    match cds.dwData {
                        1 => {
                            if let Some(pkt) = parse_shell_tray_data(bytes) {
                                if pkt.nim == NIM_ADD && bytes.len() <= MAX_SHELL_TRAY_PROBE_BYTES {
                                    raw_bytes_ptr = bytes.as_ptr();
                                    raw_bytes_len = bytes.len();
                                }
                                parsed_pkt = Some(pkt);
                            }
                        }
                        3 => {
                            // Shell_NotifyIconGetRect query (`SHELLTRAYICONPOSITION`, 40 bytes)
                            handled_rect_reply = self.try_answer_icon_rect(bytes);
                        }
                        _ => {}
                    }
                }
            }

            // If we already answered a read-only `Shell_NotifyIconGetRect` query (`dwData=3`),
            // return our reply directly without needlessly waking Explorer!
            if let Some(reply) = handled_rect_reply {
                return reply;
            }
            if !allow_explorer_forward {
                return LRESULT(0);
            }

            let has_valid_target = parsed_pkt
                .as_ref()
                .is_some_and(|pkt| !pkt.target_hwnd.is_invalid() || pkt.guid.is_some());

            // Resolve process metadata and exclusion filtering BEFORE extracting `HICON` pixels
            // or copying `WM_COPYDATA` payloads for `NIM_MODIFY` probes.
            let (pre_proc_name, pre_exe_path, target_hwnd_live) = if has_valid_target {
                parsed_pkt
                    .as_ref()
                    .map(|pkt| {
                        if !pkt.target_hwnd.is_invalid() {
                            let live = IsWindow(pkt.target_hwnd).as_bool();
                            let (pn, ep) = query_window_process_info(pkt.target_hwnd);
                            (pn, ep, live)
                        } else {
                            (String::new(), None, false)
                        }
                    })
                    .unwrap_or((String::new(), None, false))
            } else {
                (String::new(), None, false)
            };
            let pre_proc_lower = pre_proc_name.to_lowercase();
            let is_excluded = is_excluded_tray_process(&pre_proc_lower);

            // Synchronously capture `HICON` pixels ONLY for non-excluded valid packets BEFORE
            // forwarding / returning `WM_COPYDATA` (the sender may call `DestroyIcon` on return!).
            let pre_extracted = if has_valid_target && !is_excluded {
                parsed_pkt.as_ref().and_then(|pkt| {
                    if (pkt.flags & NIF_ICON) != 0 && !pkt.hicon.is_invalid() {
                        icon_loader::pixels_from_hicon(pkt.hicon)
                    } else {
                        None
                    }
                })
            } else {
                None
            };
            let snap = if has_valid_target && !is_excluded {
                parsed_pkt
                    .as_ref()
                    .map(|pkt| {
                        self.tracked_icon_snapshot(
                            pkt.target_hwnd,
                            pkt.uid,
                            pkt.guid,
                            pre_exe_path.as_deref(),
                            &pre_proc_lower,
                            target_hwnd_live,
                        )
                    })
                    .unwrap_or(TrackedIconSnapshot {
                        already_tracked: false,
                        was_locally_hosted: false,
                        needs_full_add: false,
                        guid_conflict: false,
                        matched_key: None,
                        mutation_seq: 0,
                    })
            } else {
                TrackedIconSnapshot {
                    already_tracked: false,
                    was_locally_hosted: false,
                    needs_full_add: false,
                    guid_conflict: false,
                    matched_key: None,
                    mutation_seq: 0,
                }
            };

            // Copy at most `MAX_SHELL_TRAY_PROBE_BYTES` once when a `NIM_MODIFY` probe may be needed.
            let mut raw_bytes_copy = if has_valid_target
                && !is_excluded
                && !snap.guid_conflict
                && !raw_bytes_ptr.is_null()
                && raw_bytes_len > 0
                && raw_bytes_len <= MAX_SHELL_TRAY_PROBE_BYTES
                && (!snap.already_tracked || (snap.needs_full_add && !snap.was_locally_hosted))
            {
                Some(std::slice::from_raw_parts(raw_bytes_ptr, raw_bytes_len).to_vec())
            } else {
                None
            };

            // Always forward transparently to verified real Explorer Shell_TrayWnd so native state stays synced,
            // backing off briefly after repeated timeouts to avoid stacking UI freezes when Explorer hangs.
            let explorer_tray = self.resolve_explorer_tray();
            let mut fwd_res = 0usize;
            let mut fwd_sent = false;
            if let Some(tray) = explorer_tray {
                let now = Instant::now();
                if !self.is_explorer_backed_off(now) {
                    fwd_sent = SendMessageTimeoutW(
                        tray,
                        WM_COPYDATA,
                        wparam,
                        lparam,
                        SMTO_ABORTIFHUNG,
                        80,
                        Some(&mut fwd_res),
                    )
                    .0 != 0;
                    if fwd_sent {
                        self.clear_explorer_timeout();
                    } else if self.is_valid_explorer_tray(tray) {
                        self.record_explorer_timeout(Instant::now());
                    }
                }
            }

            if !has_valid_target || is_excluded {
                return LRESULT(fwd_res as isize);
            }

            let Some(pkt) = parsed_pkt else {
                return LRESULT(fwd_res as isize);
            };

            // If a re-entrant packet mutated or deleted this exact `(hwnd, uid)` or `GUID` while
            // we were waiting on Explorer, do NOT probe, adopt, or commit using our stale snapshot.
            if self.has_conflicting_mutation_since(
                snap.mutation_seq,
                pkt.target_hwnd,
                pkt.uid,
                pkt.guid,
                snap.matched_key,
            ) {
                return LRESULT(fwd_res as isize);
            }

            let mut explorer_accepted = fwd_sent && fwd_res != 0;

            // If an untracked or half-tracked (`needs_full_add`) app replayed `NIM_ADD` and real
            // Explorer returned 0 only because Explorer ALREADY holds that icon, probe real
            // Explorer with `NIM_MODIFY` first so Explorer stays synced in place (reusing the
            // single bounded probe buffer with an in-place opcode patch).
            if should_probe_nim_modify(
                explorer_accepted,
                fwd_sent,
                pkt.nim,
                snap.already_tracked,
                snap.was_locally_hosted,
                snap.needs_full_add,
                snap.guid_conflict,
            ) {
                if let (Some(tray), Some(patched)) = (explorer_tray, raw_bytes_copy.as_mut()) {
                    let now = Instant::now();
                    if !self.is_explorer_backed_off(now)
                        && patch_shell_tray_nim_in_place(patched, NIM_MODIFY)
                    {
                        let mod_cds = COPYDATASTRUCT {
                            dwData: 1,
                            cbData: patched.len() as u32,
                            lpData: patched.as_mut_ptr() as *mut _,
                        };
                        let mut mod_res = 0usize;
                        let mod_sent = SendMessageTimeoutW(
                            tray,
                            WM_COPYDATA,
                            wparam,
                            LPARAM(&mod_cds as *const COPYDATASTRUCT as isize),
                            SMTO_ABORTIFHUNG,
                            80,
                            Some(&mut mod_res),
                        )
                        .0 != 0;
                        if mod_sent {
                            self.clear_explorer_timeout();
                            if mod_res != 0 {
                                fwd_res = mod_res;
                                explorer_accepted = true;
                            }
                        } else if self.is_valid_explorer_tray(tray) {
                            self.record_explorer_timeout(Instant::now());
                        }
                    }
                }
            }

            if self.has_conflicting_mutation_since(
                snap.mutation_seq,
                pkt.target_hwnd,
                pkt.uid,
                pkt.guid,
                snap.matched_key,
            ) {
                return LRESULT(fwd_res as isize);
            }

            // Local-host fallback when real Explorer is broken / rejects valid third-party tray
            // icons (e.g. post-restart Windows 11 `Shell_TrayWnd` returning E_FAIL to Wallpaper
            // Engine or WeChat 4.0 after HWND/GUID recreation):
            // - Never override a legitimate cross-EXE GUID conflict.
            // - Valid untracked `NIM_ADD`: DeskPad adopts & hosts the icon locally (`fwd_res = 1`)
            //   so apps like WeChat are never dropped and Wallpaper Engine stops its 1s retry loop!
            // - Subsequent `NIM_MODIFY` / `NIM_SETVERSION` / `NIM_DELETE` for a locally-hosted
            //   icon also return `1` so the app completes setup cleanly without tearing down.
            let mut adopted_locally = false;
            if fwd_res == 0 && !snap.guid_conflict {
                match pkt.nim {
                    NIM_ADD => {
                        let can_adopt = is_adoptable_nim_add(
                            &pkt,
                            target_hwnd_live,
                            pre_extracted.is_some(),
                            &pre_proc_lower,
                            snap.guid_conflict,
                        );
                        let (reply_one, adopt_here) = classify_rejected_nim_add(
                            snap.already_tracked,
                            snap.was_locally_hosted,
                            snap.needs_full_add,
                            fwd_sent,
                            self.is_self_broadcast_active(),
                            can_adopt,
                        );
                        if reply_one {
                            fwd_res = 1;
                            adopted_locally = adopt_here;
                        }
                    }
                    NIM_MODIFY | NIM_SETVERSION | NIM_DELETE => {
                        if snap.was_locally_hosted || (!fwd_sent && snap.already_tracked) {
                            fwd_res = 1;
                            adopted_locally = pkt.nim != NIM_DELETE;
                        }
                    }
                    _ => {}
                }
            }

            // Never commit an Explorer-rejected `NIM_ADD`/`NIM_MODIFY`/`NIM_SETVERSION` (`fwd_res == 0`)
            // into `TrayStore` (eliminates ghost icon flash/jitter AND prevents lower-IL processes from
            // inserting spoofed entries via rejected `NIM_MODIFY`), and never apply a cross-EXE GUID
            // conflict that Explorer did not accept.
            if !(snap.guid_conflict && !explorer_accepted)
                && should_commit_tray_packet(pkt.nim, fwd_res, snap.already_tracked)
            {
                self.apply_tray_packet_with_context(
                    pkt,
                    pre_extracted,
                    pre_proc_name,
                    pre_exe_path,
                    adopted_locally,
                    explorer_accepted,
                    Some((snap.mutation_seq, snap.matched_key)),
                );
            }

            LRESULT(fwd_res as isize)
        }
    }

    fn tracked_icon_snapshot(
        &self,
        target_hwnd: HWND,
        uid: u32,
        guid: Option<GUID>,
        incoming_exe: Option<&Path>,
        incoming_proc: &str,
        incoming_hwnd_live: bool,
    ) -> TrackedIconSnapshot {
        let Ok(st) = self.store.lock() else {
            return TrackedIconSnapshot {
                already_tracked: false,
                was_locally_hosted: false,
                needs_full_add: false,
                guid_conflict: false,
                matched_key: None,
                mutation_seq: 0,
            };
        };
        let key = TrayIconId {
            hwnd_raw: target_hwnd.0 as isize,
            uid,
        };
        if let Some(it) = st.items.get(&key) {
            let needs_add = it.callback_msg == 0 || it.pixels.is_none();
            return TrackedIconSnapshot {
                already_tracked: true,
                was_locally_hosted: st.locally_hosted.contains(&key),
                needs_full_add: needs_add,
                guid_conflict: false,
                matched_key: Some(key),
                mutation_seq: st.mutation_seq,
            };
        }
        if let Some(g) = guid {
            if let Some((&k, it)) = st.items.iter().find(|(_, it)| it.guid == Some(g)) {
                let existing_live = unsafe { IsWindow(it.target_hwnd).as_bool() };
                let conflict = !target_hwnd.is_invalid()
                    && is_guid_conflict_with_existing(
                        it.exe_path.as_deref(),
                        &it.proc_name,
                        existing_live,
                        incoming_exe,
                        incoming_proc,
                        incoming_hwnd_live,
                    );
                let needs_add = it.callback_msg == 0 || it.pixels.is_none();
                return TrackedIconSnapshot {
                    already_tracked: !conflict,
                    was_locally_hosted: !conflict && st.locally_hosted.contains(&k),
                    needs_full_add: !conflict && needs_add,
                    guid_conflict: conflict,
                    matched_key: Some(k),
                    mutation_seq: st.mutation_seq,
                };
            }
        }
        TrackedIconSnapshot {
            already_tracked: false,
            was_locally_hosted: false,
            needs_full_add: false,
            guid_conflict: false,
            matched_key: None,
            mutation_seq: st.mutation_seq,
        }
    }

    fn try_answer_icon_rect(&self, bytes: &[u8]) -> Option<LRESULT> {
        let q = parse_icon_rect_query(bytes)?;
        let st = self.store.lock().ok()?;

        // Per MSDN: if guidItem != GUID_NULL, look up by GUID first; otherwise by (hWnd, uID)
        let target_id = if let Some(g) = q.guid {
            st.items
                .iter()
                .find(|(_, it)| it.guid == Some(g))
                .map(|(&id, _)| id)
                .unwrap_or(TrayIconId {
                    hwnd_raw: q.hwnd_raw,
                    uid: q.uid,
                })
        } else {
            TrayIconId {
                hwnd_raw: q.hwnd_raw,
                uid: q.uid,
            }
        };

        let rc = *st.last_anchor_rects.get(&target_id)?;
        Some(encode_icon_rect_reply(q.msg_type, rc))
    }

    #[cfg(test)]
    fn apply_tray_packet(&self, pkt: ParsedTrayPacket) {
        let extracted_pixels = if (pkt.flags & NIF_ICON) != 0 && !pkt.hicon.is_invalid() {
            icon_loader::pixels_from_hicon(pkt.hicon)
        } else {
            None
        };
        let (proc_name, exe_path) = if !pkt.target_hwnd.is_invalid() {
            query_window_process_info(pkt.target_hwnd)
        } else {
            (String::new(), None)
        };
        self.apply_tray_packet_with_context(
            pkt,
            extracted_pixels,
            proc_name,
            exe_path,
            false,
            true,
            None,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_tray_packet_with_context(
        &self,
        pkt: ParsedTrayPacket,
        extracted_pixels: Option<IconPixels>,
        proc_name: String,
        exe_path: Option<PathBuf>,
        adopted_locally: bool,
        explorer_accepted: bool,
        expected_since_seq: Option<(u64, Option<TrayIconId>)>,
    ) {
        // MSDN allows `NIF_GUID` operations (`NIM_DELETE` / `NIM_MODIFY` / `NIM_SETVERSION`) to
        // identify an existing icon purely by `guidItem` even if `hWnd` is NULL.
        if pkt.target_hwnd.is_invalid() && pkt.guid.is_none() {
            return;
        }

        // Exclude Windows Explorer built-in status icons (Speaker/Battery/Clock/Network/Location) & DeskPad itself
        let proc_lower = proc_name.to_lowercase();
        if is_excluded_tray_process(&proc_lower) {
            return;
        }

        // Explicitly detect `NIF_ICON` with `hIcon == NULL`, which classic WeChat/QQ/Qt apps
        // send on the "off" half of a tray blink cycle!
        let is_null_icon_blink = (pkt.flags & NIF_ICON) != 0 && pkt.hicon.is_invalid();

        let mut changed = false;
        let mut fired_alert = false;
        let mut request_single_hwnd_replay: Option<HWND> = None;
        let mut async_fallback_icon_req: Option<(TrayIconId, PathBuf)> = None;
        if let Ok(mut st) = self.store.lock() {
            let incoming_key = TrayIconId {
                hwnd_raw: pkt.target_hwnd.0 as isize,
                uid: pkt.uid,
            };
            if let Some((since_seq, snapshot_key)) = expected_since_seq {
                if st.has_conflicting_mutation_since(since_seq, incoming_key, pkt.guid, snapshot_key)
                {
                    return;
                }
            }
            let guid_matched_key = if !st.items.contains_key(&incoming_key) {
                pkt.guid.and_then(|g| {
                    st.items
                        .iter()
                        .find(|(_, it)| it.guid == Some(g))
                        .map(|(&k, _)| k)
                })
            } else {
                None
            };

            // Enforce GUID ownership across ALL mutating operations (`NIM_ADD` / `NIM_MODIFY` /
            // `NIM_DELETE` / `NIM_SETVERSION`) whenever a non-NULL incoming HWND targets an
            // existing entry by `guidItem`. Legal `hWnd == NULL` GUID-only operations stay allowed.
            if matches!(pkt.nim, NIM_DELETE | NIM_SETVERSION | NIM_ADD | NIM_MODIFY) {
                if let Some(old_k) = guid_matched_key {
                    if !pkt.target_hwnd.is_invalid() && old_k != incoming_key {
                        if let Some(existing) = st.items.get(&old_k) {
                            let existing_live =
                                unsafe { IsWindow(existing.target_hwnd).as_bool() };
                            let incoming_live = unsafe { IsWindow(pkt.target_hwnd).as_bool() };
                            if is_guid_conflict_with_existing(
                                existing.exe_path.as_deref(),
                                &existing.proc_name,
                                existing_live,
                                exe_path.as_deref(),
                                &proc_lower,
                                incoming_live,
                            ) {
                                return;
                            }
                        }
                    }
                }
            }

            match pkt.nim {
                NIM_DELETE => {
                    let del_key = guid_matched_key.unwrap_or(incoming_key);
                    let removed_guid = if let Some(removed) = st.items.remove(&del_key) {
                        st.last_anchor_rects.remove(&del_key);
                        st.blink_trackers.remove(&del_key);
                        st.last_icon_hashes.remove(&del_key);
                        st.fallback_icon_in_flight.remove(&del_key);
                        st.locally_hosted.remove(&del_key);
                        changed = true;
                        removed.guid
                    } else {
                        None
                    };
                    st.record_mutation(&[del_key, incoming_key], &[pkt.guid, removed_guid]);
                }
                NIM_SETVERSION => {
                    let ver_key = guid_matched_key.unwrap_or(incoming_key);
                    let mut existing_guid = None;
                    if let Some(item) = st.items.get_mut(&ver_key) {
                        item.version = pkt.version;
                        existing_guid = item.guid;
                    }
                    if explorer_accepted {
                        st.locally_hosted.remove(&ver_key);
                    }
                    st.record_mutation(&[ver_key, incoming_key], &[pkt.guid, existing_guid]);
                }
                NIM_ADD | NIM_MODIFY => {
                    // If an app using `NIF_GUID` (e.g. Electron / Codex / Outlook / TranslucentTB)
                    // recreated its tray HWND or restarted before `prune_dead_icons()` ran, migrate
                    // the existing GUID entry to the NEW live `(target_hwnd, uid)` key ONLY when
                    // ownership matches (never let a different executable hijack a GUID!).
                    let key = if let Some(old_k) = guid_matched_key {
                        if !pkt.target_hwnd.is_invalid() && old_k != incoming_key {
                            if let Some(mut migrated) = st.items.remove(&old_k) {
                                migrated.id = incoming_key;
                                migrated.target_hwnd = pkt.target_hwnd;
                                migrated.uid = pkt.uid;
                                if !proc_name.is_empty() {
                                    migrated.proc_name = proc_name.clone();
                                }
                                if exe_path.is_some() {
                                    migrated.exe_path = exe_path.clone();
                                }
                                st.items.insert(incoming_key, migrated);
                            }
                            if let Some(rc) = st.last_anchor_rects.remove(&old_k) {
                                st.last_anchor_rects.insert(incoming_key, rc);
                            }
                            if let Some(tr) = st.blink_trackers.remove(&old_k) {
                                st.blink_trackers.insert(incoming_key, tr);
                            }
                            if let Some(lh) = st.last_icon_hashes.remove(&old_k) {
                                st.last_icon_hashes.insert(incoming_key, lh);
                            }
                            if st.locally_hosted.remove(&old_k) {
                                st.locally_hosted.insert(incoming_key);
                            }
                            incoming_key
                        } else {
                            old_k
                        }
                    } else {
                        if pkt.target_hwnd.is_invalid() {
                            return;
                        }
                        incoming_key
                    };

                    let is_new = !st.items.contains_key(&key);
                    if is_new {
                        st.next_seq += 1;
                    }
                    let seq = st.next_seq;
                    let next_ver = if extracted_pixels.is_some() {
                        st.next_icon_ver += 1;
                        st.next_icon_ver
                    } else {
                        0
                    };

                    let pin_key = if let Some(g) = pkt.guid {
                        format!("guid:{:?}", g)
                    } else {
                        let exe_id = exe_path
                            .as_ref()
                            .map(|p| p.to_string_lossy().to_lowercase())
                            .unwrap_or_else(|| proc_lower.clone());
                        format!("exe:{}|uid:{}", exe_id, pkt.uid)
                    };

                    let mut alert_triggered_here = false;
                    let mut alert_is_fresh_event = false;
                    let now = Instant::now();

                    let entry = st.items.entry(key).or_insert_with(|| TrayIconItem {
                        id: key,
                        pin_key,
                        target_hwnd: pkt.target_hwnd,
                        uid: pkt.uid,
                        callback_msg: 0,
                        version: 0,
                        guid: pkt.guid,
                        tooltip: String::new(),
                        proc_name: proc_name.clone(),
                        exe_path: exe_path.clone(),
                        hidden: false,
                        pixels: None,
                        last_valid_pixels: None,
                        blink_dimmed: false,
                        icon_version: 0,
                        order_seq: seq,
                    });

                    // Universal uVersion inference: many modern apps (Qt, WinUI, Electron, etc.)
                    // carry uVersion=3 or 4 directly inside NIM_ADD / NIM_MODIFY (or set NIF_SHOWTIP=0x80)
                    // without resending a separate NIM_SETVERSION after TaskbarCreated!
                    if (pkt.flags & NIF_INFO) == 0 && (pkt.version == 3 || pkt.version == 4) {
                        entry.version = pkt.version;
                    }
                    if (pkt.flags & NIF_SHOWTIP) != 0 && entry.version < 4 {
                        entry.version = 4;
                    }

                    if (pkt.flags & NIF_MESSAGE) != 0 && is_valid_tray_callback_msg(pkt.callback_msg) {
                        entry.callback_msg = pkt.callback_msg;
                    }
                    if (pkt.flags & NIF_GUID) != 0 && pkt.guid.is_some() {
                        entry.guid = pkt.guid;
                    }
                    let is_im_app = is_messaging_app_exe(&entry.proc_name, entry.exe_path.as_deref());
                    if (pkt.flags & NIF_TIP) != 0 {
                        if let Some(tip) = pkt.tooltip {
                            if !is_new
                                && is_im_app
                                && tip != entry.tooltip
                                && tooltip_indicates_unread(&tip)
                            {
                                alert_triggered_here = true;
                                alert_is_fresh_event = true;
                            }
                            entry.tooltip = tip;
                        }
                    }
                    if (pkt.flags & NIF_STATE) != 0 && (pkt.state_mask & NIS_HIDDEN) != 0 {
                        entry.hidden = (pkt.state & NIS_HIDDEN) != 0;
                    }

                    let mut icon_hash_for_blink: Option<u64> = None;
                    let mut new_non_blank_hash: Option<u64> = None;
                    if is_null_icon_blink {
                        // Classic messaging blink via `NIF_ICON` + `hIcon = NULL`!
                        if !is_new && entry.last_valid_pixels.is_some() {
                            alert_triggered_here = true;
                        }
                        entry.blink_dimmed = true;
                        icon_hash_for_blink = Some(0);
                        if entry.pixels.is_none() {
                            entry.pixels = entry.last_valid_pixels.clone();
                        }
                    } else if let Some(px) = extracted_pixels {
                        let blank = is_mostly_transparent(&px);
                        if blank {
                            // Classic messaging blink (WeChat / QQ / TIM / DingTalk swapping to blank HICON)!
                            if !is_new && entry.last_valid_pixels.is_some() {
                                alert_triggered_here = true;
                            }
                            entry.blink_dimmed = true;
                            icon_hash_for_blink = Some(0);
                            // Keep last valid non-blank bitmap loaded so TopBar/Flyout can dim-pulse it cleanly!
                            if entry.pixels.is_none() {
                                entry.pixels = entry.last_valid_pixels.clone();
                            }
                        } else {
                            let h = hash_icon_pixels(&px);
                            entry.blink_dimmed = false;
                            icon_hash_for_blink = Some(h);
                            new_non_blank_hash = Some(h);
                            entry.last_valid_pixels = Some(px.clone());
                            entry.pixels = Some(px);
                            entry.icon_version = next_ver;
                        }
                    } else if entry.pixels.is_none() {
                        // NEVER invoke Shell COM (`load_shortcut_icon`) while holding `self.store.lock()`
                        // inside `WM_COPYDATA` on the STA UI thread (causes permanent UI self-deadlock!).
                        if let Some(ref ep) = entry.exe_path {
                            async_fallback_icon_req = Some((key, ep.clone()));
                        }
                    }

                    // Balloon tip notification (NIF_INFO with non-empty szInfo or szInfoTitle)
                    if pkt.has_balloon_info {
                        alert_triggered_here = true;
                        alert_is_fresh_event = true;
                    }

                    let need_replay = is_new
                        && pkt.nim == NIM_MODIFY
                        && entry.callback_msg == 0
                        && !entry.target_hwnd.is_invalid();
                    let replay_hwnd = entry.target_hwnd;

                    let alert_snapshot = (
                        entry.id,
                        entry.pin_key.clone(),
                        entry.exe_path.clone(),
                        entry.hidden,
                    );

                    // Catch static unread-badge icon swaps (WeChat 4.0 / QQ NT / Telegram / Discord /
                    // Feishu switching from normal icon -> red-dot icon ONCE without blinking!)
                    if let Some(h) = new_non_blank_hash {
                        let prev_h = st.last_icon_hashes.insert(key, h);
                        if !is_new
                            && pkt.nim == NIM_MODIFY
                            && is_im_app
                            && prev_h.is_some()
                            && prev_h != Some(h)
                        {
                            alert_triggered_here = true;
                            let is_repeating_blink = st
                                .blink_trackers
                                .get(&key)
                                .map(|tr| tr.recently_saw_hash(h, now))
                                .unwrap_or(false);
                            if !is_repeating_blink {
                                alert_is_fresh_event = true;
                            }
                        }
                    }

                    // Always feed `BlinkTracker` (even on `is_new`!) so apps already mid-blink when
                    // DeskPad starts are detected on their very first subsequent blink cycle!
                    if let Some(h) = icon_hash_for_blink {
                        let tracker = st.blink_trackers.entry(key).or_default();
                        if tracker.record_and_check_pingpong(h, now) && pkt.nim == NIM_MODIFY {
                            alert_triggered_here = true;
                        }
                    }

                    // If we only caught a `NIM_MODIFY` without having seen its initial `NIM_ADD`,
                    // politely send `TaskbarCreated` to THAT single HWND (debounced) so it replays
                    // its full `NIM_ADD` (`callback_msg` + `HICON` + `tooltip`) with zero flicker to other apps!
                    if need_replay {
                        let raw_h = replay_hwnd.0 as isize;
                        let can_replay = st
                            .replay_requested_at
                            .get(&raw_h)
                            .map(|t| now.duration_since(*t) >= Duration::from_secs(5))
                            .unwrap_or(true);
                        if can_replay {
                            st.replay_requested_at.insert(raw_h, now);
                            request_single_hwnd_replay = Some(replay_hwnd);
                        }
                    }

                    if let Some((icon_key, _)) = async_fallback_icon_req.as_ref() {
                        if !st.fallback_icon_in_flight.insert(*icon_key) {
                            async_fallback_icon_req = None;
                        }
                    }

                    if alert_triggered_here && !alert_snapshot.3 {
                        if st.pending_alerts.len() >= MAX_PENDING_ALERTS {
                            let excess = st.pending_alerts.len() + 1 - MAX_PENDING_ALERTS;
                            st.pending_alerts.drain(0..excess);
                        }
                        st.pending_alerts.push(TrayAlertEvent {
                            id: alert_snapshot.0,
                            pin_key: alert_snapshot.1,
                            exe_path: alert_snapshot.2,
                            is_fresh_event: alert_is_fresh_event,
                        });
                        fired_alert = true;
                    }

                    if adopted_locally {
                        st.locally_hosted.insert(key);
                    } else if explorer_accepted {
                        st.locally_hosted.remove(&key);
                    }

                    let mut keys_to_bump = vec![key];
                    if let Some(old_k) = guid_matched_key {
                        if old_k != key {
                            keys_to_bump.push(old_k);
                        }
                    }
                    let entry_guid = st.items.get(&key).and_then(|it| it.guid);
                    st.record_mutation(&keys_to_bump, &[pkt.guid, entry_guid]);

                    changed = true;
                }
                _ => {}
            }
        }

        if let Some((icon_key, exe_path)) = async_fallback_icon_req {
            let pending_q = Arc::clone(&self.pending_fallback_icons);
            let notify_raw = self.notify_hwnd.0 as isize;
            if std::thread::Builder::new()
                .name("deskpad-tray-fallback-icon".to_string())
                .spawn(move || {
                    struct FallbackDone {
                        q: Arc<Mutex<Vec<(TrayIconId, Option<IconPixels>)>>>,
                        key: TrayIconId,
                        result: Option<IconPixels>,
                        notify_raw: isize,
                    }
                    impl Drop for FallbackDone {
                        fn drop(&mut self) {
                            if let Ok(mut q) = self.q.lock() {
                                q.push((self.key, self.result.take()));
                            }
                            if self.notify_raw != 0 {
                                unsafe {
                                    let _ = PostMessageW(
                                        HWND(self.notify_raw as *mut _),
                                        WM_TRAY_ICONS_CHANGED,
                                        WPARAM(0),
                                        LPARAM(0),
                                    );
                                }
                            }
                        }
                    }
                    let mut done = FallbackDone {
                        q: pending_q,
                        key: icon_key,
                        result: None,
                        notify_raw,
                    };
                    let _com = crate::core::win32_util::ComGuard::init_sta();
                    done.result = Some(icon_loader::load_shortcut_icon(
                        &exe_path,
                        &IconSource::TargetPath(exe_path.clone()),
                    ));
                })
                .is_err()
            {
                if let Ok(mut st) = self.store.lock() {
                    st.fallback_icon_in_flight.remove(&icon_key);
                }
            }
        }

        if let Some(target) = request_single_hwnd_replay {
            unsafe {
                let tc = if self.taskbar_created_msg != 0 {
                    self.taskbar_created_msg
                } else {
                    RegisterWindowMessageW(w!("TaskbarCreated"))
                };
                if tc != 0 && IsWindow(target).as_bool() {
                    let _ = SendNotifyMessageW(target, tc, WPARAM(0), LPARAM(0));
                }
            }
        }

        if changed && !self.notify_hwnd.is_invalid() {
            unsafe {
                let _ = PostMessageW(self.notify_hwnd, WM_TRAY_ICONS_CHANGED, WPARAM(0), LPARAM(0));
            }
        }
        if fired_alert && !self.notify_hwnd.is_invalid() {
            unsafe {
                let _ = PostMessageW(self.notify_hwnd, WM_TRAY_ALERT, WPARAM(0), LPARAM(0));
            }
        }
    }

    /// Transparently forwards any `WM_USER..=0xFFFF` or `WM_COMMAND` message sent to `Shell_TrayWnd`
    /// by Windows shell DLLs / third-party apps straight to real Explorer's `Shell_TrayWnd`
    /// (skipping broadcast `TaskbarCreated` which Explorer already receives directly).
    fn forward_shell_message(&self, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if self.taskbar_created_msg != 0 && msg == self.taskbar_created_msg {
            return LRESULT(0);
        }
        let Some(_guard) = DepthGuard::try_enter(&self.forward_depth, MAX_REENTRANT_FORWARD_DEPTH)
        else {
            return LRESULT(0);
        };

        let now = Instant::now();
        if self.is_explorer_backed_off(now) {
            return LRESULT(0);
        }

        unsafe {
            let Some(tray) = self.resolve_explorer_tray() else {
                return LRESULT(0);
            };
            let mut fwd_res = 0usize;
            let sent = SendMessageTimeoutW(
                tray,
                msg,
                wparam,
                lparam,
                SMTO_ABORTIFHUNG,
                250,
                Some(&mut fwd_res),
            )
            .0 != 0;
            if sent {
                self.clear_explorer_timeout();
            } else if self.is_valid_explorer_tray(tray) {
                self.record_explorer_timeout(Instant::now());
            }
            LRESULT(fwd_res as isize)
        }
    }
}

impl Drop for TrayProxy {
    fn drop(&mut self) {
        let mut hosted_targets: Vec<isize> = Vec::new();
        if let Ok(st) = self.inner.store.lock() {
            for id in &st.locally_hosted {
                if let Some(it) = st.items.get(id) {
                    let raw = it.target_hwnd.0 as isize;
                    if raw != 0
                        && raw != self.proxy_hwnd.0 as isize
                        && !hosted_targets.contains(&raw)
                    {
                        hosted_targets.push(raw);
                    }
                }
            }
        }
        unsafe {
            crate::core::win32_util::unbind_wnd_arc::<TrayProxyInner>(self.proxy_hwnd);
            if !self.inner.child_notify_hwnd.is_invalid() {
                let _ = DestroyWindow(self.inner.child_notify_hwnd);
            }
            if !self.proxy_hwnd.is_invalid() {
                for &prop in MIRRORED_TRAY_PROPS {
                    let _ = RemovePropW(self.proxy_hwnd, prop);
                }
                let _ = DestroyWindow(self.proxy_hwnd);
                self.proxy_hwnd = HWND::default();
            }
            if let Ok(hinst) = GetModuleHandleW(None) {
                let _ = UnregisterClassW(w!("TrayNotifyWnd"), hinst);
                let _ = UnregisterClassW(w!("Shell_TrayWnd"), hinst);
            }
            // Give any locally-hosted third-party icons an immediate targeted chance to re-register
            // with native Explorer now that our proxy `Shell_TrayWnd` is gone. Skip in unit tests
            // so test fixtures never poke live desktop apps.
            if !cfg!(test)
                && !hosted_targets.is_empty()
                && find_explorer_shell_tray(self.inner.own_pid).is_some()
            {
                let tc = if self.inner.taskbar_created_msg != 0 {
                    self.inner.taskbar_created_msg
                } else {
                    RegisterWindowMessageW(w!("TaskbarCreated"))
                };
                if tc != 0 {
                    for raw in hosted_targets {
                        let target = HWND(raw as *mut _);
                        if IsWindow(target).as_bool() {
                            let _ = SendNotifyMessageW(target, tc, WPARAM(0), LPARAM(0));
                        }
                    }
                }
            }
        }
    }
}

unsafe extern "system" fn child_def_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

#[inline]
fn is_forwardable_shell_msg(msg: u32) -> bool {
    msg == WM_COMMAND || (msg >= WM_USER && msg < WM_APP)
}

#[inline]
fn is_excluded_tray_process(proc_lower: &str) -> bool {
    matches!(
        proc_lower,
        "explorer"
            | "shellexperiencehost"
            | "locationnotificationwindows"
            | "deskpad"
            | "sihost"
            | "textinputhost"
    )
}

/// Returns `true` when two tray registrations sharing a `guidItem` belong to incompatible
/// executables (legitimate cross-EXE GUID collision — must never migrate or adopt locally!).
fn is_guid_conflict_with_existing(
    existing_exe: Option<&Path>,
    existing_proc: &str,
    existing_hwnd_live: bool,
    incoming_exe: Option<&Path>,
    incoming_proc: &str,
    incoming_hwnd_live: bool,
) -> bool {
    if let (Some(ex), Some(inc)) = (existing_exe, incoming_exe) {
        let ex_s = ex.to_string_lossy().to_ascii_lowercase();
        let inc_s = inc.to_string_lossy().to_ascii_lowercase();
        if ex_s == inc_s {
            return false;
        }
        let ex_name = ex.file_name().and_then(|n| n.to_str()).unwrap_or("");
        let inc_name = inc.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if !existing_hwnd_live && !ex_name.is_empty() && ex_name.eq_ignore_ascii_case(inc_name) {
            return false;
        }
        return true;
    }
    let ex_p = existing_proc.trim();
    let inc_p = incoming_proc.trim();
    if !ex_p.is_empty() && !inc_p.is_empty() && !ex_p.eq_ignore_ascii_case(inc_p) {
        return true;
    }
    // Conservatively block GUID takeover when the existing icon belongs to a live window with
    // a known executable/process name and a live non-NULL incoming window lacks identity
    // (e.g. `OpenProcess` denied on an elevated/protected process).
    if existing_hwnd_live
        && incoming_hwnd_live
        && (existing_exe.is_some() || !ex_p.is_empty())
        && incoming_exe.is_none()
        && inc_p.is_empty()
    {
        return true;
    }
    false
}

/// Evaluates how to handle a `NIM_ADD` packet that Explorer returned `0` for (or did not receive).
/// Returns `(should_reply_one, adopted_locally)`.
///
/// During DeskPad's startup `TaskbarCreated` discovery broadcast, healthy Explorer returns `0`
/// for icons it already holds: reply `1` so the app keeps its icon, without marking it
/// `locally_hosted` unless Explorer was unreachable or the icon needs local adoption/hosting.
#[inline]
fn classify_rejected_nim_add(
    already_tracked: bool,
    was_locally_hosted: bool,
    needs_full_add: bool,
    fwd_sent: bool,
    self_broadcast_active: bool,
    can_adopt: bool,
) -> (bool, bool) {
    let adopt_untracked = !already_tracked && can_adopt;
    let adopt_tracked =
        already_tracked && (!fwd_sent || was_locally_hosted || (needs_full_add && can_adopt));
    let adopt_locally = adopt_untracked || adopt_tracked;
    let reply_one = adopt_locally || (already_tracked && self_broadcast_active);
    (reply_one, adopt_locally)
}

/// Returns `true` when a rejected `NIM_ADD` should probe real Explorer with `NIM_MODIFY` first
/// (covers both untracked icons and half-tracked `needs_full_add` icons that are not locally hosted).
#[inline]
fn should_probe_nim_modify(
    explorer_accepted: bool,
    fwd_sent: bool,
    nim: u32,
    already_tracked: bool,
    was_locally_hosted: bool,
    needs_full_add: bool,
    guid_conflict: bool,
) -> bool {
    !explorer_accepted
        && fwd_sent
        && nim == NIM_ADD
        && !guid_conflict
        && (!already_tracked || (needs_full_add && !was_locally_hosted))
}

/// Returns `true` when an untracked `NIM_ADD` carries a live third-party window and valid icon
/// metadata (pixels, callback message, or tooltip) with no cross-EXE GUID conflict, making it safe
/// for DeskPad to host locally even when Explorer's `Shell_TrayWnd` temporarily returns `0 (E_FAIL)`.
fn is_adoptable_nim_add(
    pkt: &ParsedTrayPacket,
    target_hwnd_live: bool,
    has_icon_pixels: bool,
    proc_lower: &str,
    guid_conflict: bool,
) -> bool {
    if pkt.nim != NIM_ADD
        || !target_hwnd_live
        || guid_conflict
        || is_excluded_tray_process(proc_lower)
    {
        return false;
    }
    let has_callback = (pkt.flags & NIF_MESSAGE) != 0 && pkt.callback_msg != 0;
    let has_tip = (pkt.flags & NIF_TIP) != 0
        && pkt
            .tooltip
            .as_deref()
            .map(|t| !t.trim().is_empty())
            .unwrap_or(false);
    has_icon_pixels || has_callback || has_tip
}

/// Returns `true` when `TrayProxy` should commit a parsed `SHELLTRAYDATA` packet into its local
/// `TrayStore`. A rejected `NIM_ADD` (`final_res == 0`) must NEVER be added locally because the
/// Accepts only user-defined / registered Win32 message IDs (`WM_USER..=0xFFFF`) for tray icon
/// click callbacks, blocking system messages (`0x0001..0x0400` such as `WM_CLOSE`, `WM_COMMAND`,
/// `WM_SYSCOMMAND`) so lower-IL apps cannot abuse an elevated `TrayProxy` for cross-IL injection.
#[inline]
fn is_valid_tray_callback_msg(msg: u32) -> bool {
    (WM_USER..=0xFFFF).contains(&msg)
}

/// Decides whether a processed `SHELLTRAYDATA` packet should be committed to `TrayStore`.
/// Explorer-rejected (`final_res == 0`) `NIM_ADD`, `NIM_MODIFY`, and `NIM_SETVERSION` packets
/// (after any legitimate local-host adoption has already promoted `final_res` to `1`) MUST NOT
/// be committed into `TrayStore`; `NIM_DELETE` may still clean up an already-tracked icon.
#[inline]
fn should_commit_tray_packet(nim: u32, final_res: usize, already_tracked: bool) -> bool {
    match nim {
        NIM_ADD | NIM_MODIFY | NIM_SETVERSION => final_res != 0,
        NIM_DELETE => final_res != 0 || already_tracked,
        _ => false,
    }
}

/// Patches `dwMessage` (`bytes[4..8]`) of a bounded, valid `SHELLTRAYDATA` buffer in place.
fn patch_shell_tray_nim_in_place(bytes: &mut [u8], new_nim: u32) -> bool {
    if bytes.len() < 12
        || bytes.len() > MAX_SHELL_TRAY_PROBE_BYTES
        || read_u32_le(bytes, 0) != Some(SHELLTRAYDATA_SIGNATURE)
    {
        return false;
    }
    bytes[4..8].copy_from_slice(&new_nim.to_le_bytes());
    true
}

/// Returns a copy of a valid, bounded `SHELLTRAYDATA` buffer with its `dwMessage` (`bytes[4..8]`)
/// patched to `new_nim` (used to probe real Explorer with `NIM_MODIFY` when a `NIM_ADD` replay returned 0).
#[cfg(test)]
fn patch_shell_tray_nim(bytes: &[u8], new_nim: u32) -> Option<Vec<u8>> {
    if bytes.len() < 12
        || bytes.len() > MAX_SHELL_TRAY_PROBE_BYTES
        || read_u32_le(bytes, 0)? != SHELLTRAYDATA_SIGNATURE
    {
        return None;
    }
    let mut patched = bytes.to_vec();
    patch_shell_tray_nim_in_place(&mut patched, new_nim);
    Some(patched)
}

unsafe extern "system" fn proxy_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // Only forward `WM_COPYDATA`, `WM_COMMAND`, and private `Shell_TrayWnd` `WM_USER..WM_APP`
    // messages. NEVER re-forward `0xC000..=0xFFFF` registered broadcasts (`TaskbarButtonCreated`,
    // `SHELLHOOK`, etc.) which Windows already delivers to Explorer directly!
    if msg != WM_COPYDATA && !is_forwardable_shell_msg(msg) {
        return DefWindowProcW(hwnd, msg, wparam, lparam);
    }
    if let Some(proxy) = crate::core::win32_util::clone_wnd_arc::<TrayProxyInner>(hwnd) {
        if msg == WM_COPYDATA {
            return proxy.handle_copy_data(wparam, lparam);
        }
        return proxy.forward_shell_message(msg, wparam, lparam);
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

#[derive(Debug, PartialEq, Eq)]
struct IconRectQuery {
    msg_type: u32, // 1 = top-left (left, top), 2 = size (width, height)
    hwnd_raw: isize,
    uid: u32,
    guid: Option<GUID>,
}

/// Parses the exact 40-byte `WM_COPYDATA (dwData=3)` wire packet sent by `shell32.dll`'s
/// `Shell_NotifyIconGetRect` on Windows 10/11:
/// - `+0..4`: signature `0x34753423`
/// - `+4..8`: `msg_type` (`1` = top-left, `2` = width/height)
/// - `+8..12`: `cbSize` (`32`)
/// - `+12..16`: reserved padding (`0`)
/// - `+16..20`: 32-bit `hWnd`
/// - `+20..24`: `uID`
/// - `+24..40`: `guidItem` (16-byte GUID)
fn parse_icon_rect_query(bytes: &[u8]) -> Option<IconRectQuery> {
    if bytes.len() < 40 {
        return None;
    }
    if read_u32_le(bytes, 0)? != SHELLTRAYDATA_SIGNATURE {
        return None;
    }
    let msg_type = read_u32_le(bytes, 4)?;
    if msg_type != 1 && msg_type != 2 {
        return None;
    }
    let hwnd_raw = read_u32_le(bytes, 16)? as usize as isize;
    let uid = read_u32_le(bytes, 20)?;
    let g = read_guid(bytes, 24)?;
    let guid = if g == GUID::zeroed() { None } else { Some(g) };
    Some(IconRectQuery {
        msg_type,
        hwnd_raw,
        uid,
        guid,
    })
}

/// Encodes the exact `LRESULT` expected by `shell32.dll`'s `Shell_NotifyIconGetRect`:
/// - `msg_type == 1`: `MAKELONG(left, top)`
/// - `msg_type == 2`: `MAKELONG(width, height)` (`shell32` computes `right = left + width, bottom = top + height`!)
fn encode_icon_rect_reply(msg_type: u32, rc: RECT) -> LRESULT {
    let (lo, hi) = if msg_type == 1 {
        (rc.left, rc.top)
    } else {
        ((rc.right - rc.left).max(16), (rc.bottom - rc.top).max(16))
    };
    let packed = (((hi as i16) as u16 as isize) << 16) | ((lo as i16) as u16 as isize);
    LRESULT(packed)
}

/// Parses raw 32-bit wire `SHELLTRAYDATA` bytes sent by `shell32.dll` inside `WM_COPYDATA (dwData=1)`.
fn parse_shell_tray_data(buf: &[u8]) -> Option<ParsedTrayPacket> {
    if buf.len() < 32 {
        return None;
    }
    let sig = read_u32_le(buf, 0)?;
    if sig != SHELLTRAYDATA_SIGNATURE {
        return None;
    }
    let nim = read_u32_le(buf, 4)?;
    let cb_size = read_u32_le(buf, 8)?;
    // On 64-bit Windows, USER/GDI handles (`HWND` / `HICON`) transmitted as 32-bit wire fields
    // are unsigned zero-extended values (`ULongToHandle`), NEVER sign-extended! Sign-extending
    // handles with bit 31 set (>= 0x8000_0000) into 0xFFFF_FFFF_8xxx_xxxx breaks IsWindow & GetIconInfo!
    let hwnd_raw = read_u32_le(buf, 12)? as usize as isize;
    let uid = read_u32_le(buf, 16)?;
    let flags = read_u32_le(buf, 20)?;
    let callback_msg = read_u32_le(buf, 24)?;
    let hicon_raw = read_u32_le(buf, 28)? as usize as isize;

    let tooltip = if (flags & NIF_TIP) != 0 && buf.len() >= 32 + 128 {
        let max_chars = if cb_size >= 488 && buf.len() >= 32 + 256 {
            128
        } else {
            64
        };
        let slice = &buf[32..32 + max_chars * 2];
        let u16s: Vec<u16> = slice
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .take_while(|&w| w != 0)
            .collect();
        let cleaned = String::from_utf16_lossy(&u16s)
            .replace(['\r', '\n'], " ")
            .trim()
            .to_string();
        Some(cleaned)
    } else {
        None
    };

    let state = read_u32_le(buf, 288).unwrap_or(0);
    let state_mask = read_u32_le(buf, 292).unwrap_or(0);
    // szInfo[256] at buf[296..808], szInfoTitle[64] at buf[812..940]
    let has_balloon_info = if (flags & NIF_INFO) != 0 && buf.len() >= 808 {
        let info_non_empty = read_utf16_non_empty(&buf[296..808]);
        let title_non_empty = buf.len() >= 940 && read_utf16_non_empty(&buf[812..940]);
        info_non_empty || title_non_empty
    } else {
        false
    };
    let version = read_u32_le(buf, 808).unwrap_or(0);

    let guid = if (flags & NIF_GUID) != 0 && buf.len() >= 960 {
        let g = read_guid(buf, 944)?;
        if g == GUID::zeroed() { None } else { Some(g) }
    } else {
        None
    };

    Some(ParsedTrayPacket {
        nim,
        target_hwnd: HWND(hwnd_raw as *mut _),
        uid,
        flags,
        callback_msg,
        hicon: HICON(hicon_raw as *mut _),
        tooltip,
        has_balloon_info,
        state,
        state_mask,
        version,
        guid,
    })
}

fn read_utf16_non_empty(slice: &[u8]) -> bool {
    slice
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&w| w != 0)
        .any(|w| w != b' ' as u16 && w != b'\t' as u16 && w != b'\r' as u16 && w != b'\n' as u16)
}

/// Returns true if an icon bitmap is practically empty/transparent (used by WeChat/QQ/TIM tray blinks).
pub fn is_mostly_transparent(px: &IconPixels) -> bool {
    let total = (px.width as usize).saturating_mul(px.height as usize);
    if total == 0 || px.bgra.len() < total * 4 {
        return true;
    }
    let visible = px
        .bgra
        .chunks_exact(4)
        .filter(|p| p[3] >= 24)
        .count();
    visible * 50 < total // < 2% visible pixels -> blank flash icon
}

/// Fast FNV-1a hash of icon pixels for detecting 2-frame A↔B↔A↔B ping-pong blinks.
fn hash_icon_pixels(px: &IconPixels) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    h ^= px.width as u64;
    h = h.wrapping_mul(0x0100_0000_01b3);
    h ^= px.height as u64;
    h = h.wrapping_mul(0x0100_0000_01b3);
    // Stride by 4 bytes (or 8 for large icons) for <2µs hashing
    let step = if px.bgra.len() > 4096 { 8 } else { 4 };
    let mut i = 0;
    while i + 3 < px.bgra.len() {
        let word = u32::from_le_bytes([px.bgra[i], px.bgra[i + 1], px.bgra[i + 2], px.bgra[i + 3]]);
        h ^= word as u64;
        h = h.wrapping_mul(0x0100_0000_01b3);
        i += step;
    }
    h
}

/// Identifies mainstream chat/messaging applications whose tray icon changes or unread tooltips
/// reliably signify new messages (without false-triggering on Clash/VPN/hardware monitors).
fn is_messaging_app_exe(proc_name: &str, exe_path: Option<&Path>) -> bool {
    let stem = exe_path
        .and_then(|p| p.file_stem())
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(proc_name)
        .trim()
        .to_ascii_lowercase();
    matches!(
        stem.as_str(),
        "wechat"
            | "weixin"
            | "qq"
            | "qqnt"
            | "tim"
            | "feishu"
            | "lark"
            | "dingtalk"
            | "wxwork"
            | "wework"
            | "telegram"
            | "discord"
            | "slack"
            | "teams"
            | "ms-teams"
            | "whatsapp"
            | "line"
            | "kakaotalk"
            | "signal"
    )
}

/// Returns true when a messaging app's tray tooltip signals unread messages (e.g. `"微信 (3)"`,
/// `"QQ - 2条新消息"`, `"飞书 未读消息"`).
fn tooltip_indicates_unread(tip: &str) -> bool {
    let lower = tip.to_ascii_lowercase();
    if tip.contains("新消息")
        || tip.contains("未读")
        || tip.contains("条消息")
        || lower.contains("unread")
        || lower.contains("new message")
    {
        return true;
    }
    // Check parenthesized / bracketed non-zero unread badge count like `(1)` / `[3]` / `（2）`
    let chars: Vec<char> = tip.chars().collect();
    for i in 0..chars.len() {
        if matches!(chars[i], '(' | '[' | '（' | '【') {
            let mut j = i + 1;
            let mut val: u32 = 0;
            let mut has_digit = false;
            while j < chars.len() && chars[j].is_ascii_digit() {
                has_digit = true;
                val = val.saturating_mul(10).saturating_add(chars[j] as u32 - '0' as u32);
                j += 1;
            }
            if has_digit
                && val > 0
                && j < chars.len()
                && matches!(chars[j], ')' | ']' | '）' | '】' | '+')
            {
                return true;
            }
        }
    }
    false
}

fn read_guid(buf: &[u8], off: usize) -> Option<GUID> {
    if buf.len() < off + 16 {
        return None;
    }
    let d1 = read_u32_le(buf, off)?;
    let d2 = u16::from_le_bytes([buf[off + 4], buf[off + 5]]);
    let d3 = u16::from_le_bytes([buf[off + 6], buf[off + 7]]);
    let mut d4 = [0u8; 8];
    d4.copy_from_slice(&buf[off + 8..off + 16]);
    Some(GUID::from_values(d1, d2, d3, d4))
}

fn read_u32_le(buf: &[u8], off: usize) -> Option<u32> {
    let b = buf.get(off..off + 4)?;
    Some(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn find_explorer_shell_tray(own_pid: u32) -> Option<HWND> {
    struct Ctx {
        own_pid: u32,
        explorer_found: Option<HWND>,
        fallback_found: Option<HWND>,
    }
    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut Ctx);
        let mut cls = [0u16; 64];
        let len = GetClassNameW(hwnd, &mut cls) as usize;
        if len == 13 && String::from_utf16_lossy(&cls[..len]) == "Shell_TrayWnd" {
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid != 0 && pid != ctx.own_pid {
                let (proc_name, _) = query_window_process_info(hwnd);
                if proc_name.eq_ignore_ascii_case("explorer") {
                    ctx.explorer_found = Some(hwnd);
                    return BOOL(0);
                }
                if ctx.fallback_found.is_none() {
                    ctx.fallback_found = Some(hwnd);
                }
            }
        }
        BOOL(1)
    }
    let mut ctx = Ctx {
        own_pid,
        explorer_found: None,
        fallback_found: None,
    };
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut Ctx as isize));
    }
    ctx.explorer_found.or(ctx.fallback_found)
}

fn query_window_process_info(hwnd: HWND) -> (String, Option<PathBuf>) {
    unsafe {
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == 0 {
            return (String::new(), None);
        }
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return (String::new(), None);
        };
        let mut buf = vec![0u16; MAX_PATH as usize * 2];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if ok && len > 0 {
            let p = PathBuf::from(String::from_utf16_lossy(&buf[..len as usize]));
            let stem = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_string();
            (stem, Some(p))
        } else {
            (String::new(), None)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_shelltraydata_wire_packet_and_embedded_version_correctly() {
        let mut buf = vec![0u8; 964];
        buf[0..4].copy_from_slice(&SHELLTRAYDATA_SIGNATURE.to_le_bytes());
        buf[4..8].copy_from_slice(&NIM_ADD.to_le_bytes());
        buf[8..12].copy_from_slice(&956u32.to_le_bytes());
        buf[12..16].copy_from_slice(&0x1234i32.to_le_bytes());
        buf[16..20].copy_from_slice(&42u32.to_le_bytes());
        buf[20..24].copy_from_slice(&(NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP).to_le_bytes());
        buf[24..28].copy_from_slice(&0x8385u32.to_le_bytes());
        buf[28..32].copy_from_slice(&0x5678i32.to_le_bytes());
        buf[808..812].copy_from_slice(&4u32.to_le_bytes());

        let tip: Vec<u16> = "微信".encode_utf16().collect();
        for (i, w) in tip.iter().enumerate() {
            buf[32 + i * 2..32 + i * 2 + 2].copy_from_slice(&w.to_le_bytes());
        }

        let pkt = parse_shell_tray_data(&buf).expect("valid SHELLTRAYDATA should parse");
        assert_eq!(pkt.nim, NIM_ADD);
        assert_eq!(pkt.uid, 42);
        assert_eq!(pkt.callback_msg, 0x8385);
        assert_eq!(pkt.version, 4);
        assert_eq!(pkt.tooltip.as_deref(), Some("微信"));
        assert!(!pkt.has_balloon_info);

        // Verify NIF_INFO balloon tip detection
        buf[20..24].copy_from_slice(&(NIF_INFO).to_le_bytes());
        let msg: Vec<u16> = "收到一条新消息".encode_utf16().collect();
        for (i, w) in msg.iter().enumerate() {
            buf[296 + i * 2..296 + i * 2 + 2].copy_from_slice(&w.to_le_bytes());
        }
        let pkt_info = parse_shell_tray_data(&buf).expect("NIF_INFO should parse");
        assert!(pkt_info.has_balloon_info);
    }

    #[test]
    fn detects_blank_icon_and_pingpong_blinks_without_false_positives() {
        let blank = IconPixels {
            width: 16,
            height: 16,
            bgra: vec![0u8; 16 * 16 * 4],
        };
        assert!(is_mostly_transparent(&blank));

        let mut solid = IconPixels {
            width: 16,
            height: 16,
            bgra: vec![0u8; 16 * 16 * 4],
        };
        for px in solid.bgra.chunks_exact_mut(4) {
            px[2] = 255;
            px[3] = 255;
        }
        assert!(!is_mostly_transparent(&solid));

        // First A -> B -> A blink cycle triggers immediately (~0.8s, catches slower 1s blinkers too!)
        let mut tr = BlinkTracker::default();
        let t0 = Instant::now();
        assert!(!tr.record_and_check_pingpong(111, t0));
        assert!(!tr.record_and_check_pingpong(222, t0 + Duration::from_millis(400)));
        assert!(tr.record_and_check_pingpong(111, t0 + Duration::from_millis(800)));

        // Non-repeating live status icons (A -> B -> C -> D) must NOT false-trigger!
        let mut tr2 = BlinkTracker::default();
        assert!(!tr2.record_and_check_pingpong(1, t0));
        assert!(!tr2.record_and_check_pingpong(2, t0 + Duration::from_millis(400)));
        assert!(!tr2.record_and_check_pingpong(3, t0 + Duration::from_millis(800)));
        assert!(!tr2.record_and_check_pingpong(4, t0 + Duration::from_millis(1200)));

        // Messaging app detector & unread tooltip parser
        assert!(is_messaging_app_exe("Weixin", Some(Path::new(r"C:\Program Files\Tencent\Weixin\Weixin.exe"))));
        assert!(is_messaging_app_exe("QQ", Some(Path::new(r"C:\Program Files\Tencent\QQNT\QQ.exe"))));
        assert!(!is_messaging_app_exe("clash-verge", Some(Path::new(r"C:\Clash\clash-verge.exe"))));
        assert!(tooltip_indicates_unread("微信 (3)"));
        assert!(tooltip_indicates_unread("QQ - 2条新消息"));
        assert!(!tooltip_indicates_unread("微信"));
        assert!(!tooltip_indicates_unread("微信 (0)"));
    }

    #[test]
    fn parses_and_encodes_win11_shell_notify_icon_get_rect_wire_format() {
        // Exact 40-byte wire packet empirically captured from Win11 22621 shell32.dll!
        let mut buf = [0u8; 40];
        buf[0..4].copy_from_slice(&SHELLTRAYDATA_SIGNATURE.to_le_bytes());
        buf[4..8].copy_from_slice(&1u32.to_le_bytes()); // top-left query
        buf[8..12].copy_from_slice(&32u32.to_le_bytes());
        buf[16..20].copy_from_slice(&0x11223344i32.to_le_bytes());
        buf[20..24].copy_from_slice(&0x55667788u32.to_le_bytes());
        buf[24..28].copy_from_slice(&0x11112222u32.to_le_bytes());

        let q = parse_icon_rect_query(&buf).expect("dwData=3 query should parse");
        assert_eq!(q.msg_type, 1);
        assert_eq!(q.hwnd_raw, 0x11223344);
        assert_eq!(q.uid, 0x55667788);
        assert!(q.guid.is_some());

        let rc = RECT {
            left: 100,
            top: 200,
            right: 138,
            bottom: 238,
        };
        let tl = encode_icon_rect_reply(1, rc).0;
        assert_eq!(tl & 0xFFFF, 100);
        assert_eq!((tl >> 16) & 0xFFFF, 200);
        let wh = encode_icon_rect_reply(2, rc).0;
        assert_eq!(wh & 0xFFFF, 38); // width, NOT right!
        assert_eq!((wh >> 16) & 0xFFFF, 38); // height, NOT bottom!
    }

    #[test]
    fn zero_extends_high_bit_win64_handles_and_rekeys_nif_guid_on_new_hwnd() {
        // 1. High-bit 32-bit wire handles (>= 0x8000_0000) must zero-extend, never sign-extend!
        let mut buf = vec![0u8; 964];
        buf[0..4].copy_from_slice(&SHELLTRAYDATA_SIGNATURE.to_le_bytes());
        buf[4..8].copy_from_slice(&NIM_ADD.to_le_bytes());
        buf[8..12].copy_from_slice(&956u32.to_le_bytes());
        buf[12..16].copy_from_slice(&0x8421_053Eu32.to_le_bytes());
        buf[16..20].copy_from_slice(&1u32.to_le_bytes());
        buf[20..24].copy_from_slice(&(NIF_MESSAGE | NIF_ICON | NIF_GUID).to_le_bytes());
        buf[24..28].copy_from_slice(&0x8001u32.to_le_bytes());
        buf[28..32].copy_from_slice(&0x9ABC_1234u32.to_le_bytes());
        let g = GUID::from_u128(0xe5768d8b_6936_4f45_b1ad_4c5fb414cb35);
        buf[944..948].copy_from_slice(&g.data1.to_le_bytes());
        buf[948..950].copy_from_slice(&g.data2.to_le_bytes());
        buf[950..952].copy_from_slice(&g.data3.to_le_bytes());
        buf[952..960].copy_from_slice(&g.data4);

        let pkt = parse_shell_tray_data(&buf).expect("high-bit handle packet should parse");
        assert_eq!(pkt.target_hwnd.0 as usize, 0x0000_0000_8421_053E);
        assert_eq!(pkt.hicon.0 as usize, 0x0000_0000_9ABC_1234);
        assert_eq!(pkt.guid, Some(g));

        // 2. NIF_GUID re-registration from a brand-new HWND must migrate key & target_hwnd cleanly!
        let proxy = TrayProxy::start(HWND::default()).expect("TrayProxy::start failed");
        let old_hwnd = HWND(0x0011_2233usize as *mut _);
        let new_hwnd = proxy.proxy_hwnd; // live valid HWND!
        proxy.inner.apply_tray_packet(ParsedTrayPacket {
            nim: NIM_ADD,
            target_hwnd: old_hwnd,
            uid: 1,
            flags: NIF_MESSAGE | NIF_GUID | NIF_TIP,
            callback_msg: 0x8001,
            hicon: HICON::default(),
            tooltip: Some("CodexOld".into()),
            has_balloon_info: false,
            state: 0,
            state_mask: 0,
            version: 0,
            guid: Some(g),
        });
        // Now same GUID re-registers under a new live HWND (simulating restart/window recreation)
        proxy.inner.apply_tray_packet(ParsedTrayPacket {
            nim: NIM_ADD,
            target_hwnd: new_hwnd,
            uid: 1,
            flags: NIF_MESSAGE | NIF_GUID | NIF_TIP,
            callback_msg: 0x8001,
            hicon: HICON::default(),
            tooltip: Some("CodexNew".into()),
            has_balloon_info: false,
            state: 0,
            state_mask: 0,
            version: 0,
            guid: Some(g),
        });

        let st = proxy.inner.store.lock().unwrap();
        let new_id = TrayIconId {
            hwnd_raw: new_hwnd.0 as isize,
            uid: 1,
        };
        assert_eq!(st.items.len(), 1, "old GUID entry must be replaced, not duplicated");
        let it = st
            .items
            .get(&new_id)
            .expect("entry must be re-keyed to new live HWND");
        assert_eq!(it.target_hwnd, new_hwnd);
        assert_eq!(it.tooltip, "CodexNew");
        drop(st);

        // 3. GUID-only NIM_DELETE with NULL hWnd must cleanly remove the entry!
        proxy.inner.apply_tray_packet(ParsedTrayPacket {
            nim: NIM_DELETE,
            target_hwnd: HWND::default(),
            uid: 0,
            flags: NIF_GUID,
            callback_msg: 0,
            hicon: HICON::default(),
            tooltip: None,
            has_balloon_info: false,
            state: 0,
            state_mask: 0,
            version: 0,
            guid: Some(g),
        });
        assert!(proxy.inner.store.lock().unwrap().items.is_empty());

        // Regression H-18: only WM_COMMAND and WM_USER..WM_APP are forwardable; never WM_APP or >=0xC000 broadcasts!
        assert!(is_forwardable_shell_msg(WM_COMMAND));
        assert!(is_forwardable_shell_msg(WM_USER));
        assert!(is_forwardable_shell_msg(WM_USER + 100));
        assert!(!is_forwardable_shell_msg(WM_APP));
        assert!(!is_forwardable_shell_msg(0xC001));
        assert!(!is_forwardable_shell_msg(0xFFFF));
    }

    #[test]
    fn itaskbarlist3_hrinit_and_progress_succeed_with_tray_proxy_at_zrank_1() {
        use windows::Win32::System::Com::{
            CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
        };
        use windows::Win32::UI::Shell::{ITaskbarList3, TaskbarList, TBPF_NOPROGRESS, TBPF_NORMAL};

        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }

        // Start a real Shell_TrayWnd proxy pinned at Z-rank #1 above Explorer (AND any running app!)
        let proxy = TrayProxy::start(HWND::default()).expect("TrayProxy::start failed");
        proxy.ensure_topmost();

        unsafe {
            let taskband = GetPropW(proxy.proxy_hwnd, w!("TaskbandHWND"));
            assert!(
                !taskband.is_invalid(),
                "TaskbandHWND must be mirrored from real Explorer Shell_TrayWnd"
            );
            let top = FindWindowW(w!("Shell_TrayWnd"), PCWSTR::null()).unwrap_or_default();
            assert!(
                !top.is_invalid() && !GetPropW(top, w!("TaskbandHWND")).is_invalid(),
                "Z-rank #1 Shell_TrayWnd must expose a valid TaskbandHWND property"
            );

            // Real COM ITaskbarList3::HrInit() + SetProgressState/Value (exact call that crashed Discord/Squirrel!)
            let tbl: ITaskbarList3 =
                CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)
                    .expect("CoCreateInstance(TaskbarList) failed");
            let hr_init = tbl.HrInit();
            println!(
                "ITaskbarList3::HrInit() with TrayProxy at Z-rank #1 => {:?}",
                hr_init
            );
            assert!(
                hr_init.is_ok(),
                "ITaskbarList3::HrInit() MUST succeed (not E_NOTIMPL 0x80004001!): {:?}",
                hr_init
            );
            assert!(tbl.SetProgressState(proxy.proxy_hwnd, TBPF_NORMAL).is_ok());
            assert!(tbl.SetProgressValue(proxy.proxy_hwnd, 42, 100).is_ok());
            assert!(tbl.SetProgressState(proxy.proxy_hwnd, TBPF_NOPROGRESS).is_ok());
        }
    }

    #[test]
    fn rejects_failed_nim_add_without_jitter_and_patches_nim_modify_probe() {
        // 1. Rejected `NIM_ADD`/`NIM_MODIFY`/`NIM_SETVERSION` (`final_res == 0`) must NEVER be
        //    committed into `TrayStore`, while accepted packets and cleanup of already-tracked
        //    icons on `NIM_DELETE` proceed normally.
        assert!(!should_commit_tray_packet(NIM_ADD, 0, false));
        assert!(should_commit_tray_packet(NIM_ADD, 1, false));
        assert!(!should_commit_tray_packet(NIM_MODIFY, 0, false));
        assert!(!should_commit_tray_packet(NIM_MODIFY, 0, true));
        assert!(should_commit_tray_packet(NIM_MODIFY, 1, true));
        assert!(!should_commit_tray_packet(NIM_DELETE, 0, false));
        assert!(should_commit_tray_packet(NIM_DELETE, 0, true));
        assert!(should_commit_tray_packet(NIM_DELETE, 1, false));
        assert!(!should_commit_tray_packet(NIM_SETVERSION, 0, true));
        assert!(should_commit_tray_packet(NIM_SETVERSION, 1, true));

        // System message IDs (< WM_USER) MUST be rejected as tray click callbacks!
        assert!(!is_valid_tray_callback_msg(0));
        assert!(!is_valid_tray_callback_msg(0x0010)); // WM_CLOSE
        assert!(!is_valid_tray_callback_msg(WM_COMMAND));
        assert!(!is_valid_tray_callback_msg(0x0112)); // WM_SYSCOMMAND
        assert!(!is_valid_tray_callback_msg(WM_USER - 1));
        assert!(is_valid_tray_callback_msg(WM_USER));
        assert!(is_valid_tray_callback_msg(WM_APP + 1));
        assert!(is_valid_tray_callback_msg(0xC123)); // RegisterWindowMessageW range
        assert!(!is_valid_tray_callback_msg(0x1_0000));

        // 2. `patch_shell_tray_nim` rewrites only `dwMessage` (`bytes[4..8]`) so DeskPad can
        //    safely probe real Explorer with `NIM_MODIFY` when an untracked app replays `NIM_ADD`.
        let mut buf = vec![0u8; 964];
        buf[0..4].copy_from_slice(&SHELLTRAYDATA_SIGNATURE.to_le_bytes());
        buf[4..8].copy_from_slice(&NIM_ADD.to_le_bytes());
        buf[8..12].copy_from_slice(&956u32.to_le_bytes());
        buf[12..16].copy_from_slice(&0x0003_0016u32.to_le_bytes());
        buf[16..20].copy_from_slice(&1000u32.to_le_bytes());
        buf[20..24].copy_from_slice(&(NIF_MESSAGE | NIF_ICON | NIF_TIP).to_le_bytes());
        buf[24..28].copy_from_slice(&0x8002u32.to_le_bytes());
        let tip: Vec<u16> = "Wallpaper Engine".encode_utf16().collect();
        for (i, w) in tip.iter().enumerate() {
            buf[32 + i * 2..32 + i * 2 + 2].copy_from_slice(&w.to_le_bytes());
        }

        let patched = patch_shell_tray_nim(&buf, NIM_MODIFY).expect("valid buffer must patch");
        let parsed = parse_shell_tray_data(&patched).expect("patched buffer must re-parse cleanly");
        assert_eq!(parsed.nim, NIM_MODIFY);
        assert_eq!(parsed.target_hwnd.0 as usize, 0x0003_0016);
        assert_eq!(parsed.uid, 1000);
        assert_eq!(parsed.callback_msg, 0x8002);
        assert_eq!(parsed.tooltip.as_deref(), Some("Wallpaper Engine"));
        // Original buffer remains untouched
        assert_eq!(read_u32_le(&buf, 4), Some(NIM_ADD));
        // Invalid signature, short buffer, or oversized payload (> MAX_SHELL_TRAY_PROBE_BYTES) returns None
        assert!(patch_shell_tray_nim(&[0u8; 8], NIM_MODIFY).is_none());
        assert!(patch_shell_tray_nim(&[0u8; 32], NIM_MODIFY).is_none());
        let mut oversized = vec![0u8; MAX_SHELL_TRAY_PROBE_BYTES + 1];
        oversized[0..4].copy_from_slice(&SHELLTRAYDATA_SIGNATURE.to_le_bytes());
        assert!(patch_shell_tray_nim(&oversized, NIM_MODIFY).is_none());
        assert!(!patch_shell_tray_nim_in_place(&mut oversized, NIM_MODIFY));

        // 3. Local-host adoption & probe rules: valid third-party `NIM_ADD` (Wallpaper Engine / WeChat)
        //    is adopted cleanly when Explorer returns E_FAIL, while dead HWNDs, empty packets,
        //    bare GUID-only packets, cross-EXE GUID conflicts, and excluded shell processes are rejected.
        let wp_pkt = parse_shell_tray_data(&buf).unwrap();
        assert!(is_adoptable_nim_add(&wp_pkt, true, false, "wallpaper64", false));
        assert!(is_adoptable_nim_add(&wp_pkt, true, true, "weixin", false));
        assert!(!is_adoptable_nim_add(&wp_pkt, true, true, "weixin", true));
        assert!(!is_adoptable_nim_add(&wp_pkt, false, true, "wallpaper64", false));
        assert!(!is_adoptable_nim_add(&wp_pkt, true, true, "explorer", false));
        assert!(!is_adoptable_nim_add(
            &wp_pkt,
            true,
            true,
            "locationnotificationwindows",
            false
        ));
        let empty_pkt = ParsedTrayPacket {
            nim: NIM_ADD,
            target_hwnd: HWND(0x1234usize as *mut _),
            uid: 1,
            flags: NIF_GUID,
            callback_msg: 0,
            hicon: HICON::default(),
            tooltip: None,
            has_balloon_info: false,
            state: 0,
            state_mask: 0,
            version: 0,
            guid: Some(GUID::from_u128(0x11112222_3333_4444_5555_666677778888)),
        };
        assert!(!is_adoptable_nim_add(&empty_pkt, true, false, "unknown", false));

        // Half-tracked (`already_tracked && needs_full_add && !was_locally_hosted`) MUST still probe NIM_MODIFY.
        assert!(should_probe_nim_modify(false, true, NIM_ADD, false, false, false, false));
        assert!(should_probe_nim_modify(false, true, NIM_ADD, true, false, true, false));
        assert!(!should_probe_nim_modify(false, true, NIM_ADD, true, true, true, false));
        assert!(!should_probe_nim_modify(false, true, NIM_ADD, true, false, false, false));
        assert!(!should_probe_nim_modify(false, true, NIM_ADD, false, false, false, true));
        assert!(!should_probe_nim_modify(true, true, NIM_ADD, false, false, false, false));
        assert!(!should_probe_nim_modify(false, false, NIM_ADD, false, false, false, false));

        // Rejected NIM_ADD classification: startup self-broadcast must reply 1 WITHOUT marking
        // healthy Explorer-hosted icons as `locally_hosted`.
        assert_eq!(
            classify_rejected_nim_add(true, false, false, true, true, true),
            (true, false)
        );
        assert_eq!(
            classify_rejected_nim_add(false, false, false, true, true, true),
            (true, true)
        );
        assert_eq!(
            classify_rejected_nim_add(false, false, false, true, true, false),
            (false, false)
        );
        assert_eq!(
            classify_rejected_nim_add(true, false, false, false, false, false),
            (true, true)
        );
        assert_eq!(
            classify_rejected_nim_add(true, true, false, true, false, false),
            (true, true)
        );
        assert_eq!(
            classify_rejected_nim_add(true, false, true, true, false, true),
            (true, true)
        );
        assert_eq!(
            classify_rejected_nim_add(true, false, false, true, false, true),
            (false, false)
        );

        // Cross-EXE GUID ownership verification
        assert!(!is_guid_conflict_with_existing(
            Some(Path::new(r"C:\Apps\Weixin.exe")),
            "weixin",
            true,
            Some(Path::new(r"c:\apps\weixin.exe")),
            "weixin",
            true,
        ));
        assert!(is_guid_conflict_with_existing(
            Some(Path::new(r"C:\Apps\AppA.exe")),
            "appa",
            true,
            Some(Path::new(r"C:\Apps\AppB.exe")),
            "appb",
            true,
        ));
        assert!(is_guid_conflict_with_existing(
            Some(Path::new(r"C:\Apps\AppA.exe")),
            "appa",
            false,
            Some(Path::new(r"C:\Apps\AppB.exe")),
            "appb",
            true,
        ));
        assert!(!is_guid_conflict_with_existing(
            Some(Path::new(r"C:\Discord\app-1.0\Discord.exe")),
            "discord",
            false,
            Some(Path::new(r"C:\Discord\app-2.0\Discord.exe")),
            "discord",
            true,
        ));
        assert!(is_guid_conflict_with_existing(
            Some(Path::new(r"C:\Discord\app-1.0\Discord.exe")),
            "discord",
            true,
            Some(Path::new(r"C:\Discord\app-2.0\Discord.exe")),
            "discord",
            true,
        ));
        // Unknown incoming identity on a live window must conservatively conflict when existing
        // icon is live with a known EXE or process name.
        assert!(is_guid_conflict_with_existing(
            Some(Path::new(r"C:\Apps\AppA.exe")),
            "appa",
            true,
            None,
            "",
            true,
        ));
        assert!(is_guid_conflict_with_existing(
            None,
            "appa",
            true,
            None,
            "",
            true,
        ));
        assert!(!is_guid_conflict_with_existing(
            Some(Path::new(r"C:\Apps\AppA.exe")),
            "appa",
            true,
            None,
            "",
            false,
        ));
        assert!(!is_guid_conflict_with_existing(
            Some(Path::new(r"C:\Apps\AppA.exe")),
            "appa",
            false,
            None,
            "",
            true,
        ));
        assert!(!is_guid_conflict_with_existing(
            None,
            "",
            true,
            None,
            "",
            true,
        ));
        assert!(!is_guid_conflict_with_existing(
            Some(Path::new(r"C:\Apps\AppA.exe")),
            "appa",
            true,
            None,
            "appa",
            true,
        ));

        // 4. Re-entrant `DepthGuard` allows concurrent `WM_COPYDATA` replies during
        //    `TaskbarCreated` storms while strictly bounding runaway recursion!
        let depth = AtomicU32::new(0);
        {
            let _g1 = DepthGuard::try_enter(&depth, 3).expect("depth 0 -> 1");
            let _g2 = DepthGuard::try_enter(&depth, 3).expect("depth 1 -> 2");
            let _g3 = DepthGuard::try_enter(&depth, 3).expect("depth 2 -> 3");
            assert!(DepthGuard::try_enter(&depth, 3).is_none(), "must bound at max_depth");
        }
        assert_eq!(depth.load(Ordering::Acquire), 0, "depth must unwind cleanly on drop");
    }

    #[test]
    fn locally_hosted_lifecycle_and_reentrant_seq_guard_and_backoff() {
        let proxy = TrayProxy::start(HWND::default()).expect("TrayProxy::start failed");
        let live_hwnd = proxy.proxy_hwnd;
        let dead_hwnd = HWND(0x0011_4455usize as *mut _);
        let guid = GUID::from_u128(0xaaaa_bbbb_cccc_dddd_eeee_0000_1111_2222);
        let make_pkt = |nim: u32, hwnd: HWND, uid: u32, tip: Option<&str>, g: Option<GUID>, ver: u32| {
            ParsedTrayPacket {
                nim,
                target_hwnd: hwnd,
                uid,
                flags: (if tip.is_some() { NIF_TIP } else { 0 })
                    | (if g.is_some() { NIF_GUID } else { 0 })
                    | if nim == NIM_ADD || nim == NIM_MODIFY {
                        NIF_MESSAGE
                    } else {
                        0
                    },
                callback_msg: 0x8002,
                hicon: HICON::default(),
                tooltip: tip.map(str::to_string),
                has_balloon_info: false,
                state: 0,
                state_mask: 0,
                version: ver,
                guid: g,
            }
        };

        // 1. NIM_ADD (locally adopted) -> NIM_MODIFY (still locally hosted) -> NIM_MODIFY (Explorer accepted clears flag)
        let id_old = TrayIconId {
            hwnd_raw: dead_hwnd.0 as isize,
            uid: 10,
        };
        proxy.inner.apply_tray_packet_with_context(
            make_pkt(NIM_ADD, dead_hwnd, 10, Some("WE1"), Some(guid), 0),
            None,
            "wallpaper64".into(),
            Some(PathBuf::from(r"C:\WP\wallpaper64.exe")),
            true,
            false,
            None,
        );
        {
            let st = proxy.inner.store.lock().unwrap();
            assert!(st.items.contains_key(&id_old));
            assert!(st.locally_hosted.contains(&id_old));
        }

        proxy.inner.apply_tray_packet_with_context(
            make_pkt(NIM_MODIFY, dead_hwnd, 10, Some("WE2"), Some(guid), 0),
            None,
            "wallpaper64".into(),
            Some(PathBuf::from(r"C:\WP\wallpaper64.exe")),
            true,
            false,
            None,
        );
        assert!(proxy.inner.store.lock().unwrap().locally_hosted.contains(&id_old));

        proxy.inner.apply_tray_packet_with_context(
            make_pkt(NIM_MODIFY, dead_hwnd, 10, Some("WE3"), Some(guid), 0),
            None,
            "wallpaper64".into(),
            Some(PathBuf::from(r"C:\WP\wallpaper64.exe")),
            false,
            true,
            None,
        );
        {
            let st = proxy.inner.store.lock().unwrap();
            assert!(!st.locally_hosted.contains(&id_old));
            assert_eq!(st.items.get(&id_old).unwrap().tooltip, "WE3");
        }

        // 2. Re-adopt, then NIM_SETVERSION (local keeps flag; Explorer accepted clears flag & sets version)
        proxy.inner.apply_tray_packet_with_context(
            make_pkt(NIM_MODIFY, dead_hwnd, 10, Some("WE4"), Some(guid), 0),
            None,
            "wallpaper64".into(),
            Some(PathBuf::from(r"C:\WP\wallpaper64.exe")),
            true,
            false,
            None,
        );
        proxy.inner.apply_tray_packet_with_context(
            make_pkt(NIM_SETVERSION, dead_hwnd, 10, None, Some(guid), 3),
            None,
            "wallpaper64".into(),
            Some(PathBuf::from(r"C:\WP\wallpaper64.exe")),
            true,
            false,
            None,
        );
        {
            let st = proxy.inner.store.lock().unwrap();
            assert!(
                st.locally_hosted.contains(&id_old),
                "local NIM_SETVERSION must retain locally_hosted"
            );
            assert_eq!(st.items.get(&id_old).unwrap().version, 3);
        }
        // Cross-EXE NIM_SETVERSION and NIM_DELETE with victim's GUID must be blocked
        let seq_before_spoof = proxy.inner.store.lock().unwrap().mutation_seq;
        proxy.inner.apply_tray_packet_with_context(
            make_pkt(NIM_SETVERSION, live_hwnd, 99, None, Some(guid), 1),
            None,
            "otherapp".into(),
            Some(PathBuf::from(r"C:\Other\otherapp.exe")),
            false,
            true,
            None,
        );
        proxy.inner.apply_tray_packet_with_context(
            make_pkt(NIM_DELETE, live_hwnd, 99, None, Some(guid), 0),
            None,
            "otherapp".into(),
            Some(PathBuf::from(r"C:\Other\otherapp.exe")),
            false,
            true,
            None,
        );
        {
            let st = proxy.inner.store.lock().unwrap();
            assert!(
                st.items.contains_key(&id_old),
                "cross-EXE NIM_DELETE must not delete victim icon"
            );
            assert!(
                st.locally_hosted.contains(&id_old),
                "cross-EXE NIM_SETVERSION/NIM_DELETE must not clear victim locally_hosted"
            );
            assert_eq!(
                st.items.get(&id_old).unwrap().version,
                3,
                "cross-EXE NIM_SETVERSION must not overwrite victim version"
            );
            assert_eq!(
                st.mutation_seq, seq_before_spoof,
                "blocked cross-EXE GUID ops must not bump mutation_seq"
            );
        }
        proxy.inner.apply_tray_packet_with_context(
            make_pkt(NIM_SETVERSION, dead_hwnd, 10, None, Some(guid), 4),
            None,
            "wallpaper64".into(),
            Some(PathBuf::from(r"C:\WP\wallpaper64.exe")),
            false,
            true,
            None,
        );
        {
            let st = proxy.inner.store.lock().unwrap();
            assert!(!st.locally_hosted.contains(&id_old));
            assert_eq!(st.items.get(&id_old).unwrap().version, 4);
        }

        // 3. Re-adopt + GUID migration (same EXE moves key & locally_hosted; different EXE is blocked!)
        proxy.inner.apply_tray_packet_with_context(
            make_pkt(NIM_MODIFY, dead_hwnd, 10, Some("WE5"), Some(guid), 0),
            None,
            "wallpaper64".into(),
            Some(PathBuf::from(r"C:\WP\wallpaper64.exe")),
            true,
            false,
            None,
        );
        let id_new = TrayIconId {
            hwnd_raw: live_hwnd.0 as isize,
            uid: 10,
        };
        // Cross-EXE hijack must be blocked
        proxy.inner.apply_tray_packet_with_context(
            make_pkt(NIM_ADD, live_hwnd, 10, Some("Evil"), Some(guid), 0),
            None,
            "otherapp".into(),
            Some(PathBuf::from(r"C:\Other\otherapp.exe")),
            true,
            false,
            None,
        );
        {
            let st = proxy.inner.store.lock().unwrap();
            assert!(st.items.contains_key(&id_old));
            assert!(!st.items.contains_key(&id_new));
            assert!(st.locally_hosted.contains(&id_old));
        }
        // Same-EXE migration moves both `items` and `locally_hosted`
        proxy.inner.apply_tray_packet_with_context(
            make_pkt(NIM_ADD, live_hwnd, 10, Some("WE6"), Some(guid), 0),
            None,
            "wallpaper64".into(),
            Some(PathBuf::from(r"C:\WP\wallpaper64.exe")),
            true,
            false,
            None,
        );
        {
            let st = proxy.inner.store.lock().unwrap();
            assert!(!st.items.contains_key(&id_old));
            assert!(!st.locally_hosted.contains(&id_old));
            assert!(st.items.contains_key(&id_new));
            assert!(st.locally_hosted.contains(&id_new));
        }

        // 4. Stale re-entrant snapshot guard:
        //    - Unrelated key mutation MUST NOT block outer commit.
        //    - Same key / GUID update MUST block stale overwrite.
        //    - Re-entrant NIM_DELETE MUST block stale outer NIM_ADD resurrection.
        let seq_before_unrelated = proxy.inner.store.lock().unwrap().mutation_seq;
        let other_hwnd = HWND(0x0022_3344usize as *mut _);
        proxy.inner.apply_tray_packet_with_context(
            make_pkt(NIM_ADD, other_hwnd, 99, Some("QQ"), None, 0),
            None,
            "qq".into(),
            Some(PathBuf::from(r"C:\QQ\qq.exe")),
            true,
            false,
            None,
        );
        proxy.inner.apply_tray_packet_with_context(
            make_pkt(NIM_MODIFY, live_hwnd, 10, Some("WE7"), Some(guid), 0),
            None,
            "wallpaper64".into(),
            Some(PathBuf::from(r"C:\WP\wallpaper64.exe")),
            true,
            false,
            Some((seq_before_unrelated, Some(id_new))),
        );
        assert_eq!(
            proxy.inner.store.lock().unwrap().items.get(&id_new).unwrap().tooltip,
            "WE7"
        );

        let seq_before_update = proxy.inner.store.lock().unwrap().mutation_seq;
        proxy.inner.apply_tray_packet_with_context(
            make_pkt(NIM_MODIFY, live_hwnd, 10, Some("WE-NEW"), Some(guid), 0),
            None,
            "wallpaper64".into(),
            Some(PathBuf::from(r"C:\WP\wallpaper64.exe")),
            true,
            false,
            None,
        );
        proxy.inner.apply_tray_packet_with_context(
            make_pkt(NIM_MODIFY, live_hwnd, 10, Some("WE-STALE"), Some(guid), 0),
            None,
            "wallpaper64".into(),
            Some(PathBuf::from(r"C:\WP\wallpaper64.exe")),
            true,
            false,
            Some((seq_before_update, Some(id_new))),
        );
        assert_eq!(
            proxy.inner.store.lock().unwrap().items.get(&id_new).unwrap().tooltip,
            "WE-NEW"
        );

        let seq_before_del = proxy.inner.store.lock().unwrap().mutation_seq;
        proxy.inner.apply_tray_packet_with_context(
            make_pkt(NIM_DELETE, HWND::default(), 0, None, Some(guid), 0),
            None,
            String::new(),
            None,
            false,
            true,
            None,
        );
        proxy.inner.apply_tray_packet_with_context(
            make_pkt(NIM_ADD, live_hwnd, 10, Some("WE-ZOMBIE"), Some(guid), 0),
            None,
            "wallpaper64".into(),
            Some(PathBuf::from(r"C:\WP\wallpaper64.exe")),
            true,
            false,
            Some((seq_before_del, Some(id_new))),
        );
        {
            let st = proxy.inner.store.lock().unwrap();
            assert!(!st.items.contains_key(&id_new), "deleted GUID icon must not resurrect");
            assert!(!st.locally_hosted.contains(&id_new));
        }

        // Absent-key re-entrant NIM_DELETE must also prevent an in-flight outer NIM_ADD from inserting.
        let seq_before_absent_del = proxy.inner.store.lock().unwrap().mutation_seq;
        let fresh_hwnd = HWND(0x0033_4455usize as *mut _);
        let id_fresh = TrayIconId {
            hwnd_raw: fresh_hwnd.0 as isize,
            uid: 7,
        };
        proxy.inner.apply_tray_packet_with_context(
            make_pkt(NIM_DELETE, fresh_hwnd, 7, None, None, 0),
            None,
            "fresh".into(),
            Some(PathBuf::from(r"C:\Fresh\fresh.exe")),
            false,
            true,
            None,
        );
        proxy.inner.apply_tray_packet_with_context(
            make_pkt(NIM_ADD, fresh_hwnd, 7, Some("Ghost"), None, 0),
            None,
            "fresh".into(),
            Some(PathBuf::from(r"C:\Fresh\fresh.exe")),
            true,
            false,
            Some((seq_before_absent_del, None)),
        );
        assert!(
            !proxy.inner.store.lock().unwrap().items.contains_key(&id_fresh),
            "re-entrant NIM_DELETE before outer NIM_ADD commit must prevent creation"
        );

        // 5. `prune_dead_icons` removes dead entries from both `items` and `locally_hosted`
        //    and clears mutation log when idle.
        let id_other = TrayIconId {
            hwnd_raw: other_hwnd.0 as isize,
            uid: 99,
        };
        assert!(proxy.inner.store.lock().unwrap().locally_hosted.contains(&id_other));
        assert!(proxy.inner.prune_dead_icons());
        {
            let st = proxy.inner.store.lock().unwrap();
            assert!(!st.items.contains_key(&id_other));
            assert!(!st.locally_hosted.contains(&id_other));
            assert!(st.key_mutation_seq.is_empty());
            assert!(st.guid_mutation_seq.is_empty());
        }

        // 6. Explorer timeout backoff: 1st timeout keeps forwarding; 2nd consecutive timeout backs off;
        //    success or Explorer restart clears immediately.
        let t0 = Instant::now();
        assert!(!proxy.inner.is_explorer_backed_off(t0));
        proxy.inner.record_explorer_timeout(t0);
        assert!(!proxy.inner.is_explorer_backed_off(t0));
        proxy.inner.record_explorer_timeout(t0);
        assert!(proxy.inner.is_explorer_backed_off(t0 + Duration::from_millis(100)));
        assert!(!proxy.inner.is_explorer_backed_off(t0 + EXPLORER_TIMEOUT_BACKOFF));
        proxy.inner.clear_explorer_timeout();
        assert!(!proxy.inner.is_explorer_backed_off(t0));
    }
}
