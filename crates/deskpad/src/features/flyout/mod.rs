mod input;
mod panels;
mod settings;
#[cfg(test)]
mod tests;

use settings::*;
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

use crate::core::anim::{self, Spring1D, VsyncSubscription, WM_VSYNC_TICK};
use crate::platform::brightness::{self, BrightnessSnapshot};
use crate::platform::connectivity::{self, ConnectivitySnapshot, WifiNetworkInfo};
use crate::features::dock::config::{DockConfig, DockThemeMode, HotkeySpec, ThemeMode};
use crate::graphics::liquid_glass::{LiquidGlassRenderer, SharedGpuContext};
use crate::platform::media_control::{self, MediaCommand, MediaSnapshot};
use crate::graphics::renderer::{point_in_rect, rect, rgba};
use crate::platform::system_status::{self, AudioDeviceInfo, PowerPlanInfo, SystemStatus};
use crate::core::theme::PanelPalette;
use crate::platform::tray_proxy::{TrayIconId, TrayIconItem, TrayMouseEvent};
use crate::features::updater::{UpdatePhase, UpdateSnapshot};
use crate::core::win32_util::{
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
const SETTINGS_PANEL_H_DIP: f32 = 492.0;
const SETTINGS_HEADER_H_DIP: f32 = 84.0;

#[derive(Debug, Clone)]
pub enum SettingsAction {
    SetThemeMode(ThemeMode),
    SetDockThemeMode(DockThemeMode),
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
    SettingsDockTheme(DockThemeMode),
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
            f.logs_total_bytes = crate::core::logger::total_logs_bytes();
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
                self.logs_total_bytes = crate::core::logger::total_logs_bytes();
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
