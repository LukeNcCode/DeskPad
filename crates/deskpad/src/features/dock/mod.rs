mod apps;
pub mod config;
mod input;
mod layout;
mod render;
#[cfg(test)]
mod tests;

use apps::*;
use layout::*;

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_RENDER_TARGET_PROPERTIES, D2D1_RENDER_TARGET_TYPE_DEFAULT,
    D2D1_ROUNDED_RECT, ID2D1DCRenderTarget,
};
use windows::Win32::Graphics::DirectWrite::{IDWriteTextFormat};
use windows::Win32::Graphics::Dwm::{
    DWM_TNP_OPACITY, DWM_TNP_RECTDESTINATION, DWM_TNP_SOURCECLIENTAREAONLY, DWM_TNP_VISIBLE,
    DWM_THUMBNAIL_PROPERTIES, DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmExtendFrameIntoClientArea,
    DwmQueryThumbnailSourceSize, DwmRegisterThumbnail, DwmSetWindowAttribute,
    DwmUnregisterThumbnail, DwmUpdateThumbnailProperties,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint, GetMonitorInfoW, MONITORINFO,
    MONITOR_DEFAULTTOPRIMARY, MonitorFromPoint, PAINTSTRUCT, SRCCOPY, SelectObject, ValidateRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Controls::{MARGINS, WM_MOUSELEAVE};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, HOT_KEY_MODIFIERS, MOD_ALT, MOD_NOREPEAT, RegisterHotKey,
    ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, UnregisterHotKey,
    VK_CONTROL, VK_LBUTTON, VK_RBUTTON, VK_SPACE,
};
use windows::Win32::UI::Shell::{
    DragAcceptFiles, DragFinish, DragQueryFileW, DragQueryPoint, HDROP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, ChangeWindowMessageFilterEx, CreateWindowExW, DefWindowProcW,
    DestroyIcon, DestroyWindow, GetCursorPos, HICON, HWND_TOPMOST, IDC_ARROW, IDC_HAND, IMAGE_ICON,
    IsIconic, KillTimer, LR_DEFAULTCOLOR, LWA_ALPHA, LoadCursorW, LoadImageW, MA_NOACTIVATE,
    MSGFLT_ALLOW, PostMessageW, RegisterClassW, RegisterWindowMessageW, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, SetCursor, SetLayeredWindowAttributes, SetTimer,
    SetWindowDisplayAffinity, SetWindowPos, ShowWindow, WDA_EXCLUDEFROMCAPTURE, WDA_NONE, WM_APP,
    WM_CAPTURECHANGED, WM_CLOSE, WM_COPYDATA, WM_DESTROY, WM_DISPLAYCHANGE, WM_DROPFILES,
    WM_HOTKEY, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE,
    WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_SETTINGCHANGE,
    WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::core::anim::{self, Spring1D, VsyncSubscription, WM_VSYNC_TICK};
use crate::platform::app_vault;
use crate::platform::brightness::{self, WM_BRIGHTNESS_UPDATED};
use crate::platform::connectivity::{self, WM_CONNECTIVITY_UPDATED};
use crate::graphics::context_menu::{
    AcrylicContextMenu, MenuItem, WM_CONTEXT_MENU_CLOSED, WM_CONTEXT_MENU_CMD,
};
use crate::features::dock::config::{DockConfig, HotCornerAction, PinnedDockApp, ThemeMode};
use crate::platform::hotkey_hook::{self, WinKeyHook};
use crate::graphics::icon_loader::{self, IconPixels};
use crate::core::ipc::{
    WM_DESKPAD_COLLECT, WM_DESKPAD_QUIT, WM_DESKPAD_RESTORE, WM_DESKPAD_START_SCREENSHOT,
    WM_DESKPAD_SYNC_CLIPBOARD_CFG, WM_DESKPAD_TOGGLE, WM_DESKPAD_TOGGLE_CLIPBOARD,
    WM_DESKPAD_TOGGLE_SPOTLIGHT,
};
use crate::graphics::liquid_glass::{LiquidGlassRenderer, SharedGpuContext};
use crate::platform::media_control::{self, MediaCommand, WM_MEDIA_UPDATED};
use crate::core::perf_monitor::{self, WM_PERF_UPDATED};
use crate::graphics::renderer::{point_in_rect, rect, rgba};
use crate::platform::shortcuts::{self, IconSource};
use crate::features::flyout::{
    FlyoutAnchorEdge, FlyoutKind, SettingsAction, StatusFlyout, TrayFlyoutAction, WM_FLYOUT_CLOSED,
    WM_FLYOUT_SETTINGS_ACTION, WM_FLYOUT_STATUS_CHANGED, WM_FLYOUT_TRAY_ACTION,
};
use crate::platform::system_status::{self, MonitorDescriptor, SystemStatus, WindowFullscreenTier};
use crate::platform::taskbar_guard::TaskbarGuard;
use crate::core::theme;
use crate::features::top_bar::{TopBarAction, TopMenuBar, WM_TOPBAR_ACTION};
use crate::platform::tray_proxy::{
    TrayClickResult, TrayIconId, TrayIconItem, TrayMouseEvent, TrayProxy, WM_TRAY_ALERT,
    WM_TRAY_ICONS_CHANGED,
};
use crate::features::updater::{self, WM_UPDATE_STATE_CHANGED};
use crate::core::win32_util::{self, ComGuard, OwnedHwnd, bind_wnd_rc, clone_wnd_rc, unbind_wnd_rc};
use crate::platform::window_tracker::{self, RunningAppGroup, TrackedWindow, WM_DOCK_WINDOWS_CHANGED, WindowTracker};

const DOCK_CLASS: PCWSTR = w!("DeskPad_LiquidGlass_Dock_v3");
const SENTINEL_CLASS: PCWSTR = w!("DeskPad_Edge_Sentinel_v3");
const PREVIEW_CLASS: PCWSTR = w!("DeskPad_Window_Preview_v3");

const DOCK_ANIM_TIMER: usize = 101;
const DOCK_STATUS_TIMER: usize = 102;
const DOCK_PEEK_TIMER: usize = 103;
const DOCK_EDGE_WATCH_TIMER: usize = 104;
const DOCK_TRAY_INIT_TIMER: usize = 105;
const DOCK_TRAY_ZORDER_TIMER: usize = 106;
const DOCK_SERVICES_INIT_TIMER: usize = 107;
const DOCK_WAKE_RECOVERY_TIMER: usize = 108;
const DOCK_LAUNCH_FOCUS_TIMER: usize = 109;
const DOCK_TRAY_RECOVER_TIMER: usize = 110;
const DOCK_UPDATE_CHECK_TIMER: usize = 111;
const DOCK_TRAY_WAKE_TIMER: usize = 112;
const DOCK_WIN_DEBOUNCE_TIMER: usize = 113;
const DOCK_THEME_DEBOUNCE_TIMER: usize = 114;
const DOCK_HOOK_PROMOTE_TIMER: usize = 115;
const DOCK_TRAY_SYNC_DEBOUNCE_TIMER: usize = 116;

const WM_TRASH_UPDATED: u32 = WM_APP + 55;
const WM_FOLDER_PICKED: u32 = WM_APP + 56;
const WM_DOCK_ICON_READY: u32 = WM_APP + 70;
const WM_TRASH_STATUS_READY: u32 = WM_APP + 71;
const HOTKEY_SPOTLIGHT_ID: i32 = 0x4450;
const HOTKEY_SCREENSHOT_ID: i32 = 0x4451;
const HOTKEY_CLIPBOARD_ID: i32 = 0x4452;

const WM_POWERBROADCAST: u32 = 0x0218;
const PBT_APMSUSPEND: usize = 0x0004;
const PBT_APMRESUMESUSPEND: usize = 0x0007;
const PBT_APMPOWERSTATUSCHANGE: usize = 0x000A;
const PBT_APMRESUMEAUTOMATIC: usize = 0x0012;

const WM_WTSSESSION_CHANGE: u32 = 0x02B1;
const WTS_CONSOLE_CONNECT: usize = 0x1;
const WTS_SESSION_LOCK: usize = 0x7;
const WTS_SESSION_UNLOCK: usize = 0x8;
const NOTIFY_FOR_THIS_SESSION: u32 = 0;

const WM_DPICHANGED: u32 = 0x02E0;

#[link(name = "wtsapi32")]
extern "system" {
    fn WTSRegisterSessionNotification(hwnd: HWND, dw_flags: u32) -> i32;
    fn WTSUnRegisterSessionNotification(hwnd: HWND) -> i32;
}

const PILL_BOTTOM_MARGIN_DIP: f32 = 10.0;
const DETACH_PULL_THRESHOLD_DIP: f32 = 44.0;
const CUSTOM_SEP_SLOT_W_DIP: f32 = 16.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DockVisibility {
    Hidden,
    Arming,
    Shown,
    Hiding,
}

#[derive(Debug, Clone)]
struct DockAppEntry {
    key: String,
    name: String,
    pinned: bool,
    is_folder: bool,
    is_separator: bool,
    launch_path: Option<PathBuf>,
    target_exe: Option<PathBuf>,
    aumid: Option<String>,
    windows: Vec<TrackedWindow>,
    is_foreground: bool,
    hover: Spring1D,
    bounce_t: f32,
    bounce_launch: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HitZone {
    Launchpad,
    LaunchpadDivider,
    App(usize),
    RunningDivider,
    TrashDivider,
    Finder,
    Trash,
    TrayPeek,
    PinnedTray(usize),
    Volume,
    Battery,
    Clock,
    ShowDesktop,
}

#[derive(Debug, Clone)]
struct DockLayoutRects {
    pill: D2D_RECT_F,
    launchpad: D2D_RECT_F,
    launchpad_divider: Option<D2D_RECT_F>,
    apps: Vec<D2D_RECT_F>,
    running_divider: Option<D2D_RECT_F>,
    trash_divider: Option<D2D_RECT_F>,
    finder: Option<D2D_RECT_F>,
    trash: Option<D2D_RECT_F>,
    divider2_x: f32,
    tray_btn: D2D_RECT_F,
    pinned_tray_btns: Vec<D2D_RECT_F>,
    vol_btn: D2D_RECT_F,
    bat_btn: Option<D2D_RECT_F>,
    clock_btn: D2D_RECT_F,
    desktop_btn: D2D_RECT_F,
}

struct PreviewCard {
    hwnd: HWND,
    title: String,
    thumb: isize,
    minimized_fallback: bool,
    card_rect: RECT,
    thumb_rect: RECT,
    close_rect: RECT,
}

struct PreviewPopup {
    hwnd: HWND,
    dc_target: Option<ID2D1DCRenderTarget>,
    fmt_title: IDWriteTextFormat,
    fmt_badge: IDWriteTextFormat,
    app_key: String,
    cards: Vec<PreviewCard>,
    hovered_card: Option<usize>,
    hovered_close: Option<usize>,
    visible: bool,
    is_light: bool,
}

struct PendingLaunchFocus {
    started_at: Instant,
    baseline_windows: HashMap<isize, String>,
    expect_explorer: bool,
    title_hint_lower: Option<String>,
}

/// Two-stage macOS-style tray wake tracker:
/// Stage 1 sends single left-click (`LeftDown` + `LeftUp` / `NIN_SELECT`) to instantly restore
/// modern tray apps (WeChat, QQNT, NetEase, Clash, Feishu, Discord) without spawning a duplicate `.exe`.
/// If no window or popup appears within 165ms, Stage 2 automatically sends `LeftDoubleClick`
/// for double-click-only tray apps (Everything, Classic QQ, Steam, PotPlayer).
struct PendingTrayWake {
    tray_id: TrayIconId,
    tray_exe_lower: Option<String>,
    target_pid: u32,
    anchor_rect: RECT,
    baseline_windows: HashMap<isize, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DockDragKind {
    PinnedSlot,
    UnpinnedApp,
    BuiltinDivider { is_launchpad: bool },
}

struct DockDrag {
    kind: DockDragKind,
    slot_idx: usize,
    dragged_key: String,
    start_x: f32,
    start_y: f32,
    cur_x: f32,
    cur_y: f32,
    active: bool,
    detaching: bool,
    /// True when an unpinned running app crossed left over the auto-appearing RunningDivider
    /// and is targeting the tail of the pinned section (right after the last pinned item).
    pin_at_tail: bool,
}

#[derive(Debug, Clone)]
enum PendingContextMenu {
    None,
    App {
        app: DockAppEntry,
        pinned_idx: Option<usize>,
    },
    Separator {
        match_key: String,
    },
    BuiltinDivider {
        is_launchpad: bool,
    },
    Finder,
    Trash,
    Global {
        from_top_bar: bool,
        click_x_dip: Option<f32>,
        toggle_game_exe: Option<String>,
        anchor_mon: Option<(RECT, f32)>,
    },
}

#[derive(Debug, Clone)]
struct AppMessageAlert {
    app_key: String,
    target_hwnd: Option<HWND>,
    tray_id: Option<TrayIconId>,
    alerted_at: Instant,
    last_bounced_at: Instant,
    last_peeked_at: Option<Instant>,
}

pub struct LiquidGlassDock {
    pub dock_hwnd: HWND,
    pub sentinel_hwnd: HWND,
    inner: Rc<RefCell<LiquidGlassDockInner>>,
}

struct LiquidGlassDockInner {
    self_weak: Weak<RefCell<LiquidGlassDockInner>>,
    dock_hwnd: HWND,
    sentinel_hwnd: HWND,
    secondary_sentinels: Vec<HWND>,
    ipc_hwnd: HWND,
    taskbar_created_msg: u32,

    config: DockConfig,
    taskbar_guard: TaskbarGuard,
    tracker: WindowTracker,
    vsync: Option<VsyncSubscription>,
    flyout: Option<Box<StatusFlyout>>,
    top_bar: Option<Box<TopMenuBar>>,
    secondary_top_bars: Vec<Box<TopMenuBar>>,
    context_menu: Option<Box<AcrylicContextMenu>>,
    tray_proxy: Option<Box<TrayProxy>>,
    win_key_hook: Option<WinKeyHook>,
    shared_gpu: SharedGpuContext,
    renderer: LiquidGlassRenderer,

    monitors: Vec<MonitorDescriptor>,
    mon_rect: RECT,
    dpi: f32,
    win_left_px: i32,
    win_top_px: i32,

    vis: DockVisibility,
    slide: Spring1D,
    shown_at: Instant,
    arm_since: Option<Instant>,
    leave_since: Option<Instant>,
    last_frame: Instant,
    last_render: Instant,
    needs_render: bool,
    anim_running: bool,
    anim_timer_fast: bool,
    idle_timer_ms: u32,
    last_bg_change: Instant,
    status_tick_count: u8,
    tray_zorder_checks_left: u8,
    menu_open: bool,
    pending_menu_ctx: PendingContextMenu,
    panel_light_theme: bool,
    dock_dark_theme: bool,
    dock_dark_t: Spring1D,

    apps: Vec<DockAppEntry>,
    unpinned_order: Vec<String>,
    /// Tracks icon keys currently uploaded to `self.renderer` (no duplicate CPU BGRA buffers!).
    loaded_icon_keys: HashSet<String>,
    /// Lightweight embedded Launchpad icon kept for instant TDR recovery.
    launchpad_icon_pixels: Option<IconPixels>,
    placeholder_icon_keys: HashSet<String>,
    pending_async_icons: Arc<Mutex<Vec<(String, Option<IconPixels>)>>>,
    loading_icon_keys: HashSet<String>,
    win_refresh_pending: bool,
    deferred_win_refresh_after_drag: bool,
    last_win_refresh_at: Instant,
    theme_sync_pending: bool,
    resolved_icon_paths: HashMap<String, PathBuf>,
    resolved_aumids: HashMap<String, Option<String>>,
    /// Pinned browser-proxy web apps whose `.ico` was unavailable on startup; healed automatically
    /// from the live window HWND as soon as the user launches that web app!
    unresolved_proxy_icon_keys: HashSet<String>,
    status: SystemStatus,
    hover: Option<HitZone>,
    hover_since: Option<Instant>,
    launchpad_hover: Spring1D,
    launchpad_div_hover: Spring1D,
    running_div_hover: Spring1D,
    trash_div_hover: Spring1D,
    finder_hover: Spring1D,
    finder_bounce_t: f32,
    finder_bounce_launch: bool,
    finder_icon_loaded: bool,
    finder_windows: Vec<TrackedWindow>,
    finder_is_foreground: bool,
    trash_hover: Spring1D,
    trash_bounce_t: f32,
    trash_status: system_status::RecycleBinStatus,
    pending_trash_status: Arc<Mutex<Option<system_status::RecycleBinStatus>>>,
    trash_loading: Arc<AtomicBool>,
    trash_icons_loaded: bool,
    picked_folder_slot: Arc<Mutex<Option<PathBuf>>>,
    mouse_dip: (f32, f32),
    mouse_glow_pos: (f32, f32),
    mouse_glow: f32,
    mouse_glow_target: f32,
    mouse_sweep_active_until: Option<Instant>,
    tracking_mouse_leave: bool,
    drag: Option<DockDrag>,

    // macOS-style two-stage fullscreen edge detection (0 global hooks, anti-cheat safe)
    fs_arm_since: Option<Instant>,
    fs_first_tap_at: Option<Instant>,
    fs_lifted_since_tap: bool,

    // Zero-injection Shell_TrayWnd system tray proxy + pinned Dock tray icons
    last_tray_auto_recover: Option<Instant>,
    last_auto_update_check: Option<Instant>,
    dismissed_update_version: Option<String>,
    tray_icons: Vec<TrayIconItem>,
    pinned_tray_icons: Vec<TrayIconItem>,
    dock_tray_icon_versions: HashMap<String, u64>,
    last_dock_tray_click: Option<(TrayIconId, Instant)>,
    tray_sync_pending: bool,
    message_alerts: Vec<AppMessageAlert>,
    /// When set, the auto-hidden Dock is briefly peeking up to show a new-message icon bounce &
    /// red badge, then auto-retracts cleanly at this deadline (cancelled immediately on hover).
    alert_peek_until: Option<Instant>,
    last_alert_peek_at: Option<Instant>,

    // Desktop-docked state: Dock stays visibly docked while viewing Desktop!
    docked_on_desktop: bool,
    launchpad_open: bool,
    allow_global_hooks: bool,
    spotlight_hotkey_registered: bool,
    screenshot_hotkey_registered: bool,
    clipboard_hotkey_registered: bool,
    screenshot_hotkey_conflict: bool,
    clipboard_hotkey_conflict: bool,
    hotkey_recording_paused: bool,
    keep_awake: bool,
    do_not_disturb: bool,
    dnd_ext_on_streak: u8,
    hc_corner: Option<u8>,
    hc_since: Option<Instant>,
    hc_fired: Option<u8>,
    pending_launch_focus: Option<PendingLaunchFocus>,
    pending_tray_wake: Option<PendingTrayWake>,

    flyout_closed_at: Option<Instant>,
    preview_suppress_until: Option<Instant>,
    preview: PreviewPopup,
    own_pid: u32,
    wts_registered: bool,
    seen_fg_pids: HashSet<u32>,
    last_fg_pid: u32,
    last_hook_promote_at: Instant,
    hook_promote_followups_left: u8,

    // Declared LAST so GPU / DComp / child windows / hooks drop strictly before `DestroyWindow`!
    _owned_preview_hwnd: OwnedHwnd,
    _owned_sentinel_hwnd: OwnedHwnd,
    _owned_dock_hwnd: OwnedHwnd,
}

impl LiquidGlassDock {
    pub fn create(
        ipc_hwnd: HWND,
        shared_gpu: &SharedGpuContext,
    ) -> windows::core::Result<Box<Self>> {
        Self::create_with_config(ipc_hwnd, shared_gpu, DockConfig::load(), true)
    }

    pub fn create_with_config(
        ipc_hwnd: HWND,
        shared_gpu: &SharedGpuContext,
        config: DockConfig,
        enable_tray_proxy: bool,
    ) -> windows::core::Result<Box<Self>> {
        unsafe {
            let hinst = GetModuleHandleW(None)?;
            let cursor_arrow = LoadCursorW(None, IDC_ARROW)?;

            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(dock_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: DOCK_CLASS,
                hCursor: cursor_arrow,
                ..Default::default()
            });
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(sentinel_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: SENTINEL_CLASS,
                hCursor: cursor_arrow,
                ..Default::default()
            });
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(preview_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: PREVIEW_CLASS,
                hCursor: cursor_arrow,
                ..Default::default()
            });

            let monitors = system_status::enumerate_all_monitors();
            let primary = monitors[0];
            let (mon_rect, dpi) = (primary.rect, primary.dpi);
            let scale = dpi / 96.0;
            let init_canvas_h_dip = (config.dock_icon_size_dip.clamp(30.0, 50.0) + 22.0) + 56.0;
            let init_w_px = (960.0 * scale) as i32;
            let init_h_px = (init_canvas_h_dip * scale) as i32;
            let init_x = mon_rect.left + ((mon_rect.right - mon_rect.left) - init_w_px) / 2;
            let init_y = mon_rect.bottom - init_h_px;

            let owned_dock_hwnd = OwnedHwnd::new(CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
                DOCK_CLASS,
                w!("DeskPad Liquid Dock"),
                WS_POPUP,
                init_x,
                init_y,
                init_w_px,
                init_h_px,
                None,
                None,
                hinst,
                None,
            )?);
            let dock_hwnd = owned_dock_hwnd.raw();

            // Critical: exclude Dock from DXGI Desktop Duplication & GDI screen capture to prevent mirror feedback!
            let _ = SetWindowDisplayAffinity(dock_hwnd, WDA_EXCLUDEFROMCAPTURE);
            // Enable drag-and-drop pinning of shortcuts (.lnk/.exe/.url/folders) straight onto the Dock!
            DragAcceptFiles(dock_hwnd, true);
            let _ = ChangeWindowMessageFilterEx(dock_hwnd, WM_DROPFILES, MSGFLT_ALLOW, None);
            let _ = ChangeWindowMessageFilterEx(dock_hwnd, WM_COPYDATA, MSGFLT_ALLOW, None);
            let _ = ChangeWindowMessageFilterEx(dock_hwnd, 0x0049, MSGFLT_ALLOW, None); // WM_COPYGLOBALDATA

            // 3px invisible bottom-edge sentinel strip: 0% CPU when hidden, zero global hooks (anti-cheat safe!)
            let owned_sentinel_hwnd = OwnedHwnd::new(CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                SENTINEL_CLASS,
                w!("DeskPad Sentinel"),
                WS_POPUP,
                mon_rect.left,
                mon_rect.bottom - 3,
                mon_rect.right - mon_rect.left,
                3,
                None,
                None,
                hinst,
                None,
            )?);
            let sentinel_hwnd = owned_sentinel_hwnd.raw();
            let _ = SetLayeredWindowAttributes(sentinel_hwnd, COLORREF(0), 1, LWA_ALPHA);

            // DWM Acrylic live window thumbnail preview popup
            let owned_preview_hwnd = OwnedHwnd::new(CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                PREVIEW_CLASS,
                w!("DeskPad Preview"),
                WS_POPUP,
                0,
                0,
                220,
                148,
                None,
                None,
                hinst,
                None,
            )?);
            let preview_hwnd = owned_preview_hwnd.raw();
            let corner = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                preview_hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const _ as *const _,
                std::mem::size_of_val(&corner) as u32,
            );
            let margins = MARGINS {
                cxLeftWidth: -1,
                cxRightWidth: -1,
                cyTopHeight: -1,
                cyBottomHeight: -1,
            };
            let _ = DwmExtendFrameIntoClientArea(preview_hwnd, &margins);
            apply_preview_acrylic(preview_hwnd, false);

            let dc_props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                ..Default::default()
            };
            let preview_dc_target = shared_gpu.d2d_factory.CreateDCRenderTarget(&dc_props).ok();
            let preview_fmt_title = shared_gpu.fmt_small.clone();
            let preview_fmt_badge = shared_gpu.fmt_small_center.clone();

            let mut renderer = LiquidGlassRenderer::new_with_shared(
                shared_gpu,
                dock_hwnd,
                init_w_px as u32,
                init_h_px as u32,
                dpi,
                true,
            )?;

            // Load embedded DeskPad sapphire 3x3 icon for leftmost Launchpad slot (and free HICON cleanly!)
            let mut loaded_icon_keys = HashSet::new();
            let mut launchpad_icon_pixels = None;
            if let Ok(h) = LoadImageW(
                hinst,
                PCWSTR(1 as *const u16),
                IMAGE_ICON,
                64,
                64,
                LR_DEFAULTCOLOR,
            ) {
                let hicon = HICON(h.0);
                if let Some(px) = icon_loader::pixels_from_hicon(hicon) {
                    renderer.ensure_icon("sys:launchpad", &px);
                    if renderer.get_icon("sys:launchpad").is_some() {
                        loaded_icon_keys.insert("sys:launchpad".to_string());
                    }
                    launchpad_icon_pixels = Some(px);
                }
                let _ = DestroyIcon(hicon);
            }

            let taskbar_guard = TaskbarGuard::new();
            let tracker = WindowTracker::start(dock_hwnd);
            let taskbar_created_msg = RegisterWindowMessageW(w!("TaskbarCreated"));
            let status = system_status::query_system_status();
            let own_pid = GetCurrentProcessId();
            let top_bar = TopMenuBar::create(
                shared_gpu,
                dock_hwnd,
                mon_rect,
                dpi,
                config.enabled && config.top_bar_enabled,
                config.top_bar_auto_hide_in_fullscreen,
                config.top_bar_show_perf_monitor,
                enable_tray_proxy,
            )
            .ok();
            let flyout = StatusFlyout::create(shared_gpu, dock_hwnd, dpi, status.clone()).ok();
            let context_menu = AcrylicContextMenu::create(shared_gpu, dock_hwnd, dpi).ok();
            let tray_proxy = if enable_tray_proxy {
                TrayProxy::start(dock_hwnd).ok()
            } else {
                None
            };
            let win_key_hook = if enable_tray_proxy {
                Some(WinKeyHook::new(
                    ipc_hwnd,
                    config.win_key_launchpad,
                    config.spotlight_hotkey_enabled,
                ))
            } else {
                None
            };

            let init_dock_dark = theme::resolve_dock_is_dark(
                config.dock_theme_mode,
                config.theme_mode,
                system_status::is_system_light_theme(),
            );
            let inner = Rc::new_cyclic(|weak| {
                RefCell::new(LiquidGlassDockInner {
                    self_weak: weak.clone(),
                    dock_hwnd,
                    sentinel_hwnd,
                    secondary_sentinels: Vec::new(),
                    ipc_hwnd,
                    taskbar_created_msg,
                    config,
                    taskbar_guard,
                    tracker,
                    vsync: None,
                    flyout,
                    top_bar,
                    secondary_top_bars: Vec::new(),
                    context_menu,
                    tray_proxy,
                    win_key_hook,
                    shared_gpu: shared_gpu.clone(),
                    renderer,
                    monitors,
                    mon_rect,
                    dpi,
                    win_left_px: init_x,
                    win_top_px: init_y,
                    vis: DockVisibility::Hidden,
                    slide: Spring1D::new(0.0),
                    shown_at: Instant::now(),
                    arm_since: None,
                    leave_since: None,
                    last_frame: Instant::now(),
                    last_render: Instant::now() - Duration::from_secs(1),
                    needs_render: false,
                    anim_running: false,
                    anim_timer_fast: false,
                    idle_timer_ms: 16,
                    last_bg_change: Instant::now(),
                    status_tick_count: 0,
                    tray_zorder_checks_left: 0,
                    menu_open: false,
                    pending_menu_ctx: PendingContextMenu::None,
                    panel_light_theme: false,
                    dock_dark_theme: init_dock_dark,
                    dock_dark_t: Spring1D::new(if init_dock_dark { 1.0 } else { 0.0 }),
                    apps: Vec::new(),
                    unpinned_order: Vec::new(),
                    loaded_icon_keys,
                    launchpad_icon_pixels,
                    placeholder_icon_keys: HashSet::new(),
                    pending_async_icons: Arc::new(Mutex::new(Vec::new())),
                    loading_icon_keys: HashSet::new(),
                    win_refresh_pending: false,
                    deferred_win_refresh_after_drag: false,
                    last_win_refresh_at: Instant::now() - Duration::from_secs(1),
                    theme_sync_pending: false,
                    resolved_icon_paths: HashMap::new(),
                    resolved_aumids: HashMap::new(),
                    unresolved_proxy_icon_keys: HashSet::new(),
                    status,
                    hover: None,
                    hover_since: None,
                    launchpad_hover: Spring1D::new(0.0),
                    launchpad_div_hover: Spring1D::new(0.0),
                    running_div_hover: Spring1D::new(0.0),
                    trash_div_hover: Spring1D::new(0.0),
                    finder_hover: Spring1D::new(0.0),
                    finder_bounce_t: 0.0,
                    finder_bounce_launch: false,
                    finder_icon_loaded: false,
                    finder_windows: Vec::new(),
                    finder_is_foreground: false,
                    trash_hover: Spring1D::new(0.0),
                    trash_bounce_t: 0.0,
                    trash_status: system_status::RecycleBinStatus::default(),
                    pending_trash_status: Arc::new(Mutex::new(None)),
                    trash_loading: Arc::new(AtomicBool::new(false)),
                    trash_icons_loaded: false,
                    picked_folder_slot: Arc::new(Mutex::new(None)),
                    mouse_dip: (-1000.0, -1000.0),
                    mouse_glow_pos: (-1000.0, -1000.0),
                    mouse_glow: 0.0,
                    mouse_glow_target: 0.0,
                    mouse_sweep_active_until: None,
                    tracking_mouse_leave: false,
                    drag: None,
                    fs_arm_since: None,
                    fs_first_tap_at: None,
                    fs_lifted_since_tap: false,
                    last_tray_auto_recover: None,
                    last_auto_update_check: None,
                    dismissed_update_version: None,
                    tray_icons: Vec::new(),
                    pinned_tray_icons: Vec::new(),
                    dock_tray_icon_versions: HashMap::new(),
                    last_dock_tray_click: None,
                    tray_sync_pending: false,
                    message_alerts: Vec::new(),
                    alert_peek_until: None,
                    last_alert_peek_at: None,
                    docked_on_desktop: false,
                    launchpad_open: false,
                    allow_global_hooks: enable_tray_proxy,
                    spotlight_hotkey_registered: false,
                    screenshot_hotkey_registered: false,
                    clipboard_hotkey_registered: false,
                    screenshot_hotkey_conflict: false,
                    clipboard_hotkey_conflict: false,
                    hotkey_recording_paused: false,
                    keep_awake: false,
                    do_not_disturb: system_status::query_do_not_disturb()
                        && !system_status::is_auto_fullscreen_quiet_context(&[]),
                    dnd_ext_on_streak: 0,
                    hc_corner: None,
                    hc_since: None,
                    hc_fired: None,
                    pending_launch_focus: None,
                    pending_tray_wake: None,
                    flyout_closed_at: None,
                    preview_suppress_until: None,
                    preview: PreviewPopup {
                        hwnd: preview_hwnd,
                        dc_target: preview_dc_target,
                        fmt_title: preview_fmt_title,
                        fmt_badge: preview_fmt_badge,
                        app_key: String::new(),
                        cards: Vec::new(),
                        hovered_card: None,
                        hovered_close: None,
                        visible: false,
                        is_light: false,
                    },
                    own_pid,
                    wts_registered: false,
                    seen_fg_pids: HashSet::new(),
                    last_fg_pid: 0,
                    last_hook_promote_at: Instant::now() - Duration::from_secs(10),
                    hook_promote_followups_left: 0,
                    _owned_preview_hwnd: owned_preview_hwnd,
                    _owned_sentinel_hwnd: owned_sentinel_hwnd,
                    _owned_dock_hwnd: owned_dock_hwnd,
                })
            });

            bind_wnd_rc(dock_hwnd, &inner);
            bind_wnd_rc(sentinel_hwnd, &inner);
            bind_wnd_rc(preview_hwnd, &inner);

            {
                let mut dock = inner.borrow_mut();
                if enable_tray_proxy {
                    dock.wts_registered =
                        WTSRegisterSessionNotification(dock_hwnd, NOTIFY_FOR_THIS_SESSION) != 0;
                }

                dock.refresh_running_apps();
                dock.ensure_trash_icons_loaded();
                dock.refresh_trash_status();
                dock.sync_power_saver_mode();
                dock.apply_config_state();
                dock.sync_spotlight_hotkey();
                dock.sync_control_states_ui();
                let init_status = dock.status.clone();
                dock.for_each_top_bar_mut(|tb| tb.set_status(init_status.clone()));
                dock.sync_top_bar_live_state();
                dock.sync_adaptive_theme();
            }

            // Gentle timers: 1.5s status refresh, 300ms tray-peek check, 80ms passive fullscreen edge check (<0.01% CPU)
            let _ = SetTimer(dock_hwnd, DOCK_STATUS_TIMER, 1500, None);
            let _ = SetTimer(dock_hwnd, DOCK_PEEK_TIMER, 200, None);
            let _ = SetTimer(dock_hwnd, DOCK_EDGE_WATCH_TIMER, 80, None);
            // Deferred one-shot TaskbarCreated broadcast AFTER GetMessageW is pumping & TaskbarGuard settled,
            // and staggered 1.2s WMI/WinRT probe init so TopBar & Dock paint Frame 1 with zero service contention!
            if enable_tray_proxy {
                let _ = SetTimer(dock_hwnd, DOCK_TRAY_INIT_TIMER, 450, None);
                let _ = SetTimer(dock_hwnd, DOCK_SERVICES_INIT_TIMER, 1200, None);
                // Non-blocking background update check 15s after startup (zero logon impact!)
                let _ = SetTimer(dock_hwnd, DOCK_UPDATE_CHECK_TIMER, 15_000, None);
            }

            Ok(Box::new(Self {
                dock_hwnd,
                sentinel_hwnd,
                inner,
            }))
        }
    }

    pub fn config_snapshot(&self) -> DockConfig {
        self.inner
            .try_borrow()
            .map(|d| d.config.clone())
            .unwrap_or_default()
    }

    #[cfg(test)]
    pub fn has_flyout(&self) -> bool {
        self.inner
            .try_borrow()
            .map(|d| d.flyout.is_some())
            .unwrap_or(false)
    }

    #[cfg(test)]
    pub fn has_top_bar(&self) -> bool {
        self.inner
            .try_borrow()
            .map(|d| d.top_bar.is_some())
            .unwrap_or(false)
    }

    #[cfg(test)]
    pub fn has_context_menu(&self) -> bool {
        self.inner
            .try_borrow()
            .map(|d| d.context_menu.is_some())
            .unwrap_or(false)
    }

    #[cfg(test)]
    pub fn has_system_icon(&self, key: &str) -> bool {
        self.inner
            .try_borrow()
            .map(|d| d.renderer.get_icon(key).is_some())
            .unwrap_or(false)
    }

    pub fn is_top_bar_active(&self) -> bool {
        self.inner
            .try_borrow()
            .map(|d| d.is_top_bar_active())
            .unwrap_or(false)
    }

    pub fn panel_light_theme(&self) -> bool {
        self.inner
            .try_borrow()
            .map(|d| d.panel_light_theme())
            .unwrap_or(false)
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        if let Ok(mut d) = self.inner.try_borrow_mut() {
            d.set_enabled(enabled);
        }
    }

    pub fn set_top_bar_enabled(&mut self, enabled: bool) {
        if let Ok(mut d) = self.inner.try_borrow_mut() {
            d.set_top_bar_enabled(enabled);
        }
    }

    pub fn set_auto_hide(&mut self, auto_hide: bool) {
        if let Ok(mut d) = self.inner.try_borrow_mut() {
            d.set_auto_hide(auto_hide);
        }
    }

    pub fn set_always_on_desktop(&mut self, always_on_desktop: bool) {
        if let Ok(mut d) = self.inner.try_borrow_mut() {
            d.set_always_on_desktop(always_on_desktop);
        }
    }

    pub fn set_win_key_launchpad(&mut self, enabled: bool) {
        if let Ok(mut d) = self.inner.try_borrow_mut() {
            d.set_win_key_launchpad(enabled);
        }
    }

    pub fn set_hide_native_taskbar(&mut self, hide: bool) {
        if let Ok(mut d) = self.inner.try_borrow_mut() {
            d.set_hide_native_taskbar(hide);
        }
    }

    pub fn toggle_keep_awake(&mut self) {
        if let Ok(mut d) = self.inner.try_borrow_mut() {
            d.toggle_keep_awake();
        }
    }

    pub fn toggle_do_not_disturb(&mut self) {
        if let Ok(mut d) = self.inner.try_borrow_mut() {
            d.toggle_do_not_disturb();
        }
    }

    pub fn empty_trash(&mut self) {
        if let Ok(mut d) = self.inner.try_borrow_mut() {
            d.empty_trash();
        }
    }

    pub fn open_settings_panel(&mut self) {
        if let Ok(mut d) = self.inner.try_borrow_mut() {
            d.open_settings_panel();
        }
    }

    pub fn restore_on_exit(&mut self) {
        if let Ok(mut d) = self.inner.try_borrow_mut() {
            d.restore_on_exit();
        }
    }

    pub fn on_vault_changed(&mut self) {
        if let Ok(mut d) = self.inner.try_borrow_mut() {
            d.on_vault_changed();
        }
    }

    pub fn is_path_pinned(&self, path: &Path) -> Option<String> {
        self.inner
            .try_borrow()
            .ok()
            .and_then(|d| d.is_path_pinned(path))
    }

    pub fn pin_path_from_launchpad(&mut self, path: &Path, display_name: &str) -> bool {
        self.inner
            .try_borrow_mut()
            .map(|mut d| d.pin_path_from_launchpad(path, display_name))
            .unwrap_or(false)
    }

    pub fn unpin_by_match_key(&mut self, match_key: &str) {
        if let Ok(mut d) = self.inner.try_borrow_mut() {
            d.unpin_by_match_key(match_key);
        }
    }

    pub fn on_launchpad_opened(&mut self) {
        if let Ok(mut d) = self.inner.try_borrow_mut() {
            d.on_launchpad_opened();
        }
    }

    pub fn on_launchpad_closed(&mut self) {
        if let Ok(mut d) = self.inner.try_borrow_mut() {
            d.on_launchpad_closed();
        }
    }
}

impl Drop for LiquidGlassDock {
    fn drop(&mut self) {
        let preview_hwnd = if let Ok(mut d) = self.inner.try_borrow_mut() {
            d.restore_on_exit();
            d.top_bar = None;
            d.secondary_top_bars.clear();
            d.flyout = None;
            d.context_menu = None;
            d.vsync = None;
            d.destroy_secondary_sentinels();
            unsafe {
                let _ = KillTimer(d.dock_hwnd, DOCK_ANIM_TIMER);
                let _ = KillTimer(d.dock_hwnd, DOCK_STATUS_TIMER);
                let _ = KillTimer(d.dock_hwnd, DOCK_PEEK_TIMER);
                let _ = KillTimer(d.dock_hwnd, DOCK_EDGE_WATCH_TIMER);
                let _ = KillTimer(d.dock_hwnd, DOCK_TRAY_INIT_TIMER);
                let _ = KillTimer(d.dock_hwnd, DOCK_TRAY_ZORDER_TIMER);
                let _ = KillTimer(d.dock_hwnd, DOCK_SERVICES_INIT_TIMER);
                let _ = KillTimer(d.dock_hwnd, DOCK_WAKE_RECOVERY_TIMER);
                let _ = KillTimer(d.dock_hwnd, DOCK_LAUNCH_FOCUS_TIMER);
                let _ = KillTimer(d.dock_hwnd, DOCK_TRAY_RECOVER_TIMER);
                let _ = KillTimer(d.dock_hwnd, DOCK_UPDATE_CHECK_TIMER);
                let _ = KillTimer(d.dock_hwnd, DOCK_TRAY_WAKE_TIMER);
                let _ = KillTimer(d.dock_hwnd, DOCK_WIN_DEBOUNCE_TIMER);
                let _ = KillTimer(d.dock_hwnd, DOCK_THEME_DEBOUNCE_TIMER);
                let _ = KillTimer(d.dock_hwnd, DOCK_TRAY_SYNC_DEBOUNCE_TIMER);
                if d.wts_registered && !d.dock_hwnd.is_invalid() {
                    let _ = WTSUnRegisterSessionNotification(d.dock_hwnd);
                    d.wts_registered = false;
                }
            }
            d.preview.hwnd
        } else {
            HWND::default()
        };
        unsafe {
            unbind_wnd_rc::<LiquidGlassDockInner>(preview_hwnd);
            unbind_wnd_rc::<LiquidGlassDockInner>(self.sentinel_hwnd);
            unbind_wnd_rc::<LiquidGlassDockInner>(self.dock_hwnd);
        }
    }
}

impl LiquidGlassDockInner {

    fn primary_monitor(&self) -> MonitorDescriptor {
        self.monitors.first().copied().unwrap_or_else(|| {
            let (rect, dpi) = primary_monitor_info();
            MonitorDescriptor {
                rect,
                dpi,
                is_primary: true,
            }
        })
    }

    fn for_each_top_bar_mut(&mut self, mut f: impl FnMut(&mut TopMenuBar)) {
        if let Some(ref mut tb) = self.top_bar {
            f(tb);
        }
        for tb in &mut self.secondary_top_bars {
            f(tb);
        }
    }

    fn top_bar_bottom_for_monitor(&self, mon_rect: RECT, dpi: f32) -> i32 {
        if let Some(ref tb) = self.top_bar {
            if tb.mon_rect() == mon_rect {
                return tb.bar_bottom_screen_y();
            }
        }
        for tb in &self.secondary_top_bars {
            if tb.mon_rect() == mon_rect {
                return tb.bar_bottom_screen_y();
            }
        }
        mon_rect.top + (30.0 * (dpi / 96.0)).round() as i32
    }

    /// Synchronizes deep battery power-saver & integrated-GPU DWM protection across BOTH the VSync
    /// cadence engine (`anim.rs`) and the Liquid Glass backdrop pipeline (`liquid_glass.rs`):
    /// - Battery + saver ON: exact integer VSync stride (e.g. 240Hz -> 120Hz) + zero-handle static
    ///   Liquid Glass refraction (drops ~19 MiB full-screen DXGI mirror, zero VRAM churn on battery!).
    /// - Integrated GPU (Optimus / AMD hybrid laptops): automatically uses zero-handle static Liquid
    ///   Glass so `WDA_EXCLUDEFROMCAPTURE + IDXGIOutputDuplication` NEVER forces iGPU `dwm.exe` to
    ///   disable MPO or double-render the full 2.5K/4K screen during window minimize/restore!
    /// - Discrete GPU on AC power: full native refresh rate + real-time 30Hz DXGI desktop refraction.
    fn sync_power_saver_mode(&mut self) {
        let eco = !self.status.plugged_in && self.config.battery_saver_dock_fps;
        anim::set_battery_power_saver(eco);
        let static_glass = eco || self.renderer.is_integrated_gpu();
        self.renderer.set_static_backdrop_only(static_glass);
        if self.vis == DockVisibility::Shown && !self.anim_timer_fast {
            self.set_anim_timer_idle();
        }
    }

    /// Synchronizes secondary monitor Top Menu Bars with `self.monitors[1..]`.
    /// On single-monitor setups (or when `multi_monitor_top_bar` is OFF), guarantees zero extra
    /// windows and zero extra VRAM allocation!
    fn sync_secondary_top_bars(&mut self) {
        let want_secondary = self.config.enabled
            && self.config.top_bar_enabled
            && self.config.multi_monitor_top_bar
            && self.monitors.len() > 1;
        if !want_secondary {
            for tb in &mut self.secondary_top_bars {
                tb.restore_on_exit();
            }
            self.secondary_top_bars.clear();
            return;
        }

        let target_mons: Vec<MonitorDescriptor> = self.monitors[1..].to_vec();
        let mut existing = std::mem::take(&mut self.secondary_top_bars);
        let mut next = Vec::with_capacity(target_mons.len());
        let mut created_any = false;

        let status = self.status.clone();
        let tray_len = self.tray_icons.len();
        let pinned_trays = self.pinned_tray_icons.clone();
        let has_hidden_alert = has_collapsed_tray_alert(
            &self.message_alerts,
            &self.tray_icons,
            &self.pinned_tray_icons,
        );
        let alerted_keys = collect_alerted_tray_keys(&self.message_alerts, &self.tray_icons);
        let conn = connectivity::get_cached_snapshot().summary;
        let bright = brightness::get_cached_snapshot();
        let media = media_control::get_cached_snapshot();
        let perf = perf_monitor::get_cached_snapshot();
        let update_snap = updater::get_snapshot();

        if self.shared_gpu.is_device_lost() {
            if let Ok(fresh) = SharedGpuContext::acquire_recovered(&self.shared_gpu.d3d_device) {
                self.shared_gpu = fresh;
            }
        }
        for m in target_mons {
            if let Some(pos) = existing.iter().position(|tb| tb.mon_rect() == m.rect) {
                let mut tb = existing.remove(pos);
                if (tb.dpi() - m.dpi).abs() >= 0.5 {
                    tb.update_monitor(m.rect, m.dpi);
                } else {
                    tb.refresh_upper_monitor_flag();
                }
                tb.set_enabled(true);
                tb.set_auto_hide_in_fullscreen(self.config.top_bar_auto_hide_in_fullscreen);
                tb.set_show_perf_monitor(self.config.top_bar_show_perf_monitor);
                next.push(tb);
            } else if let Ok(mut tb) = TopMenuBar::create(
                &self.shared_gpu,
                self.dock_hwnd,
                m.rect,
                m.dpi,
                true,
                self.config.top_bar_auto_hide_in_fullscreen,
                self.config.top_bar_show_perf_monitor,
                self.allow_global_hooks,
            ) {
                tb.set_status(status.clone());
                tb.set_tray_state(tray_len, pinned_trays.clone());
                tb.set_tray_alert(has_hidden_alert, alerted_keys.clone());
                tb.set_control_states(self.keep_awake, self.do_not_disturb);
                tb.set_connectivity(conn.clone());
                tb.set_brightness(bright.available, bright.percent);
                tb.set_media(media.clone());
                tb.set_perf(perf);
                tb.set_update_snapshot(update_snap.clone());
                tb.set_dismissed_update_version(self.dismissed_update_version.clone());
                tb.set_launchpad_open(self.launchpad_open);
                next.push(tb);
                created_any = true;
            }
        }

        for mut obsolete in existing {
            obsolete.restore_on_exit();
        }
        self.secondary_top_bars = next;
        if created_any {
            if let Some(ref proxy) = self.tray_proxy {
                proxy.ensure_topmost();
            }
        }
    }

    fn destroy_secondary_sentinels(&mut self) {
        unsafe {
            for hwnd in self.secondary_sentinels.drain(..) {
                if !hwnd.is_invalid() {
                    unbind_wnd_rc::<LiquidGlassDockInner>(hwnd);
                    let _ = DestroyWindow(hwnd);
                }
            }
        }
    }

    fn sync_secondary_sentinels(&mut self) {
        self.destroy_secondary_sentinels();
        if !self.config.enabled
            || !self.config.auto_hide
            || !self.config.dock_follow_cursor_monitor
            || self.monitors.len() <= 1
        {
            return;
        }
        let Some(rc) = self.self_weak.upgrade() else {
            return;
        };
        unsafe {
            let Ok(hinst) = GetModuleHandleW(None) else {
                return;
            };
            for m in self.monitors.iter().skip(1) {
                if let Ok(hwnd) = CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                    SENTINEL_CLASS,
                    w!("DeskPad Secondary Sentinel"),
                    WS_POPUP,
                    m.rect.left,
                    m.rect.bottom - 3,
                    (m.rect.right - m.rect.left).max(1),
                    3,
                    None,
                    None,
                    hinst,
                    None,
                ) {
                    let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 1, LWA_ALPHA);
                    bind_wnd_rc(hwnd, &rc);
                    let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    self.secondary_sentinels.push(hwnd);
                }
            }
        }
    }

    /// Seamlessly relocates the Liquid Glass Dock onto another connected monitor (`mon`) with exact
    /// per-monitor DPI scaling and fresh Liquid Glass backdrop capture.
    fn switch_dock_to_monitor(&mut self, mon: MonitorDescriptor) {
        if self.mon_rect == mon.rect && (self.dpi - mon.dpi).abs() < 0.5 {
            return;
        }
        self.mon_rect = mon.rect;
        self.dpi = mon.dpi;
        self.hide_preview();
        self.renderer.end_capture_session();
        if !self.is_flyout_open() {
            if let Some(ref mut f) = self.flyout {
                f.update_dpi(mon.dpi);
            }
        }
        if !self.is_context_menu_open() {
            if let Some(ref mut cm) = self.context_menu {
                cm.update_dpi(mon.dpi);
            }
        }
        self.update_dock_window_geometry();
    }

    pub fn set_multi_monitor_top_bar(&mut self, enabled: bool) {
        self.config.multi_monitor_top_bar = enabled;
        self.config.save();
        self.monitors = system_status::enumerate_all_monitors();
        self.sync_secondary_top_bars();
        self.sync_top_bar_live_state();
        self.sync_adaptive_theme();
    }

    pub fn set_dock_follow_cursor_monitor(&mut self, enabled: bool) {
        self.config.dock_follow_cursor_monitor = enabled;
        self.config.save();
        self.monitors = system_status::enumerate_all_monitors();
        self.sync_secondary_sentinels();
        if !enabled {
            let primary = self.primary_monitor();
            self.switch_dock_to_monitor(primary);
        }
    }

    pub fn apply_config_state(&mut self) {
        let tb_on = self.config.enabled && self.config.top_bar_enabled;
        if let Some(ref mut tb) = self.top_bar {
            tb.set_enabled(tb_on);
        }
        self.sync_secondary_top_bars();
        if !self.config.enabled {
            self.hide_immediately();
            self.destroy_secondary_sentinels();
            unsafe {
                let _ = ShowWindow(self.sentinel_hwnd, SW_HIDE);
            }
            if self.taskbar_guard.is_active() {
                self.taskbar_guard.restore(&mut self.config);
            }
            return;
        }

        if self.config.hide_native_taskbar {
            self.taskbar_guard.enable(&mut self.config);
        } else if self.taskbar_guard.is_active() {
            self.taskbar_guard.restore(&mut self.config);
        }
        // Re-pin TrayProxy above Explorer after SHAppBarMessage so Explorer never steals Z-rank #1!
        if let Some(ref proxy) = self.tray_proxy {
            proxy.ensure_topmost();
        }

        self.update_dock_window_geometry();
        self.sync_secondary_sentinels();
        self.position_sentinel();
        if self.config.auto_hide {
            unsafe {
                let _ = ShowWindow(self.sentinel_hwnd, SW_SHOWNOACTIVATE);
            }
            self.sync_desktop_docked_state();
            if self.vis == DockVisibility::Hidden {
                self.renderer.end_capture_session();
            }
        } else {
            unsafe {
                let _ = ShowWindow(self.sentinel_hwnd, SW_HIDE);
            }
            self.show_dock();
        }
        self.sync_top_bar_live_state();
    }

    pub fn set_top_bar_enabled(&mut self, enabled: bool) {
        self.config.top_bar_enabled = enabled;
        self.config.save();
        let active = self.config.enabled && enabled;
        if let Some(ref mut tb) = self.top_bar {
            tb.set_enabled(active);
            if active {
                tb.set_status(self.status.clone());
                tb.set_tray_state(self.tray_icons.len(), self.pinned_tray_icons.clone());
            }
        }
        self.sync_secondary_top_bars();
        if active {
            self.sync_alerts_ui();
            self.sync_top_bar_live_state();
            self.sync_adaptive_theme();
            if self.config.top_bar_show_perf_monitor {
                perf_monitor::request_async_refresh(self.dock_hwnd);
            }
        } else {
            perf_monitor::shutdown();
        }
        self.update_dock_window_geometry();
        if self.vis == DockVisibility::Shown {
            self.request_render();
        }
    }

    pub fn set_top_bar_auto_hide_in_fullscreen(&mut self, auto_hide: bool) {
        self.config.top_bar_auto_hide_in_fullscreen = auto_hide;
        self.config.save();
        self.for_each_top_bar_mut(|tb| tb.set_auto_hide_in_fullscreen(auto_hide));
    }

    pub fn set_top_bar_show_perf_monitor(&mut self, show: bool) {
        self.config.top_bar_show_perf_monitor = show;
        self.config.save();
        self.for_each_top_bar_mut(|tb| tb.set_show_perf_monitor(show));
        if show && self.is_top_bar_active() {
            perf_monitor::request_async_refresh(self.dock_hwnd);
        } else {
            perf_monitor::shutdown();
        }
    }

    pub fn is_top_bar_active(&self) -> bool {
        self.config.enabled && self.config.top_bar_enabled && self.top_bar.is_some()
    }

    fn shows_inline_status(&self) -> bool {
        !self.is_top_bar_active()
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.config.enabled = enabled;
        self.config.save();
        self.apply_config_state();
    }

    pub fn set_hide_native_taskbar(&mut self, hide: bool) {
        self.config.hide_native_taskbar = hide;
        self.config.save();
        self.apply_config_state();
    }

    pub fn set_auto_hide(&mut self, auto_hide: bool) {
        self.config.auto_hide = auto_hide;
        self.config.save();
        self.apply_config_state();
    }

    pub fn set_always_on_desktop(&mut self, always_on_desktop: bool) {
        self.config.dock_always_on_desktop = always_on_desktop;
        self.config.save();
        self.sync_desktop_docked_state();
    }

    pub fn set_win_key_launchpad(&mut self, enabled: bool) {
        self.config.win_key_launchpad = enabled;
        self.config.save();
        if let Some(ref mut hook) = self.win_key_hook {
            hook.set_enabled(enabled);
        }
    }

    fn begin_pending_launch_focus(
        &mut self,
        expect_explorer: bool,
        title_hint: Option<&str>,
    ) {
        let mut baseline = HashMap::new();
        for w in &self.finder_windows {
            baseline.insert(w.hwnd.0 as isize, w.title.clone());
        }
        for app in &self.apps {
            for w in &app.windows {
                baseline.insert(w.hwnd.0 as isize, w.title.clone());
            }
        }
        self.pending_launch_focus = Some(PendingLaunchFocus {
            started_at: Instant::now(),
            baseline_windows: baseline,
            expect_explorer,
            title_hint_lower: title_hint
                .map(|s| s.trim().to_lowercase())
                .filter(|s| !s.is_empty()),
        });
        unsafe {
            let _ = SetTimer(self.dock_hwnd, DOCK_LAUNCH_FOCUS_TIMER, 80, None);
        }
    }

    /// Because the Dock is `WS_EX_NOACTIVATE` (so hovering/clicking controls never flickers foreground apps),
    /// Windows Foreground Lock can push newly spawned apps, folders, or Recycle Bin windows BEHIND the
    /// active window. This zero-idle-cost watcher promotes the newly opened window (or reused Win11 Explorer
    /// tab) straight to the foreground the instant it appears, then disarms itself immediately!
    fn check_pending_launch_focus(&mut self) {
        let Some(ref pending) = self.pending_launch_focus else {
            return;
        };
        let elapsed = pending.started_at.elapsed();
        if elapsed > Duration::from_millis(3500) {
            self.pending_launch_focus = None;
            unsafe {
                let _ = KillTimer(self.dock_hwnd, DOCK_LAUNCH_FOCUS_TIMER);
            }
            return;
        }

        let mut target_hwnd: Option<HWND> = None;

        // Pass A: Any brand-new visible top-level window not present before the Dock click
        // (prefers explorer.exe when launching Finder/a folder/Recycle Bin, otherwise any new app window).
        if pending.expect_explorer {
            for w in &self.finder_windows {
                if !pending.baseline_windows.contains_key(&(w.hwnd.0 as isize)) {
                    target_hwnd = Some(w.hwnd);
                    break;
                }
            }
            if target_hwnd.is_none() {
                for app in &self.apps {
                    if app.key.ends_with("\\explorer.exe") || app.key == "explorer.exe" {
                        for w in &app.windows {
                            if !pending.baseline_windows.contains_key(&(w.hwnd.0 as isize)) {
                                target_hwnd = Some(w.hwnd);
                                break;
                            }
                        }
                    }
                    if target_hwnd.is_some() {
                        break;
                    }
                }
            }
        } else {
            for app in &self.apps {
                for w in &app.windows {
                    if !pending.baseline_windows.contains_key(&(w.hwnd.0 as isize)) {
                        target_hwnd = Some(w.hwnd);
                        break;
                    }
                }
                if target_hwnd.is_some() {
                    break;
                }
            }
            if target_hwnd.is_none() {
                for w in &self.finder_windows {
                    if !pending.baseline_windows.contains_key(&(w.hwnd.0 as isize)) {
                        target_hwnd = Some(w.hwnd);
                        break;
                    }
                }
            }
        }

        // Pass B: Windows 11 tabbed Explorer reused an existing window (title changed to opened folder/Recycle Bin,
        // or the requested folder/Recycle Bin was already open in a background Explorer window).
        if target_hwnd.is_none() && pending.expect_explorer {
            for w in &self.finder_windows {
                if let Some(prev_title) = pending.baseline_windows.get(&(w.hwnd.0 as isize)) {
                    if prev_title != &w.title {
                        target_hwnd = Some(w.hwnd);
                        break;
                    }
                }
            }
            if target_hwnd.is_none() && elapsed >= Duration::from_millis(280) {
                if let Some(ref hint) = pending.title_hint_lower {
                    for w in &self.finder_windows {
                        if w.title.to_lowercase().contains(hint.as_str()) {
                            target_hwnd = Some(w.hwnd);
                            break;
                        }
                    }
                }
            }
            if target_hwnd.is_none() {
                for app in &self.apps {
                    if app.key.ends_with("\\explorer.exe") || app.key == "explorer.exe" {
                        for w in &app.windows {
                            if let Some(prev_title) = pending.baseline_windows.get(&(w.hwnd.0 as isize)) {
                                if prev_title != &w.title {
                                    target_hwnd = Some(w.hwnd);
                                    break;
                                }
                            }
                        }
                        if target_hwnd.is_none() && elapsed >= Duration::from_millis(280) {
                            if let Some(ref hint) = pending.title_hint_lower {
                                for w in &app.windows {
                                    if w.title.to_lowercase().contains(hint.as_str()) {
                                        target_hwnd = Some(w.hwnd);
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    if target_hwnd.is_some() {
                        break;
                    }
                }
            }
        }

        if let Some(hwnd) = target_hwnd {
            self.pending_launch_focus = None;
            unsafe {
                let _ = KillTimer(self.dock_hwnd, DOCK_LAUNCH_FOCUS_TIMER);
            }
            window_tracker::activate_window(hwnd);
        }
    }

    pub fn panel_light_theme(&self) -> bool {
        self.panel_light_theme
    }

    fn tick_hot_corners(&mut self, pt: POINT, m: RECT, tier: WindowFullscreenTier) {
        // Stay 100% silent in fullscreen games, during UI menus/flyouts, during drags, or when DeskPad itself is focused
        if tier == WindowFullscreenTier::GameFullscreen
            || self.launchpad_open
            || self.is_context_menu_open()
            || self.is_flyout_open()
            || self.drag.is_some()
        {
            self.hc_corner = None;
            self.hc_since = None;
            return;
        }
        unsafe {
            let ldown = (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0;
            let rdown = (GetAsyncKeyState(VK_RBUTTON.0 as i32) as u16 & 0x8000) != 0;
            if ldown || rdown {
                self.hc_corner = None;
                self.hc_since = None;
                return;
            }
            let fg = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
            if !fg.is_invalid() {
                let mut pid = 0u32;
                windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(fg, Some(&mut pid));
                if pid == self.own_pid {
                    self.hc_corner = None;
                    self.hc_since = None;
                    return;
                }
            }
        }

        let zone = 10;
        let hysteresis = 28;
        let active_corner: Option<u8> = if pt.x <= m.left + zone && pt.y <= m.top + zone {
            Some(0) // top_left
        } else if pt.x >= m.right - zone && pt.y <= m.top + zone {
            Some(1) // top_right
        } else if pt.x <= m.left + zone && pt.y >= m.bottom - zone {
            Some(2) // bottom_left
        } else if pt.x >= m.right - zone && pt.y >= m.bottom - zone {
            Some(3) // bottom_right
        } else {
            None
        };

        // Re-arm once cursor moves outside the 28px hysteresis radius around the fired corner
        if let Some(fired) = self.hc_fired {
            let still_near = match fired {
                0 => pt.x <= m.left + hysteresis && pt.y <= m.top + hysteresis,
                1 => pt.x >= m.right - hysteresis && pt.y <= m.top + hysteresis,
                2 => pt.x <= m.left + hysteresis && pt.y >= m.bottom - hysteresis,
                _ => pt.x >= m.right - hysteresis && pt.y >= m.bottom - hysteresis,
            };
            if !still_near {
                self.hc_fired = None;
            }
        }

        let Some(corner) = active_corner else {
            self.hc_corner = None;
            self.hc_since = None;
            return;
        };

        if self.hc_fired == Some(corner) {
            return;
        }

        let hc = self.config.hot_corners;
        let action = match corner {
            0 => hc.top_left,
            1 => hc.top_right,
            2 => hc.bottom_left,
            _ => hc.bottom_right,
        };
        if action == HotCornerAction::Off {
            self.hc_corner = None;
            self.hc_since = None;
            return;
        }

        if self.hc_corner != Some(corner) {
            self.hc_corner = Some(corner);
            self.hc_since = Some(Instant::now());
            return;
        }

        if let Some(since) = self.hc_since {
            if since.elapsed() >= Duration::from_millis(200) {
                self.hc_fired = Some(corner);
                self.hc_corner = None;
                self.hc_since = None;
                self.execute_hot_corner_action(action);
            }
        }
    }

    fn execute_hot_corner_action(&mut self, action: HotCornerAction) {
        unsafe {
            match action {
                HotCornerAction::Off => {}
                HotCornerAction::Launchpad => {
                    let _ = PostMessageW(self.ipc_hwnd, WM_DESKPAD_TOGGLE, WPARAM(0), LPARAM(0));
                }
                HotCornerAction::Spotlight => {
                    let _ = PostMessageW(
                        self.ipc_hwnd,
                        WM_DESKPAD_TOGGLE_SPOTLIGHT,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
                HotCornerAction::Screenshot => {
                    let _ = PostMessageW(
                        self.ipc_hwnd,
                        WM_DESKPAD_START_SCREENSHOT,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
                HotCornerAction::Clipboard => {
                    let _ = PostMessageW(
                        self.ipc_hwnd,
                        WM_DESKPAD_TOGGLE_CLIPBOARD,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
                HotCornerAction::ShowDesktop => {
                    let excl = self.own_hwnds();
                    system_status::toggle_show_desktop(&excl);
                    self.sync_desktop_docked_state();
                    self.sync_top_bar_live_state();
                }
                HotCornerAction::TaskView => {
                    system_status::trigger_task_view();
                }
                HotCornerAction::LockScreen => {
                    system_status::lock_pc();
                }
            }
        }
    }

    pub fn sync_spotlight_hotkey(&mut self) {
        if !self.allow_global_hooks {
            return;
        }
        let want = self.config.spotlight_hotkey_enabled && !self.hotkey_recording_paused;
        // Primary path for normal apps: WH_KEYBOARD_LL intercepts Alt+Space BEFORE foreground apps
        // (Chrome/VS Code/Electron/Qt/IME/System Menu) or conflicting RegisterHotKey owners.
        if let Some(ref mut hook) = self.win_key_hook {
            hook.set_spotlight_enabled(want);
        }
        // Kernel fallback path for elevated (Administrator) foreground apps (e.g. Task Manager,
        // Admin Terminal) where Windows UIPI skips non-elevated WH_KEYBOARD_LL hooks.
        unsafe {
            if want && !self.spotlight_hotkey_registered {
                if RegisterHotKey(
                    self.dock_hwnd,
                    HOTKEY_SPOTLIGHT_ID,
                    MOD_ALT | MOD_NOREPEAT,
                    VK_SPACE.0 as u32,
                )
                .is_ok()
                {
                    self.spotlight_hotkey_registered = true;
                }
            } else if !want && self.spotlight_hotkey_registered {
                let _ = UnregisterHotKey(self.dock_hwnd, HOTKEY_SPOTLIGHT_ID);
                self.spotlight_hotkey_registered = false;
            }
        }
        self.sync_custom_hotkeys();
    }

    pub fn sync_custom_hotkeys(&mut self) {
        if !self.allow_global_hooks {
            return;
        }
        unsafe {
            if self.screenshot_hotkey_registered {
                let _ = UnregisterHotKey(self.dock_hwnd, HOTKEY_SCREENSHOT_ID);
                self.screenshot_hotkey_registered = false;
            }
            if self.clipboard_hotkey_registered {
                let _ = UnregisterHotKey(self.dock_hwnd, HOTKEY_CLIPBOARD_ID);
                self.clipboard_hotkey_registered = false;
            }
            if self.hotkey_recording_paused {
                return;
            }

            let ss = self.config.screenshot_hotkey;
            if ss.is_valid() {
                if RegisterHotKey(
                    self.dock_hwnd,
                    HOTKEY_SCREENSHOT_ID,
                    HOT_KEY_MODIFIERS(ss.modifiers & 0x0F) | MOD_NOREPEAT,
                    ss.vk,
                )
                .is_ok()
                {
                    self.screenshot_hotkey_registered = true;
                    self.screenshot_hotkey_conflict = false;
                } else {
                    self.screenshot_hotkey_conflict = true;
                }
            } else {
                self.screenshot_hotkey_conflict = false;
            }

            let cb = self.config.clipboard_hotkey;
            if cb.is_valid() {
                if RegisterHotKey(
                    self.dock_hwnd,
                    HOTKEY_CLIPBOARD_ID,
                    HOT_KEY_MODIFIERS(cb.modifiers & 0x0F) | MOD_NOREPEAT,
                    cb.vk,
                )
                .is_ok()
                {
                    self.clipboard_hotkey_registered = true;
                    self.clipboard_hotkey_conflict = false;
                } else {
                    self.clipboard_hotkey_conflict = true;
                }
            } else {
                self.clipboard_hotkey_conflict = false;
            }
        }
        if let Some(ref mut f) = self.flyout {
            f.set_hotkey_conflicts(
                self.screenshot_hotkey_conflict,
                self.clipboard_hotkey_conflict,
            );
        }
    }

    fn sync_control_states_ui(&mut self) {
        let keep = self.keep_awake;
        let dnd = self.do_not_disturb;
        self.for_each_top_bar_mut(|tb| tb.set_control_states(keep, dnd));
        if let Some(ref mut f) = self.flyout {
            f.set_control_states(keep, dnd);
        }
    }

    pub fn toggle_keep_awake(&mut self) {
        self.keep_awake = !self.keep_awake;
        system_status::set_keep_awake(self.keep_awake);
        self.sync_control_states_ui();
    }

    pub fn toggle_do_not_disturb(&mut self) {
        let next = !self.do_not_disturb;
        self.do_not_disturb = system_status::set_do_not_disturb(next);
        self.dnd_ext_on_streak = 0;
        if self.do_not_disturb && !self.message_alerts.is_empty() {
            self.message_alerts.clear();
            self.sync_alerts_ui();
        }
        self.sync_control_states_ui();
    }

    /// Reconciles DeskPad's Do Not Disturb indicator with Windows 11 WNF while filtering out
    /// transient automatic fullscreen Focus Assist activations (Launchpad, PixPin, fullscreen videos/games)
    /// so ghost moon icons never flicker on TopBar and TopBar + Power Flyout NEVER disagree!
    fn sync_do_not_disturb_now(&mut self) {
        let live_dnd = system_status::query_do_not_disturb();
        let in_auto_fs = if live_dnd && !self.do_not_disturb {
            self.launchpad_open || system_status::is_auto_fullscreen_quiet_context(&self.own_hwnds())
        } else {
            false
        };
        let (next, next_streak) = reconcile_do_not_disturb_state(
            self.do_not_disturb,
            self.dnd_ext_on_streak,
            live_dnd,
            in_auto_fs,
        );
        self.dnd_ext_on_streak = next_streak;
        if next != self.do_not_disturb {
            self.do_not_disturb = next;
            if self.do_not_disturb && !self.message_alerts.is_empty() {
                self.message_alerts.clear();
                self.sync_alerts_ui();
            }
            self.sync_control_states_ui();
        }
    }

    pub fn empty_trash(&mut self) {
        self.trash_bounce_t = 1.0;
        system_status::empty_recycle_bin_async(self.dock_hwnd, WM_TRASH_UPDATED);
        if self.vis == DockVisibility::Shown {
            self.start_anim_timer();
        }
    }

    pub fn open_settings_panel(&mut self) {
        let top_active = self.is_top_bar_active();
        if top_active {
            let bar_y = self.top_bar_bottom_for_monitor(self.mon_rect, self.dpi);
            let cx = (self.mon_rect.left + self.mon_rect.right) / 2;
            if let Some(ref mut f) = self.flyout {
                f.set_settings_config(self.config.clone());
                f.set_hotkey_conflicts(
                    self.screenshot_hotkey_conflict,
                    self.clipboard_hotkey_conflict,
                );
                f.set_update_snapshot(updater::get_snapshot());
                f.open(
                    FlyoutKind::Settings,
                    FlyoutAnchorEdge::Top,
                    cx,
                    bar_y,
                    self.mon_rect,
                    self.dpi,
                );
            }
        } else {
            self.open_status_flyout(FlyoutKind::Settings);
        }
    }

    pub fn restore_on_exit(&mut self) {
        // Release keyboard hook, Spotlight hotkey, Keep-Awake, TopMenuBar AppBars & Shell_TrayWnd proxy first!
        if self.keep_awake {
            self.keep_awake = false;
            system_status::set_keep_awake(false);
        }
        if self.spotlight_hotkey_registered {
            unsafe {
                let _ = UnregisterHotKey(self.dock_hwnd, HOTKEY_SPOTLIGHT_ID);
            }
            self.spotlight_hotkey_registered = false;
        }
        if self.screenshot_hotkey_registered {
            unsafe {
                let _ = UnregisterHotKey(self.dock_hwnd, HOTKEY_SCREENSHOT_ID);
            }
            self.screenshot_hotkey_registered = false;
        }
        if self.clipboard_hotkey_registered {
            unsafe {
                let _ = UnregisterHotKey(self.dock_hwnd, HOTKEY_CLIPBOARD_ID);
            }
            self.clipboard_hotkey_registered = false;
        }
        self.win_key_hook = None;
        self.hook_promote_followups_left = 0;
        unsafe {
            let _ = KillTimer(self.dock_hwnd, DOCK_HOOK_PROMOTE_TIMER);
        }
        perf_monitor::shutdown();
        if let Some(ref mut tb) = self.top_bar {
            tb.restore_on_exit();
        }
        for tb in &mut self.secondary_top_bars {
            tb.restore_on_exit();
        }
        self.secondary_top_bars.clear();
        self.destroy_secondary_sentinels();
        self.tray_proxy = None;
        self.hide_preview();
        self.hide_immediately();
        if self.taskbar_guard.is_active() {
            self.taskbar_guard.restore(&mut self.config);
        }
    }

    pub fn on_vault_changed(&mut self) {
        self.refresh_running_apps();
        if self.vis == DockVisibility::Shown {
            self.request_render();
        }
    }

    /// Checks whether `path` (Desktop/Vault shortcut, `.exe`, or Start Menu target) is pinned to the Dock.
    pub fn is_path_pinned(&self, path: &Path) -> Option<String> {
        self.config.find_matching_pinned_key(path)
    }

    /// Pins an app directly from Launchpad right-click into the Left Pinned App Zone of the Dock
    /// (strictly before any right-zone divider/folder such as Downloads + Trash).
    pub fn pin_path_from_launchpad(&mut self, path: &Path, display_name: &str) -> bool {
        let insert_idx = self.left_pinned_len();
        if self
            .config
            .pin_from_path_with_name(path, Some(display_name), insert_idx)
            .is_some()
        {
            self.refresh_running_apps();
            if self.vis == DockVisibility::Shown {
                self.request_render();
            }
            return true;
        }
        false
    }

    /// Removes a pinned Dock entry by `match_key` (e.g. from Launchpad right-click).
    pub fn unpin_by_match_key(&mut self, match_key: &str) {
        self.config.unpin_app(match_key);
        self.refresh_running_apps();
        if self.vis == DockVisibility::Shown {
            self.request_render();
        }
    }

    /// Re-syncs all surfaces cleanly after monitor hot-plug, disconnect, resolution change, or DPI change.
    pub fn handle_display_or_dpi_change(&mut self) {
        self.monitors = system_status::enumerate_all_monitors();
        let primary = self.primary_monitor();

        // Keep Dock on its current monitor if it is still connected (updating its DPI);
        // otherwise recover smoothly back onto the primary monitor!
        let target_dock_mon = if self.config.dock_follow_cursor_monitor {
            self.monitors
                .iter()
                .copied()
                .find(|m| m.rect == self.mon_rect)
                .unwrap_or(primary)
        } else {
            primary
        };
        self.mon_rect = target_dock_mon.rect;
        self.dpi = target_dock_mon.dpi;

        if let Some(ref mut tb) = self.top_bar {
            tb.update_monitor(primary.rect, primary.dpi);
        }
        self.sync_secondary_top_bars();
        if let Some(ref mut f) = self.flyout {
            f.update_dpi(self.dpi);
        }
        if let Some(ref mut cm) = self.context_menu {
            cm.update_dpi(self.dpi);
        }
        self.hide_preview();
        self.renderer.end_capture_session();
        self.sync_secondary_sentinels();
        self.position_sentinel();
        self.update_dock_window_geometry();
        if self.vis == DockVisibility::Shown {
            self.renderer
                .begin_capture_session(self.win_left_px, self.win_top_px, false);
            self.request_render();
        }
        self.sync_top_bar_live_state();
        self.sync_adaptive_theme();
        if let Some(ref mut proxy) = self.tray_proxy {
            proxy.sync_explorer_props();
        }
        if self.tray_proxy.is_some() {
            brightness::request_async_refresh(self.dock_hwnd);
        }
    }

    /// Full self-healing pass after laptop sleep / Modern Standby / hibernate resume or lock-screen unlock:
    /// re-hides native taskbar if Explorer popped it back, restores TopMenuBar AppBars & Acrylic,
    /// re-pins TrayProxy Z-order, resets stale DXGI output duplication, and refreshes system telemetry.
    fn recover_after_wake(&mut self) {
        hotkey_hook::reset_state();
        hotkey_hook::set_game_fullscreen_active(false);
        if let Some(ref mut hook) = self.win_key_hook {
            hook.reinstall_if_enabled();
        }
        self.handle_display_or_dpi_change();
        self.taskbar_guard.on_explorer_restarted();
        self.for_each_top_bar_mut(|tb| tb.recover_after_wake());
        if let Some(ref mut proxy) = self.tray_proxy {
            proxy.on_explorer_restarted();
            proxy.request_refresh();
            self.tray_zorder_checks_left = 8;
            unsafe {
                let _ = SetTimer(self.dock_hwnd, DOCK_TRAY_ZORDER_TIMER, 120, None);
            }
        }
        self.status = system_status::query_system_status();
        let status_clone = self.status.clone();
        self.for_each_top_bar_mut(|tb| tb.set_status(status_clone.clone()));
        self.sync_power_saver_mode();
        self.refresh_running_apps();
        self.sync_desktop_docked_state();
        self.sync_top_bar_live_state();
        self.sync_adaptive_theme();
        if self.tray_proxy.is_some() {
            connectivity::request_async_refresh(self.dock_hwnd, true);
            brightness::request_async_refresh(self.dock_hwnd);
            media_control::request_async_refresh(self.dock_hwnd);
        }
    }

    fn schedule_wake_recovery(&self) {
        unsafe {
            let _ = SetTimer(self.dock_hwnd, DOCK_WAKE_RECOVERY_TIMER, 550, None);
        }
    }

    pub fn on_launchpad_opened(&mut self) {
        self.launchpad_open = true;
        self.docked_on_desktop = false;
        self.hide_immediately();
        self.for_each_top_bar_mut(|tb| tb.set_launchpad_open(true));
    }

    pub fn on_launchpad_closed(&mut self) {
        self.launchpad_open = false;
        // Refresh live fullscreen/game state FIRST while `suppressed_for_launchpad` is still true
        // so `set_launchpad_open(false)` never flashes TopBar visible over a fullscreen video!
        self.sync_top_bar_live_state();
        self.for_each_top_bar_mut(|tb| tb.set_launchpad_open(false));
        if self.config.enabled && !self.config.auto_hide {
            self.show_dock();
        } else {
            self.sync_desktop_docked_state();
        }
    }

    /// Keeps the Liquid Glass Dock smoothly docked & visible whenever the user is viewing Desktop
    /// (e.g. after clicking Show Desktop or minimizing all windows), and returns to auto-hide when an app is active.
    pub fn sync_desktop_docked_state(&mut self) {
        if !self.config.enabled
            || !self.config.dock_always_on_desktop
            || self.launchpad_open
            || self.taskbar_guard.is_tray_peeking()
        {
            self.docked_on_desktop = false;
            return;
        }
        let on_desktop = system_status::is_on_desktop(&self.own_hwnds());
        self.docked_on_desktop = on_desktop;
        if on_desktop && self.vis != DockVisibility::Shown {
            self.show_dock();
        }
    }

    pub fn hide_immediately(&mut self) {
        if self.drag.take().is_some() {
            unsafe {
                let _ = ReleaseCapture();
            }
            self.deferred_win_refresh_after_drag = true;
        }
        self.hide_preview();
        if let Some(ref mut f) = self.flyout {
            f.hide_immediately();
        }
        self.vis = DockVisibility::Hidden;
        self.slide.snap(0.0);
        self.arm_since = None;
        self.leave_since = None;
        self.alert_peek_until = None;
        self.fs_arm_since = None;
        self.fs_first_tap_at = None;
        self.fs_lifted_since_tap = false;
        self.hover = None;
        self.mouse_dip = (-1000.0, -1000.0);
        self.mouse_glow_pos = (-1000.0, -1000.0);
        self.mouse_glow = 0.0;
        self.mouse_glow_target = 0.0;
        self.mouse_sweep_active_until = None;
        self.tracking_mouse_leave = false;
        self.stop_anim_timer();
        self.renderer.set_visual_slide(0.0, 0.0);
        unsafe {
            let _ = ShowWindow(self.dock_hwnd, SW_HIDE);
        }
        self.renderer.end_capture_session();
    }

    fn position_sentinel(&self) {
        let primary_rect = self.primary_monitor().rect;
        unsafe {
            let _ = SetWindowPos(
                self.sentinel_hwnd,
                HWND_TOPMOST,
                primary_rect.left,
                primary_rect.bottom - 3,
                (primary_rect.right - primary_rect.left).max(1),
                3,
                SWP_NOACTIVATE,
            );
            for (hwnd, mon) in self
                .secondary_sentinels
                .iter()
                .zip(self.monitors.iter().skip(1))
            {
                let _ = SetWindowPos(
                    *hwnd,
                    HWND_TOPMOST,
                    mon.rect.left,
                    mon.rect.bottom - 3,
                    (mon.rect.right - mon.rect.left).max(1),
                    3,
                    SWP_NOACTIVATE,
                );
            }
        }
    }

    fn own_hwnds(&self) -> Vec<HWND> {
        let mut v = Vec::with_capacity(
            6 + self.secondary_top_bars.len() + self.secondary_sentinels.len(),
        );
        v.push(self.dock_hwnd);
        v.push(self.sentinel_hwnd);
        v.extend(self.secondary_sentinels.iter().copied());
        v.push(self.preview.hwnd);
        if let Some(ref f) = self.flyout {
            v.push(f.hwnd);
        }
        if let Some(ref tb) = self.top_bar {
            v.push(tb.hwnd);
        }
        for tb in &self.secondary_top_bars {
            v.push(tb.hwnd);
        }
        if let Some(ref cm) = self.context_menu {
            v.push(cm.hwnd);
        }
        v
    }

    fn is_context_menu_open(&self) -> bool {
        self.menu_open
            || self
                .context_menu
                .as_ref()
                .map(|m| m.is_open())
                .unwrap_or(false)
    }

    fn top_bar_ui_active(&self) -> bool {
        let flyout_grace = self
            .flyout_closed_at
            .map(|t| t.elapsed() < Duration::from_millis(700))
            .unwrap_or(false);
        self.is_context_menu_open()
            || self.is_flyout_open()
            || flyout_grace
            || system_status::is_context_menu_open()
    }

    /// Adapts Top Menu Bar (live top-strip luminance with hysteresis) and Acrylic Flyouts/Menus
    /// (Windows Light/Dark setting or user override) seamlessly with zero flicker.
    fn sync_adaptive_theme(&mut self) {
        let sys_light = system_status::is_system_light_theme();
        let panel_light = theme::resolve_panel_is_light(self.config.theme_mode, sys_light);
        self.panel_light_theme = panel_light;
        let dock_dark = theme::resolve_dock_is_dark(
            self.config.dock_theme_mode,
            self.config.theme_mode,
            sys_light,
        );
        if self.dock_dark_theme != dock_dark {
            self.dock_dark_theme = dock_dark;
            if self.vis == DockVisibility::Shown {
                self.needs_render = true;
                self.start_anim_timer();
            } else {
                self.dock_dark_t = Spring1D::new(if dock_dark { 1.0 } else { 0.0 });
            }
        }
        if let Some(ref mut f) = self.flyout {
            f.set_light_theme(panel_light);
        }
        if let Some(ref mut cm) = self.context_menu {
            cm.set_light_theme(panel_light);
        }
        if self.preview.is_light != panel_light {
            self.preview.is_light = panel_light;
            apply_preview_acrylic(self.preview.hwnd, panel_light);
            if self.preview.visible {
                unsafe {
                    let _ = windows::Win32::Graphics::Gdi::InvalidateRect(
                        self.preview.hwnd,
                        None,
                        false,
                    );
                }
            }
        }

        let popup_open = self.is_flyout_open() || self.is_context_menu_open();
        // Freeze live top-strip luma sampling while a Flyout or ContextMenu hangs right below a TopBar
        // so the popup itself (or its shadow) can NEVER cause the TopBar's auto theme to wobble!
        if self.config.theme_mode == ThemeMode::Auto && popup_open {
            return;
        }
        let theme_mode = self.config.theme_mode;
        let top_bar_enabled = self.config.top_bar_enabled;
        let launchpad_open = self.launchpad_open;
        self.for_each_top_bar_mut(|tb| {
            let luma = if theme_mode == ThemeMode::Auto && top_bar_enabled && !launchpad_open {
                let m = tb.mon_rect();
                let sample_y = m.top + tb.bar_height_px() + 2;
                system_status::sample_screen_strip_luma(m, sample_y)
            } else {
                None
            };
            let tb_light = theme::resolve_topbar_is_light(
                theme_mode,
                tb.is_light_theme(),
                luma,
                sys_light,
            );
            tb.set_light_theme(tb_light);
        });
    }

    /// Keeps DeskPad's `WH_KEYBOARD_LL` hook at Position #1 (head of Windows' LIFO hook chain)
    /// when newly launched or active third-party apps install their own `WH_KEYBOARD_LL` hooks
    /// (e.g. Quark, Chromium, screenshot tools). Zero-cost when idle; never runs while Win is held.
    fn maybe_promote_win_key_hook(&mut self) {
        let Some(ref hook) = self.win_key_hook else {
            return;
        };
        let fg_pid = unsafe {
            let fg = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
            if fg.is_invalid() {
                0
            } else {
                let mut pid = 0u32;
                windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
                    fg,
                    Some(&mut pid),
                );
                pid
            }
        };
        if fg_pid == 0 || fg_pid == self.own_pid || fg_pid == self.last_fg_pid {
            return;
        }
        self.last_fg_pid = fg_pid;
        if self.seen_fg_pids.len() >= 256 {
            self.seen_fg_pids.clear();
        }
        let is_new_pid = self.seen_fg_pids.insert(fg_pid);
        if is_new_pid {
            hook.promote_if_idle();
            self.last_hook_promote_at = Instant::now();
            // Follow up twice (+600ms, +1800ms) for apps like Quark/Chromium that install their
            // own WH_KEYBOARD_LL hook ~0.5-1.5s AFTER their first window appears!
            self.hook_promote_followups_left = 2;
            unsafe {
                let _ = SetTimer(self.dock_hwnd, DOCK_HOOK_PROMOTE_TIMER, 600, None);
            }
        } else if self.last_hook_promote_at.elapsed() >= Duration::from_secs(5) {
            hook.promote_if_idle();
            self.last_hook_promote_at = Instant::now();
        }
    }

    /// Synchronizes Top Menu Bar visibility/Z-order (independently per connected monitor!),
    /// active foreground app label, and WinKeyHook game state in a single unified pass.
    fn sync_top_bar_live_state(&mut self) {
        self.maybe_promote_win_key_hook();
        let own = self.own_hwnds();
        let (fg_tier, fg_mon) = system_status::classify_foreground_window_with_monitor(
            &own,
            &self.config.game_fullscreen_blacklist,
        );
        let keep_open = self.top_bar_ui_active();
        hotkey_hook::set_game_fullscreen_active(fg_tier == WindowFullscreenTier::GameFullscreen);
        let (label, exe_lower) = system_status::query_foreground_app_label(&own);
        self.for_each_top_bar_mut(|tb| {
            let mon_tier =
                system_status::fullscreen_tier_for_monitor(fg_tier, fg_mon, tb.mon_rect());
            tb.set_fullscreen_state(
                mon_tier == WindowFullscreenTier::GameFullscreen,
                mon_tier == WindowFullscreenTier::BorderlessFullscreen,
                keep_open,
            );
            tb.set_active_app(label.clone(), exe_lower.clone());
        });
    }

    fn is_flyout_open(&self) -> bool {
        self.flyout.as_ref().map(|f| f.is_open()).unwrap_or(false)
    }

    fn monitor_for_sentinel(&self, sentinel_hwnd: HWND) -> MonitorDescriptor {
        if sentinel_hwnd == self.sentinel_hwnd {
            return self.primary_monitor();
        }
        if let Some(idx) = self
            .secondary_sentinels
            .iter()
            .position(|&h| h == sentinel_hwnd)
        {
            if let Some(&m) = self.monitors.get(idx + 1) {
                return m;
            }
        }
        self.primary_monitor()
    }

    fn on_sentinel_mouse_move(&mut self, sentinel_hwnd: HWND) {
        if !self.config.enabled || !self.config.auto_hide || self.taskbar_guard.is_tray_peeking() {
            return;
        }
        let target_mon = self.monitor_for_sentinel(sentinel_hwnd);
        if !self.config.dock_follow_cursor_monitor && !target_mon.is_primary {
            return;
        }
        let (fg_tier, fg_mon) = system_status::classify_foreground_window_with_monitor(
            &self.own_hwnds(),
            &self.config.game_fullscreen_blacklist,
        );
        match system_status::fullscreen_tier_for_monitor(fg_tier, fg_mon, target_mon.rect) {
            WindowFullscreenTier::GameFullscreen => return,
            WindowFullscreenTier::BorderlessFullscreen => {
                // Fullscreen video / F11 browser on this monitor: use macOS two-stage edge guard!
                self.tick_edge_watch();
                return;
            }
            WindowFullscreenTier::Normal => {}
        }
        if target_mon.rect != self.mon_rect {
            if self.is_flyout_open() || self.is_context_menu_open() || self.drag.is_some() {
                return;
            }
            self.switch_dock_to_monitor(target_mon);
        }
        match self.vis {
            DockVisibility::Hidden => {
                self.vis = DockVisibility::Arming;
                self.arm_since = Some(Instant::now());
                self.start_arm_timer();
            }
            DockVisibility::Hiding => {
                // Seamless mid-flight interruption: bounce smoothly back up (ensuring live backdrop!)
                self.show_dock();
            }
            DockVisibility::Arming | DockVisibility::Shown => {}
        }
    }

    /// Passive zero-hook multi-monitor bottom-edge watcher (80ms interval, <0.01% CPU):
    /// - Drives per-monitor TopBar fullscreen isolation across primary + all secondary displays.
    /// - Solves fullscreen apps (Bilibili/YouTube/Chrome F11/PotPlayer) covering `sentinel_hwnd` in Z-order!
    /// - Implements true macOS two-stage fullscreen summon + multi-monitor cursor-following Dock.
    /// - Stays 100% silent on any monitor running a 3D / Steam / Epic / FPS game (`GameFullscreen`).
    fn tick_edge_watch(&mut self) {
        // Keep Shell_TrayWnd proxy pinned at Z-rank #1 (~2µs O(1) check) and auto-recover missed icons!
        self.guard_tray_zorder();
        self.maybe_promote_win_key_hook();

        // Always sync the pure-atomic game flag for WinKeyHook + per-monitor TopBar fullscreen state!
        let own = self.own_hwnds();
        let (fg_tier, fg_mon) = system_status::classify_foreground_window_with_monitor(
            &own,
            &self.config.game_fullscreen_blacklist,
        );
        let keep_open = self.top_bar_ui_active();
        hotkey_hook::set_game_fullscreen_active(fg_tier == WindowFullscreenTier::GameFullscreen);
        self.for_each_top_bar_mut(|tb| {
            let mon_tier =
                system_status::fullscreen_tier_for_monitor(fg_tier, fg_mon, tb.mon_rect());
            tb.set_fullscreen_state(
                mon_tier == WindowFullscreenTier::GameFullscreen,
                mon_tier == WindowFullscreenTier::BorderlessFullscreen,
                keep_open,
            );
        });

        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return;
        }

        let cursor_mon = system_status::monitor_containing_point(&self.monitors, pt);
        // Piggyback macOS Hot Corners on the cursor's active monitor (0 extra hooks, 0 extra timers!)
        if self.config.hot_corners.any_enabled() {
            let hc_rect = cursor_mon.map(|m| m.rect).unwrap_or(self.mon_rect);
            let hc_tier = system_status::fullscreen_tier_for_monitor(fg_tier, fg_mon, hc_rect);
            self.tick_hot_corners(pt, hc_rect, hc_tier);
        }

        if !self.config.enabled || self.taskbar_guard.is_tray_peeking() {
            self.fs_arm_since = None;
            self.fs_first_tap_at = None;
            self.fs_lifted_since_tap = false;
            return;
        }

        let target_mon = if self.config.dock_follow_cursor_monitor {
            cursor_mon.unwrap_or_else(|| self.primary_monitor())
        } else {
            self.primary_monitor()
        };
        let target_tier =
            system_status::fullscreen_tier_for_monitor(fg_tier, fg_mon, target_mon.rect);

        let in_x = pt.x >= target_mon.rect.left && pt.x <= target_mon.rect.right;
        let at_extreme_bottom =
            in_x && pt.y >= target_mon.rect.bottom - 1 && pt.y <= target_mon.rect.bottom + 2;
        let at_normal_bottom = point_in_bottom_trigger_strip(pt, target_mon.rect);

        // Even when Dock is already visible (always-shown OR docked on Desktop), pushing the bottom
        // edge of ANOTHER connected monitor effortlessly summons the Dock over to that display!
        if self.vis == DockVisibility::Shown {
            self.fs_arm_since = None;
            self.fs_first_tap_at = None;
            self.fs_lifted_since_tap = false;
            if self.sync_cursor_sweep_from_point(pt) {
                self.start_anim_timer();
            }
            if self.config.dock_follow_cursor_monitor
                && target_mon.rect != self.mon_rect
                && at_normal_bottom
                && target_tier == WindowFullscreenTier::Normal
                && !self.is_flyout_open()
                && !self.is_context_menu_open()
                && self.drag.is_none()
            {
                self.switch_dock_to_monitor(target_mon);
            }
            return;
        }

        if !self.config.auto_hide {
            self.fs_arm_since = None;
            self.fs_first_tap_at = None;
            self.fs_lifted_since_tap = false;
            return;
        }

        if !at_normal_bottom {
            self.fs_arm_since = None;
            if let Some(t) = self.fs_first_tap_at {
                if t.elapsed() > Duration::from_millis(850) {
                    self.fs_first_tap_at = None;
                    self.fs_lifted_since_tap = false;
                } else if pt.y < target_mon.rect.bottom - 8 {
                    self.fs_lifted_since_tap = true;
                }
            }
            return;
        }

        match target_tier {
            WindowFullscreenTier::GameFullscreen => {
                self.fs_arm_since = None;
                self.fs_first_tap_at = None;
                self.fs_lifted_since_tap = false;
            }
            WindowFullscreenTier::Normal => {
                // Backup trigger in case a normal topmost window or Explorer file-drag covered the 3px sentinel
                self.fs_arm_since = None;
                self.fs_first_tap_at = None;
                self.fs_lifted_since_tap = false;
                if target_mon.rect != self.mon_rect {
                    self.switch_dock_to_monitor(target_mon);
                }
                if self.vis == DockVisibility::Hidden {
                    self.vis = DockVisibility::Arming;
                    self.arm_since = Some(Instant::now());
                    self.start_arm_timer();
                } else if self.vis == DockVisibility::Arming {
                    if self
                        .arm_since
                        .map(|t| t.elapsed() >= Duration::from_millis(65))
                        .unwrap_or(true)
                    {
                        self.show_dock();
                    }
                } else if self.vis == DockVisibility::Hiding {
                    self.show_dock();
                }
            }
            WindowFullscreenTier::BorderlessFullscreen => {
                if !at_extreme_bottom {
                    self.fs_arm_since = None;
                    return;
                }
                // Gesture B (macOS double-push): touched bottom -> lifted -> pushed bottom again within 850ms!
                if self.fs_lifted_since_tap
                    && self
                        .fs_first_tap_at
                        .map(|t| t.elapsed() <= Duration::from_millis(850))
                        .unwrap_or(false)
                {
                    self.fs_arm_since = None;
                    self.fs_first_tap_at = None;
                    self.fs_lifted_since_tap = false;
                    self.switch_dock_to_monitor(target_mon);
                    self.show_dock();
                    return;
                }

                // Gesture A (macOS extreme-edge hold): hold at bottom 1px for 360ms
                match self.fs_arm_since {
                    None => {
                        let now = Instant::now();
                        self.fs_arm_since = Some(now);
                        if self.fs_first_tap_at.is_none() {
                            self.fs_first_tap_at = Some(now);
                            self.fs_lifted_since_tap = false;
                        }
                    }
                    Some(since) if since.elapsed() >= Duration::from_millis(360) => {
                        self.fs_arm_since = None;
                        self.fs_first_tap_at = None;
                        self.fs_lifted_since_tap = false;
                        self.switch_dock_to_monitor(target_mon);
                        self.show_dock();
                    }
                    _ => {}
                }
            }
        }
    }

    fn show_dock(&mut self) {
        if self.vis == DockVisibility::Shown {
            return;
        }
        // Smooth mid-flight bounce back without stalling on redundant GDI/DXGI capture init
        if self.vis == DockVisibility::Hiding {
            self.vis = DockVisibility::Shown;
            self.arm_since = None;
            self.leave_since = None;
            self.last_frame = Instant::now();
            if !self.renderer.has_backdrop() {
                let defer_dupl = self.config.auto_hide && !self.docked_on_desktop;
                self.renderer
                    .begin_capture_session(self.win_left_px, self.win_top_px, defer_dupl);
            }
            self.start_anim_timer();
            return;
        }
        self.status = system_status::query_system_status();
        self.refresh_running_apps();
        self.refresh_trash_status();
        self.update_dock_window_geometry();
        let defer_dupl = self.config.auto_hide && !self.docked_on_desktop;
        self.renderer
            .begin_capture_session(self.win_left_px, self.win_top_px, defer_dupl);
        self.vis = DockVisibility::Shown;
        self.shown_at = Instant::now();
        self.arm_since = None;
        self.leave_since = None;
        self.last_frame = Instant::now();
        // Pre-seed cursor sweep glow from live cursor coordinates BEFORE Frame 0 so the entire
        // DirectComposition slide-in runs with ZERO redundant D3D11/D2D/Present redraws!
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_ok() {
            let _ = self.sync_cursor_sweep_from_point(pt);
            self.mouse_glow = self.mouse_glow_target;
            self.mouse_glow_pos = self.mouse_dip;
        }
        // Render resting Dock ONCE and position off-bottom via hardware DirectComposition BEFORE ShowWindow!
        // Slide-in then runs purely in GPU DComp hardware (0 D3D11/D2D/Present calls per slide frame!).
        self.render_frame();
        self.sync_dcomp_slide();
        unsafe {
            let _ = SetWindowPos(
                self.dock_hwnd,
                HWND_TOPMOST,
                self.win_left_px,
                self.win_top_px,
                self.renderer.width_px as i32,
                self.renderer.height_px as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(self.dock_hwnd, SW_SHOWNOACTIVATE);
            // CRITICAL Windows 11 DWM workaround: when a WS_EX_NOREDIRECTIONBITMAP DirectComposition
            // window with WDA_EXCLUDEFROMCAPTURE transitions SW_HIDE -> SW_SHOW, DWM degrades its
            // exclusion bit into a solid-black WDA_MONITOR mask inside IDXGIOutputDuplication!
            // Toggling WDA_NONE -> WDA_EXCLUDEFROMCAPTURE right after SW_SHOW restores 100% transparent
            // exclusion across unlimited reveal/hide cycles with 0ms latency.
            let _ = SetWindowDisplayAffinity(self.dock_hwnd, WDA_NONE);
            let _ = SetWindowDisplayAffinity(self.dock_hwnd, WDA_EXCLUDEFROMCAPTURE);
        }
        self.start_anim_timer();
    }

    fn sync_dcomp_slide(&self) {
        let pill_h = self.pill_height_dip();
        let slide_y = (1.0 - self.slide.pos.clamp(0.0, 1.04))
            * (pill_h + PILL_BOTTOM_MARGIN_DIP + 18.0);
        let alpha = self.slide.pos.clamp(0.0, 1.0);
        self.renderer.set_visual_slide(slide_y, alpha);
    }

    /// Lightweight 16ms dwell timer for `DockVisibility::Arming` (avoids waking hardware VSync
    /// before the Dock even starts sliding in!).
    fn start_arm_timer(&mut self) {
        if !self.anim_running {
            self.anim_running = true;
            self.anim_timer_fast = false;
            self.idle_timer_ms = 16;
            self.vsync = None;
            unsafe {
                let _ = SetTimer(self.dock_hwnd, DOCK_ANIM_TIMER, 16, None);
            }
        }
    }

    fn start_anim_timer(&mut self) {
        if !self.anim_running || !self.anim_timer_fast {
            self.anim_running = true;
            self.anim_timer_fast = true;
            self.last_frame = Instant::now();
            unsafe {
                let _ = KillTimer(self.dock_hwnd, DOCK_ANIM_TIMER);
            }
            if self.vsync.is_none() {
                self.vsync = Some(VsyncSubscription::start(self.dock_hwnd));
            }
        }
    }

    fn set_anim_timer_idle(&mut self) {
        if self.anim_running {
            let desired_ms = compute_idle_poll_interval_ms(
                self.status.plugged_in,
                self.config.battery_saver_dock_fps,
                self.last_bg_change.elapsed(),
            );
            if self.anim_timer_fast || self.idle_timer_ms != desired_ms {
                self.anim_timer_fast = false;
                self.idle_timer_ms = desired_ms;
                // Release hardware VSync subscription once interactive animations settle -> low idle power!
                self.vsync = None;
                unsafe {
                    let _ = SetTimer(self.dock_hwnd, DOCK_ANIM_TIMER, desired_ms, None);
                }
            }
        }
    }

    fn stop_anim_timer(&mut self) {
        if self.anim_running {
            self.anim_running = false;
            self.anim_timer_fast = false;
            unsafe {
                let _ = KillTimer(self.dock_hwnd, DOCK_ANIM_TIMER);
            }
        }
        self.vsync = None;
    }

    /// Marks Dock dirty and renders immediately only when throttled interval elapsed;
    /// otherwise coalesces cleanly into the active 6ms timer so 1000Hz mice never starve `WM_TIMER`!
    fn request_render(&mut self) {
        if self.vis == DockVisibility::Hidden || self.vis == DockVisibility::Arming {
            return;
        }
        self.needs_render = true;
        if !self.anim_timer_fast && self.last_render.elapsed() >= Duration::from_millis(5) {
            self.render_frame();
        } else {
            self.start_anim_timer();
        }
    }

    fn tick_animation(&mut self) {
        if self.vis == DockVisibility::Hidden {
            self.stop_anim_timer();
            return;
        }
        let now = Instant::now();
        let dt = now
            .duration_since(self.last_frame)
            .as_secs_f32()
            .clamp(0.001, 0.05);
        self.last_frame = now;

        // 1. Check Arming dwell (65ms anti-accidental trigger)
        if self.vis == DockVisibility::Arming {
            if !self.cursor_near_bottom_edge() {
                self.vis = DockVisibility::Hidden;
                self.arm_since = None;
                self.stop_anim_timer();
                return;
            }
            if let Some(since) = self.arm_since {
                if since.elapsed() >= Duration::from_millis(65) {
                    self.show_dock();
                }
            }
            return;
        }

        // 2. Check Auto-Hide Hysteresis while Shown (stays permanently docked while on Desktop, or during flyout/menu!)
        let flyout_grace = self
            .flyout_closed_at
            .map(|t| t.elapsed() < Duration::from_millis(900))
            .unwrap_or(false);
        if self.vis == DockVisibility::Shown
            && self.config.auto_hide
            && !self.docked_on_desktop
            && !self.is_context_menu_open()
            && !self.is_flyout_open()
            && !flyout_grace
            && !system_status::is_context_menu_open()
            && self.drag.is_none()
        {
            let in_zone = self.cursor_in_dock_or_preview_cushion();
            if in_zone {
                self.leave_since = None;
                // User moved cursor down onto the peeked Dock to click the alert -> hand over
                // seamlessly to normal interactive Dock behavior!
                self.alert_peek_until = None;
            } else if let Some(until) = self.alert_peek_until {
                if now >= until {
                    self.alert_peek_until = None;
                    self.leave_since = None;
                    self.hide_preview();
                    self.vis = DockVisibility::Hiding;
                    self.start_anim_timer();
                }
            } else {
                match self.leave_since {
                    None => self.leave_since = Some(now),
                    Some(since) if since.elapsed() >= Duration::from_millis(260) => {
                        self.hide_preview();
                        self.vis = DockVisibility::Hiding;
                        self.start_anim_timer();
                    }
                    _ => {}
                }
            }
        }

        // 3. Open live DWM thumbnail preview after hovering a running app for 260ms
        //    (or switch IMMEDIATELY when sliding across running apps while preview is already open!)
        //    Suppressed briefly after clicking an app icon so rapid minimize/restore toggles never
        //    thrash DwmUnregisterThumbnail -> 4ms later -> DwmRegisterThumbnail mid-animation!
        let preview_suppressed = self
            .preview_suppress_until
            .map(|until| now < until)
            .unwrap_or(false);
        if self.vis == DockVisibility::Shown
            && !self.is_context_menu_open()
            && !self.is_flyout_open()
            && self.drag.is_none()
            && !preview_suppressed
        {
            match (self.hover, self.hover_since) {
                (Some(HitZone::App(idx)), Some(since)) => {
                    let threshold = if self.preview.visible {
                        Duration::from_millis(0)
                    } else {
                        Duration::from_millis(260)
                    };
                    if since.elapsed() >= threshold {
                        if let Some(app) = self.apps.get(idx) {
                            if !app.windows.is_empty()
                                && (!self.preview.visible || self.preview.app_key != app.key)
                            {
                                let layout = self.compute_layout(0.0);
                                if let Some(&slot_r) = layout.apps.get(idx) {
                                    let anchor_cx = (slot_r.left + slot_r.right) * 0.5;
                                    self.show_preview_for_app(idx, anchor_cx);
                                }
                            } else if app.windows.is_empty()
                                && self.preview.visible
                                && !self.cursor_in_preview_window()
                            {
                                self.hide_preview();
                            }
                        }
                    }
                }
                (Some(HitZone::Finder), Some(since)) => {
                    let threshold = if self.preview.visible {
                        Duration::from_millis(0)
                    } else {
                        Duration::from_millis(260)
                    };
                    if since.elapsed() >= threshold {
                        if !self.finder_windows.is_empty()
                            && (!self.preview.visible || self.preview.app_key != "sys:finder")
                        {
                            let layout = self.compute_layout(0.0);
                            if let Some(fr) = layout.finder {
                                let anchor_cx = (fr.left + fr.right) * 0.5;
                                let wins = self.finder_windows.clone();
                                self.show_preview_for_windows(
                                    "sys:finder".to_string(),
                                    "访达 · 文件资源管理器",
                                    &wins,
                                    anchor_cx,
                                );
                            }
                        } else if self.finder_windows.is_empty()
                            && self.preview.visible
                            && !self.cursor_in_preview_window()
                        {
                            self.hide_preview();
                        }
                    }
                }
                _ => {
                    if self.preview.visible && !self.cursor_in_preview_window() {
                        self.hide_preview();
                    }
                }
            }
        }

        // 4. True 2nd-order macOS spring slide animation driven purely via DirectComposition hardware
        //    TranslateY + Visual3 Opacity (ZERO D3D11/D2D/Present redraws during slide-in & slide-out!)
        let mut slide_moving = false;
        let mut content_dirty = false;
        let target_slide = match self.vis {
            DockVisibility::Shown => 1.0,
            _ => 0.0,
        };
        let prev_slide = self.slide.pos;
        if self.slide.step(target_slide, dt, 320.0, 30.5, 0.0015, 0.008) {
            slide_moving = true;
            self.sync_dcomp_slide();
        } else if (self.slide.pos - prev_slide).abs() > 1e-5 {
            // Snap final resting pose to exact (0.0, 1.0) once on settle, then 0 idle DComp commits!
            self.sync_dcomp_slide();
        }

        if self.vis == DockVisibility::Hiding && self.slide.pos <= 0.002 && self.slide.vel.abs() <= 0.05 {
            self.hide_immediately();
            return;
        }

        // 5. True 2nd-order tactile hover lift, click bounce springs, AND continuous Liquid Glass cursor sweep
        //    (Frozen during `Hiding` so slide-out stays 100% DirectComposition-only with zero D2D redraws!)
        if self.vis == DockVisibility::Shown {
            let mut pt = POINT::default();
            if unsafe { GetCursorPos(&mut pt) }.is_ok() {
                let _ = self.sync_cursor_sweep_from_point(pt);
            }

            let glow_diff = self.mouse_glow_target - self.mouse_glow;
            if glow_diff.abs() > 0.0025 {
                let rate = if glow_diff > 0.0 { 15.0 } else { 10.5 };
                let k = 1.0 - (-rate * dt).exp();
                self.mouse_glow = (self.mouse_glow + glow_diff * k).clamp(0.0, 1.0);
                content_dirty = true;
            } else if (self.mouse_glow - self.mouse_glow_target).abs() > 1e-6 {
                self.mouse_glow = self.mouse_glow_target;
                content_dirty = true;
            }

            if self.mouse_glow > 0.0025 && self.mouse_glow_target > 0.0025 {
                let dx = self.mouse_dip.0 - self.mouse_glow_pos.0;
                let dy = self.mouse_dip.1 - self.mouse_glow_pos.1;
                let dist = dx.hypot(dy);
                if dist > 0.35 {
                    let pos_k = 1.0 - (-28.0 * dt).exp();
                    self.mouse_glow_pos.0 += dx * pos_k;
                    self.mouse_glow_pos.1 += dy * pos_k;
                    content_dirty = true;
                } else if dist > 1e-4 {
                    self.mouse_glow_pos = self.mouse_dip;
                    content_dirty = true;
                }
            }
        }
        let sweep_keep_fast = self
            .mouse_sweep_active_until
            .map(|until| now < until && self.mouse_glow_target > 0.0025)
            .unwrap_or(false);
        if !sweep_keep_fast {
            self.mouse_sweep_active_until = None;
        }

        let target_dark = if self.dock_dark_theme { 1.0 } else { 0.0 };
        if self
            .dock_dark_t
            .step(target_dark, dt, 180.0, 24.0, 0.002, 0.01)
        {
            content_dirty = true;
        }

        let target_lp = if self.hover == Some(HitZone::Launchpad) {
            1.0
        } else {
            0.0
        };
        if self
            .launchpad_hover
            .step(target_lp, dt, 440.0, 34.0, 0.002, 0.01)
        {
            content_dirty = true;
        }

        let target_lp_div = if self.hover == Some(HitZone::LaunchpadDivider) {
            1.0
        } else {
            0.0
        };
        if self
            .launchpad_div_hover
            .step(target_lp_div, dt, 440.0, 34.0, 0.002, 0.01)
        {
            content_dirty = true;
        }

        let target_run_div = if self.hover == Some(HitZone::RunningDivider) {
            1.0
        } else {
            0.0
        };
        if self
            .running_div_hover
            .step(target_run_div, dt, 440.0, 34.0, 0.002, 0.01)
        {
            content_dirty = true;
        }

        let target_tr_div = if self.hover == Some(HitZone::TrashDivider) {
            1.0
        } else {
            0.0
        };
        if self
            .trash_div_hover
            .step(target_tr_div, dt, 440.0, 34.0, 0.002, 0.01)
        {
            content_dirty = true;
        }

        let target_finder = if self.hover == Some(HitZone::Finder) {
            1.0
        } else {
            0.0
        };
        if self
            .finder_hover
            .step(target_finder, dt, 440.0, 34.0, 0.002, 0.01)
        {
            content_dirty = true;
        }
        if self.finder_bounce_t > 0.0 {
            let speed = if self.finder_bounce_launch { 1.18 } else { 2.5 };
            self.finder_bounce_t = (self.finder_bounce_t - dt * speed).max(0.0);
            if self.finder_bounce_t == 0.0 {
                self.finder_bounce_launch = false;
            }
            content_dirty = true;
        }

        let target_trash = if self.hover == Some(HitZone::Trash) {
            1.0
        } else {
            0.0
        };
        if self
            .trash_hover
            .step(target_trash, dt, 440.0, 34.0, 0.002, 0.01)
        {
            content_dirty = true;
        }
        if self.trash_bounce_t > 0.0 {
            self.trash_bounce_t = (self.trash_bounce_t - dt * 2.5).max(0.0);
            content_dirty = true;
        }

        for (idx, app) in self.apps.iter_mut().enumerate() {
            let target_h = if self.hover == Some(HitZone::App(idx)) {
                1.0
            } else {
                0.0
            };
            if app.hover.step(target_h, dt, 440.0, 34.0, 0.002, 0.01) {
                content_dirty = true;
            }
            if app.bounce_t > 0.0 {
                let speed = if app.bounce_launch { 1.18 } else { 2.5 };
                app.bounce_t = (app.bounce_t - dt * speed).max(0.0);
                if app.bounce_t == 0.0 {
                    app.bounce_launch = false;
                }
                content_dirty = true;
            }
        }

        // 6. Update real-time DXGI Desktop Duplication texture (only attach if Dock remains open >350ms,
        //    and skip during short non-interactive new-message peeks to avoid zero-value DXGI churn!)
        if self.vis == DockVisibility::Shown || self.vis == DockVisibility::Hiding {
            if self.vis == DockVisibility::Shown
                && self.alert_peek_until.is_none()
                && self.slide.pos >= 0.99
                && self.shown_at.elapsed() >= Duration::from_millis(350)
            {
                self.renderer
                    .promote_deferred_duplication(self.win_left_px, self.win_top_px);
            }
            let bg_changed = self
                .renderer
                .update_live_backdrop(self.win_left_px, self.win_top_px);
            if bg_changed {
                self.last_bg_change = Instant::now();
            }
            if content_dirty || self.needs_render || bg_changed {
                self.render_frame();
            }
            if !slide_moving
                && !content_dirty
                && !sweep_keep_fast
                && self.vis == DockVisibility::Shown
                && self.drag.is_none()
            {
                self.set_anim_timer_idle();
            }
        }
    }
}

unsafe extern "system" fn sentinel_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_MOUSEMOVE {
        if let Some(rc) = clone_wnd_rc::<LiquidGlassDockInner>(hwnd) {
            if let Ok(mut dock) = rc.try_borrow_mut() {
                dock.on_sentinel_mouse_move(hwnd);
            }
            return LRESULT(0);
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

#[inline]
fn begin_tray_sync_debounce(pending: &mut bool, start_timer: impl FnOnce() -> bool) -> bool {
    if *pending {
        return false;
    }
    if start_timer() {
        *pending = true;
        false
    } else {
        true
    }
}

unsafe extern "system" fn dock_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(rc) = clone_wnd_rc::<LiquidGlassDockInner>(hwnd) {
        if let Ok(mut dock) = rc.try_borrow_mut() {
            if msg == dock.taskbar_created_msg && dock.taskbar_created_msg != 0 {
                let is_self_broadcast = dock
                    .tray_proxy
                    .as_ref()
                    .map(|p| p.is_self_broadcast_active())
                    .unwrap_or(false);
                if is_self_broadcast {
                    // This is DeskPad's OWN TaskbarCreated refresh broadcast: NEVER call SHAppBarMessage
                    // (which makes Explorer immediately jump back above our Shell_TrayWnd proxy before
                    // slow/window-recreating apps like Wallpaper Engine finish re-registering!).
                    if let Some(ref proxy) = dock.tray_proxy {
                        proxy.ensure_topmost();
                    }
                } else {
                    // Genuine Explorer start/restart: re-apply TaskbarGuard, TopMenuBar AppBars, and TrayProxy!
                    dock.taskbar_guard.on_explorer_restarted();
                    dock.for_each_top_bar_mut(|tb| tb.on_explorer_restarted());
                    if let Some(ref mut proxy) = dock.tray_proxy {
                        proxy.on_explorer_restarted();
                        // Follow up 600ms later so any app that re-registered to Explorer before DeskPad
                        // reclaimed Z-rank #1 is automatically recaptured into DeskPad's tray!
                        let _ = SetTimer(hwnd, DOCK_TRAY_RECOVER_TIMER, 600, None);
                    }
                    dock.position_sentinel();
                }
                return LRESULT(0);
            }
            if msg == dock.tracker.shell_hook_msg && dock.tracker.shell_hook_msg != 0 {
                // HSHELL_FLASH (0x8006 = HSHELL_REDRAW | HSHELL_HIGHBIT): app flashed its taskbar button for a message!
                const HSHELL_FLASH: usize = 0x8006;
                if wparam.0 == HSHELL_FLASH {
                    dock.on_window_flashed(HWND(lparam.0 as *mut _));
                }
                dock.schedule_window_refresh();
                return LRESULT(0);
            }

            match msg {
                WM_PAINT => {
                    let _ = ValidateRect(hwnd, None);
                    return LRESULT(0);
                }
                WM_DOCK_WINDOWS_CHANGED => {
                    window_tracker::ack_window_event();
                    dock.schedule_window_refresh();
                    return LRESULT(0);
                }
                WM_DOCK_ICON_READY => {
                    dock.consume_async_icons();
                    return LRESULT(0);
                }
                WM_TRASH_STATUS_READY => {
                    dock.consume_async_trash_status();
                    return LRESULT(0);
                }
                WM_CAPTURECHANGED => {
                    dock.cancel_active_drag();
                    return LRESULT(0);
                }
                WM_FLYOUT_STATUS_CHANGED => {
                    dock.status = system_status::query_system_status();
                    let st = dock.status.clone();
                    dock.for_each_top_bar_mut(|tb| tb.set_status(st.clone()));
                    if dock.vis == DockVisibility::Shown {
                        dock.request_render();
                    }
                    return LRESULT(0);
                }
                WM_TOPBAR_ACTION => {
                    dock.handle_top_bar_actions();
                    return LRESULT(0);
                }
                WM_CONNECTIVITY_UPDATED => {
                    let snap = connectivity::get_cached_snapshot();
                    let summary = snap.summary.clone();
                    dock.for_each_top_bar_mut(|tb| tb.set_connectivity(summary.clone()));
                    if let Some(ref mut f) = dock.flyout {
                        f.set_connectivity(snap);
                    }
                    return LRESULT(0);
                }
                WM_BRIGHTNESS_UPDATED => {
                    let snap = brightness::get_cached_snapshot();
                    dock.for_each_top_bar_mut(|tb| tb.set_brightness(snap.available, snap.percent));
                    if let Some(ref mut f) = dock.flyout {
                        f.set_brightness(snap);
                    }
                    return LRESULT(0);
                }
                WM_MEDIA_UPDATED => {
                    let snap = media_control::get_cached_snapshot();
                    dock.for_each_top_bar_mut(|tb| tb.set_media(snap.clone()));
                    if let Some(ref mut f) = dock.flyout {
                        f.set_media(snap);
                    }
                    return LRESULT(0);
                }
                WM_PERF_UPDATED => {
                    let snap = perf_monitor::get_cached_snapshot();
                    dock.for_each_top_bar_mut(|tb| tb.set_perf(snap));
                    return LRESULT(0);
                }
                WM_CONTEXT_MENU_CMD => {
                    dock.handle_context_menu_cmd(wparam.0 as u32);
                    return LRESULT(0);
                }
                WM_CONTEXT_MENU_CLOSED => {
                    dock.menu_open = false;
                    dock.flyout_closed_at = Some(Instant::now());
                    dock.leave_since = None;
                    return LRESULT(0);
                }
                WM_FLYOUT_SETTINGS_ACTION => {
                    dock.handle_settings_actions();
                    return LRESULT(0);
                }
                WM_UPDATE_STATE_CHANGED => {
                    let snap = updater::get_snapshot();
                    dock.for_each_top_bar_mut(|tb| tb.set_update_snapshot(snap.clone()));
                    if let Some(ref mut f) = dock.flyout {
                        f.set_update_snapshot(snap);
                    }
                    return LRESULT(0);
                }
                WM_SETTINGCHANGE => {
                    dock.sync_adaptive_theme();
                    return LRESULT(0);
                }
                WM_TRAY_ICONS_CHANGED => {
                    // Coalesce bursty tray updates (`NIM_DELETE -> NIM_ADD` icon recreates or
                    // multi-packet `NIM_ADD + NIM_MODIFY` sequences) within 45ms so the Tray Flyout
                    // never suffers single-frame window resize jitter! If `SetTimer` fails, flush
                    // immediately so subsequent tray updates are never stuck suppressed.
                    let flush_now = begin_tray_sync_debounce(&mut dock.tray_sync_pending, || {
                        SetTimer(hwnd, DOCK_TRAY_SYNC_DEBOUNCE_TIMER, 45, None) != 0
                    });
                    if flush_now {
                        dock.refresh_tray_icons();
                        dock.clear_foreground_and_stale_alerts();
                    }
                    return LRESULT(0);
                }
                WM_TRAY_ALERT => {
                    dock.handle_tray_alerts();
                    return LRESULT(0);
                }
                WM_FLYOUT_TRAY_ACTION => {
                    dock.handle_flyout_tray_actions();
                    return LRESULT(0);
                }
                WM_FLYOUT_CLOSED => {
                    dock.flyout_closed_at = Some(Instant::now());
                    dock.leave_since = None;
                    return LRESULT(0);
                }
                WM_TRASH_UPDATED => {
                    dock.refresh_trash_status();
                    if dock.vis == DockVisibility::Shown {
                        dock.request_render();
                    }
                    return LRESULT(0);
                }
                WM_FOLDER_PICKED => {
                    let picked = dock
                        .picked_folder_slot
                        .lock()
                        .ok()
                        .and_then(|mut g| g.take());
                    if let Some(folder) = picked {
                        let idx = dock.config.pinned.len();
                        if let Some(key) = dock.config.pin_from_dropped_path(&folder, idx) {
                            dock.refresh_running_apps();
                            for app in &mut dock.apps {
                                if app.key == key {
                                    app.bounce_t = 1.0;
                                    app.bounce_launch = false;
                                }
                            }
                            if dock.vis == DockVisibility::Shown {
                                dock.start_anim_timer();
                                dock.render_frame();
                            }
                        }
                    }
                    return LRESULT(0);
                }
                WM_VSYNC_TICK => {
                    if let Some(ref sub) = dock.vsync {
                        sub.ack_msg(wparam);
                    }
                    dock.tick_animation();
                    return LRESULT(0);
                }
                WM_TIMER => {
                    if wparam.0 == DOCK_ANIM_TIMER {
                        dock.tick_animation();
                    } else if wparam.0 == DOCK_STATUS_TIMER {
                        dock.guard_tray_zorder();
                        dock.sync_desktop_docked_state();
                        dock.sync_top_bar_live_state();
                        // Skip periodic BitBlt top-strip luma probe while a window animation is active
                        // (the coalesced DOCK_THEME_DEBOUNCE_TIMER will sample cleanly right after settle!).
                        if !dock.theme_sync_pending
                            && dock.last_win_refresh_at.elapsed() >= Duration::from_millis(420)
                        {
                            dock.sync_adaptive_theme();
                        }
                        dock.clear_foreground_and_stale_alerts();
                        dock.status = system_status::query_system_status();
                        let st = dock.status.clone();
                        dock.for_each_top_bar_mut(|tb| tb.set_status(st.clone()));
                        dock.sync_power_saver_mode();
                        dock.status_tick_count = dock.status_tick_count.wrapping_add(1);
                        media_control::request_async_refresh(dock.dock_hwnd);
                        let any_tb_visible_for_perf = dock
                            .top_bar
                            .as_ref()
                            .map(|tb| !tb.is_hidden_for_game())
                            .unwrap_or(false)
                            || dock
                                .secondary_top_bars
                                .iter()
                                .any(|tb| !tb.is_hidden_for_game());
                        if dock.is_top_bar_active()
                            && dock.config.top_bar_show_perf_monitor
                            && any_tb_visible_for_perf
                        {
                            perf_monitor::request_async_refresh(dock.dock_hwnd);
                        }
                        if dock.status_tick_count % 6 == 0 && dock.tray_proxy.is_some() {
                            brightness::request_async_refresh(dock.dock_hwnd);
                        }
                        dock.sync_do_not_disturb_now();
                        if dock.status_tick_count % 3 == 0 && dock.tray_proxy.is_some() {
                            let need_devices = dock
                                .flyout
                                .as_ref()
                                .map(|f| {
                                    f.is_open_kind(FlyoutKind::Bluetooth)
                                        || f.is_open_kind(FlyoutKind::Network)
                                })
                                .unwrap_or(false);
                            connectivity::request_async_refresh(dock.dock_hwnd, need_devices);
                        }
                        if dock.status_tick_count % 6 == 0 && dock.vis == DockVisibility::Shown {
                            dock.refresh_trash_status();
                        }
                        if dock.vis == DockVisibility::Shown && dock.shows_inline_status() {
                            dock.request_render();
                        }
                    } else if wparam.0 == DOCK_PEEK_TIMER {
                        dock.taskbar_guard.tick_tray_peek();
                        if let Some(updated) = media_control::tick_live_lyric(hwnd) {
                            dock.for_each_top_bar_mut(|tb| tb.set_media(updated.clone()));
                            if let Some(ref mut f) = dock.flyout {
                                f.set_media(updated);
                            }
                        }
                    } else if wparam.0 == DOCK_EDGE_WATCH_TIMER {
                        dock.tick_edge_watch();
                    } else if wparam.0 == DOCK_TRAY_INIT_TIMER {
                        let _ = KillTimer(hwnd, DOCK_TRAY_INIT_TIMER);
                        if let Some(ref mut proxy) = dock.tray_proxy {
                            proxy.request_refresh();
                            // Guard Z-rank #1 across the 0..1000ms registration window while slow/window-recreating
                            // apps like Wallpaper Engine (~300ms) destroy & recreate their tray windows!
                            dock.tray_zorder_checks_left = 8;
                            let _ = SetTimer(hwnd, DOCK_TRAY_ZORDER_TIMER, 120, None);
                        }
                    } else if wparam.0 == DOCK_TRAY_ZORDER_TIMER {
                        if let Some(ref proxy) = dock.tray_proxy {
                            proxy.ensure_topmost_if_needed();
                        }
                        if dock.tray_zorder_checks_left <= 1 {
                            dock.tray_zorder_checks_left = 0;
                            let _ = KillTimer(hwnd, DOCK_TRAY_ZORDER_TIMER);
                        } else {
                            dock.tray_zorder_checks_left -= 1;
                        }
                    } else if wparam.0 == DOCK_SERVICES_INIT_TIMER {
                        let _ = KillTimer(hwnd, DOCK_SERVICES_INIT_TIMER);
                        connectivity::request_async_refresh(hwnd, true);
                        brightness::request_async_refresh(hwnd);
                        media_control::request_async_refresh(hwnd);
                        if dock.is_top_bar_active() && dock.config.top_bar_show_perf_monitor {
                            perf_monitor::request_async_refresh(hwnd);
                        }
                    } else if wparam.0 == DOCK_WAKE_RECOVERY_TIMER {
                        let _ = KillTimer(hwnd, DOCK_WAKE_RECOVERY_TIMER);
                        dock.recover_after_wake();
                    } else if wparam.0 == DOCK_LAUNCH_FOCUS_TIMER {
                        dock.refresh_running_apps();
                        dock.check_pending_tray_wake_resolved();
                        dock.check_pending_launch_focus();
                    } else if wparam.0 == DOCK_TRAY_WAKE_TIMER {
                        dock.tick_pending_tray_wake();
                    } else if wparam.0 == DOCK_TRAY_SYNC_DEBOUNCE_TIMER {
                        let _ = KillTimer(hwnd, DOCK_TRAY_SYNC_DEBOUNCE_TIMER);
                        dock.tray_sync_pending = false;
                        dock.refresh_tray_icons();
                        dock.clear_foreground_and_stale_alerts();
                    } else if wparam.0 == DOCK_WIN_DEBOUNCE_TIMER {
                        dock.handle_windows_changed();
                    } else if wparam.0 == DOCK_HOOK_PROMOTE_TIMER {
                        if let Some(ref hook) = dock.win_key_hook {
                            hook.promote_if_idle();
                            dock.last_hook_promote_at = Instant::now();
                        }
                        if dock.hook_promote_followups_left > 1 {
                            dock.hook_promote_followups_left -= 1;
                            let _ = SetTimer(hwnd, DOCK_HOOK_PROMOTE_TIMER, 1200, None);
                        } else {
                            dock.hook_promote_followups_left = 0;
                            let _ = KillTimer(hwnd, DOCK_HOOK_PROMOTE_TIMER);
                        }
                    } else if wparam.0 == DOCK_THEME_DEBOUNCE_TIMER {
                        let _ = KillTimer(hwnd, DOCK_THEME_DEBOUNCE_TIMER);
                        dock.theme_sync_pending = false;
                        dock.sync_adaptive_theme();
                        // In zero-handle static glass mode (iGPU / battery eco), refresh the glass strip
                        // ONCE quietly 420ms after window transitions finish so it always matches the
                        // newly revealed desktop/window without ever stalling DWM mid-animation!
                        if dock.vis == DockVisibility::Shown && dock.renderer.is_static_backdrop_only() {
                            let (lx, ly) = (dock.win_left_px, dock.win_top_px);
                            dock.renderer.refresh_static_backdrop(lx, ly);
                            dock.request_render();
                        }
                    } else if wparam.0 == DOCK_TRAY_RECOVER_TIMER {
                        let _ = KillTimer(hwnd, DOCK_TRAY_RECOVER_TIMER);
                        if !dock.is_flyout_open()
                            && !dock.is_context_menu_open()
                            && !dock.taskbar_guard.is_tray_peeking()
                        {
                            if let Some(ref mut proxy) = dock.tray_proxy {
                                proxy.request_refresh();
                                dock.tray_zorder_checks_left = 8;
                                let _ = SetTimer(hwnd, DOCK_TRAY_ZORDER_TIMER, 120, None);
                            }
                        }
                    } else if wparam.0 == DOCK_UPDATE_CHECK_TIMER {
                        // Clean up leftover installer temp files once on startup
                        if dock.last_auto_update_check.is_none() {
                            std::thread::spawn(updater::cleanup_old_installers);
                        }
                        // Reschedule periodic background check every 6 hours
                        let _ = SetTimer(hwnd, DOCK_UPDATE_CHECK_TIMER, 6 * 3600 * 1000, None);
                        if dock.config.auto_update_enabled {
                            dock.last_auto_update_check = Some(Instant::now());
                            updater::check_for_updates_async(hwnd, true);
                        }
                    }
                    return LRESULT(0);
                }
                WM_HOTKEY => {
                    let id = wparam.0 as i32;
                    // Deduplicate against our WH_KEYBOARD_LL Alt+Space trigger (kept active alongside
                    // RegisterHotKey so elevated Admin windows also work seamlessly via UIPI).
                    if id == HOTKEY_SPOTLIGHT_ID
                        && hotkey_hook::ms_since_last_spotlight_trigger() < 150
                    {
                        return LRESULT(0);
                    }
                    let msg_to_post = match id {
                        HOTKEY_SPOTLIGHT_ID => Some(WM_DESKPAD_TOGGLE_SPOTLIGHT),
                        HOTKEY_SCREENSHOT_ID => Some(WM_DESKPAD_START_SCREENSHOT),
                        HOTKEY_CLIPBOARD_ID => Some(WM_DESKPAD_TOGGLE_CLIPBOARD),
                        _ => None,
                    };
                    if let Some(ipc_msg) = msg_to_post {
                        let own = dock.own_hwnds();
                        let tier = system_status::classify_foreground_window(
                            &own,
                            &dock.config.game_fullscreen_blacklist,
                        );
                        if tier != WindowFullscreenTier::GameFullscreen {
                            // Preserve WM_HOTKEY foreground-activation grant across the PostMessageW handoff.
                            let _ = AllowSetForegroundWindow(GetCurrentProcessId());
                            let _ = PostMessageW(dock.ipc_hwnd, ipc_msg, WPARAM(0), LPARAM(0));
                        }
                    }
                    return LRESULT(0);
                }
                WM_POWERBROADCAST => {
                    match wparam.0 {
                        PBT_APMSUSPEND => {
                            crate::core::logger::log_info("power", "system suspending, ending capture session");
                            dock.renderer.end_capture_session();
                        }
                        PBT_APMRESUMESUSPEND | PBT_APMRESUMEAUTOMATIC => {
                            crate::core::logger::log_info("power", "system resumed, scheduling wake recovery");
                            dock.schedule_wake_recovery();
                        }
                        PBT_APMPOWERSTATUSCHANGE => {
                            // Instant AC plug/unplug reaction: immediately toggles exact integer
                            // VSync battery-saver cadence + zero-VRAM static Liquid Glass backdrop!
                            dock.status = system_status::query_system_status();
                            let st = dock.status.clone();
                            dock.for_each_top_bar_mut(|tb| tb.set_status(st.clone()));
                            dock.sync_power_saver_mode();
                            if dock.vis == DockVisibility::Shown && dock.shows_inline_status() {
                                dock.request_render();
                            }
                        }
                        _ => {}
                    }
                    return LRESULT(1);
                }
                WM_WTSSESSION_CHANGE => {
                    match wparam.0 {
                        WTS_SESSION_LOCK => {
                            crate::core::logger::log_info("session", "session locked");
                            hotkey_hook::reset_state();
                            dock.renderer.end_capture_session();
                        }
                        WTS_SESSION_UNLOCK | WTS_CONSOLE_CONNECT => {
                            crate::core::logger::log_info("session", "session unlocked, reinstalling WinKeyHook");
                            // Immediately reset & reinstall WinKeyHook on unlock (0ms delay!) so even
                            // pressing Win immediately after login never leaks to Windows Start Menu!
                            hotkey_hook::reset_state();
                            hotkey_hook::set_game_fullscreen_active(false);
                            if let Some(ref mut hook) = dock.win_key_hook {
                                hook.reinstall_if_enabled();
                            }
                            dock.schedule_wake_recovery();
                        }
                        _ => {}
                    }
                    return LRESULT(0);
                }
                WM_DISPLAYCHANGE | WM_DPICHANGED => {
                    crate::core::logger::log_info("display", "display or DPI change detected");
                    dock.handle_display_or_dpi_change();
                    return LRESULT(0);
                }
                WM_SETCURSOR => {
                    let cur = if dock.hover.is_some() { IDC_HAND } else { IDC_ARROW };
                    if let Ok(h) = LoadCursorW(None, cur) {
                        SetCursor(h);
                    }
                    return LRESULT(1);
                }
                WM_DROPFILES => {
                    dock.on_drop_files(HDROP(wparam.0 as *mut _));
                    return LRESULT(0);
                }
                WM_MOUSEACTIVATE => {
                    return LRESULT(MA_NOACTIVATE as isize);
                }
                WM_MOUSEMOVE => {
                    let (x, y) = dock.dip_from_lparam(lparam);
                    dock.on_mouse_move(x, y);
                    return LRESULT(0);
                }
                WM_MOUSELEAVE => {
                    dock.on_mouse_leave();
                    return LRESULT(0);
                }
                WM_LBUTTONDOWN => {
                    let (x, y) = dock.dip_from_lparam(lparam);
                    dock.on_lbutton_down(x, y);
                    return LRESULT(0);
                }
                WM_LBUTTONUP => {
                    let (x, y) = dock.dip_from_lparam(lparam);
                    dock.on_lbutton_up(x, y);
                    return LRESULT(0);
                }
                WM_MBUTTONUP => {
                    let (x, y) = dock.dip_from_lparam(lparam);
                    dock.on_mbutton_up(x, y);
                    return LRESULT(0);
                }
                WM_RBUTTONDOWN => {
                    let (x, y) = dock.dip_from_lparam(lparam);
                    dock.on_rbutton_down(x, y);
                    return LRESULT(0);
                }
                WM_RBUTTONUP => {
                    let (x, y) = dock.dip_from_lparam(lparam);
                    dock.on_rbutton_up(x, y);
                    return LRESULT(0);
                }
                WM_MOUSEWHEEL => {
                    let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
                    dock.on_mouse_wheel(delta);
                    return LRESULT(0);
                }
                WM_CLOSE | WM_DESTROY => {
                    return LRESULT(0);
                }
                _ => {}
            }
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe extern "system" fn preview_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(rc) = clone_wnd_rc::<LiquidGlassDockInner>(hwnd) {
        if let Ok(mut dock) = rc.try_borrow_mut() {
            match msg {
                WM_PAINT => {
                    dock.paint_preview();
                    return LRESULT(0);
                }
                WM_DROPFILES => {
                    dock.on_drop_files(HDROP(wparam.0 as *mut _));
                    return LRESULT(0);
                }
                WM_MOUSEACTIVATE => {
                    return LRESULT(MA_NOACTIVATE as isize);
                }
                WM_MOUSEMOVE => {
                    let x = (lparam.0 & 0xFFFF) as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                    let mut hov_card = None;
                    let mut hov_close = None;
                    for (i, c) in dock.preview.cards.iter().enumerate() {
                        if x >= c.card_rect.left
                            && x <= c.card_rect.right
                            && y >= c.card_rect.top
                            && y <= c.card_rect.bottom
                        {
                            hov_card = Some(i);
                            if x >= c.close_rect.left
                                && x <= c.close_rect.right
                                && y >= c.close_rect.top
                                && y <= c.close_rect.bottom
                            {
                                hov_close = Some(i);
                            }
                            break;
                        }
                    }
                    if hov_card != dock.preview.hovered_card
                        || hov_close != dock.preview.hovered_close
                    {
                        dock.preview.hovered_card = hov_card;
                        dock.preview.hovered_close = hov_close;
                        let _ = windows::Win32::Graphics::Gdi::InvalidateRect(hwnd, None, false);
                    }
                    return LRESULT(0);
                }
                WM_LBUTTONUP => {
                    let x = (lparam.0 & 0xFFFF) as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                    let mut action: Option<(HWND, bool)> = None;
                    for c in &dock.preview.cards {
                        if x >= c.card_rect.left
                            && x <= c.card_rect.right
                            && y >= c.card_rect.top
                            && y <= c.card_rect.bottom
                        {
                            let close = x >= c.close_rect.left
                                && x <= c.close_rect.right
                                && y >= c.close_rect.top
                                && y <= c.close_rect.bottom;
                            action = Some((c.hwnd, close));
                            break;
                        }
                    }
                    if let Some((target, close)) = action {
                        dock.hide_preview();
                        if close {
                            window_tracker::close_window(target);
                        } else {
                            window_tracker::activate_window(target);
                        }
                    }
                    return LRESULT(0);
                }
                WM_MBUTTONUP => {
                    let x = (lparam.0 & 0xFFFF) as i16 as i32;
                    let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
                    let target = dock.preview.cards.iter().find_map(|c| {
                        if x >= c.card_rect.left
                            && x <= c.card_rect.right
                            && y >= c.card_rect.top
                            && y <= c.card_rect.bottom
                        {
                            Some(c.hwnd)
                        } else {
                            None
                        }
                    });
                    if let Some(t) = target {
                        dock.hide_preview();
                        window_tracker::close_window(t);
                    }
                    return LRESULT(0);
                }
                WM_SETCURSOR => {
                    if let Ok(h) = LoadCursorW(None, IDC_HAND) {
                        SetCursor(h);
                    }
                    return LRESULT(1);
                }
                _ => {}
            }
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn apply_preview_acrylic(hwnd: HWND, is_light: bool) {
    unsafe {
        let dark: i32 = if is_light { 0 } else { 1 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        // Subtle adaptive border matching DeskPad's Acrylic flyouts
        let border_color: u32 = if is_light { 0x00D6_DCE4 } else { 0x0048_4E5C };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border_color as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
        // ACCENT_ENABLE_ACRYLICBLURBEHIND = 4, AABBGGRR
        win32_util::set_window_accent_policy(
            hwnd,
            4,
            2,
            if is_light { 0xCCFA_F8F5 } else { 0xBC18_1C28 },
        );
    }
}

fn primary_monitor_info() -> (RECT, f32) {
    unsafe {
        let hmon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let rc = if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            mi.rcMonitor
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }
        };
        let mut dx = 96u32;
        let mut dy = 96u32;
        let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        (rc, dx.max(96) as f32)
    }
}

/// Bottom-edge summon strip (4px deep along the entire monitor bottom, matching macOS Dock).
fn point_in_bottom_trigger_strip(pt: POINT, mon_rect: RECT) -> bool {
    pt.x >= mon_rect.left
        && pt.x <= mon_rect.right
        && pt.y >= mon_rect.bottom - 4
        && pt.y <= mon_rect.bottom + 2
}

/// Unified Dock keep-alive cushion:
/// Strictly guarantees `TriggerStrip ⊂ KeepAliveZone` with an 8px vertical hysteresis deadband
/// (`bottom - 12` vs `bottom - 4`) so resting the cursor ANYWHERE along the bottom edge (even
/// horizontally outside the narrow centered Dock pill!) keeps the Dock calmly open with ZERO
/// show/hide twitching, while lifting the cursor off the edge smoothly retracts it once!
/// Dynamic idle Liquid Glass DXGI polling cadence:
/// - AC power + live backdrop (video/Wallpaper Engine): 16ms (~60Hz silky refraction)
/// - AC power + completely static desktop (>= 1.5s): 50ms (~20Hz low-wakeup probe)
/// - Battery + battery-saver enabled + live backdrop: 40ms (~25Hz laptop power saving)
/// - Battery + battery-saver enabled + static desktop (>= 1.5s): 100ms (~10Hz deep idle)
/// Any hover/animation/drag instantly overrides this to 6ms (~165Hz)!
fn compute_idle_poll_interval_ms(
    plugged_in: bool,
    battery_saver_enabled: bool,
    static_for: Duration,
) -> u32 {
    let is_static = static_for >= Duration::from_millis(1500);
    if !plugged_in && battery_saver_enabled {
        if is_static { 100 } else { 40 }
    } else if is_static {
        50
    } else {
        16
    }
}

fn point_in_dock_keep_alive_zone(
    pt: POINT,
    mon_rect: RECT,
    dock_left_px: i32,
    dock_width_px: i32,
    pill_height_dip: f32,
    dpi: f32,
) -> bool {
    // 1. Full-width bottom edge keep-alive strip (strict superset of trigger strip + 8px vertical hysteresis)
    if pt.x >= mon_rect.left
        && pt.x <= mon_rect.right
        && pt.y >= mon_rect.bottom - 12
        && pt.y <= mon_rect.bottom + 2
    {
        return true;
    }
    // 2. Centered Dock capsule hover cushion
    let scale = dpi / 96.0;
    let cushion_top =
        mon_rect.bottom - ((pill_height_dip + PILL_BOTTOM_MARGIN_DIP + 36.0) * scale) as i32;
    pt.x >= dock_left_px - (28.0 * scale) as i32
        && pt.x <= dock_left_px + dock_width_px + (28.0 * scale) as i32
        && pt.y >= cushion_top
        && pt.y <= mon_rect.bottom + 2
}

/// Pure state machine reconciling DeskPad's Do Not Disturb indicator with Windows 11 WNF:
/// - Disables immediately when Windows reports DND off (`live_dnd == false`).
/// - Completely ignores transient automatic fullscreen Focus Assist activations (Launchpad,
///   PixPin/Snipping Tool, fullscreen videos/games, `QUNS_BUSY`) so ghost moon icons NEVER appear.
/// - Requires 2 consecutive normal-desktop readings before adopting an external `false -> true` change.
fn reconcile_do_not_disturb_state(
    current: bool,
    ext_on_streak: u8,
    live_dnd: bool,
    in_auto_fullscreen: bool,
) -> (bool, u8) {
    if !live_dnd {
        return (false, 0);
    }
    if current {
        return (true, 0);
    }
    if in_auto_fullscreen {
        return (false, 0);
    }
    let next_streak = ext_on_streak.saturating_add(1);
    if next_streak >= 2 {
        (true, next_streak)
    } else {
        (false, next_streak)
    }
}
