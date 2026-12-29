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

use crate::anim::{self, Spring1D, VsyncSubscription, WM_VSYNC_TICK};
use crate::app_vault;
use crate::brightness::{self, WM_BRIGHTNESS_UPDATED};
use crate::connectivity::{self, WM_CONNECTIVITY_UPDATED};
use crate::context_menu::{
    AcrylicContextMenu, MenuItem, WM_CONTEXT_MENU_CLOSED, WM_CONTEXT_MENU_CMD,
};
use crate::dock_config::{DockConfig, HotCornerAction, PinnedDockApp, ThemeMode};
use crate::hotkey_hook::{self, WinKeyHook};
use crate::icon_loader::{self, IconPixels};
use crate::ipc::{
    WM_DESKPAD_COLLECT, WM_DESKPAD_QUIT, WM_DESKPAD_RESTORE, WM_DESKPAD_START_SCREENSHOT,
    WM_DESKPAD_SYNC_CLIPBOARD_CFG, WM_DESKPAD_TOGGLE, WM_DESKPAD_TOGGLE_CLIPBOARD,
    WM_DESKPAD_TOGGLE_SPOTLIGHT,
};
use crate::liquid_glass::{LiquidGlassRenderer, SharedGpuContext};
use crate::media_control::{self, MediaCommand, WM_MEDIA_UPDATED};
use crate::perf_monitor::{self, WM_PERF_UPDATED};
use crate::renderer::{point_in_rect, rect, rgba};
use crate::shortcuts::{self, IconSource};
use crate::status_flyout::{
    FlyoutAnchorEdge, FlyoutKind, SettingsAction, StatusFlyout, TrayFlyoutAction, WM_FLYOUT_CLOSED,
    WM_FLYOUT_SETTINGS_ACTION, WM_FLYOUT_STATUS_CHANGED, WM_FLYOUT_TRAY_ACTION,
};
use crate::system_status::{self, MonitorDescriptor, SystemStatus, WindowFullscreenTier};
use crate::taskbar_guard::TaskbarGuard;
use crate::theme;
use crate::top_bar::{TopBarAction, TopMenuBar, WM_TOPBAR_ACTION};
use crate::tray_proxy::{
    TrayClickResult, TrayIconId, TrayIconItem, TrayMouseEvent, TrayProxy, WM_TRAY_ALERT,
    WM_TRAY_ICONS_CHANGED,
};
use crate::updater::{self, WM_UPDATE_STATE_CHANGED};
use crate::win32_util::{self, ComGuard, OwnedHwnd, bind_wnd_rc, clone_wnd_rc, unbind_wnd_rc};
use crate::window_tracker::{self, RunningAppGroup, TrackedWindow, WM_DOCK_WINDOWS_CHANGED, WindowTracker};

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

    apps: Vec<DockAppEntry>,
    unpinned_order: Vec<String>,
    icon_cache: HashMap<String, IconPixels>,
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
            let mut icon_cache = HashMap::new();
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
                    icon_cache.insert("sys:launchpad".to_string(), px);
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
                    apps: Vec::new(),
                    unpinned_order: Vec::new(),
                    icon_cache,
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

    fn refresh_running_apps(&mut self) {
        if self.drag.is_some() {
            self.deferred_win_refresh_after_drag = true;
            return;
        }
        let running = window_tracker::enumerate_running_apps(self.own_pid);
        let mut running_map: HashMap<String, RunningAppGroup> = running
            .into_iter()
            .map(|g| (g.match_key.clone(), g))
            .collect();

        // 0. Built-in Finder (访达 / 文件资源管理器) fixed directly to the left of Trash:
        //    claim all live Explorer windows here so Explorer NEVER duplicates into the temp zone.
        if self.config.show_dock_finder {
            self.ensure_finder_icon_loaded();
            let explorer_keys: Vec<String> = running_map
                .iter()
                .filter(|(_, g)| is_explorer_running_group(g))
                .map(|(k, _)| k.clone())
                .collect();
            let mut finder_wins = Vec::new();
            let mut finder_fg = false;
            for k in explorer_keys {
                if let Some(g) = running_map.remove(&k) {
                    finder_fg |= g.is_foreground;
                    finder_wins.extend(g.windows);
                }
            }
            self.finder_windows = finder_wins;
            self.finder_is_foreground = finder_fg;
        } else {
            self.finder_windows.clear();
            self.finder_is_foreground = false;
        }
        if self.config.show_dock_trash {
            self.ensure_trash_icons_loaded();
        }

        let prev_hover: HashMap<String, (Spring1D, f32, bool)> = self
            .apps
            .iter()
            .map(|a| (a.key.clone(), (a.hover, a.bounce_t, a.bounce_launch)))
            .collect();

        let mut pinned_entries = Vec::with_capacity(self.config.pinned.len());

        // 1. Pinned apps & custom category dividers in exact saved order
        let mut pinned_runs: Vec<Option<RunningAppGroup>> = Vec::with_capacity(self.config.pinned.len());
        let mut pinned_resolved: Vec<(PathBuf, Option<PathBuf>, Option<String>, bool, bool)> =
            Vec::with_capacity(self.config.pinned.len());

        for p in &self.config.pinned {
            if p.is_divider() {
                pinned_runs.push(None);
                pinned_resolved.push((PathBuf::new(), None, None, false, true));
                continue;
            }
            let live_launch = app_vault::resolve_live_path(&p.launch_path);
            let live_target = p
                .target_exe
                .as_ref()
                .map(|e| app_vault::resolve_live_path(e));
            // If a pinned .lnk points to a Desktop .exe that moved into Vault, launch the live target directly!
            let effective_launch = match (&p.target_exe, &live_target) {
                (Some(orig), Some(resolved)) if !orig.exists() && resolved.exists() => {
                    resolved.clone()
                }
                _ => live_launch,
            };
            let is_folder = effective_launch.is_dir();
            let pinned_aumid = if is_folder {
                None
            } else if let Some(ref a) = p.aumid {
                let s = a.trim().to_ascii_lowercase();
                if s.is_empty() { None } else { Some(s) }
            } else {
                // Lazily resolve & cache `.lnk` AUMID once for existing saved pins (e.g. Douyin / Discord / PWAs)
                let launch_for_aumid = effective_launch.clone();
                self.resolved_aumids
                    .entry(p.match_key.clone())
                    .or_insert_with(|| {
                        crate::dock_config::resolve_lnk_aumid(&p.launch_path)
                            .or_else(|| crate::dock_config::resolve_lnk_aumid(&launch_for_aumid))
                    })
                    .clone()
            };

            let run = if is_folder {
                None
            } else {
                let aumid_conflicts = |cand_aumid: Option<&str>| -> bool {
                    matches!(
                        (pinned_aumid.as_deref(), cand_aumid),
                        (Some(pa), Some(ca)) if pa != ca
                    )
                };
                // Pass 1a: exact native Windows AppUserModelID match (Gold Standard!)
                let by_aumid = pinned_aumid.as_deref().and_then(|pa| {
                    running_map
                        .iter()
                        .find(|(_, g)| g.aumid.as_deref() == Some(pa))
                        .map(|(k, _)| k.clone())
                        .and_then(|k| running_map.remove(&k))
                });
                by_aumid.or_else(|| {
                    let live_launch_key = effective_launch.to_string_lossy().to_lowercase();
                    let live_target_key = live_target
                        .as_ref()
                        .map(|e| e.to_string_lossy().to_lowercase());
                    let take_if_compatible =
                        |map: &mut HashMap<String, RunningAppGroup>, key: &str| {
                            if let Some(g) = map.get(key) {
                                if !aumid_conflicts(g.aumid.as_deref()) {
                                    return map.remove(key);
                                }
                            }
                            None
                        };
                    take_if_compatible(&mut running_map, &p.match_key)
                        .or_else(|| {
                            live_target_key
                                .as_deref()
                                .and_then(|k| take_if_compatible(&mut running_map, k))
                        })
                        .or_else(|| take_if_compatible(&mut running_map, &live_launch_key))
                })
            };

            pinned_runs.push(run);
            pinned_resolved.push((effective_launch, live_target, pinned_aumid, is_folder, false));
        }

        // Pass 2: universal fallback for launcher/versioned/stub apps (e.g. Douyin `douyin_launcher.exe`
        // -> `4.8.0\douyin.exe`, Steam -> `steamwebhelper.exe`, Desktop `Firefox.exe`, Squirrel `Update.exe`,
        // JianyingPro versioned folders) so they NEVER duplicate on the Dock!
        for (idx, p) in self.config.pinned.iter().enumerate() {
            let (ref effective_launch, ref live_target, ref pinned_aumid, is_folder, is_sep) =
                pinned_resolved[idx];
            if is_sep || is_folder || pinned_runs[idx].is_some() || running_map.is_empty() {
                continue;
            }
            if let Some(matched_key) = find_fallback_running_match(
                p,
                effective_launch,
                live_target.as_deref(),
                pinned_aumid.as_deref(),
                &running_map,
            ) {
                pinned_runs[idx] = running_map.remove(&matched_key);
            }
        }

        // Pass 2b: unclaimed same-executable fallback for apps whose shortcut carries a sub-feature
        // or timestamped AUMID (e.g. Quark CloudDrive `QuarkClouddrive_1796461393645` -> runtime
        // `7.7.0.1113\quark.exe` with AUMID `Quark`). Runs ONLY after Pass 1 & Pass 2 gave exact-AUMID
        // pins first priority, and strictly refuses to merge PWAs (`_crx_`), browser profiles
        // (`.UserData.`), or UWP hosts (`ApplicationFrameHost`).
        if !running_map.is_empty() {
            for (idx, _p) in self.config.pinned.iter().enumerate() {
                let (ref effective_launch, ref live_target, ref pinned_aumid, is_folder, is_sep) =
                    pinned_resolved[idx];
                if is_sep || is_folder || pinned_runs[idx].is_some() || running_map.is_empty() {
                    continue;
                }
                if let Some(matched_key) = find_unclaimed_same_exe_match(
                    effective_launch,
                    live_target.as_deref(),
                    pinned_aumid.as_deref(),
                    &running_map,
                ) {
                    pinned_runs[idx] = running_map.remove(&matched_key);
                }
            }
        }

        // Pass 3: absorb any remaining companion/helper running group belonging to an already-matched
        // pinned app (e.g. a startup splash/launcher process alive alongside the main process).
        if !running_map.is_empty() {
            for (idx, p) in self.config.pinned.iter().enumerate() {
                let (ref effective_launch, ref live_target, ref pinned_aumid, is_folder, is_sep) =
                    pinned_resolved[idx];
                if is_sep || is_folder || running_map.is_empty() {
                    continue;
                }
                while let Some(extra_key) = find_fallback_running_match(
                    p,
                    effective_launch,
                    live_target.as_deref(),
                    pinned_aumid.as_deref(),
                    &running_map,
                )
                .or_else(|| {
                    find_unclaimed_same_exe_match(
                        effective_launch,
                        live_target.as_deref(),
                        pinned_aumid.as_deref(),
                        &running_map,
                    )
                }) {
                    if let Some(extra) = running_map.remove(&extra_key) {
                        if let Some(ref mut base) = pinned_runs[idx] {
                            base.is_foreground |= extra.is_foreground;
                            base.windows.extend(extra.windows);
                        } else {
                            pinned_runs[idx] = Some(extra);
                        }
                    }
                }
            }
        }

        for ((p, run), (effective_launch, live_target, pinned_aumid, is_folder, is_sep)) in self
            .config
            .pinned
            .iter()
            .zip(pinned_runs.into_iter())
            .zip(pinned_resolved.into_iter())
        {
            let (hv, bt, bl) = prev_hover
                .get(&p.match_key)
                .copied()
                .unwrap_or((Spring1D::new(0.0), 0.0, false));
            if is_sep {
                pinned_entries.push(DockAppEntry {
                    key: p.match_key.clone(),
                    name: p.name.clone(),
                    pinned: true,
                    is_folder: false,
                    is_separator: true,
                    launch_path: None,
                    target_exe: None,
                    aumid: None,
                    windows: Vec::new(),
                    is_foreground: false,
                    hover: hv,
                    bounce_t: bt,
                    bounce_launch: false,
                });
                continue;
            }

            let (windows, is_fg) = match run {
                Some(g) => (g.windows, g.is_foreground),
                None => (Vec::new(), false),
            };

            let is_shortcut_file = effective_launch
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("lnk") || e.eq_ignore_ascii_case("url"))
                .unwrap_or(false);
            let live_icon_file = if is_shortcut_file {
                &effective_launch
            } else {
                live_target.as_ref().unwrap_or(&effective_launch)
            };
            let path_shifted = self.resolved_icon_paths.get(&p.match_key) != Some(live_icon_file);
            if !self.icon_cache.contains_key(&p.match_key) || path_shifted {
                let src = crate::shortcuts::resolve_pinned_icon_source(
                    &effective_launch,
                    live_target.as_deref(),
                    pinned_aumid.as_deref(),
                );
                let mut px = icon_loader::load_shortcut_icon(&effective_launch, &src);
                self.unresolved_proxy_icon_keys.remove(&p.match_key);
                // Last-resort recovery for browser-proxy web apps whose `.ico` disappeared on disk:
                // extract from the live HWND now if running, or remember for auto-healing on launch!
                if crate::shortcuts::is_browser_proxy_exe(live_target.as_deref())
                    && !matches!(src, IconSource::FileIndex(_, _))
                {
                    if let Some(win_px) = windows
                        .first()
                        .and_then(|w| window_tracker::extract_hwnd_icon(w.hwnd))
                    {
                        px = win_px;
                    } else {
                        self.unresolved_proxy_icon_keys.insert(p.match_key.clone());
                    }
                }
                self.renderer.set_icon(&p.match_key, &px);
                self.icon_cache.insert(p.match_key.clone(), px);
                self.resolved_icon_paths
                    .insert(p.match_key.clone(), live_icon_file.clone());
            } else if self.unresolved_proxy_icon_keys.contains(&p.match_key) {
                if let Some(win_px) = windows
                    .first()
                    .and_then(|w| window_tracker::extract_hwnd_icon(w.hwnd))
                {
                    self.renderer.set_icon(&p.match_key, &win_px);
                    self.icon_cache.insert(p.match_key.clone(), win_px);
                    self.unresolved_proxy_icon_keys.remove(&p.match_key);
                }
            }
            pinned_entries.push(DockAppEntry {
                key: p.match_key.clone(),
                name: p.name.clone(),
                pinned: true,
                is_folder,
                is_separator: false,
                launch_path: Some(effective_launch),
                target_exe: live_target,
                aumid: pinned_aumid,
                windows,
                is_foreground: is_fg,
                hover: hv,
                bounce_t: bt,
                bounce_launch: bl,
            });
        }

        // 2. Additional running unpinned apps (preserve user's dragged session order!)
        let mut unpinned: Vec<RunningAppGroup> = running_map.into_values().collect();
        unpinned.sort_by(|a, b| {
            let pa = self
                .unpinned_order
                .iter()
                .position(|k| k == &a.match_key)
                .unwrap_or(usize::MAX);
            let pb = self
                .unpinned_order
                .iter()
                .position(|k| k == &b.match_key)
                .unwrap_or(usize::MAX);
            pa.cmp(&pb)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        let mut unpinned_entries = Vec::with_capacity(unpinned.len());
        for g in unpinned {
            if !self.icon_cache.contains_key(&g.match_key) {
                // Seed a lightweight placeholder immediately and decode the real `.exe`/window icon
                // on a background STA thread so AV-locked `.exe` disk I/O or hung startup windows
                // NEVER block Dock summoning on the UI thread!
                let placeholder = icon_loader::make_fallback_icon(64);
                self.renderer.ensure_icon(&g.match_key, &placeholder);
                self.icon_cache.insert(g.match_key.clone(), placeholder);
                self.placeholder_icon_keys.insert(g.match_key.clone());
                if self.loading_icon_keys.insert(g.match_key.clone()) {
                    let key_owned = g.match_key.clone();
                    let exe_owned = g.exe_path.clone();
                    let first_hwnd_raw = g
                        .windows
                        .first()
                        .map(|w| w.hwnd.0 as isize)
                        .unwrap_or(0);
                    let slot = Arc::clone(&self.pending_async_icons);
                    let raw_hwnd = self.dock_hwnd.0 as isize;
                    std::thread::spawn(move || {
                        struct AsyncIconCompletion {
                            key: Option<String>,
                            slot: Arc<Mutex<Vec<(String, Option<IconPixels>)>>>,
                            raw_hwnd: isize,
                        }
                        impl Drop for AsyncIconCompletion {
                            fn drop(&mut self) {
                                if let Some(k) = self.key.take() {
                                    if let Ok(mut q) = self.slot.lock() {
                                        q.push((k, None));
                                    }
                                    unsafe {
                                        let h = HWND(self.raw_hwnd as *mut _);
                                        if !h.is_invalid() {
                                            let _ = PostMessageW(
                                                h,
                                                WM_DOCK_ICON_READY,
                                                WPARAM(0),
                                                LPARAM(0),
                                            );
                                        }
                                    }
                                }
                            }
                        }
                        let mut guard = AsyncIconCompletion {
                            key: Some(key_owned),
                            slot: Arc::clone(&slot),
                            raw_hwnd,
                        };
                        let _com = ComGuard::init_sta();
                        let px = window_tracker::load_running_app_icon_by_parts(
                            exe_owned.as_deref(),
                            first_hwnd_raw,
                        );
                        if let Some(k) = guard.key.take() {
                            if let Ok(mut q) = slot.lock() {
                                q.push((k, Some(px)));
                            }
                            unsafe {
                                let h = HWND(raw_hwnd as *mut _);
                                if !h.is_invalid() {
                                    let _ = PostMessageW(h, WM_DOCK_ICON_READY, WPARAM(0), LPARAM(0));
                                }
                            }
                        }
                    });
                }
            }
            let (hv, bt, bl) = prev_hover
                .get(&g.match_key)
                .copied()
                .unwrap_or((Spring1D::new(0.0), 0.0, false));
            unpinned_entries.push(DockAppEntry {
                key: g.match_key.clone(),
                name: g.name,
                pinned: false,
                is_folder: false,
                is_separator: false,
                launch_path: g.exe_path.clone(),
                target_exe: g.exe_path,
                aumid: g.aumid,
                windows: g.windows,
                is_foreground: g.is_foreground,
                hover: hv,
                bounce_t: bt,
                bounce_launch: bl,
            });
        }

        // 3. Divider-driven 3-zone visual assembly:
        //    [Left Pinned Zone] (┆ auto) [Temp Running Apps] [Right Pinned Zone (starting at rightmost divider)]
        let right_split = compute_right_pinned_split(
            &self.config.pinned,
            self.config.show_launchpad_divider,
        )
        .min(pinned_entries.len());
        let right_pinned = pinned_entries.split_off(right_split);
        let mut next_apps =
            Vec::with_capacity(pinned_entries.len() + unpinned_entries.len() + right_pinned.len());
        next_apps.extend(pinned_entries);
        next_apps.extend(unpinned_entries);
        next_apps.extend(right_pinned);

        self.apps = next_apps;
        // Prune pinned metadata caches so unpinned apps never leak paths or AUMIDs across sessions
        let pinned_keys: HashSet<&str> = self
            .config
            .pinned
            .iter()
            .map(|p| p.match_key.as_str())
            .collect();
        self.resolved_icon_paths
            .retain(|k, _| pinned_keys.contains(k.as_str()));
        self.resolved_aumids
            .retain(|k, _| pinned_keys.contains(k.as_str()));
        // Periodically GC icon cache & GPU textures for closed unpinned apps so long sessions stay tiny
        if self.icon_cache.len() > self.apps.len() + 26 {
            let live_keys: std::collections::HashSet<String> = self
                .apps
                .iter()
                .map(|a| a.key.clone())
                .chain([
                    "sys:launchpad".to_string(),
                    "sys:finder".to_string(),
                    "sys:trash_empty".to_string(),
                    "sys:trash_full".to_string(),
                ])
                .chain(self.pinned_tray_icons.iter().map(|t| t.bitmap_key()))
                .collect();
            self.icon_cache.retain(|k, _| live_keys.contains(k));
            self.placeholder_icon_keys.retain(|k| live_keys.contains(k));
            self.renderer.retain_icons(|k| live_keys.contains(k));
        }
        self.update_dock_window_geometry();
    }

    fn consume_async_icons(&mut self) {
        let ready: Vec<(String, Option<IconPixels>)> = self
            .pending_async_icons
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default();
        if ready.is_empty() {
            return;
        }
        let mut updated = false;
        for (key, px_opt) in ready {
            self.loading_icon_keys.remove(&key);
            let was_placeholder = self.placeholder_icon_keys.remove(&key);
            if let Some(px) = px_opt {
                if self.apps.iter().any(|a| a.key == key) {
                    self.renderer.set_icon(&key, &px);
                    self.icon_cache.insert(key, px);
                    updated = true;
                } else if was_placeholder {
                    // App exited while its icon decoded: evict placeholder so next launch reloads fresh
                    self.icon_cache.remove(&key);
                }
            } else if was_placeholder {
                self.icon_cache.remove(&key);
            }
        }
        if updated && self.vis == DockVisibility::Shown {
            self.request_render();
        }
    }

    /// Coalesces & throttles rapid WinEvent / ShellHook storms during heavy app launches so
    /// DeskPad stays 100% responsive and never starves bottom-edge summon timers!
    fn schedule_window_refresh(&mut self) {
        if !self.win_refresh_pending
            && self.last_win_refresh_at.elapsed() >= Duration::from_millis(55)
        {
            self.handle_windows_changed();
        } else if !self.win_refresh_pending {
            self.win_refresh_pending = true;
            unsafe {
                let _ = SetTimer(self.dock_hwnd, DOCK_WIN_DEBOUNCE_TIMER, 55, None);
            }
        }
    }

    fn handle_windows_changed(&mut self) {
        self.win_refresh_pending = false;
        self.last_win_refresh_at = Instant::now();
        unsafe {
            let _ = KillTimer(self.dock_hwnd, DOCK_WIN_DEBOUNCE_TIMER);
        }
        self.refresh_running_apps();
        self.check_pending_tray_wake_resolved();
        self.check_pending_launch_focus();
        self.clear_foreground_and_stale_alerts();
        self.sync_desktop_docked_state();
        self.guard_tray_zorder();
        self.sync_top_bar_live_state();
        // Defer live top-strip luma sampling (`BitBlt(GetDC(None))`) until 420ms AFTER the latest
        // window transition finishes, so DWM's ~250ms minimize/restore animation is NEVER stalled
        // mid-flight on Intel/AMD iGPU or hybrid Optimus laptops!
        self.theme_sync_pending = true;
        unsafe {
            let _ = SetTimer(self.dock_hwnd, DOCK_THEME_DEBOUNCE_TIMER, 420, None);
        }
        let tier = system_status::classify_foreground_window(
            &self.own_hwnds(),
            &self.config.game_fullscreen_blacklist,
        );
        // Keep 3px bottom sentinel on top of normal/maximized windows (never interrupt 3D games)
        if self.config.enabled
            && self.config.auto_hide
            && tier == WindowFullscreenTier::Normal
        {
            self.position_sentinel();
        }
        if self.vis == DockVisibility::Shown {
            self.request_render();
        }
    }

    fn refresh_tray_icons(&mut self) {
        let icons = self
            .tray_proxy
            .as_ref()
            .map(|p| p.snapshot_visible_icons())
            .unwrap_or_default();

        // Build pinned tray icons list in the user's exact pinned order (up to 6 icons on Dock bar)
        let mut pinned = Vec::new();
        for key in &self.config.pinned_tray_keys {
            if let Some(it) = icons.iter().find(|it| &it.pin_key == key) {
                pinned.push(it.clone());
                if pinned.len() >= 6 {
                    break;
                }
            }
        }

        // Upload any new or dynamically updated tray icon bitmaps into Dock's D2D renderer
        for it in &pinned {
            if let Some(ref px) = it.pixels {
                let bkey = it.bitmap_key();
                let cur_ver = self.dock_tray_icon_versions.get(&bkey).copied().unwrap_or(0);
                if cur_ver != it.icon_version || self.renderer.get_icon(&bkey).is_none() {
                    self.renderer.set_icon(&bkey, px);
                    self.dock_tray_icon_versions.insert(bkey, it.icon_version);
                }
            }
        }

        let pinned_count_changed = pinned.len() != self.pinned_tray_icons.len();
        self.tray_icons = icons;
        self.pinned_tray_icons = pinned;

        // Clean up removed pinned tray icon GPU bitmaps
        let live_tray_keys: std::collections::HashSet<String> =
            self.pinned_tray_icons.iter().map(|t| t.bitmap_key()).collect();
        self.dock_tray_icon_versions
            .retain(|k, _| live_tray_keys.contains(k));
        self.renderer
            .retain_icons(|k| !k.starts_with("tray:") || live_tray_keys.contains(k));

        if let Some(ref mut flyout) = self.flyout {
            flyout.set_tray_snapshot(
                self.tray_icons.clone(),
                self.config.pinned_tray_keys.clone(),
            );
        }
        let tray_len = self.tray_icons.len();
        let pinned_trays = self.pinned_tray_icons.clone();
        self.for_each_top_bar_mut(|tb| tb.set_tray_state(tray_len, pinned_trays.clone()));
        self.sync_alerts_ui();
        if pinned_count_changed && self.shows_inline_status() {
            self.update_dock_window_geometry();
        }
        // Always refresh Dock when visible so macOS-style background-tray running dots stay live!
        if self.vis == DockVisibility::Shown {
            self.request_render();
        }
    }

    fn icon_size_dip(&self) -> f32 {
        self.config.dock_icon_size_dip.clamp(30.0, 50.0)
    }

    fn slot_width_dip(&self) -> f32 {
        self.icon_size_dip() + 10.0
    }

    fn pill_height_dip(&self) -> f32 {
        self.icon_size_dip() + 22.0
    }

    fn canvas_height_dip(&self) -> f32 {
        self.pill_height_dip() + 56.0
    }

    fn pill_radius_dip(&self) -> f32 {
        (self.pill_height_dip() * 0.35).clamp(18.0, 24.0)
    }

    fn ensure_finder_icon_loaded(&mut self) -> bool {
        if !self.config.show_dock_finder {
            return false;
        }
        if self.finder_icon_loaded && self.renderer.get_icon("sys:finder").is_some() {
            return false;
        }
        if let Some(cached) = self.icon_cache.get("sys:finder") {
            self.renderer.ensure_icon("sys:finder", cached);
        } else {
            let px = icon_loader::load_finder_icon();
            self.renderer.ensure_icon("sys:finder", &px);
            self.icon_cache.insert("sys:finder".to_string(), px);
        }
        let ok = self.renderer.get_icon("sys:finder").is_some();
        self.finder_icon_loaded = ok;
        ok
    }

    pub fn set_show_dock_finder(&mut self, show: bool) {
        self.config.show_dock_finder = show;
        if show {
            let _ = self.config.remove_explorer_pins();
            self.ensure_finder_icon_loaded();
        }
        self.config.save();
        self.refresh_running_apps();
        self.update_dock_window_geometry();
        if self.vis == DockVisibility::Shown {
            self.request_render();
        }
    }

    fn ensure_trash_icons_loaded(&mut self) -> bool {
        if !self.config.show_dock_trash {
            return false;
        }
        if self.trash_icons_loaded
            && self.renderer.get_icon("sys:trash_empty").is_some()
            && self.renderer.get_icon("sys:trash_full").is_some()
        {
            return false;
        }
        let mut uploaded = false;
        for (key, full) in [("sys:trash_empty", false), ("sys:trash_full", true)] {
            if self.renderer.get_icon(key).is_none() {
                if let Some(cached) = self.icon_cache.get(key) {
                    self.renderer.ensure_icon(key, cached);
                } else {
                    let px = icon_loader::load_recycle_bin_icon(full);
                    self.renderer.ensure_icon(key, &px);
                    self.icon_cache.insert(key.to_string(), px);
                }
                if self.renderer.get_icon(key).is_some() {
                    uploaded = true;
                }
            }
        }
        self.trash_icons_loaded = self.renderer.get_icon("sys:trash_empty").is_some()
            && self.renderer.get_icon("sys:trash_full").is_some();
        uploaded
    }

    fn refresh_trash_status(&mut self) {
        if !self.config.show_dock_trash {
            return;
        }
        let newly_loaded = self.ensure_trash_icons_loaded();
        if newly_loaded && self.vis == DockVisibility::Shown {
            self.request_render();
        }
        if self.trash_loading.swap(true, Ordering::AcqRel) {
            return;
        }
        let slot = Arc::clone(&self.pending_trash_status);
        let flag = Arc::clone(&self.trash_loading);
        let raw_hwnd = self.dock_hwnd.0 as isize;
        let _ = std::thread::Builder::new()
            .name("deskpad-trash-poll".to_string())
            .spawn(move || {
                let next = system_status::query_recycle_bin();
                if let Ok(mut g) = slot.lock() {
                    *g = Some(next);
                }
                flag.store(false, Ordering::Release);
                unsafe {
                    let h = HWND(raw_hwnd as *mut _);
                    if !h.is_invalid() {
                        let _ = PostMessageW(h, WM_TRASH_STATUS_READY, WPARAM(0), LPARAM(0));
                    }
                }
            });
    }

    fn consume_async_trash_status(&mut self) {
        let next = self
            .pending_trash_status
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        if let Some(next) = next {
            if next != self.trash_status {
                self.trash_status = next;
                if self.vis == DockVisibility::Shown {
                    self.request_render();
                }
            }
        }
    }

    pub fn set_show_dock_trash(&mut self, show: bool) {
        self.config.show_dock_trash = show;
        self.config.save();
        if show {
            self.refresh_trash_status();
        }
        self.update_dock_window_geometry();
        if self.vis == DockVisibility::Shown {
            self.request_render();
        }
    }

    fn left_pinned_len(&self) -> usize {
        compute_right_pinned_split(&self.config.pinned, self.config.show_launchpad_divider)
    }

    fn unpinned_count(&self) -> usize {
        self.apps.iter().filter(|a| !a.pinned).count()
    }

    /// Maps a visual index in `self.apps` to its exact index in `self.config.pinned` (if pinned).
    fn pinned_cfg_idx_of_app(&self, app_idx: usize) -> Option<usize> {
        if !self.apps.get(app_idx)?.pinned {
            return None;
        }
        Some(self.apps[..app_idx].iter().filter(|a| a.pinned).count())
    }

    /// Maps any visual insertion boundary `0..=self.apps.len()` to the exact `self.config.pinned` index.
    fn pinned_cfg_insert_idx_for_app_pos(&self, app_pos: usize) -> usize {
        self.apps[..app_pos.min(self.apps.len())]
            .iter()
            .filter(|a| a.pinned)
            .count()
    }

    fn is_unpinned_drag_in_left_zone(&self, drag: &DockDrag) -> bool {
        if drag.kind != DockDragKind::UnpinnedApp {
            return false;
        }
        let left_len = self.left_pinned_len();
        drag.slot_idx < left_len || (drag.slot_idx == left_len && drag.pin_at_tail)
    }

    fn is_unpinned_drag_in_right_zone(&self, drag: &DockDrag) -> bool {
        if drag.kind != DockDragKind::UnpinnedApp {
            return false;
        }
        let left_len = self.left_pinned_len();
        let unpinned_n = self.unpinned_count();
        drag.slot_idx >= left_len + unpinned_n
    }

    fn is_unpinned_drag_pinning(&self, drag: &DockDrag) -> bool {
        self.is_unpinned_drag_in_left_zone(drag) || self.is_unpinned_drag_in_right_zone(drag)
    }

    /// Maps a cursor X coordinate (in Dock DIPs) to the exact insertion index inside `self.config.pinned`,
    /// seamlessly supporting both Left Pinned Zone and Right Pinned Zone across the Temp Running Zone.
    fn pinned_insert_idx_for_x_dip(&self, x_dip: f32, layout: &DockLayoutRects) -> usize {
        let mut cfg_i = 0usize;
        for (idx, &r) in layout.apps.iter().enumerate() {
            if self.apps.get(idx).map(|a| a.pinned).unwrap_or(false) {
                if x_dip < (r.left + r.right) * 0.5 {
                    return cfg_i;
                }
                cfg_i += 1;
            }
        }
        cfg_i
    }

    /// Checks that DeskPad's `Shell_TrayWnd` proxy holds Z-rank #1 (~2µs). If Explorer stole Z-rank #1
    /// (e.g. after boot/notification/shell action), immediately re-pins Z-rank #1 and schedules a
    /// debounced `TaskbarCreated` recovery sweep so any background app (e.g. Codex) that registered
    /// during the brief Explorer takeover is automatically captured!
    fn guard_tray_zorder(&mut self) {
        let stolen = self
            .tray_proxy
            .as_ref()
            .map(|p| p.ensure_topmost_if_needed())
            .unwrap_or(false);
        if stolen
            && !self.is_flyout_open()
            && !self.is_context_menu_open()
            && !self.taskbar_guard.is_tray_peeking()
        {
            let cooldown_ok = self
                .last_tray_auto_recover
                .map(|t| t.elapsed() >= Duration::from_secs(5))
                .unwrap_or(true);
            let self_bcast = self
                .tray_proxy
                .as_ref()
                .map(|p| p.is_self_broadcast_active())
                .unwrap_or(false);
            if cooldown_ok && !self_bcast {
                self.last_tray_auto_recover = Some(Instant::now());
                unsafe {
                    let _ = SetTimer(self.dock_hwnd, DOCK_TRAY_RECOVER_TIMER, 250, None);
                }
            }
        }
    }

    /// Returns the visual index in `self.apps` right before which the auto-appearing macOS Transient
    /// Running Divider (`┆`) should be rendered (strictly between Left Pinned Zone and Temp Running
    /// Zone, and to the LEFT of the Right Pinned Zone's divider).
    fn running_divider_split_idx(&self) -> Option<usize> {
        if let Some(ref d) = self.drag {
            if d.active && d.kind == DockDragKind::PinnedSlot {
                // During a PinnedSlot cross-zone drag, keep `┆` gently anchored right before the
                // first unpinned running app (suppressed if preceded immediately by a manual divider).
                let first_unpinned = self.apps.iter().position(|a| !a.pinned)?;
                if first_unpinned > 0
                    && !self
                        .apps
                        .get(first_unpinned - 1)
                        .map(|a| a.is_separator)
                        .unwrap_or(false)
                {
                    return Some(first_unpinned);
                }
                return None;
            }
        }
        let left_len = self.left_pinned_len();
        let unpinned_n = self.unpinned_count();
        let last_left_is_sep = left_len > 0
            && self
                .config
                .pinned
                .get(left_len - 1)
                .map(|p| p.is_divider())
                .unwrap_or(false);
        let in_left = self
            .drag
            .as_ref()
            .map(|d| d.active && self.is_unpinned_drag_in_left_zone(d))
            .unwrap_or(false);
        let in_right = self
            .drag
            .as_ref()
            .map(|d| d.active && self.is_unpinned_drag_in_right_zone(d))
            .unwrap_or(false);
        compute_running_divider_split(left_len, unpinned_n, last_left_is_sep, in_left, in_right)
    }

    #[inline]
    fn slot_icon_size_dip(&self, slot_w: f32) -> f32 {
        self.icon_size_dip().min((slot_w - 3.0).max(8.0))
    }

    #[cfg(test)]
    fn effective_app_icon_size_dip(&self, layout: &DockLayoutRects) -> f32 {
        let min_slot_w = layout
            .apps
            .iter()
            .zip(self.apps.iter())
            .filter(|(_, a)| !a.is_separator)
            .map(|(r, _)| r.right - r.left)
            .fold(self.slot_width_dip(), f32::min);
        self.slot_icon_size_dip(min_slot_w)
    }

    fn desired_pill_width_dip(&self) -> f32 {
        let pad_x = 12.0;
        let slot_w = self.slot_width_dip();
        let launchpad_w = slot_w;
        let div_w = CUSTOM_SEP_SLOT_W_DIP;
        let apps_w: f32 = self
            .apps
            .iter()
            .map(|a| if a.is_separator { CUSTOM_SEP_SLOT_W_DIP } else { slot_w })
            .sum();
        let lp_div_w = if self.config.show_launchpad_divider && !self.apps.is_empty() {
            div_w
        } else {
            0.0
        };
        // Keep pill width stable during an active drag so the capsule never shifts under the cursor
        let left_len = self.left_pinned_len();
        let last_left_is_sep = left_len > 0
            && self
                .config
                .pinned
                .get(left_len - 1)
                .map(|p| p.is_divider())
                .unwrap_or(false);
        let base_has_run_div = compute_running_divider_split(
            left_len,
            self.unpinned_count(),
            last_left_is_sep,
            false,
            false,
        )
        .is_some();
        let run_div_w = if base_has_run_div { div_w } else { 0.0 };
        let has_right_util = self.config.show_dock_finder || self.config.show_dock_trash;
        let right_util_w = (if has_right_util && self.config.show_trash_divider {
            div_w
        } else {
            0.0
        }) + (if self.config.show_dock_finder {
            slot_w
        } else {
            0.0
        }) + (if self.config.show_dock_trash {
            slot_w
        } else {
            0.0
        });
        let status_w = if self.shows_inline_status() {
            let tray_w = 26.0;
            let pinned_tray_w = self.pinned_tray_icons.len() as f32 * 28.0;
            let vol_w = 30.0;
            let bat_w = if self.status.has_battery { 30.0 } else { 0.0 };
            let clock_w = 54.0;
            let desktop_w = 32.0;
            13.0 + tray_w + pinned_tray_w + vol_w + bat_w + clock_w + desktop_w
        } else {
            0.0
        };
        let total =
            pad_x * 2.0 + launchpad_w + lp_div_w + apps_w + run_div_w + right_util_w + status_w;
        let mon_w_dip = (self.mon_rect.right - self.mon_rect.left) as f32 * 96.0 / self.dpi;
        let min_w = if self.shows_inline_status() { 240.0 } else { 88.0 };
        total.clamp(min_w, (mon_w_dip - 48.0).max(min_w))
    }

    fn update_dock_window_geometry(&mut self) {
        let scale = self.dpi / 96.0;
        let pill_w_dip = self.desired_pill_width_dip();
        let canvas_w_dip = pill_w_dip + 48.0; // breathing room for soft ambient shadow & hover tooltips
        let w_px = (canvas_w_dip * scale).round() as i32;
        let h_px = (self.canvas_height_dip() * scale).round() as i32;
        let left_px =
            self.mon_rect.left + ((self.mon_rect.right - self.mon_rect.left) - w_px) / 2;
        let top_px = self.mon_rect.bottom - h_px;

        let changed = w_px as u32 != self.renderer.width_px
            || h_px as u32 != self.renderer.height_px
            || left_px != self.win_left_px
            || top_px != self.win_top_px;
        if !changed {
            return;
        }
        self.win_left_px = left_px;
        self.win_top_px = top_px;
        let _ = self.renderer.resize(w_px as u32, h_px as u32, self.dpi);
        unsafe {
            let _ = SetWindowPos(
                self.dock_hwnd,
                HWND_TOPMOST,
                left_px,
                top_px,
                w_px,
                h_px,
                SWP_NOACTIVATE,
            );
        }
        if self.vis == DockVisibility::Shown || self.vis == DockVisibility::Hiding {
            let defer_dupl =
                self.config.auto_hide && !self.docked_on_desktop && self.slide.pos < 0.98;
            self.renderer
                .begin_capture_session(left_px, top_px, defer_dupl);
            self.render_frame();
        }
    }

    fn compute_layout(&self, slide_offset_y: f32) -> DockLayoutRects {
        let cw = self.renderer.width_dip();
        let ch = self.renderer.height_dip();
        let pill_w = self.desired_pill_width_dip();
        let pill_h = self.pill_height_dip();
        let base_slot_w = self.slot_width_dip();
        let pill_left = (cw - pill_w) * 0.5;
        let pill_bottom = ch - PILL_BOTTOM_MARGIN_DIP + slide_offset_y;
        let pill_top = pill_bottom - pill_h;
        let pill = rect(pill_left, pill_top, pill_left + pill_w, pill_bottom);

        let mut x = pill_left + 12.0;
        let launchpad = rect(x, pill_top + 4.0, x + base_slot_w, pill_bottom - 4.0);
        x += base_slot_w;

        let launchpad_divider = if self.config.show_launchpad_divider && !self.apps.is_empty() {
            let r = rect(x, pill_top + 4.0, x + CUSTOM_SEP_SLOT_W_DIP, pill_bottom - 4.0);
            x += CUSTOM_SEP_SLOT_W_DIP;
            Some(r)
        } else {
            None
        };

        let mut apps = Vec::with_capacity(self.apps.len());
        let has_right_util = self.config.show_dock_finder || self.config.show_dock_trash;
        let trash_div_w = if has_right_util && self.config.show_trash_divider {
            CUSTOM_SEP_SLOT_W_DIP
        } else {
            0.0
        };
        let right_util_zone_w = trash_div_w
            + (if self.config.show_dock_finder {
                base_slot_w
            } else {
                0.0
            })
            + (if self.config.show_dock_trash {
                base_slot_w
            } else {
                0.0
            });
        let right_zone_w = right_util_zone_w
            + if self.shows_inline_status() {
                let pinned_tray_w = self.pinned_tray_icons.len() as f32 * 28.0;
                26.0
                    + pinned_tray_w
                    + 30.0
                    + (if self.status.has_battery { 30.0 } else { 0.0 })
                    + 54.0
                    + 32.0
                    + 13.0
                    + 12.0
            } else {
                12.0
            };
        let sep_count = self.apps.iter().filter(|a| a.is_separator).count();
        let real_app_count = self.apps.len().saturating_sub(sep_count);
        let sep_total_w = sep_count as f32 * CUSTOM_SEP_SLOT_W_DIP;
        let div1_used = if launchpad_divider.is_some() {
            CUSTOM_SEP_SLOT_W_DIP
        } else {
            0.0
        };
        let run_split_idx = self.running_divider_split_idx();
        let run_div_used = if run_split_idx.is_some() {
            CUSTOM_SEP_SLOT_W_DIP
        } else {
            0.0
        };
        let max_apps_w = (pill_w
            - 12.0
            - base_slot_w
            - div1_used
            - run_div_used
            - right_zone_w
            - sep_total_w)
            .max(0.0);
        let slot_w = if real_app_count == 0 {
            base_slot_w
        } else {
            // QA-11: Never force a minimum slot width larger than `max_apps_w / real_app_count`,
            // so Finder, Trash, and inline status ALWAYS stay strictly inside `pill.right <= canvas_w`!
            (max_apps_w / real_app_count as f32)
                .min(base_slot_w)
                .max(0.0)
        };

        let mut running_divider = None;
        for (idx, app) in self.apps.iter().enumerate() {
            if run_split_idx == Some(idx) {
                running_divider = Some(rect(
                    x,
                    pill_top + 4.0,
                    x + CUSTOM_SEP_SLOT_W_DIP,
                    pill_bottom - 4.0,
                ));
                x += CUSTOM_SEP_SLOT_W_DIP;
            }
            let w = if app.is_separator {
                CUSTOM_SEP_SLOT_W_DIP
            } else {
                slot_w
            };
            apps.push(rect(x, pill_top + 4.0, x + w, pill_bottom - 4.0));
            x += w;
        }

        let trash_divider = if has_right_util && self.config.show_trash_divider {
            let r = rect(x, pill_top + 4.0, x + CUSTOM_SEP_SLOT_W_DIP, pill_bottom - 4.0);
            x += CUSTOM_SEP_SLOT_W_DIP;
            Some(r)
        } else {
            None
        };
        let finder = if self.config.show_dock_finder {
            let r = rect(x, pill_top + 4.0, x + base_slot_w, pill_bottom - 4.0);
            x += base_slot_w;
            Some(r)
        } else {
            None
        };
        let trash = if self.config.show_dock_trash {
            let r = rect(x, pill_top + 4.0, x + base_slot_w, pill_bottom - 4.0);
            x += base_slot_w;
            Some(r)
        } else {
            None
        };

        let divider2_x = x + 6.5;
        x += 13.0;

        let cy = (pill_top + pill_bottom) * 0.5;
        let tray_btn = rect(x, cy - 17.0, x + 26.0, cy + 17.0);
        x += 26.0;
        let mut pinned_tray_btns = Vec::with_capacity(self.pinned_tray_icons.len());
        for _ in &self.pinned_tray_icons {
            pinned_tray_btns.push(rect(x, cy - 17.0, x + 28.0, cy + 17.0));
            x += 28.0;
        }
        let vol_btn = rect(x, cy - 17.0, x + 30.0, cy + 17.0);
        x += 30.0;
        let bat_btn = if self.status.has_battery {
            let r = rect(x, cy - 17.0, x + 30.0, cy + 17.0);
            x += 30.0;
            Some(r)
        } else {
            None
        };
        let clock_btn = rect(x, cy - 17.0, x + 54.0, cy + 17.0);
        x += 60.0;
        let desktop_btn = rect(x, cy - 17.0, x + 26.0, cy + 17.0);

        DockLayoutRects {
            pill,
            launchpad,
            launchpad_divider,
            apps,
            running_divider,
            trash_divider,
            finder,
            trash,
            divider2_x,
            tray_btn,
            pinned_tray_btns,
            vol_btn,
            bat_btn,
            clock_btn,
            desktop_btn,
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

    fn sync_cursor_sweep_from_point(&mut self, pt: POINT) -> bool {
        let scale = (self.dpi / 96.0).max(0.5);
        let cx = (pt.x - self.win_left_px) as f32 / scale;
        let cy = (pt.y - self.win_top_px) as f32 / scale;
        let layout = self.compute_layout(0.0);
        let (_, target) = dock_cursor_proximity((cx, cy), layout.pill, self.pill_radius_dip());

        let prev_pos = self.mouse_dip;
        let moved = (cx - prev_pos.0).hypot(cy - prev_pos.1) > 0.75;
        if target > 0.0025 {
            if self.mouse_glow <= 0.003 {
                // Waking from zero: place the light right at the cursor so it blooms in place
                self.mouse_glow_pos = (cx, cy);
            }
            self.mouse_dip = (cx, cy);
            self.mouse_glow_target = target;
            if moved {
                self.mouse_sweep_active_until = Some(Instant::now() + Duration::from_millis(180));
            }
            moved
                || (self.mouse_glow_target - self.mouse_glow).abs() > 0.003
                || (self.mouse_dip.0 - self.mouse_glow_pos.0)
                    .hypot(self.mouse_dip.1 - self.mouse_glow_pos.1)
                    > 0.5
        } else {
            // Keep `mouse_glow_pos` in place so fade-out dissolves smoothly without jumping!
            self.mouse_glow_target = 0.0;
            self.mouse_glow > 0.0025
        }
    }

    fn render_frame(&mut self) {
        if self.vis == DockVisibility::Hidden || self.vis == DockVisibility::Arming {
            return;
        }
        self.needs_render = false;
        self.last_render = Instant::now();
        // Belt-and-suspenders: guarantee built-in Finder & Trash GPU bitmaps exist BEFORE BeginDraw
        if self.config.show_dock_finder {
            self.ensure_finder_icon_loaded();
        }
        if self.config.show_dock_trash {
            self.ensure_trash_icons_loaded();
        }
        // Always draw resting Dock at slide_y=0, alpha=1; hardware DComp handles slide-in/out!
        let alpha = 1.0f32;
        let layout = self.compute_layout(0.0);

        // Pass 1: Real-time HLSL Liquid Glass Refraction + Dispersion + Specular capsule
        self.renderer.begin_liquid_glass_frame_with_glow(
            layout.pill,
            self.pill_radius_dip(),
            alpha,
            self.mouse_glow_pos,
            self.mouse_glow,
        );

        // Pass 2: Direct2D foreground icons, indicators & minimalist status zone
        // 1. Leftmost DeskPad Launchpad icon
        self.draw_dock_icon(
            "sys:launchpad",
            layout.launchpad,
            self.launchpad_hover.pos.clamp(0.0, 1.15),
            0.0,
            false,
            false,
            false,
            false,
            alpha,
            1.0,
        );

        // 1.5 Built-in divider after Launchpad (hoverable, right-click removable, draggable into apps or upward to delete!)
        let mut cue_badge: Option<(f32, f32, &'static str, bool)> = None; // (cx, y, label, is_danger)
        if let Some(lp_div) = layout.launchpad_divider {
            let mut draw_r = lp_div;
            let mut div_alpha = alpha;
            if let Some(ref drag) = self.drag {
                if drag.active && drag.kind == (DockDragKind::BuiltinDivider { is_launchpad: true }) {
                    let dx = drag.cur_x - drag.start_x;
                    draw_r.left += dx;
                    draw_r.right += dx;
                    if drag.detaching {
                        let lift = (drag.start_y - drag.cur_y).clamp(24.0, 48.0);
                        draw_r.top -= lift * 0.62;
                        draw_r.bottom -= lift * 0.62;
                        div_alpha = alpha * 0.56;
                        cue_badge = Some((
                            (draw_r.left + draw_r.right) * 0.5,
                            (draw_r.top - 6.0).max(16.0),
                            "松手删除竖条",
                            true,
                        ));
                    }
                }
            }
            self.draw_custom_divider(
                draw_r,
                layout.pill,
                self.launchpad_div_hover.pos.clamp(0.0, 1.15),
                div_alpha,
            );
        }

        // 2. Pinned & Running Apps + Custom Category Dividers (all draggable, including unpinned running apps!)
        for (idx, (app, &slot)) in self.apps.iter().zip(layout.apps.iter()).enumerate() {
            let mut draw_slot = slot;
            let mut icon_alpha = alpha;
            let mut icon_scale = 1.0f32;
            if let Some(ref drag) = self.drag {
                if drag.active
                    && matches!(drag.kind, DockDragKind::PinnedSlot | DockDragKind::UnpinnedApp)
                    && drag.slot_idx == idx
                {
                    let dx = drag.cur_x - drag.start_x;
                    draw_slot.left += dx;
                    draw_slot.right += dx;
                    if drag.kind == DockDragKind::PinnedSlot && drag.detaching {
                        let lift = (drag.start_y - drag.cur_y).clamp(24.0, 48.0);
                        draw_slot.top -= lift * 0.62;
                        draw_slot.bottom -= lift * 0.62;
                        icon_alpha = alpha * 0.56;
                        icon_scale = 0.84;
                        cue_badge = Some((
                            (draw_slot.left + draw_slot.right) * 0.5,
                            (draw_slot.top - 6.0).max(16.0),
                            if app.is_separator { "松手删除竖条" } else { "松手取消固定" },
                            true,
                        ));
                    } else if drag.kind == DockDragKind::UnpinnedApp
                        && self.is_unpinned_drag_pinning(drag)
                    {
                        cue_badge = Some((
                            (draw_slot.left + draw_slot.right) * 0.5,
                            (draw_slot.top - 6.0).max(16.0),
                            "松手固定到此位置",
                            false,
                        ));
                    }
                }
            }
            if app.is_separator {
                self.draw_custom_divider(
                    draw_slot,
                    layout.pill,
                    app.hover.pos.clamp(0.0, 1.15),
                    icon_alpha,
                );
            } else {
                let is_running =
                    !app.windows.is_empty() || self.find_matching_tray_icon(app).is_some();
                self.draw_dock_icon(
                    &app.key,
                    draw_slot,
                    app.hover.pos.clamp(0.0, 1.15),
                    app.bounce_t,
                    app.bounce_launch,
                    is_running,
                    app.is_foreground,
                    self.app_has_unread_alert(app),
                    icon_alpha,
                    icon_scale,
                );
            }
        }

        // 2.2 Auto-appearing macOS Transient Running Apps Divider (separates pinned groups from temp running apps!)
        if let Some(rd) = layout.running_divider {
            self.draw_running_divider(
                rd,
                layout.pill,
                self.running_div_hover.pos.clamp(0.0, 1.15),
                alpha,
            );
        }

        // 2.5 Rightmost macOS Recycle Bin (Trash) + optional interactive built-in divider
        if let Some(td) = layout.trash_divider {
            let mut draw_r = td;
            let mut div_alpha = alpha;
            if let Some(ref drag) = self.drag {
                if drag.active && drag.kind == (DockDragKind::BuiltinDivider { is_launchpad: false }) {
                    let dx = drag.cur_x - drag.start_x;
                    draw_r.left += dx;
                    draw_r.right += dx;
                    if drag.detaching {
                        let lift = (drag.start_y - drag.cur_y).clamp(24.0, 48.0);
                        draw_r.top -= lift * 0.62;
                        draw_r.bottom -= lift * 0.62;
                        div_alpha = alpha * 0.56;
                        cue_badge = Some((
                            (draw_r.left + draw_r.right) * 0.5,
                            (draw_r.top - 6.0).max(16.0),
                            "松手删除竖条",
                            true,
                        ));
                    }
                }
            }
            self.draw_custom_divider(
                draw_r,
                layout.pill,
                self.trash_div_hover.pos.clamp(0.0, 1.15),
                div_alpha,
            );
        }
        if let Some(fr) = layout.finder {
            self.draw_dock_icon(
                "sys:finder",
                fr,
                self.finder_hover.pos.clamp(0.0, 1.15),
                self.finder_bounce_t,
                self.finder_bounce_launch,
                !self.finder_windows.is_empty(),
                self.finder_is_foreground,
                false,
                alpha,
                1.0,
            );
        }
        if let Some(tr) = layout.trash {
            let trash_key = if self.trash_status.is_empty() {
                "sys:trash_empty"
            } else {
                "sys:trash_full"
            };
            self.draw_dock_icon(
                trash_key,
                tr,
                self.trash_hover.pos.clamp(0.0, 1.15),
                self.trash_bounce_t,
                false,
                false,
                false,
                false,
                alpha,
                1.0,
            );
        }

        // 3. Inline System Status Zone (ONLY rendered when Top Menu Bar is disabled; otherwise Dock is a pure macOS App Dock!)
        if self.shows_inline_status() {
            self.draw_divider(layout.divider2_x, layout.pill, alpha);
            self.draw_tray_button(layout.tray_btn, self.hover == Some(HitZone::TrayPeek), alpha);
            for (i, (item, &btn_r)) in self
                .pinned_tray_icons
                .iter()
                .zip(layout.pinned_tray_btns.iter())
                .enumerate()
            {
                self.draw_pinned_tray_button(
                    item,
                    btn_r,
                    self.hover == Some(HitZone::PinnedTray(i)),
                    alpha,
                );
            }
            self.draw_volume_button(layout.vol_btn, self.hover == Some(HitZone::Volume), alpha);
            if let Some(bat_r) = layout.bat_btn {
                self.draw_battery_button(bat_r, self.hover == Some(HitZone::Battery), alpha);
            }
            self.draw_clock_button(layout.clock_btn, self.hover == Some(HitZone::Clock), alpha);
            self.draw_show_desktop_button(
                layout.desktop_btn,
                self.hover == Some(HitZone::ShowDesktop),
                alpha,
            );
        }

        // 3.5 Drag cue badge ("松手取消固定" / "松手删除竖条" / "松手固定到此位置")
        if let Some((bx, by, badge_txt, is_danger)) = cue_badge {
            let bw = if is_danger { 104.0 } else { 118.0 };
            let bh = 23.0;
            let cw = self.renderer.width_dip();
            let left = (bx - bw * 0.5).clamp(6.0, (cw - bw - 6.0).max(6.0));
            let top = (by - bh).max(3.0);
            let br = rect(left, top, left + bw, top + bh);
            let (bg, rim) = if is_danger {
                (
                    rgba(0.86, 0.20, 0.24, 0.88 * alpha),
                    rgba(1.0, 0.64, 0.66, 0.62 * alpha),
                )
            } else {
                (
                    rgba(0.14, 0.48, 0.92, 0.90 * alpha),
                    rgba(0.62, 0.84, 1.0, 0.68 * alpha),
                )
            };
            self.renderer.fill_rr(br, 11.5, bg);
            self.renderer.stroke_rr(br, 11.5, 1.0, rim);
            self.renderer.draw_text(
                badge_txt,
                &self.renderer.fmt_small_center,
                br,
                rgba(1.0, 1.0, 1.0, 0.98 * alpha),
            );
        }

        // 4. Floating glass tooltip pill above hovered item (when preview, menu, drag & flyout aren't open)
        if !self.preview.visible
            && !self.is_context_menu_open()
            && !self.is_flyout_open()
            && self.drag.is_none()
        {
            if let Some(zone) = self.hover {
                let (cx, text) = match zone {
                    HitZone::Launchpad => (
                        (layout.launchpad.left + layout.launchpad.right) * 0.5,
                        "DeskPad 启动台".to_string(),
                    ),
                    HitZone::LaunchpadDivider => {
                        if let Some(r) = layout.launchpad_divider {
                            ((r.left + r.right) * 0.5, "分隔竖条（拖动调整 · 右键删除）".to_string())
                        } else {
                            (0.0, String::new())
                        }
                    }
                    HitZone::RunningDivider => {
                        if let Some(r) = layout.running_divider {
                            (
                                (r.left + r.right) * 0.5,
                                "临时运行区 · 拖入左右固定区可固定".to_string(),
                            )
                        } else {
                            (0.0, String::new())
                        }
                    }
                    HitZone::TrashDivider => {
                        if let Some(r) = layout.trash_divider {
                            ((r.left + r.right) * 0.5, "分隔竖条（拖动调整 · 右键删除）".to_string())
                        } else {
                            (0.0, String::new())
                        }
                    }
                    HitZone::App(i) => {
                        if let (Some(app), Some(&r)) = (self.apps.get(i), layout.apps.get(i)) {
                            let label = if app.is_separator {
                                "分类竖条（拖动调整 · 右键删除）".to_string()
                            } else {
                                app.name.clone()
                            };
                            ((r.left + r.right) * 0.5, label)
                        } else {
                            (0.0, String::new())
                        }
                    }
                    HitZone::Finder => {
                        if let Some(fr) = layout.finder {
                            let label = if self.finder_windows.is_empty() {
                                "访达 · 文件资源管理器".to_string()
                            } else {
                                format!(
                                    "访达 · 文件资源管理器（{} 个窗口）",
                                    self.finder_windows.len()
                                )
                            };
                            ((fr.left + fr.right) * 0.5, label)
                        } else {
                            (0.0, String::new())
                        }
                    }
                    HitZone::Trash => {
                        if let Some(tr) = layout.trash {
                            let label = if self.trash_status.is_empty() {
                                "废纸篓（空）".to_string()
                            } else {
                                format!(
                                    "废纸篓（{} 项 · {}）",
                                    self.trash_status.item_count,
                                    system_status::format_bytes_human(self.trash_status.total_bytes)
                                )
                            };
                            ((tr.left + tr.right) * 0.5, label)
                        } else {
                            (0.0, String::new())
                        }
                    }
                    HitZone::TrayPeek => (
                        (layout.tray_btn.left + layout.tray_btn.right) * 0.5,
                        if self.tray_icons.is_empty() {
                            "系统托盘（点击展开）".to_string()
                        } else {
                            format!("系统托盘（{} 个后台图标）", self.tray_icons.len())
                        },
                    ),
                    HitZone::PinnedTray(i) => {
                        if let (Some(it), Some(&r)) = (
                            self.pinned_tray_icons.get(i),
                            layout.pinned_tray_btns.get(i),
                        ) {
                            ((r.left + r.right) * 0.5, it.display_label())
                        } else {
                            (0.0, String::new())
                        }
                    }
                    HitZone::Volume => (
                        (layout.vol_btn.left + layout.vol_btn.right) * 0.5,
                        if self.status.muted {
                            "已静音（点击展开 / 滚轮调节）".to_string()
                        } else {
                            format!("音量 {}%（点击展开 / 滚轮调节）", self.status.volume_percent)
                        },
                    ),
                    HitZone::Battery => {
                        let cx = layout
                            .bat_btn
                            .map(|r| (r.left + r.right) * 0.5)
                            .unwrap_or(0.0);
                        let chg = if self.status.charging { " 充电中" } else { "" };
                        (cx, format!("电量 {}%{}（点击展开）", self.status.battery_percent, chg))
                    }
                    HitZone::Clock => (
                        (layout.clock_btn.left + layout.clock_btn.right) * 0.5,
                        format!("{}（点击看日历）", self.status.date_str),
                    ),
                    HitZone::ShowDesktop => (
                        (layout.desktop_btn.left + layout.desktop_btn.right) * 0.5,
                        "显示桌面".to_string(),
                    ),
                };
                if !text.is_empty() {
                    self.draw_tooltip_pill(cx, layout.pill.top - 8.0, &text, alpha);
                }
            }
        }

        // Auto-recover from GPU device reset / D2DERR_RECREATE_TARGET (e.g. sleep/wake, 3D game exit, GPU switch)
        if self.renderer.end_frame() {
            unsafe {
                let _ = SetWindowDisplayAffinity(self.dock_hwnd, WDA_NONE);
                let _ = SetWindowDisplayAffinity(self.dock_hwnd, WDA_EXCLUDEFROMCAPTURE);
            }
            for (k, px) in &self.icon_cache {
                self.renderer.ensure_icon(k, px);
            }
            for it in &self.pinned_tray_icons {
                if let Some(ref px) = it.pixels {
                    self.renderer.set_icon(&it.bitmap_key(), px);
                }
            }
            self.renderer
                .begin_capture_session(self.win_left_px, self.win_top_px, false);
            self.needs_render = true;
            self.start_anim_timer();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_dock_icon(
        &self,
        key: &str,
        slot: D2D_RECT_F,
        hover_t: f32,
        bounce_t: f32,
        bounce_launch: bool,
        is_running: bool,
        is_foreground: bool,
        has_alert: bool,
        alpha: f32,
        scale_mul: f32,
    ) {
        let cx = (slot.left + slot.right) * 0.5;
        let cy = (slot.top + slot.bottom) * 0.5 - 1.5;
        let slot_w = (slot.right - slot.left).max(8.0);
        // Scale icon cleanly to fit compressed slots when Dock is crowded so adjacent icons NEVER overlap!
        let base_s = self.slot_icon_size_dip(slot_w);

        // Subtle glass highlight halo on hover ("轻微上浮高亮" — no neighbor magnification)
        if hover_t > 0.01 && scale_mul >= 0.99 {
            let halo_half = base_s * 0.58;
            let hr = rect(cx - halo_half, cy - halo_half, cx + halo_half, cy + halo_half);
            self.renderer
                .fill_rr(hr, 11.0, rgba(1.0, 1.0, 1.0, 0.16 * hover_t * alpha));
            self.renderer
                .stroke_rr(hr, 11.0, 1.0, rgba(1.0, 1.0, 1.0, 0.26 * hover_t * alpha));
        }

        let bounce_y = if bounce_t > 0.0 {
            if bounce_launch {
                // Authentic macOS 2-hop damped launch bounce (~0.85s)
                let p = 1.0 - bounce_t;
                -((p * 2.0 * std::f32::consts::PI).sin().abs()) * (-1.45 * p).exp() * 14.0
            } else {
                // Crisp single-hop feedback on drop / click / new message alert
                -(bounce_t * std::f32::consts::PI).sin().powi(2) * 8.5 * bounce_t.sqrt()
            }
        } else {
            0.0
        };
        let lift_y = -4.2 * hover_t + bounce_y;
        let s = base_s * (1.0 + 0.08 * hover_t) * scale_mul;
        let icon_r = rect(cx - s * 0.5, cy - s * 0.5 + lift_y, cx + s * 0.5, cy + s * 0.5 + lift_y);

        if let Some(bmp) = self.renderer.get_icon(key) {
            self.renderer.draw_bitmap(bmp, icon_r, alpha);
        }

        // Authentic macOS unread message red badge dot on top-right corner of the Dock app icon
        if has_alert {
            let bx = icon_r.right - s * 0.08;
            let by = icon_r.top + s * 0.08;
            let br = (s * 0.145).clamp(4.4, 6.2);
            self.renderer
                .fill_circle(bx, by + 0.9, br + 0.9, rgba(0.0, 0.0, 0.0, 0.36 * alpha));
            self.renderer
                .fill_circle(bx, by, br + 0.85, rgba(1.0, 1.0, 1.0, 0.86 * alpha));
            self.renderer
                .fill_circle(bx, by, br, rgba(1.0, 0.24, 0.23, 0.98 * alpha));
        }

        // Sleek macOS/Win11 active indicator dot/pill beneath running apps
        if is_running {
            let dot_y = slot.bottom - 1.0;
            if is_foreground {
                self.renderer.fill_rr(
                    rect(cx - 7.0, dot_y - 1.5, cx + 7.0, dot_y + 1.5),
                    1.5,
                    rgba(1.0, 1.0, 1.0, 0.96 * alpha),
                );
            } else {
                self.renderer
                    .fill_circle(cx, dot_y, 2.0, rgba(1.0, 1.0, 1.0, 0.68 * alpha));
            }
        }
    }

    fn draw_divider(&self, x: f32, pill: D2D_RECT_F, alpha: f32) {
        self.renderer.draw_line(
            x,
            pill.top + 14.0,
            x,
            pill.bottom - 14.0,
            1.0,
            rgba(1.0, 1.0, 1.0, 0.24 * alpha),
        );
    }

    fn draw_custom_divider(&self, slot: D2D_RECT_F, pill: D2D_RECT_F, hover_t: f32, alpha: f32) {
        let cx = (slot.left + slot.right) * 0.5;
        let top = (slot.top + 10.0).min(pill.top + 14.0);
        let bot = (slot.bottom - 10.0).max(top + 12.0);
        if hover_t > 0.01 {
            let hr = rect(cx - 5.5, top - 3.0, cx + 5.5, bot + 3.0);
            self.renderer
                .fill_rr(hr, 5.5, rgba(1.0, 1.0, 1.0, 0.14 * hover_t * alpha));
            self.renderer
                .stroke_rr(hr, 5.5, 0.9, rgba(1.0, 1.0, 1.0, 0.24 * hover_t * alpha));
        }
        let line_w = 1.2 + 0.6 * hover_t;
        let line_a = (0.30 + 0.55 * hover_t).min(0.92) * alpha;
        self.renderer
            .draw_line(cx, top, cx, bot, line_w, rgba(1.0, 1.0, 1.0, line_a));
    }

    /// Subtle auto-appearing divider between permanent pinned groups and transient unpinned running apps:
    /// a refined glass hairline paired with a tiny centered indicator dot at the baseline.
    fn draw_running_divider(&self, slot: D2D_RECT_F, pill: D2D_RECT_F, hover_t: f32, alpha: f32) {
        let cx = (slot.left + slot.right) * 0.5;
        let top = (slot.top + 10.0).min(pill.top + 14.0);
        let bot = (slot.bottom - 13.0).max(top + 10.0);
        if hover_t > 0.01 {
            let hr = rect(cx - 5.5, top - 3.0, cx + 5.5, slot.bottom - 5.0);
            self.renderer
                .fill_rr(hr, 5.5, rgba(1.0, 1.0, 1.0, 0.12 * hover_t * alpha));
        }
        let line_a = (0.24 + 0.36 * hover_t).min(0.75) * alpha;
        self.renderer
            .draw_line(cx, top, cx, bot, 1.1, rgba(1.0, 1.0, 1.0, line_a));
        // Subtle baseline micro-dot hinting "transient running apps to the right"
        let dot_y = (slot.bottom - 5.5).max(bot + 3.5);
        self.renderer.fill_circle(
            cx,
            dot_y,
            1.45,
            rgba(0.62, 0.84, 1.0, (0.52 + 0.38 * hover_t) * alpha),
        );
    }

    fn draw_tray_button(&self, r: D2D_RECT_F, hovered: bool, alpha: f32) {
        if hovered {
            self.renderer.fill_rr(r, 9.0, rgba(1.0, 1.0, 1.0, 0.16 * alpha));
        }
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let col = rgba(1.0, 1.0, 1.0, (if hovered { 0.98 } else { 0.78 }) * alpha);
        self.renderer.draw_line(cx - 4.5, cy + 2.0, cx, cy - 2.5, 1.6, col);
        self.renderer.draw_line(cx, cy - 2.5, cx + 4.5, cy + 2.0, 1.6, col);
    }

    fn draw_pinned_tray_button(
        &self,
        item: &TrayIconItem,
        r: D2D_RECT_F,
        hovered: bool,
        alpha: f32,
    ) {
        if hovered {
            self.renderer
                .fill_rr(r, 9.0, rgba(1.0, 1.0, 1.0, 0.16 * alpha));
        }
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5 + (if hovered { -1.2 } else { 0.0 });
        let icon_r = rect(cx - 9.5, cy - 9.5, cx + 9.5, cy + 9.5);
        let icon_alpha = if item.blink_dimmed { alpha * 0.18 } else { alpha };
        if let Some(bmp) = self.renderer.get_icon(&item.bitmap_key()) {
            self.renderer.draw_bitmap(bmp, icon_r, icon_alpha);
        }
        if self
            .message_alerts
            .iter()
            .any(|a| alert_matches_tray_item(a, item))
        {
            let dx = icon_r.right - 1.5;
            let dy = icon_r.top + 1.5;
            self.renderer
                .fill_circle(dx, dy, 3.8, rgba(1.0, 0.30, 0.28, 0.30 * alpha));
            self.renderer
                .fill_circle(dx, dy, 2.4, rgba(1.0, 0.26, 0.24, 0.98 * alpha));
        }
    }

    fn draw_volume_button(&self, r: D2D_RECT_F, hovered: bool, alpha: f32) {
        if hovered {
            self.renderer.fill_rr(r, 9.0, rgba(1.0, 1.0, 1.0, 0.16 * alpha));
        }
        let cx = (r.left + r.right) * 0.5 - 2.0;
        let cy = (r.top + r.bottom) * 0.5;
        let col = rgba(1.0, 1.0, 1.0, (if hovered { 0.98 } else { 0.84 }) * alpha);
        // Speaker body
        self.renderer
            .fill_rr(rect(cx - 6.0, cy - 3.0, cx - 2.0, cy + 3.0), 1.0, col);
        self.renderer.draw_line(cx - 2.0, cy - 3.0, cx + 2.0, cy - 6.0, 1.6, col);
        self.renderer.draw_line(cx + 2.0, cy - 6.0, cx + 2.0, cy + 6.0, 1.6, col);
        self.renderer.draw_line(cx + 2.0, cy + 6.0, cx - 2.0, cy + 3.0, 1.6, col);

        if self.status.muted || self.status.volume_percent == 0 {
            let red = rgba(1.0, 0.52, 0.52, 0.94 * alpha);
            self.renderer.draw_line(cx + 4.5, cy - 3.0, cx + 9.5, cy + 3.0, 1.6, red);
            self.renderer.draw_line(cx + 9.5, cy - 3.0, cx + 4.5, cy + 3.0, 1.6, red);
        } else {
            self.renderer.draw_line(cx + 5.0, cy - 2.5, cx + 5.0, cy + 2.5, 1.5, col);
            if self.status.volume_percent > 45 {
                self.renderer.draw_line(cx + 8.0, cy - 4.5, cx + 8.0, cy + 4.5, 1.5, col);
            }
        }
    }

    fn draw_battery_button(&self, r: D2D_RECT_F, hovered: bool, alpha: f32) {
        if hovered {
            self.renderer.fill_rr(r, 9.0, rgba(1.0, 1.0, 1.0, 0.16 * alpha));
        }
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let col = rgba(1.0, 1.0, 1.0, (if hovered { 0.98 } else { 0.84 }) * alpha);
        let body = rect(cx - 9.0, cy - 5.0, cx + 7.0, cy + 5.0);
        self.renderer.stroke_rr(body, 2.2, 1.3, col);
        self.renderer
            .fill_rr(rect(cx + 7.5, cy - 2.0, cx + 9.5, cy + 2.0), 0.8, col);
        let fill_w = (12.0 * (self.status.battery_percent as f32 / 100.0)).max(1.5);
        let fill_col = if self.status.charging {
            rgba(0.42, 0.94, 0.58, 0.95 * alpha)
        } else if self.status.battery_percent <= 20 {
            rgba(1.0, 0.45, 0.45, 0.95 * alpha)
        } else {
            col
        };
        self.renderer.fill_rr(
            rect(cx - 7.0, cy - 3.0, cx - 7.0 + fill_w, cy + 3.0),
            1.0,
            fill_col,
        );
    }

    fn draw_clock_button(&self, r: D2D_RECT_F, hovered: bool, alpha: f32) {
        if hovered {
            self.renderer.fill_rr(r, 9.0, rgba(1.0, 1.0, 1.0, 0.16 * alpha));
        }
        self.renderer.draw_text(
            &self.status.time_str,
            &self.renderer.fmt_clock,
            rect(r.left, r.top + 1.0, r.right, r.bottom + 1.0),
            rgba(0.0, 0.0, 0.0, 0.42 * alpha),
        );
        self.renderer.draw_text(
            &self.status.time_str,
            &self.renderer.fmt_clock,
            r,
            rgba(1.0, 1.0, 1.0, 0.96 * alpha),
        );
    }

    fn draw_show_desktop_button(&self, r: D2D_RECT_F, hovered: bool, alpha: f32) {
        // Delicate hairline separator before Show Desktop button
        self.renderer.draw_line(
            r.left - 3.0,
            r.top + 5.0,
            r.left - 3.0,
            r.bottom - 5.0,
            1.0,
            rgba(1.0, 1.0, 1.0, 0.18 * alpha),
        );
        if hovered {
            self.renderer.fill_rr(r, 9.0, rgba(1.0, 1.0, 1.0, 0.16 * alpha));
        }
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let col = rgba(1.0, 1.0, 1.0, (if hovered { 0.98 } else { 0.82 }) * alpha);
        // Minimalist rounded desktop screen frame + dock bar indicator inside
        self.renderer.stroke_rr(
            rect(cx - 7.5, cy - 5.5, cx + 7.5, cy + 5.5),
            2.4,
            1.35,
            col,
        );
        self.renderer
            .draw_line(cx - 4.0, cy + 2.5, cx + 4.0, cy + 2.5, 1.5, col);
    }

    fn draw_tooltip_pill(&self, cx: f32, bottom: f32, text: &str, alpha: f32) {
        let char_w = text
            .chars()
            .map(|c| if c.is_ascii() { 7.4 } else { 12.6 })
            .sum::<f32>();
        let w = (char_w + 20.0).clamp(58.0, 220.0);
        let cw = self.renderer.width_dip();
        let left = (cx - w * 0.5).clamp(6.0, (cw - w - 6.0).max(6.0));
        let r = rect(left, bottom - 26.0, left + w, bottom);
        self.renderer
            .fill_rr(r, 9.0, rgba(0.09, 0.11, 0.16, 0.88 * alpha));
        self.renderer
            .stroke_rr(r, 9.0, 1.0, rgba(1.0, 1.0, 1.0, 0.22 * alpha));
        self.renderer.draw_text(
            text,
            &self.renderer.fmt_tip,
            r,
            rgba(1.0, 1.0, 1.0, 0.95 * alpha),
        );
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<HitZone> {
        let layout = self.compute_layout(0.0);
        if point_in_rect(x, y, layout.launchpad) {
            return Some(HitZone::Launchpad);
        }
        if let Some(r) = layout.launchpad_divider {
            if point_in_rect(x, y, r) {
                return Some(HitZone::LaunchpadDivider);
            }
        }
        for (idx, &r) in layout.apps.iter().enumerate() {
            if point_in_rect(x, y, r) {
                return Some(HitZone::App(idx));
            }
        }
        if let Some(r) = layout.running_divider {
            if point_in_rect(x, y, r) {
                return Some(HitZone::RunningDivider);
            }
        }
        if let Some(r) = layout.trash_divider {
            if point_in_rect(x, y, r) {
                return Some(HitZone::TrashDivider);
            }
        }
        if let Some(fr) = layout.finder {
            if point_in_rect(x, y, fr) {
                return Some(HitZone::Finder);
            }
        }
        if let Some(tr) = layout.trash {
            if point_in_rect(x, y, tr) {
                return Some(HitZone::Trash);
            }
        }
        if !self.shows_inline_status() {
            return None;
        }
        if point_in_rect(x, y, layout.tray_btn) {
            return Some(HitZone::TrayPeek);
        }
        for (i, &r) in layout.pinned_tray_btns.iter().enumerate() {
            if point_in_rect(x, y, r) {
                return Some(HitZone::PinnedTray(i));
            }
        }
        if point_in_rect(x, y, layout.vol_btn) {
            return Some(HitZone::Volume);
        }
        if let Some(br) = layout.bat_btn {
            if point_in_rect(x, y, br) {
                return Some(HitZone::Battery);
            }
        }
        if point_in_rect(x, y, layout.clock_btn) {
            return Some(HitZone::Clock);
        }
        if point_in_rect(x, y, layout.desktop_btn) {
            return Some(HitZone::ShowDesktop);
        }
        None
    }

    fn on_mouse_move(&mut self, x: f32, y: f32) {
        let layout_for_prox = self.compute_layout(0.0);
        let (_, target_glow) =
            dock_cursor_proximity((x, y), layout_for_prox.pill, self.pill_radius_dip());
        if self.mouse_glow <= 0.003 && target_glow > 0.0025 {
            self.mouse_glow_pos = (x, y);
        }
        self.mouse_dip = (x, y);
        self.mouse_glow_target = target_glow;
        if target_glow > 0.0025 {
            self.mouse_sweep_active_until = Some(Instant::now() + Duration::from_millis(180));
        }
        if !self.tracking_mouse_leave {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.dock_hwnd,
                dwHoverTime: 0,
            };
            unsafe {
                let _ = TrackMouseEvent(&mut tme);
            }
            self.tracking_mouse_leave = true;
        }
        // Smooth mid-flight interruption: if the user moves directly back onto the Dock pill while hiding, bounce it smoothly back up!
        if self.vis == DockVisibility::Hiding && self.hit_test(x, y).is_some() {
            self.show_dock();
        }
        let drag_state = if let Some(ref mut drag) = self.drag {
            drag.cur_x = x;
            drag.cur_y = y;
            let just_activated = !drag.active
                && ((x - drag.start_x).abs() >= 6.0 || (drag.start_y - y) >= 8.0);
            if just_activated {
                drag.active = true;
            }
            drag.detaching = drag.active
                && drag.kind != DockDragKind::UnpinnedApp
                && (drag.start_y - y) >= DETACH_PULL_THRESHOLD_DIP;
            Some((just_activated, drag.active, drag.detaching, drag.kind))
        } else {
            None
        };

        if let Some((just_activated, active, detaching, kind)) = drag_state {
            if just_activated {
                self.hide_preview();
            }
            if active {
                if !detaching {
                    match kind {
                        DockDragKind::BuiltinDivider { is_launchpad } => {
                            // Dragging either initial built-in divider into the app slots seamlessly
                            // converts it into a movable custom category divider right under the cursor!
                            let layout = self.compute_layout(0.0);
                            if is_launchpad && !self.apps.is_empty() {
                                if let (Some(div_r), Some(first_r)) =
                                    (layout.launchpad_divider, layout.apps.first().copied())
                                {
                                    let cur_dx = self
                                        .drag
                                        .as_ref()
                                        .map(|d| d.cur_x - d.start_x)
                                        .unwrap_or(0.0);
                                    let old_div_cx = (div_r.left + div_r.right) * 0.5;
                                    let drag_cx = old_div_cx + cur_dx;
                                    let first_cx = (first_r.left + first_r.right) * 0.5;
                                    if drag_cx > first_cx {
                                        let ins_app = 1.min(self.apps.len());
                                        let ins_cfg = self.pinned_cfg_insert_idx_for_app_pos(ins_app);
                                        self.config.show_launchpad_divider = false;
                                        let key = self.config.insert_divider_at(ins_cfg);
                                        self.apps.insert(
                                            ins_app,
                                            DockAppEntry {
                                                key,
                                                name: "分类竖条".to_string(),
                                                pinned: true,
                                                is_folder: false,
                                                is_separator: true,
                                                launch_path: None,
                                                target_exe: None,
                                                aumid: None,
                                                windows: Vec::new(),
                                                is_foreground: false,
                                                hover: Spring1D::new(1.0),
                                                bounce_t: 0.0,
                                                bounce_launch: false,
                                            },
                                        );
                                        let new_layout = self.compute_layout(0.0);
                                        let new_cx = new_layout
                                            .apps
                                            .get(ins_app)
                                            .map(|r| (r.left + r.right) * 0.5)
                                            .unwrap_or(old_div_cx);
                                        if let Some(ref mut d) = self.drag {
                                            d.kind = DockDragKind::PinnedSlot;
                                            d.slot_idx = ins_app;
                                            d.dragged_key = self
                                                .apps
                                                .get(ins_app)
                                                .map(|a| a.key.clone())
                                                .unwrap_or_default();
                                            d.start_x += new_cx - old_div_cx;
                                        }
                                    }
                                }
                            } else if !is_launchpad && !self.apps.is_empty() {
                                let last_app = self.apps.len() - 1;
                                if let (Some(div_r), Some(last_r)) =
                                    (layout.trash_divider, layout.apps.get(last_app).copied())
                                {
                                    let cur_dx = self
                                        .drag
                                        .as_ref()
                                        .map(|d| d.cur_x - d.start_x)
                                        .unwrap_or(0.0);
                                    let old_div_cx = (div_r.left + div_r.right) * 0.5;
                                    let drag_cx = old_div_cx + cur_dx;
                                    let last_cx = (last_r.left + last_r.right) * 0.5;
                                    if drag_cx < last_cx {
                                        let ins_cfg = self.pinned_cfg_insert_idx_for_app_pos(last_app);
                                        self.config.show_trash_divider = false;
                                        let key = self.config.insert_divider_at(ins_cfg);
                                        self.apps.insert(
                                            last_app,
                                            DockAppEntry {
                                                key,
                                                name: "分类竖条".to_string(),
                                                pinned: true,
                                                is_folder: false,
                                                is_separator: true,
                                                launch_path: None,
                                                target_exe: None,
                                                aumid: None,
                                                windows: Vec::new(),
                                                is_foreground: false,
                                                hover: Spring1D::new(1.0),
                                                bounce_t: 0.0,
                                                bounce_launch: false,
                                            },
                                        );
                                        let new_layout = self.compute_layout(0.0);
                                        let new_cx = new_layout
                                            .apps
                                            .get(last_app)
                                            .map(|r| (r.left + r.right) * 0.5)
                                            .unwrap_or(old_div_cx);
                                        if let Some(ref mut d) = self.drag {
                                            d.kind = DockDragKind::PinnedSlot;
                                            d.slot_idx = last_app;
                                            d.dragged_key = self
                                                .apps
                                                .get(last_app)
                                                .map(|a| a.key.clone())
                                                .unwrap_or_default();
                                            d.start_x += new_cx - old_div_cx;
                                        }
                                    }
                                }
                            }
                        }
                        DockDragKind::PinnedSlot => {
                            // Exact variable-width drag reorder across Left Pinned Zone, Temp Running Zone,
                            // custom category dividers, and Right Pinned Zone!
                            let total = self.apps.len();
                            if total > 1 {
                                loop {
                                    let layout = self.compute_layout(0.0);
                                    let Some(cur_idx) = self.drag.as_ref().map(|d| d.slot_idx) else {
                                        break;
                                    };
                                    if cur_idx >= total || cur_idx >= layout.apps.len() {
                                        break;
                                    }
                                    let cur_slot = layout.apps[cur_idx];
                                    let old_cx = (cur_slot.left + cur_slot.right) * 0.5;
                                    let cur_dx = self
                                        .drag
                                        .as_ref()
                                        .map(|d| d.cur_x - d.start_x)
                                        .unwrap_or(0.0);
                                    let drag_cx = old_cx + cur_dx;

                                    if cur_idx + 1 < total {
                                        let next_slot = layout.apps[cur_idx + 1];
                                        let next_cx = (next_slot.left + next_slot.right) * 0.5;
                                        if drag_cx > next_cx {
                                            if self.apps[cur_idx + 1].pinned {
                                                if let Some(cfg_cur) = self.pinned_cfg_idx_of_app(cur_idx) {
                                                    if cfg_cur + 1 < self.config.pinned.len() {
                                                        self.config.pinned.swap(cfg_cur, cfg_cur + 1);
                                                    }
                                                }
                                            }
                                            self.apps.swap(cur_idx, cur_idx + 1);
                                            if let Some(ref mut drag) = self.drag {
                                                drag.slot_idx = cur_idx + 1;
                                            }
                                            let nl = self.compute_layout(0.0);
                                            if let Some(&ns) = nl.apps.get(cur_idx + 1) {
                                                let new_cx = (ns.left + ns.right) * 0.5;
                                                if let Some(ref mut d) = self.drag {
                                                    d.start_x += new_cx - old_cx;
                                                }
                                            }
                                            continue;
                                        }
                                    }
                                    if cur_idx > 0 {
                                        let prev_slot = layout.apps[cur_idx - 1];
                                        let prev_cx = (prev_slot.left + prev_slot.right) * 0.5;
                                        if drag_cx < prev_cx {
                                            if self.apps[cur_idx - 1].pinned {
                                                if let Some(cfg_cur) = self.pinned_cfg_idx_of_app(cur_idx) {
                                                    if cfg_cur > 0 {
                                                        self.config.pinned.swap(cfg_cur, cfg_cur - 1);
                                                    }
                                                }
                                            }
                                            self.apps.swap(cur_idx, cur_idx - 1);
                                            if let Some(ref mut drag) = self.drag {
                                                drag.slot_idx = cur_idx - 1;
                                            }
                                            let nl = self.compute_layout(0.0);
                                            if let Some(&ns) = nl.apps.get(cur_idx - 1) {
                                                let new_cx = (ns.left + ns.right) * 0.5;
                                                if let Some(ref mut d) = self.drag {
                                                    d.start_x += new_cx - old_cx;
                                                }
                                            }
                                            continue;
                                        }
                                    }
                                    break;
                                }
                            }
                        }
                        DockDragKind::UnpinnedApp => {
                            // Unpinned running apps live strictly to the LEFT of the Right Pinned Zone's divider:
                            // - Reorder freely within Temp Running Zone (`left_len .. left_len + unpinned_n`)
                            // - Drag LEFT across `┆` into Left Pinned Zone -> auto-pin at dropped Left slot
                            // - Drag RIGHT across Right-Zone divider into Right Pinned Zone -> auto-pin at dropped Right slot!
                            let total = self.apps.len();
                            let left_len = self.left_pinned_len().min(total);
                            let unpinned_n = self.unpinned_count();
                            let can_pin = self
                                .drag
                                .as_ref()
                                .and_then(|d| self.apps.get(d.slot_idx))
                                .map(|a| a.launch_path.is_some())
                                .unwrap_or(false);
                            let min_idx = if can_pin { 0 } else { left_len };
                            let max_idx_excl = if can_pin {
                                total
                            } else {
                                (left_len + unpinned_n).min(total)
                            };
                            if total > 0 {
                                loop {
                                    let layout = self.compute_layout(0.0);
                                    let Some((cur_idx, pin_at_tail)) = self
                                        .drag
                                        .as_ref()
                                        .map(|d| (d.slot_idx, d.pin_at_tail))
                                    else {
                                        break;
                                    };
                                    if cur_idx >= total || cur_idx >= layout.apps.len() {
                                        break;
                                    }
                                    let cur_slot = layout.apps[cur_idx];
                                    let old_cx = (cur_slot.left + cur_slot.right) * 0.5;
                                    let cur_dx = self
                                        .drag
                                        .as_ref()
                                        .map(|d| d.cur_x - d.start_x)
                                        .unwrap_or(0.0);
                                    let drag_cx = old_cx + cur_dx;

                                    // Check crossing the auto-appearing RunningDivider (`┆`) into/out of Left Pinned tail
                                    if can_pin && left_len > 0 && cur_idx == left_len {
                                        if !pin_at_tail {
                                            if let Some(rd) = layout.running_divider {
                                                let rd_cx = (rd.left + rd.right) * 0.5;
                                                if drag_cx < rd_cx {
                                                    if let Some(ref mut d) = self.drag {
                                                        d.pin_at_tail = true;
                                                    }
                                                    let nl = self.compute_layout(0.0);
                                                    if let Some(&ns) = nl.apps.get(cur_idx) {
                                                        let new_cx = (ns.left + ns.right) * 0.5;
                                                        if let Some(ref mut d) = self.drag {
                                                            d.start_x += new_cx - old_cx;
                                                        }
                                                    }
                                                    continue;
                                                }
                                            }
                                        } else if let Some(rd) = layout.running_divider {
                                            let rd_cx = (rd.left + rd.right) * 0.5;
                                            if drag_cx > rd_cx {
                                                if let Some(ref mut d) = self.drag {
                                                    d.pin_at_tail = false;
                                                }
                                                let nl = self.compute_layout(0.0);
                                                if let Some(&ns) = nl.apps.get(cur_idx) {
                                                    let new_cx = (ns.left + ns.right) * 0.5;
                                                    if let Some(ref mut d) = self.drag {
                                                        d.start_x += new_cx - old_cx;
                                                    }
                                                }
                                                continue;
                                            }
                                        } else if drag_cx > old_cx + CUSTOM_SEP_SLOT_W_DIP * 0.9 {
                                            // Only 1 unpinned app: dragging back right restores RunningDivider!
                                            if let Some(ref mut d) = self.drag {
                                                d.pin_at_tail = false;
                                            }
                                            let nl = self.compute_layout(0.0);
                                            if let Some(&ns) = nl.apps.get(cur_idx) {
                                                let new_cx = (ns.left + ns.right) * 0.5;
                                                if let Some(ref mut d) = self.drag {
                                                    d.start_x += new_cx - old_cx;
                                                }
                                            }
                                            continue;
                                        }
                                    }

                                    if cur_idx + 1 < max_idx_excl {
                                        let next_slot = layout.apps[cur_idx + 1];
                                        let next_cx = (next_slot.left + next_slot.right) * 0.5;
                                        if drag_cx > next_cx {
                                            self.apps.swap(cur_idx, cur_idx + 1);
                                            if let Some(ref mut drag) = self.drag {
                                                drag.slot_idx = cur_idx + 1;
                                                if drag.slot_idx >= left_len {
                                                    drag.pin_at_tail = false;
                                                }
                                            }
                                            let nl = self.compute_layout(0.0);
                                            if let Some(&ns) = nl.apps.get(cur_idx + 1) {
                                                let new_cx = (ns.left + ns.right) * 0.5;
                                                if let Some(ref mut d) = self.drag {
                                                    d.start_x += new_cx - old_cx;
                                                }
                                            }
                                            continue;
                                        }
                                    }
                                    if cur_idx > min_idx {
                                        let prev_slot = layout.apps[cur_idx - 1];
                                        let prev_cx = (prev_slot.left + prev_slot.right) * 0.5;
                                        if drag_cx < prev_cx {
                                            self.apps.swap(cur_idx, cur_idx - 1);
                                            if let Some(ref mut drag) = self.drag {
                                                drag.slot_idx = cur_idx - 1;
                                                drag.pin_at_tail = false;
                                            }
                                            let nl = self.compute_layout(0.0);
                                            if let Some(&ns) = nl.apps.get(cur_idx - 1) {
                                                let new_cx = (ns.left + ns.right) * 0.5;
                                                if let Some(ref mut d) = self.drag {
                                                    d.start_x += new_cx - old_cx;
                                                }
                                            }
                                            continue;
                                        }
                                    }
                                    break;
                                }
                            }
                        }
                    }
                }
                self.needs_render = true;
                self.start_anim_timer();
                return;
            }
        }

        let new_hover = self.hit_test(x, y);
        let hover_changed = new_hover != self.hover;
        if hover_changed {
            self.hover = new_hover;
            self.hover_since = new_hover.map(|_| Instant::now());
            self.preview_suppress_until = None;
            if !matches!(new_hover, Some(HitZone::App(_) | HitZone::Finder))
                && !self.cursor_in_preview_window()
            {
                self.hide_preview();
            }
            self.start_anim_timer();
        }
        let glow_needs_step = (self.mouse_glow_target - self.mouse_glow).abs() > 0.003
            || (self.mouse_glow_target > 0.0025
                && (x - self.mouse_glow_pos.0).hypot(y - self.mouse_glow_pos.1) >= 0.8);
        if hover_changed {
            self.needs_render = true;
            self.start_anim_timer();
        } else if glow_needs_step {
            self.start_anim_timer();
        }
    }

    fn on_mouse_leave(&mut self) {
        self.tracking_mouse_leave = false;
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_ok() {
            let _ = self.sync_cursor_sweep_from_point(pt);
        } else {
            self.mouse_glow_target = 0.0;
        }
        if self.drag.is_none() {
            if self.hover.is_some() {
                self.hover = None;
                self.hover_since = None;
            }
            if self.preview.visible && !self.cursor_in_preview_window() {
                self.hide_preview();
            }
            self.start_anim_timer();
        }
    }

    fn cancel_active_drag(&mut self) {
        if self.drag.take().is_some() {
            unsafe {
                let _ = ReleaseCapture();
            }
            self.deferred_win_refresh_after_drag = true;
            self.flush_deferred_win_refresh();
            if self.vis == DockVisibility::Shown {
                self.request_render();
            }
        }
    }

    fn flush_deferred_win_refresh(&mut self) {
        if self.deferred_win_refresh_after_drag && self.drag.is_none() {
            self.deferred_win_refresh_after_drag = false;
            self.refresh_running_apps();
            if self.vis == DockVisibility::Shown {
                self.request_render();
            }
        }
    }

    fn on_lbutton_down(&mut self, x: f32, y: f32) {
        match self.hit_test(x, y) {
            Some(HitZone::App(idx)) if idx < self.apps.len() => {
                let kind = if self.apps[idx].pinned {
                    DockDragKind::PinnedSlot
                } else {
                    DockDragKind::UnpinnedApp
                };
                self.drag = Some(DockDrag {
                    kind,
                    slot_idx: idx,
                    dragged_key: self.apps[idx].key.clone(),
                    start_x: x,
                    start_y: y,
                    cur_x: x,
                    cur_y: y,
                    active: false,
                    detaching: false,
                    pin_at_tail: false,
                });
                unsafe {
                    SetCapture(self.dock_hwnd);
                }
            }
            Some(HitZone::LaunchpadDivider) => {
                self.drag = Some(DockDrag {
                    kind: DockDragKind::BuiltinDivider { is_launchpad: true },
                    slot_idx: 0,
                    dragged_key: String::new(),
                    start_x: x,
                    start_y: y,
                    cur_x: x,
                    cur_y: y,
                    active: false,
                    detaching: false,
                    pin_at_tail: false,
                });
                unsafe {
                    SetCapture(self.dock_hwnd);
                }
            }
            Some(HitZone::TrashDivider) => {
                self.drag = Some(DockDrag {
                    kind: DockDragKind::BuiltinDivider { is_launchpad: false },
                    slot_idx: 0,
                    dragged_key: String::new(),
                    start_x: x,
                    start_y: y,
                    cur_x: x,
                    cur_y: y,
                    active: false,
                    detaching: false,
                    pin_at_tail: false,
                });
                unsafe {
                    SetCapture(self.dock_hwnd);
                }
            }
            Some(HitZone::PinnedTray(idx)) => {
                let is_dbl = self
                    .pinned_tray_icons
                    .get(idx)
                    .map(|it| {
                        self.last_dock_tray_click
                            .map(|(prev_id, t)| prev_id == it.id && t.elapsed().as_millis() <= 420)
                            .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if let Some(it) = self.pinned_tray_icons.get(idx) {
                    self.last_dock_tray_click = if is_dbl {
                        None
                    } else {
                        Some((it.id, Instant::now()))
                    };
                }
                self.send_pinned_tray_event(
                    idx,
                    if is_dbl {
                        TrayMouseEvent::LeftDoubleClick
                    } else {
                        TrayMouseEvent::LeftDown
                    },
                );
            }
            _ => {}
        }
    }

    fn on_lbutton_up(&mut self, x: f32, y: f32) {
        if let Some(drag) = self.drag.take() {
            unsafe {
                let _ = ReleaseCapture();
            }
            if drag.active {
                let mut refreshed = false;
                match drag.kind {
                    DockDragKind::PinnedSlot => {
                        if drag.detaching {
                            let target_slot = if self
                                .apps
                                .get(drag.slot_idx)
                                .map(|a| a.key == drag.dragged_key)
                                .unwrap_or(false)
                            {
                                Some(drag.slot_idx)
                            } else {
                                self.apps
                                    .iter()
                                    .position(|a| a.pinned && a.key == drag.dragged_key)
                            };
                            if let Some(slot_idx) = target_slot {
                                if let Some(cfg_idx) = self.pinned_cfg_idx_of_app(slot_idx) {
                                    if cfg_idx < self.config.pinned.len() {
                                        self.config.pinned.remove(cfg_idx);
                                        self.config.save();
                                        self.deferred_win_refresh_after_drag = false;
                                        self.refresh_running_apps();
                                        refreshed = true;
                                    }
                                }
                            }
                        } else {
                            self.config.save();
                            // Re-assemble cleanly if a pinned slot crossed dividers / temp apps
                            self.deferred_win_refresh_after_drag = false;
                            self.refresh_running_apps();
                            refreshed = true;
                        }
                    }
                    DockDragKind::BuiltinDivider { is_launchpad } => {
                        if drag.detaching {
                            if is_launchpad {
                                self.config.show_launchpad_divider = false;
                            } else {
                                self.config.show_trash_divider = false;
                            }
                            self.config.save();
                            self.deferred_win_refresh_after_drag = false;
                            self.refresh_running_apps();
                            refreshed = true;
                        }
                    }
                    DockDragKind::UnpinnedApp => {
                        let should_pin = self.is_unpinned_drag_pinning(&drag);
                        if should_pin {
                            let target_slot = if self
                                .apps
                                .get(drag.slot_idx)
                                .map(|a| a.key == drag.dragged_key)
                                .unwrap_or(false)
                            {
                                Some(drag.slot_idx)
                            } else {
                                self.apps
                                    .iter()
                                    .position(|a| !a.pinned && a.key == drag.dragged_key)
                            };
                            if let Some(slot_idx) = target_slot {
                                let insert_idx = self.pinned_cfg_insert_idx_for_app_pos(slot_idx);
                                if let Some(app) = self.apps.get(slot_idx).cloned() {
                                    if let Some(pinned_app) = pinned_app_from_dock_entry(&app) {
                                        self.config.insert_pinned_app_at(insert_idx, pinned_app);
                                        self.deferred_win_refresh_after_drag = false;
                                        self.refresh_running_apps();
                                        refreshed = true;
                                    }
                                }
                            }
                        } else {
                            // Persist dragged order for unpinned running apps in this session
                            self.unpinned_order = self
                                .apps
                                .iter()
                                .filter(|a| !a.pinned)
                                .map(|a| a.key.clone())
                                .collect();
                        }
                    }
                }
                if !refreshed {
                    self.flush_deferred_win_refresh();
                }
                self.render_frame();
                return;
            }
            self.flush_deferred_win_refresh();
        }

        let Some(zone) = self.hit_test(x, y) else {
            return;
        };
        match zone {
            HitZone::Launchpad => {
                self.hide_preview();
                unsafe {
                    let _ = PostMessageW(self.ipc_hwnd, WM_DESKPAD_TOGGLE, WPARAM(0), LPARAM(0));
                }
            }
            HitZone::App(idx) => {
                self.hide_preview();
                // Keep hover preview quiet for 650ms after clicking an icon (cleared immediately if
                // moving to a different icon) so rapid minimize/restore clicks never rebuild DWM
                // thumbnail previews mid-animation!
                let now = Instant::now();
                self.preview_suppress_until = Some(now + Duration::from_millis(650));
                self.hover_since = Some(now);
                let mut launch_job: Option<(PathBuf, bool, String)> = None;
                let mut tray_wake_job: Option<(TrayIconItem, RECT, Option<(PathBuf, bool, String)>)> =
                    None;
                let mut clicked_entry: Option<DockAppEntry> = None;

                let matched_tray_for_empty = self.apps.get(idx).and_then(|app| {
                    if !app.is_separator && app.windows.is_empty() {
                        self.find_matching_tray_icon(app).cloned()
                    } else {
                        None
                    }
                });
                let slot_anchor_rect = if matched_tray_for_empty.is_some() {
                    let layout = self.compute_layout(0.0);
                    let s = self.dpi / 96.0;
                    layout
                        .apps
                        .get(idx)
                        .map(|r| RECT {
                            left: self.win_left_px + (r.left * s).round() as i32,
                            top: self.win_top_px + (r.top * s).round() as i32,
                            right: self.win_left_px + (r.right * s).round() as i32,
                            bottom: self.win_top_px + (r.bottom * s).round() as i32,
                        })
                        .unwrap_or(self.mon_rect)
                } else {
                    self.mon_rect
                };

                if let Some(app) = self.apps.get_mut(idx) {
                    if app.is_separator {
                        return;
                    }
                    clicked_entry = Some(app.clone());
                    if !app.windows.is_empty() {
                        let wins = app.windows.clone();
                        window_tracker::activate_or_toggle_app_group(&wins);
                    } else if let Some(tray) = matched_tray_for_empty {
                        // macOS-style single-instance wake: app is logged in & resident in the tray
                        // (e.g. WeChat / QQ / NetEase / Clash / Everything) -> wake its existing window
                        // directly via TrayProxy instead of spawning a duplicate `.exe`!
                        app.bounce_t = 0.72;
                        app.bounce_launch = false;
                        let fallback = app.launch_path.as_ref().map(|path| {
                            (
                                app_vault::resolve_live_path(path),
                                app.is_folder,
                                app.name.clone(),
                            )
                        });
                        tray_wake_job = Some((tray, slot_anchor_rect, fallback));
                    } else if let Some(ref path) = app.launch_path {
                        app.bounce_t = 1.0;
                        app.bounce_launch = !app.is_folder;
                        let live = app_vault::resolve_live_path(path);
                        launch_job = Some((live, app.is_folder, app.name.clone()));
                    }
                }
                if let Some(ref entry) = clicked_entry {
                    self.clear_alert_for_dock_entry(entry);
                }
                if let Some((tray, anchor, fallback)) = tray_wake_job {
                    match self.wake_app_from_tray(&tray, anchor) {
                        TrayClickResult::Sent => {
                            self.start_anim_timer();
                        }
                        TrayClickResult::DeadWindow => {
                            self.refresh_tray_icons();
                            launch_job = fallback;
                        }
                        TrayClickResult::ElevationBlocked => {
                            launch_job = fallback;
                        }
                    }
                }
                if let Some((live, is_folder, name)) = launch_job {
                    self.begin_pending_launch_focus(is_folder, if is_folder { Some(&name) } else { None });
                    launch_dock_entry_path(&live);
                    self.start_anim_timer();
                }
            }
            HitZone::LaunchpadDivider | HitZone::RunningDivider | HitZone::TrashDivider => {}
            HitZone::Finder => {
                self.hide_preview();
                let now = Instant::now();
                self.preview_suppress_until = Some(now + Duration::from_millis(650));
                self.hover_since = Some(now);
                if !self.finder_windows.is_empty() {
                    let wins = self.finder_windows.clone();
                    window_tracker::activate_or_toggle_app_group(&wins);
                } else {
                    self.finder_bounce_t = 1.0;
                    self.finder_bounce_launch = true;
                    self.begin_pending_launch_focus(true, None);
                    launch_finder_window(None);
                    self.start_anim_timer();
                }
            }
            HitZone::Trash => {
                self.hide_preview();
                self.trash_bounce_t = 1.0;
                self.begin_pending_launch_focus(true, Some("回收站"));
                system_status::open_recycle_bin();
                self.start_anim_timer();
            }
            HitZone::TrayPeek => {
                if let Some(ref proxy) = self.tray_proxy {
                    proxy.ensure_topmost_if_needed();
                }
                self.refresh_tray_icons();
                self.open_status_flyout(FlyoutKind::Tray);
            }
            HitZone::PinnedTray(idx) => {
                self.send_pinned_tray_event(idx, TrayMouseEvent::LeftUp);
            }
            HitZone::Volume => {
                self.open_status_flyout(FlyoutKind::Volume);
            }
            HitZone::Battery => {
                self.open_status_flyout(FlyoutKind::Battery);
            }
            HitZone::Clock => {
                self.open_status_flyout(FlyoutKind::Clock);
            }
            HitZone::ShowDesktop => {
                self.hide_preview();
                if let Some(ref mut f) = self.flyout {
                    f.hide_immediately();
                }
                let excl = self.own_hwnds();
                system_status::toggle_show_desktop(&excl);
                self.sync_desktop_docked_state();
            }
        }
    }

    fn find_matching_tray_icon(&self, app: &DockAppEntry) -> Option<&TrayIconItem> {
        self.tray_icons
            .iter()
            .find(|it| tray_item_matches_dock_entry(it, app))
    }

    /// Wakes a background tray-resident app (WeChat / QQ / NetEase / Clash / Everything, etc.)
    /// like macOS `applicationShouldHandleReopen` instead of spawning a second `.exe`:
    /// - Stage 1 sends an authentic single left-click (`LeftDown` + `LeftUp` / `NIN_SELECT`).
    /// - If Stage 1 immediately reveals/focuses a window (most modern apps), disarms immediately
    ///   (never double-toggling!).
    /// - If nothing appears within 165ms (double-click-only tray apps like Everything / Classic QQ /
    ///   Steam / PotPlayer), Stage 2 automatically sends `LeftDoubleClick`!
    fn wake_app_from_tray(&mut self, tray: &TrayIconItem, anchor_rect: RECT) -> TrayClickResult {
        let Some(ref proxy) = self.tray_proxy else {
            return TrayClickResult::DeadWindow;
        };
        let res_down = proxy.send_mouse_event(tray.id, TrayMouseEvent::LeftDown, Some(anchor_rect));
        if res_down != TrayClickResult::Sent {
            return res_down;
        }
        let res_up = proxy.send_mouse_event(tray.id, TrayMouseEvent::LeftUp, Some(anchor_rect));
        if res_up != TrayClickResult::Sent {
            return res_up;
        }

        let mut baseline = HashMap::new();
        for w in &self.finder_windows {
            baseline.insert(w.hwnd.0 as isize, w.title.clone());
        }
        for app in &self.apps {
            for w in &app.windows {
                baseline.insert(w.hwnd.0 as isize, w.title.clone());
            }
        }
        let mut target_pid = 0u32;
        unsafe {
            windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
                tray.target_hwnd,
                Some(&mut target_pid),
            );
        }
        self.pending_tray_wake = Some(PendingTrayWake {
            tray_id: tray.id,
            tray_exe_lower: tray
                .exe_path
                .as_ref()
                .map(|p| p.to_string_lossy().to_lowercase()),
            target_pid,
            anchor_rect,
            baseline_windows: baseline,
        });
        unsafe {
            let _ = SetTimer(self.dock_hwnd, DOCK_TRAY_WAKE_TIMER, 165, None);
        }
        self.begin_pending_launch_focus(false, None);
        TrayClickResult::Sent
    }

    fn tray_wake_has_resolved(&self, wake: &PendingTrayWake) -> bool {
        // 1. Any newly visible top-level tracked window (e.g. hidden WeChat/QQ window restored)
        for app in &self.apps {
            for w in &app.windows {
                if !wake.baseline_windows.contains_key(&(w.hwnd.0 as isize)) {
                    return true;
                }
            }
        }
        // 2. Foreground window switched to the owning process or companion exe
        unsafe {
            let fg = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
            if !fg.is_invalid() && !self.own_hwnds().contains(&fg) {
                let mut fg_pid = 0u32;
                windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(
                    fg,
                    Some(&mut fg_pid),
                );
                if wake.target_pid != 0 && fg_pid == wake.target_pid {
                    return true;
                }
                if let (Some(ref tray_exe), Some(fg_exe)) =
                    (&wake.tray_exe_lower, window_tracker::get_window_exe_path(fg))
                {
                    if crate::dock_config::are_same_app_exes(
                        Path::new(tray_exe),
                        None,
                        &fg_exe,
                        None,
                    ) {
                        return true;
                    }
                }
            }
        }
        // 3. A native tray popup menu opened
        system_status::is_context_menu_open()
    }

    fn check_pending_tray_wake_resolved(&mut self) {
        let resolved = self
            .pending_tray_wake
            .as_ref()
            .map(|w| self.tray_wake_has_resolved(w))
            .unwrap_or(false);
        if resolved {
            self.pending_tray_wake = None;
            unsafe {
                let _ = KillTimer(self.dock_hwnd, DOCK_TRAY_WAKE_TIMER);
            }
        }
    }

    fn tick_pending_tray_wake(&mut self) {
        unsafe {
            let _ = KillTimer(self.dock_hwnd, DOCK_TRAY_WAKE_TIMER);
        }
        let Some(wake) = self.pending_tray_wake.take() else {
            return;
        };
        self.refresh_running_apps();
        if self.tray_wake_has_resolved(&wake) {
            return;
        }
        // Stage 2: single-click did not open a window -> send LeftDoubleClick for classic/double-click tray apps!
        if let Some(ref proxy) = self.tray_proxy {
            let _ = proxy.send_mouse_event(
                wake.tray_id,
                TrayMouseEvent::LeftDoubleClick,
                Some(wake.anchor_rect),
            );
        }
    }

    fn send_pinned_tray_event(&mut self, idx: usize, ev: TrayMouseEvent) {
        let Some(item) = self.pinned_tray_icons.get(idx).cloned() else {
            return;
        };
        let layout = self.compute_layout(0.0);
        let anchor = layout.pinned_tray_btns.get(idx).map(|r| {
            let s = self.dpi / 96.0;
            RECT {
                left: self.win_left_px + (r.left * s).round() as i32,
                top: self.win_top_px + (r.top * s).round() as i32,
                right: self.win_left_px + (r.right * s).round() as i32,
                bottom: self.win_top_px + (r.bottom * s).round() as i32,
            }
        });
        if let Some(ref proxy) = self.tray_proxy {
            let res = proxy.send_mouse_event(item.id, ev, anchor);
            if res == TrayClickResult::DeadWindow {
                self.refresh_tray_icons();
            } else if matches!(ev, TrayMouseEvent::LeftUp | TrayMouseEvent::LeftDoubleClick) {
                self.clear_alert_for_tray_id(item.id);
            }
        }
    }

    fn clear_alert_for_tray_id(&mut self, id: TrayIconId) {
        if let Some(ref proxy) = self.tray_proxy {
            proxy.clear_blink_for_tray(id);
        }
        let target_item = self.tray_icons.iter().find(|t| t.id == id).cloned();
        let before = self.message_alerts.len();
        self.message_alerts.retain(|a| {
            if a.tray_id == Some(id) {
                return false;
            }
            if let Some(ref it) = target_item {
                if alert_matches_tray_item(a, it) {
                    return false;
                }
            }
            true
        });
        if self.message_alerts.len() != before {
            self.last_alert_peek_at = None;
            self.sync_alerts_ui();
        }
        if target_item.as_ref().map(|t| t.blink_dimmed).unwrap_or(false) {
            self.refresh_tray_icons();
        }
    }

    fn handle_flyout_tray_actions(&mut self) {
        let actions = self
            .flyout
            .as_ref()
            .map(|f| f.take_tray_actions())
            .unwrap_or_default();
        for act in actions {
            match act {
                TrayFlyoutAction::MouseEvent { id, ev, anchor } => {
                    if let Some(ref proxy) = self.tray_proxy {
                        let res = proxy.send_mouse_event(id, ev, Some(anchor));
                        match res {
                            TrayClickResult::ElevationBlocked => {
                                if let Some(ref mut f) = self.flyout {
                                    f.set_tray_notice("该软件为管理员权限，受系统安全限制");
                                }
                            }
                            TrayClickResult::DeadWindow => {
                                self.refresh_tray_icons();
                            }
                            TrayClickResult::Sent => {
                                if matches!(ev, TrayMouseEvent::LeftUp | TrayMouseEvent::LeftDoubleClick) {
                                    self.clear_alert_for_tray_id(id);
                                }
                            }
                        }
                    }
                }
                TrayFlyoutAction::TogglePin { pin_key } => {
                    self.config.toggle_tray_pin(&pin_key);
                    self.refresh_tray_icons();
                }
            }
        }
    }

    /// Handles dragging & dropping files onto the Dock:
    /// - Regular documents/images/videos/code dropped directly over an app icon -> opens them in THAT app!
    /// - `.lnk` / `.exe` / `.url` / `.appref-ms` / folders -> pins straight into the Dock at the dropped slot!
    fn on_drop_files(&mut self, hdrop: HDROP) {
        unsafe {
            let mut pt = POINT::default();
            let _ = DragQueryPoint(hdrop, &mut pt);
            let drop_x_dip = pt.x as f32 * 96.0 / self.dpi;
            let drop_y_dip = pt.y as f32 * 96.0 / self.dpi;

            let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, None);
            let mut dropped_paths: Vec<PathBuf> = Vec::with_capacity(count as usize);
            for i in 0..count {
                let len = DragQueryFileW(hdrop, i, None);
                if len == 0 {
                    continue;
                }
                let mut buf = vec![0u16; len as usize + 1];
                let got = DragQueryFileW(hdrop, i, Some(&mut buf));
                if got > 0 {
                    dropped_paths.push(PathBuf::from(String::from_utf16_lossy(&buf[..got as usize])));
                }
            }
            DragFinish(hdrop);

            if dropped_paths.is_empty() {
                return;
            }

            let layout = self.compute_layout(0.0);

            // 1. Dropped onto the Dock Recycle Bin -> safely recycle all dropped files/folders!
            //    When built-in Finder sits directly adjacent on the left, NEVER bleed Trash's left
            //    hitbox into Finder's right 4 DIP (prevents accidental silent file deletion!).
            if let Some(tr) = layout.trash {
                let tr_left = if layout.finder.is_some() {
                    tr.left
                } else {
                    tr.left - 4.0
                };
                if drop_x_dip >= tr_left
                    && drop_x_dip <= tr.right + 8.0
                    && drop_y_dip >= layout.pill.top - 16.0
                    && drop_y_dip <= layout.pill.bottom + 12.0
                {
                    self.trash_bounce_t = 1.0;
                    system_status::recycle_files_async(
                        dropped_paths,
                        self.dock_hwnd,
                        WM_TRASH_UPDATED,
                    );
                    self.start_anim_timer();
                    self.render_frame();
                    return;
                }
            }

            // 1.5 Dropped onto the built-in Finder (访达) -> open folders or reveal files in Explorer!
            if let Some(fr) = layout.finder {
                let fr_left = if layout.trash_divider.is_some() {
                    fr.left - 4.0
                } else {
                    fr.left
                };
                let fr_right = if layout.trash.is_some() {
                    fr.right
                } else {
                    fr.right + 4.0
                };
                if drop_x_dip >= fr_left
                    && drop_x_dip < fr_right
                    && drop_y_dip >= layout.pill.top - 16.0
                    && drop_y_dip <= layout.pill.bottom + 12.0
                {
                    self.finder_bounce_t = 1.0;
                    self.finder_bounce_launch = false;
                    self.begin_pending_launch_focus(true, None);
                    for p in dropped_paths.iter().take(4) {
                        if p.is_dir() {
                            launch_dock_entry_path(p);
                        } else {
                            system_status::reveal_in_explorer(p);
                        }
                    }
                    self.start_anim_timer();
                    self.render_frame();
                    return;
                }
            }

            let target_idx = layout.apps.iter().enumerate().find_map(|(idx, &r)| {
                if self.apps.get(idx).map(|a| a.is_separator).unwrap_or(false) {
                    return None;
                }
                if drop_x_dip >= r.left - 2.0
                    && drop_x_dip <= r.right + 2.0
                    && drop_y_dip >= layout.pill.top - 16.0
                    && drop_y_dip <= layout.pill.bottom + 12.0
                {
                    Some(idx)
                } else {
                    None
                }
            });

            // 2. Dropped directly onto a pinned custom Folder -> move/copy files straight into that folder!
            if let Some(idx) = target_idx {
                if let Some(app) = self.apps.get_mut(idx) {
                    if app.is_folder {
                        if let Some(dest) = app.launch_path.clone() {
                            if dest.is_dir() {
                                let force_copy = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                                app.bounce_t = 1.0;
                                app.bounce_launch = false;
                                system_status::move_or_copy_files_to_folder_async(
                                    dropped_paths,
                                    dest,
                                    force_copy,
                                );
                                self.start_anim_timer();
                                self.render_frame();
                                return;
                            }
                        }
                    }
                }
            }

            let all_are_pin_targets = dropped_paths.iter().all(|p| {
                if p.is_dir() {
                    return true;
                }
                let ext = p
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(|e| e.to_ascii_lowercase())
                    .unwrap_or_default();
                matches!(ext.as_str(), "lnk" | "exe" | "url" | "appref-ms" | "bat" | "cmd")
            });

            // 3. Regular documents/media/code dropped directly over a Dock app icon -> open with that app!
            if !all_are_pin_targets {
                if let Some(idx) = target_idx {
                    let mut drop_launch: Option<PathBuf> = None;
                    if let Some(app) = self.apps.get_mut(idx) {
                        if let Some(ref lp) = app.launch_path {
                            let live = app_vault::resolve_live_path(lp);
                            app.bounce_t = 1.0;
                            app.bounce_launch = true;
                            drop_launch = Some(live);
                        }
                    }
                    if let Some(live) = drop_launch {
                        self.begin_pending_launch_focus(false, None);
                        shortcuts::launch_app_with_files(&live, &dropped_paths);
                        self.start_anim_timer();
                        self.render_frame();
                        return;
                    }
                }
            }

            // 4. Otherwise pin shortcuts / executables / custom folders cleanly into the Dock!
            let mut insert_idx = self.pinned_insert_idx_for_x_dip(drop_x_dip, &layout);

            let mut added_keys = Vec::new();
            for path in &dropped_paths {
                if let Some(key) = self.config.pin_from_dropped_path(path, insert_idx) {
                    insert_idx += 1;
                    added_keys.push(key);
                }
            }

            if !added_keys.is_empty() {
                self.refresh_running_apps();
                for app in &mut self.apps {
                    if added_keys.contains(&app.key) {
                        app.bounce_t = 1.0;
                    }
                }
                self.start_anim_timer();
                self.render_frame();
            }
        }
    }

    fn handle_top_bar_actions(&mut self) {
        let mut actions = self
            .top_bar
            .as_ref()
            .map(|tb| tb.take_actions())
            .unwrap_or_default();
        for tb in &self.secondary_top_bars {
            actions.extend(tb.take_actions());
        }
        for act in actions {
            match act {
                TopBarAction::OpenWindowsSettings => {
                    self.begin_pending_launch_focus(false, None);
                    system_status::open_uri("ms-settings:");
                }
                TopBarAction::OpenFlyout {
                    kind,
                    anchor_screen_cx,
                    bar_bottom_screen_y,
                    mon_rect,
                    dpi,
                } => {
                    if kind == FlyoutKind::Tray {
                        if let Some(ref proxy) = self.tray_proxy {
                            proxy.ensure_topmost_if_needed();
                        }
                        self.refresh_tray_icons();
                    }
                    if kind == FlyoutKind::Battery {
                        self.sync_do_not_disturb_now();
                        self.sync_control_states_ui();
                    }
                    self.hide_preview();
                    if let Some(ref mut flyout) = self.flyout {
                        flyout.toggle(
                            kind,
                            FlyoutAnchorEdge::Top,
                            anchor_screen_cx,
                            bar_bottom_screen_y,
                            mon_rect,
                            dpi,
                        );
                    }
                }
                TopBarAction::PinnedTrayMouse { id, ev, anchor } => {
                    if let Some(ref proxy) = self.tray_proxy {
                        let res = proxy.send_mouse_event(id, ev, Some(anchor));
                        if res == TrayClickResult::DeadWindow {
                            self.refresh_tray_icons();
                        } else if matches!(ev, TrayMouseEvent::LeftUp | TrayMouseEvent::LeftDoubleClick) {
                            self.clear_alert_for_tray_id(id);
                        }
                    }
                }
                TopBarAction::UnpinTray { pin_key } => {
                    self.config.toggle_tray_pin(&pin_key);
                    self.refresh_tray_icons();
                }
                TopBarAction::VolumeWheel { delta } => {
                    let step = if delta > 0 { 4 } else { -4 };
                    system_status::adjust_master_volume(step);
                    self.status = system_status::query_system_status();
                    let st = self.status.clone();
                    self.for_each_top_bar_mut(|tb| tb.set_status(st.clone()));
                    if self.vis == DockVisibility::Shown {
                        self.request_render();
                    }
                }
                TopBarAction::BrightnessWheel { delta } => {
                    let cur = brightness::get_cached_snapshot().percent as i32;
                    let next = (cur + if delta > 0 { 5 } else { -5 }).clamp(5, 100) as u8;
                    let snap = brightness::optimistic_update(None, next);
                    self.for_each_top_bar_mut(|tb| tb.set_brightness(snap.available, snap.percent));
                    if let Some(ref mut f) = self.flyout {
                        f.set_brightness(snap);
                    }
                    brightness::set_brightness_async(None, next, self.dock_hwnd);
                }
                TopBarAction::MediaTogglePlayPause => {
                    media_control::send_command_async(MediaCommand::TogglePlayPause, self.dock_hwnd);
                }
                TopBarAction::ToggleMute => {
                    system_status::toggle_master_mute();
                    self.status = system_status::query_system_status();
                    let st = self.status.clone();
                    self.for_each_top_bar_mut(|tb| tb.set_status(st.clone()));
                    if self.vis == DockVisibility::Shown {
                        self.request_render();
                    }
                }
                TopBarAction::ToggleKeepAwake => {
                    self.toggle_keep_awake();
                }
                TopBarAction::ToggleDoNotDisturb => {
                    self.toggle_do_not_disturb();
                }
                TopBarAction::ShowDesktop => {
                    self.hide_preview();
                    if let Some(ref mut f) = self.flyout {
                        f.hide_immediately();
                    }
                    let excl = self.own_hwnds();
                    system_status::toggle_show_desktop(&excl);
                    self.sync_desktop_docked_state();
                    self.sync_top_bar_live_state();
                }
                TopBarAction::OpenTaskManager => {
                    self.begin_pending_launch_focus(false, None);
                    shortcuts::launch_shortcut(std::path::Path::new("taskmgr.exe"), false);
                }
                TopBarAction::OpenUpdatePanel {
                    anchor_screen_cx,
                    bar_bottom_screen_y,
                    mon_rect,
                    dpi,
                } => {
                    self.hide_preview();
                    if let Some(ref mut cm) = self.context_menu {
                        cm.close();
                    }
                    if let Some(ref mut f) = self.flyout {
                        f.set_settings_config(self.config.clone());
                        f.set_hotkey_conflicts(
                            self.screenshot_hotkey_conflict,
                            self.clipboard_hotkey_conflict,
                        );
                        f.set_update_snapshot(updater::get_snapshot());
                        f.select_settings_system_tab();
                        f.toggle(
                            FlyoutKind::Settings,
                            FlyoutAnchorEdge::Top,
                            anchor_screen_cx,
                            bar_bottom_screen_y,
                            mon_rect,
                            dpi,
                        );
                    }
                }
                TopBarAction::DismissUpdateBadge { version } => {
                    self.dismissed_update_version = Some(version.clone());
                    self.for_each_top_bar_mut(|tb| {
                        tb.set_dismissed_update_version(Some(version.clone()));
                    });
                }
                TopBarAction::OpenContextMenu {
                    active_app_label,
                    active_exe_lower,
                    mon_rect,
                    dpi,
                } => {
                    self.open_global_context_menu(
                        true,
                        None,
                        Some((active_app_label, active_exe_lower)),
                        Some((mon_rect, dpi)),
                    );
                }
                TopBarAction::AppBarFullscreenPing => {
                    self.sync_top_bar_live_state();
                }
                TopBarAction::DisplayChanged => {
                    self.handle_display_or_dpi_change();
                }
            }
        }
    }

    /// Records a taskbar attention flash (`HSHELL_FLASH`, e.g. QQ / WeChat / Feishu / DingTalk / Discord / Steam).
    fn on_window_flashed(&mut self, hwnd: HWND) {
        if hwnd.is_invalid() || self.do_not_disturb {
            return;
        }
        unsafe {
            if !windows::Win32::UI::WindowsAndMessaging::IsWindow(hwnd).as_bool() {
                return;
            }
            let mut pid = 0u32;
            windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(hwnd, Some(&mut pid));
            if pid == 0 || pid == self.own_pid {
                return;
            }
            // Don't alert if the user is already focused on this exact window!
            let fg = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
            if fg == hwnd {
                return;
            }
        }

        let exe_path = window_tracker::get_window_exe_path(hwnd);
        let app_key = exe_path
            .as_ref()
            .map(|p| p.to_string_lossy().to_lowercase())
            .unwrap_or_else(|| format!("hwnd:{:x}", hwnd.0 as usize));

        // Skip Windows shell / DeskPad internals
        if app_key.ends_with("\\explorer.exe")
            || app_key.ends_with("\\deskpad.exe")
            || app_key.ends_with("\\shellexperiencehost.exe")
        {
            return;
        }

        let tray_id = self
            .tray_proxy
            .as_ref()
            .and_then(|p| p.find_tray_id_for_exe(&app_key));

        self.upsert_message_alert(app_key, Some(hwnd), tray_id, true);
    }

    /// Consumes pending tray-based message alerts (WeChat/QQ blank-icon blink, 2-frame A↔B ping-pong, or NIF_INFO balloon).
    fn handle_tray_alerts(&mut self) {
        let events = self
            .tray_proxy
            .as_ref()
            .map(|p| p.take_alert_events())
            .unwrap_or_default();
        if events.is_empty() || self.do_not_disturb {
            return;
        }

        let fg_exe_lower = unsafe {
            let fg = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
            if !fg.is_invalid() {
                window_tracker::get_window_exe_path(fg)
                    .map(|p| p.to_string_lossy().to_lowercase())
            } else {
                None
            }
        };

        for ev in events {
            let app_key = ev
                .exe_path
                .as_ref()
                .map(|p| p.to_string_lossy().to_lowercase())
                .unwrap_or_else(|| ev.pin_key.clone());

            // Skip alerting if the user is already actively looking at this exact app!
            if fg_exe_lower.as_deref() == Some(app_key.as_str()) {
                continue;
            }

            let matched_hwnd = self
                .apps
                .iter()
                .find(|a| alert_key_matches_dock_entry(&app_key, a))
                .and_then(|a| a.windows.first().map(|w| w.hwnd));

            self.upsert_message_alert(app_key, matched_hwnd, Some(ev.id), ev.is_fresh_event);
        }
    }

    fn upsert_message_alert(
        &mut self,
        app_key: String,
        target_hwnd: Option<HWND>,
        tray_id: Option<TrayIconId>,
        is_fresh_event: bool,
    ) {
        let now = Instant::now();
        let (is_brand_new, last_bounced_at, app_last_peeked) = if let Some(pos) =
            self.message_alerts.iter().position(|a| a.app_key == app_key)
        {
            let mut existing = self.message_alerts.remove(pos);
            if target_hwnd.is_some() {
                existing.target_hwnd = target_hwnd;
            }
            if tray_id.is_some() {
                existing.tray_id = tray_id;
            }
            existing.alerted_at = now;
            let prev_bounce = existing.last_bounced_at;
            let prev_peek = existing.last_peeked_at;
            self.message_alerts.insert(0, existing);
            (false, prev_bounce, prev_peek)
        } else {
            self.message_alerts.insert(
                0,
                AppMessageAlert {
                    app_key: app_key.clone(),
                    target_hwnd,
                    tray_id,
                    alerted_at: now,
                    last_bounced_at: now,
                    last_peeked_at: None,
                },
            );
            if self.message_alerts.len() > 12 {
                self.message_alerts.truncate(12);
            }
            (true, now, None)
        };

        let has_dock_match = self
            .apps
            .iter()
            .any(|a| !a.is_separator && alert_key_matches_dock_entry(&app_key, a));
        let is_hidden_or_hiding = matches!(self.vis, DockVisibility::Hidden | DockVisibility::Hiding);
        let fg_tier = if has_dock_match && is_hidden_or_hiding {
            system_status::classify_foreground_window(
                &self.own_hwnds(),
                &self.config.game_fullscreen_blacklist,
            )
        } else {
            WindowFullscreenTier::Normal
        };
        let do_peek = should_trigger_alert_peek(
            self.config.enabled,
            self.config.auto_hide,
            is_hidden_or_hiding,
            has_dock_match,
            self.launchpad_open,
            self.do_not_disturb,
            self.taskbar_guard.is_tray_peeking(),
            fg_tier,
            is_brand_new,
            is_fresh_event,
            app_last_peeked,
            self.last_alert_peek_at,
            now,
        );

        // Authentic macOS Dock feedback:
        // - If Dock is auto-hidden/hiding -> non-activating brief peek-up (~1.65s) with crisp 2-hop
        //   bounce + red unread badge, then smooth auto-retract!
        // - If Dock is already visible -> gentle single hop on the matching Dock icon (rate-limited).
        if do_peek {
            self.alert_peek_until = Some(now + Duration::from_millis(1650));
            self.last_alert_peek_at = Some(now);
            if let Some(a) = self.message_alerts.first_mut() {
                a.last_peeked_at = Some(now);
                a.last_bounced_at = now;
            }
            self.show_dock();
            for app in &mut self.apps {
                if !app.is_separator && alert_key_matches_dock_entry(&app_key, app) {
                    app.bounce_t = 1.0;
                    app.bounce_launch = true;
                    break;
                }
            }
            self.start_anim_timer();
        } else if self.vis == DockVisibility::Shown && has_dock_match {
            let bounce_cooldown = if is_fresh_event {
                Duration::from_millis(1800)
            } else {
                Duration::from_secs(6)
            };
            let should_in_place_bounce =
                is_brand_new || now.saturating_duration_since(last_bounced_at) >= bounce_cooldown;
            if should_in_place_bounce {
                if let Some(a) = self.message_alerts.first_mut() {
                    a.last_bounced_at = now;
                }
                for app in &mut self.apps {
                    if !app.is_separator && alert_key_matches_dock_entry(&app_key, app) {
                        app.bounce_t = 0.85;
                        app.bounce_launch = false;
                        break;
                    }
                }
                self.start_anim_timer();
            }
        }

        self.sync_alerts_ui();
    }

    fn app_has_unread_alert(&self, entry: &DockAppEntry) -> bool {
        if entry.is_separator || self.message_alerts.is_empty() {
            return false;
        }
        self.message_alerts
            .iter()
            .any(|a| alert_key_matches_dock_entry(&a.app_key, entry))
    }

    fn clear_alert_for_dock_entry(&mut self, entry: &DockAppEntry) {
        let before = self.message_alerts.len();
        self.message_alerts
            .retain(|a| !alert_key_matches_dock_entry(&a.app_key, entry));
        if self.message_alerts.len() != before {
            self.last_alert_peek_at = None;
            self.sync_alerts_ui();
        }
    }

    /// Automatically clears alerts for whichever app just became foreground, and prunes dead/expired alerts.
    fn clear_foreground_and_stale_alerts(&mut self) {
        if self.message_alerts.is_empty() {
            return;
        }
        let fg = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
        let fg_exe = if !fg.is_invalid() {
            window_tracker::get_window_exe_path(fg).map(|p| p.to_string_lossy().to_lowercase())
        } else {
            None
        };

        let before = self.message_alerts.len();
        let tray_icons = &self.tray_icons;
        self.message_alerts.retain(|a| {
            // Auto-clear as soon as user enters/focuses the alerting app
            if !fg.is_invalid() && a.target_hwnd == Some(fg) {
                return false;
            }
            if let Some(ref fexe) = fg_exe {
                if &a.app_key == fexe || exe_stem_matches(&a.app_key, fexe) {
                    return false;
                }
            }
            // Expire unclicked alerts older than 15 minutes
            if a.alerted_at.elapsed() > Duration::from_secs(900) {
                return false;
            }
            // Keep if either target HWND is still alive OR associated tray icon is still alive
            let hwnd_alive = a
                .target_hwnd
                .map(|h| unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindow(h).as_bool() })
                .unwrap_or(false);
            let tray_alive = a
                .tray_id
                .map(|tid| tray_icons.iter().any(|t| t.id == tid))
                .unwrap_or(false);
            hwnd_alive || tray_alive
        });

        if self.message_alerts.len() != before {
            self.last_alert_peek_at = None;
            self.sync_alerts_ui();
        }
    }

    /// Synchronizes macOS Plan A unread alert indicators:
    /// - Dock icons show red badges + single bounce (re-rendered immediately if Dock is shown).
    /// - Pinned TopBar tray icons show live blink pulses (`blink_dimmed` / native bitmap updates)
    ///   PLUS a crisp corner red unread dot for instant at-a-glance visibility!
    /// - TopBar collapsed tray chevron (`v`) shows a subtle red dot whenever an alerting app is NOT
    ///   already pinned visibly onto the TopBar (covers both collapsed tray apps & non-tray flashes).
    /// - Tray Flyout grid mirrors live blink + corner unread dots for hidden tray apps.
    fn sync_alerts_ui(&mut self) {
        let has_hidden_tray_alert = has_collapsed_tray_alert(
            &self.message_alerts,
            &self.tray_icons,
            &self.pinned_tray_icons,
        );
        let alerted_keys = collect_alerted_tray_keys(&self.message_alerts, &self.tray_icons);
        self.for_each_top_bar_mut(|tb| {
            tb.set_tray_alert(has_hidden_tray_alert, alerted_keys.clone());
        });
        if let Some(ref mut flyout) = self.flyout {
            flyout.set_tray_alerted_keys(alerted_keys);
        }
        if self.vis == DockVisibility::Shown {
            self.request_render();
        }
    }

    fn open_status_flyout(&mut self, kind: FlyoutKind) {
        self.hide_preview();
        if let Some(ref mut cm) = self.context_menu {
            cm.close();
        }
        let layout = self.compute_layout(0.0);
        let anchor_dip = match kind {
            FlyoutKind::Tray
            | FlyoutKind::Bluetooth
            | FlyoutKind::Network
            | FlyoutKind::Brightness => (layout.tray_btn.left + layout.tray_btn.right) * 0.5,
            FlyoutKind::Media | FlyoutKind::Settings => {
                (layout.pill.left + layout.pill.right) * 0.5
            }
            FlyoutKind::Volume => (layout.vol_btn.left + layout.vol_btn.right) * 0.5,
            FlyoutKind::Battery => layout
                .bat_btn
                .map(|r| (r.left + r.right) * 0.5)
                .unwrap_or((layout.vol_btn.left + layout.vol_btn.right) * 0.5),
            FlyoutKind::Clock => (layout.clock_btn.left + layout.clock_btn.right) * 0.5,
        };
        let scale = self.dpi / 96.0;
        let anchor_screen_cx = self.win_left_px + (anchor_dip * scale).round() as i32;
        let pill_top_screen_y = self.mon_rect.bottom
            - ((self.pill_height_dip() + PILL_BOTTOM_MARGIN_DIP) * scale).round() as i32;
        if kind == FlyoutKind::Battery {
            self.sync_do_not_disturb_now();
            self.sync_control_states_ui();
        }
        if let Some(ref mut flyout) = self.flyout {
            if kind == FlyoutKind::Settings {
                flyout.set_settings_config(self.config.clone());
                flyout.set_hotkey_conflicts(
                    self.screenshot_hotkey_conflict,
                    self.clipboard_hotkey_conflict,
                );
                flyout.set_update_snapshot(updater::get_snapshot());
            }
            flyout.toggle(
                kind,
                FlyoutAnchorEdge::Bottom,
                anchor_screen_cx,
                pill_top_screen_y,
                self.mon_rect,
                self.dpi,
            );
        }
    }

    fn on_mbutton_up(&mut self, x: f32, y: f32) {
        match self.hit_test(x, y) {
            Some(HitZone::App(idx)) => {
                let mut mid_launch: Option<(PathBuf, bool, String)> = None;
                if let Some(app) = self.apps.get_mut(idx) {
                    if let Some(ref path) = app.launch_path {
                        app.bounce_t = 1.0;
                        app.bounce_launch = !app.is_folder;
                        let live = app_vault::resolve_live_path(path);
                        mid_launch = Some((live, app.is_folder, app.name.clone()));
                    }
                }
                if let Some((live, is_folder, name)) = mid_launch {
                    self.begin_pending_launch_focus(is_folder, if is_folder { Some(&name) } else { None });
                    launch_dock_entry_path(&live);
                    self.start_anim_timer();
                }
            }
            Some(HitZone::Finder) => {
                self.finder_bounce_t = 1.0;
                self.finder_bounce_launch = true;
                self.begin_pending_launch_focus(true, None);
                launch_finder_window(None);
                self.start_anim_timer();
            }
            Some(HitZone::PinnedTray(idx)) => {
                if let Some(pin_key) = self.pinned_tray_icons.get(idx).map(|it| it.pin_key.clone()) {
                    self.config.toggle_tray_pin(&pin_key);
                    self.refresh_tray_icons();
                }
            }
            Some(HitZone::Volume) => {
                system_status::toggle_master_mute();
                self.status = system_status::query_system_status();
                self.render_frame();
            }
            _ => {}
        }
    }

    fn on_mouse_wheel(&mut self, delta: i16) {
        if self.hover == Some(HitZone::Volume) {
            let step = if delta > 0 { 4 } else { -4 };
            system_status::adjust_master_volume(step);
            self.status = system_status::query_system_status();
            self.render_frame();
        }
    }

    fn on_rbutton_down(&mut self, x: f32, y: f32) {
        if let Some(HitZone::PinnedTray(idx)) = self.hit_test(x, y) {
            self.send_pinned_tray_event(idx, TrayMouseEvent::RightDown);
        }
    }

    fn on_rbutton_up(&mut self, x: f32, y: f32) {
        self.hide_preview();
        let zone = self.hit_test(x, y);
        // Right-clicking a pinned tray icon directly on the Dock opens THAT app's authentic native tray menu!
        if let Some(HitZone::PinnedTray(idx)) = zone {
            self.send_pinned_tray_event(idx, TrayMouseEvent::RightUp);
            return;
        }
        if let Some(ref mut f) = self.flyout {
            f.hide_immediately();
        }
        let mut pt = POINT::default();
        let _ = unsafe { GetCursorPos(&mut pt) };

        if matches!(zone, Some(HitZone::LaunchpadDivider | HitZone::TrashDivider)) {
            let is_launchpad = zone == Some(HitZone::LaunchpadDivider);
            let items = vec![MenuItem::danger(402, "删除此竖条")];
            self.pending_menu_ctx = PendingContextMenu::BuiltinDivider { is_launchpad };
            self.menu_open = true;
            if let Some(ref mut cm) = self.context_menu {
                cm.show(
                    items,
                    pt,
                    self.mon_rect,
                    self.dpi,
                    false,
                    self.panel_light_theme,
                );
            }
            return;
        }

        if let Some(HitZone::Finder) = zone {
            let mut items = vec![
                MenuItem::action(311, "打开新窗口"),
                MenuItem::action(312, "打开此电脑"),
                MenuItem::action(313, "打开下载文件夹"),
                MenuItem::action(314, "打开桌面文件夹"),
            ];
            if !self.finder_windows.is_empty() {
                items.push(MenuItem::Separator);
                let close_label = if self.finder_windows.len() > 1 {
                    format!("关闭全部窗口 ({})", self.finder_windows.len())
                } else {
                    "关闭窗口".to_string()
                };
                items.push(MenuItem::danger(315, close_label));
            }
            items.push(MenuItem::Separator);
            items.push(MenuItem::action(316, "从软件坞隐藏访达"));
            self.pending_menu_ctx = PendingContextMenu::Finder;
            self.menu_open = true;
            if let Some(ref mut cm) = self.context_menu {
                cm.show(
                    items,
                    pt,
                    self.mon_rect,
                    self.dpi,
                    false,
                    self.panel_light_theme,
                );
            }
            return;
        }

        if let Some(HitZone::Trash) = zone {
            self.refresh_trash_status();
            let mut items = vec![MenuItem::action(301, "打开废纸篓")];
            if !self.trash_status.is_empty() {
                items.push(MenuItem::danger(
                    302,
                    format!(
                        "清空废纸篓（{} 项 · {}）",
                        self.trash_status.item_count,
                        system_status::format_bytes_human(self.trash_status.total_bytes)
                    ),
                ));
            }
            items.push(MenuItem::Separator);
            items.push(MenuItem::action(303, "从软件坞隐藏废纸篓"));
            self.pending_menu_ctx = PendingContextMenu::Trash;
            self.menu_open = true;
            if let Some(ref mut cm) = self.context_menu {
                cm.show(
                    items,
                    pt,
                    self.mon_rect,
                    self.dpi,
                    false,
                    self.panel_light_theme,
                );
            }
            return;
        }

        if let Some(HitZone::App(idx)) = zone {
            if let Some(app) = self.apps.get(idx).cloned() {
                if app.is_separator {
                    let items = vec![MenuItem::danger(401, "删除此分类竖条")];
                    self.pending_menu_ctx = PendingContextMenu::Separator {
                        match_key: app.key,
                    };
                    self.menu_open = true;
                    if let Some(ref mut cm) = self.context_menu {
                        cm.show(
                            items,
                            pt,
                            self.mon_rect,
                            self.dpi,
                            false,
                            self.panel_light_theme,
                        );
                    }
                    return;
                }
                let pinned_idx = self.pinned_cfg_idx_of_app(idx);
                let in_tray_only =
                    app.windows.is_empty() && self.find_matching_tray_icon(&app).is_some();
                let mut items = Vec::new();
                if in_tray_only {
                    items.push(MenuItem::action(107, "显示主窗口"));
                }
                if app.launch_path.is_some() {
                    items.push(MenuItem::action(
                        101,
                        if app.is_folder {
                            "在资源管理器中打开"
                        } else {
                            "打开新窗口"
                        },
                    ));
                }
                if pinned_idx.is_some() {
                    items.push(MenuItem::Separator);
                    items.push(MenuItem::action(105, "在左侧插入分类竖条"));
                    items.push(MenuItem::action(106, "在右侧插入分类竖条"));
                }
                if app.pinned {
                    items.push(MenuItem::action(102, "从软件坞取消固定"));
                } else if app.launch_path.is_some() {
                    items.push(MenuItem::action(103, "固定到软件坞"));
                }
                if !app.windows.is_empty() {
                    items.push(MenuItem::Separator);
                    items.push(MenuItem::danger(
                        104,
                        if app.windows.len() > 1 {
                            "关闭全部窗口"
                        } else {
                            "关闭窗口"
                        },
                    ));
                }
                if !items.is_empty() {
                    self.pending_menu_ctx = PendingContextMenu::App { app, pinned_idx };
                    self.menu_open = true;
                    if let Some(ref mut cm) = self.context_menu {
                        cm.show(
                            items,
                            pt,
                            self.mon_rect,
                            self.dpi,
                            false,
                            self.panel_light_theme,
                        );
                    }
                    return;
                }
            }
        }

        self.open_global_context_menu(false, Some(x), None, None);
    }

    fn open_global_context_menu(
        &mut self,
        from_top_bar: bool,
        click_x_dip: Option<f32>,
        active_app_ctx: Option<(String, Option<String>)>,
        anchor_mon: Option<(RECT, f32)>,
    ) {
        if let Some(ref mut f) = self.flyout {
            f.hide_immediately();
        }
        let mut pt = POINT::default();
        let _ = unsafe { GetCursorPos(&mut pt) };

        let mut items = Vec::new();
        if let Some(ver) = updater::get_snapshot().available_version() {
            items.push(MenuItem::action_with_trailing(
                219,
                format!("发现新版本 v{} · 立即更新", ver),
                "↓",
            ));
            items.push(MenuItem::Separator);
        }
        items.push(MenuItem::action(201, "打开 DeskPad 启动台"));
        items.push(MenuItem::action_with_trailing(
            223,
            "区域截图 / 贴图",
            self.config.screenshot_hotkey.display_label(),
        ));
        items.push(MenuItem::action_with_trailing(
            224,
            "剪贴板历史",
            self.config.clipboard_hotkey.display_label(),
        ));
        items.push(MenuItem::Separator);
        items.push(MenuItem::action(216, "添加文件夹到软件坞..."));
        items.push(MenuItem::action(217, "添加分类竖条"));
        if !self.config.show_launchpad_divider || !self.config.show_trash_divider {
            items.push(MenuItem::action(218, "恢复默认分隔竖条"));
        }
        items.push(MenuItem::action(220, "从系统任务栏克隆固定应用"));
        if DockConfig::has_pre_clone_backup() {
            items.push(MenuItem::action(221, "还原克隆前的软件坞备份"));
        }
        items.push(MenuItem::action_with_trailing(215, "偏好设置...", "›"));
        if from_top_bar {
            items.push(MenuItem::toggle(
                222,
                "顶栏显示 CPU / 内存 / GPU 占用",
                self.config.top_bar_show_perf_monitor,
            ));
        }
        items.push(MenuItem::Separator);
        items.push(MenuItem::action(205, "收纳桌面应用到启动台"));
        items.push(MenuItem::action(206, "还原桌面应用图标"));

        let mut toggle_game_exe: Option<String> = None;
        if let Some((label, Some(exe))) = active_app_ctx {
            if !exe.is_empty() {
                let blacklisted = self.config.is_game_blacklisted(&exe);
                let txt = if blacklisted {
                    format!("将「{}」移出游戏免打扰", label)
                } else {
                    format!("将「{}」加入游戏免打扰", label)
                };
                items.push(MenuItem::Separator);
                items.push(MenuItem::toggle(213, txt, blacklisted));
                toggle_game_exe = Some(exe);
            }
        }

        items.push(MenuItem::Separator);
        items.push(MenuItem::action(207, "电源与性能方案"));
        items.push(MenuItem::action(208, "任务管理器"));
        items.push(MenuItem::Separator);
        items.push(MenuItem::danger(209, "退出 DeskPad（并恢复原生任务栏）"));

        let (ctx_mon, ctx_dpi) = anchor_mon.unwrap_or((self.mon_rect, self.dpi));
        self.pending_menu_ctx = PendingContextMenu::Global {
            from_top_bar,
            click_x_dip,
            toggle_game_exe,
            anchor_mon,
        };
        self.menu_open = true;
        if let Some(ref mut cm) = self.context_menu {
            cm.show(
                items,
                pt,
                ctx_mon,
                ctx_dpi,
                from_top_bar,
                self.panel_light_theme,
            );
        }
    }

    fn handle_context_menu_cmd(&mut self, cmd: u32) {
        let ctx = std::mem::replace(&mut self.pending_menu_ctx, PendingContextMenu::None);
        self.menu_open = false;
        self.leave_since = None;
        self.last_frame = Instant::now();

        match ctx {
            PendingContextMenu::App { app, pinned_idx } => match cmd {
                107 => {
                    let woken = if let Some(tray) = self.find_matching_tray_icon(&app).cloned() {
                        self.wake_app_from_tray(&tray, self.mon_rect) == TrayClickResult::Sent
                    } else {
                        false
                    };
                    if !woken {
                        if let Some(ref p) = app.launch_path {
                            let live = app_vault::resolve_live_path(p);
                            self.begin_pending_launch_focus(
                                app.is_folder,
                                if app.is_folder { Some(&app.name) } else { None },
                            );
                            launch_dock_entry_path(&live);
                        }
                    }
                }
                101 => {
                    if let Some(ref p) = app.launch_path {
                        let live = app_vault::resolve_live_path(p);
                        self.begin_pending_launch_focus(
                            app.is_folder,
                            if app.is_folder { Some(&app.name) } else { None },
                        );
                        launch_dock_entry_path(&live);
                    }
                }
                102 => {
                    self.config.unpin_app(&app.key);
                    self.refresh_running_apps();
                }
                103 => {
                    if let Some(pinned_app) = pinned_app_from_dock_entry(&app) {
                        let insert_idx = self.left_pinned_len();
                        self.config.insert_pinned_app_at(insert_idx, pinned_app);
                        self.refresh_running_apps();
                    }
                }
                104 => {
                    for w in &app.windows {
                        window_tracker::close_window(w.hwnd);
                    }
                }
                105 => {
                    if let Some(idx) = pinned_idx {
                        self.config.insert_divider_at(idx);
                        self.refresh_running_apps();
                        if self.vis == DockVisibility::Shown {
                            self.request_render();
                        }
                    }
                }
                106 => {
                    if let Some(idx) = pinned_idx {
                        self.config.insert_divider_at(idx + 1);
                        self.refresh_running_apps();
                        if self.vis == DockVisibility::Shown {
                            self.request_render();
                        }
                    }
                }
                _ => {}
            },
            PendingContextMenu::Separator { match_key } => {
                if cmd == 401 {
                    self.config.unpin_app(&match_key);
                    self.refresh_running_apps();
                    if self.vis == DockVisibility::Shown {
                        self.request_render();
                    }
                }
            }
            PendingContextMenu::BuiltinDivider { is_launchpad } => {
                if cmd == 402 {
                    if is_launchpad {
                        self.config.show_launchpad_divider = false;
                    } else {
                        self.config.show_trash_divider = false;
                    }
                    self.config.save();
                    self.update_dock_window_geometry();
                    if self.vis == DockVisibility::Shown {
                        self.request_render();
                    }
                }
            }
            PendingContextMenu::Finder => match cmd {
                311 => {
                    self.finder_bounce_t = 1.0;
                    self.finder_bounce_launch = true;
                    self.begin_pending_launch_focus(true, None);
                    launch_finder_window(None);
                    self.start_anim_timer();
                }
                312 => {
                    self.finder_bounce_t = 1.0;
                    self.finder_bounce_launch = true;
                    self.begin_pending_launch_focus(true, Some("此电脑"));
                    launch_finder_window(Some("shell:MyComputerFolder"));
                    self.start_anim_timer();
                }
                313 => {
                    self.finder_bounce_t = 1.0;
                    self.finder_bounce_launch = true;
                    self.begin_pending_launch_focus(true, Some("下载"));
                    launch_finder_window(Some("shell:Downloads"));
                    self.start_anim_timer();
                }
                314 => {
                    self.finder_bounce_t = 1.0;
                    self.finder_bounce_launch = true;
                    self.begin_pending_launch_focus(true, Some("桌面"));
                    launch_finder_window(Some("shell:Desktop"));
                    self.start_anim_timer();
                }
                315 => {
                    let wins = self.finder_windows.clone();
                    for w in wins {
                        window_tracker::close_window(w.hwnd);
                    }
                }
                316 => {
                    self.set_show_dock_finder(false);
                }
                _ => {}
            },
            PendingContextMenu::Trash => match cmd {
                301 => {
                    self.trash_bounce_t = 1.0;
                    self.begin_pending_launch_focus(true, Some("回收站"));
                    system_status::open_recycle_bin();
                    self.start_anim_timer();
                }
                302 => {
                    self.trash_bounce_t = 1.0;
                    system_status::empty_recycle_bin_async(self.dock_hwnd, WM_TRASH_UPDATED);
                    self.start_anim_timer();
                }
                303 => {
                    self.set_show_dock_trash(false);
                }
                _ => {}
            },
            PendingContextMenu::Global {
                from_top_bar,
                click_x_dip,
                toggle_game_exe,
                anchor_mon,
            } => unsafe {
                match cmd {
                    201 => {
                        let _ = PostMessageW(self.ipc_hwnd, WM_DESKPAD_TOGGLE, WPARAM(0), LPARAM(0));
                    }
                    223 => {
                        let _ = PostMessageW(
                            self.ipc_hwnd,
                            WM_DESKPAD_START_SCREENSHOT,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                    224 => {
                        let _ = PostMessageW(
                            self.ipc_hwnd,
                            WM_DESKPAD_TOGGLE_CLIPBOARD,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                    217 => {
                        let insert_idx = if let Some(cx) = click_x_dip {
                            let layout = self.compute_layout(0.0);
                            self.pinned_insert_idx_for_x_dip(cx, &layout)
                        } else {
                            self.left_pinned_len()
                        };
                        self.config.insert_divider_at(insert_idx);
                        self.refresh_running_apps();
                        if self.vis == DockVisibility::Shown {
                            self.request_render();
                        }
                    }
                    218 => {
                        self.config.show_launchpad_divider = true;
                        self.config.show_trash_divider = true;
                        self.config.save();
                        self.update_dock_window_geometry();
                        if self.vis == DockVisibility::Shown {
                            self.request_render();
                        }
                    }
                    216 => {
                        let slot = Arc::clone(&self.picked_folder_slot);
                        let raw_hwnd = self.dock_hwnd.0 as isize;
                        std::thread::spawn(move || {
                            let _com = ComGuard::init_sta();
                            if let Some(folder) = system_status::pick_folder_dialog() {
                                if let Ok(mut g) = slot.lock() {
                                    *g = Some(folder);
                                }
                                let _ = PostMessageW(
                                    HWND(raw_hwnd as *mut _),
                                    WM_FOLDER_PICKED,
                                    WPARAM(0),
                                    LPARAM(0),
                                );
                            }
                        });
                    }
                    219 => {
                        updater::download_and_install_async(self.dock_hwnd);
                        if let Some(ref mut f) = self.flyout {
                            f.select_settings_system_tab();
                        }
                        self.open_settings_panel();
                    }
                    220 => {
                        self.clone_windows_taskbar_into_dock();
                    }
                    221 => {
                        self.restore_dock_pin_backup();
                    }
                    222 => {
                        let next = !self.config.top_bar_show_perf_monitor;
                        self.set_top_bar_show_perf_monitor(next);
                        if let Some(ref mut f) = self.flyout {
                            f.set_settings_config(self.config.clone());
                        }
                    }
                    215 => {
                        let (ctx_mon, ctx_dpi) = anchor_mon.unwrap_or((self.mon_rect, self.dpi));
                        let bar_y = self.top_bar_bottom_for_monitor(ctx_mon, ctx_dpi);
                        if from_top_bar {
                            if let Some(ref mut f) = self.flyout {
                                f.set_settings_config(self.config.clone());
                                f.set_hotkey_conflicts(
                                    self.screenshot_hotkey_conflict,
                                    self.clipboard_hotkey_conflict,
                                );
                                f.set_update_snapshot(updater::get_snapshot());
                                let cx = (ctx_mon.left + ctx_mon.right) / 2;
                                f.open(
                                    FlyoutKind::Settings,
                                    FlyoutAnchorEdge::Top,
                                    cx,
                                    bar_y,
                                    ctx_mon,
                                    ctx_dpi,
                                );
                            }
                        } else {
                            self.open_status_flyout(FlyoutKind::Settings);
                        }
                    }
                    213 => {
                        if let Some(exe) = toggle_game_exe {
                            self.config.toggle_game_blacklist(&exe);
                            self.sync_top_bar_live_state();
                        }
                    }
                    205 => {
                        let _ = PostMessageW(self.ipc_hwnd, WM_DESKPAD_COLLECT, WPARAM(0), LPARAM(0));
                    }
                    206 => {
                        let _ = PostMessageW(self.ipc_hwnd, WM_DESKPAD_RESTORE, WPARAM(0), LPARAM(0));
                    }
                    207 => {
                        self.sync_do_not_disturb_now();
                        self.sync_control_states_ui();
                        if from_top_bar {
                            let (ctx_mon, ctx_dpi) =
                                anchor_mon.unwrap_or((self.mon_rect, self.dpi));
                            let bottom_y = self.top_bar_bottom_for_monitor(ctx_mon, ctx_dpi);
                            let cx = ctx_mon.right - (180.0 * (ctx_dpi / 96.0)).round() as i32;
                            if let Some(ref mut flyout) = self.flyout {
                                flyout.toggle(
                                    FlyoutKind::Battery,
                                    FlyoutAnchorEdge::Top,
                                    cx,
                                    bottom_y,
                                    ctx_mon,
                                    ctx_dpi,
                                );
                            }
                        } else {
                            self.open_status_flyout(FlyoutKind::Battery);
                        }
                    }
                    208 => {
                        self.begin_pending_launch_focus(false, None);
                        shortcuts::launch_shortcut(std::path::Path::new("taskmgr.exe"), false);
                    }
                    209 => {
                        let _ = PostMessageW(self.ipc_hwnd, WM_DESKPAD_QUIT, WPARAM(0), LPARAM(0));
                    }
                    _ => {}
                }
            },
            PendingContextMenu::None => {}
        }
    }

    fn handle_settings_actions(&mut self) {
        let actions = self
            .flyout
            .as_ref()
            .map(|f| f.take_settings_actions())
            .unwrap_or_default();
        for act in actions {
            match act {
                SettingsAction::SetThemeMode(mode) => {
                    self.config.theme_mode = mode;
                    self.config.save();
                    self.sync_adaptive_theme();
                }
                SettingsAction::ToggleTopBar => {
                    self.set_top_bar_enabled(!self.config.top_bar_enabled);
                }
                SettingsAction::ToggleTopBarAutoHideFullscreen => {
                    self.set_top_bar_auto_hide_in_fullscreen(
                        !self.config.top_bar_auto_hide_in_fullscreen,
                    );
                }
                SettingsAction::ToggleTopBarPerfMonitor => {
                    self.set_top_bar_show_perf_monitor(!self.config.top_bar_show_perf_monitor);
                }
                SettingsAction::ToggleDockAutoHide => {
                    self.set_auto_hide(!self.config.auto_hide);
                }
                SettingsAction::ToggleDockAlwaysOnDesktop => {
                    self.set_always_on_desktop(!self.config.dock_always_on_desktop);
                }
                SettingsAction::ToggleBatterySaverFps => {
                    self.config.battery_saver_dock_fps = !self.config.battery_saver_dock_fps;
                    self.config.save();
                    self.sync_power_saver_mode();
                }
                SettingsAction::ToggleMultiMonitorTopBar => {
                    self.set_multi_monitor_top_bar(!self.config.multi_monitor_top_bar);
                }
                SettingsAction::ToggleDockFollowCursorMonitor => {
                    self.set_dock_follow_cursor_monitor(!self.config.dock_follow_cursor_monitor);
                }
                SettingsAction::ToggleWinKeyLaunchpad => {
                    self.set_win_key_launchpad(!self.config.win_key_launchpad);
                }
                SettingsAction::ToggleHideNativeTaskbar => {
                    self.set_hide_native_taskbar(!self.config.hide_native_taskbar);
                }
                SettingsAction::ToggleShowDockFinder => {
                    self.set_show_dock_finder(!self.config.show_dock_finder);
                }
                SettingsAction::ToggleShowDockTrash => {
                    self.set_show_dock_trash(!self.config.show_dock_trash);
                }
                SettingsAction::ToggleSpotlightHotkey => {
                    self.config.spotlight_hotkey_enabled = !self.config.spotlight_hotkey_enabled;
                    self.config.save();
                    self.sync_spotlight_hotkey();
                }
                SettingsAction::ToggleClipboardEnabled => {
                    self.config.clipboard_enabled = !self.config.clipboard_enabled;
                    self.config.save();
                }
                SettingsAction::SetScreenshotHotkey(spec) => {
                    self.config.screenshot_hotkey = spec;
                    self.config.save();
                    self.sync_custom_hotkeys();
                }
                SettingsAction::SetClipboardHotkey(spec) => {
                    self.config.clipboard_hotkey = spec;
                    self.config.save();
                    self.sync_custom_hotkeys();
                }
                SettingsAction::SetHotkeyRecording(paused) => {
                    self.hotkey_recording_paused = paused;
                    self.sync_spotlight_hotkey();
                }
                SettingsAction::CycleClipboardRetention => {
                    let next_days = crate::dock_config::next_clipboard_retention_days(
                        self.config.clipboard_retention_days,
                    );
                    self.config.clipboard_retention_days = next_days;
                    self.config.save();
                    unsafe {
                        let _ = PostMessageW(
                            self.ipc_hwnd,
                            WM_DESKPAD_SYNC_CLIPBOARD_CFG,
                            WPARAM(next_days as usize),
                            LPARAM(0),
                        );
                    }
                }
                SettingsAction::LaunchScreenshotNow => unsafe {
                    let _ = PostMessageW(
                        self.ipc_hwnd,
                        WM_DESKPAD_START_SCREENSHOT,
                        WPARAM(0),
                        LPARAM(0),
                    );
                },
                SettingsAction::OpenClipboardNow => unsafe {
                    let _ = PostMessageW(
                        self.ipc_hwnd,
                        WM_DESKPAD_TOGGLE_CLIPBOARD,
                        WPARAM(0),
                        LPARAM(0),
                    );
                },
                SettingsAction::ToggleAutoUpdate => {
                    self.config.auto_update_enabled = !self.config.auto_update_enabled;
                    self.config.save();
                    if self.config.auto_update_enabled && self.last_auto_update_check.is_none() {
                        self.last_auto_update_check = Some(Instant::now());
                        updater::check_for_updates_async(self.dock_hwnd, true);
                    }
                }
                SettingsAction::TriggerUpdateAction => {
                    self.last_auto_update_check = Some(Instant::now());
                    updater::download_and_install_async(self.dock_hwnd);
                }
                SettingsAction::OpenLogsFolder => {
                    self.begin_pending_launch_focus(true, Some("Logs"));
                    crate::logger::open_logs_folder();
                }
                SettingsAction::CloneWindowsTaskbar => {
                    self.clone_windows_taskbar_into_dock();
                }
                SettingsAction::RestoreDockPinBackup => {
                    self.restore_dock_pin_backup();
                }
                SettingsAction::CycleHotCorner(corner_id) => {
                    match corner_id {
                        0 => {
                            self.config.hot_corners.top_left =
                                self.config.hot_corners.top_left.next();
                        }
                        1 => {
                            self.config.hot_corners.top_right =
                                self.config.hot_corners.top_right.next();
                        }
                        2 => {
                            self.config.hot_corners.bottom_left =
                                self.config.hot_corners.bottom_left.next();
                        }
                        _ => {
                            self.config.hot_corners.bottom_right =
                                self.config.hot_corners.bottom_right.next();
                        }
                    }
                    self.config.save();
                }
                SettingsAction::ToggleKeepAwake => {
                    self.toggle_keep_awake();
                }
                SettingsAction::ToggleDoNotDisturb => {
                    self.toggle_do_not_disturb();
                }
                SettingsAction::SetDockIconSize(sz) => {
                    self.config.dock_icon_size_dip = sz.clamp(30.0, 50.0);
                    self.config.save();
                    self.update_dock_window_geometry();
                    if self.vis == DockVisibility::Shown {
                        self.render_frame();
                    }
                }
                SettingsAction::RemoveGameBlacklist(exe) => {
                    self.config.game_fullscreen_blacklist.retain(|e| e != &exe);
                    self.config.save();
                    self.sync_top_bar_live_state();
                }
            }
        }
        if let Some(ref mut f) = self.flyout {
            f.set_settings_config(self.config.clone());
        }
    }

    fn clone_windows_taskbar_into_dock(&mut self) {
        let (msg, is_err) = match self.config.clone_from_windows_taskbar() {
            Ok(stats) if stats.added > 0 => {
                self.resolved_icon_paths.clear();
                self.resolved_aumids.clear();
                self.refresh_running_apps();
                self.update_dock_window_geometry();
                if self.vis == DockVisibility::Shown {
                    self.request_render();
                }
                let text = if stats.skipped > 0 {
                    format!("已合并导入 {} 项（保留 {} 项已有）", stats.added, stats.skipped)
                } else {
                    format!("已导入 {} 项（已保留原有图标）", stats.added)
                };
                (text, false)
            }
            Ok(_) => ("任务栏固定应用均已在软件坞中".to_string(), false),
            Err(e) => (e, true),
        };
        if let Some(ref mut f) = self.flyout {
            f.set_settings_config(self.config.clone());
            f.set_pin_clone_notice(msg, is_err);
        }
    }

    fn restore_dock_pin_backup(&mut self) {
        let (msg, is_err) = match self.config.restore_pre_clone_backup() {
            Ok(n) => {
                self.resolved_icon_paths.clear();
                self.resolved_aumids.clear();
                self.refresh_running_apps();
                self.update_dock_window_geometry();
                if self.vis == DockVisibility::Shown {
                    self.request_render();
                }
                (format!("已还原原软件坞备份（{} 项）", n), false)
            }
            Err(e) => (e, true),
        };
        if let Some(ref mut f) = self.flyout {
            f.set_settings_config(self.config.clone());
            f.set_pin_clone_notice(msg, is_err);
        }
    }

    /// Opens real-time GPU DWM Thumbnail preview popup (`DwmRegisterThumbnail`) above a running Dock app!
    /// Uses native Windows 11 Acrylic + Direct2D/DirectWrite card chrome and supports up to 6 live windows.
    fn show_preview_for_app(&mut self, app_idx: usize, anchor_cx_dip: f32) {
        let Some(app) = self.apps.get(app_idx).cloned() else {
            self.hide_preview();
            return;
        };
        self.show_preview_for_windows(app.key, &app.name, &app.windows, anchor_cx_dip);
    }

    fn show_preview_for_windows(
        &mut self,
        app_key: String,
        app_name: &str,
        windows: &[TrackedWindow],
        anchor_cx_dip: f32,
    ) {
        self.hide_preview();
        if windows.is_empty() {
            return;
        }
        let scale = self.dpi / 96.0;
        let count = windows.len().min(6);
        let mon_w = (self.mon_rect.right - self.mon_rect.left - 32).max(240);
        let pad = (10.0 * scale).round() as i32;
        let max_card_w = ((mon_w - pad * (count as i32 + 1)) / count as i32).max((140.0 * scale) as i32);
        let card_w = ((218.0 * scale).round() as i32).min(max_card_w);
        let card_h = ((card_w as f32 * 0.66).round() as i32).clamp((118.0 * scale) as i32, (148.0 * scale) as i32);
        let title_h = (30.0 * scale).round() as i32;

        let popup_w = count as i32 * card_w + (count as i32 + 1) * pad;
        let popup_h = card_h + pad * 2;
        let anchor_screen_x = self.win_left_px + (anchor_cx_dip * scale) as i32;
        let popup_x = (anchor_screen_x - popup_w / 2).clamp(
            self.mon_rect.left + 8,
            (self.mon_rect.right - popup_w - 8).max(self.mon_rect.left + 8),
        );
        let pill_top_screen = self.mon_rect.bottom
            - ((self.pill_height_dip() + PILL_BOTTOM_MARGIN_DIP) * scale) as i32;
        let popup_y = pill_top_screen - popup_h - (10.0 * scale) as i32;

        unsafe {
            apply_preview_acrylic(self.preview.hwnd, self.preview.is_light);
            let _ = SetWindowPos(
                self.preview.hwnd,
                HWND_TOPMOST,
                popup_x,
                popup_y,
                popup_w,
                popup_h,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(self.preview.hwnd, SW_SHOWNOACTIVATE);

            let mut cards = Vec::new();
            for (i, w) in windows.iter().take(count).enumerate() {
                let cx = pad + i as i32 * (card_w + pad);
                let cy = pad;
                let card_rect = RECT {
                    left: cx,
                    top: cy,
                    right: cx + card_w,
                    bottom: cy + card_h,
                };
                let close_s = (20.0 * scale).round() as i32;
                let close_rect = RECT {
                    left: card_rect.right - close_s - (5.0 * scale).round() as i32,
                    top: card_rect.top + (5.0 * scale).round() as i32,
                    right: card_rect.right - (5.0 * scale).round() as i32,
                    bottom: card_rect.top + (5.0 * scale).round() as i32 + close_s,
                };

                let thumb_avail = RECT {
                    left: card_rect.left + (6.0 * scale).round() as i32,
                    top: card_rect.top + title_h,
                    right: card_rect.right - (6.0 * scale).round() as i32,
                    bottom: card_rect.bottom - (6.0 * scale).round() as i32,
                };

                let mut thumb_id: isize = 0;
                let mut minimized_fallback = false;
                if let Ok(id) = DwmRegisterThumbnail(self.preview.hwnd, w.hwnd) {
                    let src_sz = DwmQueryThumbnailSourceSize(id).unwrap_or(SIZE { cx: 0, cy: 0 });
                    if src_sz.cx > 24 && src_sz.cy > 24 {
                        thumb_id = id;
                        let dest = fit_aspect_rect(thumb_avail, src_sz.cx, src_sz.cy);
                        let props = DWM_THUMBNAIL_PROPERTIES {
                            dwFlags: DWM_TNP_RECTDESTINATION
                                | DWM_TNP_VISIBLE
                                | DWM_TNP_OPACITY
                                | DWM_TNP_SOURCECLIENTAREAONLY,
                            rcDestination: dest,
                            opacity: 255,
                            fVisible: true.into(),
                            fSourceClientAreaOnly: false.into(),
                            ..Default::default()
                        };
                        let _ = DwmUpdateThumbnailProperties(id, &props);
                    } else {
                        let _ = DwmUnregisterThumbnail(id);
                        minimized_fallback = true;
                    }
                } else {
                    minimized_fallback = IsIconic(w.hwnd).as_bool();
                }

                cards.push(PreviewCard {
                    hwnd: w.hwnd,
                    title: if w.title.trim().is_empty() {
                        app_name.to_string()
                    } else {
                        w.title.clone()
                    },
                    thumb: thumb_id,
                    minimized_fallback,
                    card_rect,
                    thumb_rect: thumb_avail,
                    close_rect,
                });
            }

            self.preview.app_key = app_key;
            self.preview.cards = cards;
            self.preview.hovered_card = None;
            self.preview.hovered_close = None;
            self.preview.visible = true;
            let _ = windows::Win32::Graphics::Gdi::InvalidateRect(self.preview.hwnd, None, false);
        }
    }

    fn hide_preview(&mut self) {
        if !self.preview.visible && self.preview.cards.is_empty() {
            return;
        }
        unsafe {
            for c in self.preview.cards.drain(..) {
                if c.thumb != 0 {
                    let _ = DwmUnregisterThumbnail(c.thumb);
                }
            }
            let _ = ShowWindow(self.preview.hwnd, SW_HIDE);
        }
        self.preview.visible = false;
        self.preview.app_key.clear();
        self.preview.hovered_card = None;
        self.preview.hovered_close = None;
    }

    fn cursor_near_bottom_edge(&self) -> bool {
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return false;
        }
        point_in_bottom_trigger_strip(pt, self.mon_rect)
    }

    fn cursor_in_dock_or_preview_cushion(&self) -> bool {
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return false;
        }
        if point_in_dock_keep_alive_zone(
            pt,
            self.mon_rect,
            self.win_left_px,
            self.renderer.width_px as i32,
            self.pill_height_dip(),
            self.dpi,
        ) {
            return true;
        }
        self.cursor_in_preview_window()
    }

    fn cursor_in_preview_window(&self) -> bool {
        if !self.preview.visible {
            return false;
        }
        let mut pt = POINT::default();
        let mut rc = RECT::default();
        unsafe {
            if GetCursorPos(&mut pt).is_err()
                || windows::Win32::UI::WindowsAndMessaging::GetWindowRect(self.preview.hwnd, &mut rc)
                    .is_err()
            {
                return false;
            }
        }
        pt.x >= rc.left - 12 && pt.x <= rc.right + 12 && pt.y >= rc.top - 12 && pt.y <= rc.bottom + 24
    }

    fn dip_from_lparam(&self, lparam: LPARAM) -> (f32, f32) {
        let px = (lparam.0 & 0xFFFF) as i16 as f32;
        let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
        let s = 96.0 / self.dpi;
        (px * s, py * s)
    }

    fn paint_preview(&self) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.preview.hwnd, &mut ps);
            let mut client = RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(
                self.preview.hwnd,
                &mut client,
            );
            let w = (client.right - client.left).max(1);
            let h = (client.bottom - client.top).max(1);

            if let Some(ref dc_rt) = self.preview.dc_target {
                let mem_dc = CreateCompatibleDC(hdc);
                if !mem_dc.is_invalid() {
                    let bmi = BITMAPINFO {
                        bmiHeader: BITMAPINFOHEADER {
                            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                            biWidth: w,
                            biHeight: -h,
                            biPlanes: 1,
                            biBitCount: 32,
                            biCompression: BI_RGB.0,
                            ..Default::default()
                        },
                        ..Default::default()
                    };
                    let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
                    if let Ok(hbmp) =
                        CreateDIBSection(mem_dc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0)
                    {
                        let old = SelectObject(mem_dc, hbmp);
                        if !bits.is_null() {
                            std::ptr::write_bytes(bits as *mut u8, 0, (w as usize) * (h as usize) * 4);
                        }
                        if dc_rt.BindDC(mem_dc, &client).is_ok() {
                            let scale = self.dpi / 96.0;
                            dc_rt.SetDpi(self.dpi, self.dpi);
                            dc_rt.BeginDraw();
                            dc_rt.Clear(Some(&rgba(0.0, 0.0, 0.0, 0.0)));

                            let light = self.preview.is_light;
                            let ink = if light {
                                rgba(0.10, 0.12, 0.16, 0.94)
                            } else {
                                rgba(0.96, 0.97, 1.0, 0.94)
                            };
                            let sub_ink = if light {
                                rgba(0.24, 0.27, 0.34, 0.72)
                            } else {
                                rgba(0.84, 0.87, 0.94, 0.72)
                            };
                            let card_idle = if light {
                                rgba(0.06, 0.08, 0.12, 0.06)
                            } else {
                                rgba(1.0, 1.0, 1.0, 0.07)
                            };
                            let card_hov = if light {
                                rgba(0.06, 0.08, 0.12, 0.13)
                            } else {
                                rgba(1.0, 1.0, 1.0, 0.15)
                            };
                            let card_border = if light {
                                rgba(0.06, 0.08, 0.12, 0.14)
                            } else {
                                rgba(1.0, 1.0, 1.0, 0.16)
                            };
                            let card_border_hov = if light {
                                rgba(0.16, 0.44, 0.92, 0.55)
                            } else {
                                rgba(0.45, 0.74, 1.0, 0.55)
                            };

                            if let (Ok(b_ink), Ok(b_sub), Ok(b_idle), Ok(b_hov), Ok(b_bd), Ok(b_bd_h), Ok(b_red), Ok(b_white)) = (
                                dc_rt.CreateSolidColorBrush(&ink, None),
                                dc_rt.CreateSolidColorBrush(&sub_ink, None),
                                dc_rt.CreateSolidColorBrush(&card_idle, None),
                                dc_rt.CreateSolidColorBrush(&card_hov, None),
                                dc_rt.CreateSolidColorBrush(&card_border, None),
                                dc_rt.CreateSolidColorBrush(&card_border_hov, None),
                                dc_rt.CreateSolidColorBrush(&rgba(0.88, 0.24, 0.26, 0.92), None),
                                dc_rt.CreateSolidColorBrush(&rgba(1.0, 1.0, 1.0, 0.98), None),
                            ) {
                                let to_dip = |rc: RECT| -> D2D_RECT_F {
                                    rect(
                                        rc.left as f32 / scale,
                                        rc.top as f32 / scale,
                                        rc.right as f32 / scale,
                                        rc.bottom as f32 / scale,
                                    )
                                };

                                for (i, card) in self.preview.cards.iter().enumerate() {
                                    let hovered = self.preview.hovered_card == Some(i);
                                    let close_hov = self.preview.hovered_close == Some(i);
                                    let cr = to_dip(card.card_rect);
                                    let rr = D2D1_ROUNDED_RECT {
                                        rect: cr,
                                        radiusX: 10.0,
                                        radiusY: 10.0,
                                    };
                                    dc_rt.FillRoundedRectangle(
                                        &rr,
                                        if hovered { &b_hov } else { &b_idle },
                                    );
                                    dc_rt.DrawRoundedRectangle(
                                        &rr,
                                        if hovered { &b_bd_h } else { &b_bd },
                                        1.0,
                                        None,
                                    );

                                    let close_r = to_dip(card.close_rect);
                                    let title_r = rect(
                                        cr.left + 8.0,
                                        cr.top + 3.0,
                                        close_r.left - 4.0,
                                        cr.top + 27.0,
                                    );
                                    let wtitle: Vec<u16> = card.title.encode_utf16().collect();
                                    dc_rt.DrawText(
                                        &wtitle,
                                        &self.preview.fmt_title,
                                        &title_r,
                                        &b_ink,
                                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                                        windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                                    );

                                    if close_hov {
                                        let crr = D2D1_ROUNDED_RECT {
                                            rect: close_r,
                                            radiusX: 6.0,
                                            radiusY: 6.0,
                                        };
                                        dc_rt.FillRoundedRectangle(&crr, &b_red);
                                    }
                                    let x_txt: Vec<u16> = "×".encode_utf16().collect();
                                    dc_rt.DrawText(
                                        &x_txt,
                                        &self.preview.fmt_badge,
                                        &close_r,
                                        if close_hov { &b_white } else { &b_sub },
                                        D2D1_DRAW_TEXT_OPTIONS_CLIP,
                                        windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                                    );

                                    if card.minimized_fallback {
                                        let tr = to_dip(card.thumb_rect);
                                        let badge = rect(
                                            (tr.left + tr.right) * 0.5 - 38.0,
                                            (tr.top + tr.bottom) * 0.5 - 12.0,
                                            (tr.left + tr.right) * 0.5 + 38.0,
                                            (tr.top + tr.bottom) * 0.5 + 12.0,
                                        );
                                        let brr = D2D1_ROUNDED_RECT {
                                            rect: badge,
                                            radiusX: 11.0,
                                            radiusY: 11.0,
                                        };
                                        dc_rt.FillRoundedRectangle(&brr, &b_idle);
                                        dc_rt.DrawRoundedRectangle(&brr, &b_bd, 1.0, None);
                                        let min_txt: Vec<u16> = "已最小化".encode_utf16().collect();
                                        dc_rt.DrawText(
                                            &min_txt,
                                            &self.preview.fmt_badge,
                                            &badge,
                                            &b_sub,
                                            D2D1_DRAW_TEXT_OPTIONS_CLIP,
                                            windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                                        );
                                    }
                                }
                            }
                            let _ = dc_rt.EndDraw(None, None);
                        }
                        let _ = BitBlt(hdc, 0, 0, w, h, mem_dc, 0, 0, SRCCOPY);
                        SelectObject(mem_dc, old);
                        let _ = DeleteObject(hbmp);
                    }
                    let _ = DeleteDC(mem_dc);
                }
            }
            let _ = EndPaint(self.preview.hwnd, &ps);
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
                    dock.refresh_tray_icons();
                    dock.clear_foreground_and_stale_alerts();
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
                            crate::logger::log_info("power", "system suspending, ending capture session");
                            dock.renderer.end_capture_session();
                        }
                        PBT_APMRESUMESUSPEND | PBT_APMRESUMEAUTOMATIC => {
                            crate::logger::log_info("power", "system resumed, scheduling wake recovery");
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
                            crate::logger::log_info("session", "session locked");
                            hotkey_hook::reset_state();
                            dock.renderer.end_capture_session();
                        }
                        WTS_SESSION_UNLOCK | WTS_CONSOLE_CONNECT => {
                            crate::logger::log_info("session", "session unlocked, reinstalling WinKeyHook");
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
                    crate::logger::log_info("display", "display or DPI change detected");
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

/// Determines the split index inside `config.pinned` separating the Left Pinned Zone (`0..split`)
/// from the Right Pinned Zone (`split..`) purely from dividers:
/// - Finds the rightmost divider at index `>= min_sep_idx`, where `min_sep_idx = 0` when the
///   built-in Launchpad divider is visible, or `1` when disabled (so a leading divider right after
///   Launchpad is not mistaken for the right fixed zone boundary).
/// - Falls back to `pinned.len()` when no right-zone divider exists (temp running apps appear just
///   to the left of Trash).
fn compute_right_pinned_split(pinned: &[PinnedDockApp], show_launchpad_divider: bool) -> usize {
    let min_sep_idx = if show_launchpad_divider { 0 } else { 1 };
    pinned
        .iter()
        .enumerate()
        .rev()
        .find(|&(i, p)| i >= min_sep_idx && p.is_divider())
        .map(|(i, _)| i)
        .unwrap_or(pinned.len())
}

/// Computes the visual index in `apps` before which the auto-appearing macOS Transient Running
/// Divider (`┆`) should appear:
/// - Strictly separates Left Pinned Zone from Temp Running Zone (which sits to the LEFT of the
///   Right Pinned Zone's divider!).
/// - Returns `None` when there are no left pinned items, no remaining unpinned running apps in
///   the temp zone, or when the last left pinned item is already a manual divider (never draws
///   two adjacent vertical lines!).
fn compute_running_divider_split(
    left_pinned_len: usize,
    unpinned_count: usize,
    last_left_pinned_is_sep: bool,
    unpinned_drag_in_left_zone: bool,
    unpinned_drag_in_right_zone: bool,
) -> Option<usize> {
    if left_pinned_len == 0 || last_left_pinned_is_sep || unpinned_count == 0 {
        return None;
    }
    let remaining_in_temp = if unpinned_drag_in_left_zone || unpinned_drag_in_right_zone {
        unpinned_count.saturating_sub(1)
    } else {
        unpinned_count
    };
    if remaining_in_temp == 0 {
        return None;
    }
    if unpinned_drag_in_left_zone {
        Some(left_pinned_len + 1)
    } else {
        Some(left_pinned_len)
    }
}

fn fit_aspect_rect(bounds: RECT, src_w: i32, src_h: i32) -> RECT {
    let bw = (bounds.right - bounds.left).max(1) as f32;
    let bh = (bounds.bottom - bounds.top).max(1) as f32;
    let scale = (bw / src_w as f32).min(bh / src_h as f32);
    let dw = (src_w as f32 * scale).round() as i32;
    let dh = (src_h as f32 * scale).round() as i32;
    let left = bounds.left + ((bounds.right - bounds.left) - dw) / 2;
    let top = bounds.top + ((bounds.bottom - bounds.top) - dh) / 2;
    RECT {
        left,
        top,
        right: left + dw,
        bottom: top + dh,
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

/// Computes exact signed distance in DIPs from cursor `pt_dip` to the Dock rounded capsule
/// (`0.0` anywhere inside the pill, positive outside) and returns `(outside_dip, smooth_weight)`
/// using a C2-continuous quintic falloff (`0.0` at `>= 136 DIP` -> `1.0` at the pill edge) so
/// approaching or leaving across the 24 DIP HWND canvas margin NEVER causes a sudden light jump!
fn dock_cursor_proximity(pt_dip: (f32, f32), pill: D2D_RECT_F, radius: f32) -> (f32, f32) {
    const PROX_RANGE_DIP: f32 = 136.0;
    let cx = (pill.left + pill.right) * 0.5;
    let cy = (pill.top + pill.bottom) * 0.5;
    let hx = ((pill.right - pill.left) * 0.5).max(1.0);
    let hy = ((pill.bottom - pill.top) * 0.5).max(1.0);
    let r = radius.clamp(0.0, hx.min(hy));
    let qx = (pt_dip.0 - cx).abs() - hx + r;
    let qy = (pt_dip.1 - cy).abs() - hy + r;
    let dist = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r;
    let outside = dist.max(0.0);
    let t = (1.0 - outside / PROX_RANGE_DIP).clamp(0.0, 1.0);
    let weight = t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
    (outside, weight)
}

fn is_explorer_running_group(g: &RunningAppGroup) -> bool {
    if g.aumid
        .as_deref()
        .map(|a| a.eq_ignore_ascii_case("microsoft.windows.explorer"))
        .unwrap_or(false)
    {
        return true;
    }
    let key_l = g.match_key.trim().to_ascii_lowercase();
    if key_l == "explorer.exe"
        || key_l.ends_with("\\explorer.exe")
        || key_l == "aumid:microsoft.windows.explorer"
    {
        return true;
    }
    g.exe_path
        .as_ref()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .map(|s| s.eq_ignore_ascii_case("explorer.exe"))
        .unwrap_or(false)
}

fn launch_finder_window(target: Option<&str>) {
    if let Some(uri) = target {
        shortcuts::launch_shortcut(Path::new(uri), false);
    } else {
        let explorer = std::env::var_os("SystemRoot")
            .map(|s| PathBuf::from(s).join("explorer.exe"))
            .filter(|p| p.exists())
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows\explorer.exe"));
        shortcuts::launch_shortcut(&explorer, false);
    }
}

fn launch_dock_entry_path(path: &Path) {
    if let Some(raw_aumid) = crate::dock_config::extract_apps_folder_aumid(path) {
        crate::app_catalog::launch_apps_folder_app(&raw_aumid, None, false);
    } else {
        shortcuts::launch_shortcut(path, false);
    }
}

fn pinned_app_from_dock_entry(app: &DockAppEntry) -> Option<PinnedDockApp> {
    if let Some(ref p) = app.launch_path {
        if let Some(raw_aumid) = crate::dock_config::extract_apps_folder_aumid(p) {
            let a_lower = raw_aumid.to_ascii_lowercase();
            return Some(PinnedDockApp {
                match_key: if a_lower == "microsoft.windows.explorer" {
                    r"c:\windows\explorer.exe".to_string()
                } else {
                    format!("aumid:{}", a_lower)
                },
                name: app.name.clone(),
                launch_path: p.clone(),
                target_exe: None,
                aumid: Some(a_lower),
                is_separator: false,
            });
        }
        let is_uwp_host = p
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| {
                let l = n.to_ascii_lowercase();
                l == "applicationframehost.exe" || l == "wwahost.exe"
            })
            .unwrap_or(false);
        if is_uwp_host {
            if let Some(ref a) = app.aumid {
                let a_lower = a.trim().to_ascii_lowercase();
                if !a_lower.is_empty() {
                    return Some(PinnedDockApp {
                        match_key: format!("aumid:{}", a_lower),
                        name: app.name.clone(),
                        launch_path: PathBuf::from(format!("shell:AppsFolder\\{}", a.trim())),
                        target_exe: None,
                        aumid: Some(a_lower),
                        is_separator: false,
                    });
                }
            }
        }
        return Some(PinnedDockApp {
            match_key: app.key.clone(),
            name: app.name.clone(),
            launch_path: p.clone(),
            target_exe: Some(p.clone()),
            aumid: app.aumid.clone(),
            is_separator: false,
        });
    }
    if let Some(ref a) = app.aumid {
        let a_lower = a.trim().to_ascii_lowercase();
        if !a_lower.is_empty() {
            return Some(PinnedDockApp {
                match_key: format!("aumid:{}", a_lower),
                name: app.name.clone(),
                launch_path: PathBuf::from(format!("shell:AppsFolder\\{}", a.trim())),
                target_exe: None,
                aumid: Some(a_lower),
                is_separator: false,
            });
        }
    }
    None
}

/// Fallback matcher for Pass 2 & Pass 3 of `refresh_running_apps()`:
/// Matches a pinned launcher/versioned/stub shortcut (such as Douyin `douyin_launcher.exe` ->
/// `4.8.0\douyin.exe`, Steam `Steam.exe` -> `steamwebhelper.exe`, Firefox's Desktop `Firefox.exe`,
/// or Squirrel `Update.exe` -> `app-1.0\Discord.exe`) to its runtime `RunningAppGroup` so the
/// Dock NEVER shows duplicate app icons!
fn find_fallback_running_match(
    pinned: &PinnedDockApp,
    effective_launch: &Path,
    live_target: Option<&Path>,
    pinned_aumid: Option<&str>,
    remaining: &HashMap<String, RunningAppGroup>,
) -> Option<String> {
    let pinned_exe = live_target.unwrap_or(effective_launch);

    // 2a. Universal Windows identity comparator: AUMID, non-generic `.exe` basename,
    //     same canonical app install root + launcher/helper/stem relation, or cross-dir launcher stem!
    for (k, g) in remaining {
        if let Some(ref run_exe) = g.exe_path {
            if crate::dock_config::are_same_app_exes(
                pinned_exe,
                pinned_aumid,
                run_exe,
                g.aumid.as_deref(),
            ) {
                return Some(k.clone());
            }
        }
    }

    // 2b. For wrapper shortcuts without a specific `.exe` basename (e.g. `Update.exe` Squirrel apps or `.url` games),
    // match a remaining running group whose normalized exe stem equals the pinned display name (respecting AUMID conflicts).
    let pinned_base = live_target
        .and_then(crate::dock_config::non_generic_exe_basename)
        .or_else(|| crate::dock_config::non_generic_exe_basename(effective_launch))
        .or_else(|| crate::dock_config::non_generic_exe_basename_from_key(&pinned.match_key));
    if pinned_base.is_none() {
        let norm_pin = crate::app_catalog::normalize_dedup_name(&pinned.name);
        if norm_pin.len() >= 2 {
            for (k, g) in remaining {
                if let (Some(pa), Some(ga)) = (pinned_aumid, g.aumid.as_deref()) {
                    if pa != ga {
                        continue;
                    }
                }
                let run_stem = g
                    .exe_path
                    .as_deref()
                    .and_then(|p| p.file_stem())
                    .and_then(|s| s.to_str())
                    .map(crate::app_catalog::normalize_dedup_name)
                    .unwrap_or_default();
                if !run_stem.is_empty() && run_stem == norm_pin {
                    return Some(k.clone());
                }
            }
        }
    }
    None
}

/// Pass 2b / Pass 3 fallback for single-binary apps whose pinned shortcut stamps a sub-feature or
/// timestamped AUMID (e.g. `QuarkClouddrive_1796461393645` on `夸克网盘.lnk`) while the running
/// window reports the main app's AUMID (e.g. `Quark` on `7.7.0.1113\quark.exe`).
/// Strictly preserves isolation for browser PWAs (`_crx_`), multi-profile browsers (`.UserData.`),
/// and UWP hosts (`ApplicationFrameHost.exe` / `WWAHost.exe`).
fn find_unclaimed_same_exe_match(
    effective_launch: &Path,
    live_target: Option<&Path>,
    pinned_aumid: Option<&str>,
    remaining: &HashMap<String, RunningAppGroup>,
) -> Option<String> {
    let pinned_exe = live_target.unwrap_or(effective_launch);
    for (k, g) in remaining {
        let Some(ref run_exe) = g.exe_path else {
            continue;
        };
        if crate::dock_config::aumids_are_strictly_separate(
            pinned_exe,
            pinned_aumid,
            run_exe,
            g.aumid.as_deref(),
        ) {
            continue;
        }
        if crate::dock_config::are_same_app_exes(pinned_exe, None, run_exe, None) {
            return Some(k.clone());
        }
    }
    None
}

fn extract_non_generic_exe_stem(key: &str) -> Option<String> {
    let lower = key.trim().to_ascii_lowercase();
    if !lower.ends_with(".exe") {
        return None;
    }
    let stem = std::path::Path::new(&lower)
        .file_stem()
        .and_then(|s| s.to_str())?
        .to_string();
    if matches!(
        stem.as_str(),
        "electron" | "javaw" | "java" | "python" | "pythonw" | "node" | "update" | "launcher"
    ) {
        return None;
    }
    Some(stem)
}

fn exe_stem_matches(a: &str, b: &str) -> bool {
    if a.eq_ignore_ascii_case(b) {
        return true;
    }
    match (extract_non_generic_exe_stem(a), extract_non_generic_exe_stem(b)) {
        (Some(sa), Some(sb)) => sa == sb,
        _ => false,
    }
}

fn alert_key_matches_dock_entry(alert_key: &str, entry: &DockAppEntry) -> bool {
    if entry.is_separator || entry.is_folder {
        return false;
    }
    if exe_stem_matches(alert_key, &entry.key) {
        return true;
    }
    if let Some(ref te) = entry.target_exe {
        let te_str = te.to_string_lossy();
        if exe_stem_matches(alert_key, &te_str) {
            return true;
        }
    }
    if let Some(ref lp) = entry.launch_path {
        let lp_str = lp.to_string_lossy();
        if exe_stem_matches(alert_key, &lp_str) {
            return true;
        }
    }
    false
}

/// Browsers & OS shell hosts whose tray icons (if any) open a tiny background menu rather than
/// restoring a main app window — clicking them in the Dock should launch a proper window normally.
fn is_non_tray_wake_host(exe_path: &Path) -> bool {
    let Some(fname) = exe_path
        .file_name()
        .and_then(|n| n.to_str())
        .map(|n| n.to_ascii_lowercase())
    else {
        return true;
    };
    matches!(
        fname.as_str(),
        "explorer.exe"
            | "chrome.exe"
            | "msedge.exe"
            | "firefox.exe"
            | "brave.exe"
            | "opera.exe"
            | "vivaldi.exe"
            | "arc.exe"
            | "cmd.exe"
            | "powershell.exe"
            | "pwsh.exe"
            | "windowsterminal.exe"
            | "applicationframehost.exe"
            | "shellexperiencehost.exe"
    )
}

/// Matches a live background system-tray icon (`TrayIconItem`) to a Dock app entry so clicking the
/// Dock icon (e.g. WeChat, QQ, NetEase Music, Clash, Everything, Feishu, Discord) wakes its hidden
/// tray window like macOS `applicationShouldHandleReopen` instead of spawning a duplicate `.exe`!
fn tray_item_matches_dock_entry(tray: &TrayIconItem, entry: &DockAppEntry) -> bool {
    if entry.is_separator || entry.is_folder || tray.hidden || tray.callback_msg == 0 {
        return false;
    }
    let Some(tray_exe) = tray.exe_path.as_deref() else {
        return false;
    };
    if is_non_tray_wake_host(tray_exe) {
        return false;
    }

    // 1. Compare via our universal app identity matcher (`target_exe`, `.exe` `launch_path`, `.exe` `key`)
    let mut candidates: Vec<&Path> = Vec::with_capacity(3);
    if let Some(ref te) = entry.target_exe {
        candidates.push(te.as_path());
    }
    if let Some(ref lp) = entry.launch_path {
        if lp
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("exe"))
            .unwrap_or(false)
        {
            candidates.push(lp.as_path());
        }
    }
    if entry.key.ends_with(".exe") {
        candidates.push(Path::new(&entry.key));
    }
    for cand in candidates {
        if crate::dock_config::are_same_app_exes(cand, entry.aumid.as_deref(), tray_exe, None) {
            return true;
        }
    }

    // 2. Microsoft Store / MSIX packaged apps (`shell:AppsFolder\<PackageFamilyName>!<AppId>`)
    //    matching a tray executable running from `...\WindowsApps\<PackageName>_<ver>_..._<PublisherId>\...`
    if let Some(ref aumid) = entry.aumid {
        if let Some((pkg_family, _)) = aumid.split_once('!') {
            if let Some((pkg_name, pub_id)) = pkg_family.rsplit_once('_') {
                if pkg_name.len() >= 4 && pub_id.len() >= 8 {
                    let tray_lower = tray_exe.to_string_lossy().to_ascii_lowercase();
                    let name_needle = format!("\\windowsapps\\{}_", pkg_name.to_ascii_lowercase());
                    let pub_needle = format!("_{}\\", pub_id.to_ascii_lowercase());
                    if tray_lower.contains(&name_needle) && tray_lower.contains(&pub_needle) {
                        return true;
                    }
                }
            }
        }
    }

    false
}

#[allow(clippy::too_many_arguments)]
fn should_trigger_alert_peek(
    dock_enabled: bool,
    auto_hide: bool,
    is_hidden_or_hiding: bool,
    has_dock_match: bool,
    launchpad_open: bool,
    do_not_disturb: bool,
    tray_peeking: bool,
    fg_tier: WindowFullscreenTier,
    is_brand_new: bool,
    is_fresh_event: bool,
    app_last_peeked: Option<Instant>,
    global_last_peeked: Option<Instant>,
    now: Instant,
) -> bool {
    if !dock_enabled
        || !auto_hide
        || !is_hidden_or_hiding
        || !has_dock_match
        || launchpad_open
        || do_not_disturb
        || tray_peeking
        || fg_tier != WindowFullscreenTier::Normal
    {
        return false;
    }
    // Brand-new unread alert for an app: peek immediately (0ms per-app, 1.8s global burst guard).
    // Genuine new follow-up message (HSHELL_FLASH / balloon / unread count bump / new badge): 2.5s cooldown.
    // Repetitive 400ms continuous tray blink loop for the same already-unread message: 10s calm interval.
    let app_cd = if is_brand_new {
        Duration::ZERO
    } else if is_fresh_event {
        Duration::from_millis(2500)
    } else {
        Duration::from_secs(10)
    };
    let global_cd = if is_brand_new {
        Duration::from_millis(1800)
    } else if is_fresh_event {
        Duration::from_millis(2200)
    } else {
        Duration::from_secs(5)
    };
    let app_ok = app_last_peeked
        .map(|t| now.saturating_duration_since(t) >= app_cd)
        .unwrap_or(true);
    let global_ok = global_last_peeked
        .map(|t| now.saturating_duration_since(t) >= global_cd)
        .unwrap_or(true);
    app_ok && global_ok
}

fn alert_matches_tray_item(alert: &AppMessageAlert, it: &TrayIconItem) -> bool {
    if alert.tray_id == Some(it.id) {
        return true;
    }
    if let Some(ref ep) = it.exe_path {
        let s = ep.to_string_lossy();
        if exe_stem_matches(&alert.app_key, &s) {
            return true;
        }
    }
    it.pin_key.eq_ignore_ascii_case(&alert.app_key)
}

fn collect_alerted_tray_keys(
    alerts: &[AppMessageAlert],
    all_tray_icons: &[TrayIconItem],
) -> HashSet<String> {
    let mut keys = HashSet::new();
    for it in all_tray_icons {
        if alerts.iter().any(|a| alert_matches_tray_item(a, it)) {
            keys.insert(it.pin_key.clone());
        }
    }
    keys
}

/// Returns `true` if at least one unread alert is NOT already displayed on a pinned TopBar tray
/// icon (i.e. collapsed inside the `v` tray OR a non-tray app flashing via `HSHELL_FLASH`).
fn has_collapsed_tray_alert(
    alerts: &[AppMessageAlert],
    all_tray_icons: &[TrayIconItem],
    pinned_tray_icons: &[TrayIconItem],
) -> bool {
    for alert in alerts {
        let matched_pinned = pinned_tray_icons
            .iter()
            .any(|p| alert_matches_tray_item(alert, p));
        if matched_pinned {
            continue;
        }
        let matched_tray = all_tray_icons
            .iter()
            .any(|it| alert_matches_tray_item(alert, it));
        if matched_tray || alert.target_hwnd.is_some() {
            return true;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deduplicates_stub_launcher_exe_like_firefox_against_installed_runtime() {
        let pinned_ff = PinnedDockApp {
            match_key: r"c:\users\h1586\desktop\firefox.exe".to_string(),
            name: "Firefox".to_string(),
            launch_path: PathBuf::from(r"C:\Users\h1586\Desktop\Firefox.exe"),
            target_exe: Some(PathBuf::from(r"C:\Users\h1586\Desktop\Firefox.exe")),
            aumid: None,
            is_separator: false,
        };
        let mut remaining = HashMap::new();
        remaining.insert(
            r"c:\program files\mozilla firefox\firefox.exe".to_string(),
            RunningAppGroup {
                match_key: r"c:\program files\mozilla firefox\firefox.exe".to_string(),
                name: "firefox".to_string(),
                exe_path: Some(PathBuf::from(r"C:\Program Files\Mozilla Firefox\firefox.exe")),
                aumid: None,
                windows: Vec::new(),
                is_foreground: true,
            },
        );
        let matched = find_fallback_running_match(
            &pinned_ff,
            Path::new(r"C:\Users\h1586\AppData\Local\DeskPad\Vault\user\Firefox.exe"),
            Some(Path::new(r"C:\Users\h1586\AppData\Local\DeskPad\Vault\user\Firefox.exe")),
            None,
            &remaining,
        );
        assert_eq!(
            matched.as_deref(),
            Some(r"c:\program files\mozilla firefox\firefox.exe")
        );

        // Generic hosts like powershell.exe must NOT falsely merge across unrelated paths
        assert!(crate::dock_config::non_generic_exe_basename(Path::new(r"C:\Windows\System32\cmd.exe")).is_none());
        assert_eq!(
            crate::dock_config::non_generic_exe_basename(Path::new(r"C:\Users\h1586\Desktop\Firefox.exe")).as_deref(),
            Some("firefox.exe")
        );
    }

    #[test]
    fn deduplicates_douyin_launcher_versioned_steam_discord_and_protects_office_and_pwas() {
        use crate::dock_config::{are_same_app_exes, canonical_app_root_dir};

        // 1. Douyin launcher -> versioned Douyin.exe (even with NO AUMID!)
        assert_eq!(
            canonical_app_root_dir(Path::new(r"C:\Program Files\ByteDance\douyin\douyin_launcher.exe")).as_deref(),
            Some(r"c:\program files\bytedance\douyin")
        );
        assert_eq!(
            canonical_app_root_dir(Path::new(r"C:\Program Files\ByteDance\douyin\4.8.0\douyin.exe")).as_deref(),
            Some(r"c:\program files\bytedance\douyin")
        );
        assert!(are_same_app_exes(
            Path::new(r"C:\Program Files\ByteDance\douyin\douyin_launcher.exe"),
            None,
            Path::new(r"C:\Program Files\ByteDance\douyin\4.8.0\douyin.exe"),
            None,
        ));
        // Even if launcher spawns a differently-named runtime exe inside the same Douyin root
        assert!(are_same_app_exes(
            Path::new(r"C:\Program Files\ByteDance\douyin\douyin_launcher.exe"),
            None,
            Path::new(r"C:\Program Files\ByteDance\douyin\4.8.0\AwemeDesktop.exe"),
            None,
        ));

        // 2. Steam.exe <-> bin\cef\cef.win64\steamwebhelper.exe & Discord Update.exe <-> app-1.0\Discord.exe
        assert!(are_same_app_exes(
            Path::new(r"D:\Program Files (x86)\Steam\Steam.exe"),
            None,
            Path::new(r"D:\Program Files (x86)\Steam\bin\cef\cef.win64\steamwebhelper.exe"),
            None,
        ));
        assert!(are_same_app_exes(
            Path::new(r"C:\Users\h1586\AppData\Local\Discord\Update.exe"),
            None,
            Path::new(r"C:\Users\h1586\AppData\Local\Discord\app-1.0.9275\Discord.exe"),
            None,
        ));

        // 3. Simultaneous Douyin launcher + main window inside WindowTracker merge into ONE group
        //    and promote main Douyin.exe over douyin_launcher.exe!
        let mut groups = Vec::new();
        window_tracker::insert_window_into_groups(
            &mut groups,
            TrackedWindow {
                hwnd: HWND(0x1001 as *mut _),
                title: "抖音".into(),
                minimized: false,
                is_foreground: false,
            },
            Some(PathBuf::from(r"C:\Program Files\ByteDance\douyin\douyin_launcher.exe")),
            None,
        );
        window_tracker::insert_window_into_groups(
            &mut groups,
            TrackedWindow {
                hwnd: HWND(0x1002 as *mut _),
                title: "抖音 - 记录美好生活".into(),
                minimized: false,
                is_foreground: true,
            },
            Some(PathBuf::from(r"C:\Program Files\ByteDance\douyin\4.8.0\douyin.exe")),
            None,
        );
        assert_eq!(groups.len(), 1, "Douyin launcher + main window must merge into 1 Dock icon");
        assert_eq!(groups[0].windows.len(), 2);
        assert!(groups[0].is_foreground);
        assert_eq!(
            groups[0].match_key,
            r"c:\program files\bytedance\douyin\4.8.0\douyin.exe"
        );

        // 4. Negative safety checks: NEVER falsely merge distinct apps!
        // Office Word vs Excel in shared Office16 folder
        assert!(!are_same_app_exes(
            Path::new(r"C:\Program Files\Microsoft Office\root\Office16\WINWORD.EXE"),
            None,
            Path::new(r"C:\Program Files\Microsoft Office\root\Office16\EXCEL.EXE"),
            None,
        ));
        // Chrome vs Chrome Douyin PWA (distinct AUMIDs!)
        assert!(!are_same_app_exes(
            Path::new(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
            Some("chrome"),
            Path::new(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
            Some("chrome._crx_douyin123"),
        ));
        // Same PWA AUMID between chrome_proxy.exe shortcut and running chrome.exe PWA window -> MATCHES!
        assert!(are_same_app_exes(
            Path::new(r"C:\Program Files\Google\Chrome\Application\chrome_proxy.exe"),
            Some("chrome._crx_douyin123"),
            Path::new(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
            Some("chrome._crx_douyin123"),
        ));
        // Two unrelated portable EXEs sitting directly on Desktop
        assert!(!are_same_app_exes(
            Path::new(r"C:\Users\h1586\Desktop\ToolA.exe"),
            None,
            Path::new(r"C:\Users\h1586\Desktop\ToolB.exe"),
            None,
        ));

        // Verify PROPVARIANT::default() (VT_EMPTY) formats as empty string (never fake AUMID)
        assert!(windows::core::PROPVARIANT::default().to_string().trim().is_empty());

        // 5. Sub-feature / timestamped shortcut AUMID fallback (e.g. Quark CloudDrive shortcut
        //    `QuarkClouddrive_1796461393645` -> running `7.7.0.1113\quark.exe` with AUMID `Quark`):
        //    matches unclaimed same-exe window while STILL protecting Chrome PWAs & Chrome profiles!
        let mut remaining = HashMap::new();
        remaining.insert(
            r"d:\users\h1586\appdata\local\programs\quark\7.7.0.1113\quark.exe".to_string(),
            RunningAppGroup {
                match_key: r"d:\users\h1586\appdata\local\programs\quark\7.7.0.1113\quark.exe"
                    .to_string(),
                name: "quark".to_string(),
                exe_path: Some(PathBuf::from(
                    r"D:\Users\h1586\AppData\Local\Programs\Quark\7.7.0.1113\quark.exe",
                )),
                aumid: Some("quark".to_string()),
                windows: Vec::new(),
                is_foreground: true,
            },
        );
        assert_eq!(
            find_unclaimed_same_exe_match(
                Path::new(r"C:\Users\h1586\AppData\Local\DeskPad\DockPins\夸克网盘.lnk"),
                Some(Path::new(r"D:\Users\h1586\AppData\Local\Programs\Quark\quark.exe")),
                Some("quarkclouddrive_1796461393645"),
                &remaining,
            )
            .as_deref(),
            Some(r"d:\users\h1586\appdata\local\programs\quark\7.7.0.1113\quark.exe")
        );

        // Chrome PWA (`_crx_`) & distinct Chrome profile (`.UserData.`) must NEVER cross-merge!
        let mut chrome_rem = HashMap::new();
        chrome_rem.insert(
            "aumid:chrome._crx_douyin123".to_string(),
            RunningAppGroup {
                match_key: "aumid:chrome._crx_douyin123".to_string(),
                name: "抖音".to_string(),
                exe_path: Some(PathBuf::from(
                    r"C:\Program Files\Google\Chrome\Application\chrome.exe",
                )),
                aumid: Some("chrome._crx_douyin123".to_string()),
                windows: Vec::new(),
                is_foreground: false,
            },
        );
        chrome_rem.insert(
            "profile2".to_string(),
            RunningAppGroup {
                match_key: "profile2".to_string(),
                name: "Chrome".to_string(),
                exe_path: Some(PathBuf::from(
                    r"C:\Program Files\Google\Chrome\Application\chrome.exe",
                )),
                aumid: Some("chrome.userdata.profile1".to_string()),
                windows: Vec::new(),
                is_foreground: false,
            },
        );
        assert!(
            find_unclaimed_same_exe_match(
                Path::new(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
                Some(Path::new(r"C:\Program Files\Google\Chrome\Application\chrome.exe")),
                Some("chrome"),
                &chrome_rem,
            )
            .is_none()
        );
    }

    #[test]
    fn trigger_strip_is_strict_subset_of_keep_alive_zone_preventing_oscillation() {
        let mon = RECT {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1600,
        };
        let dock_left = 1040;
        let dock_w = 480;
        let dpi = 144.0;
        let pill_h = 58.0;

        for x in [0, 50, 300, 700, 1040, 1280, 1520, 2000, 2559] {
            for y in [1596, 1597, 1598, 1599, 1600] {
                let pt = POINT { x, y };
                assert!(
                    point_in_bottom_trigger_strip(pt, mon),
                    "expected ({x},{y}) to be in trigger strip"
                );
                assert!(
                    point_in_dock_keep_alive_zone(pt, mon, dock_left, dock_w, pill_h, dpi),
                    "({x},{y}) triggered Dock without being in KeepAliveZone -> would oscillate!"
                );
            }
        }

        assert!(!point_in_dock_keep_alive_zone(
            POINT { x: 200, y: 1580 },
            mon,
            dock_left,
            dock_w,
            pill_h,
            dpi
        ));
        assert!(point_in_dock_keep_alive_zone(
            POINT { x: 1280, y: 1540 },
            mon,
            dock_left,
            dock_w,
            pill_h,
            dpi
        ));
    }

    #[test]
    fn battery_saver_and_static_desktop_throttle_idle_poll_cadence() {
        assert_eq!(compute_idle_poll_interval_ms(true, true, Duration::from_millis(200)), 16);
        assert_eq!(compute_idle_poll_interval_ms(true, true, Duration::from_secs(2)), 50);
        assert_eq!(compute_idle_poll_interval_ms(false, true, Duration::from_millis(200)), 40);
        assert_eq!(compute_idle_poll_interval_ms(false, true, Duration::from_secs(2)), 100);
        // If user disables battery saver throttling, stays at AC cadence even on battery
        assert_eq!(compute_idle_poll_interval_ms(false, false, Duration::from_millis(200)), 16);
        assert_eq!(compute_idle_poll_interval_ms(false, false, Duration::from_secs(2)), 50);
    }

    #[test]
    fn custom_dividers_support_multiple_bars_and_cross_divider_reordering() {
        let mut pinned = vec![
            PinnedDockApp {
                match_key: "a.exe".into(),
                name: "A".into(),
                launch_path: PathBuf::from("a.exe"),
                target_exe: Some(PathBuf::from("a.exe")),
                aumid: None,
                is_separator: false,
            },
            PinnedDockApp::new_divider(),
            PinnedDockApp {
                match_key: "b.exe".into(),
                name: "B".into(),
                launch_path: PathBuf::from("b.exe"),
                target_exe: Some(PathBuf::from("b.exe")),
                aumid: None,
                is_separator: false,
            },
            PinnedDockApp::new_divider(),
        ];
        assert!(pinned[1].is_divider());
        assert!(pinned[3].is_divider());
        assert_ne!(pinned[1].match_key, pinned[3].match_key);
        // Simulate dragging A across divider[1] to the right
        pinned.swap(0, 1);
        assert!(pinned[0].is_divider());
        assert_eq!(pinned[1].match_key, "a.exe");
        // Removing first divider leaves second divider intact
        let sep_key = pinned[0].match_key.clone();
        pinned.retain(|p| p.match_key != sep_key);
        assert_eq!(pinned.len(), 3);
        assert!(pinned[2].is_divider());
    }

    #[test]
    fn running_divider_auto_appears_dedups_and_tracks_cross_drag() {
        // No unpinned apps -> hidden (0 extra width)
        assert_eq!(compute_running_divider_split(10, 0, false, false, false), None);
        // 0 left pinned apps -> hidden (no orphan divider)
        assert_eq!(compute_running_divider_split(0, 2, false, false, false), None);
        // 10 left pinned + 2 unpinned -> appears cleanly at index 10 (left of temp apps)
        assert_eq!(compute_running_divider_split(10, 2, false, false, false), Some(10));
        // Last left pinned slot is already a manual category divider -> deduplicated!
        assert_eq!(compute_running_divider_split(10, 2, true, false, false), None);
        // Dragging 1 of 2 unpinned apps left into Left Pinned Zone -> shifts to 11
        assert_eq!(compute_running_divider_split(10, 2, false, true, false), Some(11));
        // Dragging 1 of 2 unpinned apps right into Right Pinned Zone -> stays at 10 (1 temp app remains!)
        assert_eq!(compute_running_divider_split(10, 2, false, false, true), Some(10));
        // Dragging the ONLY unpinned app into Left OR Right Pinned Zone -> hides cleanly mid-drag!
        assert_eq!(compute_running_divider_split(10, 1, false, true, false), None);
        assert_eq!(compute_running_divider_split(10, 1, false, false, true), None);
    }

    #[test]
    fn divider_based_left_right_pinned_zones_place_temp_apps_left_of_right_zone() {
        let mk_app = |k: &str| PinnedDockApp {
            match_key: k.into(),
            name: k.into(),
            launch_path: PathBuf::from(k),
            target_exe: Some(PathBuf::from(k)),
            aumid: None,
            is_separator: false,
        };

        // 1. User's exact layout: [Sep0, App1, App2, Sep3, Downloads] with show_launchpad_divider=false
        //    Temp running apps must be inserted at index 3 (strictly LEFT of Sep3 + Downloads!).
        let user_pinned = vec![
            PinnedDockApp::new_divider(),
            mk_app("chrome.exe"),
            mk_app("steam.exe"),
            PinnedDockApp::new_divider(),
            mk_app("downloads"),
        ];
        assert_eq!(compute_right_pinned_split(&user_pinned, false), 3);

        // 2. Multi-category left layout: [Sep0, Work1, Sep2, Chat1, Sep4, Downloads]
        //    Rightmost divider is Sep4 -> Left Zone=[0..4], Temp Apps inserted at 4, Right Zone=[Sep4, Downloads]!
        let multi_cat = vec![
            PinnedDockApp::new_divider(),
            mk_app("vscode.exe"),
            PinnedDockApp::new_divider(),
            mk_app("weixin.exe"),
            PinnedDockApp::new_divider(),
            mk_app("downloads"),
        ];
        assert_eq!(compute_right_pinned_split(&multi_cat, false), 4);

        // 3. Only a leading divider after Launchpad (show_launchpad_divider=false): [Sep0, App1, App2]
        //    Sep0 is NOT a right-zone divider -> falls back to len=3 (temp apps appear left of Trash).
        let leading_only = vec![
            PinnedDockApp::new_divider(),
            mk_app("chrome.exe"),
            mk_app("steam.exe"),
        ];
        assert_eq!(compute_right_pinned_split(&leading_only, false), 3);

        // 4. Built-in Launchpad divider enabled + custom divider at index 0 ([Sep0, Downloads]):
        //    Sep0 IS the right-zone divider (empty Left Zone, Temp Apps at 0, Right Zone=[Sep0, Downloads])!
        let right_only = vec![PinnedDockApp::new_divider(), mk_app("downloads")];
        assert_eq!(compute_right_pinned_split(&right_only, true), 0);

        // 5. No custom dividers at all -> falls back to len (left of Trash).
        let no_dividers = vec![mk_app("chrome.exe"), mk_app("steam.exe")];
        assert_eq!(compute_right_pinned_split(&no_dividers, true), 2);
        assert_eq!(compute_right_pinned_split(&no_dividers, false), 2);
    }

    #[test]
    fn parses_taskband_favorites_pidl_stream_in_exact_order_and_rejects_corrupt_blobs() {
        use crate::dock_config::parse_taskband_favorites_pidls;

        // Valid minimal PIDL: 1 SHITEMID (cb=6, payload=[1,2,3,4]) + null terminator (0x0000) = 8 bytes
        let pidl1: [u8; 8] = [6, 0, 1, 2, 3, 4, 0, 0];
        let pidl2: [u8; 10] = [4, 0, 0xAA, 0xBB, 4, 0, 0xCC, 0xDD, 0, 0];

        let mut blob = Vec::new();
        blob.push(0x00);
        blob.extend_from_slice(&(pidl1.len() as u32).to_le_bytes());
        blob.extend_from_slice(&pidl1);
        blob.push(0x00);
        blob.extend_from_slice(&(pidl2.len() as u32).to_le_bytes());
        blob.extend_from_slice(&pidl2);
        blob.push(0xFF);

        let parsed = parse_taskband_favorites_pidls(&blob);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0], &pidl1);
        assert_eq!(parsed[1], &pidl2);

        // Empty terminator-only blob (0 pinned taskbar items)
        assert!(parse_taskband_favorites_pidls(&[0xFF]).is_empty());
        assert!(parse_taskband_favorites_pidls(&[]).is_empty());

        // Truncated / malformed PIDL (missing 0x0000 terminator) must be rejected cleanly
        let bad_blob = [0x00, 4, 0, 0, 0, 10, 0, 1, 2, 0xFF];
        assert!(parse_taskband_favorites_pidls(&bad_blob).is_empty());
    }

    #[test]
    fn clones_taskbar_shortcuts_into_isolated_backup_and_survives_source_deletion() {
        use crate::dock_config::{
            clone_windows_pinned_taskbar_into, extract_apps_folder_aumid,
            is_under_windows_taskbar_pins_dir, mirror_shortcut_into_dir,
        };

        let root = std::env::temp_dir().join(format!(
            "deskpad_pin_isolation_test_{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let fake_tb = root
            .join("Microsoft")
            .join("Internet Explorer")
            .join("Quick Launch")
            .join("User Pinned")
            .join("TaskBar");
        let pins_dir = root.join("DockPins");
        std::fs::create_dir_all(&fake_tb).unwrap();

        let src_a = fake_tb.join("AppA.url");
        let src_b = fake_tb.join("AppA.url"); // same filename collision test via second dir
        let fake_tb2 = root.join("Other");
        std::fs::create_dir_all(&fake_tb2).unwrap();
        let src_b_other = fake_tb2.join("AppA.url");
        std::fs::write(&src_a, b"[InternetShortcut]\r\nURL=https://example.com/a\r\n").unwrap();
        std::fs::write(&src_b_other, b"[InternetShortcut]\r\nURL=https://example.com/b\r\n").unwrap();
        assert!(is_under_windows_taskbar_pins_dir(&src_a));
        assert!(!is_under_windows_taskbar_pins_dir(&pins_dir.join("AppA.url")));

        // 1. Mirror into DeskPad's isolated DockPins dir
        let mirrored_a = mirror_shortcut_into_dir(&src_a, &pins_dir, "AppA", "key:a");
        assert!(mirrored_a.starts_with(&pins_dir));
        assert!(mirrored_a.exists());

        // 2. Deleting original shortcut from native TaskBar must NOT break DeskPad's cloned copy!
        std::fs::remove_file(&src_a).unwrap();
        assert!(!src_b.exists());
        assert!(mirrored_a.exists());

        // 3. Different shortcut with identical filename gets deterministic hashed filename (zero clobber)
        let mirrored_b = mirror_shortcut_into_dir(&src_b_other, &pins_dir, "AppA", "key:b");
        assert!(mirrored_b.starts_with(&pins_dir));
        assert_ne!(mirrored_a, mirrored_b);
        assert!(mirrored_a.exists() && mirrored_b.exists());

        // 4. Snapshot backup save/load roundtrip + AppsFolder AUMID extraction
        let snap_path = root.join("dock_pins_backup.json");
        let uwp_path = PathBuf::from(r"shell:AppsFolder\Microsoft.WindowsTerminal_8wekyb3d8bbwe!App");
        assert_eq!(
            extract_apps_folder_aumid(&uwp_path).as_deref(),
            Some("Microsoft.WindowsTerminal_8wekyb3d8bbwe!App")
        );
        let sample = vec![PinnedDockApp {
            match_key: "aumid:microsoft.windowsterminal_8wekyb3d8bbwe!app".to_string(),
            name: "终端".to_string(),
            launch_path: uwp_path,
            target_exe: None,
            aumid: Some("microsoft.windowsterminal_8wekyb3d8bbwe!app".to_string()),
            is_separator: false,
        }];
        DockConfig::save_snapshot(&snap_path, "test_backup", &sample);
        let loaded = DockConfig::load_snapshot(&snap_path).expect("snapshot loads cleanly");
        assert_eq!(loaded.source, "test_backup");
        assert_eq!(loaded.pinned.len(), 1);
        assert_eq!(loaded.pinned[0].name, "终端");

        // 5. Live read-only Windows Taskbar cloner smoke test (must never reference native TaskBar dir)
        let _com = ComGuard::init_sta();
        let live_cloned = clone_windows_pinned_taskbar_into(&pins_dir);
        for item in &live_cloned {
            assert!(
                !is_under_windows_taskbar_pins_dir(&item.launch_path),
                "cloned taskbar item {:?} must NEVER directly reference native User Pinned\\TaskBar!",
                item.launch_path
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn suppresses_ghost_dnd_during_fullscreen() {
        // 1. Transient Windows 11 auto-fullscreen Focus Assist (Launchpad / video / game)
        //    must NEVER flip DeskPad's DND indicator from false -> true!
        let (dnd, streak) = reconcile_do_not_disturb_state(false, 0, true, true);
        assert!(!dnd && streak == 0);
        let (dnd, streak) = reconcile_do_not_disturb_state(false, 1, true, true);
        assert!(!dnd && streak == 0);

        // 2. Single transient blip right as fullscreen exits also gets filtered (needs 2 normal ticks)
        let (dnd, streak) = reconcile_do_not_disturb_state(false, 0, true, false);
        assert!(!dnd && streak == 1);
        let (dnd, streak) = reconcile_do_not_disturb_state(false, streak, false, false);
        assert!(!dnd && streak == 0);

        // 3. Genuine persistent Windows Settings manual DND (2 consecutive non-fullscreen ticks) adopts true
        let (dnd, streak) = reconcile_do_not_disturb_state(false, 0, true, false);
        assert!(!dnd && streak == 1);
        let (dnd, streak) = reconcile_do_not_disturb_state(dnd, streak, true, false);
        assert!(dnd && streak == 2);

        // 4. Turning DND off turns off IMMEDIATELY (0 hysteresis)
        let (dnd, streak) = reconcile_do_not_disturb_state(true, 0, false, false);
        assert!(!dnd && streak == 0);
    }

    #[test]
    fn tray_chevron_red_dot_ignores_pinned_tray_apps_and_flags_collapsed_ones() {
        let now = Instant::now();
        let make_tray = |hwnd_raw: isize, uid: u32, pin_key: &str, name: &str, exe: &str| TrayIconItem {
            id: TrayIconId { hwnd_raw, uid },
            pin_key: pin_key.into(),
            target_hwnd: HWND(hwnd_raw as *mut _),
            uid,
            callback_msg: 0,
            version: 4,
            guid: None,
            tooltip: name.into(),
            proc_name: name.into(),
            exe_path: Some(PathBuf::from(exe)),
            hidden: false,
            pixels: None,
            last_valid_pixels: None,
            blink_dimmed: false,
            icon_version: 1,
            order_seq: uid as u64,
        };
        let qq_tray = make_tray(0x1001, 1, "qq.exe#1", "QQ", r"C:\Program Files\Tencent\QQNT\QQ.exe");
        let feishu_tray = make_tray(
            0x2002,
            2,
            "feishu.exe#2",
            "飞书",
            r"C:\Users\u\AppData\Local\Feishu\Feishu.exe",
        );
        let qq_id = qq_tray.id;
        let feishu_id = feishu_tray.id;
        let all_trays = vec![qq_tray.clone(), feishu_tray.clone()];
        let pinned_trays = vec![qq_tray];

        // 1. Pinned QQ alerts -> QQ itself shows corner red dot + blink on TopBar, so `v` chevron stays clean!
        let qq_only = vec![AppMessageAlert {
            app_key: r"c:\program files\tencent\qqnt\qq.exe".into(),
            target_hwnd: None,
            tray_id: Some(qq_id),
            alerted_at: now,
            last_bounced_at: now,
            last_peeked_at: None,
        }];
        assert!(!has_collapsed_tray_alert(&qq_only, &all_trays, &pinned_trays));
        let qq_keys = collect_alerted_tray_keys(&qq_only, &all_trays);
        assert!(qq_keys.contains("qq.exe#1"));
        assert!(!qq_keys.contains("feishu.exe#2"));

        // 2. Unpinned Feishu inside `v` alerts -> `v` chevron red dot MUST light up AND Feishu key is marked!
        let with_feishu = vec![
            qq_only[0].clone(),
            AppMessageAlert {
                app_key: r"c:\users\u\appdata\local\feishu\feishu.exe".into(),
                target_hwnd: None,
                tray_id: Some(feishu_id),
                alerted_at: now,
                last_bounced_at: now,
                last_peeked_at: None,
            },
        ];
        assert!(has_collapsed_tray_alert(&with_feishu, &all_trays, &pinned_trays));
        let both_keys = collect_alerted_tray_keys(&with_feishu, &all_trays);
        assert!(both_keys.contains("qq.exe#1") && both_keys.contains("feishu.exe#2"));

        // 3. Non-activating alert peek guards (normal desktop -> peeks; fullscreen/DND/cooldown -> silent!)
        assert!(should_trigger_alert_peek(
            true,
            true,
            true,
            true,
            false,
            false,
            false,
            WindowFullscreenTier::Normal,
            true,
            true,
            None,
            None,
            now
        ));
        // Must NEVER interrupt fullscreen videos or games
        assert!(!should_trigger_alert_peek(
            true,
            true,
            true,
            true,
            false,
            false,
            false,
            WindowFullscreenTier::BorderlessFullscreen,
            true,
            true,
            None,
            None,
            now
        ));
        assert!(!should_trigger_alert_peek(
            true,
            true,
            true,
            true,
            false,
            false,
            false,
            WindowFullscreenTier::GameFullscreen,
            true,
            true,
            None,
            None,
            now
        ));
        // Fresh follow-up message (e.g. HSHELL_FLASH / unread count bump) peeks again cleanly after 2.5s!
        assert!(!should_trigger_alert_peek(
            true,
            true,
            true,
            true,
            false,
            false,
            false,
            WindowFullscreenTier::Normal,
            false,
            true,
            Some(now),
            Some(now),
            now + Duration::from_secs(2)
        ));
        assert!(should_trigger_alert_peek(
            true,
            true,
            true,
            true,
            false,
            false,
            false,
            WindowFullscreenTier::Normal,
            false,
            true,
            Some(now),
            Some(now),
            now + Duration::from_secs(3)
        ));
        // Continuous repetitive 400ms blink stays calm until 10s (zero 6s/10s deadlock!)
        assert!(!should_trigger_alert_peek(
            true,
            true,
            true,
            true,
            false,
            false,
            false,
            WindowFullscreenTier::Normal,
            false,
            false,
            Some(now),
            Some(now),
            now + Duration::from_secs(9)
        ));
        assert!(should_trigger_alert_peek(
            true,
            true,
            true,
            true,
            false,
            false,
            false,
            WindowFullscreenTier::Normal,
            false,
            false,
            Some(now),
            Some(now),
            now + Duration::from_secs(10)
        ));

        // 3. Dock icon exe-stem matching catches QQ even when pinned shortcut resolves to another subfolder
        let dock_qq = DockAppEntry {
            key: r"c:\users\u\desktop\qq.exe".into(),
            name: "QQ".into(),
            pinned: true,
            is_folder: false,
            is_separator: false,
            launch_path: None,
            target_exe: None,
            aumid: None,
            windows: Vec::new(),
            is_foreground: false,
            hover: Spring1D::new(0.0),
            bounce_t: 0.0,
            bounce_launch: false,
        };
        assert!(alert_key_matches_dock_entry(
            r"c:\program files\tencent\qqnt\qq.exe",
            &dock_qq
        ));
    }

    #[test]
    fn matches_tray_apps_for_macos_wake_and_excludes_browsers_and_shell_hosts() {
        let make_tray = |uid: u32, exe: &str, callback_msg: u32, hidden: bool| TrayIconItem {
            id: TrayIconId {
                hwnd_raw: 0x3000 + uid as isize,
                uid,
            },
            pin_key: format!("tray#{}", uid),
            target_hwnd: HWND((0x3000 + uid as isize) as *mut _),
            uid,
            callback_msg,
            version: 4,
            guid: None,
            tooltip: "app".into(),
            proc_name: "app".into(),
            exe_path: Some(PathBuf::from(exe)),
            hidden,
            pixels: None,
            last_valid_pixels: None,
            blink_dimmed: false,
            icon_version: 1,
            order_seq: uid as u64,
        };
        let make_dock_app =
            |key: &str, launch: &str, target: Option<&str>, aumid: Option<&str>| DockAppEntry {
                key: key.into(),
                name: "app".into(),
                pinned: true,
                is_folder: false,
                is_separator: false,
                launch_path: Some(PathBuf::from(launch)),
                target_exe: target.map(PathBuf::from),
                aumid: aumid.map(str::to_string),
                windows: Vec::new(),
                is_foreground: false,
                hover: Spring1D::new(0.0),
                bounce_t: 0.0,
                bounce_launch: false,
            };

        // 1. WeChat 4.x (.lnk inside isolated DockPins -> target_exe matches live tray Weixin.exe!)
        let weixin_tray = make_tray(1, r"C:\Program Files\Tencent\Weixin\Weixin.exe", 0x0401, false);
        let weixin_dock = make_dock_app(
            r"c:\program files\tencent\weixin\weixin.exe",
            r"C:\Users\u\AppData\Local\DeskPad\DockPins\微信.lnk",
            Some(r"C:\Program Files\Tencent\Weixin\Weixin.exe"),
            None,
        );
        assert!(tray_item_matches_dock_entry(&weixin_tray, &weixin_dock));

        // 2. Discord Squirrel launcher (`Update.exe`) matches versioned runtime `app-1.0\Discord.exe` tray!
        let discord_tray = make_tray(
            2,
            r"C:\Users\u\AppData\Local\Discord\app-1.0.9275\Discord.exe",
            0x0401,
            false,
        );
        let discord_dock = make_dock_app(
            r"c:\users\u\appdata\local\discord\update.exe",
            r"C:\Users\u\AppData\Local\DeskPad\DockPins\Discord.lnk",
            Some(r"C:\Users\u\AppData\Local\Discord\Update.exe"),
            None,
        );
        assert!(tray_item_matches_dock_entry(&discord_tray, &discord_dock));

        // 3. Companion tray process (`LZTray.exe`) inside same install root matches `LegionZone.exe`!
        let lz_tray = make_tray(3, r"C:\Program Files\Lenovo\LegionZone\LZTray.exe", 0x0401, false);
        let lz_dock = make_dock_app(
            r"c:\program files\lenovo\legionzone\legionzone.exe",
            r"C:\Program Files\Lenovo\LegionZone\LegionZone.exe",
            Some(r"C:\Program Files\Lenovo\LegionZone\LegionZone.exe"),
            None,
        );
        assert!(tray_item_matches_dock_entry(&lz_tray, &lz_dock));

        // 4. Hidden tray icon or non-interactive callback_msg==0 must NEVER match
        let hidden_weixin = make_tray(4, r"C:\Program Files\Tencent\Weixin\Weixin.exe", 0x0401, true);
        let nocb_weixin = make_tray(5, r"C:\Program Files\Tencent\Weixin\Weixin.exe", 0, false);
        assert!(!tray_item_matches_dock_entry(&hidden_weixin, &weixin_dock));
        assert!(!tray_item_matches_dock_entry(&nocb_weixin, &weixin_dock));

        // 5. Browsers (Chrome) & Explorer must NEVER be diverted to tray-wake!
        let chrome_tray = make_tray(
            6,
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            0x0401,
            false,
        );
        let chrome_dock = make_dock_app(
            r"c:\program files\google\chrome\application\chrome.exe",
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
            None,
        );
        assert!(!tray_item_matches_dock_entry(&chrome_tray, &chrome_dock));

        // 6. Store / MSIX packaged app matches WindowsApps tray executable via PackageFamilyName!
        let store_tray = make_tray(
            7,
            r"C:\Program Files\WindowsApps\TencentWeChatLimited.forWindows10_3.9.12.0_x64__sdtnhv12ztn7p\WeChatApp.exe",
            0x0401,
            false,
        );
        let store_dock = make_dock_app(
            "aumid:tencentwechatlimited.forwindows10_sdtnhv12ztn7p!wechat",
            r"shell:AppsFolder\TencentWeChatLimited.forWindows10_sdtnhv12ztn7p!WeChat",
            None,
            Some("tencentwechatlimited.forwindows10_sdtnhv12ztn7p!wechat"),
        );
        assert!(tray_item_matches_dock_entry(&store_tray, &store_dock));
    }

    #[test]
    fn builtin_finder_claims_explorer_running_groups_only() {
        let mk_group = |key: &str, exe: Option<&str>, aumid: Option<&str>| RunningAppGroup {
            match_key: key.to_string(),
            name: "app".to_string(),
            exe_path: exe.map(PathBuf::from),
            aumid: aumid.map(String::from),
            windows: Vec::new(),
            is_foreground: false,
        };
        assert!(is_explorer_running_group(&mk_group(
            r"c:\windows\explorer.exe",
            Some(r"C:\Windows\explorer.exe"),
            Some("microsoft.windows.explorer"),
        )));
        assert!(is_explorer_running_group(&mk_group(
            "aumid:microsoft.windows.explorer",
            None,
            Some("microsoft.windows.explorer"),
        )));
        assert!(is_explorer_running_group(&mk_group(
            r"d:\windows\explorer.exe",
            Some(r"D:\Windows\explorer.exe"),
            None,
        )));
        assert!(!is_explorer_running_group(&mk_group(
            r"c:\program files\google\chrome\application\chrome.exe",
            Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
            None,
        )));
    }

    #[test]
    fn dock_cursor_proximity_ramps_smoothly_across_hwnd_margin_with_zero_jump() {
        let pill = rect(24.0, 48.0, 424.0, 108.0);
        let radius = 21.0;
        let cy = 78.0;

        // Inside the pill -> full 1.0 glow
        let (d_in, w_in) = dock_cursor_proximity((220.0, cy), pill, radius);
        assert_eq!(d_in, 0.0);
        assert!((w_in - 1.0).abs() < 1e-6);

        // Far outside (>= 136 DIP) -> completely 0.0
        let (_, w_far) = dock_cursor_proximity((pill.right + 140.0, cy), pill, radius);
        assert_eq!(w_far, 0.0);

        // Monotonic smooth increase approaching from 136 DIP -> 0 DIP
        let mut prev_w = 0.0f32;
        for step in (0..=136).rev().step_by(4) {
            let (_, w) = dock_cursor_proximity((pill.right + step as f32, cy), pill, radius);
            assert!(w >= prev_w - 1e-6, "proximity weight must increase monotonically");
            prev_w = w;
        }

        // Crossing the invisible 24 DIP Dock HWND boundary (25 DIP -> 24 DIP) must be near-zero delta!
        let (_, w_25) = dock_cursor_proximity((pill.right + 25.0, cy), pill, radius);
        let (_, w_24) = dock_cursor_proximity((pill.right + 24.0, cy), pill, radius);
        assert!(
            (w_24 - w_25).abs() < 0.015,
            "crossing HWND border must never jump (25px={}, 24px={})",
            w_25,
            w_24
        );
    }

    #[test]
    fn qa11_crowded_dock_never_overlaps_icons_or_overflows_canvas() {
        let gpu = SharedGpuContext::new().expect("SharedGpuContext");
        let make_app = |i: usize| DockAppEntry {
            key: format!("app_{i}"),
            name: format!("App {i}"),
            pinned: true,
            is_folder: false,
            is_separator: false,
            launch_path: Some(PathBuf::from(format!("C:\\Apps\\App{i}.exe"))),
            target_exe: Some(PathBuf::from(format!("C:\\Apps\\App{i}.exe"))),
            aumid: None,
            windows: Vec::new(),
            is_foreground: false,
            hover: Spring1D::new(0.0),
            bounce_t: 0.0,
            bounce_launch: false,
        };

        // Case 1: 1920px @ 150% (1280 DIP) with 34 and 42 apps + Finder + Trash
        for app_count in [34usize, 42usize] {
            let cfg = DockConfig {
                enabled: false,
                top_bar_enabled: true,
                hide_native_taskbar: false,
                win_key_launchpad: false,
                dock_icon_size_dip: 40.0,
                show_dock_finder: true,
                show_dock_trash: true,
                show_launchpad_divider: true,
                show_trash_divider: true,
                load_failed_io: true,
                ..DockConfig::default()
            };
            let dock = LiquidGlassDock::create_with_config(HWND::default(), &gpu, cfg, false)
                .expect("dock create");
            let mut inner = dock.inner.borrow_mut();
            inner.mon_rect = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
            inner.dpi = 144.0;
            inner.apps = (0..app_count).map(make_app).collect();
            let pill_w = inner.desired_pill_width_dip();
            let cw = pill_w + 48.0;
            let ch = inner.canvas_height_dip();
            let _ = inner.renderer.resize((cw * 1.5) as u32, (ch * 1.5) as u32, 144.0);
            let layout = inner.compute_layout(0.0);
            let trash = layout.trash.expect("trash visible");
            assert!(
                trash.right <= layout.pill.right + 0.5,
                "{app_count} apps: trash.right ({:.1}) overflows pill.right ({:.1})",
                trash.right,
                layout.pill.right
            );
            assert!(
                trash.right <= inner.renderer.width_dip() + 0.5,
                "{app_count} apps: trash.right ({:.1}) overflows canvas ({:.1})",
                trash.right,
                inner.renderer.width_dip()
            );
            let eff_icon = inner.effective_app_icon_size_dip(&layout);
            for pair in layout.apps.windows(2) {
                let c0 = (pair[0].left + pair[0].right) * 0.5;
                let c1 = (pair[1].left + pair[1].right) * 0.5;
                assert!(
                    c1 - c0 + 0.5 >= eff_icon,
                    "{app_count} apps: app center spacing ({:.1}) < drawn icon ({:.1})",
                    c1 - c0,
                    eff_icon
                );
            }
        }

        // Case 2: 1366px @ 125%, top_bar disabled (inline status), battery + 2 pinned trays + 24 apps
        let cfg = DockConfig {
            enabled: false,
            top_bar_enabled: false,
            hide_native_taskbar: false,
            win_key_launchpad: false,
            dock_icon_size_dip: 40.0,
            show_dock_finder: true,
            show_dock_trash: true,
            load_failed_io: true,
            ..DockConfig::default()
        };
        let dock = LiquidGlassDock::create_with_config(HWND::default(), &gpu, cfg, false)
            .expect("dock create inline");
        let mut inner = dock.inner.borrow_mut();
        inner.mon_rect = RECT { left: 0, top: 0, right: 1366, bottom: 768 };
        inner.dpi = 120.0;
        inner.status.has_battery = true;
        inner.pinned_tray_icons = (0..2)
            .map(|i| TrayIconItem {
                id: TrayIconId { hwnd_raw: 0x200 + i as isize, uid: i },
                pin_key: format!("t{i}"),
                target_hwnd: HWND::default(),
                uid: i,
                callback_msg: 0x0401,
                version: 4,
                guid: None,
                tooltip: format!("t{i}"),
                proc_name: format!("t{i}.exe"),
                exe_path: None,
                hidden: false,
                pixels: None,
                last_valid_pixels: None,
                blink_dimmed: false,
                icon_version: 1,
                order_seq: i as u64,
            })
            .collect();
        inner.apps = (0..24).map(make_app).collect();
        let pill_w = inner.desired_pill_width_dip();
        let cw = pill_w + 48.0;
        let ch = inner.canvas_height_dip();
        let _ = inner.renderer.resize((cw * 1.25) as u32, (ch * 1.25) as u32, 120.0);
        let layout = inner.compute_layout(0.0);
        assert!(
            layout.desktop_btn.right <= layout.pill.right + 0.5,
            "inline status desktop_btn.right ({:.1}) overflows pill.right ({:.1})",
            layout.desktop_btn.right,
            layout.pill.right
        );
    }
}
