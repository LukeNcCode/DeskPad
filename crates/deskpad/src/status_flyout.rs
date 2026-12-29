use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, ReleaseCapture, SetCapture, VIRTUAL_KEY, VK_BACK, VK_CONTROL,
    VK_DELETE, VK_ESCAPE, VK_LBUTTON, VK_LWIN, VK_MENU, VK_RBUTTON, VK_RETURN, VK_RWIN, VK_SHIFT,
    VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GA_ROOT, GetAncestor, GetClassNameW, GetCursorPos,
    GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, GWL_EXSTYLE, HWND_TOPMOST,
    IDC_ARROW, IDC_HAND, KillTimer, LoadCursorW, MA_NOACTIVATE, PostMessageW, RegisterClassW,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, SetCursor, SetTimer,
    SetWindowLongPtrW, SetWindowPos, ShowWindow, WA_ACTIVE, WA_CLICKACTIVE, WA_INACTIVE,
    WM_ACTIVATE, WM_APP, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_DESTROY,
    WM_DWMCOMPOSITIONCHANGED, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONUP,
    WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP,
    WM_SETCURSOR, WM_SYSKEYDOWN, WM_TIMER, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WindowFromPoint,
};

use crate::anim::{self, Spring1D, VsyncSubscription, WM_VSYNC_TICK};
use crate::brightness::{self, BrightnessSnapshot};
use crate::connectivity::{self, ConnectivitySnapshot, WifiNetworkInfo};
use crate::dock_config::{DockConfig, HotkeySpec, ThemeMode};
use crate::liquid_glass::{LiquidGlassRenderer, SharedGpuContext};
use crate::media_control::{self, MediaCommand, MediaSnapshot};
use crate::renderer::{point_in_rect, rect, rgba};
use crate::system_status::{self, AudioDeviceInfo, PowerPlanInfo, SystemStatus};
use crate::theme::PanelPalette;
use crate::tray_proxy::{TrayIconId, TrayIconItem, TrayMouseEvent};
use crate::updater::{UpdatePhase, UpdateSnapshot};
use crate::win32_util::{
    self, ComGuard, OwnedHwnd, bind_wnd_rc, clone_wnd_rc, unbind_wnd_rc,
};

const FLYOUT_CLASS: PCWSTR = w!("DeskPad_LiquidGlass_Flyout_v3");
const FLYOUT_TICK_TIMER: usize = 202;
const FLYOUT_MENU_WATCH_TIMER: usize = 203;
const WM_FLYOUT_ASYNC_DATA: u32 = WM_APP + 52;

/// Posted back to `dock_hwnd` whenever user changes volume/mute/power inside the flyout so Dock repaints instantly.
pub const WM_FLYOUT_STATUS_CHANGED: u32 = WM_APP + 25;
/// Posted back to `dock_hwnd` when the user interacts with the Liquid Glass Tray Grid flyout.
pub const WM_FLYOUT_TRAY_ACTION: u32 = WM_APP + 27;
/// Posted back to `dock_hwnd` when any flyout finishes closing so Dock grants travel/menu grace before auto-hiding.
pub const WM_FLYOUT_CLOSED: u32 = WM_APP + 28;
/// Posted back to `dock_hwnd` when the user changes a preference inside `FlyoutKind::Settings`.
pub const WM_FLYOUT_SETTINGS_ACTION: u32 = WM_APP + 49;

// Zero outer padding: DWM renders native real-time Acrylic blur + rounded corners + floating shadow 1:1 on the HWND!
const PAD_SHADOW_DIP: f32 = 0.0;
const TRAY_CELL_W: f32 = 38.0;
const TRAY_CELL_H: f32 = 38.0;

#[derive(Debug, Clone)]
pub enum TrayFlyoutAction {
    MouseEvent {
        id: TrayIconId,
        ev: TrayMouseEvent,
        anchor: RECT,
    },
    TogglePin {
        pin_key: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HotkeyTarget {
    Screenshot,
    Clipboard,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    AppearanceDock,
    TopBarScreen,
    Shortcuts,
    System,
}

impl SettingsTab {
    const ALL: [SettingsTab; 4] = [
        SettingsTab::AppearanceDock,
        SettingsTab::TopBarScreen,
        SettingsTab::Shortcuts,
        SettingsTab::System,
    ];

    fn label(self) -> &'static str {
        match self {
            SettingsTab::AppearanceDock => "外观与坞",
            SettingsTab::TopBarScreen => "顶栏屏幕",
            SettingsTab::Shortcuts => "快捷效率",
            SettingsTab::System => "系统更新",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsToggleId {
    TopBarEnabled,
    MultiMonitorTopBar,
    TopBarAutoHideFullscreen,
    TopBarPerfMonitor,
    DockAutoHide,
    DockFollowCursorMonitor,
    DockAlwaysOnDesktop,
    BatterySaverFps,
    WinKeyLaunchpad,
    HideNativeTaskbar,
    ShowDockFinder,
    ShowDockTrash,
    SpotlightHotkey,
    ClipboardEnabled,
    AutoUpdate,
}

const SETTINGS_PANEL_W_DIP: f32 = 416.0;
const SETTINGS_PANEL_H_DIP: f32 = 456.0;
const SETTINGS_HEADER_H_DIP: f32 = 84.0;

#[derive(Debug, Clone)]
pub enum SettingsAction {
    SetThemeMode(ThemeMode),
    ToggleTopBar,
    ToggleTopBarAutoHideFullscreen,
    ToggleTopBarPerfMonitor,
    ToggleDockAutoHide,
    ToggleDockAlwaysOnDesktop,
    ToggleBatterySaverFps,
    ToggleWinKeyLaunchpad,
    ToggleHideNativeTaskbar,
    ToggleShowDockFinder,
    ToggleShowDockTrash,
    ToggleSpotlightHotkey,
    ToggleClipboardEnabled,
    ToggleAutoUpdate,
    ToggleMultiMonitorTopBar,
    ToggleDockFollowCursorMonitor,
    SetScreenshotHotkey(HotkeySpec),
    SetClipboardHotkey(HotkeySpec),
    SetHotkeyRecording(bool),
    CycleClipboardRetention,
    LaunchScreenshotNow,
    OpenClipboardNow,
    TriggerUpdateAction,
    OpenLogsFolder,
    CloneWindowsTaskbar,
    RestoreDockPinBackup,
    CycleHotCorner(u8),
    ToggleKeepAwake,
    ToggleDoNotDisturb,
    SetDockIconSize(f32),
    RemoveGameBlacklist(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlyoutKind {
    Tray,
    Bluetooth,
    Network,
    Brightness,
    Media,
    Volume,
    Battery,
    Clock,
    Settings,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FlyoutAnchorEdge {
    Bottom,
    Top,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FlyoutVis {
    Hidden,
    Opening,
    Open,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PowerConfirmKind {
    Restart,
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum FlyoutHit {
    TrayIcon(usize),
    TrayPinBtn(usize),
    BtToggle,
    BtDevice(usize),
    BtRefresh,
    BtSettings,
    WifiToggle,
    WifiDisconnect,
    WifiNetwork(usize),
    WifiPwdBox,
    WifiPwdReveal,
    WifiPwdSubmit,
    WifiPwdCancel,
    WifiScan,
    NetSettings,
    BrightSlider(Option<usize>),
    BrightPreset(u8),
    DisplaySettings,
    MediaPrev,
    MediaPlayPause,
    MediaNext,
    MuteBtn,
    VolumeSlider,
    AudioDevice(usize),
    SoundSettings,
    PowerPlan(usize),
    ActionKeepAwake,
    ActionDoNotDisturb,
    ActionSleep,
    ActionLock,
    ActionRestart,
    ActionShutdown,
    PowerSettings,
    CalPrev,
    CalNext,
    CalToday,
    DateSettings,
    SettingsTab(SettingsTab),
    SettingsVersionBadge,
    SettingsTheme(ThemeMode),
    SettingsIconSlider,
    SettingsToggle(SettingsToggleId),
    SettingsRecordHotkey(HotkeyTarget),
    SettingsCycleClipboardRetention,
    SettingsQuickScreenshot,
    SettingsQuickClipboard,
    SettingsUpdateAction,
    SettingsOpenLogs,
    SettingsCloneTaskbar,
    SettingsRestorePinBackup,
    SettingsHotCorner(u8),
    SettingsRemoveGame(usize),
}

pub struct StatusFlyout {
    pub hwnd: HWND,
    inner: Rc<RefCell<StatusFlyoutInner>>,
}

struct StatusFlyoutInner {
    hwnd: HWND,
    dock_hwnd: HWND,
    vsync: Option<VsyncSubscription>,
    renderer: LiquidGlassRenderer,

    kind: FlyoutKind,
    anchor_edge: FlyoutAnchorEdge,
    is_light: bool,
    vis: FlyoutVis,
    anim_t: f32,
    last_frame: Instant,
    last_render: Instant,
    needs_render: bool,
    anim_running: bool,
    vol_spring: Spring1D,
    bright_spring: Spring1D,
    bt_switch_spring: Spring1D,
    wifi_switch_spring: Spring1D,
    last_close_at: Option<Instant>,
    last_closed_kind: Option<FlyoutKind>,

    win_left_px: i32,
    win_top_px: i32,
    anchor_screen_cx: i32,
    anchor_edge_screen_y: i32,
    mon_rect: RECT,
    panel_w_dip: f32,
    panel_h_dip: f32,
    settings_tab: SettingsTab,
    settings_scroll_y: f32,
    dpi: f32,

    mouse_dip: (f32, f32),
    hovered: Option<FlyoutHit>,
    dragging_volume: bool,
    dragging_brightness: Option<Option<usize>>,
    dragging_icon_size: bool,

    // Live panel data
    status: SystemStatus,
    keep_awake: bool,
    do_not_disturb: bool,
    connectivity: ConnectivitySnapshot,
    brightness: BrightnessSnapshot,
    media: MediaSnapshot,
    media_thumb_ver: u64,
    settings_cfg: DockConfig,
    recording_hotkey: Option<HotkeyTarget>,
    screenshot_hotkey_conflict: bool,
    clipboard_hotkey_conflict: bool,
    update_snap: UpdateSnapshot,
    logs_total_bytes: u64,
    pin_clone_notice: Option<(String, bool)>,
    audio_devices: Vec<AudioDeviceInfo>,
    power_plans: Vec<PowerPlanInfo>,
    audio_scroll_offset: usize,
    power_scroll_offset: usize,
    pending_audio_devices: Arc<Mutex<Option<Vec<AudioDeviceInfo>>>>,
    pending_power_plans: Arc<Mutex<Option<Vec<PowerPlanInfo>>>>,
    audio_loading: Arc<AtomicBool>,
    power_loading: Arc<AtomicBool>,
    power_confirm: Option<(PowerConfirmKind, Instant)>,
    cal_year: i32,
    cal_month: u32,

    // Inline Wi-Fi password prompt inside Network flyout
    wifi_pwd_target: Option<WifiNetworkInfo>,
    wifi_pwd_text: String,
    wifi_pwd_reveal: bool,

    // Liquid Glass System Tray Grid state
    tray_icons: Vec<TrayIconItem>,
    tray_scroll_row: usize,
    tray_pinned_keys: Vec<String>,
    tray_alerted_keys: std::collections::HashSet<String>,
    tray_icon_versions: HashMap<String, u64>,
    tray_notice: Option<(String, Instant)>,
    last_tray_click: Option<(TrayIconId, Instant)>,
    tray_rclick_at: Option<Instant>,
    tray_target_pid: Option<u32>,
    opened_at: Instant,
    click_watch_armed: bool,
    prev_mouse_down: bool,
    pending_tray_actions: Arc<Mutex<Vec<TrayFlyoutAction>>>,
    pending_settings_actions: Arc<Mutex<Vec<SettingsAction>>>,

    // Declared LAST so `vsync` and `renderer` drop strictly before `DestroyWindow`.
    _owned_hwnd: OwnedHwnd,
}

impl StatusFlyout {
    pub fn create(
        shared_gpu: &SharedGpuContext,
        dock_hwnd: HWND,
        dpi: f32,
        status: SystemStatus,
    ) -> windows::core::Result<Box<Self>> {
        unsafe {
            let hinst = GetModuleHandleW(None)?;
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(flyout_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: FLYOUT_CLASS,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            });

            let scale = dpi / 96.0;
            let init_w = (340.0 * scale) as i32;
            let init_h = (320.0 * scale) as i32;

            let owned_hwnd = OwnedHwnd::new(CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
                FLYOUT_CLASS,
                w!("DeskPad 状态面板"),
                WS_POPUP,
                0,
                0,
                init_w,
                init_h,
                None,
                None,
                hinst,
                None,
            )?);
            let hwnd = owned_hwnd.raw();
            // Enable genuine OS-level Windows 11 DWM real-time transparent Acrylic blur + rounded corners + drop shadow!
            apply_dwm_realtime_glass(hwnd, PanelPalette::dark());

            let renderer = LiquidGlassRenderer::new_with_shared(
                shared_gpu,
                hwnd,
                init_w as u32,
                init_h as u32,
                dpi,
                false,
            )?;
            let cal_year = status.year;
            let cal_month = status.month;
            let init_vol = if status.muted {
                0.0
            } else {
                status.volume_percent as f32 / 100.0
            };

            let inner = Rc::new(RefCell::new(StatusFlyoutInner {
                hwnd,
                dock_hwnd,
                vsync: None,
                renderer,
                kind: FlyoutKind::Clock,
                anchor_edge: FlyoutAnchorEdge::Bottom,
                is_light: false,
                vis: FlyoutVis::Hidden,
                anim_t: 0.0,
                last_frame: Instant::now(),
                last_render: Instant::now() - Duration::from_secs(1),
                needs_render: false,
                anim_running: false,
                vol_spring: Spring1D::new(init_vol),
                bright_spring: Spring1D::new(1.0),
                bt_switch_spring: Spring1D::new(0.0),
                wifi_switch_spring: Spring1D::new(1.0),
                last_close_at: None,
                last_closed_kind: None,
                win_left_px: 0,
                win_top_px: 0,
                anchor_screen_cx: 0,
                anchor_edge_screen_y: 0,
                mon_rect: RECT::default(),
                panel_w_dip: 308.0,
                panel_h_dip: 356.0,
                settings_tab: SettingsTab::AppearanceDock,
                settings_scroll_y: 0.0,
                dpi,
                mouse_dip: (-1000.0, -1000.0),
                hovered: None,
                dragging_volume: false,
                dragging_brightness: None,
                dragging_icon_size: false,
                status,
                keep_awake: system_status::is_keep_awake_active(),
                do_not_disturb: system_status::query_do_not_disturb(),
                connectivity: ConnectivitySnapshot::default(),
                brightness: BrightnessSnapshot::default(),
                media: MediaSnapshot::default(),
                media_thumb_ver: 0,
                settings_cfg: DockConfig::default(),
                recording_hotkey: None,
                screenshot_hotkey_conflict: false,
                clipboard_hotkey_conflict: false,
                update_snap: UpdateSnapshot::default(),
                logs_total_bytes: 0,
                pin_clone_notice: None,
                audio_devices: Vec::new(),
                power_plans: Vec::new(),
                audio_scroll_offset: 0,
                power_scroll_offset: 0,
                pending_audio_devices: Arc::new(Mutex::new(None)),
                pending_power_plans: Arc::new(Mutex::new(None)),
                audio_loading: Arc::new(AtomicBool::new(false)),
                power_loading: Arc::new(AtomicBool::new(false)),
                power_confirm: None,
                cal_year,
                cal_month,
                wifi_pwd_target: None,
                wifi_pwd_text: String::new(),
                wifi_pwd_reveal: false,
                tray_icons: Vec::new(),
                tray_scroll_row: 0,
                tray_pinned_keys: Vec::new(),
                tray_alerted_keys: std::collections::HashSet::new(),
                tray_icon_versions: HashMap::new(),
                tray_notice: None,
                last_tray_click: None,
                tray_rclick_at: None,
                tray_target_pid: None,
                opened_at: Instant::now(),
                click_watch_armed: false,
                prev_mouse_down: false,
                pending_tray_actions: Arc::new(Mutex::new(Vec::new())),
                pending_settings_actions: Arc::new(Mutex::new(Vec::new())),
                _owned_hwnd: owned_hwnd,
            }));

            bind_wnd_rc(hwnd, &inner);
            Ok(Box::new(Self { hwnd, inner }))
        }
    }

    pub fn is_open(&self) -> bool {
        self.inner.try_borrow().map(|f| f.is_open()).unwrap_or(false)
    }

    pub fn update_dpi(&mut self, dpi: f32) {
        if let Ok(mut f) = self.inner.try_borrow_mut() {
            f.update_dpi(dpi);
        }
    }

    pub fn is_open_kind(&self, kind: FlyoutKind) -> bool {
        self.inner
            .try_borrow()
            .map(|f| f.is_open_kind(kind))
            .unwrap_or(false)
    }

    pub fn take_tray_actions(&self) -> Vec<TrayFlyoutAction> {
        self.inner
            .try_borrow()
            .map(|f| f.take_tray_actions())
            .unwrap_or_default()
    }

    pub fn take_settings_actions(&self) -> Vec<SettingsAction> {
        self.inner
            .try_borrow()
            .map(|f| f.take_settings_actions())
            .unwrap_or_default()
    }

    pub fn set_hotkey_conflicts(&mut self, screenshot: bool, clipboard: bool) {
        if let Ok(mut f) = self.inner.try_borrow_mut() {
            f.set_hotkey_conflicts(screenshot, clipboard);
        }
    }

    pub fn set_light_theme(&mut self, is_light: bool) {
        if let Ok(mut f) = self.inner.try_borrow_mut() {
            f.set_light_theme(is_light);
        }
    }

    pub fn set_settings_config(&mut self, cfg: DockConfig) {
        if let Ok(mut f) = self.inner.try_borrow_mut() {
            f.set_settings_config(cfg);
        }
    }

    pub fn set_pin_clone_notice(&mut self, msg: String, is_error: bool) {
        if let Ok(mut f) = self.inner.try_borrow_mut() {
            f.set_pin_clone_notice(msg, is_error);
        }
    }

    pub fn set_brightness(&mut self, snap: BrightnessSnapshot) {
        if let Ok(mut f) = self.inner.try_borrow_mut() {
            f.set_brightness(snap);
        }
    }

    pub fn set_media(&mut self, snap: MediaSnapshot) {
        if let Ok(mut f) = self.inner.try_borrow_mut() {
            f.set_media(snap);
        }
    }

    pub fn set_tray_notice(&mut self, msg: impl Into<String>) {
        if let Ok(mut f) = self.inner.try_borrow_mut() {
            f.set_tray_notice(msg);
        }
    }

    pub fn set_update_snapshot(&mut self, snap: UpdateSnapshot) {
        if let Ok(mut f) = self.inner.try_borrow_mut() {
            f.set_update_snapshot(snap);
        }
    }

    pub fn select_settings_system_tab(&mut self) {
        if let Ok(mut f) = self.inner.try_borrow_mut() {
            f.settings_tab = SettingsTab::System;
            f.settings_scroll_y = 0.0;
            f.logs_total_bytes = crate::logger::total_logs_bytes();
            if f.is_open_kind(FlyoutKind::Settings) {
                f.request_render();
            }
        }
    }

    pub fn set_control_states(&mut self, keep_awake: bool, do_not_disturb: bool) {
        if let Ok(mut f) = self.inner.try_borrow_mut() {
            f.set_control_states(keep_awake, do_not_disturb);
        }
    }

    pub fn set_connectivity(&mut self, snap: ConnectivitySnapshot) {
        if let Ok(mut f) = self.inner.try_borrow_mut() {
            f.set_connectivity(snap);
        }
    }

    pub fn set_tray_snapshot(&mut self, icons: Vec<TrayIconItem>, pinned_keys: Vec<String>) {
        if let Ok(mut f) = self.inner.try_borrow_mut() {
            f.set_tray_snapshot(icons, pinned_keys);
        }
    }

    pub fn set_tray_alerted_keys(&mut self, keys: std::collections::HashSet<String>) {
        if let Ok(mut f) = self.inner.try_borrow_mut() {
            f.set_tray_alerted_keys(keys);
        }
    }

    pub fn toggle(
        &mut self,
        kind: FlyoutKind,
        anchor_edge: FlyoutAnchorEdge,
        anchor_screen_cx: i32,
        anchor_edge_screen_y: i32,
        mon_rect: RECT,
        dpi: f32,
    ) {
        if let Ok(mut f) = self.inner.try_borrow_mut() {
            f.toggle(
                kind,
                anchor_edge,
                anchor_screen_cx,
                anchor_edge_screen_y,
                mon_rect,
                dpi,
            );
        }
    }

    pub fn open(
        &mut self,
        kind: FlyoutKind,
        anchor_edge: FlyoutAnchorEdge,
        anchor_screen_cx: i32,
        anchor_edge_screen_y: i32,
        mon_rect: RECT,
        dpi: f32,
    ) {
        if let Ok(mut f) = self.inner.try_borrow_mut() {
            f.open(
                kind,
                anchor_edge,
                anchor_screen_cx,
                anchor_edge_screen_y,
                mon_rect,
                dpi,
            );
        }
    }

    pub fn hide_immediately(&mut self) {
        if let Ok(mut f) = self.inner.try_borrow_mut() {
            f.hide_immediately();
        }
    }
}

impl Drop for StatusFlyout {
    fn drop(&mut self) {
        if let Ok(mut f) = self.inner.try_borrow_mut() {
            f.hide_immediately();
        }
        unsafe {
            unbind_wnd_rc::<StatusFlyoutInner>(self.hwnd);
        }
    }
}

impl StatusFlyoutInner {
    fn is_open(&self) -> bool {
        self.vis != FlyoutVis::Hidden
    }

    fn update_dpi(&mut self, dpi: f32) {
        if (self.dpi - dpi).abs() < 0.5 {
            return;
        }
        self.hide_immediately();
        self.dpi = dpi;
        let scale = dpi / 96.0;
        let w = (self.panel_w_dip.max(240.0) * scale).round() as u32;
        let h = (self.panel_h_dip.max(200.0) * scale).round() as u32;
        let _ = self.renderer.resize(w, h, dpi);
    }

    fn is_open_kind(&self, kind: FlyoutKind) -> bool {
        self.vis != FlyoutVis::Hidden && self.kind == kind
    }

    pub fn take_tray_actions(&self) -> Vec<TrayFlyoutAction> {
        let Ok(mut q) = self.pending_tray_actions.lock() else {
            return Vec::new();
        };
        std::mem::take(&mut *q)
    }

    pub fn take_settings_actions(&self) -> Vec<SettingsAction> {
        let Ok(mut q) = self.pending_settings_actions.lock() else {
            return Vec::new();
        };
        std::mem::take(&mut *q)
    }

    fn push_settings_action(&self, action: SettingsAction) {
        if let Ok(mut q) = self.pending_settings_actions.lock() {
            q.push(action);
        }
        unsafe {
            let _ = PostMessageW(
                self.dock_hwnd,
                WM_FLYOUT_SETTINGS_ACTION,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }

    pub fn set_hotkey_conflicts(&mut self, screenshot: bool, clipboard: bool) {
        self.screenshot_hotkey_conflict = screenshot;
        self.clipboard_hotkey_conflict = clipboard;
        if self.is_open_kind(FlyoutKind::Settings) {
            self.render_frame();
        }
    }

    pub fn set_light_theme(&mut self, is_light: bool) {
        if self.is_light != is_light {
            self.is_light = is_light;
            apply_dwm_realtime_glass(self.hwnd, PanelPalette::for_light(is_light));
            if self.vis != FlyoutVis::Hidden {
                self.request_render();
            }
        }
    }

    pub fn set_settings_config(&mut self, cfg: DockConfig) {
        self.settings_cfg = cfg;
        if self.is_open_kind(FlyoutKind::Settings) {
            self.reposition_if_size_changed();
            self.request_render();
        }
    }

    pub fn set_pin_clone_notice(&mut self, msg: String, is_error: bool) {
        self.pin_clone_notice = Some((msg, is_error));
        if self.is_open_kind(FlyoutKind::Settings) {
            self.request_render();
        }
    }

    pub fn set_brightness(&mut self, snap: BrightnessSnapshot) {
        self.brightness = snap;
        if self.is_open_kind(FlyoutKind::Brightness) {
            self.reposition_if_size_changed();
            self.start_anim_timer();
            self.request_render();
        } else {
            self.bright_spring
                .snap((self.brightness.percent as f32 / 100.0).clamp(0.0, 1.0));
        }
    }

    pub fn set_media(&mut self, snap: MediaSnapshot) {
        if let Some(ref px) = snap.thumbnail {
            if snap.thumb_version != self.media_thumb_ver
                || self.renderer.get_icon("media:cover").is_none()
            {
                self.renderer.set_icon("media:cover", px);
                self.media_thumb_ver = snap.thumb_version;
            }
        }
        self.media = snap;
        if self.is_open_kind(FlyoutKind::Media) {
            if !self.media.active {
                self.start_close();
            } else {
                self.reposition_if_size_changed();
                self.request_render();
            }
        }
    }

    fn pal(&self) -> PanelPalette {
        PanelPalette::for_light(self.is_light)
    }

    fn ink(&self, a: f32) -> D2D1_COLOR_F {
        if self.is_light {
            rgba(0.08, 0.10, 0.14, a)
        } else {
            rgba(1.0, 1.0, 1.0, a)
        }
    }

    fn surface(&self, dark_a: f32, light_a: f32, alpha: f32) -> D2D1_COLOR_F {
        if self.is_light {
            rgba(0.06, 0.10, 0.18, light_a * alpha)
        } else {
            rgba(1.0, 1.0, 1.0, dark_a * alpha)
        }
    }

    fn accent_col(&self, a: f32) -> D2D1_COLOR_F {
        if self.is_light {
            rgba(0.06, 0.44, 0.94, a)
        } else {
            rgba(0.58, 0.86, 1.0, a)
        }
    }

    pub fn set_tray_notice(&mut self, msg: impl Into<String>) {
        self.tray_notice = Some((msg.into(), Instant::now()));
        if self.is_open_kind(FlyoutKind::Tray) {
            self.render_frame();
        }
    }

    pub fn set_update_snapshot(&mut self, snap: UpdateSnapshot) {
        self.update_snap = snap;
        if self.is_open_kind(FlyoutKind::Settings) {
            self.request_render();
        }
    }

    pub fn set_control_states(&mut self, keep_awake: bool, do_not_disturb: bool) {
        if self.keep_awake != keep_awake || self.do_not_disturb != do_not_disturb {
            self.keep_awake = keep_awake;
            self.do_not_disturb = do_not_disturb;
            if self.is_open_kind(FlyoutKind::Battery) {
                self.request_render();
            }
        }
    }

    pub fn set_connectivity(&mut self, snap: ConnectivitySnapshot) {
        self.connectivity = snap;
        if self.vis != FlyoutVis::Hidden
            && matches!(self.kind, FlyoutKind::Bluetooth | FlyoutKind::Network)
        {
            self.reposition_if_size_changed();
            self.start_anim_timer();
            self.request_render();
        } else {
            self.bt_switch_spring
                .snap(if self.connectivity.summary.bt_enabled { 1.0 } else { 0.0 });
            self.wifi_switch_spring
                .snap(if self.connectivity.summary.wifi_enabled { 1.0 } else { 0.0 });
        }
    }

    fn reposition_if_size_changed(&mut self) {
        let (pw, ph) = self.compute_panel_size_dip();
        if (pw - self.panel_w_dip).abs() < 0.5 && (ph - self.panel_h_dip).abs() < 0.5 {
            return;
        }
        self.panel_w_dip = pw;
        self.panel_h_dip = ph;
        if self.kind == FlyoutKind::Settings {
            self.settings_scroll_y = self.settings_scroll_y.clamp(0.0, self.settings_max_scroll());
        }
        let scale = self.dpi / 96.0;
        let canvas_w_px = (pw * scale).round() as i32;
        let canvas_h_px = (ph * scale).round() as i32;
        let left_px = (self.anchor_screen_cx - canvas_w_px / 2).clamp(
            self.mon_rect.left + 6,
            (self.mon_rect.right - canvas_w_px - 6).max(self.mon_rect.left + 6),
        );
        let gap_px = (6.0 * scale).round() as i32;
        let top_px = match self.anchor_edge {
            FlyoutAnchorEdge::Top => (self.anchor_edge_screen_y + gap_px)
                .min((self.mon_rect.bottom - canvas_h_px - 8).max(self.mon_rect.top + 8)),
            FlyoutAnchorEdge::Bottom => {
                (self.anchor_edge_screen_y - canvas_h_px - gap_px).max(self.mon_rect.top + 8)
            }
        };
        self.win_left_px = left_px;
        self.win_top_px = top_px;
        let _ = self
            .renderer
            .resize(canvas_w_px as u32, canvas_h_px as u32, self.dpi);
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                left_px,
                top_px,
                canvas_w_px,
                canvas_h_px,
                SWP_NOACTIVATE,
            );
        }
        apply_dwm_realtime_glass(self.hwnd, self.pal());
    }

    pub fn set_tray_snapshot(&mut self, icons: Vec<TrayIconItem>, pinned_keys: Vec<String>) {
        for it in &icons {
            if let Some(ref px) = it.pixels {
                let key = it.bitmap_key();
                let cur_ver = self.tray_icon_versions.get(&key).copied().unwrap_or(0);
                if cur_ver != it.icon_version || self.renderer.get_icon(&key).is_none() {
                    self.renderer.set_icon(&key, px);
                    self.tray_icon_versions.insert(key, it.icon_version);
                }
            }
        }
        self.tray_icons = icons;
        self.tray_pinned_keys = pinned_keys;
        self.clamp_tray_scroll();
        let live_keys: std::collections::HashSet<String> =
            self.tray_icons.iter().map(|t| t.bitmap_key()).collect();
        self.tray_icon_versions.retain(|k, _| live_keys.contains(k));
        self.renderer
            .retain_icons(|k| k == "media:cover" || live_keys.contains(k));
        if self.is_open_kind(FlyoutKind::Tray) {
            self.reposition_if_size_changed();
            self.request_render();
        }
    }

    pub fn set_tray_alerted_keys(&mut self, keys: std::collections::HashSet<String>) {
        if self.tray_alerted_keys != keys {
            self.tray_alerted_keys = keys;
            if self.is_open_kind(FlyoutKind::Tray) {
                self.request_render();
            }
        }
    }

    fn push_tray_action(&self, action: TrayFlyoutAction) {
        if let Ok(mut q) = self.pending_tray_actions.lock() {
            q.push(action);
        }
        unsafe {
            let _ = PostMessageW(self.dock_hwnd, WM_FLYOUT_TRAY_ACTION, WPARAM(0), LPARAM(0));
        }
    }

    /// Toggles the requested custom DWM Acrylic flyout anchored cleanly above the Dock (`Bottom`)
    /// or directly below the macOS-style Top Menu Bar (`Top`).
    pub fn toggle(
        &mut self,
        kind: FlyoutKind,
        anchor_edge: FlyoutAnchorEdge,
        anchor_screen_cx: i32,
        anchor_edge_screen_y: i32,
        mon_rect: RECT,
        dpi: f32,
    ) {
        // Clicking the same button right as outside-click dismissed it -> treat as toggle-close!
        if self.vis == FlyoutVis::Hidden {
            if let (Some(t), Some(prev)) = (self.last_close_at, self.last_closed_kind) {
                if prev == kind && t.elapsed().as_millis() < 340 {
                    self.last_close_at = None;
                    return;
                }
            }
        }
        if (self.vis == FlyoutVis::Open || self.vis == FlyoutVis::Opening) && self.kind == kind {
            self.start_close();
            return;
        }
        self.open(kind, anchor_edge, anchor_screen_cx, anchor_edge_screen_y, mon_rect, dpi);
    }

    fn open(
        &mut self,
        kind: FlyoutKind,
        anchor_edge: FlyoutAnchorEdge,
        anchor_screen_cx: i32,
        anchor_edge_screen_y: i32,
        mon_rect: RECT,
        dpi: f32,
    ) {
        let switched_kind = self.kind != kind;
        self.kind = kind;
        self.anchor_edge = anchor_edge;
        self.anchor_screen_cx = anchor_screen_cx;
        self.anchor_edge_screen_y = anchor_edge_screen_y;
        self.mon_rect = mon_rect;
        self.dpi = dpi;
        self.settings_scroll_y = 0.0;
        self.tray_scroll_row = 0;
        self.hovered = None;
        self.dragging_volume = false;
        self.dragging_brightness = None;
        self.dragging_icon_size = false;
        self.wifi_pwd_target = None;
        self.wifi_pwd_text.clear();
        self.wifi_pwd_reveal = false;
        if self.recording_hotkey.take().is_some() {
            self.push_settings_action(SettingsAction::SetHotkeyRecording(false));
        }
        if kind == FlyoutKind::Clock && (self.vis == FlyoutVis::Hidden || switched_kind) {
            self.cal_year = self.status.year;
            self.cal_month = self.status.month;
        }
        self.refresh_data();
        self.sync_audio_scroll_to_default();
        self.sync_power_scroll_to_active();
        self.vol_spring.snap(if self.status.muted {
            0.0
        } else {
            self.status.volume_percent as f32 / 100.0
        });
        self.bright_spring
            .snap((self.brightness.percent as f32 / 100.0).clamp(0.0, 1.0));
        self.bt_switch_spring
            .snap(if self.connectivity.summary.bt_enabled { 1.0 } else { 0.0 });
        self.wifi_switch_spring
            .snap(if self.connectivity.summary.wifi_enabled { 1.0 } else { 0.0 });

        let (pw, ph) = self.compute_panel_size_dip();
        self.panel_w_dip = pw;
        self.panel_h_dip = ph;

        let scale = dpi / 96.0;
        let canvas_w_px = (pw * scale).round() as i32;
        let canvas_h_px = (ph * scale).round() as i32;

        let left_px = (anchor_screen_cx - canvas_w_px / 2).clamp(
            mon_rect.left + 6,
            (mon_rect.right - canvas_w_px - 6).max(mon_rect.left + 6),
        );
        let gap_px = (6.0 * scale).round() as i32;
        let top_px = match anchor_edge {
            FlyoutAnchorEdge::Top => (anchor_edge_screen_y + gap_px)
                .min((mon_rect.bottom - canvas_h_px - 8).max(mon_rect.top + 8)),
            FlyoutAnchorEdge::Bottom => {
                (anchor_edge_screen_y - canvas_h_px - gap_px).max(mon_rect.top + 8)
            }
        };

        self.win_left_px = left_px;
        self.win_top_px = top_px;

        let _ = self.renderer.resize(canvas_w_px as u32, canvas_h_px as u32, dpi);
        apply_dwm_realtime_glass(self.hwnd, self.pal());

        self.vis = FlyoutVis::Opening;
        self.anim_t = 0.0;
        self.last_frame = Instant::now();
        self.opened_at = Instant::now();
        self.tray_rclick_at = None;
        self.tray_target_pid = None;
        self.click_watch_armed = false;
        self.prev_mouse_down = true;

        // Ensure non-activating style on every open so foreground apps (Chrome, VSCode, etc.)
        // NEVER dim, lose focus, or flicker their titlebars when clicking TopBar controls!
        self.set_keyboard_focus_mode(false);

        unsafe {
            // Flush any stale low-bit button/Esc press flags from the click that opened this flyout
            let _ = GetAsyncKeyState(VK_LBUTTON.0 as i32);
            let _ = GetAsyncKeyState(VK_RBUTTON.0 as i32);
            let _ = GetAsyncKeyState(VK_ESCAPE.0 as i32);
            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                left_px,
                top_px,
                canvas_w_px,
                canvas_h_px,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            let _ = SetTimer(self.hwnd, FLYOUT_TICK_TIMER, 1000, None);
            // Universal 20ms outside-click & Esc watcher: guarantees clicking anywhere outside closes
            // the non-activating flyout reliably without EVER stealing foreground focus from Chrome!
            let _ = SetTimer(self.hwnd, FLYOUT_MENU_WATCH_TIMER, 20, None);
        }
        self.start_anim_timer();
        self.render_frame();
    }

    /// Toggles `WS_EX_NOACTIVATE` off strictly while typing a Wi-Fi password inside the Network panel,
    /// and keeps the flyout 100% non-activating everywhere else so Chrome/apps never lose focus!
    fn set_keyboard_focus_mode(&self, allow_activate: bool) {
        unsafe {
            let ex = GetWindowLongPtrW(self.hwnd, GWL_EXSTYLE);
            let noact = WS_EX_NOACTIVATE.0 as isize;
            let next = if allow_activate {
                ex & !noact
            } else {
                ex | noact
            };
            if next != ex {
                SetWindowLongPtrW(self.hwnd, GWL_EXSTYLE, next);
            }
            if allow_activate {
                win32_util::force_activate_window(self.hwnd);
            }
        }
    }

    fn start_close(&mut self) {
        if self.vis == FlyoutVis::Hidden {
            return;
        }
        self.last_close_at = Some(Instant::now());
        self.last_closed_kind = Some(self.kind);
        // Dismiss crisply so the native DWM Acrylic glass surface never lingers as an empty frame
        self.hide_immediately();
    }

    pub fn hide_immediately(&mut self) {
        if self.vis == FlyoutVis::Hidden {
            return;
        }
        self.vis = FlyoutVis::Hidden;
        self.anim_t = 0.0;
        self.dragging_volume = false;
        self.dragging_brightness = None;
        self.dragging_icon_size = false;
        self.wifi_pwd_target = None;
        self.wifi_pwd_text.clear();
        self.wifi_pwd_reveal = false;
        if self.recording_hotkey.take().is_some() {
            self.push_settings_action(SettingsAction::SetHotkeyRecording(false));
        }
        self.set_keyboard_focus_mode(false);
        self.power_confirm = None;
        self.tray_rclick_at = None;
        self.tray_target_pid = None;
        self.click_watch_armed = false;
        self.prev_mouse_down = false;
        self.stop_timers();
        unsafe {
            let _ = ReleaseCapture();
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            let _ = PostMessageW(self.dock_hwnd, WM_FLYOUT_CLOSED, WPARAM(0), LPARAM(0));
        }
    }

    fn refresh_data(&mut self) {
        self.status = system_status::query_system_status();
        self.power_confirm = None;
        match self.kind {
            FlyoutKind::Tray => {
                self.tray_notice = None;
            }
            FlyoutKind::Bluetooth | FlyoutKind::Network => {
                self.connectivity = connectivity::get_cached_snapshot();
                connectivity::request_async_refresh(self.dock_hwnd, true);
            }
            FlyoutKind::Brightness => {
                self.brightness = brightness::get_cached_snapshot();
                brightness::request_async_refresh(self.dock_hwnd);
            }
            FlyoutKind::Media => {
                self.media = media_control::get_cached_snapshot();
                if let Some(ref px) = self.media.thumbnail {
                    if self.media.thumb_version != self.media_thumb_ver
                        || self.renderer.get_icon("media:cover").is_none()
                    {
                        self.renderer.set_icon("media:cover", px);
                        self.media_thumb_ver = self.media.thumb_version;
                    }
                }
                media_control::request_async_refresh(self.dock_hwnd);
            }
            FlyoutKind::Volume => {
                self.spawn_audio_devices_refresh();
            }
            FlyoutKind::Battery => {
                self.spawn_power_plans_refresh();
                self.keep_awake = system_status::is_keep_awake_active();
                // Keep `self.do_not_disturb` strictly synchronized with `DockManager`'s single source of truth
                // (pushed right before `toggle()` via `set_control_states`) so TopBar & Power panel never disagree!
            }
            FlyoutKind::Clock => {
                if self.vis == FlyoutVis::Hidden {
                    self.cal_year = self.status.year;
                    self.cal_month = self.status.month;
                }
            }
            FlyoutKind::Settings => {
                self.logs_total_bytes = crate::logger::total_logs_bytes();
            }
        }
    }

    fn tray_cols(&self) -> usize {
        if self.tray_icons.len() <= 12 { 4 } else { 5 }
    }

    fn compute_panel_size_dip(&self) -> (f32, f32) {
        match self.kind {
            FlyoutKind::Tray => {
                let cols = self.tray_cols();
                let count = self.tray_icons.len();
                let rows = if count == 0 {
                    1
                } else {
                    count.div_ceil(cols).min(5)
                } as f32;
                let w = cols as f32 * TRAY_CELL_W + 24.0;
                let h = 32.0 + rows * TRAY_CELL_H + 10.0;
                (w, h)
            }
            FlyoutKind::Bluetooth => {
                let dev_rows = self.connectivity.bt_devices.len().clamp(1, 6) as f32;
                let h = 104.0 + dev_rows * 38.0 + 48.0;
                (316.0, h)
            }
            FlyoutKind::Network => {
                let net_rows = if self.connectivity.summary.wifi_enabled {
                    self.connectivity.wifi_networks.len().clamp(1, 6) as f32
                } else {
                    1.0
                };
                let eth_extra = if self.connectivity.summary.ethernet_connected {
                    38.0
                } else {
                    0.0
                };
                let pwd_extra = if self.wifi_pwd_target.is_some() { 76.0 } else { 0.0 };
                let h = 148.0 + eth_extra + pwd_extra + net_rows * 36.0 + 48.0;
                (328.0, h)
            }
            FlyoutKind::Brightness => {
                let extra_mons = if self.brightness.monitors.len() > 1 {
                    self.brightness.monitors.len().min(3) as f32 * 44.0 + 26.0
                } else {
                    0.0
                };
                (312.0, 146.0 + extra_mons + 36.0)
            }
            FlyoutKind::Media => {
                let h = if self.media.current_lyric.is_empty() { 174.0 } else { 196.0 };
                (322.0, h)
            }
            FlyoutKind::Volume => {
                let dev_rows = self.audio_devices.len().clamp(1, 5) as f32;
                let h = 128.0 + dev_rows * 36.0 + 44.0;
                (312.0, h)
            }
            FlyoutKind::Battery => {
                let plan_rows = self.power_plans.len().clamp(1, 5) as f32;
                let h = 126.0 + plan_rows * 36.0 + 150.0;
                (304.0, h)
            }
            FlyoutKind::Clock => (316.0, 366.0),
            FlyoutKind::Settings => {
                let mon_h_dip = if self.mon_rect.bottom > self.mon_rect.top {
                    (self.mon_rect.bottom - self.mon_rect.top) as f32 * 96.0 / self.dpi.max(96.0)
                } else {
                    900.0
                };
                let max_h = (mon_h_dip - 68.0).max(320.0);
                (SETTINGS_PANEL_W_DIP, SETTINGS_PANEL_H_DIP.min(max_h))
            }
        }
    }

    fn settings_full_height_dip(&self) -> f32 {
        settings_tab_content_height_dip(
            self.settings_tab,
            self.settings_cfg.game_fullscreen_blacklist.len(),
        )
    }

    fn settings_max_scroll(&self) -> f32 {
        (self.settings_full_height_dip() - self.panel_h_dip).max(0.0)
    }

    fn spawn_audio_devices_refresh(&self) {
        if self.audio_loading.swap(true, Ordering::AcqRel) {
            return;
        }
        let hwnd_raw = self.hwnd.0 as isize;
        let slot = Arc::clone(&self.pending_audio_devices);
        let flag = Arc::clone(&self.audio_loading);
        let _ = std::thread::Builder::new()
            .name("deskpad-flyout-audio".to_string())
            .spawn(move || {
                let _com = ComGuard::init_sta();
                let devs = system_status::list_audio_output_devices();
                if let Ok(mut g) = slot.lock() {
                    *g = Some(devs);
                }
                flag.store(false, Ordering::Release);
                unsafe {
                    let _ = PostMessageW(
                        HWND(hwnd_raw as *mut _),
                        WM_FLYOUT_ASYNC_DATA,
                        WPARAM(1),
                        LPARAM(0),
                    );
                }
            });
    }

    fn spawn_power_plans_refresh(&self) {
        if self.power_loading.swap(true, Ordering::AcqRel) {
            return;
        }
        let hwnd_raw = self.hwnd.0 as isize;
        let slot = Arc::clone(&self.pending_power_plans);
        let flag = Arc::clone(&self.power_loading);
        let _ = std::thread::Builder::new()
            .name("deskpad-flyout-power".to_string())
            .spawn(move || {
                let plans = system_status::list_power_plans();
                if let Ok(mut g) = slot.lock() {
                    *g = Some(plans);
                }
                flag.store(false, Ordering::Release);
                unsafe {
                    let _ = PostMessageW(
                        HWND(hwnd_raw as *mut _),
                        WM_FLYOUT_ASYNC_DATA,
                        WPARAM(2),
                        LPARAM(0),
                    );
                }
            });
    }

    fn consume_async_data(&mut self) {
        let mut changed = false;
        let pending_audio = self
            .pending_audio_devices
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        if let Some(devs) = pending_audio {
            let same = self.audio_devices.len() == devs.len()
                && self
                    .audio_devices
                    .iter()
                    .zip(&devs)
                    .all(|(a, b)| a.id == b.id && a.is_default == b.is_default && a.name == b.name);
            if !same {
                self.audio_devices = devs;
                self.sync_audio_scroll_to_default();
                if self.kind == FlyoutKind::Volume {
                    changed = true;
                }
            }
        }
        let pending_power = self
            .pending_power_plans
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        if let Some(plans) = pending_power {
            let same = self.power_plans.len() == plans.len()
                && self
                    .power_plans
                    .iter()
                    .zip(&plans)
                    .all(|(a, b)| a.guid == b.guid && a.active == b.active && a.name == b.name);
            if !same {
                self.power_plans = plans;
                self.sync_power_scroll_to_active();
                if self.kind == FlyoutKind::Battery {
                    changed = true;
                }
            }
        }
        if changed && self.vis != FlyoutVis::Hidden {
            self.reposition_if_size_changed();
            self.request_render();
        }
    }

    fn start_anim_timer(&mut self) {
        if !self.anim_running {
            self.anim_running = true;
            self.last_frame = Instant::now();
            self.vsync = Some(VsyncSubscription::start(self.hwnd));
        }
    }

    fn stop_anim_timer(&mut self) {
        self.anim_running = false;
        self.vsync = None;
    }

    fn stop_timers(&mut self) {
        self.stop_anim_timer();
        unsafe {
            let _ = KillTimer(self.hwnd, FLYOUT_TICK_TIMER);
            let _ = KillTimer(self.hwnd, FLYOUT_MENU_WATCH_TIMER);
        }
    }

    fn panel_rect_dip(&self) -> D2D_RECT_F {
        rect(0.0, 0.0, self.panel_w_dip, self.panel_h_dip)
    }

    fn content_rect_dip(&self) -> D2D_RECT_F {
        let dir = match self.anchor_edge {
            FlyoutAnchorEdge::Top => -10.0,
            FlyoutAnchorEdge::Bottom => 10.0,
        };
        let slide = (1.0 - anim::ease_out_quint(self.anim_t)) * dir;
        rect(0.0, slide, self.panel_w_dip, self.panel_h_dip + slide)
    }

    fn request_render(&mut self) {
        if self.vis == FlyoutVis::Hidden {
            return;
        }
        self.needs_render = true;
        if !self.anim_running && self.last_render.elapsed() >= Duration::from_millis(5) {
            self.render_frame();
        } else {
            self.start_anim_timer();
        }
    }

    fn tick_animation(&mut self) {
        let now = Instant::now();
        let dt = now
            .duration_since(self.last_frame)
            .as_secs_f32()
            .clamp(0.001, 0.05);
        self.last_frame = now;

        let mut animating = false;
        let mut reached_final_open = false;
        match self.vis {
            FlyoutVis::Hidden => {
                self.stop_anim_timer();
                return;
            }
            FlyoutVis::Opening => {
                self.anim_t = (self.anim_t + dt / 0.19).min(1.0);
                if self.anim_t >= 1.0 {
                    self.vis = FlyoutVis::Open;
                    reached_final_open = true;
                } else {
                    animating = true;
                }
            }
            FlyoutVis::Open => {}
        }

        // Smooth tactile springs for Volume/Brightness bars & Bluetooth / Wi-Fi toggle switches
        if self.kind == FlyoutKind::Volume {
            let target_vol = if self.status.muted {
                0.0
            } else {
                (self.status.volume_percent as f32 / 100.0).clamp(0.0, 1.0)
            };
            if self.dragging_volume {
                self.vol_spring.snap(target_vol);
            } else {
                animating |= self
                    .vol_spring
                    .step(target_vol, dt, 520.0, 38.0, 0.002, 0.01);
            }
        } else if self.kind == FlyoutKind::Brightness {
            let target_b = (self.brightness.percent as f32 / 100.0).clamp(0.0, 1.0);
            if self.dragging_brightness.is_some() {
                self.bright_spring.snap(target_b);
            } else {
                animating |= self
                    .bright_spring
                    .step(target_b, dt, 520.0, 38.0, 0.002, 0.01);
            }
        } else if self.kind == FlyoutKind::Bluetooth {
            let target_bt = if self.connectivity.summary.bt_enabled { 1.0 } else { 0.0 };
            animating |= self
                .bt_switch_spring
                .step(target_bt, dt, 460.0, 34.0, 0.003, 0.01);
        } else if self.kind == FlyoutKind::Network {
            let target_wifi = if self.connectivity.summary.wifi_enabled { 1.0 } else { 0.0 };
            animating |= self
                .wifi_switch_spring
                .step(target_wifi, dt, 460.0, 34.0, 0.003, 0.01);
        }

        if animating || reached_final_open || self.needs_render {
            self.render_frame();
        }
        if !animating && self.vis == FlyoutVis::Open {
            self.stop_anim_timer();
        }
    }

    fn render_frame(&mut self) {
        if self.vis == FlyoutVis::Hidden {
            return;
        }
        self.needs_render = false;
        self.last_render = Instant::now();
        let alpha = anim::ease_out_quint(self.anim_t).clamp(0.0, 1.0);
        let bounds = self.panel_rect_dip();
        let p = self.content_rect_dip();

        // Pass 1: Clear DirectComposition overlay to alpha=0 so genuine real-time DWM Acrylic blur shines through!
        self.renderer.begin_transparent_overlay_frame();

        // Pass 2: Crisp Liquid Glass Fresnel specular rim & delicate top light sheen over native DWM blur
        self.draw_liquid_glass_rim(bounds, alpha);

        // Pass 3: Custom panel content
        match self.kind {
            FlyoutKind::Tray => self.draw_tray_panel(p, alpha),
            FlyoutKind::Bluetooth => self.draw_bluetooth_panel(p, alpha),
            FlyoutKind::Network => self.draw_network_panel(p, alpha),
            FlyoutKind::Brightness => self.draw_brightness_panel(p, alpha),
            FlyoutKind::Media => self.draw_media_panel(p, alpha),
            FlyoutKind::Volume => self.draw_volume_panel(p, alpha),
            FlyoutKind::Battery => self.draw_battery_panel(p, alpha),
            FlyoutKind::Clock => self.draw_clock_panel(p, alpha),
            FlyoutKind::Settings => self.draw_settings_panel(p, alpha),
        }

        // Auto-recover from GPU device loss / D2DERR_RECREATE_TARGET cleanly
        if self.renderer.end_frame() {
            for it in &self.tray_icons {
                if let Some(ref px) = it.pixels {
                    self.renderer.set_icon(&it.bitmap_key(), px);
                }
            }
            if let Some(ref px) = self.media.thumbnail {
                self.renderer.set_icon("media:cover", px);
            }
            apply_dwm_realtime_glass(self.hwnd, self.pal());
            self.needs_render = true;
            self.start_anim_timer();
        }
    }

    /// Draws a delicate Liquid Glass Fresnel specular highlight rim (matching Win11 8px DWMWCP_ROUND)
    /// directly over the genuine real-time DWM Acrylic transparent blur.
    fn draw_liquid_glass_rim(&self, bounds: D2D_RECT_F, alpha: f32) {
        let rim = rect(
            bounds.left + 0.5,
            bounds.top + 0.5,
            bounds.right - 0.5,
            bounds.bottom - 0.5,
        );
        let pal = self.pal();
        self.renderer.stroke_rr(
            rim,
            8.0,
            1.0,
            rgba(pal.border_outer.r, pal.border_outer.g, pal.border_outer.b, pal.border_outer.a * alpha),
        );
    }

    // ==================== LIQUID GLASS SYSTEM TRAY PANEL (COMPACT) ====================

    fn tray_max_scroll_row(&self) -> usize {
        let cols = self.tray_cols().max(1);
        let total_rows = self.tray_icons.len().div_ceil(cols);
        total_rows.saturating_sub(5)
    }

    fn clamp_tray_scroll(&mut self) {
        let max_row = self.tray_max_scroll_row();
        if self.tray_scroll_row > max_row {
            self.tray_scroll_row = max_row;
        }
    }

    fn sync_audio_scroll_to_default(&mut self) {
        let max_off = self.audio_devices.len().saturating_sub(5);
        self.audio_scroll_offset = self.audio_scroll_offset.min(max_off);
        if let Some(def_idx) = self.audio_devices.iter().position(|d| d.is_default) {
            if def_idx < self.audio_scroll_offset {
                self.audio_scroll_offset = def_idx;
            } else if def_idx >= self.audio_scroll_offset + 5 {
                self.audio_scroll_offset = (def_idx + 1 - 5).min(max_off);
            }
        }
    }

    fn sync_power_scroll_to_active(&mut self) {
        let max_off = self.power_plans.len().saturating_sub(5);
        self.power_scroll_offset = self.power_scroll_offset.min(max_off);
        if let Some(act_idx) = self.power_plans.iter().position(|p| p.active) {
            if act_idx < self.power_scroll_offset {
                self.power_scroll_offset = act_idx;
            } else if act_idx >= self.power_scroll_offset + 5 {
                self.power_scroll_offset = (act_idx + 1 - 5).min(max_off);
            }
        }
    }

    fn tray_cell_rect(&self, p: D2D_RECT_F, idx: usize) -> D2D_RECT_F {
        let cols = self.tray_cols();
        let grid_left = p.left + 12.0;
        let grid_top = p.top + 32.0;
        let col = (idx % cols) as f32;
        let row = (idx / cols) as f32;
        let x = grid_left + col * TRAY_CELL_W;
        let y = grid_top + row * TRAY_CELL_H;
        rect(x + 2.0, y + 2.0, x + TRAY_CELL_W - 2.0, y + TRAY_CELL_H - 2.0)
    }

    fn tray_pin_rect(&self, cell: D2D_RECT_F) -> D2D_RECT_F {
        rect(cell.right - 13.0, cell.top + 1.0, cell.right - 1.0, cell.top + 13.0)
    }

    fn draw_tray_panel(&self, p: D2D_RECT_F, alpha: f32) {
        let (header_text, header_col) = match self.hovered {
            Some(FlyoutHit::TrayPinBtn(i)) => {
                let pinned = self
                    .tray_icons
                    .get(i)
                    .map(|it| self.tray_pinned_keys.iter().any(|k| k == &it.pin_key))
                    .unwrap_or(false);
                (
                    if pinned { "取消置顶" } else { "置顶到顶栏" }.to_string(),
                    self.accent_col(0.94 * alpha),
                )
            }
            Some(FlyoutHit::TrayIcon(i)) => (
                self.tray_icons
                    .get(i)
                    .map(|it| it.display_label())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| "托盘".to_string()),
                self.ink(0.94 * alpha),
            ),
            _ => {
                if let Some((ref msg, since)) = self.tray_notice {
                    if since.elapsed().as_secs() < 6 {
                        (msg.clone(), self.pal().amber)
                    } else {
                        ("托盘".to_string(), self.ink(0.94 * alpha))
                    }
                } else {
                    ("托盘".to_string(), self.ink(0.94 * alpha))
                }
            }
        };
        self.renderer.draw_text(
            &header_text,
            &self.renderer.fmt_body,
            rect(p.left + 14.0, p.top + 8.0, p.right - 38.0, p.top + 28.0),
            header_col,
        );
        let badge = format!("{}", self.tray_icons.len());
        self.renderer.draw_text(
            &badge,
            &self.renderer.fmt_body_right,
            rect(p.right - 38.0, p.top + 8.0, p.right - 14.0, p.top + 28.0),
            self.ink(0.62 * alpha),
        );

        let cols = self.tray_cols();
        let max_show = cols * 5;
        let max_scroll_row = self.tray_max_scroll_row();
        let scroll_row = self.tray_scroll_row.min(max_scroll_row);
        let start_idx = scroll_row * cols;
        if self.tray_icons.is_empty() {
            self.renderer.draw_text(
                "暂无托盘图标",
                &self.renderer.fmt_small_center,
                rect(p.left + 12.0, p.top + 36.0, p.right - 12.0, p.top + 68.0),
                self.ink(0.56 * alpha),
            );
        } else {
            for (vis_slot, item) in self
                .tray_icons
                .iter()
                .skip(start_idx)
                .take(max_show)
                .enumerate()
            {
                let i = start_idx + vis_slot;
                let cell = self.tray_cell_rect(p, vis_slot);
                let pin_r = self.tray_pin_rect(cell);
                let is_pinned = self.tray_pinned_keys.iter().any(|k| k == &item.pin_key);
                let cell_hov = self.hovered == Some(FlyoutHit::TrayIcon(i))
                    || self.hovered == Some(FlyoutHit::TrayPinBtn(i));
                let pin_hov = self.hovered == Some(FlyoutHit::TrayPinBtn(i));

                if cell_hov {
                    self.renderer
                        .fill_rr(cell, 9.0, self.surface(0.17, 0.10, alpha));
                    self.renderer
                        .stroke_rr(cell, 9.0, 1.0, self.surface(0.28, 0.18, alpha));
                }

                let cx = (cell.left + cell.right) * 0.5;
                let cy = (cell.top + cell.bottom) * 0.5;
                let lift = if cell_hov { -1.0 } else { 0.0 };
                let icon_r = rect(cx - 10.0, cy - 10.0 + lift, cx + 10.0, cy + 10.0 + lift);
                let icon_alpha = if item.blink_dimmed { alpha * 0.20 } else { alpha };
                if let Some(bmp) = self.renderer.get_icon(&item.bitmap_key()) {
                    self.renderer.draw_bitmap(bmp, icon_r, icon_alpha);
                }
                if self.tray_alerted_keys.contains(&item.pin_key) {
                    let dx = cell.left + 7.5;
                    let dy = cell.top + 7.5;
                    self.renderer
                        .fill_circle(dx, dy, 4.0, rgba(1.0, 0.30, 0.28, 0.28 * alpha));
                    self.renderer
                        .fill_circle(dx, dy, 2.5, rgba(1.0, 0.26, 0.24, 0.98 * alpha));
                }

                if is_pinned || cell_hov {
                    let px = (pin_r.left + pin_r.right) * 0.5;
                    let py = (pin_r.top + pin_r.bottom) * 0.5;
                    if pin_hov {
                        self.renderer
                            .fill_circle(px, py, 5.2, self.surface(0.24, 0.16, alpha));
                    }
                    let dot_col = if is_pinned {
                        self.accent_col(0.96 * alpha)
                    } else if pin_hov {
                        self.ink(0.90 * alpha)
                    } else {
                        self.ink(0.38 * alpha)
                    };
                    self.renderer
                        .fill_circle(px, py, if is_pinned { 2.8 } else { 2.2 }, dot_col);
                }
            }
        }
    }

    // ==================== BLUETOOTH PANEL ====================

    fn bt_toggle_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        rect(p.right - 58.0, p.top + 15.0, p.right - 16.0, p.top + 37.0)
    }

    fn draw_bluetooth_panel(&self, p: D2D_RECT_F, alpha: f32) {
        let sum = &self.connectivity.summary;
        let pal = self.pal();

        self.renderer.draw_text(
            "蓝牙",
            &self.renderer.fmt_title,
            rect(p.left + 18.0, p.top + 14.0, p.right - 72.0, p.top + 38.0),
            self.ink(0.96 * alpha),
        );
        if sum.bt_available {
            self.draw_toggle_pill(
                self.bt_toggle_rect(p),
                self.bt_switch_spring.pos,
                self.hovered == Some(FlyoutHit::BtToggle),
                alpha,
            );
        }

        let status_txt = if let Some(ref busy) = self.connectivity.busy_notice {
            busy.clone()
        } else if !self.connectivity.initialized {
            "正在读取蓝牙状态...".to_string()
        } else if !sum.bt_available {
            "未检测到可用的蓝牙适配器".to_string()
        } else if sum.bt_enabled {
            if sum.bt_connected_count > 0 {
                format!("已开启 · {} 台设备已连接（点击设备直连/断开）", sum.bt_connected_count)
            } else {
                "已开启 · 点击下方设备尝试直接连接".to_string()
            }
        } else {
            "蓝牙已关闭 · 点击右上角开关开启".to_string()
        };
        self.renderer.draw_text(
            &status_txt,
            &self.renderer.fmt_small,
            rect(p.left + 18.0, p.top + 42.0, p.right - 18.0, p.top + 60.0),
            if sum.bt_enabled && sum.bt_connected_count > 0 {
                self.accent_col(0.92 * alpha)
            } else {
                self.ink(0.64 * alpha)
            },
        );

        let sec_y = p.top + 68.0;
        self.renderer.draw_line(
            p.left + 16.0,
            sec_y,
            p.right - 16.0,
            sec_y,
            1.0,
            self.surface(0.12, 0.12, alpha),
        );
        self.renderer.draw_text(
            "已配对设备",
            &self.renderer.fmt_small,
            rect(p.left + 18.0, sec_y + 8.0, p.right - 18.0, sec_y + 26.0),
            self.ink(0.58 * alpha),
        );

        let list_top = sec_y + 30.0;
        if self.connectivity.bt_devices.is_empty() {
            let empty_msg = if !self.connectivity.initialized {
                "正在扫描已配对蓝牙设备..."
            } else {
                "暂无已配对蓝牙设备"
            };
            self.renderer.draw_text(
                empty_msg,
                &self.renderer.fmt_small,
                rect(p.left + 18.0, list_top, p.right - 18.0, list_top + 34.0),
                self.ink(0.54 * alpha),
            );
        } else {
            for (i, dev) in self.connectivity.bt_devices.iter().take(6).enumerate() {
                let ry = list_top + i as f32 * 38.0;
                let rr = rect(p.left + 12.0, ry, p.right - 12.0, ry + 34.0);
                let hov = self.hovered == Some(FlyoutHit::BtDevice(i));

                if dev.connected {
                    self.renderer.fill_rr(
                        rr,
                        10.0,
                        rgba(
                            pal.row_active_bg.r,
                            pal.row_active_bg.g,
                            pal.row_active_bg.b,
                            (pal.row_active_bg.a + if hov { 0.08 } else { 0.0 }) * alpha,
                        ),
                    );
                    self.renderer.stroke_rr(
                        rr,
                        10.0,
                        1.0,
                        rgba(
                            pal.row_active_border.r,
                            pal.row_active_border.g,
                            pal.row_active_border.b,
                            pal.row_active_border.a * alpha,
                        ),
                    );
                } else if hov {
                    self.renderer
                        .fill_rr(rr, 10.0, self.surface(0.11, 0.08, alpha));
                }

                let bx = rr.left + 17.0;
                let by = (rr.top + rr.bottom) * 0.5;
                self.renderer.fill_circle(
                    bx,
                    by,
                    10.5,
                    if dev.connected {
                        rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.34 * alpha)
                    } else {
                        self.surface(0.10, 0.08, alpha)
                    },
                );
                self.draw_bt_rune_small(
                    bx,
                    by,
                    if dev.connected {
                        self.accent_col(0.98 * alpha)
                    } else {
                        self.ink(0.74 * alpha)
                    },
                );

                self.renderer.draw_text(
                    &dev.name,
                    &self.renderer.fmt_body,
                    rect(rr.left + 34.0, rr.top, rr.right - 68.0, rr.bottom),
                    self.ink((if dev.connected { 0.98 } else { 0.86 }) * alpha),
                );

                let tag = if hov {
                    if dev.connected { "断开" } else { "连接" }
                } else if dev.connected {
                    "已连接"
                } else if dev.is_ble {
                    "低功耗"
                } else {
                    "已配对"
                };
                self.renderer.draw_text(
                    tag,
                    &self.renderer.fmt_body_right,
                    rect(rr.right - 64.0, rr.top, rr.right - 12.0, rr.bottom),
                    if dev.connected || hov {
                        self.accent_col(0.96 * alpha)
                    } else {
                        self.ink(0.46 * alpha)
                    },
                );
            }
        }

        let (btn_l, btn_r) = self.footer_two_btn_rects(p);
        self.draw_footer_btn(btn_l, "刷新列表", self.hovered == Some(FlyoutHit::BtRefresh), alpha);
        self.draw_footer_btn(btn_r, "系统蓝牙设置", self.hovered == Some(FlyoutHit::BtSettings), alpha);
    }

    // ==================== NETWORK & WI-FI PANEL ====================

    fn wifi_toggle_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        rect(p.right - 58.0, p.top + 15.0, p.right - 16.0, p.top + 37.0)
    }

    fn wifi_disconnect_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        let card_top = p.top + 46.0 + if self.connectivity.summary.ethernet_connected { 38.0 } else { 0.0 };
        rect(p.right - 74.0, card_top + 14.0, p.right - 22.0, card_top + 38.0)
    }

    fn wifi_pwd_rects(&self, p: D2D_RECT_F) -> (D2D_RECT_F, D2D_RECT_F, D2D_RECT_F, D2D_RECT_F, D2D_RECT_F) {
        let eth_extra = if self.connectivity.summary.ethernet_connected { 38.0 } else { 0.0 };
        let card_top = p.top + 106.0 + eth_extra;
        let container = rect(p.left + 14.0, card_top, p.right - 14.0, card_top + 68.0);
        let input_r = rect(container.left + 10.0, container.top + 28.0, container.right - 102.0, container.top + 56.0);
        let eye_r = rect(input_r.right - 26.0, input_r.top + 2.0, input_r.right - 2.0, input_r.bottom - 2.0);
        let submit_r = rect(input_r.right + 6.0, input_r.top, container.right - 50.0, input_r.bottom);
        let cancel_r = rect(submit_r.right + 4.0, input_r.top, container.right - 8.0, input_r.bottom);
        (container, input_r, eye_r, submit_r, cancel_r)
    }

    fn wifi_list_top(&self, p: D2D_RECT_F) -> f32 {
        let eth_extra = if self.connectivity.summary.ethernet_connected { 38.0 } else { 0.0 };
        let pwd_extra = if self.wifi_pwd_target.is_some() { 76.0 } else { 0.0 };
        p.top + 140.0 + eth_extra + pwd_extra
    }

    fn draw_network_panel(&self, p: D2D_RECT_F, alpha: f32) {
        let sum = &self.connectivity.summary;
        let pal = self.pal();

        self.renderer.draw_text(
            "网络与 Wi-Fi",
            &self.renderer.fmt_title,
            rect(p.left + 18.0, p.top + 14.0, p.right - 72.0, p.top + 38.0),
            self.ink(0.96 * alpha),
        );
        if sum.wifi_available {
            self.draw_toggle_pill(
                self.wifi_toggle_rect(p),
                self.wifi_switch_spring.pos,
                self.hovered == Some(FlyoutHit::WifiToggle),
                alpha,
            );
        }

        let mut cur_y = p.top + 46.0;

        if sum.ethernet_connected {
            let eth_r = rect(p.left + 14.0, cur_y, p.right - 14.0, cur_y + 30.0);
            self.renderer
                .fill_rr(eth_r, 9.0, rgba(pal.green_soft.r, pal.green_soft.g, pal.green_soft.b, pal.green_soft.a * alpha));
            self.renderer
                .stroke_rr(eth_r, 9.0, 1.0, rgba(pal.green.r, pal.green.g, pal.green.b, 0.36 * alpha));
            let label = if sum.local_ip.is_empty() {
                format!("有线连接 · {}", sum.ethernet_name)
            } else {
                format!("有线连接 · {}", sum.local_ip)
            };
            self.renderer.draw_text(
                &label,
                &self.renderer.fmt_small,
                rect(eth_r.left + 12.0, eth_r.top, eth_r.right - 12.0, eth_r.bottom),
                rgba(pal.green.r, pal.green.g, pal.green.b, 0.96 * alpha),
            );
            cur_y += 38.0;
        }

        let card_r = rect(p.left + 14.0, cur_y, p.right - 14.0, cur_y + 52.0);
        let card_bg = if sum.wifi_connected {
            rgba(pal.row_active_bg.r, pal.row_active_bg.g, pal.row_active_bg.b, pal.row_active_bg.a * alpha)
        } else {
            self.surface(0.08, 0.06, alpha)
        };
        let card_rim = if sum.wifi_connected {
            rgba(pal.row_active_border.r, pal.row_active_border.g, pal.row_active_border.b, pal.row_active_border.a * alpha)
        } else {
            self.surface(0.14, 0.12, alpha)
        };
        self.renderer.fill_rr(card_r, 11.0, card_bg);
        self.renderer.stroke_rr(card_r, 11.0, 1.0, card_rim);

        let icon_cx = card_r.left + 22.0;
        let icon_cy = (card_r.top + card_r.bottom) * 0.5;
        self.draw_wifi_signal_glyph(
            icon_cx,
            icon_cy,
            if sum.wifi_connected { sum.wifi_signal } else { 0 },
            sum.wifi_enabled || sum.wifi_connected,
            alpha,
        );

        let primary_title = if let Some(ref busy) = self.connectivity.busy_notice {
            busy.clone()
        } else if !self.connectivity.initialized {
            "正在获取网络状态...".to_string()
        } else if sum.wifi_connected {
            sum.wifi_ssid.clone()
        } else if sum.wifi_enabled {
            "Wi-Fi 已开启 · 未连接".to_string()
        } else if sum.wifi_available {
            "Wi-Fi 已关闭".to_string()
        } else {
            "未检测到无线网卡".to_string()
        };
        let right_pad = if sum.wifi_connected { 74.0 } else { 14.0 };
        self.renderer.draw_text(
            &primary_title,
            &self.renderer.fmt_body,
            rect(card_r.left + 40.0, card_r.top + 6.0, card_r.right - right_pad, card_r.top + 27.0),
            self.ink(0.96 * alpha),
        );

        let sub_txt = if sum.wifi_connected {
            if sum.local_ip.is_empty() {
                format!("已连接 · 信号强度 {}%", sum.wifi_signal)
            } else {
                format!("信号 {}% · {}", sum.wifi_signal, sum.local_ip)
            }
        } else if sum.ethernet_connected {
            "当前正在使用有线以太网".to_string()
        } else if sum.wifi_enabled {
            "点击任意网络即可连接（新网络支持输密码）".to_string()
        } else {
            "点击右上角开关即可重新启用".to_string()
        };
        self.renderer.draw_text(
            &sub_txt,
            &self.renderer.fmt_small,
            rect(card_r.left + 40.0, card_r.top + 26.0, card_r.right - right_pad, card_r.bottom - 5.0),
            self.ink(0.64 * alpha),
        );

        if sum.wifi_connected {
            let disc_r = self.wifi_disconnect_rect(p);
            let dhov = self.hovered == Some(FlyoutHit::WifiDisconnect);
            self.renderer.fill_rr(
                disc_r,
                8.0,
                self.surface(if dhov { 0.24 } else { 0.13 }, if dhov { 0.14 } else { 0.08 }, alpha),
            );
            self.renderer.draw_text(
                "断开",
                &self.renderer.fmt_small_center,
                disc_r,
                self.ink(0.94 * alpha),
            );
        }

        // Inline Password Prompt Card when connecting to an unsaved secured Wi-Fi
        let mut sec_y = card_r.bottom + 10.0;
        if let Some(ref target) = self.wifi_pwd_target {
            let (box_r, input_r, eye_r, submit_r, cancel_r) = self.wifi_pwd_rects(p);
            self.renderer.fill_rr(
                box_r,
                10.0,
                rgba(pal.row_active_bg.r, pal.row_active_bg.g, pal.row_active_bg.b, pal.row_active_bg.a * alpha),
            );
            self.renderer.stroke_rr(
                box_r,
                10.0,
                1.0,
                rgba(pal.input_border.r, pal.input_border.g, pal.input_border.b, pal.input_border.a * alpha),
            );
            let prompt_lbl = format!("输入「{}」的密码（Enter 连接 / Ctrl+V 粘贴）", target.ssid);
            self.renderer.draw_text(
                &prompt_lbl,
                &self.renderer.fmt_small,
                rect(box_r.left + 10.0, box_r.top + 5.0, box_r.right - 10.0, box_r.top + 23.0),
                self.ink(0.90 * alpha),
            );
            self.renderer.fill_rr(
                input_r,
                7.0,
                rgba(pal.input_bg.r, pal.input_bg.g, pal.input_bg.b, pal.input_bg.a * alpha),
            );
            self.renderer.stroke_rr(
                input_r,
                7.0,
                1.0,
                rgba(pal.input_border.r, pal.input_border.g, pal.input_border.b, 0.72 * alpha),
            );
            let display_pwd = if self.wifi_pwd_text.is_empty() {
                "请输入密码...".to_string()
            } else if self.wifi_pwd_reveal {
                format!("{}|", self.wifi_pwd_text)
            } else {
                format!("{}|", "•".repeat(self.wifi_pwd_text.chars().count()))
            };
            self.renderer.draw_text(
                &display_pwd,
                &self.renderer.fmt_small,
                rect(input_r.left + 8.0, input_r.top, eye_r.left - 2.0, input_r.bottom),
                if self.wifi_pwd_text.is_empty() {
                    self.ink(0.45 * alpha)
                } else {
                    self.ink(0.96 * alpha)
                },
            );
            // Eye show/hide button
            self.renderer.draw_text(
                if self.wifi_pwd_reveal { "隐" } else { "显" },
                &self.renderer.fmt_small_center,
                eye_r,
                if self.hovered == Some(FlyoutHit::WifiPwdReveal) {
                    self.accent_col(0.98 * alpha)
                } else {
                    self.ink(0.62 * alpha)
                },
            );

            let sub_hov = self.hovered == Some(FlyoutHit::WifiPwdSubmit);
            self.renderer.fill_rr(
                submit_r,
                7.0,
                rgba(pal.accent.r, pal.accent.g, pal.accent.b, (if sub_hov { 0.98 } else { 0.84 }) * alpha),
            );
            self.renderer.draw_text(
                "连接",
                &self.renderer.fmt_small_center,
                submit_r,
                rgba(1.0, 1.0, 1.0, 0.98 * alpha),
            );

            let can_hov = self.hovered == Some(FlyoutHit::WifiPwdCancel);
            self.renderer.fill_rr(
                cancel_r,
                7.0,
                self.surface(if can_hov { 0.22 } else { 0.12 }, if can_hov { 0.14 } else { 0.08 }, alpha),
            );
            self.renderer.draw_text(
                "取消",
                &self.renderer.fmt_small_center,
                cancel_r,
                self.ink(0.88 * alpha),
            );
            sec_y = box_r.bottom + 8.0;
        }

        self.renderer.draw_line(
            p.left + 16.0,
            sec_y,
            p.right - 16.0,
            sec_y,
            1.0,
            self.surface(0.12, 0.12, alpha),
        );
        self.renderer.draw_text(
            "附近 WLAN 网络",
            &self.renderer.fmt_small,
            rect(p.left + 18.0, sec_y + 8.0, p.right - 18.0, sec_y + 26.0),
            self.ink(0.58 * alpha),
        );

        let list_top = self.wifi_list_top(p);
        if !sum.wifi_enabled {
            self.renderer.draw_text(
                "开启 Wi-Fi 后将自动显示附近可用网络",
                &self.renderer.fmt_small,
                rect(p.left + 18.0, list_top, p.right - 18.0, list_top + 32.0),
                self.ink(0.52 * alpha),
            );
        } else if self.connectivity.wifi_networks.is_empty() {
            self.renderer.draw_text(
                "暂未发现附近 Wi-Fi（可点击重新扫描）",
                &self.renderer.fmt_small,
                rect(p.left + 18.0, list_top, p.right - 18.0, list_top + 32.0),
                self.ink(0.56 * alpha),
            );
        } else {
            for (i, net) in self.connectivity.wifi_networks.iter().take(6).enumerate() {
                let ry = list_top + i as f32 * 36.0;
                let rr = rect(p.left + 12.0, ry, p.right - 12.0, ry + 32.0);
                let hov = self.hovered == Some(FlyoutHit::WifiNetwork(i));

                if net.connected {
                    self.renderer.fill_rr(
                        rr,
                        10.0,
                        rgba(
                            pal.row_active_bg.r,
                            pal.row_active_bg.g,
                            pal.row_active_bg.b,
                            (pal.row_active_bg.a + if hov { 0.08 } else { 0.0 }) * alpha,
                        ),
                    );
                    self.renderer.stroke_rr(
                        rr,
                        10.0,
                        1.0,
                        rgba(
                            pal.row_active_border.r,
                            pal.row_active_border.g,
                            pal.row_active_border.b,
                            pal.row_active_border.a * alpha,
                        ),
                    );
                } else if hov {
                    self.renderer
                        .fill_rr(rr, 10.0, self.surface(0.11, 0.08, alpha));
                }

                self.draw_wifi_signal_glyph(
                    rr.left + 17.0,
                    (rr.top + rr.bottom) * 0.5,
                    net.signal,
                    true,
                    alpha,
                );

                self.renderer.draw_text(
                    &net.ssid,
                    &self.renderer.fmt_body,
                    rect(rr.left + 34.0, rr.top, rr.right - 68.0, rr.bottom),
                    self.ink((if net.connected { 0.98 } else { 0.86 }) * alpha),
                );

                let badge = if net.connected {
                    "已连接"
                } else if !net.profile_name.is_empty() {
                    "已保存"
                } else if net.secured {
                    "需密码"
                } else {
                    "开放"
                };
                self.renderer.draw_text(
                    badge,
                    &self.renderer.fmt_body_right,
                    rect(rr.right - 66.0, rr.top, rr.right - 12.0, rr.bottom),
                    if net.connected {
                        self.accent_col(0.96 * alpha)
                    } else if !net.profile_name.is_empty() {
                        self.ink(0.72 * alpha)
                    } else {
                        self.ink(0.46 * alpha)
                    },
                );
            }
        }

        let (btn_l, btn_r) = self.footer_two_btn_rects(p);
        self.draw_footer_btn(btn_l, "重新扫描", self.hovered == Some(FlyoutHit::WifiScan), alpha);
        self.draw_footer_btn(btn_r, "系统网络设置", self.hovered == Some(FlyoutHit::NetSettings), alpha);
    }

    // ==================== BRIGHTNESS PANEL ====================

    fn bright_master_slider_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        rect(p.left + 52.0, p.top + 54.0, p.right - 16.0, p.top + 78.0)
    }

    fn bright_preset_rects(&self, p: D2D_RECT_F) -> [(D2D_RECT_F, u8); 4] {
        let gap = 7.0;
        let bw = (p.right - p.left - 32.0 - gap * 3.0) / 4.0;
        let top = p.top + 92.0;
        let bot = top + 26.0;
        [
            (rect(p.left + 16.0, top, p.left + 16.0 + bw, bot), 25),
            (rect(p.left + 16.0 + (bw + gap), top, p.left + 16.0 + bw * 2.0 + gap, bot), 50),
            (rect(p.left + 16.0 + (bw + gap) * 2.0, top, p.left + 16.0 + bw * 3.0 + gap * 2.0, bot), 75),
            (rect(p.left + 16.0 + (bw + gap) * 3.0, top, p.right - 16.0, bot), 100),
        ]
    }

    fn draw_brightness_panel(&self, p: D2D_RECT_F, alpha: f32) {
        let pal = self.pal();
        self.renderer.draw_text(
            "屏幕亮度",
            &self.renderer.fmt_title,
            rect(p.left + 18.0, p.top + 14.0, p.right - 88.0, p.top + 38.0),
            self.ink(0.96 * alpha),
        );
        let pct_s = if self.brightness.available {
            format!("{}%", self.brightness.percent)
        } else {
            "不可用".to_string()
        };
        self.renderer.draw_text(
            &pct_s,
            &self.renderer.fmt_body_right,
            rect(p.right - 88.0, p.top + 14.0, p.right - 18.0, p.top + 38.0),
            self.accent_col(0.94 * alpha),
        );

        // Sun badge + main brightness slider
        let sun_r = rect(p.left + 16.0, p.top + 50.0, p.left + 46.0, p.top + 80.0);
        self.renderer.fill_rr(sun_r, 10.0, self.surface(0.09, 0.07, alpha));
        self.draw_sun_glyph(
            (sun_r.left + sun_r.right) * 0.5,
            (sun_r.top + sun_r.bottom) * 0.5,
            self.ink(0.92 * alpha),
        );

        let track_r = self.bright_master_slider_rect(p);
        self.draw_glass_slider(track_r, self.bright_spring.pos, alpha);

        // Quick preset chips
        for (pr, pct) in self.bright_preset_rects(p) {
            let active = self.brightness.available && (self.brightness.percent as i32 - pct as i32).abs() <= 2;
            let hov = self.hovered == Some(FlyoutHit::BrightPreset(pct));
            if active {
                self.renderer.fill_rr(pr, 8.0, rgba(pal.row_active_bg.r, pal.row_active_bg.g, pal.row_active_bg.b, pal.row_active_bg.a * alpha));
                self.renderer.stroke_rr(pr, 8.0, 1.0, rgba(pal.row_active_border.r, pal.row_active_border.g, pal.row_active_border.b, pal.row_active_border.a * alpha));
            } else {
                self.renderer.fill_rr(pr, 8.0, self.surface(if hov { 0.16 } else { 0.08 }, if hov { 0.12 } else { 0.06 }, alpha));
            }
            self.renderer.draw_text(
                &format!("{}%", pct),
                &self.renderer.fmt_small_center,
                pr,
                if active { self.accent_col(0.98 * alpha) } else { self.ink(0.84 * alpha) },
            );
        }

        // Individual monitor sliders if both internal + external displays are present
        if self.brightness.monitors.len() > 1 {
            let sec_y = p.top + 130.0;
            self.renderer.draw_line(
                p.left + 16.0,
                sec_y,
                p.right - 16.0,
                sec_y,
                1.0,
                self.surface(0.12, 0.12, alpha),
            );
            self.renderer.draw_text(
                "分屏亮度调节",
                &self.renderer.fmt_small,
                rect(p.left + 18.0, sec_y + 6.0, p.right - 18.0, sec_y + 22.0),
                self.ink(0.58 * alpha),
            );
            for (i, mon) in self.brightness.monitors.iter().take(3).enumerate() {
                let y = sec_y + 26.0 + i as f32 * 44.0;
                self.renderer.draw_text(
                    &mon.label,
                    &self.renderer.fmt_small,
                    rect(p.left + 18.0, y, p.right - 64.0, y + 18.0),
                    self.ink(0.84 * alpha),
                );
                self.renderer.draw_text(
                    &format!("{}%", mon.percent),
                    &self.renderer.fmt_body_right,
                    rect(p.right - 64.0, y, p.right - 18.0, y + 18.0),
                    self.ink(0.68 * alpha),
                );
                let sr = rect(p.left + 16.0, y + 20.0, p.right - 16.0, y + 36.0);
                self.draw_glass_slider(sr, mon.percent as f32 / 100.0, alpha);
            }
        }

        let foot_r = rect(p.left + 14.0, p.bottom - 38.0, p.right - 14.0, p.bottom - 12.0);
        self.draw_footer_btn(foot_r, "打开系统显示设置", self.hovered == Some(FlyoutHit::DisplaySettings), alpha);
    }

    fn draw_sun_glyph(&self, cx: f32, cy: f32, col: D2D1_COLOR_F) {
        self.renderer.fill_circle(cx, cy, 3.6, col);
        for k in 0..8 {
            let ang = (k as f32) * std::f32::consts::FRAC_PI_4;
            let (s, c) = ang.sin_cos();
            self.renderer.draw_line(
                cx + c * 5.6,
                cy + s * 5.6,
                cx + c * 8.0,
                cy + s * 8.0,
                1.4,
                col,
            );
        }
    }

    fn draw_glass_slider(&self, track_r: D2D_RECT_F, frac_raw: f32, alpha: f32) {
        let h = track_r.bottom - track_r.top;
        let rad = h * 0.5;
        let pal = self.pal();
        self.renderer
            .fill_rr(track_r, rad, self.surface(0.12, 0.11, alpha));
        self.renderer
            .stroke_rr(track_r, rad, 1.0, self.surface(0.16, 0.14, alpha));

        let frac = frac_raw.clamp(0.0, 1.0);
        let track_w = track_r.right - track_r.left;
        let fill_w = (track_w * frac).max(if frac > 0.0 { h.max(18.0) } else { 0.0 });
        if fill_w > 0.5 {
            let fill_col = if self.is_light {
                rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.86 * alpha)
            } else {
                rgba(0.95, 0.98, 1.0, 0.88 * alpha)
            };
            self.renderer.fill_rr(
                rect(track_r.left, track_r.top, track_r.left + fill_w, track_r.bottom),
                rad,
                fill_col,
            );
            let knob_r = (h * 0.34).clamp(4.5, 7.5);
            let knob_x = (track_r.left + fill_w - h * 0.46).max(track_r.left + h * 0.46);
            let knob_y = (track_r.top + track_r.bottom) * 0.5;
            self.renderer
                .fill_circle(knob_x, knob_y, knob_r, rgba(1.0, 1.0, 1.0, 0.98 * alpha));
        }
    }

    // ==================== NOW PLAYING MEDIA PANEL ====================

    fn media_btn_rects(&self, p: D2D_RECT_F) -> (D2D_RECT_F, D2D_RECT_F, D2D_RECT_F) {
        let cy = p.bottom - 30.0;
        let cx = (p.left + p.right) * 0.5;
        let play_r = rect(cx - 20.0, cy - 20.0, cx + 20.0, cy + 20.0);
        let prev_r = rect(cx - 70.0, cy - 16.0, cx - 36.0, cy + 16.0);
        let next_r = rect(cx + 36.0, cy - 16.0, cx + 70.0, cy + 16.0);
        (prev_r, play_r, next_r)
    }

    fn draw_media_panel(&self, p: D2D_RECT_F, alpha: f32) {
        let pal = self.pal();
        // Left: Album cover thumbnail (64x64)
        let cover_r = rect(p.left + 16.0, p.top + 16.0, p.left + 80.0, p.top + 80.0);
        self.renderer
            .fill_rr(cover_r, 12.0, self.surface(0.10, 0.08, alpha));
        if let Some(bmp) = self.renderer.get_icon("media:cover") {
            self.renderer.draw_bitmap(bmp, cover_r, alpha);
        } else {
            let cx = (cover_r.left + cover_r.right) * 0.5;
            let cy = (cover_r.top + cover_r.bottom) * 0.5;
            self.renderer.fill_circle(cx - 4.0, cy + 7.0, 4.0, self.accent_col(0.88 * alpha));
            self.renderer.draw_line(cx, cy + 7.0, cx, cy - 8.0, 2.0, self.accent_col(0.88 * alpha));
            self.renderer.draw_line(cx, cy - 8.0, cx + 8.0, cy - 10.0, 2.2, self.accent_col(0.88 * alpha));
        }
        self.renderer
            .stroke_rr(cover_r, 12.0, 1.0, self.surface(0.20, 0.14, alpha));

        // Right: Source app + Title + Artist
        let text_l = cover_r.right + 14.0;
        let src_lbl = if self.media.source_app.is_empty() {
            if self.media.playing { "正在播放" } else { "已暂停" }
        } else {
            &self.media.source_app
        };
        self.renderer.draw_text(
            src_lbl,
            &self.renderer.fmt_small,
            rect(text_l, p.top + 16.0, p.right - 16.0, p.top + 32.0),
            self.accent_col(0.92 * alpha),
        );
        self.renderer.draw_text(
            if self.media.title.is_empty() { "未在播放媒体" } else { &self.media.title },
            &self.renderer.fmt_title,
            rect(text_l, p.top + 34.0, p.right - 16.0, p.top + 58.0),
            self.ink(0.96 * alpha),
        );
        let sub = if !self.media.artist.is_empty() {
            self.media.artist.as_str()
        } else if !self.media.album.is_empty() {
            self.media.album.as_str()
        } else {
            ""
        };
        self.renderer.draw_text(
            sub,
            &self.renderer.fmt_small,
            rect(text_l, p.top + 60.0, p.right - 16.0, p.top + 78.0),
            self.ink(0.64 * alpha),
        );

        let lyric_offset = if !self.media.current_lyric.is_empty() {
            self.renderer.draw_text(
                &self.media.current_lyric,
                &self.renderer.fmt_small,
                rect(p.left + 16.0, p.top + 88.0, p.right - 16.0, p.top + 108.0),
                self.accent_col(0.94 * alpha),
            );
            22.0
        } else {
            0.0
        };

        // Progress timeline bar
        let bar_y = p.top + 96.0 + lyric_offset;
        let bar_r = rect(p.left + 16.0, bar_y, p.right - 16.0, bar_y + 4.5);
        self.renderer.fill_rr(bar_r, 2.2, self.surface(0.14, 0.12, alpha));
        if self.media.duration_secs > 1.0 {
            let frac = (self.media.position_secs / self.media.duration_secs).clamp(0.0, 1.0) as f32;
            let fw = (bar_r.right - bar_r.left) * frac;
            if fw > 1.0 {
                self.renderer.fill_rr(
                    rect(bar_r.left, bar_r.top, bar_r.left + fw, bar_r.bottom),
                    2.2,
                    rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.92 * alpha),
                );
            }
            let pos_s = format_mm_ss(self.media.position_secs);
            let dur_s = format_mm_ss(self.media.duration_secs);
            self.renderer.draw_text(
                &pos_s,
                &self.renderer.fmt_small,
                rect(p.left + 16.0, bar_y + 6.0, p.left + 90.0, bar_y + 22.0),
                self.ink(0.52 * alpha),
            );
            self.renderer.draw_text(
                &dur_s,
                &self.renderer.fmt_body_right,
                rect(p.right - 90.0, bar_y + 6.0, p.right - 16.0, bar_y + 22.0),
                self.ink(0.52 * alpha),
            );
        }

        // Media transport buttons: Prev / Play-Pause / Next
        let (prev_r, play_r, next_r) = self.media_btn_rects(p);
        let prev_hov = self.hovered == Some(FlyoutHit::MediaPrev);
        let play_hov = self.hovered == Some(FlyoutHit::MediaPlayPause);
        let next_hov = self.hovered == Some(FlyoutHit::MediaNext);

        if prev_hov {
            self.renderer.fill_rr(prev_r, 16.0, self.surface(0.15, 0.10, alpha));
        }
        let pcx = (prev_r.left + prev_r.right) * 0.5;
        let pcy = (prev_r.top + prev_r.bottom) * 0.5;
        let prev_col = self.ink((if self.media.can_prev { 0.90 } else { 0.36 }) * alpha);
        self.renderer.draw_line(pcx - 5.0, pcy - 5.0, pcx - 5.0, pcy + 5.0, 1.8, prev_col);
        self.renderer.draw_line(pcx + 4.5, pcy - 5.0, pcx - 3.0, pcy, 1.8, prev_col);
        self.renderer.draw_line(pcx - 3.0, pcy, pcx + 4.5, pcy + 5.0, 1.8, prev_col);

        self.renderer.fill_rr(
            play_r,
            20.0,
            rgba(pal.accent.r, pal.accent.g, pal.accent.b, (if play_hov { 0.98 } else { 0.86 }) * alpha),
        );
        let mcx = (play_r.left + play_r.right) * 0.5;
        let mcy = (play_r.top + play_r.bottom) * 0.5;
        let white = rgba(1.0, 1.0, 1.0, 0.98 * alpha);
        if self.media.playing {
            self.renderer.fill_rr(rect(mcx - 5.0, mcy - 6.5, mcx - 1.5, mcy + 6.5), 1.2, white);
            self.renderer.fill_rr(rect(mcx + 1.5, mcy - 6.5, mcx + 5.0, mcy + 6.5), 1.2, white);
        } else {
            self.renderer.draw_line(mcx - 3.5, mcy - 6.5, mcx - 3.5, mcy + 6.5, 2.2, white);
            self.renderer.draw_line(mcx - 3.5, mcy - 6.5, mcx + 6.5, mcy, 2.2, white);
            self.renderer.draw_line(mcx + 6.5, mcy, mcx - 3.5, mcy + 6.5, 2.2, white);
        }

        if next_hov {
            self.renderer.fill_rr(next_r, 16.0, self.surface(0.15, 0.10, alpha));
        }
        let ncx = (next_r.left + next_r.right) * 0.5;
        let ncy = (next_r.top + next_r.bottom) * 0.5;
        let next_col = self.ink((if self.media.can_next { 0.90 } else { 0.36 }) * alpha);
        self.renderer.draw_line(ncx + 5.0, ncy - 5.0, ncx + 5.0, ncy + 5.0, 1.8, next_col);
        self.renderer.draw_line(ncx - 4.5, ncy - 5.0, ncx + 3.0, ncy, 1.8, next_col);
        self.renderer.draw_line(ncx + 3.0, ncy, ncx - 4.5, ncy + 5.0, 1.8, next_col);
    }

    // ==================== PREFERENCES / SETTINGS PANEL ====================

    fn settings_version_badge_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        rect(p.right - 84.0, p.top + 13.0, p.right - 16.0, p.top + 35.0)
    }

    fn settings_tab_bar_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        rect(p.left + 16.0, p.top + 42.0, p.right - 16.0, p.top + 72.0)
    }

    fn settings_tab_rects(&self, p: D2D_RECT_F) -> [(D2D_RECT_F, SettingsTab); 4] {
        let bar = self.settings_tab_bar_rect(p);
        let pad = 2.5;
        let gap = 2.0;
        let w = (bar.right - bar.left - pad * 2.0 - gap * 3.0) / 4.0;
        std::array::from_fn(|i| {
            let x0 = bar.left + pad + i as f32 * (w + gap);
            (
                rect(x0, bar.top + pad, x0 + w, bar.bottom - pad),
                SettingsTab::ALL[i],
            )
        })
    }

    fn settings_appearance_card_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        rect(p.left + 16.0, p.top + 108.0, p.right - 16.0, p.top + 208.0)
    }

    fn settings_theme_rects(&self, p: D2D_RECT_F) -> [(D2D_RECT_F, ThemeMode, &'static str); 3] {
        let card = self.settings_appearance_card_rect(p);
        let seg_r = rect(card.left + 10.0, card.top + 8.0, card.right - 10.0, card.top + 36.0);
        let w = (seg_r.right - seg_r.left - 8.0) / 3.0;
        [
            (
                rect(seg_r.left + 2.0, seg_r.top + 2.0, seg_r.left + 2.0 + w, seg_r.bottom - 2.0),
                ThemeMode::Auto,
                "自动自适应",
            ),
            (
                rect(seg_r.left + 4.0 + w, seg_r.top + 2.0, seg_r.left + 4.0 + w * 2.0, seg_r.bottom - 2.0),
                ThemeMode::Dark,
                "深色玻璃",
            ),
            (
                rect(seg_r.left + 6.0 + w * 2.0, seg_r.top + 2.0, seg_r.right - 2.0, seg_r.bottom - 2.0),
                ThemeMode::Light,
                "浅色珠光",
            ),
        ]
    }

    fn settings_icon_slider_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        let card = self.settings_appearance_card_rect(p);
        rect(card.left + 10.0, card.top + 72.0, card.right - 10.0, card.top + 90.0)
    }

    fn settings_dock_card_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        rect(p.left + 16.0, p.top + 234.0, p.right - 16.0, p.top + 374.0)
    }

    fn settings_taskbar_clone_rects(&self, p: D2D_RECT_F) -> (D2D_RECT_F, D2D_RECT_F, Option<D2D_RECT_F>) {
        let card = rect(p.left + 16.0, p.top + 400.0, p.right - 16.0, p.top + 440.0);
        if DockConfig::has_pre_clone_backup() {
            let clone_btn = rect(card.right - 78.0, card.top + 6.0, card.right - 8.0, card.bottom - 6.0);
            let restore_btn = rect(clone_btn.left - 68.0, card.top + 6.0, clone_btn.left - 6.0, card.bottom - 6.0);
            (card, clone_btn, Some(restore_btn))
        } else {
            let clone_btn = rect(card.right - 88.0, card.top + 6.0, card.right - 8.0, card.bottom - 6.0);
            (card, clone_btn, None)
        }
    }

    fn settings_topbar_card_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        rect(p.left + 16.0, p.top + 108.0, p.right - 16.0, p.top + 198.0)
    }

    fn settings_multimon_card_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        rect(p.left + 16.0, p.top + 228.0, p.right - 16.0, p.top + 288.0)
    }

    fn settings_hot_corner_card_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        rect(p.left + 16.0, p.top + 318.0, p.right - 16.0, p.top + 402.0)
    }

    fn settings_hot_corner_rects(&self, p: D2D_RECT_F) -> [(D2D_RECT_F, u8, &'static str, &'static str, bool); 4] {
        let hc = &self.settings_cfg.hot_corners;
        let card = self.settings_hot_corner_card_rect(p);
        let pad = 10.0;
        let gap = 8.0;
        let cw = (card.right - card.left - pad * 2.0 - gap) * 0.5;
        let x0 = card.left + pad;
        let x1 = x0 + cw + gap;
        let y0 = card.top + 10.0;
        let y1 = y0 + 36.0;
        [
            (rect(x0, y0, x0 + cw, y0 + 28.0), 0, "左上", hc.top_left.label(), hc.top_left != crate::dock_config::HotCornerAction::Off),
            (rect(x1, y0, x1 + cw, y0 + 28.0), 1, "右上", hc.top_right.label(), hc.top_right != crate::dock_config::HotCornerAction::Off),
            (rect(x0, y1, x0 + cw, y1 + 28.0), 2, "左下", hc.bottom_left.label(), hc.bottom_left != crate::dock_config::HotCornerAction::Off),
            (rect(x1, y1, x1 + cw, y1 + 28.0), 3, "右下", hc.bottom_right.label(), hc.bottom_right != crate::dock_config::HotCornerAction::Off),
        ]
    }

    fn settings_quick_toggle_card_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        rect(p.left + 16.0, p.top + 108.0, p.right - 16.0, p.top + 198.0)
    }

    fn settings_hotkey_card_rects(
        &self,
        p: D2D_RECT_F,
    ) -> (
        D2D_RECT_F,
        D2D_RECT_F,
        D2D_RECT_F,
        D2D_RECT_F,
        D2D_RECT_F,
        D2D_RECT_F,
        D2D_RECT_F,
    ) {
        let card = rect(p.left + 16.0, p.top + 228.0, p.right - 16.0, p.top + 368.0);
        let row1_y = card.top + 8.0;
        let row2_y = card.top + 42.0;
        let row3_y = card.top + 76.0;
        let btn_h = 28.0;
        let act_w = 54.0;
        let rec_w = 158.0;
        let ss_act = rect(card.right - act_w - 8.0, row1_y, card.right - 8.0, row1_y + btn_h);
        let ss_rec = rect(ss_act.left - rec_w - 6.0, row1_y, ss_act.left - 6.0, row1_y + btn_h);
        let cb_act = rect(card.right - act_w - 8.0, row2_y, card.right - 8.0, row2_y + btn_h);
        let cb_rec = rect(cb_act.left - rec_w - 6.0, row2_y, cb_act.left - 6.0, row2_y + btn_h);
        let ret_note = rect(card.right - act_w - 8.0, row3_y, card.right - 8.0, row3_y + btn_h);
        let ret_btn = rect(ret_note.left - rec_w - 6.0, row3_y, ret_note.left - 6.0, row3_y + btn_h);
        (card, ss_rec, ss_act, cb_rec, cb_act, ret_btn, ret_note)
    }

    fn settings_update_card_rects(&self, p: D2D_RECT_F) -> (D2D_RECT_F, D2D_RECT_F, D2D_RECT_F) {
        let card = rect(p.left + 16.0, p.top + 106.0, p.right - 16.0, p.top + 188.0);
        let toggle_row = rect(card.left, card.top, card.right, card.top + 30.0);
        let btn = rect(card.right - 92.0, card.top + 40.0, card.right - 10.0, card.top + 68.0);
        (card, toggle_row, btn)
    }

    fn settings_power_logs_rects(&self, p: D2D_RECT_F) -> (D2D_RECT_F, D2D_RECT_F, D2D_RECT_F) {
        let card = rect(p.left + 16.0, p.top + 212.0, p.right - 16.0, p.top + 294.0);
        let pwr_row = rect(card.left, card.top, card.right, card.top + 30.0);
        let logs_btn = rect(card.right - 92.0, card.top + 42.0, card.right - 10.0, card.top + 70.0);
        (card, pwr_row, logs_btn)
    }

    fn settings_game_card_rect(&self, p: D2D_RECT_F) -> D2D_RECT_F {
        let count = self.settings_cfg.game_fullscreen_blacklist.len();
        let h = if count == 0 {
            54.0
        } else {
            28.0 + count.div_ceil(2) as f32 * 26.0 + 6.0
        };
        rect(p.left + 16.0, p.top + 318.0, p.right - 16.0, p.top + 318.0 + h)
    }

    fn settings_game_chip_rects(&self, p: D2D_RECT_F) -> Vec<(D2D_RECT_F, usize)> {
        let count = self.settings_cfg.game_fullscreen_blacklist.len();
        if count == 0 {
            return Vec::new();
        }
        let card = self.settings_game_card_rect(p);
        let pad = 10.0;
        let gap = 8.0;
        let cw = (card.right - card.left - pad * 2.0 - gap) * 0.5;
        let chip_top = card.top + 26.0;
        (0..count)
            .map(|i| {
                let col = (i % 2) as f32;
                let row = (i / 2) as f32;
                let x0 = card.left + pad + col * (cw + gap);
                let y0 = chip_top + row * 26.0;
                (rect(x0, y0, x0 + cw, y0 + 22.0), i)
            })
            .collect()
    }

    fn settings_toggle_value(&self, id: SettingsToggleId) -> bool {
        let c = &self.settings_cfg;
        match id {
            SettingsToggleId::TopBarEnabled => c.top_bar_enabled,
            SettingsToggleId::MultiMonitorTopBar => c.multi_monitor_top_bar,
            SettingsToggleId::TopBarAutoHideFullscreen => c.top_bar_auto_hide_in_fullscreen,
            SettingsToggleId::TopBarPerfMonitor => c.top_bar_show_perf_monitor,
            SettingsToggleId::DockAutoHide => c.auto_hide,
            SettingsToggleId::DockFollowCursorMonitor => c.dock_follow_cursor_monitor,
            SettingsToggleId::DockAlwaysOnDesktop => c.dock_always_on_desktop,
            SettingsToggleId::BatterySaverFps => c.battery_saver_dock_fps,
            SettingsToggleId::WinKeyLaunchpad => c.win_key_launchpad,
            SettingsToggleId::HideNativeTaskbar => c.hide_native_taskbar,
            SettingsToggleId::ShowDockFinder => c.show_dock_finder,
            SettingsToggleId::ShowDockTrash => c.show_dock_trash,
            SettingsToggleId::SpotlightHotkey => c.spotlight_hotkey_enabled,
            SettingsToggleId::ClipboardEnabled => c.clipboard_enabled,
            SettingsToggleId::AutoUpdate => c.auto_update_enabled,
        }
    }

    fn settings_card_toggle_rows(
        &self,
        card: D2D_RECT_F,
        row_h: f32,
        items: &[(SettingsToggleId, &'static str)],
    ) -> Vec<(D2D_RECT_F, SettingsToggleId, &'static str)> {
        items
            .iter()
            .enumerate()
            .map(|(idx, &(id, label))| {
                let y0 = card.top + idx as f32 * row_h;
                (rect(card.left, y0, card.right, y0 + row_h), id, label)
            })
            .collect()
    }

    fn draw_settings_section_title(&self, p: D2D_RECT_F, y: f32, title: &str, alpha: f32) {
        self.renderer.draw_text(
            title,
            &self.renderer.fmt_small,
            rect(p.left + 20.0, y, p.right - 20.0, y + 16.0),
            self.ink(0.56 * alpha),
        );
    }

    fn draw_settings_card(&self, r: D2D_RECT_F, alpha: f32) {
        self.renderer
            .fill_rr(r, 10.0, self.surface(0.068, 0.048, alpha));
        self.renderer
            .stroke_rr(r, 10.0, 1.0, self.surface(0.115, 0.095, alpha));
    }

    fn draw_settings_toggle_row(
        &self,
        rr: D2D_RECT_F,
        label: &str,
        id: SettingsToggleId,
        show_divider: bool,
        alpha: f32,
    ) {
        let hov = self.hovered == Some(FlyoutHit::SettingsToggle(id));
        if hov {
            self.renderer.fill_rr(
                rect(rr.left + 3.0, rr.top + 2.0, rr.right - 3.0, rr.bottom - 2.0),
                7.0,
                self.surface(0.09, 0.065, alpha),
            );
        }
        self.renderer.draw_text(
            label,
            &self.renderer.fmt_body,
            rect(rr.left + 12.0, rr.top, rr.right - 56.0, rr.bottom),
            self.ink(0.90 * alpha),
        );
        let sw_h = 17.0;
        let sw_y = (rr.top + rr.bottom - sw_h) * 0.5;
        let sw = rect(rr.right - 46.0, sw_y, rr.right - 12.0, sw_y + sw_h);
        let on = self.settings_toggle_value(id);
        self.draw_toggle_pill(sw, if on { 1.0 } else { 0.0 }, hov, alpha);
        if show_divider {
            self.renderer.draw_line(
                rr.left + 12.0,
                rr.bottom,
                rr.right - 12.0,
                rr.bottom,
                1.0,
                self.surface(0.075, 0.075, alpha),
            );
        }
    }

    fn draw_settings_panel(&self, p_orig: D2D_RECT_F, alpha: f32) {
        let pal = self.pal();
        let has_update_badge = matches!(
            self.update_snap.phase,
            UpdatePhase::Available { .. } | UpdatePhase::ReadyToInstall { .. }
        );
        let update_ready = matches!(self.update_snap.phase, UpdatePhase::ReadyToInstall { .. });

        // ==================== STICKY HEADER (NEVER SCROLLS) ====================
        self.renderer.draw_text(
            "DeskPad 偏好设置",
            &self.renderer.fmt_title,
            rect(p_orig.left + 18.0, p_orig.top + 12.0, p_orig.right - 94.0, p_orig.top + 36.0),
            self.ink(0.96 * alpha),
        );

        let ver_r = self.settings_version_badge_rect(p_orig);
        let ver_hov = self.hovered == Some(FlyoutHit::SettingsVersionBadge);
        self.renderer.fill_rr(
            ver_r,
            11.0,
            if has_update_badge {
                rgba(pal.accent.r, pal.accent.g, pal.accent.b, (if ver_hov { 0.28 } else { 0.18 }) * alpha)
            } else {
                self.surface(if ver_hov { 0.15 } else { 0.085 }, if ver_hov { 0.11 } else { 0.065 }, alpha)
            },
        );
        if has_update_badge {
            let dot_col = if update_ready {
                rgba(pal.green.r, pal.green.g, pal.green.b, 0.98 * alpha)
            } else {
                rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.98 * alpha)
            };
            self.renderer
                .fill_circle(ver_r.left + 9.5, (ver_r.top + ver_r.bottom) * 0.5, 3.0, dot_col);
        }
        self.renderer.draw_text(
            &format!("v{}", crate::updater::CURRENT_VERSION),
            &self.renderer.fmt_small_center,
            if has_update_badge {
                rect(ver_r.left + 8.0, ver_r.top, ver_r.right - 2.0, ver_r.bottom)
            } else {
                ver_r
            },
            self.accent_col(0.94 * alpha),
        );

        // 4-Tab Segmented Navigation Pill Bar
        let tab_bar = self.settings_tab_bar_rect(p_orig);
        self.renderer
            .fill_rr(tab_bar, 9.5, self.surface(0.08, 0.06, alpha));
        self.renderer
            .stroke_rr(tab_bar, 9.5, 1.0, self.surface(0.10, 0.08, alpha));
        for (tr, tab) in self.settings_tab_rects(p_orig) {
            let active = self.settings_tab == tab;
            let hov = self.hovered == Some(FlyoutHit::SettingsTab(tab));
            if active {
                let active_fill = if self.is_light {
                    rgba(1.0, 1.0, 1.0, 0.90 * alpha)
                } else {
                    rgba(1.0, 1.0, 1.0, 0.17 * alpha)
                };
                let active_stroke = if self.is_light {
                    rgba(0.0, 0.0, 0.0, 0.09 * alpha)
                } else {
                    rgba(1.0, 1.0, 1.0, 0.22 * alpha)
                };
                self.renderer.fill_rr(tr, 7.2, active_fill);
                self.renderer.stroke_rr(tr, 7.2, 1.0, active_stroke);
                let cx = (tr.left + tr.right) * 0.5;
                self.renderer.fill_rr(
                    rect(cx - 10.0, tr.bottom - 2.8, cx + 10.0, tr.bottom - 0.6),
                    1.1,
                    rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.94 * alpha),
                );
            } else if hov {
                self.renderer
                    .fill_rr(tr, 7.2, self.surface(0.11, 0.075, alpha));
            }
            self.renderer.draw_text(
                tab.label(),
                &self.renderer.fmt_small_center,
                rect(tr.left, tr.top, tr.right, tr.bottom - if active { 1.5 } else { 0.0 }),
                if active {
                    self.ink(0.98 * alpha)
                } else {
                    self.ink(0.74 * alpha)
                },
            );
            if tab == SettingsTab::System && has_update_badge {
                let dot_col = if update_ready {
                    rgba(pal.green.r, pal.green.g, pal.green.b, 0.98 * alpha)
                } else {
                    rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.98 * alpha)
                };
                self.renderer
                    .fill_circle(tr.right - 8.5, tr.top + 7.5, 2.8, dot_col);
            }
        }

        // Subtle divider below sticky header
        self.renderer.draw_line(
            p_orig.left + 16.0,
            p_orig.top + 81.0,
            p_orig.right - 16.0,
            p_orig.top + 81.0,
            1.0,
            self.surface(0.11, 0.11, alpha),
        );

        // ==================== TAB BODY VIEWPORT ====================
        let max_scroll = self.settings_max_scroll();
        let scroll = self.settings_scroll_y.clamp(0.0, max_scroll);
        let body_clip = rect(
            p_orig.left,
            p_orig.top + SETTINGS_HEADER_H_DIP,
            p_orig.right,
            p_orig.bottom - 4.0,
        );
        self.renderer.push_clip(body_clip);
        let p = rect(p_orig.left, p_orig.top - scroll, p_orig.right, p_orig.bottom - scroll);

        match self.settings_tab {
            SettingsTab::AppearanceDock => self.draw_settings_tab_appearance_dock(p, alpha),
            SettingsTab::TopBarScreen => self.draw_settings_tab_topbar_screen(p, alpha),
            SettingsTab::Shortcuts => self.draw_settings_tab_shortcuts(p, alpha),
            SettingsTab::System => self.draw_settings_tab_system(p, alpha),
        }

        self.renderer.pop_clip();

        // Compact scrollbar inside body viewport ONLY when monitor height is tiny or content overflows
        if max_scroll > 1.0 {
            let track_top = body_clip.top + 4.0;
            let track_h = (body_clip.bottom - body_clip.top - 8.0).max(24.0);
            let viewport_h = (self.panel_h_dip - SETTINGS_HEADER_H_DIP).max(1.0);
            let content_h = (self.settings_full_height_dip() - SETTINGS_HEADER_H_DIP).max(1.0);
            let thumb_h = (track_h * (viewport_h / content_h)).clamp(24.0, track_h);
            let thumb_y = track_top + (track_h - thumb_h) * (scroll / max_scroll);
            self.renderer.fill_rr(
                rect(
                    p_orig.right - 6.0,
                    thumb_y,
                    p_orig.right - 2.5,
                    thumb_y + thumb_h,
                ),
                1.75,
                self.ink(0.32 * alpha),
            );
        }
    }

    fn draw_settings_tab_appearance_dock(&self, p: D2D_RECT_F, alpha: f32) {
        let pal = self.pal();

        // Card 1: Theme + Dock Icon Size
        self.draw_settings_section_title(p, p.top + 90.0, "外观与图标缩放", alpha);
        let app_card = self.settings_appearance_card_rect(p);
        self.draw_settings_card(app_card, alpha);

        let seg_bg = rect(
            app_card.left + 10.0,
            app_card.top + 8.0,
            app_card.right - 10.0,
            app_card.top + 36.0,
        );
        self.renderer
            .fill_rr(seg_bg, 8.5, self.surface(0.08, 0.065, alpha));
        for (sr, mode, lbl) in self.settings_theme_rects(p) {
            let active = self.settings_cfg.theme_mode == mode;
            let hov = self.hovered == Some(FlyoutHit::SettingsTheme(mode));
            if active {
                self.renderer.fill_rr(
                    sr,
                    6.8,
                    rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.90 * alpha),
                );
            } else if hov {
                self.renderer
                    .fill_rr(sr, 6.8, self.surface(0.12, 0.08, alpha));
            }
            self.renderer.draw_text(
                lbl,
                &self.renderer.fmt_small_center,
                sr,
                if active {
                    rgba(1.0, 1.0, 1.0, 0.98 * alpha)
                } else {
                    self.ink(0.84 * alpha)
                },
            );
        }

        self.renderer.draw_line(
            app_card.left + 12.0,
            app_card.top + 45.0,
            app_card.right - 12.0,
            app_card.top + 45.0,
            1.0,
            self.surface(0.08, 0.08, alpha),
        );

        let sz = self.settings_cfg.dock_icon_size_dip.clamp(30.0, 50.0);
        self.renderer.draw_text(
            "底部软件坞图标大小",
            &self.renderer.fmt_small,
            rect(app_card.left + 12.0, app_card.top + 52.0, app_card.right - 72.0, app_card.top + 68.0),
            self.ink(0.76 * alpha),
        );
        self.renderer.draw_text(
            &format!("{} px", sz.round() as i32),
            &self.renderer.fmt_body_right,
            rect(app_card.right - 72.0, app_card.top + 50.0, app_card.right - 12.0, app_card.top + 68.0),
            self.accent_col(0.95 * alpha),
        );
        self.draw_glass_slider(self.settings_icon_slider_rect(p), (sz - 30.0) / 20.0, alpha);

        // Card 2: Dock Behavior & Built-in Slots (5 rows)
        self.draw_settings_section_title(p, p.top + 216.0, "底部软件坞", alpha);
        let dock_card = self.settings_dock_card_rect(p);
        self.draw_settings_card(dock_card, alpha);
        let rows = self.settings_card_toggle_rows(dock_card, 28.0, SETTINGS_DOCK_TOGGLES);
        let last = rows.len().saturating_sub(1);
        for (idx, (rr, id, label)) in rows.into_iter().enumerate() {
            self.draw_settings_toggle_row(rr, label, id, idx < last, alpha);
        }

        // Card 3: Independent Dock Pin Backup & Windows Taskbar Clone
        self.draw_settings_section_title(p, p.top + 382.0, "任务栏导入与备份", alpha);
        let (pin_card, clone_btn, restore_btn) = self.settings_taskbar_clone_rects(p);
        self.draw_settings_card(pin_card, alpha);
        let text_right = restore_btn
            .map(|r| r.left - 8.0)
            .unwrap_or(clone_btn.left - 8.0);
        let (pin_txt, pin_col) = match &self.pin_clone_notice {
            Some((msg, true)) => (
                msg.as_str(),
                rgba(pal.danger.r, pal.danger.g, pal.danger.b, 0.92 * alpha),
            ),
            Some((msg, false)) => (msg.as_str(), self.accent_col(0.96 * alpha)),
            None => ("独立备份 · 增量导入且保留已有图标", self.ink(0.74 * alpha)),
        };
        self.renderer.draw_text(
            pin_txt,
            &self.renderer.fmt_small,
            rect(pin_card.left + 12.0, pin_card.top + 2.0, text_right, pin_card.bottom - 2.0),
            pin_col,
        );
        if let Some(rb) = restore_btn {
            let r_hov = self.hovered == Some(FlyoutHit::SettingsRestorePinBackup);
            self.renderer.fill_rr(
                rb,
                7.0,
                self.surface(
                    if r_hov { 0.18 } else { 0.10 },
                    if r_hov { 0.13 } else { 0.07 },
                    alpha,
                ),
            );
            self.renderer.draw_text(
                "还原备份",
                &self.renderer.fmt_small_center,
                rb,
                self.ink(0.88 * alpha),
            );
        }
        let c_hov = self.hovered == Some(FlyoutHit::SettingsCloneTaskbar);
        self.renderer.fill_rr(
            clone_btn,
            7.0,
            self.surface(
                if c_hov { 0.18 } else { 0.10 },
                if c_hov { 0.13 } else { 0.07 },
                alpha,
            ),
        );
        self.renderer.draw_text(
            "克隆任务栏",
            &self.renderer.fmt_small_center,
            clone_btn,
            self.ink(0.92 * alpha),
        );
    }

    fn draw_settings_tab_topbar_screen(&self, p: D2D_RECT_F, alpha: f32) {
        let pal = self.pal();

        // Card 1: Top Menu Bar (3 rows)
        self.draw_settings_section_title(p, p.top + 90.0, "顶部 macOS 状态横条", alpha);
        let tb_card = self.settings_topbar_card_rect(p);
        self.draw_settings_card(tb_card, alpha);
        let tb_rows = self.settings_card_toggle_rows(tb_card, 30.0, SETTINGS_TOPBAR_TOGGLES);
        let tb_last = tb_rows.len().saturating_sub(1);
        for (idx, (rr, id, label)) in tb_rows.into_iter().enumerate() {
            self.draw_settings_toggle_row(rr, label, id, idx < tb_last, alpha);
        }

        // Card 2: Multi-Monitor Coordination (2 rows)
        self.draw_settings_section_title(p, p.top + 210.0, "多显示器协同", alpha);
        let mm_card = self.settings_multimon_card_rect(p);
        self.draw_settings_card(mm_card, alpha);
        let mm_rows = self.settings_card_toggle_rows(mm_card, 30.0, SETTINGS_MULTIMON_TOGGLES);
        let mm_last = mm_rows.len().saturating_sub(1);
        for (idx, (rr, id, label)) in mm_rows.into_iter().enumerate() {
            self.draw_settings_toggle_row(rr, label, id, idx < mm_last, alpha);
        }

        // Card 3: Hot Corners 2x2 Grid
        self.draw_settings_section_title(
            p,
            p.top + 300.0,
            "屏幕触发角（点击切换 · 全屏游戏自动静音）",
            alpha,
        );
        let hc_card = self.settings_hot_corner_card_rect(p);
        self.draw_settings_card(hc_card, alpha);
        for (cr, corner_id, pos_lbl, act_lbl, active) in self.settings_hot_corner_rects(p) {
            let hov = self.hovered == Some(FlyoutHit::SettingsHotCorner(corner_id));
            if active {
                self.renderer.fill_rr(
                    cr,
                    7.5,
                    rgba(
                        pal.row_active_bg.r,
                        pal.row_active_bg.g,
                        pal.row_active_bg.b,
                        (pal.row_active_bg.a + if hov { 0.08 } else { 0.0 }) * alpha,
                    ),
                );
                self.renderer.stroke_rr(
                    cr,
                    7.5,
                    1.0,
                    rgba(
                        pal.row_active_border.r,
                        pal.row_active_border.g,
                        pal.row_active_border.b,
                        pal.row_active_border.a * alpha,
                    ),
                );
            } else {
                self.renderer.fill_rr(
                    cr,
                    7.5,
                    self.surface(
                        if hov { 0.15 } else { 0.085 },
                        if hov { 0.11 } else { 0.065 },
                        alpha,
                    ),
                );
            }
            self.renderer.draw_text(
                &format!("{}：{}", pos_lbl, act_lbl),
                &self.renderer.fmt_small_center,
                cr,
                if active {
                    self.accent_col(0.98 * alpha)
                } else {
                    self.ink(0.80 * alpha)
                },
            );
        }
    }

    fn draw_settings_tab_shortcuts(&self, p: D2D_RECT_F, alpha: f32) {
        let pal = self.pal();

        // Card 1: Launchpad, Spotlight & Clipboard toggles (3 rows)
        self.draw_settings_section_title(p, p.top + 90.0, "快速唤起与剪贴板", alpha);
        let qt_card = self.settings_quick_toggle_card_rect(p);
        self.draw_settings_card(qt_card, alpha);
        let qt_rows = self.settings_card_toggle_rows(qt_card, 30.0, SETTINGS_SHORTCUT_TOGGLES);
        let qt_last = qt_rows.len().saturating_sub(1);
        for (idx, (rr, id, label)) in qt_rows.into_iter().enumerate() {
            self.draw_settings_toggle_row(rr, label, id, idx < qt_last, alpha);
        }

        // Card 2: Customizable Hotkey Recorders + Clipboard Retention
        self.draw_settings_section_title(p, p.top + 210.0, "自定义快捷键与保存周期", alpha);
        let (hk_card, ss_rec, ss_act, cb_rec, cb_act, ret_btn, ret_note) =
            self.settings_hotkey_card_rects(p);
        self.draw_settings_card(hk_card, alpha);

        let rows = [
            (
                HotkeyTarget::Screenshot,
                "截图快捷键",
                self.settings_cfg.screenshot_hotkey,
                self.screenshot_hotkey_conflict,
                ss_rec,
                ss_act,
                FlyoutHit::SettingsQuickScreenshot,
                "截图",
            ),
            (
                HotkeyTarget::Clipboard,
                "剪贴板快捷键",
                self.settings_cfg.clipboard_hotkey,
                self.clipboard_hotkey_conflict,
                cb_rec,
                cb_act,
                FlyoutHit::SettingsQuickClipboard,
                "打开",
            ),
        ];
        for (target, title, spec, conflict, rec_r, act_r, act_hit, act_lbl) in rows {
            self.renderer.draw_text(
                title,
                &self.renderer.fmt_body,
                rect(hk_card.left + 12.0, rec_r.top, rec_r.left - 6.0, rec_r.bottom),
                self.ink(0.88 * alpha),
            );
            let is_rec = self.recording_hotkey == Some(target);
            let rec_hov = self.hovered == Some(FlyoutHit::SettingsRecordHotkey(target));
            let rec_txt = if is_rec {
                "请按键 (退格清除)".to_string()
            } else if conflict && spec.is_valid() {
                format!("{} (被占用)", spec.display_label())
            } else {
                spec.display_label()
            };
            let (r_bg, r_bd, r_col) = if is_rec {
                (
                    rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.28 * alpha),
                    rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.90 * alpha),
                    self.accent_col(0.99 * alpha),
                )
            } else if conflict && spec.is_valid() {
                (
                    rgba(0.92, 0.56, 0.14, 0.22 * alpha),
                    rgba(0.96, 0.66, 0.22, 0.72 * alpha),
                    rgba(1.0, 0.78, 0.36, 0.98 * alpha),
                )
            } else {
                (
                    self.surface(
                        if rec_hov { 0.18 } else { 0.11 },
                        if rec_hov { 0.13 } else { 0.08 },
                        alpha,
                    ),
                    self.surface(
                        if rec_hov { 0.26 } else { 0.16 },
                        if rec_hov { 0.20 } else { 0.14 },
                        alpha,
                    ),
                    self.ink(0.92 * alpha),
                )
            };
            self.renderer.fill_rr(rec_r, 7.0, r_bg);
            self.renderer.stroke_rr(rec_r, 7.0, 1.0, r_bd);
            self.renderer
                .draw_text(&rec_txt, &self.renderer.fmt_small_center, rec_r, r_col);

            let act_hov = self.hovered.as_ref() == Some(&act_hit);
            self.renderer.fill_rr(
                act_r,
                7.0,
                self.surface(
                    if act_hov { 0.20 } else { 0.10 },
                    if act_hov { 0.14 } else { 0.07 },
                    alpha,
                ),
            );
            self.renderer.draw_text(
                act_lbl,
                &self.renderer.fmt_small_center,
                act_r,
                self.accent_col(0.95 * alpha),
            );
        }

        // Row 3: Clipboard History Retention Duration cycle pill
        self.renderer.draw_text(
            "剪贴板保存时间",
            &self.renderer.fmt_body,
            rect(hk_card.left + 12.0, ret_btn.top, ret_btn.left - 6.0, ret_btn.bottom),
            self.ink(0.88 * alpha),
        );
        let ret_hov = self.hovered == Some(FlyoutHit::SettingsCycleClipboardRetention);
        let ret_days = self.settings_cfg.clipboard_retention_days;
        let ret_lbl = crate::dock_config::clipboard_retention_label(ret_days);
        let ret_pill_txt = if ret_days == 0 {
            format!("{}保存 (点击切换)", ret_lbl)
        } else {
            format!("保留 {} (点击切换)", ret_lbl)
        };
        self.renderer.fill_rr(
            ret_btn,
            7.0,
            self.surface(
                if ret_hov { 0.18 } else { 0.11 },
                if ret_hov { 0.13 } else { 0.08 },
                alpha,
            ),
        );
        self.renderer.stroke_rr(
            ret_btn,
            7.0,
            1.0,
            self.surface(
                if ret_hov { 0.26 } else { 0.16 },
                if ret_hov { 0.20 } else { 0.14 },
                alpha,
            ),
        );
        self.renderer.draw_text(
            &ret_pill_txt,
            &self.renderer.fmt_small_center,
            ret_btn,
            self.accent_col(0.95 * alpha),
        );
        self.renderer.draw_text(
            "收藏永存",
            &self.renderer.fmt_small_center,
            ret_note,
            self.ink(0.50 * alpha),
        );

        // Footer hint inside card
        self.renderer.draw_line(
            hk_card.left + 12.0,
            hk_card.top + 112.0,
            hk_card.right - 12.0,
            hk_card.top + 112.0,
            1.0,
            self.surface(0.075, 0.075, alpha),
        );
        self.renderer.draw_text(
            "点击快捷键框后直接按组合键录入 · 按 Backspace / Delete 清除",
            &self.renderer.fmt_small,
            rect(hk_card.left + 12.0, hk_card.top + 116.0, hk_card.right - 12.0, hk_card.bottom - 4.0),
            self.ink(0.48 * alpha),
        );
    }

    fn draw_settings_tab_system(&self, p: D2D_RECT_F, alpha: f32) {
        let pal = self.pal();

        // Card 1: Auto-update toggle + Update status, progress & action
        self.draw_settings_section_title(p, p.top + 90.0, "软件更新", alpha);
        let (upd_card, upd_toggle_row, upd_btn) = self.settings_update_card_rects(p);
        self.draw_settings_card(upd_card, alpha);
        self.draw_settings_toggle_row(
            upd_toggle_row,
            "自动检查更新（国内加速节点）",
            SettingsToggleId::AutoUpdate,
            true,
            alpha,
        );

        let status_txt = self.update_snap.status_text();
        let status_col = match &self.update_snap.phase {
            UpdatePhase::Available { .. } | UpdatePhase::ReadyToInstall { .. } => {
                self.accent_col(0.96 * alpha)
            }
            UpdatePhase::Error(_) => rgba(pal.danger.r, pal.danger.g, pal.danger.b, 0.92 * alpha),
            _ => self.ink(0.76 * alpha),
        };
        self.renderer.draw_text(
            &status_txt,
            &self.renderer.fmt_small,
            rect(upd_card.left + 12.0, upd_card.top + 38.0, upd_btn.left - 8.0, upd_card.bottom - 10.0),
            status_col,
        );

        if let Some(frac) = self.update_snap.download_fraction() {
            let track = rect(
                upd_card.left + 12.0,
                upd_card.bottom - 6.5,
                upd_btn.left - 10.0,
                upd_card.bottom - 4.0,
            );
            self.renderer
                .fill_rr(track, 1.25, self.surface(0.16, 0.14, alpha));
            let fill_w = ((track.right - track.left) * frac).max(3.0);
            self.renderer.fill_rr(
                rect(track.left, track.top, track.left + fill_w, track.bottom),
                1.25,
                rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.96 * alpha),
            );
        }

        let upd_hov = self.hovered == Some(FlyoutHit::SettingsUpdateAction);
        let (btn_lbl, btn_accent, btn_green, btn_busy) = match &self.update_snap.phase {
            UpdatePhase::Checking => ("检查中...", false, false, true),
            UpdatePhase::Available { .. } => ("立即更新", true, false, false),
            UpdatePhase::Downloading { .. } => ("下载中...", false, false, true),
            UpdatePhase::ReadyToInstall { .. } => ("安装更新", false, true, false),
            UpdatePhase::Installing { .. } => ("安装中...", false, true, true),
            UpdatePhase::Idle | UpdatePhase::UpToDate | UpdatePhase::Error(_) => {
                ("检查更新", false, false, false)
            }
        };
        if btn_accent {
            self.renderer.fill_rr(
                upd_btn,
                7.0,
                rgba(
                    pal.accent.r,
                    pal.accent.g,
                    pal.accent.b,
                    (if upd_hov { 0.96 } else { 0.84 }) * alpha,
                ),
            );
            self.renderer.draw_text(
                btn_lbl,
                &self.renderer.fmt_small_center,
                upd_btn,
                rgba(1.0, 1.0, 1.0, 0.98 * alpha),
            );
        } else if btn_green {
            self.renderer.fill_rr(
                upd_btn,
                7.0,
                rgba(
                    pal.green.r,
                    pal.green.g,
                    pal.green.b,
                    (if upd_hov { 0.94 } else { 0.82 }) * alpha,
                ),
            );
            self.renderer.draw_text(
                btn_lbl,
                &self.renderer.fmt_small_center,
                upd_btn,
                rgba(1.0, 1.0, 1.0, 0.98 * alpha),
            );
        } else {
            self.renderer.fill_rr(
                upd_btn,
                7.0,
                self.surface(
                    if upd_hov && !btn_busy { 0.18 } else { 0.10 },
                    if upd_hov && !btn_busy { 0.13 } else { 0.07 },
                    alpha,
                ),
            );
            self.renderer.draw_text(
                btn_lbl,
                &self.renderer.fmt_small_center,
                upd_btn,
                self.ink((if btn_busy { 0.54 } else { 0.90 }) * alpha),
            );
        }

        // Card 2: Battery Saver & Local Runtime/Crash Diagnostics Logs
        self.draw_settings_section_title(p, p.top + 195.0, "节能与诊断日志", alpha);
        let (pwr_card, pwr_row, logs_btn) = self.settings_power_logs_rects(p);
        self.draw_settings_card(pwr_card, alpha);
        self.draw_settings_toggle_row(
            pwr_row,
            "离电省电（降帧 + 免全屏显存镜像）",
            SettingsToggleId::BatterySaverFps,
            true,
            alpha,
        );
        self.renderer.draw_text(
            "运行与崩溃日志",
            &self.renderer.fmt_body,
            rect(pwr_card.left + 12.0, pwr_card.top + 36.0, logs_btn.left - 8.0, pwr_card.top + 56.0),
            self.ink(0.90 * alpha),
        );
        let log_sub = if self.logs_total_bytes > 0 {
            format!(
                "已用 {} · 自动轮转 · 异常记录堆栈",
                system_status::format_bytes_human(self.logs_total_bytes)
            )
        } else {
            "仅存本地 · 自动轮转 · 异常记录堆栈".to_string()
        };
        self.renderer.draw_text(
            &log_sub,
            &self.renderer.fmt_small,
            rect(pwr_card.left + 12.0, pwr_card.top + 56.0, logs_btn.left - 8.0, pwr_card.bottom - 6.0),
            self.ink(0.50 * alpha),
        );
        let log_hov = self.hovered == Some(FlyoutHit::SettingsOpenLogs);
        self.renderer.fill_rr(
            logs_btn,
            7.0,
            self.surface(
                if log_hov { 0.18 } else { 0.10 },
                if log_hov { 0.13 } else { 0.07 },
                alpha,
            ),
        );
        self.renderer.draw_text(
            "打开日志",
            &self.renderer.fmt_small_center,
            logs_btn,
            self.ink(0.92 * alpha),
        );

        // Card 3: Fullscreen Game Blacklist (always visible with clear empty state!)
        self.draw_settings_section_title(p, p.top + 301.0, "全屏游戏免打扰名单", alpha);
        let game_card = self.settings_game_card_rect(p);
        self.draw_settings_card(game_card, alpha);
        if self.settings_cfg.game_fullscreen_blacklist.is_empty() {
            self.renderer.draw_text(
                "暂无手动添加的游戏程序",
                &self.renderer.fmt_small,
                rect(game_card.left + 12.0, game_card.top + 10.0, game_card.right - 12.0, game_card.top + 28.0),
                self.ink(0.70 * alpha),
            );
            self.renderer.draw_text(
                "游戏全屏运行时右键软件坞或顶栏，可一键将其加入免打扰名单",
                &self.renderer.fmt_small,
                rect(game_card.left + 12.0, game_card.top + 29.0, game_card.right - 12.0, game_card.bottom - 8.0),
                self.ink(0.46 * alpha),
            );
        } else {
            self.renderer.draw_text(
                "点击下方程序标签可将其移出免打扰名单",
                &self.renderer.fmt_small,
                rect(game_card.left + 12.0, game_card.top + 7.0, game_card.right - 12.0, game_card.top + 23.0),
                self.ink(0.54 * alpha),
            );
            for (cr, i) in self.settings_game_chip_rects(p) {
                if let Some(exe) = self.settings_cfg.game_fullscreen_blacklist.get(i) {
                    let hov = self.hovered == Some(FlyoutHit::SettingsRemoveGame(i));
                    self.renderer.fill_rr(
                        cr,
                        7.0,
                        if hov {
                            rgba(
                                pal.danger_bg.r,
                                pal.danger_bg.g,
                                pal.danger_bg.b,
                                pal.danger_bg.a * alpha,
                            )
                        } else {
                            self.surface(0.095, 0.075, alpha)
                        },
                    );
                    self.renderer.draw_text(
                        &format!("× {}", exe),
                        &self.renderer.fmt_small_center,
                        cr,
                        if hov {
                            rgba(pal.danger.r, pal.danger.g, pal.danger.b, pal.danger.a * alpha)
                        } else {
                            self.ink(0.84 * alpha)
                        },
                    );
                }
            }
        }
    }

    fn footer_two_btn_rects(&self, p: D2D_RECT_F) -> (D2D_RECT_F, D2D_RECT_F) {
        let gap = 8.0;
        let bw = (p.right - p.left - 28.0 - gap) * 0.5;
        let top = p.bottom - 38.0;
        let bot = p.bottom - 12.0;
        (
            rect(p.left + 14.0, top, p.left + 14.0 + bw, bot),
            rect(p.left + 14.0 + bw + gap, top, p.right - 14.0, bot),
        )
    }

    fn draw_footer_btn(&self, r: D2D_RECT_F, label: &str, hovered: bool, alpha: f32) {
        self.renderer.fill_rr(
            r,
            9.0,
            self.surface(if hovered { 0.17 } else { 0.08 }, if hovered { 0.12 } else { 0.06 }, alpha),
        );
        self.renderer.stroke_rr(
            r,
            9.0,
            1.0,
            self.surface(if hovered { 0.24 } else { 0.12 }, if hovered { 0.18 } else { 0.11 }, alpha),
        );
        self.renderer.draw_text(
            label,
            &self.renderer.fmt_small_center,
            r,
            self.ink(0.88 * alpha),
        );
    }

    /// macOS / iOS-style tactile pill switch with spring-animated sliding thumb.
    fn draw_toggle_pill(&self, r: D2D_RECT_F, t_raw: f32, hovered: bool, alpha: f32) {
        let t = t_raw.clamp(0.0, 1.0);
        let h = r.bottom - r.top;
        let rad = h * 0.5;
        let pal = self.pal();
        let bg = if t > 0.05 {
            rgba(
                pal.toggle_off_bg.r + (pal.accent.r - pal.toggle_off_bg.r) * t,
                pal.toggle_off_bg.g + (pal.accent.g - pal.toggle_off_bg.g) * t,
                pal.toggle_off_bg.b + (pal.accent.b - pal.toggle_off_bg.b) * t,
                (0.55 + 0.40 * t + if hovered { 0.05 } else { 0.0 }).min(0.98) * alpha,
            )
        } else {
            self.surface(if hovered { 0.28 } else { 0.20 }, if hovered { 0.26 } else { 0.18 }, alpha)
        };
        self.renderer.fill_rr(r, rad, bg);
        self.renderer.stroke_rr(
            r,
            rad,
            1.0,
            self.surface(0.18 + 0.16 * t, 0.14 + 0.12 * t, alpha),
        );
        let knob_r = h * 0.5 - 2.6;
        let kx_min = r.left + h * 0.5;
        let kx_max = r.right - h * 0.5;
        let kx = kx_min + (kx_max - kx_min) * t;
        let ky = (r.top + r.bottom) * 0.5;
        self.renderer
            .fill_circle(kx, ky, knob_r, rgba(1.0, 1.0, 1.0, 0.98 * alpha));
    }

    fn draw_bt_rune_small(
        &self,
        cx: f32,
        cy: f32,
        col: windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F,
    ) {
        let x0 = cx - 0.4;
        let w = 3.2;
        let h = 4.8;
        self.renderer.draw_line(x0, cy - h, x0, cy + h, 1.2, col);
        self.renderer
            .draw_line(x0, cy - h, x0 + w, cy - h * 0.48, 1.2, col);
        self.renderer
            .draw_line(x0 + w, cy - h * 0.48, x0 - w * 0.78, cy + h * 0.48, 1.2, col);
        self.renderer
            .draw_line(x0, cy + h, x0 + w, cy + h * 0.48, 1.2, col);
        self.renderer
            .draw_line(x0 + w, cy + h * 0.48, x0 - w * 0.78, cy - h * 0.48, 1.2, col);
    }

    fn draw_wifi_signal_glyph(&self, cx: f32, cy: f32, signal: u8, enabled: bool, alpha: f32) {
        let oy = cy + 4.4;
        let active_col = self.ink(0.94 * alpha);
        let dim_col = self.ink(0.24 * alpha);
        let bars = if !enabled || signal == 0 {
            0
        } else if signal >= 66 {
            3
        } else if signal >= 32 {
            2
        } else {
            1
        };
        self.renderer
            .fill_circle(cx, oy - 0.5, 1.25, if bars >= 1 { active_col } else { dim_col });
        self.renderer
            .draw_arc(cx, oy, 3.8, -132.0, -48.0, 1.3, if bars >= 1 { active_col } else { dim_col });
        self.renderer
            .draw_arc(cx, oy, 6.8, -134.0, -46.0, 1.3, if bars >= 2 { active_col } else { dim_col });
        self.renderer
            .draw_arc(cx, oy, 9.8, -136.0, -44.0, 1.3, if bars >= 3 { active_col } else { dim_col });
        if !enabled {
            let d = self.pal().danger;
            self.renderer.draw_line(
                cx - 5.5,
                cy - 4.8,
                cx + 5.5,
                cy + 4.8,
                1.35,
                rgba(d.r, d.g, d.b, 0.90 * alpha),
            );
        }
    }

    // ==================== VOLUME PANEL ====================

    fn volume_slider_rects(&self, p: D2D_RECT_F) -> (D2D_RECT_F, D2D_RECT_F) {
        let mute_r = rect(p.left + 16.0, p.top + 52.0, p.left + 48.0, p.top + 84.0);
        let track_r = rect(p.left + 56.0, p.top + 56.0, p.right - 16.0, p.top + 80.0);
        (mute_r, track_r)
    }

    fn draw_volume_panel(&self, p: D2D_RECT_F, alpha: f32) {
        let pal = self.pal();
        self.renderer.draw_text(
            "声音与输出",
            &self.renderer.fmt_title,
            rect(p.left + 18.0, p.top + 14.0, p.right - 90.0, p.top + 38.0),
            self.ink(0.96 * alpha),
        );
        let vol_badge = if self.status.muted {
            "已静音".to_string()
        } else {
            format!("{}%", self.status.volume_percent)
        };
        self.renderer.draw_text(
            &vol_badge,
            &self.renderer.fmt_body_right,
            rect(p.right - 90.0, p.top + 14.0, p.right - 18.0, p.top + 38.0),
            if self.status.muted {
                rgba(pal.danger.r, pal.danger.g, pal.danger.b, 0.95 * alpha)
            } else {
                self.accent_col(0.92 * alpha)
            },
        );

        let (mute_r, track_r) = self.volume_slider_rects(p);
        let mute_bg = self.surface(
            if self.hovered == Some(FlyoutHit::MuteBtn) { 0.18 } else { 0.09 },
            if self.hovered == Some(FlyoutHit::MuteBtn) { 0.12 } else { 0.07 },
            alpha,
        );
        self.renderer.fill_rr(mute_r, 10.0, mute_bg);
        self.draw_speaker_glyph(
            (mute_r.left + mute_r.right) * 0.5,
            (mute_r.top + mute_r.bottom) * 0.5,
            self.status.muted || self.status.volume_percent == 0,
            self.status.volume_percent,
            alpha,
        );

        self.draw_glass_slider(track_r, self.vol_spring.pos, alpha);

        let sec_y = p.top + 96.0;
        self.renderer.draw_line(
            p.left + 16.0,
            sec_y,
            p.right - 16.0,
            sec_y,
            1.0,
            self.surface(0.12, 0.12, alpha),
        );
        self.renderer.draw_text(
            "输出设备",
            &self.renderer.fmt_small,
            rect(p.left + 18.0, sec_y + 8.0, p.right - 18.0, sec_y + 26.0),
            self.ink(0.58 * alpha),
        );

        let list_top = sec_y + 30.0;
        if self.audio_devices.is_empty() {
            self.renderer.draw_text(
                "未检测到活跃音频输出设备",
                &self.renderer.fmt_small,
                rect(p.left + 18.0, list_top, p.right - 18.0, list_top + 32.0),
                self.ink(0.54 * alpha),
            );
        } else {
            let max_off = self.audio_devices.len().saturating_sub(5);
            let off = self.audio_scroll_offset.min(max_off);
            for (vis_slot, dev) in self.audio_devices.iter().skip(off).take(5).enumerate() {
                let i = off + vis_slot;
                let row_y = list_top + vis_slot as f32 * 36.0;
                let row_r = rect(p.left + 12.0, row_y, p.right - 12.0, row_y + 32.0);
                let hov = self.hovered == Some(FlyoutHit::AudioDevice(i));
                if dev.is_default {
                    self.renderer.fill_rr(
                        row_r,
                        10.0,
                        rgba(
                            pal.row_active_bg.r,
                            pal.row_active_bg.g,
                            pal.row_active_bg.b,
                            (pal.row_active_bg.a + if hov { 0.08 } else { 0.0 }) * alpha,
                        ),
                    );
                    self.renderer.stroke_rr(
                        row_r,
                        10.0,
                        1.0,
                        rgba(pal.row_active_border.r, pal.row_active_border.g, pal.row_active_border.b, pal.row_active_border.a * alpha),
                    );
                } else if hov {
                    self.renderer
                        .fill_rr(row_r, 10.0, self.surface(0.11, 0.08, alpha));
                }

                let dot_x = row_r.left + 14.0;
                let dot_y = (row_r.top + row_r.bottom) * 0.5;
                if dev.is_default {
                    self.renderer
                        .fill_circle(dot_x, dot_y, 4.0, self.accent_col(0.98 * alpha));
                } else {
                    self.renderer
                        .fill_circle(dot_x, dot_y, 3.0, self.ink(0.28 * alpha));
                }

                self.renderer.draw_text(
                    &dev.name,
                    &self.renderer.fmt_body,
                    rect(row_r.left + 28.0, row_r.top, row_r.right - 12.0, row_r.bottom),
                    self.ink((if dev.is_default { 0.98 } else { 0.84 }) * alpha),
                );
            }
        }

        let foot_r = rect(p.left + 14.0, p.bottom - 38.0, p.right - 14.0, p.bottom - 12.0);
        self.draw_footer_btn(foot_r, "打开系统声音设置", self.hovered == Some(FlyoutHit::SoundSettings), alpha);
    }

    // ==================== BATTERY / POWER PANEL ====================

    fn draw_battery_panel(&self, p: D2D_RECT_F, alpha: f32) {
        let pal = self.pal();
        self.renderer.draw_text(
            "电源与性能",
            &self.renderer.fmt_title,
            rect(p.left + 18.0, p.top + 14.0, p.right - 18.0, p.top + 38.0),
            self.ink(0.96 * alpha),
        );

        // Read-only Battery Telemetry Card with unmistakable battery cell silhouette + positive terminal nub
        // (distinct from interactive Volume / Brightness sliders!)
        let card_r = rect(p.left + 14.0, p.top + 44.0, p.right - 14.0, p.top + 90.0);
        self.renderer
            .fill_rr(card_r, 11.0, self.surface(0.075, 0.055, alpha));
        self.renderer
            .stroke_rr(card_r, 11.0, 1.0, self.surface(0.13, 0.11, alpha));

        // Left: Crisp macOS battery icon silhouette (frame + positive terminal nub + colored inner charge cell)
        let bx = card_r.left + 12.0;
        let by = (card_r.top + card_r.bottom) * 0.5;
        let bw = 38.0;
        let bh = 20.0;
        let body_r = rect(bx, by - bh * 0.5, bx + bw, by + bh * 0.5);
        let nub_r = rect(bx + bw + 1.5, by - 4.0, bx + bw + 4.2, by + 4.0);
        let outline_col = self.ink(0.55 * alpha);
        self.renderer.stroke_rr(body_r, 4.5, 1.4, outline_col);
        self.renderer.fill_rr(nub_r, 1.2, outline_col);

        let frac = if self.status.has_battery {
            (self.status.battery_percent as f32 / 100.0).clamp(0.06, 1.0)
        } else {
            1.0
        };
        let cell_col = if self.status.has_battery && self.status.battery_percent <= 20 && !self.status.charging {
            rgba(pal.danger.r, pal.danger.g, pal.danger.b, 0.94 * alpha)
        } else if self.status.has_battery && self.status.battery_percent <= 35 && !self.status.plugged_in {
            rgba(pal.amber.r, pal.amber.g, pal.amber.b, 0.94 * alpha)
        } else {
            rgba(pal.green.r, pal.green.g, pal.green.b, 0.90 * alpha)
        };
        let pad = 2.6;
        let inner_w = (bw - pad * 2.0) * frac;
        self.renderer.fill_rr(
            rect(body_r.left + pad, body_r.top + pad, body_r.left + pad + inner_w, body_r.bottom - pad),
            2.4,
            cell_col,
        );
        // Subtle lightning bolt inside battery icon when plugged in / charging
        if self.status.charging || self.status.plugged_in {
            let lcx = bx + bw * 0.5;
            let lcy = by;
            let bolt_col = rgba(1.0, 1.0, 1.0, 0.96 * alpha);
            self.renderer.draw_line(lcx + 1.5, lcy - 5.2, lcx - 2.2, lcy + 0.4, 1.6, bolt_col);
            self.renderer.draw_line(lcx - 2.2, lcy + 0.4, lcx + 1.8, lcy + 0.4, 1.6, bolt_col);
            self.renderer.draw_line(lcx + 1.8, lcy + 0.4, lcx - 1.5, lcy + 5.2, 1.6, bolt_col);
        }

        // Right: Two-line battery percentage + status readout
        let text_left = bx + bw + 14.0;
        let headline = if !self.status.has_battery {
            "交流电源".to_string()
        } else if self.status.plugged_in {
            if self.status.battery_percent >= 100 {
                format!("{}% · 已充满", self.status.battery_percent)
            } else {
                format!("{}% · 充电中", self.status.battery_percent)
            }
        } else {
            format!("{}% · 使用电池", self.status.battery_percent)
        };
        self.renderer.draw_text(
            &headline,
            &self.renderer.fmt_body,
            rect(text_left, card_r.top + 6.0, card_r.right - 10.0, card_r.top + 25.0),
            self.ink(0.96 * alpha),
        );

        let sub = if !self.status.has_battery {
            "已接通外接交流电源".to_string()
        } else if self.status.plugged_in {
            "已接通外接电源".to_string()
        } else if let Some(secs) = self.status.remaining_secs {
            let h = secs / 3600;
            let m = (secs % 3600) / 60;
            if h > 0 {
                format!("预计剩余 {} 小时 {} 分钟", h, m)
            } else {
                format!("预计剩余 {} 分钟", m.max(1))
            }
        } else if self.status.battery_saver {
            "节电模式已开启".to_string()
        } else {
            "正在估算剩余续航...".to_string()
        };
        self.renderer.draw_text(
            &sub,
            &self.renderer.fmt_small,
            rect(text_left, card_r.top + 24.0, card_r.right - 10.0, card_r.bottom - 5.0),
            self.ink(0.64 * alpha),
        );

        let sec_y = p.top + 98.0;
        self.renderer.draw_line(
            p.left + 16.0,
            sec_y,
            p.right - 16.0,
            sec_y,
            1.0,
            self.surface(0.12, 0.12, alpha),
        );
        self.renderer.draw_text(
            "电源方案",
            &self.renderer.fmt_small,
            rect(p.left + 18.0, sec_y + 8.0, p.right - 18.0, sec_y + 24.0),
            self.ink(0.58 * alpha),
        );

        let list_top = sec_y + 28.0;
        let max_off = self.power_plans.len().saturating_sub(5);
        let off = self.power_scroll_offset.min(max_off);
        for (vis_slot, plan) in self.power_plans.iter().skip(off).take(5).enumerate() {
            let i = off + vis_slot;
            let ry = list_top + vis_slot as f32 * 36.0;
            let rr = rect(p.left + 12.0, ry, p.right - 12.0, ry + 32.0);
            let hov = self.hovered == Some(FlyoutHit::PowerPlan(i));
            if plan.active {
                self.renderer.fill_rr(
                    rr,
                    10.0,
                    rgba(
                        pal.row_active_bg.r,
                        pal.row_active_bg.g,
                        pal.row_active_bg.b,
                        (pal.row_active_bg.a + if hov { 0.08 } else { 0.0 }) * alpha,
                    ),
                );
                self.renderer.stroke_rr(
                    rr,
                    10.0,
                    1.0,
                    rgba(pal.row_active_border.r, pal.row_active_border.g, pal.row_active_border.b, pal.row_active_border.a * alpha),
                );
            } else if hov {
                self.renderer
                    .fill_rr(rr, 10.0, self.surface(0.11, 0.08, alpha));
            }

            let dot_x = rr.left + 14.0;
            let dot_y = (rr.top + rr.bottom) * 0.5;
            if plan.active {
                self.renderer
                    .fill_circle(dot_x, dot_y, 4.0, self.accent_col(0.98 * alpha));
            } else {
                self.renderer
                    .fill_circle(dot_x, dot_y, 3.0, self.ink(0.28 * alpha));
            }

            self.renderer.draw_text(
                &plan.name,
                &self.renderer.fmt_body,
                rect(rr.left + 28.0, rr.top, rr.right - 12.0, rr.bottom),
                self.ink((if plan.active { 0.98 } else { 0.84 }) * alpha),
            );
        }

        // Control Center Quick Toggles: Keep Awake (Caffeine) & Do Not Disturb
        let row0_y = p.bottom - 140.0;
        let row1_y = p.bottom - 102.0;
        let row2_y = p.bottom - 66.0;
        let btn_h = 28.0;
        let gap = 8.0;
        let bw = (p.right - p.left - 28.0 - gap) * 0.5;
        let x1 = p.left + 14.0;
        let x2 = x1 + bw + gap;

        let ctrl_tiles = [
            (
                rect(x1, row0_y, x1 + bw, row0_y + 30.0),
                FlyoutHit::ActionKeepAwake,
                if self.keep_awake { "防息屏 · 已开启" } else { "防息屏" },
                self.keep_awake,
                rgba(0.92, 0.58, 0.14, 0.86 * alpha),
                rgba(1.0, 0.78, 0.36, 0.72 * alpha),
            ),
            (
                rect(x2, row0_y, x2 + bw, row0_y + 30.0),
                FlyoutHit::ActionDoNotDisturb,
                if self.do_not_disturb { "免打扰 · 已开启" } else { "免打扰" },
                self.do_not_disturb,
                rgba(0.48, 0.34, 0.88, 0.86 * alpha),
                rgba(0.76, 0.64, 1.0, 0.72 * alpha),
            ),
        ];
        for (tr, hit, lbl, active, act_bg, act_bd) in ctrl_tiles {
            let hov = self.hovered.as_ref() == Some(&hit);
            if active {
                self.renderer.fill_rr(tr, 9.0, act_bg);
                self.renderer.stroke_rr(tr, 9.0, 1.0, act_bd);
                self.renderer.draw_text(
                    lbl,
                    &self.renderer.fmt_small_center,
                    tr,
                    rgba(1.0, 1.0, 1.0, 0.98 * alpha),
                );
            } else {
                self.renderer.fill_rr(
                    tr,
                    9.0,
                    self.surface(if hov { 0.18 } else { 0.09 }, if hov { 0.12 } else { 0.06 }, alpha),
                );
                self.renderer
                    .stroke_rr(tr, 9.0, 1.0, self.surface(0.14, 0.12, alpha));
                self.renderer
                    .draw_text(lbl, &self.renderer.fmt_small_center, tr, self.ink(0.90 * alpha));
            }
        }

        let confirm_active = self.power_confirm.and_then(|(k, t)| {
            if t.elapsed().as_millis() < 3500 { Some(k) } else { None }
        });

        let restart_armed = confirm_active == Some(PowerConfirmKind::Restart);
        let shutdown_armed = confirm_active == Some(PowerConfirmKind::Shutdown);

        let buttons = [
            (rect(x1, row1_y, x1 + bw, row1_y + btn_h), FlyoutHit::ActionSleep, "睡眠", false, false),
            (rect(x2, row1_y, x2 + bw, row1_y + btn_h), FlyoutHit::ActionLock, "锁屏", false, false),
            (
                rect(x1, row2_y, x1 + bw, row2_y + btn_h),
                FlyoutHit::ActionRestart,
                if restart_armed { "确认重启?" } else { "重启" },
                restart_armed,
                false,
            ),
            (
                rect(x2, row2_y, x2 + bw, row2_y + btn_h),
                FlyoutHit::ActionShutdown,
                if shutdown_armed { "确认关机?" } else { "关机" },
                false,
                shutdown_armed,
            ),
        ];
        for (br, hit, label, is_amber, is_red) in buttons {
            let hov = self.hovered.as_ref() == Some(&hit);
            let (bg, border, txt) = if is_red {
                (
                    rgba(0.92, 0.24, 0.28, (if hov { 0.90 } else { 0.78 }) * alpha),
                    rgba(1.0, 0.56, 0.58, 0.85 * alpha),
                    rgba(1.0, 1.0, 1.0, 0.99 * alpha),
                )
            } else if is_amber {
                (
                    rgba(0.90, 0.56, 0.16, (if hov { 0.88 } else { 0.76 }) * alpha),
                    rgba(1.0, 0.78, 0.42, 0.85 * alpha),
                    rgba(1.0, 1.0, 1.0, 0.99 * alpha),
                )
            } else {
                let is_danger_idle = hit == FlyoutHit::ActionShutdown;
                (
                    self.surface(if hov { 0.18 } else { 0.09 }, if hov { 0.12 } else { 0.06 }, alpha),
                    self.surface(0.14, 0.12, alpha),
                    if is_danger_idle {
                        rgba(pal.danger.r, pal.danger.g, pal.danger.b, 0.95 * alpha)
                    } else {
                        self.ink(0.92 * alpha)
                    },
                )
            };
            self.renderer.fill_rr(br, 9.0, bg);
            self.renderer.stroke_rr(br, 9.0, 1.0, border);
            self.renderer
                .draw_text(label, &self.renderer.fmt_small_center, br, txt);
        }

        let foot_r = rect(p.left + 14.0, p.bottom - 32.0, p.right - 14.0, p.bottom - 10.0);
        self.draw_footer_btn(foot_r, "系统电源设置", self.hovered == Some(FlyoutHit::PowerSettings), alpha);
    }

    // ==================== COUNTDOWN TIMER PANEL (MINIMALIST CHRONOMETER) ====================

    // ==================== CLOCK & CALENDAR PANEL ====================

    fn draw_clock_panel(&self, p: D2D_RECT_F, alpha: f32) {
        let pal = self.pal();
        self.renderer.draw_text(
            &self.status.time_sec_str,
            &self.renderer.fmt_hero_clock,
            rect(p.left + 16.0, p.top + 14.0, p.right - 16.0, p.top + 56.0),
            self.ink(0.98 * alpha),
        );
        self.renderer.draw_text(
            &self.status.date_full_str,
            &self.renderer.fmt_tip,
            rect(p.left + 16.0, p.top + 56.0, p.right - 16.0, p.top + 76.0),
            self.ink(0.72 * alpha),
        );

        let div_y = p.top + 84.0;
        self.renderer.draw_line(
            p.left + 16.0,
            div_y,
            p.right - 16.0,
            div_y,
            1.0,
            self.surface(0.12, 0.12, alpha),
        );

        let nav_y = div_y + 10.0;
        let month_title = format!("{}年{}月", self.cal_year, self.cal_month);
        self.renderer.draw_text(
            &month_title,
            &self.renderer.fmt_title,
            rect(p.left + 18.0, nav_y, p.left + 150.0, nav_y + 28.0),
            self.ink(0.94 * alpha),
        );

        let (prev_r, next_r, today_r) = self.calendar_nav_rects(p);
        let is_current_month =
            self.cal_year == self.status.year && self.cal_month == self.status.month;
        if !is_current_month {
            let hov = self.hovered == Some(FlyoutHit::CalToday);
            self.renderer.fill_rr(
                today_r,
                8.0,
                rgba(pal.accent.r, pal.accent.g, pal.accent.b, (if hov { 0.34 } else { 0.22 }) * alpha),
            );
            self.renderer.draw_text(
                "今天",
                &self.renderer.fmt_small_center,
                today_r,
                self.accent_col(0.96 * alpha),
            );
        }

        for (r, hit, sym) in [
            (prev_r, FlyoutHit::CalPrev, "‹"),
            (next_r, FlyoutHit::CalNext, "›"),
        ] {
            let hov = self.hovered.as_ref() == Some(&hit);
            self.renderer.fill_rr(
                r,
                8.0,
                self.surface(if hov { 0.18 } else { 0.08 }, if hov { 0.12 } else { 0.06 }, alpha),
            );
            self.renderer.draw_text(
                sym,
                &self.renderer.fmt_clock,
                r,
                self.ink(0.92 * alpha),
            );
        }

        let grid_left = p.left + 14.0;
        let cell_w = (p.right - p.left - 28.0) / 7.0;
        let wd_y = nav_y + 34.0;
        let weekdays = ["一", "二", "三", "四", "五", "六", "日"];
        for (i, w) in weekdays.iter().enumerate() {
            let cr = rect(
                grid_left + i as f32 * cell_w,
                wd_y,
                grid_left + (i + 1) as f32 * cell_w,
                wd_y + 22.0,
            );
            let col = if i >= 5 {
                self.accent_col(0.76 * alpha)
            } else {
                self.ink(0.56 * alpha)
            };
            self.renderer
                .draw_text(w, &self.renderer.fmt_small_center, cr, col);
        }

        let grid_top = wd_y + 24.0;
        let cell_h = 28.5;
        let first_wd = system_status::weekday_monday_first(self.cal_year, self.cal_month, 1);
        let days_cur = system_status::days_in_month(self.cal_year, self.cal_month);
        let (prev_y, prev_m) = if self.cal_month == 1 {
            (self.cal_year - 1, 12)
        } else {
            (self.cal_year, self.cal_month - 1)
        };
        let days_prev = system_status::days_in_month(prev_y, prev_m);

        for slot in 0..42u32 {
            let row = slot / 7;
            let col = slot % 7;
            let cx = grid_left + col as f32 * cell_w;
            let cy = grid_top + row as f32 * cell_h;
            let cr = rect(cx, cy, cx + cell_w, cy + cell_h);

            let (day_num, in_month) = if slot < first_wd {
                (days_prev - (first_wd - 1 - slot), false)
            } else if slot - first_wd < days_cur {
                (slot - first_wd + 1, true)
            } else {
                (slot - first_wd - days_cur + 1, false)
            };

            let is_today = in_month
                && self.cal_year == self.status.year
                && self.cal_month == self.status.month
                && day_num == self.status.day;

            if is_today {
                let pill = rect(cx + 5.0, cy + 2.0, cx + cell_w - 5.0, cy + cell_h - 2.0);
                self.renderer
                    .fill_rr(pill, 12.0, rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.90 * alpha));
            }

            let txt_col = if is_today {
                rgba(1.0, 1.0, 1.0, 0.99 * alpha)
            } else if in_month {
                if col >= 5 {
                    self.accent_col(0.90 * alpha)
                } else {
                    self.ink(0.90 * alpha)
                }
            } else {
                self.ink(0.28 * alpha)
            };

            let num_s = day_num.to_string();
            self.renderer
                .draw_text(&num_s, &self.renderer.fmt_small_center, cr, txt_col);
        }

        let foot_r = rect(p.left + 14.0, p.bottom - 36.0, p.right - 14.0, p.bottom - 12.0);
        self.draw_footer_btn(foot_r, "日期和时间设置", self.hovered == Some(FlyoutHit::DateSettings), alpha);
    }

    fn calendar_nav_rects(&self, p: D2D_RECT_F) -> (D2D_RECT_F, D2D_RECT_F, D2D_RECT_F) {
        let nav_y = p.top + 94.0;
        let next_r = rect(p.right - 42.0, nav_y, p.right - 16.0, nav_y + 26.0);
        let prev_r = rect(next_r.left - 32.0, nav_y, next_r.left - 6.0, nav_y + 26.0);
        let today_r = rect(prev_r.left - 48.0, nav_y, prev_r.left - 8.0, nav_y + 26.0);
        (prev_r, next_r, today_r)
    }

    fn draw_speaker_glyph(&self, cx: f32, cy: f32, muted: bool, vol: i32, alpha: f32) {
        let col = self.ink(0.92 * alpha);
        self.renderer
            .fill_rr(rect(cx - 7.0, cy - 3.0, cx - 3.0, cy + 3.0), 1.0, col);
        self.renderer
            .draw_line(cx - 3.0, cy - 3.0, cx + 1.0, cy - 6.0, 1.6, col);
        self.renderer
            .draw_line(cx + 1.0, cy - 6.0, cx + 1.0, cy + 6.0, 1.6, col);
        self.renderer
            .draw_line(cx + 1.0, cy + 6.0, cx - 3.0, cy + 3.0, 1.6, col);
        if muted {
            let d = self.pal().danger;
            let red = rgba(d.r, d.g, d.b, 0.96 * alpha);
            self.renderer
                .draw_line(cx + 3.5, cy - 3.0, cx + 8.5, cy + 3.0, 1.6, red);
            self.renderer
                .draw_line(cx + 8.5, cy - 3.0, cx + 3.5, cy + 3.0, 1.6, red);
        } else {
            self.renderer
                .draw_line(cx + 4.0, cy - 2.5, cx + 4.0, cy + 2.5, 1.5, col);
            if vol > 45 {
                self.renderer
                    .draw_line(cx + 7.0, cy - 4.5, cx + 7.0, cy + 4.5, 1.5, col);
            }
        }
    }

    // ==================== HIT TESTING & INPUT ====================

    fn hit_test(&self, x: f32, y: f32) -> Option<FlyoutHit> {
        let p = self.panel_rect_dip();
        match self.kind {
            FlyoutKind::Tray => {
                let cols = self.tray_cols();
                let max_show = cols * 5;
                let scroll_row = self.tray_scroll_row.min(self.tray_max_scroll_row());
                let start_idx = scroll_row * cols;
                let vis_count = self.tray_icons.len().saturating_sub(start_idx).min(max_show);
                for vis_slot in 0..vis_count {
                    let i = start_idx + vis_slot;
                    let cell = self.tray_cell_rect(p, vis_slot);
                    if point_in_rect(x, y, cell) {
                        let pin_r = self.tray_pin_rect(cell);
                        if point_in_rect(x, y, pin_r) {
                            return Some(FlyoutHit::TrayPinBtn(i));
                        }
                        return Some(FlyoutHit::TrayIcon(i));
                    }
                }
                None
            }
            FlyoutKind::Bluetooth => {
                if self.connectivity.summary.bt_available
                    && point_in_rect(x, y, self.bt_toggle_rect(p))
                {
                    return Some(FlyoutHit::BtToggle);
                }
                let list_top = p.top + 98.0;
                for i in 0..self.connectivity.bt_devices.len().min(6) {
                    let ry = list_top + i as f32 * 38.0;
                    if point_in_rect(x, y, rect(p.left + 12.0, ry, p.right - 12.0, ry + 34.0)) {
                        return Some(FlyoutHit::BtDevice(i));
                    }
                }
                let (btn_l, btn_r) = self.footer_two_btn_rects(p);
                if point_in_rect(x, y, btn_l) {
                    return Some(FlyoutHit::BtRefresh);
                }
                if point_in_rect(x, y, btn_r) {
                    return Some(FlyoutHit::BtSettings);
                }
                None
            }
            FlyoutKind::Network => {
                if self.connectivity.summary.wifi_available
                    && point_in_rect(x, y, self.wifi_toggle_rect(p))
                {
                    return Some(FlyoutHit::WifiToggle);
                }
                if self.connectivity.summary.wifi_connected
                    && point_in_rect(x, y, self.wifi_disconnect_rect(p))
                {
                    return Some(FlyoutHit::WifiDisconnect);
                }
                if self.wifi_pwd_target.is_some() {
                    let (_, input_r, eye_r, submit_r, cancel_r) = self.wifi_pwd_rects(p);
                    if point_in_rect(x, y, eye_r) {
                        return Some(FlyoutHit::WifiPwdReveal);
                    }
                    if point_in_rect(x, y, input_r) {
                        return Some(FlyoutHit::WifiPwdBox);
                    }
                    if point_in_rect(x, y, submit_r) {
                        return Some(FlyoutHit::WifiPwdSubmit);
                    }
                    if point_in_rect(x, y, cancel_r) {
                        return Some(FlyoutHit::WifiPwdCancel);
                    }
                }
                if self.connectivity.summary.wifi_enabled {
                    let list_top = self.wifi_list_top(p);
                    for i in 0..self.connectivity.wifi_networks.len().min(6) {
                        let ry = list_top + i as f32 * 36.0;
                        if point_in_rect(x, y, rect(p.left + 12.0, ry, p.right - 12.0, ry + 32.0)) {
                            return Some(FlyoutHit::WifiNetwork(i));
                        }
                    }
                }
                let (btn_l, btn_r) = self.footer_two_btn_rects(p);
                if point_in_rect(x, y, btn_l) {
                    return Some(FlyoutHit::WifiScan);
                }
                if point_in_rect(x, y, btn_r) {
                    return Some(FlyoutHit::NetSettings);
                }
                None
            }
            FlyoutKind::Brightness => {
                let mr = self.bright_master_slider_rect(p);
                if point_in_rect(x, y, rect(mr.left - 4.0, mr.top - 4.0, mr.right + 4.0, mr.bottom + 4.0)) {
                    return Some(FlyoutHit::BrightSlider(None));
                }
                for (pr, pct) in self.bright_preset_rects(p) {
                    if point_in_rect(x, y, pr) {
                        return Some(FlyoutHit::BrightPreset(pct));
                    }
                }
                if self.brightness.monitors.len() > 1 {
                    let sec_y = p.top + 130.0;
                    for i in 0..self.brightness.monitors.len().min(3) {
                        let sy = sec_y + 26.0 + i as f32 * 44.0 + 18.0;
                        if point_in_rect(x, y, rect(p.left + 12.0, sy, p.right - 12.0, sy + 20.0)) {
                            return Some(FlyoutHit::BrightSlider(Some(i)));
                        }
                    }
                }
                if point_in_rect(x, y, rect(p.left + 14.0, p.bottom - 38.0, p.right - 14.0, p.bottom - 12.0)) {
                    return Some(FlyoutHit::DisplaySettings);
                }
                None
            }
            FlyoutKind::Media => {
                let (prev_r, play_r, next_r) = self.media_btn_rects(p);
                if point_in_rect(x, y, play_r) {
                    return Some(FlyoutHit::MediaPlayPause);
                }
                if point_in_rect(x, y, prev_r) {
                    return Some(FlyoutHit::MediaPrev);
                }
                if point_in_rect(x, y, next_r) {
                    return Some(FlyoutHit::MediaNext);
                }
                None
            }
            FlyoutKind::Settings => {
                // Sticky header controls (unscrolled coordinates)
                if point_in_rect(x, y, self.settings_version_badge_rect(p)) {
                    return Some(FlyoutHit::SettingsVersionBadge);
                }
                for (tr, tab) in self.settings_tab_rects(p) {
                    if point_in_rect(x, y, tr) {
                        return Some(FlyoutHit::SettingsTab(tab));
                    }
                }
                if y < p.top + SETTINGS_HEADER_H_DIP {
                    return None;
                }
                let sy = y + self.settings_scroll_y.clamp(0.0, self.settings_max_scroll());
                match self.settings_tab {
                    SettingsTab::AppearanceDock => {
                        for (sr, mode, _) in self.settings_theme_rects(p) {
                            if point_in_rect(x, sy, sr) {
                                return Some(FlyoutHit::SettingsTheme(mode));
                            }
                        }
                        let isr = self.settings_icon_slider_rect(p);
                        if point_in_rect(
                            x,
                            sy,
                            rect(isr.left - 4.0, isr.top - 4.0, isr.right + 4.0, isr.bottom + 4.0),
                        ) {
                            return Some(FlyoutHit::SettingsIconSlider);
                        }
                        let dock_card = self.settings_dock_card_rect(p);
                        for (rr, id, _) in
                            self.settings_card_toggle_rows(dock_card, 28.0, SETTINGS_DOCK_TOGGLES)
                        {
                            if point_in_rect(x, sy, rr) {
                                return Some(FlyoutHit::SettingsToggle(id));
                            }
                        }
                        let (_, clone_btn, restore_btn) = self.settings_taskbar_clone_rects(p);
                        if point_in_rect(x, sy, clone_btn) {
                            return Some(FlyoutHit::SettingsCloneTaskbar);
                        }
                        if let Some(rb) = restore_btn {
                            if point_in_rect(x, sy, rb) {
                                return Some(FlyoutHit::SettingsRestorePinBackup);
                            }
                        }
                    }
                    SettingsTab::TopBarScreen => {
                        let tb_card = self.settings_topbar_card_rect(p);
                        for (rr, id, _) in
                            self.settings_card_toggle_rows(tb_card, 30.0, SETTINGS_TOPBAR_TOGGLES)
                        {
                            if point_in_rect(x, sy, rr) {
                                return Some(FlyoutHit::SettingsToggle(id));
                            }
                        }
                        let mm_card = self.settings_multimon_card_rect(p);
                        for (rr, id, _) in
                            self.settings_card_toggle_rows(mm_card, 30.0, SETTINGS_MULTIMON_TOGGLES)
                        {
                            if point_in_rect(x, sy, rr) {
                                return Some(FlyoutHit::SettingsToggle(id));
                            }
                        }
                        for (cr, corner_id, _, _, _) in self.settings_hot_corner_rects(p) {
                            if point_in_rect(x, sy, cr) {
                                return Some(FlyoutHit::SettingsHotCorner(corner_id));
                            }
                        }
                    }
                    SettingsTab::Shortcuts => {
                        let qt_card = self.settings_quick_toggle_card_rect(p);
                        for (rr, id, _) in
                            self.settings_card_toggle_rows(qt_card, 30.0, SETTINGS_SHORTCUT_TOGGLES)
                        {
                            if point_in_rect(x, sy, rr) {
                                return Some(FlyoutHit::SettingsToggle(id));
                            }
                        }
                        let (_, ss_rec, ss_act, cb_rec, cb_act, ret_btn, _) =
                            self.settings_hotkey_card_rects(p);
                        if point_in_rect(x, sy, ss_rec) {
                            return Some(FlyoutHit::SettingsRecordHotkey(HotkeyTarget::Screenshot));
                        }
                        if point_in_rect(x, sy, ss_act) {
                            return Some(FlyoutHit::SettingsQuickScreenshot);
                        }
                        if point_in_rect(x, sy, cb_rec) {
                            return Some(FlyoutHit::SettingsRecordHotkey(HotkeyTarget::Clipboard));
                        }
                        if point_in_rect(x, sy, cb_act) {
                            return Some(FlyoutHit::SettingsQuickClipboard);
                        }
                        if point_in_rect(x, sy, ret_btn) {
                            return Some(FlyoutHit::SettingsCycleClipboardRetention);
                        }
                    }
                    SettingsTab::System => {
                        let (_, upd_toggle_row, upd_btn) = self.settings_update_card_rects(p);
                        if point_in_rect(x, sy, upd_toggle_row) {
                            return Some(FlyoutHit::SettingsToggle(SettingsToggleId::AutoUpdate));
                        }
                        if point_in_rect(x, sy, upd_btn) {
                            return Some(FlyoutHit::SettingsUpdateAction);
                        }
                        let (_, pwr_row, logs_btn) = self.settings_power_logs_rects(p);
                        if point_in_rect(x, sy, pwr_row) {
                            return Some(FlyoutHit::SettingsToggle(SettingsToggleId::BatterySaverFps));
                        }
                        if point_in_rect(x, sy, logs_btn) {
                            return Some(FlyoutHit::SettingsOpenLogs);
                        }
                        for (cr, i) in self.settings_game_chip_rects(p) {
                            if point_in_rect(x, sy, cr) {
                                return Some(FlyoutHit::SettingsRemoveGame(i));
                            }
                        }
                    }
                }
                None
            }
            FlyoutKind::Volume => {
                let (mute_r, track_r) = self.volume_slider_rects(p);
                if point_in_rect(x, y, mute_r) {
                    return Some(FlyoutHit::MuteBtn);
                }
                if point_in_rect(
                    x,
                    y,
                    rect(track_r.left - 4.0, track_r.top - 4.0, track_r.right + 4.0, track_r.bottom + 4.0),
                ) {
                    return Some(FlyoutHit::VolumeSlider);
                }
                let list_top = p.top + 126.0;
                let max_off = self.audio_devices.len().saturating_sub(5);
                let off = self.audio_scroll_offset.min(max_off);
                let vis_count = self.audio_devices.len().saturating_sub(off).min(5);
                for vis_slot in 0..vis_count {
                    let i = off + vis_slot;
                    let ry = list_top + vis_slot as f32 * 36.0;
                    if point_in_rect(x, y, rect(p.left + 12.0, ry, p.right - 12.0, ry + 32.0)) {
                        return Some(FlyoutHit::AudioDevice(i));
                    }
                }
                if point_in_rect(x, y, rect(p.left + 14.0, p.bottom - 38.0, p.right - 14.0, p.bottom - 12.0)) {
                    return Some(FlyoutHit::SoundSettings);
                }
                None
            }
            FlyoutKind::Battery => {
                let list_top = p.top + 126.0;
                let max_off = self.power_plans.len().saturating_sub(5);
                let off = self.power_scroll_offset.min(max_off);
                let vis_count = self.power_plans.len().saturating_sub(off).min(5);
                for vis_slot in 0..vis_count {
                    let i = off + vis_slot;
                    let ry = list_top + vis_slot as f32 * 36.0;
                    if point_in_rect(x, y, rect(p.left + 12.0, ry, p.right - 12.0, ry + 32.0)) {
                        return Some(FlyoutHit::PowerPlan(i));
                    }
                }
                let row0_y = p.bottom - 140.0;
                let row1_y = p.bottom - 102.0;
                let row2_y = p.bottom - 66.0;
                let btn_h = 28.0;
                let gap = 8.0;
                let bw = (p.right - p.left - 28.0 - gap) * 0.5;
                let x1 = p.left + 14.0;
                let x2 = x1 + bw + gap;
                for (r, hit) in [
                    (rect(x1, row0_y, x1 + bw, row0_y + 30.0), FlyoutHit::ActionKeepAwake),
                    (rect(x2, row0_y, x2 + bw, row0_y + 30.0), FlyoutHit::ActionDoNotDisturb),
                    (rect(x1, row1_y, x1 + bw, row1_y + btn_h), FlyoutHit::ActionSleep),
                    (rect(x2, row1_y, x2 + bw, row1_y + btn_h), FlyoutHit::ActionLock),
                    (rect(x1, row2_y, x1 + bw, row2_y + btn_h), FlyoutHit::ActionRestart),
                    (rect(x2, row2_y, x2 + bw, row2_y + btn_h), FlyoutHit::ActionShutdown),
                ] {
                    if point_in_rect(x, y, r) {
                        return Some(hit);
                    }
                }
                if point_in_rect(x, y, rect(p.left + 14.0, p.bottom - 32.0, p.right - 14.0, p.bottom - 10.0)) {
                    return Some(FlyoutHit::PowerSettings);
                }
                None
            }
            FlyoutKind::Clock => {
                let (prev_r, next_r, today_r) = self.calendar_nav_rects(p);
                if point_in_rect(x, y, prev_r) {
                    return Some(FlyoutHit::CalPrev);
                }
                if point_in_rect(x, y, next_r) {
                    return Some(FlyoutHit::CalNext);
                }
                let is_cur = self.cal_year == self.status.year && self.cal_month == self.status.month;
                if !is_cur && point_in_rect(x, y, today_r) {
                    return Some(FlyoutHit::CalToday);
                }
                if point_in_rect(x, y, rect(p.left + 14.0, p.bottom - 36.0, p.right - 14.0, p.bottom - 12.0)) {
                    return Some(FlyoutHit::DateSettings);
                }
                None
            }
        }
    }

    fn apply_volume_from_x(&mut self, x: f32) {
        let p = self.panel_rect_dip();
        let (_, track_r) = self.volume_slider_rects(p);
        let frac = ((x - track_r.left) / (track_r.right - track_r.left).max(1.0)).clamp(0.0, 1.0);
        let pct = (frac * 100.0).round() as i32;
        system_status::set_master_volume_percent(pct);
        self.status = system_status::query_system_status();
        self.vol_spring.snap(if self.status.muted {
            0.0
        } else {
            self.status.volume_percent as f32 / 100.0
        });
        self.notify_dock();
        self.render_frame();
    }

    fn notify_dock(&self) {
        unsafe {
            let _ = PostMessageW(self.dock_hwnd, WM_FLYOUT_STATUS_CHANGED, WPARAM(0), LPARAM(0));
        }
    }

    fn step_calendar_month(&mut self, delta: i32) {
        let mut m = self.cal_month as i32 + delta;
        let mut y = self.cal_year;
        while m < 1 {
            m += 12;
            y -= 1;
        }
        while m > 12 {
            m -= 12;
            y += 1;
        }
        self.cal_year = y.clamp(1970, 2100);
        self.cal_month = m as u32;
        self.render_frame();
    }

    fn apply_brightness_from_x(&mut self, target_idx: Option<usize>, x: f32) {
        let p = self.panel_rect_dip();
        let track_r = if target_idx.is_none() {
            self.bright_master_slider_rect(p)
        } else {
            rect(p.left + 16.0, 0.0, p.right - 16.0, 0.0)
        };
        let frac = ((x - track_r.left) / (track_r.right - track_r.left).max(1.0)).clamp(0.0, 1.0);
        let pct = (frac * 100.0).round() as u8;
        self.brightness = brightness::optimistic_update(target_idx, pct);
        if target_idx.is_none() || target_idx == Some(0) {
            self.bright_spring.snap(pct as f32 / 100.0);
        }
        brightness::set_brightness_async(target_idx, pct, self.dock_hwnd);
        self.render_frame();
    }

    fn apply_icon_size_from_x(&mut self, x: f32) {
        let p = self.panel_rect_dip();
        let sr = self.settings_icon_slider_rect(p);
        let frac = ((x - sr.left) / (sr.right - sr.left).max(1.0)).clamp(0.0, 1.0);
        let sz = (30.0 + frac * 20.0).round();
        if (self.settings_cfg.dock_icon_size_dip - sz).abs() >= 0.5 {
            self.settings_cfg.dock_icon_size_dip = sz;
            self.push_settings_action(SettingsAction::SetDockIconSize(sz));
            self.render_frame();
        }
    }

    fn submit_wifi_password(&mut self) {
        let Some(net) = self.wifi_pwd_target.take() else {
            return;
        };
        let pwd = std::mem::take(&mut self.wifi_pwd_text);
        self.wifi_pwd_reveal = false;
        self.set_keyboard_focus_mode(false);
        self.reposition_if_size_changed();
        if pwd.is_empty() && net.secured {
            self.connectivity.busy_notice = Some("密码不能为空".to_string());
            self.render_frame();
            return;
        }
        self.connectivity.busy_notice = Some(format!("正在连接 {}...", net.ssid));
        self.render_frame();
        connectivity::connect_wifi_with_password_async(
            net.ssid,
            pwd,
            net.secured,
            net.auth_algo,
            net.cipher_algo,
            self.dock_hwnd,
        );
    }

    fn on_mouse_move(&mut self, x: f32, y: f32) {
        self.mouse_dip = (x, y);
        if self.dragging_volume {
            self.apply_volume_from_x(x);
            return;
        }
        if let Some(target) = self.dragging_brightness {
            self.apply_brightness_from_x(target, x);
            return;
        }
        if self.dragging_icon_size {
            self.apply_icon_size_from_x(x);
            return;
        }
        let next = self.hit_test(x, y);
        if next != self.hovered {
            self.hovered = next;
            self.request_render();
        }
    }

    fn on_lbutton_down(&mut self, x: f32, y: f32) {
        self.mouse_dip = (x, y);
        if self.kind == FlyoutKind::Volume && self.hit_test(x, y) == Some(FlyoutHit::VolumeSlider) {
            self.dragging_volume = true;
            unsafe {
                SetCapture(self.hwnd);
            }
            self.apply_volume_from_x(x);
        } else if self.kind == FlyoutKind::Brightness {
            if let Some(FlyoutHit::BrightSlider(target)) = self.hit_test(x, y) {
                self.dragging_brightness = Some(target);
                unsafe {
                    SetCapture(self.hwnd);
                }
                self.apply_brightness_from_x(target, x);
            }
        } else if self.kind == FlyoutKind::Settings
            && self.hit_test(x, y) == Some(FlyoutHit::SettingsIconSlider)
        {
            self.dragging_icon_size = true;
            unsafe {
                SetCapture(self.hwnd);
            }
            self.apply_icon_size_from_x(x);
        } else if self.kind == FlyoutKind::Tray {
            if let Some(FlyoutHit::TrayIcon(i)) = self.hit_test(x, y) {
                if let Some(item) = self.tray_icons.get(i).cloned() {
                    let is_dbl = self
                        .last_tray_click
                        .map(|(prev_id, t)| prev_id == item.id && t.elapsed().as_millis() <= 420)
                        .unwrap_or(false);
                    self.last_tray_click = if is_dbl {
                        None
                    } else {
                        Some((item.id, Instant::now()))
                    };
                    let anchor = self.tray_cell_screen_rect(i);
                    self.record_tray_interaction(item.target_hwnd);
                    self.push_tray_action(TrayFlyoutAction::MouseEvent {
                        id: item.id,
                        ev: if is_dbl {
                            TrayMouseEvent::LeftDoubleClick
                        } else {
                            TrayMouseEvent::LeftDown
                        },
                        anchor,
                    });
                }
            }
        }
    }

    fn record_tray_interaction(&mut self, target_hwnd: HWND) {
        self.tray_rclick_at = Some(Instant::now());
        let mut pid = 0u32;
        unsafe {
            GetWindowThreadProcessId(target_hwnd, Some(&mut pid));
        }
        self.tray_target_pid = if pid != 0 { Some(pid) } else { None };
    }

    fn on_lbutton_up(&mut self, x: f32, y: f32) {
        self.mouse_dip = (x, y);
        if self.dragging_volume || self.dragging_brightness.is_some() || self.dragging_icon_size {
            self.dragging_volume = false;
            self.dragging_brightness = None;
            self.dragging_icon_size = false;
            unsafe {
                let _ = ReleaseCapture();
            }
            return;
        }
        let Some(hit) = self.hit_test(x, y) else {
            return;
        };
        match hit {
            FlyoutHit::TrayIcon(i) => {
                if let Some(item) = self.tray_icons.get(i).cloned() {
                    let anchor = self.tray_cell_screen_rect(i);
                    self.record_tray_interaction(item.target_hwnd);
                    self.push_tray_action(TrayFlyoutAction::MouseEvent {
                        id: item.id,
                        ev: TrayMouseEvent::LeftUp,
                        anchor,
                    });
                }
            }
            FlyoutHit::TrayPinBtn(i) => {
                self.toggle_tray_pin_at(i);
            }
            FlyoutHit::BtToggle => {
                let next_on = !self.connectivity.summary.bt_enabled;
                self.connectivity.summary.bt_enabled = next_on;
                self.connectivity.busy_notice = Some(if next_on {
                    "正在开启蓝牙...".to_string()
                } else {
                    "正在关闭蓝牙...".to_string()
                });
                self.start_anim_timer();
                self.request_render();
                connectivity::toggle_bluetooth_async(next_on, self.dock_hwnd);
            }
            FlyoutHit::BtDevice(i) => {
                if let Some(dev) = self.connectivity.bt_devices.get(i).cloned() {
                    let want_connect = !dev.connected;
                    self.connectivity.busy_notice = Some(if want_connect {
                        format!("正在连接 {}...", dev.name)
                    } else {
                        format!("正在断开 {}...", dev.name)
                    });
                    self.request_render();
                    connectivity::toggle_bt_device_async(dev, want_connect, self.dock_hwnd);
                }
            }
            FlyoutHit::BtRefresh => {
                self.connectivity.busy_notice = Some("正在刷新蓝牙设备...".to_string());
                self.request_render();
                connectivity::request_async_refresh(self.dock_hwnd, true);
            }
            FlyoutHit::BtSettings => {
                self.hide_immediately();
                system_status::open_uri("ms-settings:bluetooth");
            }
            FlyoutHit::WifiToggle => {
                let next_on = !self.connectivity.summary.wifi_enabled;
                self.connectivity.summary.wifi_enabled = next_on;
                self.connectivity.busy_notice = Some(if next_on {
                    "正在开启 Wi-Fi...".to_string()
                } else {
                    "正在关闭 Wi-Fi...".to_string()
                });
                self.start_anim_timer();
                self.request_render();
                connectivity::toggle_wifi_async(next_on, self.dock_hwnd);
            }
            FlyoutHit::WifiDisconnect => {
                self.connectivity.busy_notice = Some("正在断开 Wi-Fi...".to_string());
                self.request_render();
                connectivity::disconnect_wifi_async(self.dock_hwnd);
            }
            FlyoutHit::WifiNetwork(i) => {
                if let Some(net) = self.connectivity.wifi_networks.get(i).cloned() {
                    if net.connected {
                        // Already connected: no-op
                    } else if !net.profile_name.is_empty() {
                        self.wifi_pwd_target = None;
                        self.wifi_pwd_text.clear();
                        self.reposition_if_size_changed();
                        self.connectivity.busy_notice = Some(format!("正在连接 {}...", net.ssid));
                        self.request_render();
                        connectivity::connect_wifi_profile_async(net.profile_name, self.dock_hwnd);
                    } else if !net.secured {
                        self.wifi_pwd_target = None;
                        self.wifi_pwd_text.clear();
                        self.reposition_if_size_changed();
                        self.connectivity.busy_notice = Some(format!("正在连接 {}...", net.ssid));
                        self.request_render();
                        connectivity::connect_wifi_with_password_async(
                            net.ssid,
                            String::new(),
                            false,
                            net.auth_algo,
                            net.cipher_algo,
                            self.dock_hwnd,
                        );
                    } else {
                        self.wifi_pwd_target = Some(net);
                        self.wifi_pwd_text.clear();
                        self.wifi_pwd_reveal = false;
                        self.reposition_if_size_changed();
                        self.set_keyboard_focus_mode(true);
                        self.render_frame();
                    }
                }
            }
            FlyoutHit::WifiPwdBox => {
                self.set_keyboard_focus_mode(true);
            }
            FlyoutHit::WifiPwdReveal => {
                self.wifi_pwd_reveal = !self.wifi_pwd_reveal;
                self.render_frame();
            }
            FlyoutHit::WifiPwdSubmit => {
                self.submit_wifi_password();
            }
            FlyoutHit::WifiPwdCancel => {
                self.wifi_pwd_target = None;
                self.wifi_pwd_text.clear();
                self.wifi_pwd_reveal = false;
                self.set_keyboard_focus_mode(false);
                self.reposition_if_size_changed();
                self.render_frame();
            }
            FlyoutHit::BrightSlider(target) => {
                self.apply_brightness_from_x(target, x);
            }
            FlyoutHit::BrightPreset(pct) => {
                self.brightness = brightness::optimistic_update(None, pct);
                self.start_anim_timer();
                brightness::set_brightness_async(None, pct, self.dock_hwnd);
                self.request_render();
            }
            FlyoutHit::DisplaySettings => {
                self.hide_immediately();
                system_status::open_uri("ms-settings:display");
            }
            FlyoutHit::MediaPrev => {
                media_control::send_command_async(MediaCommand::Previous, self.dock_hwnd);
            }
            FlyoutHit::MediaPlayPause => {
                self.media.playing = !self.media.playing;
                self.render_frame();
                media_control::send_command_async(MediaCommand::TogglePlayPause, self.dock_hwnd);
            }
            FlyoutHit::MediaNext => {
                media_control::send_command_async(MediaCommand::Next, self.dock_hwnd);
            }
            FlyoutHit::SettingsTab(tab) => {
                if self.settings_tab != tab {
                    self.settings_tab = tab;
                    self.settings_scroll_y = 0.0;
                    if tab == SettingsTab::System {
                        self.logs_total_bytes = crate::logger::total_logs_bytes();
                    }
                    if self.recording_hotkey.take().is_some() {
                        self.set_keyboard_focus_mode(false);
                        self.push_settings_action(SettingsAction::SetHotkeyRecording(false));
                    }
                    self.hovered = self.hit_test(self.mouse_dip.0, self.mouse_dip.1);
                    self.render_frame();
                }
            }
            FlyoutHit::SettingsVersionBadge => {
                if self.settings_tab != SettingsTab::System {
                    self.settings_tab = SettingsTab::System;
                    self.settings_scroll_y = 0.0;
                    self.logs_total_bytes = crate::logger::total_logs_bytes();
                    if self.recording_hotkey.take().is_some() {
                        self.set_keyboard_focus_mode(false);
                        self.push_settings_action(SettingsAction::SetHotkeyRecording(false));
                    }
                    self.hovered = self.hit_test(self.mouse_dip.0, self.mouse_dip.1);
                    self.render_frame();
                }
            }
            FlyoutHit::SettingsTheme(mode) => {
                self.settings_cfg.theme_mode = mode;
                self.push_settings_action(SettingsAction::SetThemeMode(mode));
                self.render_frame();
            }
            FlyoutHit::SettingsIconSlider => {
                self.apply_icon_size_from_x(x);
            }
            FlyoutHit::SettingsToggle(id) => {
                let act = match id {
                    SettingsToggleId::TopBarEnabled => {
                        self.settings_cfg.top_bar_enabled = !self.settings_cfg.top_bar_enabled;
                        SettingsAction::ToggleTopBar
                    }
                    SettingsToggleId::MultiMonitorTopBar => {
                        self.settings_cfg.multi_monitor_top_bar =
                            !self.settings_cfg.multi_monitor_top_bar;
                        SettingsAction::ToggleMultiMonitorTopBar
                    }
                    SettingsToggleId::TopBarAutoHideFullscreen => {
                        self.settings_cfg.top_bar_auto_hide_in_fullscreen =
                            !self.settings_cfg.top_bar_auto_hide_in_fullscreen;
                        SettingsAction::ToggleTopBarAutoHideFullscreen
                    }
                    SettingsToggleId::TopBarPerfMonitor => {
                        self.settings_cfg.top_bar_show_perf_monitor =
                            !self.settings_cfg.top_bar_show_perf_monitor;
                        SettingsAction::ToggleTopBarPerfMonitor
                    }
                    SettingsToggleId::DockAutoHide => {
                        self.settings_cfg.auto_hide = !self.settings_cfg.auto_hide;
                        SettingsAction::ToggleDockAutoHide
                    }
                    SettingsToggleId::DockFollowCursorMonitor => {
                        self.settings_cfg.dock_follow_cursor_monitor =
                            !self.settings_cfg.dock_follow_cursor_monitor;
                        SettingsAction::ToggleDockFollowCursorMonitor
                    }
                    SettingsToggleId::DockAlwaysOnDesktop => {
                        self.settings_cfg.dock_always_on_desktop =
                            !self.settings_cfg.dock_always_on_desktop;
                        SettingsAction::ToggleDockAlwaysOnDesktop
                    }
                    SettingsToggleId::BatterySaverFps => {
                        self.settings_cfg.battery_saver_dock_fps =
                            !self.settings_cfg.battery_saver_dock_fps;
                        SettingsAction::ToggleBatterySaverFps
                    }
                    SettingsToggleId::WinKeyLaunchpad => {
                        self.settings_cfg.win_key_launchpad = !self.settings_cfg.win_key_launchpad;
                        SettingsAction::ToggleWinKeyLaunchpad
                    }
                    SettingsToggleId::HideNativeTaskbar => {
                        self.settings_cfg.hide_native_taskbar =
                            !self.settings_cfg.hide_native_taskbar;
                        SettingsAction::ToggleHideNativeTaskbar
                    }
                    SettingsToggleId::ShowDockFinder => {
                        self.settings_cfg.show_dock_finder = !self.settings_cfg.show_dock_finder;
                        SettingsAction::ToggleShowDockFinder
                    }
                    SettingsToggleId::ShowDockTrash => {
                        self.settings_cfg.show_dock_trash = !self.settings_cfg.show_dock_trash;
                        SettingsAction::ToggleShowDockTrash
                    }
                    SettingsToggleId::SpotlightHotkey => {
                        self.settings_cfg.spotlight_hotkey_enabled =
                            !self.settings_cfg.spotlight_hotkey_enabled;
                        SettingsAction::ToggleSpotlightHotkey
                    }
                    SettingsToggleId::ClipboardEnabled => {
                        self.settings_cfg.clipboard_enabled = !self.settings_cfg.clipboard_enabled;
                        SettingsAction::ToggleClipboardEnabled
                    }
                    SettingsToggleId::AutoUpdate => {
                        self.settings_cfg.auto_update_enabled =
                            !self.settings_cfg.auto_update_enabled;
                        SettingsAction::ToggleAutoUpdate
                    }
                };
                self.push_settings_action(act);
                self.render_frame();
            }
            FlyoutHit::SettingsRecordHotkey(target) => {
                if self.recording_hotkey == Some(target) {
                    self.recording_hotkey = None;
                    self.set_keyboard_focus_mode(false);
                    self.push_settings_action(SettingsAction::SetHotkeyRecording(false));
                } else {
                    self.recording_hotkey = Some(target);
                    self.push_settings_action(SettingsAction::SetHotkeyRecording(true));
                    self.set_keyboard_focus_mode(true);
                }
                self.render_frame();
            }
            FlyoutHit::SettingsCycleClipboardRetention => {
                self.settings_cfg.clipboard_retention_days =
                    crate::dock_config::next_clipboard_retention_days(
                        self.settings_cfg.clipboard_retention_days,
                    );
                self.push_settings_action(SettingsAction::CycleClipboardRetention);
                self.render_frame();
            }
            FlyoutHit::SettingsQuickScreenshot => {
                self.hide_immediately();
                self.push_settings_action(SettingsAction::LaunchScreenshotNow);
            }
            FlyoutHit::SettingsQuickClipboard => {
                self.hide_immediately();
                self.push_settings_action(SettingsAction::OpenClipboardNow);
            }
            FlyoutHit::SettingsUpdateAction => {
                if !matches!(
                    self.update_snap.phase,
                    UpdatePhase::Checking
                        | UpdatePhase::Downloading { .. }
                        | UpdatePhase::Installing { .. }
                ) {
                    self.push_settings_action(SettingsAction::TriggerUpdateAction);
                    self.render_frame();
                }
            }
            FlyoutHit::SettingsOpenLogs => {
                self.hide_immediately();
                self.push_settings_action(SettingsAction::OpenLogsFolder);
            }
            FlyoutHit::SettingsCloneTaskbar => {
                self.push_settings_action(SettingsAction::CloneWindowsTaskbar);
                self.render_frame();
            }
            FlyoutHit::SettingsRestorePinBackup => {
                self.push_settings_action(SettingsAction::RestoreDockPinBackup);
                self.render_frame();
            }
            FlyoutHit::SettingsHotCorner(corner_id) => {
                match corner_id {
                    0 => self.settings_cfg.hot_corners.top_left = self.settings_cfg.hot_corners.top_left.next(),
                    1 => self.settings_cfg.hot_corners.top_right = self.settings_cfg.hot_corners.top_right.next(),
                    2 => self.settings_cfg.hot_corners.bottom_left = self.settings_cfg.hot_corners.bottom_left.next(),
                    _ => self.settings_cfg.hot_corners.bottom_right = self.settings_cfg.hot_corners.bottom_right.next(),
                }
                self.push_settings_action(SettingsAction::CycleHotCorner(corner_id));
                self.render_frame();
            }
            FlyoutHit::SettingsRemoveGame(i) => {
                if i < self.settings_cfg.game_fullscreen_blacklist.len() {
                    let exe = self.settings_cfg.game_fullscreen_blacklist.remove(i);
                    self.push_settings_action(SettingsAction::RemoveGameBlacklist(exe));
                    self.reposition_if_size_changed();
                    self.render_frame();
                }
            }
            FlyoutHit::WifiScan => {
                self.connectivity.busy_notice = Some("正在扫描附近 Wi-Fi...".to_string());
                self.request_render();
                connectivity::scan_wifi_async(self.dock_hwnd);
            }
            FlyoutHit::NetSettings => {
                self.hide_immediately();
                system_status::open_uri("ms-settings:network");
            }
            FlyoutHit::MuteBtn => {
                system_status::toggle_master_mute();
                self.status = system_status::query_system_status();
                self.notify_dock();
                self.start_anim_timer();
                self.request_render();
            }
            FlyoutHit::VolumeSlider => {
                self.apply_volume_from_x(x);
            }
            FlyoutHit::AudioDevice(i) => {
                if let Some(dev) = self.audio_devices.get(i).cloned() {
                    if system_status::set_default_audio_device(&dev.id) {
                        for d in &mut self.audio_devices {
                            d.is_default = d.id == dev.id;
                        }
                        self.status = system_status::query_system_status();
                        self.notify_dock();
                        self.render_frame();
                        self.spawn_audio_devices_refresh();
                    }
                }
            }
            FlyoutHit::SoundSettings => {
                self.hide_immediately();
                system_status::open_uri("ms-settings:sound");
            }
            FlyoutHit::PowerPlan(i) => {
                if let Some(plan) = self.power_plans.get(i).cloned() {
                    if system_status::set_active_power_plan(plan.guid) {
                        for p in &mut self.power_plans {
                            p.active = p.guid == plan.guid;
                        }
                        self.render_frame();
                        self.spawn_power_plans_refresh();
                    }
                }
            }
            FlyoutHit::ActionKeepAwake => {
                self.keep_awake = !self.keep_awake;
                self.push_settings_action(SettingsAction::ToggleKeepAwake);
                self.render_frame();
            }
            FlyoutHit::ActionDoNotDisturb => {
                self.do_not_disturb = !self.do_not_disturb;
                self.push_settings_action(SettingsAction::ToggleDoNotDisturb);
                self.render_frame();
            }
            FlyoutHit::ActionSleep => {
                self.hide_immediately();
                system_status::sleep_pc();
            }
            FlyoutHit::ActionLock => {
                self.hide_immediately();
                system_status::lock_pc();
            }
            FlyoutHit::ActionRestart => {
                let confirmed = self
                    .power_confirm
                    .map(|(k, t)| k == PowerConfirmKind::Restart && t.elapsed().as_millis() < 3500)
                    .unwrap_or(false);
                if confirmed {
                    self.hide_immediately();
                    system_status::restart_pc();
                } else {
                    self.power_confirm = Some((PowerConfirmKind::Restart, Instant::now()));
                    self.render_frame();
                }
            }
            FlyoutHit::ActionShutdown => {
                let confirmed = self
                    .power_confirm
                    .map(|(k, t)| k == PowerConfirmKind::Shutdown && t.elapsed().as_millis() < 3500)
                    .unwrap_or(false);
                if confirmed {
                    self.hide_immediately();
                    system_status::shutdown_pc();
                } else {
                    self.power_confirm = Some((PowerConfirmKind::Shutdown, Instant::now()));
                    self.render_frame();
                }
            }
            FlyoutHit::PowerSettings => {
                self.hide_immediately();
                system_status::open_uri("ms-settings:powersleep");
            }
            FlyoutHit::CalPrev => self.step_calendar_month(-1),
            FlyoutHit::CalNext => self.step_calendar_month(1),
            FlyoutHit::CalToday => {
                self.cal_year = self.status.year;
                self.cal_month = self.status.month;
                self.render_frame();
            }
            FlyoutHit::DateSettings => {
                self.hide_immediately();
                system_status::open_uri("ms-settings:dateandtime");
            }
        }
    }

    fn on_mouse_wheel(&mut self, delta: i16) {
        if delta == 0 {
            return;
        }
        match self.kind {
            FlyoutKind::Volume => {
                let p = self.panel_rect_dip();
                let over_device_list = self.audio_devices.len() > 5
                    && self.mouse_dip.1 >= p.top + 118.0
                    && self.mouse_dip.1 <= p.bottom - 42.0;
                if over_device_list {
                    let max_off = self.audio_devices.len().saturating_sub(5);
                    let next = if delta < 0 {
                        (self.audio_scroll_offset + 1).min(max_off)
                    } else {
                        self.audio_scroll_offset.saturating_sub(1)
                    };
                    if next != self.audio_scroll_offset {
                        self.audio_scroll_offset = next;
                        self.hovered = self.hit_test(self.mouse_dip.0, self.mouse_dip.1);
                        self.request_render();
                    }
                } else {
                    let step = if delta > 0 { 4 } else { -4 };
                    system_status::adjust_master_volume(step);
                    self.status = system_status::query_system_status();
                    self.notify_dock();
                    self.start_anim_timer();
                    self.request_render();
                }
            }
            FlyoutKind::Battery => {
                let max_off = self.power_plans.len().saturating_sub(5);
                if max_off > 0 {
                    let next = if delta < 0 {
                        (self.power_scroll_offset + 1).min(max_off)
                    } else {
                        self.power_scroll_offset.saturating_sub(1)
                    };
                    if next != self.power_scroll_offset {
                        self.power_scroll_offset = next;
                        self.hovered = self.hit_test(self.mouse_dip.0, self.mouse_dip.1);
                        self.request_render();
                    }
                }
            }
            FlyoutKind::Tray => {
                let max_row = self.tray_max_scroll_row();
                if max_row > 0 {
                    let next = if delta < 0 {
                        (self.tray_scroll_row + 1).min(max_row)
                    } else {
                        self.tray_scroll_row.saturating_sub(1)
                    };
                    if next != self.tray_scroll_row {
                        self.tray_scroll_row = next;
                        self.hovered = self.hit_test(self.mouse_dip.0, self.mouse_dip.1);
                        self.request_render();
                    }
                }
            }
            FlyoutKind::Brightness => {
                let delta_pct: i32 = if delta > 0 { 5 } else { -5 };
                let next = (self.brightness.percent as i32 + delta_pct).clamp(5, 100) as u8;
                self.brightness = brightness::optimistic_update(None, next);
                brightness::set_brightness_async(None, next, self.dock_hwnd);
                self.start_anim_timer();
                self.request_render();
            }
            FlyoutKind::Clock => {
                self.step_calendar_month(if delta > 0 { -1 } else { 1 });
            }
            FlyoutKind::Settings => {
                let max_scroll = self.settings_max_scroll();
                if max_scroll > 0.5 {
                    let step = -(delta as f32 / 120.0) * 48.0;
                    let next = (self.settings_scroll_y + step).clamp(0.0, max_scroll);
                    if (next - self.settings_scroll_y).abs() > 0.25 {
                        self.settings_scroll_y = next;
                        self.hovered = self.hit_test(self.mouse_dip.0, self.mouse_dip.1);
                        self.request_render();
                    }
                }
            }
            FlyoutKind::Bluetooth
            | FlyoutKind::Network
            | FlyoutKind::Media => {}
        }
    }

    fn on_key_down(&mut self, vk: VIRTUAL_KEY) {
        if self.kind == FlyoutKind::Settings {
            if let Some(target) = self.recording_hotkey {
                if vk == VK_ESCAPE {
                    self.recording_hotkey = None;
                    self.set_keyboard_focus_mode(false);
                    self.push_settings_action(SettingsAction::SetHotkeyRecording(false));
                    self.render_frame();
                    return;
                }
                let ctrl = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
                let alt = unsafe { (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 };
                let shift = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
                let win = unsafe {
                    ((GetKeyState(VK_LWIN.0 as i32) as u16 & 0x8000) != 0)
                        || ((GetKeyState(VK_RWIN.0 as i32) as u16 & 0x8000) != 0)
                };
                if (vk == VK_BACK || vk == VK_DELETE) && !ctrl && !alt && !shift && !win {
                    let cleared = HotkeySpec::disabled();
                    self.recording_hotkey = None;
                    self.set_keyboard_focus_mode(false);
                    match target {
                        HotkeyTarget::Screenshot => {
                            self.settings_cfg.screenshot_hotkey = cleared;
                            self.screenshot_hotkey_conflict = false;
                            self.push_settings_action(SettingsAction::SetScreenshotHotkey(cleared));
                        }
                        HotkeyTarget::Clipboard => {
                            self.settings_cfg.clipboard_hotkey = cleared;
                            self.clipboard_hotkey_conflict = false;
                            self.push_settings_action(SettingsAction::SetClipboardHotkey(cleared));
                        }
                    }
                    self.push_settings_action(SettingsAction::SetHotkeyRecording(false));
                    self.render_frame();
                    return;
                }
                if let Some(spec) =
                    HotkeySpec::from_recorded_key(vk.0 as u32, ctrl, alt, shift, win)
                {
                    self.recording_hotkey = None;
                    self.set_keyboard_focus_mode(false);
                    match target {
                        HotkeyTarget::Screenshot => {
                            self.settings_cfg.screenshot_hotkey = spec;
                            self.push_settings_action(SettingsAction::SetScreenshotHotkey(spec));
                        }
                        HotkeyTarget::Clipboard => {
                            self.settings_cfg.clipboard_hotkey = spec;
                            self.push_settings_action(SettingsAction::SetClipboardHotkey(spec));
                        }
                    }
                    self.push_settings_action(SettingsAction::SetHotkeyRecording(false));
                    self.render_frame();
                }
                return;
            }
        }
        if self.kind == FlyoutKind::Network && self.wifi_pwd_target.is_some() {
            match vk {
                VK_ESCAPE => {
                    self.wifi_pwd_target = None;
                    self.wifi_pwd_text.clear();
                    self.wifi_pwd_reveal = false;
                    self.set_keyboard_focus_mode(false);
                    self.reposition_if_size_changed();
                    self.render_frame();
                    return;
                }
                VK_RETURN => {
                    self.submit_wifi_password();
                    return;
                }
                VK_BACK => {
                    self.wifi_pwd_text.pop();
                    self.render_frame();
                    return;
                }
                VK_V => {
                    let ctrl = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
                    if ctrl {
                        if let Some(clip) = win32_util::read_clipboard_text_safe(256) {
                            for ch in clip.chars() {
                                if !ch.is_control() && self.wifi_pwd_text.chars().count() < 63 {
                                    self.wifi_pwd_text.push(ch);
                                }
                            }
                            self.render_frame();
                        }
                        return;
                    }
                }
                _ => return,
            }
        }
        if vk == VK_ESCAPE {
            self.start_close();
        }
    }

    fn on_char(&mut self, ch_code: u32) {
        if self.kind != FlyoutKind::Network || self.wifi_pwd_target.is_none() {
            return;
        }
        if let Some(ch) = char::from_u32(ch_code) {
            if !ch.is_control() && self.wifi_pwd_text.chars().count() < 63 {
                self.wifi_pwd_text.push(ch);
                self.render_frame();
            }
        }
    }

    fn tray_cell_screen_rect(&self, idx: usize) -> RECT {
        let p = self.panel_rect_dip();
        let start_idx = self.tray_scroll_row.min(self.tray_max_scroll_row()) * self.tray_cols();
        let vis_slot = idx.saturating_sub(start_idx);
        let c = self.tray_cell_rect(p, vis_slot);
        let s = self.dpi / 96.0;
        RECT {
            left: self.win_left_px + (c.left * s).round() as i32,
            top: self.win_top_px + (c.top * s).round() as i32,
            right: self.win_left_px + (c.right * s).round() as i32,
            bottom: self.win_top_px + (c.bottom * s).round() as i32,
        }
    }

    fn toggle_tray_pin_at(&mut self, idx: usize) {
        let Some(pin_key) = self.tray_icons.get(idx).map(|it| it.pin_key.clone()) else {
            return;
        };
        if let Some(pos) = self.tray_pinned_keys.iter().position(|k| k == &pin_key) {
            self.tray_pinned_keys.remove(pos);
        } else if self.tray_pinned_keys.len() >= crate::dock_config::MAX_PINNED_TRAY_ICONS {
            self.tray_notice = Some((
                "最多置顶 6 个，取消一个后可替换".to_string(),
                Instant::now(),
            ));
            self.render_frame();
            return;
        } else {
            self.tray_pinned_keys.push(pin_key.clone());
        }
        self.push_tray_action(TrayFlyoutAction::TogglePin { pin_key });
        self.render_frame();
    }

    fn on_rbutton_down(&mut self, x: f32, y: f32) {
        self.mouse_dip = (x, y);
        if self.kind != FlyoutKind::Tray {
            return;
        }
        let idx = match self.hit_test(x, y) {
            Some(FlyoutHit::TrayIcon(i)) | Some(FlyoutHit::TrayPinBtn(i)) => i,
            _ => return,
        };
        if let Some(item) = self.tray_icons.get(idx).cloned() {
            let anchor = self.tray_cell_screen_rect(idx);
            self.record_tray_interaction(item.target_hwnd);
            self.push_tray_action(TrayFlyoutAction::MouseEvent {
                id: item.id,
                ev: TrayMouseEvent::RightDown,
                anchor,
            });
        }
    }

    fn on_rbutton_up(&mut self, x: f32, y: f32) {
        self.mouse_dip = (x, y);
        if self.kind != FlyoutKind::Tray {
            return;
        }
        let idx = match self.hit_test(x, y) {
            Some(FlyoutHit::TrayIcon(i)) | Some(FlyoutHit::TrayPinBtn(i)) => i,
            _ => return,
        };
        if let Some(item) = self.tray_icons.get(idx).cloned() {
            let anchor = self.tray_cell_screen_rect(idx);
            self.record_tray_interaction(item.target_hwnd);
            self.push_tray_action(TrayFlyoutAction::MouseEvent {
                id: item.id,
                ev: TrayMouseEvent::RightUp,
                anchor,
            });
        }
    }

    /// Universal 20ms outside-click dismissal watcher:
    /// - Catches even ultra-fast 30ms clicks (`0x8000` live press OR `0x0001` press-since-last-tick)
    /// - Keeps the Tray Flyout open when left/right-clicking icons INSIDE the Tray Flyout, OR when
    ///   clicking an active context menu (`#32768`) / small tray popup of the just-clicked tray app
    /// - Immediately dismisses on the very first click ANYWHERE ELSE (Desktop, other apps, TopBar, etc.),
    ///   even when an Admin window or prior tray menu prevented a second `WM_ACTIVATE(WA_INACTIVE)`!
    fn tick_outside_click_watch(&mut self) {
        if self.vis == FlyoutVis::Hidden {
            unsafe {
                let _ = KillTimer(self.hwnd, FLYOUT_MENU_WATCH_TIMER);
            }
            return;
        }
        unsafe {
            // Dismiss cleanly on Esc even when flyout is non-activating (unless typing Wi-Fi password or recording hotkey)
            if self.wifi_pwd_target.is_none()
                && self.recording_hotkey.is_none()
                && self.click_watch_armed
            {
                let esc = GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16;
                if (esc & 0x0001) != 0 {
                    self.start_close();
                    return;
                }
            }
            let l_state = GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16;
            let r_state = GetAsyncKeyState(VK_RBUTTON.0 as i32) as u16;
            let down_now = (l_state & 0x8000) != 0 || (r_state & 0x8000) != 0;
            let tapped = (l_state & 0x0001) != 0 || (r_state & 0x0001) != 0;

            if !self.click_watch_armed {
                if !down_now && self.opened_at.elapsed() >= Duration::from_millis(80) {
                    self.click_watch_armed = true;
                    self.prev_mouse_down = false;
                }
                return;
            }

            let new_click = (down_now && !self.prev_mouse_down) || (!down_now && tapped);
            self.prev_mouse_down = down_now;
            if !new_click
                || self.dragging_volume
                || self.dragging_brightness.is_some()
                || self.dragging_icon_size
            {
                return;
            }

            let mut pt = POINT::default();
            if GetCursorPos(&mut pt).is_err() {
                return;
            }
            let s = self.dpi / 96.0;
            let left = self.win_left_px + (PAD_SHADOW_DIP * s) as i32;
            let top = self.win_top_px + (PAD_SHADOW_DIP * s) as i32;
            let right = left + (self.panel_w_dip * s) as i32;
            let bottom = top + (self.panel_h_dip * s) as i32;
            let inside_flyout = pt.x >= left && pt.x <= right && pt.y >= top && pt.y <= bottom;
            if inside_flyout {
                return;
            }

            // Clicking outside our flyout: for Tray, allow clicks landing directly inside an active
            // tray context menu (`#32768`) or small tray popup owned by the app we just interacted with;
            // ANY click anywhere else immediately closes the Tray Flyout!
            if self.kind == FlyoutKind::Tray {
                let recent_tray_interact = self
                    .tray_rclick_at
                    .map(|t| t.elapsed() < Duration::from_secs(12))
                    .unwrap_or(false);
                if recent_tray_interact {
                    let clicked = WindowFromPoint(pt);
                    if !clicked.is_invalid() && clicked != self.hwnd {
                        let root = GetAncestor(clicked, GA_ROOT);
                        let target = if !root.is_invalid() { root } else { clicked };
                        let mut cls_buf = [0u16; 64];
                        let cls_len = GetClassNameW(target, &mut cls_buf) as usize;
                        let cls = String::from_utf16_lossy(&cls_buf[..cls_len]);
                        if cls == "#32768" {
                            return;
                        }
                        if let Some(tpid) = self.tray_target_pid {
                            let mut cpid = 0u32;
                            GetWindowThreadProcessId(target, Some(&mut cpid));
                            if cpid == tpid {
                                let mut rc = RECT::default();
                                if GetWindowRect(target, &mut rc).is_ok() {
                                    let w = rc.right - rc.left;
                                    let h = rc.bottom - rc.top;
                                    let max_w = (520.0 * s) as i32;
                                    let max_h = (580.0 * s) as i32;
                                    if w > 0 && h > 0 && w <= max_w && h <= max_h {
                                        return;
                                    }
                                }
                            }
                        }
                    }
                }
            }

            self.start_close();
        }
    }

    fn on_mbutton_up(&mut self, x: f32, y: f32) {
        self.mouse_dip = (x, y);
        if self.kind != FlyoutKind::Tray {
            return;
        }
        if let Some(FlyoutHit::TrayIcon(i)) | Some(FlyoutHit::TrayPinBtn(i)) = self.hit_test(x, y) {
            self.toggle_tray_pin_at(i);
        }
    }

    fn dip_from_lparam(&self, lparam: LPARAM) -> (f32, f32) {
        let px = (lparam.0 & 0xFFFF) as i16 as f32;
        let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
        let scale = 96.0 / self.dpi;
        (px * scale, py * scale)
    }
    fn tick_periodic(&mut self) {
        if self.vis != FlyoutVis::Open {
            return;
        }
        match self.kind {
            FlyoutKind::Clock => {
                let next = system_status::query_system_status();
                let changed = next.time_sec_str != self.status.time_sec_str
                    || next.date_full_str != self.status.date_full_str;
                self.status = next;
                if changed {
                    self.render_frame();
                }
            }
            FlyoutKind::Battery => {
                let next = system_status::query_system_status();
                let mut changed = next.battery_percent != self.status.battery_percent
                    || next.charging != self.status.charging
                    || next.plugged_in != self.status.plugged_in
                    || next.remaining_secs != self.status.remaining_secs
                    || next.battery_saver != self.status.battery_saver;
                self.status = next;
                if let Some((_, t)) = self.power_confirm {
                    if t.elapsed().as_millis() >= 3500 {
                        self.power_confirm = None;
                        changed = true;
                    }
                }
                self.spawn_power_plans_refresh();
                if changed {
                    self.render_frame();
                }
            }
            FlyoutKind::Volume => {
                let next = system_status::query_system_status();
                let changed = next.volume_percent != self.status.volume_percent
                    || next.muted != self.status.muted;
                self.status = next;
                if changed {
                    self.start_anim_timer();
                    self.request_render();
                }
            }
            FlyoutKind::Media => {
                media_control::request_async_refresh(self.dock_hwnd);
            }
            FlyoutKind::Tray => {
                if let Some((_, since)) = self.tray_notice {
                    if since.elapsed().as_secs() >= 6 {
                        self.tray_notice = None;
                        self.render_frame();
                    }
                }
            }
            FlyoutKind::Bluetooth
            | FlyoutKind::Network
            | FlyoutKind::Brightness
            | FlyoutKind::Settings => {}
        }
    }
}

unsafe extern "system" fn flyout_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(rc) = clone_wnd_rc::<StatusFlyoutInner>(hwnd) {
        match msg {
            WM_PAINT => {
                let _ = windows::Win32::Graphics::Gdi::ValidateRect(hwnd, None);
                if let Ok(mut f) = rc.try_borrow_mut() {
                    f.render_frame();
                }
                return LRESULT(0);
            }
            WM_VSYNC_TICK => {
                if let Ok(mut f) = rc.try_borrow_mut() {
                    if let Some(ref sub) = f.vsync {
                        sub.ack_msg(wparam);
                    }
                    f.tick_animation();
                }
                return LRESULT(0);
            }
            WM_FLYOUT_ASYNC_DATA => {
                if let Ok(mut f) = rc.try_borrow_mut() {
                    f.consume_async_data();
                }
                return LRESULT(0);
            }
            WM_TIMER => {
                if let Ok(mut f) = rc.try_borrow_mut() {
                    if wparam.0 == FLYOUT_TICK_TIMER {
                        f.tick_periodic();
                    } else if wparam.0 == FLYOUT_MENU_WATCH_TIMER {
                        f.tick_outside_click_watch();
                    }
                }
                return LRESULT(0);
            }
            WM_CAPTURECHANGED => {
                if let Ok(mut f) = rc.try_borrow_mut() {
                    f.dragging_volume = false;
                    f.dragging_brightness = None;
                    f.dragging_icon_size = false;
                }
                return LRESULT(0);
            }
            WM_MOUSEACTIVATE => {
                let no_activate = rc
                    .try_borrow()
                    .map(|f| f.wifi_pwd_target.is_none() && f.recording_hotkey.is_none())
                    .unwrap_or(true);
                if no_activate {
                    return LRESULT(MA_NOACTIVATE as isize);
                }
            }
            WM_ACTIVATE => {
                let state = (wparam.0 & 0xFFFF) as u32;
                if state == WA_INACTIVE {
                    if let Ok(mut f) = rc.try_borrow_mut() {
                        // Only keep Tray open across WA_INACTIVE if user ACTUALLY just left/right-clicked
                        // an icon inside the Tray (or a native context menu is actively open right now);
                        // otherwise clicking any other window immediately dismisses the Tray!
                        let keep_for_tray_menu = f.kind == FlyoutKind::Tray
                            && (f
                                .tray_rclick_at
                                .map(|t| t.elapsed().as_millis() < 650)
                                .unwrap_or(false)
                                || system_status::is_context_menu_open());
                        if !keep_for_tray_menu {
                            f.start_close();
                        }
                    }
                } else if state == WA_ACTIVE || state == WA_CLICKACTIVE {
                    // Keep the 20ms outside-click watcher running cleanly while open
                }
                return LRESULT(0);
            }
            WM_KEYDOWN => {
                if let Ok(mut f) = rc.try_borrow_mut() {
                    f.on_key_down(VIRTUAL_KEY(wparam.0 as u16));
                }
                return LRESULT(0);
            }
            WM_KEYUP => {
                // On Windows, PrintScreen (VK_SNAPSHOT) only delivers WM_KEYUP, never WM_KEYDOWN!
                if VIRTUAL_KEY(wparam.0 as u16) == windows::Win32::UI::Input::KeyboardAndMouse::VK_SNAPSHOT {
                    let is_rec = rc
                        .try_borrow()
                        .map(|f| f.recording_hotkey.is_some())
                        .unwrap_or(false);
                    if is_rec {
                        if let Ok(mut f) = rc.try_borrow_mut() {
                            f.on_key_down(windows::Win32::UI::Input::KeyboardAndMouse::VK_SNAPSHOT);
                        }
                        return LRESULT(0);
                    }
                }
            }
            WM_SYSKEYDOWN => {
                let is_rec = rc
                    .try_borrow()
                    .map(|f| f.recording_hotkey.is_some())
                    .unwrap_or(false);
                if is_rec {
                    if let Ok(mut f) = rc.try_borrow_mut() {
                        f.on_key_down(VIRTUAL_KEY(wparam.0 as u16));
                    }
                    return LRESULT(0);
                }
            }
            WM_CHAR => {
                if let Ok(mut f) = rc.try_borrow_mut() {
                    f.on_char(wparam.0 as u32);
                }
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                if let Ok(mut f) = rc.try_borrow_mut() {
                    let (x, y) = f.dip_from_lparam(lparam);
                    f.on_mouse_move(x, y);
                }
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                if let Ok(mut f) = rc.try_borrow_mut() {
                    let (x, y) = f.dip_from_lparam(lparam);
                    f.on_lbutton_down(x, y);
                }
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                if let Ok(mut f) = rc.try_borrow_mut() {
                    let (x, y) = f.dip_from_lparam(lparam);
                    f.on_lbutton_up(x, y);
                }
                return LRESULT(0);
            }
            WM_RBUTTONDOWN => {
                if let Ok(mut f) = rc.try_borrow_mut() {
                    let (x, y) = f.dip_from_lparam(lparam);
                    f.on_rbutton_down(x, y);
                }
                return LRESULT(0);
            }
            WM_RBUTTONUP => {
                if let Ok(mut f) = rc.try_borrow_mut() {
                    let (x, y) = f.dip_from_lparam(lparam);
                    f.on_rbutton_up(x, y);
                }
                return LRESULT(0);
            }
            WM_MBUTTONUP => {
                if let Ok(mut f) = rc.try_borrow_mut() {
                    let (x, y) = f.dip_from_lparam(lparam);
                    f.on_mbutton_up(x, y);
                }
                return LRESULT(0);
            }
            WM_MOUSEWHEEL => {
                if let Ok(mut f) = rc.try_borrow_mut() {
                    let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
                    f.on_mouse_wheel(delta);
                }
                return LRESULT(0);
            }
            WM_SETCURSOR => {
                let hand = rc
                    .try_borrow()
                    .map(|f| {
                        f.hovered.is_some()
                            || f.dragging_volume
                            || f.dragging_brightness.is_some()
                            || f.dragging_icon_size
                    })
                    .unwrap_or(false);
                let cid = if hand { IDC_HAND } else { IDC_ARROW };
                if let Ok(h) = LoadCursorW(None, cid) {
                    SetCursor(h);
                }
                return LRESULT(1);
            }
            WM_DWMCOMPOSITIONCHANGED => {
                if let Ok(f) = rc.try_borrow() {
                    apply_dwm_realtime_glass(hwnd, f.pal());
                }
                return LRESULT(0);
            }
            WM_CLOSE => {
                if let Ok(mut f) = rc.try_borrow_mut() {
                    f.start_close();
                }
                return LRESULT(0);
            }
            WM_DESTROY => {
                return LRESULT(0);
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Enables genuine OS-level Windows 11 DWM real-time Acrylic transparent blur (zero screenshots,
/// full native monitor refresh rate, remains translucent even when unfocused during tray menus!)
/// with native Win11 rounded corners (`DWMWCP_ROUND`) and floating drop shadow.
fn apply_dwm_realtime_glass(hwnd: HWND, pal: PanelPalette) {
    unsafe {
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);

        let dark: i32 = pal.dwm_dark_attr;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        let corner = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const _,
            std::mem::size_of_val(&corner) as u32,
        );
        let border_none: u32 = 0xFFFF_FFFE;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border_none as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );

        win32_util::set_window_accent_policy(hwnd, 4, 2, pal.dwm_acrylic_tint);
    }
}

fn format_mm_ss(secs: f64) -> String {
    let total = secs.max(0.0).floor() as u64;
    let m = total / 60;
    let s = total % 60;
    format!("{}:{:02}", m, s)
}

const SETTINGS_DOCK_TOGGLES: &[(SettingsToggleId, &str)] = &[
    (SettingsToggleId::DockAutoHide, "自动隐藏底部软件坞"),
    (SettingsToggleId::DockAlwaysOnDesktop, "回到桌面时常驻底部软件坞"),
    (SettingsToggleId::HideNativeTaskbar, "屏蔽 Windows 原生任务栏"),
    (SettingsToggleId::ShowDockFinder, "垃圾桶左侧固定显示访达"),
    (SettingsToggleId::ShowDockTrash, "软件坞右侧显示废纸篓"),
];

const SETTINGS_TOPBAR_TOGGLES: &[(SettingsToggleId, &str)] = &[
    (SettingsToggleId::TopBarEnabled, "启用顶部 macOS 状态横条"),
    (SettingsToggleId::TopBarAutoHideFullscreen, "全屏视频 / F11 触顶滑出顶栏"),
    (SettingsToggleId::TopBarPerfMonitor, "顶栏显示 CPU / 内存 / GPU 占用"),
];

const SETTINGS_MULTIMON_TOGGLES: &[(SettingsToggleId, &str)] = &[
    (SettingsToggleId::MultiMonitorTopBar, "多屏同步显示顶部状态横条"),
    (SettingsToggleId::DockFollowCursorMonitor, "多屏时软件坞跟随光标屏幕"),
];

const SETTINGS_SHORTCUT_TOGGLES: &[(SettingsToggleId, &str)] = &[
    (SettingsToggleId::WinKeyLaunchpad, "Win 键呼出启动台（屏蔽开始菜单）"),
    (SettingsToggleId::SpotlightHotkey, "Alt + Space 呼出 Spotlight 搜索"),
    (SettingsToggleId::ClipboardEnabled, "记录剪贴板历史（自动过滤密码）"),
];

fn settings_tab_content_height_dip(tab: SettingsTab, game_blacklist_len: usize) -> f32 {
    match tab {
        SettingsTab::AppearanceDock => 454.0,
        SettingsTab::TopBarScreen => 418.0,
        SettingsTab::Shortcuts => 384.0,
        SettingsTab::System => {
            let count = game_blacklist_len;
            let game_h = if count == 0 {
                54.0
            } else {
                28.0 + count.div_ceil(2) as f32 * 26.0 + 6.0
            };
            318.0 + game_h + 14.0
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_tabs_cover_all_toggles_and_fit_compact_panel_without_scrolling() {
        // Every single one of the 15 SettingsToggleId options must appear exactly once across the 4 tabs
        let mut all_ids = Vec::new();
        all_ids.extend(SETTINGS_DOCK_TOGGLES.iter().map(|&(id, _)| id));
        all_ids.extend(SETTINGS_TOPBAR_TOGGLES.iter().map(|&(id, _)| id));
        all_ids.extend(SETTINGS_MULTIMON_TOGGLES.iter().map(|&(id, _)| id));
        all_ids.extend(SETTINGS_SHORTCUT_TOGGLES.iter().map(|&(id, _)| id));
        all_ids.push(SettingsToggleId::AutoUpdate);
        all_ids.push(SettingsToggleId::BatterySaverFps);

        assert_eq!(all_ids.len(), 15, "all 15 toggle preferences must be mapped");
        for (i, &id) in all_ids.iter().enumerate() {
            assert!(
                !all_ids[i + 1..].contains(&id),
                "duplicate toggle {:?} across settings tabs",
                id
            );
        }

        // All 4 tabs (even with 6 fullscreen game blacklist chips) fit inside the compact fixed panel height!
        for tab in SettingsTab::ALL {
            let h_empty = settings_tab_content_height_dip(tab, 0);
            let h_full = settings_tab_content_height_dip(tab, 6);
            assert!(
                h_empty <= SETTINGS_PANEL_H_DIP && h_full <= SETTINGS_PANEL_H_DIP,
                "tab {:?} height ({} / {}) should fit within compact {} DIP panel",
                tab,
                h_empty,
                h_full,
                SETTINGS_PANEL_H_DIP
            );
        }
    }

    #[test]
    fn qa14_tray_flyout_scrolls_to_access_beyond_25_icons() {
        let gpu = SharedGpuContext::new().expect("SharedGpuContext");
        let flyout = StatusFlyout::create(&gpu, HWND::default(), 96.0, SystemStatus::default())
            .expect("StatusFlyout::create");
        let mut inner = flyout.inner.borrow_mut();
        inner.kind = FlyoutKind::Tray;
        inner.tray_icons = (0..36)
            .map(|i| TrayIconItem {
                id: crate::tray_proxy::TrayIconId {
                    hwnd_raw: 0x400 + i as isize,
                    uid: i,
                },
                pin_key: format!("tray_{i}"),
                target_hwnd: HWND::default(),
                uid: i,
                callback_msg: 0x0401,
                version: 4,
                guid: None,
                tooltip: format!("Tray {i}"),
                proc_name: format!("tray{i}.exe"),
                exe_path: None,
                hidden: false,
                pixels: None,
                last_valid_pixels: None,
                blink_dimmed: false,
                icon_version: 1,
                order_seq: i as u64,
            })
            .collect();
        let (pw, ph) = inner.compute_panel_size_dip();
        inner.panel_w_dip = pw;
        inner.panel_h_dip = ph;
        let _ = inner.renderer.resize((pw + 32.0) as u32, (ph + 32.0) as u32, 96.0);

        let mut reached = std::collections::HashSet::new();
        for _step in 0..8 {
            let p = inner.panel_rect_dip();
            let cols = inner.tray_cols();
            for vis in 0..(cols * 5) {
                let c = inner.tray_cell_rect(p, vis);
                if let Some(FlyoutHit::TrayIcon(idx)) =
                    inner.hit_test((c.left + c.right) * 0.5, (c.top + c.bottom) * 0.5)
                {
                    reached.insert(idx);
                }
            }
            inner.on_mouse_wheel(-120);
        }
        assert_eq!(
            reached.len(),
            36,
            "scrolling tray flyout must reach all 36 icons, only reached {}",
            reached.len()
        );
    }

    #[test]
    fn qa16_volume_and_battery_flyouts_scroll_to_reach_all_items_and_active_item() {
        let gpu = SharedGpuContext::new().expect("SharedGpuContext");
        let flyout = StatusFlyout::create(&gpu, HWND::default(), 96.0, SystemStatus::default())
            .expect("StatusFlyout::create");
        let mut inner = flyout.inner.borrow_mut();

        // 1. Volume: 10 audio devices with #9 as default
        inner.kind = FlyoutKind::Volume;
        *inner.pending_audio_devices.lock().unwrap() = Some(
            (0..10)
                .map(|i| AudioDeviceInfo {
                    id: format!("dev_{i}"),
                    name: format!("Speaker {i}"),
                    is_default: i == 9,
                })
                .collect(),
        );
        inner.consume_async_data();
        let (pw, ph) = inner.compute_panel_size_dip();
        inner.panel_w_dip = pw;
        inner.panel_h_dip = ph;
        let _ = inner.renderer.resize((pw + 32.0) as u32, (ph + 32.0) as u32, 96.0);
        let p = inner.panel_rect_dip();
        // Default device (#9) must be directly reachable right after data arrives!
        let mut reached_vol = std::collections::HashSet::new();
        let list_mid_x = (p.left + p.right) * 0.5;
        let list_mid_y = p.top + 128.0 + 36.0;
        inner.mouse_dip = (list_mid_x, list_mid_y);
        let mut saw_default_immediately = false;
        for row in 0..5 {
            let y = p.top + 128.0 + row as f32 * 36.0 + 18.0;
            if let Some(FlyoutHit::AudioDevice(idx)) = inner.hit_test(list_mid_x, y) {
                if idx == 9 {
                    saw_default_immediately = true;
                }
                reached_vol.insert(idx);
            }
        }
        assert!(saw_default_immediately, "default audio device #9 should be visible on open");
        for _ in 0..10 {
            inner.on_mouse_wheel(120);
            for row in 0..5 {
                let y = p.top + 128.0 + row as f32 * 36.0 + 18.0;
                if let Some(FlyoutHit::AudioDevice(idx)) = inner.hit_test(list_mid_x, y) {
                    reached_vol.insert(idx);
                }
            }
        }
        assert_eq!(reached_vol.len(), 10, "all 10 audio devices must be reachable via scroll");

        // 2. Battery: 10 power plans with #9 active
        inner.kind = FlyoutKind::Battery;
        *inner.pending_power_plans.lock().unwrap() = Some(
            (0..10)
                .map(|i| PowerPlanInfo {
                    guid: windows::core::GUID::from_u128(i as u128 + 1),
                    name: format!("Plan {i}"),
                    active: i == 9,
                })
                .collect(),
        );
        inner.consume_async_data();
        let (pw, ph) = inner.compute_panel_size_dip();
        inner.panel_w_dip = pw;
        inner.panel_h_dip = ph;
        let _ = inner.renderer.resize((pw + 32.0) as u32, (ph + 32.0) as u32, 96.0);
        let p = inner.panel_rect_dip();
        let mut reached_bat = std::collections::HashSet::new();
        let mut saw_active_immediately = false;
        for row in 0..5 {
            let y = p.top + 126.0 + row as f32 * 36.0 + 18.0;
            if let Some(FlyoutHit::PowerPlan(idx)) = inner.hit_test((p.left + p.right) * 0.5, y) {
                if idx == 9 {
                    saw_active_immediately = true;
                }
                reached_bat.insert(idx);
            }
        }
        assert!(saw_active_immediately, "active power plan #9 should be visible on open");
        for _ in 0..10 {
            inner.on_mouse_wheel(120);
            for row in 0..5 {
                let y = p.top + 126.0 + row as f32 * 36.0 + 18.0;
                if let Some(FlyoutHit::PowerPlan(idx)) = inner.hit_test((p.left + p.right) * 0.5, y) {
                    reached_bat.insert(idx);
                }
            }
        }
        assert_eq!(reached_bat.len(), 10, "all 10 power plans must be reachable via scroll");
    }

    #[test]
    fn qa17_game_blacklist_beyond_6_items_all_reachable_and_removable() {
        let h6 = settings_tab_content_height_dip(SettingsTab::System, 6);
        let h10 = settings_tab_content_height_dip(SettingsTab::System, 10);
        assert!(
            h10 > h6,
            "content height for 10 game blacklist entries ({h10}) MUST exceed 6 entries ({h6})"
        );

        let gpu = SharedGpuContext::new().expect("SharedGpuContext");
        let flyout = StatusFlyout::create(&gpu, HWND::default(), 96.0, SystemStatus::default())
            .expect("StatusFlyout::create");
        let mut inner = flyout.inner.borrow_mut();
        inner.kind = FlyoutKind::Settings;
        inner.settings_tab = SettingsTab::System;
        inner.settings_cfg.game_fullscreen_blacklist =
            (0..10).map(|i| format!("game_{i}.exe")).collect();
        let (pw, ph) = inner.compute_panel_size_dip();
        inner.panel_w_dip = pw;
        inner.panel_h_dip = ph;
        assert!(inner.settings_max_scroll() > 0.0, "10 game chips must enable scrolling");
        let p = inner.panel_rect_dip();
        let chips = inner.settings_game_chip_rects(p);
        assert_eq!(
            chips.len(),
            10,
            "all 10 game blacklist entries must have removable chip rects (not capped at 6)"
        );
    }
}
