use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_DONOTROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::ValidateRect;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::WM_MOUSELEAVE;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent,
};
use windows::Win32::UI::Shell::{
    ABE_TOP, ABM_NEW, ABM_QUERYPOS, ABM_REMOVE, ABM_SETPOS, ABN_FULLSCREENAPP, ABN_POSCHANGED,
    APPBARDATA, SHAppBarMessage,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, HWND_TOPMOST, IDC_ARROW,
    IDC_HAND, KillTimer, LoadCursorW, MA_NOACTIVATE, PostMessageW, RegisterClassW, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE, SetCursor, SetTimer,
    SetWindowPos, ShowWindow, WM_APP, WM_CLOSE, WM_DESTROY, WM_DWMCOMPOSITIONCHANGED,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_PAINT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SETCURSOR, WM_TIMER, WNDCLASSW, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::anim::{Spring1D, VsyncSubscription, WM_VSYNC_TICK};
use crate::connectivity::ConnectivitySummary;
use crate::liquid_glass::{LiquidGlassRenderer, SharedGpuContext};
use crate::media_control::MediaSnapshot;
use crate::perf_monitor::PerfSnapshot;
use crate::renderer::{point_in_rect, rect, rgba};
use crate::status_flyout::FlyoutKind;
use crate::system_status::SystemStatus;
use crate::theme::lerp_rgba;
use crate::tray_proxy::{TrayIconId, TrayIconItem, TrayMouseEvent};
use crate::updater::{UpdatePhase, UpdateSnapshot};

const TOP_BAR_CLASS: PCWSTR = w!("DeskPad_TopMenuBar_v4");
const WM_APPBAR_CALLBACK: u32 = WM_APP + 40;
/// Posted to `dock_hwnd` whenever the user interacts with the Top Menu Bar.
pub const WM_TOPBAR_ACTION: u32 = WM_APP + 41;
const TOP_ANIM_TIMER: usize = 301;

/// Authentic macOS Menu Bar height in DIPs (30 DIP = 45px @ 150% DPI).
pub const TOP_BAR_HEIGHT_DIP: f32 = 30.0;

#[repr(C)]
struct AccentPolicy {
    accent_state: u32,
    accent_flags: u32,
    gradient_color: u32,
    animation_id: u32,
}

#[repr(C)]
struct WindowCompositionAttribData {
    attrib: u32,
    pv_data: *mut std::ffi::c_void,
    cb_data: usize,
}

#[link(name = "user32")]
extern "system" {
    fn SetWindowCompositionAttribute(hwnd: HWND, data: *mut WindowCompositionAttribData) -> i32;
}

#[derive(Debug, Clone)]
pub enum TopBarAction {
    OpenWindowsSettings,
    OpenFlyout {
        kind: FlyoutKind,
        anchor_screen_cx: i32,
        bar_bottom_screen_y: i32,
        mon_rect: RECT,
        dpi: f32,
    },
    PinnedTrayMouse {
        id: TrayIconId,
        ev: TrayMouseEvent,
        anchor: RECT,
    },
    UnpinTray {
        pin_key: String,
    },
    VolumeWheel {
        delta: i16,
    },
    BrightnessWheel {
        delta: i16,
    },
    MediaTogglePlayPause,
    ToggleMute,
    ToggleKeepAwake,
    ToggleDoNotDisturb,
    ShowDesktop,
    OpenTaskManager,
    OpenUpdatePanel {
        anchor_screen_cx: i32,
        bar_bottom_screen_y: i32,
        mon_rect: RECT,
        dpi: f32,
    },
    DismissUpdateBadge {
        version: String,
    },
    OpenContextMenu {
        active_app_label: String,
        active_exe_lower: Option<String>,
        mon_rect: RECT,
        dpi: f32,
    },
    AppBarFullscreenPing,
    DisplayChanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TopHit {
    Logo,
    PerfMonitor,
    Media,
    Update,
    TrayToggle,
    PinnedTray(usize),
    KeepAwake,
    DoNotDisturb,
    Bluetooth,
    Network,
    Brightness,
    Volume,
    Battery,
    Clock,
    ShowDesktop,
}

#[derive(Debug, Clone)]
struct TopBarLayout {
    logo: D2D_RECT_F,
    app_name: D2D_RECT_F,
    perf_btn: Option<D2D_RECT_F>,
    media_pill: Option<D2D_RECT_F>,
    update_btn: Option<D2D_RECT_F>,
    tray_btn: D2D_RECT_F,
    pinned_trays: Vec<D2D_RECT_F>,
    awake_btn: Option<D2D_RECT_F>,
    dnd_btn: Option<D2D_RECT_F>,
    bt_btn: D2D_RECT_F,
    net_btn: D2D_RECT_F,
    bright_btn: Option<D2D_RECT_F>,
    vol_btn: D2D_RECT_F,
    bat_btn: D2D_RECT_F,
    clock_btn: D2D_RECT_F,
    desktop_btn: D2D_RECT_F,
}

impl TopBarLayout {
    fn rect_for(&self, hit: TopHit) -> Option<D2D_RECT_F> {
        match hit {
            TopHit::Logo => Some(self.logo),
            TopHit::PerfMonitor => self.perf_btn,
            TopHit::Media => self.media_pill,
            TopHit::Update => self.update_btn,
            TopHit::TrayToggle => Some(self.tray_btn),
            TopHit::PinnedTray(i) => self.pinned_trays.get(i).copied(),
            TopHit::KeepAwake => self.awake_btn,
            TopHit::DoNotDisturb => self.dnd_btn,
            TopHit::Bluetooth => Some(self.bt_btn),
            TopHit::Network => Some(self.net_btn),
            TopHit::Brightness => self.bright_btn,
            TopHit::Volume => Some(self.vol_btn),
            TopHit::Battery => Some(self.bat_btn),
            TopHit::Clock => Some(self.clock_btn),
            TopHit::ShowDesktop => Some(self.desktop_btn),
        }
    }
}

/// macOS-style real-time transparent Top Menu Bar:
/// - Genuine Windows 11 DWM real-time Acrylic transparent blur (zero screenshots, native refresh rate)
/// - Crisp vector Windows 11 4-pane logo on top-left (left-click -> Windows Settings, right-click -> DeskPad menu)
/// - Native Bluetooth & Wi-Fi/Ethernet status indicators + Acrylic flyouts on top-right
/// - Official `SHAppBarMessage(ABM_NEW / ABE_TOP)` work-area reservation so normal/maximized windows NEVER overlap
/// - Stays strictly pinned ABOVE all non-game fullscreen apps (F11 browser / video players!)
/// - Cleanly hides during 3D/borderless games (`GameFullscreen`) and when fullscreen Launchpad is open.
pub struct TopMenuBar {
    pub hwnd: HWND,
    inner: std::rc::Rc<std::cell::RefCell<TopMenuBarInner>>,
}

struct TopMenuBarInner {
    hwnd: HWND,
    dock_hwnd: HWND,
    renderer: LiquidGlassRenderer,

    mon_rect: RECT,
    dpi: f32,
    bar_height_px: i32,
    has_upper_monitor: bool,

    enabled: bool,
    auto_hide_in_fullscreen: bool,
    show_perf_monitor: bool,
    register_appbar: bool,
    appbar_registered: bool,
    visible: bool,
    hidden_for_game: bool,
    in_borderless_fullscreen: bool,
    fs_revealed: bool,
    fs_arm_since: Option<Instant>,
    fs_leave_since: Option<Instant>,
    fs_keep_open_ui: bool,
    slide: Spring1D,
    last_window_y: i32,
    suppressed_for_launchpad: bool,
    dirty_while_suppressed: bool,

    active_app_label: String,
    active_exe_lower: Option<String>,
    status: SystemStatus,
    conn: ConnectivitySummary,
    brightness_available: bool,
    brightness_percent: u8,
    keep_awake: bool,
    do_not_disturb: bool,
    media: MediaSnapshot,
    perf: PerfSnapshot,
    update_snap: UpdateSnapshot,
    dismissed_update_version: Option<String>,
    light_theme: bool,
    light_t: Spring1D,
    tray_count: usize,
    tray_has_hidden_alert: bool,
    alerted_tray_keys: HashSet<String>,
    pinned_tray_icons: Vec<TrayIconItem>,
    tray_icon_versions: HashMap<String, u64>,

    hover: Option<TopHit>,
    hover_alpha: Spring1D,
    hover_left: Spring1D,
    hover_right: Spring1D,
    hover_pill_ready: bool,
    anim_running: bool,
    vsync: Option<VsyncSubscription>,
    last_anim_frame: Instant,
    tracking_leave: bool,
    last_tray_click: Option<(TrayIconId, Instant)>,
    last_render: Instant,
    pending_actions: Arc<Mutex<Vec<TopBarAction>>>,
}

fn monitor_has_display_above(mon_rect: RECT) -> bool {
    crate::system_status::enumerate_all_monitors()
        .iter()
        .any(|m| {
            m.rect.bottom <= mon_rect.top
                && m.rect.bottom >= mon_rect.top - 8
                && m.rect.right > mon_rect.left
                && m.rect.left < mon_rect.right
        })
}

impl TopMenuBar {
    pub fn create(
        shared_gpu: &SharedGpuContext,
        dock_hwnd: HWND,
        mon_rect: RECT,
        dpi: f32,
        enabled: bool,
        auto_hide_in_fullscreen: bool,
        show_perf_monitor: bool,
        register_appbar: bool,
    ) -> windows::core::Result<Box<Self>> {
        unsafe {
            let hinst = GetModuleHandleW(None)?;
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(top_bar_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: TOP_BAR_CLASS,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            });

            let scale = dpi / 96.0;
            let bar_w_px = (mon_rect.right - mon_rect.left).max(320);
            let bar_h_px = (TOP_BAR_HEIGHT_DIP * scale).round().max(24.0) as i32;

            let owned_hwnd = crate::win32_util::OwnedHwnd::new(CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
                TOP_BAR_CLASS,
                w!("DeskPad 顶部状态栏"),
                WS_POPUP,
                mon_rect.left,
                mon_rect.top,
                bar_w_px,
                bar_h_px,
                None,
                None,
                hinst,
                None,
            )?);
            let hwnd = owned_hwnd.raw();

            apply_dwm_topbar_glass(hwnd, false);

            let renderer = LiquidGlassRenderer::new_with_shared(
                shared_gpu,
                hwnd,
                bar_w_px as u32,
                bar_h_px as u32,
                dpi,
                false,
            )?;

            let has_upper_monitor = monitor_has_display_above(mon_rect);
            let inner = std::rc::Rc::new(std::cell::RefCell::new(TopMenuBarInner {
                hwnd,
                dock_hwnd,
                renderer,
                mon_rect,
                dpi,
                bar_height_px: bar_h_px,
                has_upper_monitor,
                enabled,
                auto_hide_in_fullscreen,
                show_perf_monitor,
                register_appbar,
                appbar_registered: false,
                visible: false,
                hidden_for_game: false,
                in_borderless_fullscreen: false,
                fs_revealed: true,
                fs_arm_since: None,
                fs_leave_since: None,
                fs_keep_open_ui: false,
                slide: Spring1D::new(1.0),
                last_window_y: mon_rect.top,
                suppressed_for_launchpad: false,
                dirty_while_suppressed: false,
                active_app_label: "桌面".to_string(),
                active_exe_lower: None,
                status: SystemStatus::default(),
                conn: ConnectivitySummary::default(),
                brightness_available: false,
                brightness_percent: 100,
                keep_awake: false,
                do_not_disturb: false,
                media: MediaSnapshot::default(),
                perf: PerfSnapshot::default(),
                update_snap: UpdateSnapshot::default(),
                dismissed_update_version: None,
                light_theme: false,
                light_t: Spring1D::new(0.0),
                tray_count: 0,
                tray_has_hidden_alert: false,
                alerted_tray_keys: HashSet::new(),
                pinned_tray_icons: Vec::new(),
                tray_icon_versions: HashMap::new(),
                hover: None,
                hover_alpha: Spring1D::new(0.0),
                hover_left: Spring1D::new(0.0),
                hover_right: Spring1D::new(0.0),
                hover_pill_ready: false,
                anim_running: false,
                vsync: None,
                last_anim_frame: Instant::now(),
                tracking_leave: false,
                last_tray_click: None,
                last_render: Instant::now() - Duration::from_secs(1),
                pending_actions: Arc::new(Mutex::new(Vec::new())),
            }));

            let hwnd = owned_hwnd.disarm();
            crate::win32_util::bind_wnd_rc(hwnd, &inner);

            if let Ok(mut b) = inner.try_borrow_mut() {
                b.apply_enabled_state();
            }
            Ok(Box::new(Self { hwnd, inner }))
        }
    }

    pub fn bar_bottom_screen_y(&self) -> i32 {
        self.inner.try_borrow().map(|b| b.bar_bottom_screen_y()).unwrap_or(32)
    }

    pub fn bar_height_px(&self) -> i32 {
        self.inner.try_borrow().map(|b| b.bar_height_px()).unwrap_or(32)
    }

    pub fn is_light_theme(&self) -> bool {
        self.inner.try_borrow().map(|b| b.is_light_theme()).unwrap_or(false)
    }

    pub fn set_light_theme(&mut self, light: bool) {
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.set_light_theme(light);
        }
    }

    pub fn set_brightness(&mut self, available: bool, percent: u8) {
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.set_brightness(available, percent);
        }
    }

    pub fn set_media(&mut self, snap: MediaSnapshot) {
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.set_media(snap);
        }
    }

    pub fn set_show_perf_monitor(&mut self, show: bool) {
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.set_show_perf_monitor(show);
        }
    }

    pub fn set_perf(&mut self, snap: PerfSnapshot) {
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.set_perf(snap);
        }
    }

    pub fn set_update_snapshot(&mut self, snap: UpdateSnapshot) {
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.set_update_snapshot(snap);
        }
    }

    pub fn set_dismissed_update_version(&mut self, version: Option<String>) {
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.set_dismissed_update_version(version);
        }
    }

    pub fn is_hidden_for_game(&self) -> bool {
        self.inner.try_borrow().map(|b| b.is_hidden_for_game()).unwrap_or(false)
    }

    pub fn mon_rect(&self) -> RECT {
        self.inner.try_borrow().map(|b| b.mon_rect()).unwrap_or_default()
    }

    pub fn dpi(&self) -> f32 {
        self.inner.try_borrow().map(|b| b.dpi()).unwrap_or(96.0)
    }

    pub fn take_actions(&self) -> Vec<TopBarAction> {
        self.inner.try_borrow().map(|b| b.take_actions()).unwrap_or_default()
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.set_enabled(enabled);
        }
    }

    pub fn set_auto_hide_in_fullscreen(&mut self, auto_hide: bool) {
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.set_auto_hide_in_fullscreen(auto_hide);
        }
    }

    pub fn on_explorer_restarted(&mut self) {
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.on_explorer_restarted();
        }
    }

    pub fn recover_after_wake(&mut self) {
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.recover_after_wake();
        }
    }

    pub fn refresh_upper_monitor_flag(&mut self) {
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.refresh_upper_monitor_flag();
        }
    }

    pub fn update_monitor(&mut self, mon_rect: RECT, dpi: f32) {
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.update_monitor(mon_rect, dpi);
        }
    }

    pub fn set_status(&mut self, status: SystemStatus) {
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.set_status(status);
        }
    }

    pub fn set_connectivity(&mut self, conn: ConnectivitySummary) {
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.set_connectivity(conn);
        }
    }

    pub fn set_active_app(&mut self, label: String, exe_lower: Option<String>) {
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.set_active_app(label, exe_lower);
        }
    }

    pub fn set_tray_state(&mut self, total_count: usize, pinned: Vec<TrayIconItem>) {
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.set_tray_state(total_count, pinned);
        }
    }

    pub fn set_tray_alert(&mut self, has_hidden_alert: bool, alerted_tray_keys: HashSet<String>) {
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.set_tray_alert(has_hidden_alert, alerted_tray_keys);
        }
    }

    pub fn set_fullscreen_state(
        &mut self,
        is_game_fullscreen: bool,
        is_non_game_fullscreen: bool,
        keep_open_for_ui: bool,
    ) {
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.set_fullscreen_state(is_game_fullscreen, is_non_game_fullscreen, keep_open_for_ui);
        }
    }

    pub fn set_launchpad_open(&mut self, open: bool) {
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.set_launchpad_open(open);
        }
    }

    pub fn restore_on_exit(&mut self) {
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.restore_on_exit();
        }
    }

    pub fn set_control_states(&mut self, keep_awake: bool, do_not_disturb: bool) {
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.set_control_states(keep_awake, do_not_disturb);
        }
    }
}

impl Drop for TopMenuBar {
    fn drop(&mut self) {
        // CRITICAL: Unbind GWLP_USERDATA FIRST before restore_on_exit/ShowWindow/DestroyWindow!
        unsafe {
            crate::win32_util::unbind_wnd_rc::<TopMenuBarInner>(self.hwnd);
        }
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.restore_on_exit();
        }
        unsafe {
            if !self.hwnd.is_invalid() {
                let _ = DestroyWindow(self.hwnd);
                self.hwnd = HWND::default();
            }
        }
    }
}

impl TopMenuBarInner {
    fn bar_bottom_screen_y(&self) -> i32 {
        self.mon_rect.top + self.bar_height_px
    }

    pub fn bar_height_px(&self) -> i32 {
        self.bar_height_px
    }

    pub fn is_light_theme(&self) -> bool {
        self.light_theme
    }

    pub fn set_light_theme(&mut self, light: bool) {
        if self.light_theme != light {
            self.light_theme = light;
            apply_dwm_topbar_glass(self.hwnd, light);
            if self.visible && !self.suppressed_for_launchpad {
                self.start_anim_timer();
            } else {
                self.light_t.snap(if light { 1.0 } else { 0.0 });
                self.dirty_while_suppressed = true;
            }
        }
    }

    pub fn set_brightness(&mut self, available: bool, percent: u8) {
        if self.brightness_available != available || self.brightness_percent != percent {
            self.brightness_available = available;
            self.brightness_percent = percent;
            if self.visible && !self.suppressed_for_launchpad {
                self.render_frame();
            } else {
                self.dirty_while_suppressed = true;
            }
        }
    }

    pub fn set_media(&mut self, snap: MediaSnapshot) {
        let changed = snap.active != self.media.active
            || snap.playing != self.media.playing
            || snap.title != self.media.title
            || snap.artist != self.media.artist
            || snap.current_lyric != self.media.current_lyric;
        self.media = snap;
        if changed {
            if self.visible && !self.suppressed_for_launchpad {
                self.render_frame();
            } else {
                self.dirty_while_suppressed = true;
            }
        }
    }

    pub fn set_show_perf_monitor(&mut self, show: bool) {
        if self.show_perf_monitor != show {
            self.show_perf_monitor = show;
            if !show && self.hover == Some(TopHit::PerfMonitor) {
                self.hover = None;
            }
            if self.visible && !self.suppressed_for_launchpad {
                self.render_frame();
            } else {
                self.dirty_while_suppressed = true;
            }
        }
    }

    pub fn set_perf(&mut self, snap: PerfSnapshot) {
        if self.perf != snap {
            self.perf = snap;
            if self.show_perf_monitor {
                if self.visible && !self.suppressed_for_launchpad {
                    self.render_frame();
                } else {
                    self.dirty_while_suppressed = true;
                }
            }
        }
    }

    pub fn set_update_snapshot(&mut self, snap: UpdateSnapshot) {
        self.update_snap = snap;
        if self.update_pill_spec().is_none() && self.hover == Some(TopHit::Update) {
            self.hover = None;
        }
        if self.visible && !self.suppressed_for_launchpad {
            self.render_frame();
        } else {
            self.dirty_while_suppressed = true;
        }
    }

    pub fn set_dismissed_update_version(&mut self, version: Option<String>) {
        if self.dismissed_update_version != version {
            self.dismissed_update_version = version;
            if self.update_pill_spec().is_none() && self.hover == Some(TopHit::Update) {
                self.hover = None;
            }
            if self.visible && !self.suppressed_for_launchpad {
                self.render_frame();
            } else {
                self.dirty_while_suppressed = true;
            }
        }
    }

    /// Returns `(label, is_green, progress_fraction)` when an update notification should be
    /// surfaced on the Top Menu Bar (hidden when idle/up-to-date/error or dismissed for this version).
    fn update_pill_spec(&self) -> Option<(String, bool, Option<f32>)> {
        update_pill_spec_for(
            &self.update_snap,
            self.dismissed_update_version.as_deref(),
        )
    }

    pub fn is_hidden_for_game(&self) -> bool {
        self.hidden_for_game
    }

    pub fn mon_rect(&self) -> RECT {
        self.mon_rect
    }

    pub fn dpi(&self) -> f32 {
        self.dpi
    }

    fn ink(&self, a: f32) -> D2D1_COLOR_F {
        lerp_rgba(
            rgba(1.0, 1.0, 1.0, a),
            rgba(0.08, 0.10, 0.15, a),
            self.light_t.pos,
        )
    }

    fn accent(&self, a: f32) -> D2D1_COLOR_F {
        lerp_rgba(
            rgba(0.45, 0.84, 1.0, a),
            rgba(0.06, 0.44, 0.94, a),
            self.light_t.pos,
        )
    }

    fn hover_surface(&self, a: f32) -> D2D1_COLOR_F {
        lerp_rgba(
            rgba(1.0, 1.0, 1.0, a),
            rgba(0.06, 0.10, 0.18, a * 0.72),
            self.light_t.pos,
        )
    }

    pub fn take_actions(&self) -> Vec<TopBarAction> {
        let Ok(mut q) = self.pending_actions.lock() else {
            return Vec::new();
        };
        std::mem::take(&mut *q)
    }

    fn push_action(&self, act: TopBarAction) {
        if let Ok(mut q) = self.pending_actions.lock() {
            q.push(act);
        }
        unsafe {
            let _ = PostMessageW(self.dock_hwnd, WM_TOPBAR_ACTION, WPARAM(0), LPARAM(0));
        }
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        if self.enabled == enabled {
            return;
        }
        self.enabled = enabled;
        self.apply_enabled_state();
    }

    pub fn set_auto_hide_in_fullscreen(&mut self, auto_hide: bool) {
        if self.auto_hide_in_fullscreen == auto_hide {
            return;
        }
        self.auto_hide_in_fullscreen = auto_hide;
        self.fs_arm_since = None;
        self.fs_leave_since = None;
        if !auto_hide && self.in_borderless_fullscreen && self.enabled && !self.hidden_for_game {
            self.fs_revealed = true;
            self.reveal_with_slide();
        } else if auto_hide && self.in_borderless_fullscreen && !self.fs_keep_open_ui {
            self.fs_revealed = false;
            self.start_anim_timer();
        }
    }

    fn is_fullscreen_auto_hide_active(&self) -> bool {
        self.enabled
            && !self.hidden_for_game
            && self.in_borderless_fullscreen
            && self.auto_hide_in_fullscreen
    }

    fn current_slide_y_px(&self) -> i32 {
        let t = self.slide.pos.clamp(0.0, 1.0);
        let offset = ((1.0 - t) * self.bar_height_px as f32).round() as i32;
        self.mon_rect.top - offset
    }

    fn window_top_y_px(&self) -> i32 {
        if self.has_upper_monitor {
            self.mon_rect.top
        } else {
            self.current_slide_y_px()
        }
    }

    fn apply_slide_window_pos(&mut self) {
        if !self.visible {
            return;
        }
        let t = self.slide.pos.clamp(0.0, 1.0);
        let offset = ((1.0 - t) * self.bar_height_px as f32).round() as i32;
        if self.has_upper_monitor {
            // Vertically stacked multi-monitor: keep HWND anchored at `mon_rect.top` and retract via
            // DComp slide + GDI clip region so TopMenuBar NEVER bleeds into the display above!
            let visible_h = (self.bar_height_px - offset).max(1);
            let bar_w = (self.mon_rect.right - self.mon_rect.left).max(320);
            let offset_dip = -(offset as f32) * 96.0 / self.dpi.max(96.0);
            self.renderer.set_visual_slide(offset_dip, 1.0);
            unsafe {
                if offset == 0 {
                    let _ = windows::Win32::Graphics::Gdi::SetWindowRgn(self.hwnd, None, true);
                } else {
                    let rgn = windows::Win32::Graphics::Gdi::CreateRectRgn(0, 0, bar_w, visible_h);
                    if !rgn.is_invalid() {
                        // On success, the OS takes ownership of `rgn`; delete only if SetWindowRgn fails.
                        if windows::Win32::Graphics::Gdi::SetWindowRgn(self.hwnd, rgn, true) == 0 {
                            let _ = windows::Win32::Graphics::Gdi::DeleteObject(rgn);
                        }
                    }
                }
            }
            self.last_window_y = self.mon_rect.top;
            return;
        }
        let y_px = self.current_slide_y_px();
        if y_px == self.last_window_y {
            return;
        }
        self.last_window_y = y_px;
        let flags = if self.suppressed_for_launchpad {
            SWP_NOACTIVATE | SWP_NOSIZE | windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER
        } else {
            SWP_NOACTIVATE | SWP_NOSIZE
        };
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                self.mon_rect.left,
                y_px,
                0,
                0,
                flags,
            );
        }
    }

    fn reveal_with_slide(&mut self) {
        if !self.enabled || self.hidden_for_game || self.suppressed_for_launchpad {
            return;
        }
        if !self.visible {
            // Start cleanly from above the top bezel and spring-glide smoothly down!
            self.slide.snap(0.0);
            self.set_window_visible(true);
        }
        self.start_anim_timer();
    }

    fn apply_enabled_state(&mut self) {
        if self.enabled {
            if self.register_appbar && !self.appbar_registered {
                self.register_top_appbar();
            }
            self.sync_visibility();
        } else {
            self.unregister_top_appbar();
            self.set_window_visible(false);
        }
    }

    /// Re-registers the top AppBar & re-asserts TopMost Z-order after Explorer restarts (`TaskbarCreated`).
    /// Always issues `ABM_REMOVE` first so even if Explorer kept a stale AppBar entry, `ABM_NEW`
    /// succeeds cleanly instead of returning `FALSE` and leaking the top work-area reservation!
    pub fn on_explorer_restarted(&mut self) {
        if !self.enabled {
            return;
        }
        if self.register_appbar {
            self.unregister_top_appbar();
            self.register_top_appbar();
        }
        apply_dwm_topbar_glass(self.hwnd, self.light_theme);
        self.sync_visibility();
        if self.visible && !self.suppressed_for_launchpad {
            self.render_frame();
        }
    }

    /// Lightweight self-healing after sleep/wake or lock/unlock (Explorer did NOT restart):
    /// preserves existing AppBar registration and re-applies position/glass without breaking `ABM_NEW`.
    pub fn recover_after_wake(&mut self) {
        if !self.enabled {
            return;
        }
        self.refresh_upper_monitor_flag();
        if self.register_appbar {
            if self.appbar_registered {
                self.set_appbar_pos();
            } else {
                self.register_top_appbar();
            }
        }
        apply_dwm_topbar_glass(self.hwnd, self.light_theme);
        self.sync_visibility();
        if self.visible && !self.suppressed_for_launchpad {
            self.render_frame();
        }
    }

    pub fn refresh_upper_monitor_flag(&mut self) {
        let now_upper = monitor_has_display_above(self.mon_rect);
        if now_upper != self.has_upper_monitor {
            self.has_upper_monitor = now_upper;
            if !now_upper {
                self.renderer.set_visual_slide(0.0, 1.0);
                unsafe {
                    let _ = windows::Win32::Graphics::Gdi::SetWindowRgn(self.hwnd, None, true);
                }
            }
            if self.visible {
                self.apply_slide_window_pos();
            }
        }
    }

    pub fn update_monitor(&mut self, mon_rect: RECT, dpi: f32) {
        self.mon_rect = mon_rect;
        self.dpi = dpi;
        self.has_upper_monitor = monitor_has_display_above(mon_rect);
        let scale = dpi / 96.0;
        let w_px = (mon_rect.right - mon_rect.left).max(320);
        let h_px = (TOP_BAR_HEIGHT_DIP * scale).round().max(24.0) as i32;
        self.bar_height_px = h_px;
        let _ = self.renderer.resize(w_px as u32, h_px as u32, dpi);
        let y_px = if self.has_upper_monitor {
            mon_rect.top
        } else {
            self.current_slide_y_px()
        };
        if self.appbar_registered {
            self.set_appbar_pos();
            self.last_window_y = mon_rect.top;
        } else {
            self.last_window_y = y_px;
            unsafe {
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    mon_rect.left,
                    y_px,
                    w_px,
                    h_px,
                    SWP_NOACTIVATE,
                );
            }
        }
        if self.has_upper_monitor {
            self.apply_slide_window_pos();
        } else {
            self.renderer.set_visual_slide(0.0, 1.0);
            unsafe {
                let _ = windows::Win32::Graphics::Gdi::SetWindowRgn(self.hwnd, None, true);
            }
        }
        apply_dwm_topbar_glass(self.hwnd, self.light_theme);
        if self.visible {
            self.render_frame();
        }
    }

    pub fn set_status(&mut self, status: SystemStatus) {
        self.status = status;
        if self.visible {
            if self.suppressed_for_launchpad {
                self.dirty_while_suppressed = true;
            } else {
                self.render_frame();
            }
        }
    }

    pub fn set_connectivity(&mut self, conn: ConnectivitySummary) {
        if self.conn != conn {
            self.conn = conn;
            if self.visible {
                if self.suppressed_for_launchpad {
                    self.dirty_while_suppressed = true;
                } else {
                    self.render_frame();
                }
            }
        }
    }

    pub fn set_active_app(&mut self, label: String, exe_lower: Option<String>) {
        if self.active_app_label != label || self.active_exe_lower != exe_lower {
            self.active_app_label = label;
            self.active_exe_lower = exe_lower;
            if self.visible {
                if self.suppressed_for_launchpad {
                    self.dirty_while_suppressed = true;
                } else {
                    self.render_frame();
                }
            }
        }
    }

    fn prune_renderer_icons(&mut self) {
        let live: HashSet<String> = self
            .pinned_tray_icons
            .iter()
            .map(|t| t.bitmap_key())
            .collect();
        self.tray_icon_versions.retain(|k, _| live.contains(k));
        self.renderer.retain_icons(|k| live.contains(k));
    }

    pub fn set_tray_state(&mut self, total_count: usize, pinned: Vec<TrayIconItem>) {
        for it in &pinned {
            if let Some(ref px) = it.pixels {
                let key = it.bitmap_key();
                let cur_ver = self.tray_icon_versions.get(&key).copied().unwrap_or(0);
                if cur_ver != it.icon_version || self.renderer.get_icon(&key).is_none() {
                    self.renderer.set_icon(&key, px);
                    self.tray_icon_versions.insert(key, it.icon_version);
                }
            }
        }
        self.tray_count = total_count;
        self.pinned_tray_icons = pinned;
        self.prune_renderer_icons();
        if self.visible {
            if self.suppressed_for_launchpad {
                self.dirty_while_suppressed = true;
            } else {
                self.render_frame();
            }
        }
    }

    /// Lights up a subtle macOS red dot on the collapsed tray chevron (`v`) when a hidden tray app
    /// alerts, AND marks individual pinned TopBar tray icons (`alerted_tray_keys`) with a corner
    /// unread dot + live blink pulse!
    pub fn set_tray_alert(
        &mut self,
        has_hidden_alert: bool,
        alerted_tray_keys: HashSet<String>,
    ) {
        if self.tray_has_hidden_alert != has_hidden_alert
            || self.alerted_tray_keys != alerted_tray_keys
        {
            self.tray_has_hidden_alert = has_hidden_alert;
            self.alerted_tray_keys = alerted_tray_keys;
            if self.visible {
                if self.suppressed_for_launchpad {
                    self.dirty_while_suppressed = true;
                } else {
                    self.render_frame();
                }
            }
        }
    }

    /// Updates macOS-style fullscreen visibility & Z-order:
    /// - `is_game_fullscreen == true`: completely hidden & silent (even top-edge hover won't pop up).
    /// - `is_non_game_fullscreen == true` (video fullscreen / browser F11):
    ///   - If `auto_hide_in_fullscreen` is ON (macOS default): smoothly retracts upward out of the
    ///     way for 100% unobstructed viewing, and slides smoothly down on top-edge hover!
    ///   - If `auto_hide_in_fullscreen` is OFF: stays permanently pinned ABOVE the fullscreen app.
    /// - Normal / Maximized window: smoothly slides back down to `mon_rect.top` and stays docked.
    pub fn set_fullscreen_state(
        &mut self,
        is_game_fullscreen: bool,
        is_non_game_fullscreen: bool,
        keep_open_for_ui: bool,
    ) {
        self.fs_keep_open_ui = keep_open_for_ui;
        let was_game = self.hidden_for_game;
        let was_borderless = self.in_borderless_fullscreen;
        self.hidden_for_game = is_game_fullscreen;
        self.in_borderless_fullscreen = is_non_game_fullscreen && !is_game_fullscreen;

        if is_game_fullscreen {
            self.fs_revealed = false;
            self.fs_arm_since = None;
            self.fs_leave_since = None;
            self.slide.snap(0.0);
            self.set_window_visible(false);
            return;
        }

        if !self.enabled {
            self.set_window_visible(false);
            return;
        }

        // While Launchpad's fullscreen overlay is open, never slide TopBar out or promote its Z-order;
        // only track state flags cleanly so closing Launchpad over a fullscreen video stays hidden!
        if self.suppressed_for_launchpad {
            self.fs_arm_since = None;
            self.fs_leave_since = None;
            if self.in_borderless_fullscreen && self.auto_hide_in_fullscreen {
                self.fs_revealed = false;
                if self.visible {
                    self.slide.snap(0.0);
                    self.set_window_visible(false);
                }
            }
            return;
        }

        if self.in_borderless_fullscreen && self.auto_hide_in_fullscreen {
            if !was_borderless || was_game {
                // Just entered video/F11 fullscreen: smoothly retract unless user is already interacting with TopBar
                let cursor_in = self.cursor_in_top_keep_alive();
                if keep_open_for_ui || cursor_in {
                    self.fs_revealed = true;
                    self.fs_leave_since = None;
                    if !self.visible {
                        self.reveal_with_slide();
                    }
                } else {
                    self.fs_revealed = false;
                    self.fs_arm_since = None;
                    self.fs_leave_since = None;
                    if self.visible {
                        self.start_anim_timer();
                    }
                }
            } else {
                self.tick_fullscreen_edge(keep_open_for_ui);
            }
        } else {
            // Normal / Desktop / Maximized OR user opted into always-visible TopBar in fullscreen
            self.fs_arm_since = None;
            self.fs_leave_since = None;
            self.fs_revealed = true;
            if !self.visible {
                self.reveal_with_slide();
            } else if self.slide.pos < 0.999 {
                self.start_anim_timer();
            } else if !self.suppressed_for_launchpad && self.in_borderless_fullscreen {
                self.ensure_topmost();
            }
        }
    }

    fn cursor_in_top_keep_alive(&self) -> bool {
        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return false;
        }
        point_in_top_keep_alive_zone(pt, self.mon_rect, self.bar_height_px, self.dpi)
    }

    /// Passive top-edge hover reveal & hysteresis auto-hide while in fullscreen video / browser F11.
    /// Guarantees `TopTriggerStrip ⊂ TopKeepAliveZone` so zero show/hide twitching can ever occur!
    pub fn tick_fullscreen_edge(&mut self, keep_open_for_ui: bool) {
        self.fs_keep_open_ui = keep_open_for_ui;
        if !self.is_fullscreen_auto_hide_active() || self.suppressed_for_launchpad {
            return;
        }

        let mut pt = POINT::default();
        if unsafe { GetCursorPos(&mut pt) }.is_err() {
            return;
        }

        if !self.fs_revealed {
            if keep_open_for_ui {
                self.fs_arm_since = None;
                self.fs_leave_since = None;
                self.fs_revealed = true;
                self.reveal_with_slide();
                return;
            }
            if point_in_top_trigger_strip(pt, self.mon_rect) {
                // If currently mid-flight retracting, bounce smoothly back down immediately!
                if self.visible && self.slide.pos > 0.05 {
                    self.fs_arm_since = None;
                    self.fs_leave_since = None;
                    self.fs_revealed = true;
                    self.start_anim_timer();
                    return;
                }
                match self.fs_arm_since {
                    None => {
                        self.fs_arm_since = Some(Instant::now());
                        // Start gentle 16ms timer on hidden HWND so the 80ms dwell completes crisply
                        self.start_arm_timer();
                    }
                    Some(since) if since.elapsed() >= Duration::from_millis(80) => {
                        self.fs_arm_since = None;
                        self.fs_leave_since = None;
                        self.fs_revealed = true;
                        self.reveal_with_slide();
                    }
                    _ => {}
                }
            } else {
                self.fs_arm_since = None;
            }
        } else {
            // Revealed in fullscreen: stay calmly open while cursor is in keep-alive strip OR any flyout/menu is open!
            let in_zone = keep_open_for_ui
                || point_in_top_keep_alive_zone(pt, self.mon_rect, self.bar_height_px, self.dpi);
            if in_zone {
                self.fs_leave_since = None;
                self.ensure_topmost();
            } else {
                match self.fs_leave_since {
                    None => {
                        self.fs_leave_since = Some(Instant::now());
                        self.start_anim_timer();
                    }
                    Some(since) if since.elapsed() >= Duration::from_millis(280) => {
                        self.fs_leave_since = None;
                        self.fs_revealed = false;
                        self.start_anim_timer();
                    }
                    _ => {}
                }
            }
        }
    }

    fn start_arm_timer(&mut self) {
        if !self.anim_running {
            self.anim_running = true;
            self.last_anim_frame = Instant::now();
            unsafe {
                let _ = SetTimer(self.hwnd, TOP_ANIM_TIMER, 16, None);
            }
        }
    }

    /// Keeps the DWM Acrylic TopMenuBar warm & visible *underneath* Launchpad's fullscreen overlay
    /// (zero ShowWindow teardown / Acrylic cold-start lag!) while preventing it from ever jumping
    /// in front of Launchpad during open/close animations.
    pub fn set_launchpad_open(&mut self, open: bool) {
        self.suppressed_for_launchpad = open;
        if open {
            self.hover = None;
            self.hover_alpha.snap(0.0);
            self.hover_pill_ready = false;
            self.fs_arm_since = None;
            self.stop_anim_timer();
        } else {
            self.sync_visibility();
            if self.visible {
                if self.dirty_while_suppressed {
                    self.dirty_while_suppressed = false;
                    self.render_frame();
                }
                self.ensure_topmost();
                // Finish any interrupted fullscreen retract animation cleanly!
                if self.is_fullscreen_auto_hide_active() && !self.fs_revealed && self.slide.pos > 0.005 {
                    self.start_anim_timer();
                }
            }
        }
    }

    pub fn ensure_topmost(&self) {
        if !self.visible || self.suppressed_for_launchpad {
            return;
        }
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            );
        }
    }

    pub fn restore_on_exit(&mut self) {
        self.stop_anim_timer();
        self.unregister_top_appbar();
        self.set_window_visible(false);
    }

    fn sync_visibility(&mut self) {
        let should_show = self.enabled
            && !self.hidden_for_game
            && (!self.is_fullscreen_auto_hide_active() || self.fs_revealed || self.slide.pos > 0.005);
        if should_show && !self.is_fullscreen_auto_hide_active() {
            self.slide.snap(1.0);
        }
        self.set_window_visible(should_show);
    }

    fn set_window_visible(&mut self, show: bool) {
        if show == self.visible {
            if show {
                self.ensure_topmost();
            }
            return;
        }
        self.visible = show;
        unsafe {
            if show {
                let w_px = (self.mon_rect.right - self.mon_rect.left).max(320);
                let y_px = self.window_top_y_px();
                self.last_window_y = y_px;
                let _ = SetWindowPos(
                    self.hwnd,
                    HWND_TOPMOST,
                    self.mon_rect.left,
                    y_px,
                    w_px,
                    self.bar_height_px,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                if self.has_upper_monitor {
                    self.apply_slide_window_pos();
                }
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                apply_dwm_topbar_glass(self.hwnd, self.light_theme);
                self.render_frame();
            } else {
                self.hover = None;
                self.hover_alpha.snap(0.0);
                self.hover_pill_ready = false;
                if self.fs_arm_since.is_none() {
                    self.stop_anim_timer();
                }
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
    }

    fn start_anim_timer(&mut self) {
        if self.visible {
            if self.anim_running && self.vsync.is_none() {
                // Upgrade from 16ms hidden arm timer to true 1:1 hardware DwmFlush VSync!
                unsafe {
                    let _ = KillTimer(self.hwnd, TOP_ANIM_TIMER);
                }
            }
            if !self.anim_running || self.vsync.is_none() {
                self.anim_running = true;
                self.last_anim_frame = Instant::now();
                self.vsync = Some(VsyncSubscription::start(self.hwnd));
            }
        } else if !self.anim_running && self.fs_arm_since.is_some() {
            self.start_arm_timer();
        }
    }

    fn stop_anim_timer(&mut self) {
        if self.anim_running {
            self.anim_running = false;
            unsafe {
                let _ = KillTimer(self.hwnd, TOP_ANIM_TIMER);
            }
        }
        self.vsync = None;
    }

    fn tick_animation(&mut self) {
        // Handle hidden top-edge arm dwell cleanly (80ms -> reveal!)
        if !self.visible {
            if self.fs_arm_since.is_some() {
                self.tick_fullscreen_edge(self.fs_keep_open_ui);
                if !self.visible && self.fs_arm_since.is_none() {
                    self.stop_anim_timer();
                }
            } else {
                self.stop_anim_timer();
            }
            return;
        }

        // Advance fullscreen auto-hide leave timer cleanly at high frequency when waiting to retract
        if self.is_fullscreen_auto_hide_active() && self.fs_leave_since.is_some() {
            self.tick_fullscreen_edge(self.fs_keep_open_ui);
        }

        let now = Instant::now();
        let dt = now
            .duration_since(self.last_anim_frame)
            .as_secs_f32()
            .clamp(0.001, 0.05);
        self.last_anim_frame = now;

        let mut active = self.fs_leave_since.is_some();

        // 1. Silky 165Hz spring slide up/down during fullscreen auto-hide / reveal
        let target_slide = if self.is_fullscreen_auto_hide_active() && !self.fs_revealed {
            0.0
        } else {
            1.0
        };
        let sliding = self
            .slide
            .step(target_slide, dt, 380.0, 34.0, 0.002, 0.015);
        if sliding {
            active = true;
        }
        self.apply_slide_window_pos();

        // Hide cleanly once completely retracted above the top bezel -> 0% GPU/DWM!
        if self.is_fullscreen_auto_hide_active()
            && !self.fs_revealed
            && self.slide.pos <= 0.005
            && self.slide.vel.abs() <= 0.08
        {
            self.slide.snap(0.0);
            self.set_window_visible(false);
            self.stop_anim_timer();
            return;
        }

        // 2. Smooth hover pill & adaptive theme transition animations
        let layout = self.compute_layout();
        let mut needs_repaint = false;

        let target_a = if self.hover.is_some() { 1.0 } else { 0.0 };
        if self.hover_alpha.step(target_a, dt, 480.0, 38.0, 0.004, 0.02) {
            active = true;
            needs_repaint = true;
        }

        let target_light = if self.light_theme { 1.0 } else { 0.0 };
        if self
            .light_t
            .step(target_light, dt, 280.0, 30.0, 0.004, 0.02)
        {
            active = true;
            needs_repaint = true;
        }

        if let Some(target_r) = self.hover.and_then(|h| layout.rect_for(h)) {
            if !self.hover_pill_ready || self.hover_alpha.pos < 0.04 {
                self.hover_left.snap(target_r.left);
                self.hover_right.snap(target_r.right);
                self.hover_pill_ready = true;
                needs_repaint = true;
            } else {
                let dist = (target_r.left - self.hover_left.pos).abs();
                if dist > 260.0 {
                    self.hover_left.snap(target_r.left);
                    self.hover_right.snap(target_r.right);
                    needs_repaint = true;
                } else {
                    let ml = self
                        .hover_left
                        .step(target_r.left, dt, 520.0, 39.0, 0.25, 1.0);
                    let mr = self
                        .hover_right
                        .step(target_r.right, dt, 520.0, 39.0, 0.25, 1.0);
                    if ml || mr {
                        active = true;
                        needs_repaint = true;
                    }
                }
            }
        } else if self.hover_alpha.pos <= 0.004 && self.hover_pill_ready {
            self.hover_pill_ready = false;
            needs_repaint = true;
        }

        if needs_repaint {
            self.render_frame();
        }
        if !active {
            self.stop_anim_timer();
        }
    }

    fn register_top_appbar(&mut self) {
        if self.appbar_registered || self.hwnd.is_invalid() {
            return;
        }
        unsafe {
            let mut abd = APPBARDATA {
                cbSize: std::mem::size_of::<APPBARDATA>() as u32,
                hWnd: self.hwnd,
                uCallbackMessage: WM_APPBAR_CALLBACK,
                ..Default::default()
            };
            if SHAppBarMessage(ABM_NEW, &mut abd) != 0 {
                self.appbar_registered = true;
                self.set_appbar_pos();
            }
        }
    }

    fn set_appbar_pos(&self) {
        if !self.appbar_registered || self.hwnd.is_invalid() {
            return;
        }
        unsafe {
            let mut abd = APPBARDATA {
                cbSize: std::mem::size_of::<APPBARDATA>() as u32,
                hWnd: self.hwnd,
                uEdge: ABE_TOP,
                rc: RECT {
                    left: self.mon_rect.left,
                    top: self.mon_rect.top,
                    right: self.mon_rect.right,
                    bottom: self.mon_rect.top + self.bar_height_px,
                },
                ..Default::default()
            };
            SHAppBarMessage(ABM_QUERYPOS, &mut abd);
            abd.rc.left = self.mon_rect.left;
            abd.rc.right = self.mon_rect.right;
            abd.rc.top = self.mon_rect.top;
            abd.rc.bottom = abd.rc.top + self.bar_height_px;
            SHAppBarMessage(ABM_SETPOS, &mut abd);

            let flags = if self.suppressed_for_launchpad {
                SWP_NOACTIVATE | windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER
            } else {
                SWP_NOACTIVATE
            };
            let y_px = if self.is_fullscreen_auto_hide_active() {
                self.window_top_y_px()
            } else {
                self.mon_rect.top
            };
            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                self.mon_rect.left,
                y_px,
                (self.mon_rect.right - self.mon_rect.left).max(320),
                self.bar_height_px.max(24),
                flags,
            );
        }
    }

    fn unregister_top_appbar(&mut self) {
        if !self.register_appbar || self.hwnd.is_invalid() {
            self.appbar_registered = false;
            return;
        }
        // Unconditionally send `ABM_REMOVE` (safe no-op if not registered) so work area is NEVER leaked!
        self.appbar_registered = false;
        unsafe {
            let mut abd = APPBARDATA {
                cbSize: std::mem::size_of::<APPBARDATA>() as u32,
                hWnd: self.hwnd,
                ..Default::default()
            };
            SHAppBarMessage(ABM_REMOVE, &mut abd);
        }
    }

    fn compute_layout(&self) -> TopBarLayout {
        let w = self.renderer.width_dip();
        let h = self.renderer.height_dip();
        let pad_y = 3.0;
        let top = pad_y;
        let bot = (h - pad_y).max(top + 18.0);

        // Left zone: Windows 11 4-pane logo (opens Settings) + active foreground app name
        // (app_name width is finalized after right-zone layout so they NEVER overlap on narrow/high-DPI screens!)
        let logo = rect(8.0, top, 38.0, bot);
        let app_text_w = self
            .renderer
            .measure_text_width(&self.active_app_label, &self.renderer.fmt_body, 240.0);
        let desired_app_w = (app_text_w + 18.0).clamp(44.0, 260.0);

        // Right zone (packed cleanly from right edge -> left):
        // [Show Desktop] | [Date & Time] [Battery/Power] [Volume] [Brightness] [Network/Wi-Fi] [Bluetooth] [DND] [Awake] [Pinned Trays...] [Tray v]
        let mut rx = w - 8.0;

        let desktop_w = 28.0;
        let desktop_btn = rect(rx - desktop_w, top, rx, bot);
        rx = desktop_btn.left - 8.0;

        let clock_txt = format!("{}  {}", self.status.date_str, self.status.time_str);
        let clock_text_w = self
            .renderer
            .measure_text_width(&clock_txt, &self.renderer.fmt_small_center, 180.0);
        let clock_w = (clock_text_w + 18.0).clamp(96.0, 170.0);
        let clock_btn = rect(rx - clock_w, top, rx, bot);
        rx = clock_btn.left - 4.0;

        let bat_w = if self.status.has_battery {
            let pct_txt = format!("{}%", self.status.battery_percent);
            let pct_w = self
                .renderer
                .measure_text_width(&pct_txt, &self.renderer.fmt_small_center, 44.0);
            // Symmetric padding (8px left + pct + 5px gap + 17.5px battery + 8px right)
            (pct_w + 5.0 + 17.5 + 16.0).clamp(52.0, 74.0)
        } else {
            30.0
        };
        let bat_btn = rect(rx - bat_w, top, rx, bot);
        rx = bat_btn.left - 4.0;

        let vol_w = 30.0;
        let vol_btn = rect(rx - vol_w, top, rx, bot);
        rx = vol_btn.left - 3.0;

        let bright_btn = if self.brightness_available {
            let r = rect(rx - 28.0, top, rx, bot);
            rx = r.left - 3.0;
            Some(r)
        } else {
            None
        };

        let net_w = 30.0;
        let net_btn = rect(rx - net_w, top, rx, bot);
        rx = net_btn.left - 3.0;

        let bt_w = 28.0;
        let bt_btn = rect(rx - bt_w, top, rx, bot);
        rx = bt_btn.left - 3.0;

        let dnd_btn = if self.do_not_disturb {
            let r = rect(rx - 26.0, top, rx, bot);
            rx = r.left - 3.0;
            Some(r)
        } else {
            None
        };

        let awake_btn = if self.keep_awake {
            let r = rect(rx - 26.0, top, rx, bot);
            rx = r.left - 3.0;
            Some(r)
        } else {
            None
        };

        // QA-12: Reserve minimum breathing room for Logo + truncated App Name + Tray chevron
        // before placing pinned tray icons so right controls NEVER collide with foreground app name!
        let tray_w = 26.0;
        let min_app_w = 56.0;
        let min_pin_left = logo.right + 4.0 + min_app_w + 8.0 + tray_w + 2.0;

        let mut pinned_trays = Vec::with_capacity(self.pinned_tray_icons.len());
        for _ in &self.pinned_tray_icons {
            if rx - 26.0 < min_pin_left {
                break;
            }
            let r = rect(rx - 26.0, top, rx, bot);
            pinned_trays.push(r);
            rx = r.left - 2.0;
        }
        pinned_trays.reverse();

        let tray_left = (rx - tray_w).max(logo.right + 4.0);
        let tray_btn = rect(tray_left, top, tray_left + tray_w, bot);

        // Clamp foreground app name strictly to the left of `tray_btn` (truncated cleanly by DirectWrite ellipsis)
        let app_left = logo.right + 4.0;
        let max_app_right = (tray_btn.left - 8.0).max(app_left);
        let app_right = (app_left + desired_app_w).min(max_app_right);
        let app_name = rect(app_left, top, app_right, bot);

        // Optional macOS-style Update Pill right next to the Tray chevron (zero footprint when up-to-date!)
        let update_btn = if let Some((ref label, _, _)) = self.update_pill_spec() {
            let txt_w = self
                .renderer
                .measure_text_width(label, &self.renderer.fmt_small, 140.0)
                .min(140.0);
            let pill_w = (10.0 + 10.0 + 4.5 + txt_w + 10.0).clamp(72.0, 148.0);
            let u_right = tray_btn.left - 6.0;
            let u_left = u_right - pill_w;
            if u_left >= app_name.right + 12.0 {
                Some(rect(u_left, top, u_right, bot))
            } else {
                None
            }
        } else {
            None
        };
        let right_zone_left = update_btn.map(|r| r.left).unwrap_or(tray_btn.left);

        // Optional live CPU / Memory / GPU telemetry capsule right after the active app title
        // (fixed slot widths keep digits rock-steady; automatically hides on ultra-narrow displays)
        let perf_btn = if self.show_perf_monitor {
            let perf_left = app_name.right + 10.0;
            let perf_w = 190.0;
            if right_zone_left - perf_left >= perf_w + 14.0 {
                Some(rect(perf_left, top, perf_left + perf_w, bot))
            } else {
                None
            }
        } else {
            None
        };
        let left_zone_right = perf_btn.map(|r| r.right).unwrap_or(app_name.right);

        // Live NetEase/QQ Music lyrics sit cleanly in the exact horizontal CENTER of the TopBar.
        let lyric_desired_w = if self.media.active && !self.media.title.is_empty() {
            let txt = self.media_capsule_text();
            let icon_w = 8.0;
            let icon_gap = 6.0;
            let pad_x = 12.0;
            let max_text_w = 344.0;
            let text_w = self
                .renderer
                .measure_text_width(&txt, &self.renderer.fmt_small, max_text_w)
                .min(max_text_w);
            Some((pad_x * 2.0 + icon_w + icon_gap + text_w).clamp(80.0, 382.0))
        } else {
            None
        };
        let media_pill = place_center_lyrics(
            w,
            top,
            bot,
            left_zone_right,
            right_zone_left,
            lyric_desired_w,
        );

        TopBarLayout {
            logo,
            app_name,
            perf_btn,
            media_pill,
            update_btn,
            tray_btn,
            pinned_trays,
            awake_btn,
            dnd_btn,
            bt_btn,
            net_btn,
            bright_btn,
            vol_btn,
            bat_btn,
            clock_btn,
            desktop_btn,
        }
    }

    fn media_capsule_text(&self) -> String {
        let base = if !self.media.current_lyric.is_empty() {
            self.media.current_lyric.clone()
        } else if self.media.artist.is_empty() {
            self.media.title.clone()
        } else {
            format!("{} · {}", self.media.title, self.media.artist)
        };
        let chars: Vec<char> = base.chars().collect();
        if chars.len() > 32 {
            let truncated: String = chars[..31].iter().collect();
            format!("{}…", truncated)
        } else {
            base
        }
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<TopHit> {
        let l = self.compute_layout();
        if point_in_rect(x, y, l.logo) {
            return Some(TopHit::Logo);
        }
        if let Some(pr) = l.perf_btn {
            if point_in_rect(x, y, pr) {
                return Some(TopHit::PerfMonitor);
            }
        }
        if let Some(mr) = l.media_pill {
            if point_in_rect(x, y, mr) {
                return Some(TopHit::Media);
            }
        }
        if let Some(ur) = l.update_btn {
            if point_in_rect(x, y, ur) {
                return Some(TopHit::Update);
            }
        }
        if point_in_rect(x, y, l.tray_btn) {
            return Some(TopHit::TrayToggle);
        }
        for (i, &r) in l.pinned_trays.iter().enumerate() {
            if point_in_rect(x, y, r) {
                return Some(TopHit::PinnedTray(i));
            }
        }
        if let Some(ar) = l.awake_btn {
            if point_in_rect(x, y, ar) {
                return Some(TopHit::KeepAwake);
            }
        }
        if let Some(dr) = l.dnd_btn {
            if point_in_rect(x, y, dr) {
                return Some(TopHit::DoNotDisturb);
            }
        }
        if point_in_rect(x, y, l.bt_btn) {
            return Some(TopHit::Bluetooth);
        }
        if point_in_rect(x, y, l.net_btn) {
            return Some(TopHit::Network);
        }
        if let Some(br) = l.bright_btn {
            if point_in_rect(x, y, br) {
                return Some(TopHit::Brightness);
            }
        }
        if point_in_rect(x, y, l.vol_btn) {
            return Some(TopHit::Volume);
        }
        if point_in_rect(x, y, l.bat_btn) {
            return Some(TopHit::Battery);
        }
        if point_in_rect(x, y, l.clock_btn) {
            return Some(TopHit::Clock);
        }
        if point_in_rect(x, y, l.desktop_btn) {
            return Some(TopHit::ShowDesktop);
        }
        None
    }

    pub fn render_frame(&mut self) {
        self.render_frame_inner(true);
    }

    fn render_frame_inner(&mut self, allow_recover_retry: bool) {
        if !self.visible {
            return;
        }
        self.last_render = Instant::now();
        let w = self.renderer.width_dip();
        let h = self.renderer.height_dip();
        let layout = self.compute_layout();

        self.renderer.begin_transparent_overlay_frame();

        // Delicate 1px bottom glass specular hairline separating Menu Bar from window content
        self.renderer.draw_line(
            0.0,
            h - 0.5,
            w,
            h - 0.5,
            1.0,
            self.hover_surface(0.14),
        );

        let ha = self.hover_alpha.pos.clamp(0.0, 1.0);
        let suppress_outer_hover = matches!(self.hover, Some(TopHit::Media | TopHit::Update));
        if self.hover_pill_ready
            && !suppress_outer_hover
            && ha > 0.01
            && self.hover_right.pos > self.hover_left.pos + 4.0
        {
            let pill_r = rect(
                self.hover_left.pos,
                3.0,
                self.hover_right.pos,
                (h - 3.0).max(21.0),
            );
            self.renderer
                .fill_rr(pill_r, 6.0, self.hover_surface(0.16 * ha));
            self.renderer
                .stroke_rr(pill_r, 6.0, 0.85, self.hover_surface(0.16 * ha));
        }

        // 1. Left: Crisp vector Windows 11 4-pane logo (left-click -> Windows Settings)
        self.draw_windows_logo_btn(layout.logo, self.hover == Some(TopHit::Logo));

        // 2. Left: Borderless active foreground app title (adaptive dark/light ink!)
        let name_r = rect(
            layout.app_name.left + 8.0,
            layout.app_name.top,
            layout.app_name.right - 6.0,
            layout.app_name.bottom,
        );
        let shadow_a = 0.42 * (1.0 - self.light_t.pos).clamp(0.0, 1.0);
        if shadow_a > 0.02 {
            self.renderer.draw_text(
                &self.active_app_label,
                &self.renderer.fmt_body,
                rect(name_r.left, name_r.top + 0.8, name_r.right, name_r.bottom + 0.8),
                rgba(0.0, 0.0, 0.0, shadow_a),
            );
        }
        self.renderer.draw_text(
            &self.active_app_label,
            &self.renderer.fmt_body,
            name_r,
            self.ink(0.96),
        );

        // 2.2 Left-mid: Optional live CPU / Memory / GPU usage capsule (click -> Task Manager)
        if let Some(pr) = layout.perf_btn {
            let div_x = layout.app_name.right + 4.5;
            let cy = (pr.top + pr.bottom) * 0.5;
            self.renderer.draw_line(
                div_x,
                cy - 6.0,
                div_x,
                cy + 6.0,
                1.0,
                self.hover_surface(0.22),
            );
            self.draw_perf_monitor_btn(pr, self.hover == Some(TopHit::PerfMonitor));
        }

        // 2.4 Center: Now Playing SMTC Media Capsule (click -> Media Flyout, right/middle-click -> Play/Pause)
        if let Some(mr) = layout.media_pill {
            let hovered = self.hover == Some(TopHit::Media);
            let rad = ((mr.bottom - mr.top) * 0.5).max(8.0);
            let fill = lerp_rgba(
                rgba(0.08, 0.12, 0.20, if hovered { 0.44 } else { 0.30 }),
                rgba(0.06, 0.10, 0.18, if hovered { 0.14 } else { 0.08 }),
                self.light_t.pos,
            );
            let rim = lerp_rgba(
                rgba(0.66, 0.86, 1.0, if hovered { 0.42 } else { 0.24 }),
                rgba(0.08, 0.46, 0.94, if hovered { 0.38 } else { 0.20 }),
                self.light_t.pos,
            );
            self.renderer.fill_rr(mr, rad, fill);
            self.renderer.stroke_rr(mr, rad, 0.85, rim);

            // Center the entire [equalizer icon + gap + text] group horizontally & vertically inside the pill!
            let txt = self.media_capsule_text();
            let icon_w = 8.0;
            let icon_gap = 6.0;
            let pad_x = 10.0;
            let avail_text_w = ((mr.right - mr.left) - pad_x * 2.0 - icon_w - icon_gap).max(16.0);
            let text_w = self
                .renderer
                .measure_text_width(&txt, &self.renderer.fmt_small, avail_text_w)
                .min(avail_text_w);
            let group_w = icon_w + icon_gap + text_w;
            let group_left = (mr.left + mr.right) * 0.5 - group_w * 0.5;

            let gx = group_left + icon_w * 0.5;
            let cy = (mr.top + mr.bottom) * 0.5;
            let bar_col = if self.media.playing {
                self.accent(0.96)
            } else {
                self.ink(0.55)
            };
            if self.media.playing {
                // Symmetric vertically centered 3-bar equalizer glyph
                self.renderer.fill_rr(rect(gx - 4.0, cy - 1.4, gx - 2.2, cy + 4.2), 0.9, bar_col);
                self.renderer.fill_rr(rect(gx - 0.9, cy - 4.2, gx + 0.9, cy + 4.2), 0.9, bar_col);
                self.renderer.fill_rr(rect(gx + 2.2, cy - 2.8, gx + 4.0, cy + 4.2), 0.9, bar_col);
            } else {
                self.renderer.fill_rr(rect(gx - 3.2, cy - 3.8, gx - 1.0, cy + 3.8), 0.8, bar_col);
                self.renderer.fill_rr(rect(gx + 1.0, cy - 3.8, gx + 3.2, cy + 3.8), 0.8, bar_col);
            }

            let text_left = group_left + icon_w + icon_gap;
            self.renderer.draw_text(
                &txt,
                &self.renderer.fmt_small,
                rect(text_left, mr.top, (text_left + text_w + 2.0).min(mr.right - pad_x + 2.0), mr.bottom),
                self.ink(0.92),
            );
        }

        // 2.8 Right-leading: Optional New Version / Live Update Progress Capsule
        if let (Some(ur), Some((label, is_green, progress))) =
            (layout.update_btn, self.update_pill_spec())
        {
            self.draw_update_pill(
                ur,
                &label,
                is_green,
                progress,
                self.hover == Some(TopHit::Update),
            );
        }

        // 3. Right: Tray expand chevron (`v`) — shows subtle red dot ONLY when a hidden tray app alerts!
        self.draw_tray_chevron(layout.tray_btn, self.hover == Some(TopHit::TrayToggle));

        // 4. Right: Pinned live tray icons (with real-time blank/null-HICON blink pulse + unread dot!)
        for (item, &btn_r) in self
            .pinned_tray_icons
            .iter()
            .zip(layout.pinned_trays.iter())
        {
            let cx = (btn_r.left + btn_r.right) * 0.5;
            let cy = (btn_r.top + btn_r.bottom) * 0.5;
            let icon_alpha = if item.blink_dimmed { 0.16 } else { 0.98 };
            if let Some(bmp) = self.renderer.get_icon(&item.bitmap_key()) {
                self.renderer
                    .draw_bitmap(bmp, rect(cx - 8.0, cy - 8.0, cx + 8.0, cy + 8.0), icon_alpha);
            }
            if self.alerted_tray_keys.contains(&item.pin_key) {
                let dx = cx + 7.2;
                let dy = cy - 6.0;
                self.renderer
                    .fill_circle(dx, dy, 3.6, rgba(1.0, 0.30, 0.28, 0.30));
                self.renderer
                    .fill_circle(dx, dy, 2.2, rgba(1.0, 0.26, 0.24, 0.98));
            }
        }

        // 4.5 Right: Optional active Keep-Awake (coffee cup) & Do-Not-Disturb (crescent moon) badges
        if let Some(ar) = layout.awake_btn {
            self.draw_keep_awake_btn(ar, self.hover == Some(TopHit::KeepAwake));
        }
        if let Some(dr) = layout.dnd_btn {
            self.draw_dnd_btn(dr, self.hover == Some(TopHit::DoNotDisturb));
        }

        // 5. Right: Bluetooth status rune
        self.draw_bluetooth_btn(layout.bt_btn, self.hover == Some(TopHit::Bluetooth));

        // 6. Right: Network / Wi-Fi status icon
        self.draw_network_btn(layout.net_btn, self.hover == Some(TopHit::Network));

        // 6.5 Right: Screen Brightness Sun icon (laptop WMI + external DDC/CI)
        if let Some(br) = layout.bright_btn {
            self.draw_brightness_btn(br, self.hover == Some(TopHit::Brightness));
        }

        // 7. Right: Volume icon
        self.draw_volume_btn(layout.vol_btn, self.hover == Some(TopHit::Volume));

        // 8. Right: Battery + percentage (or Power glyph on desktop PCs)
        self.draw_battery_or_power_btn(layout.bat_btn, self.hover == Some(TopHit::Battery));

        // 9. Right: Date + Time
        self.draw_clock_btn(layout.clock_btn);

        // 10. Far right: Show Desktop icon
        self.draw_show_desktop_btn(layout.desktop_btn, self.hover == Some(TopHit::ShowDesktop));

        // Bounded GPU device-lost auto-recovery (at most 1 retry — never unbounded recursion!)
        if self.renderer.end_frame() {
            for it in &self.pinned_tray_icons {
                if let Some(ref px) = it.pixels {
                    self.renderer.set_icon(&it.bitmap_key(), px);
                }
            }
            apply_dwm_topbar_glass(self.hwnd, self.light_theme);
            if allow_recover_retry {
                self.render_frame_inner(false);
            }
        }
    }

    /// Live CPU / Memory / GPU telemetry capsule with fixed non-jittering slots & load micro-bars.
    fn draw_perf_monitor_btn(&self, r: D2D_RECT_F, hovered: bool) {
        let pad_x = 6.0;
        let gap = 5.0;
        let slot_w = ((r.right - r.left - pad_x * 2.0 - gap * 2.0) / 3.0).max(40.0);

        let cpu_val = if self.perf.ready {
            Some(self.perf.cpu_percent)
        } else {
            None
        };
        let mem_val = if self.perf.ready {
            Some(self.perf.mem_percent)
        } else {
            None
        };
        let gpu_val = if self.perf.ready {
            self.perf.gpu_percent
        } else {
            None
        };

        let metrics = [
            (
                "CPU",
                cpu_val,
                rgba(0.36, 0.78, 1.0, 0.92),
                rgba(0.06, 0.48, 0.94, 0.88),
            ),
            (
                "内存",
                mem_val,
                rgba(0.32, 0.88, 0.64, 0.92),
                rgba(0.06, 0.62, 0.38, 0.88),
            ),
            (
                "GPU",
                gpu_val,
                rgba(0.74, 0.58, 1.0, 0.92),
                rgba(0.48, 0.28, 0.90, 0.88),
            ),
        ];

        let text_top = r.top;
        let text_bot = (r.bottom - 3.6).max(text_top + 14.0);
        let bar_top = (r.bottom - 3.0).max(text_bot);
        let bar_bot = (r.bottom - 1.2).max(bar_top + 1.4);
        let bar_rad = (bar_bot - bar_top) * 0.5;

        for (i, (label, val_opt, dark_col, light_col)) in metrics.iter().enumerate() {
            let sx0 = r.left + pad_x + i as f32 * (slot_w + gap);
            let sx1 = sx0 + slot_w;
            let val_txt = match val_opt {
                Some(v) => format!("{}%", v),
                None => "--".to_string(),
            };

            let lbl_w = self
                .renderer
                .measure_text_width(label, &self.renderer.fmt_small, slot_w)
                .min(slot_w * 0.55);
            let val_w = self
                .renderer
                .measure_text_width(&val_txt, &self.renderer.fmt_small, slot_w)
                .min(slot_w * 0.55);
            let inner_gap = 2.5;
            let total_w = (lbl_w + inner_gap + val_w).min(slot_w);
            let tx0 = (sx0 + sx1) * 0.5 - total_w * 0.5;

            let (val_col, bar_col) = match val_opt {
                Some(v) if *v >= 85 => {
                    let c = lerp_rgba(
                        rgba(1.0, 0.40, 0.38, 0.98),
                        rgba(0.84, 0.16, 0.16, 0.98),
                        self.light_t.pos,
                    );
                    (c, c)
                }
                Some(v) if *v >= 65 => {
                    let c = lerp_rgba(
                        rgba(1.0, 0.76, 0.28, 0.98),
                        rgba(0.82, 0.44, 0.02, 0.98),
                        self.light_t.pos,
                    );
                    (c, c)
                }
                _ => (
                    self.ink(if hovered { 0.98 } else { 0.92 }),
                    lerp_rgba(*dark_col, *light_col, self.light_t.pos),
                ),
            };

            self.renderer.draw_text(
                label,
                &self.renderer.fmt_small,
                rect(tx0, text_top, tx0 + lbl_w + 1.5, text_bot),
                self.ink(if hovered { 0.72 } else { 0.56 }),
            );
            self.renderer.draw_text(
                &val_txt,
                &self.renderer.fmt_small,
                rect(tx0 + lbl_w + inner_gap, text_top, sx1 + 1.5, text_bot),
                val_col,
            );

            // Delicate bottom micro-progress bar showing utilization at a glance
            let bx0 = sx0 + 4.0;
            let bx1 = (sx1 - 4.0).max(bx0 + 8.0);
            self.renderer
                .fill_rr(rect(bx0, bar_top, bx1, bar_bot), bar_rad, self.hover_surface(0.15));
            if let Some(v) = val_opt {
                if *v > 0 {
                    let fill_w = ((bx1 - bx0) * (*v as f32 / 100.0)).clamp(2.4, bx1 - bx0);
                    self.renderer
                        .fill_rr(rect(bx0, bar_top, bx0 + fill_w, bar_bot), bar_rad, bar_col);
                }
            }
        }
    }

    /// Crisp vector Windows 11 4-pane logo centered cleanly inside the left button.
    fn draw_windows_logo_btn(&self, r: D2D_RECT_F, hovered: bool) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let tile = 5.7;
        let gap = 1.6;
        let half = tile + gap * 0.5;

        let (c_tl, c_tr, c_bl, c_br) = if hovered {
            (
                rgba(0.28, 0.68, 1.0, 0.99),
                rgba(0.18, 0.58, 0.98, 0.99),
                rgba(0.16, 0.54, 0.96, 0.99),
                rgba(0.10, 0.46, 0.94, 0.99),
            )
        } else {
            let w = self.ink(0.93);
            (w, w, w, w)
        };

        self.renderer
            .fill_rr(rect(cx - half, cy - half, cx - gap * 0.5, cy - gap * 0.5), 1.1, c_tl);
        self.renderer
            .fill_rr(rect(cx + gap * 0.5, cy - half, cx + half, cy - gap * 0.5), 1.1, c_tr);
        self.renderer
            .fill_rr(rect(cx - half, cy + gap * 0.5, cx - gap * 0.5, cy + half), 1.1, c_bl);
        self.renderer
            .fill_rr(rect(cx + gap * 0.5, cy + gap * 0.5, cx + half, cy + half), 1.1, c_br);
    }

    fn draw_update_pill(
        &self,
        r: D2D_RECT_F,
        label: &str,
        is_green: bool,
        progress: Option<f32>,
        hovered: bool,
    ) {
        let rad = ((r.bottom - r.top) * 0.5).max(8.0);
        let (fill_dark, fill_light, rim_dark, rim_light, accent_dark, accent_light) = if is_green {
            (
                rgba(0.14, 0.72, 0.44, if hovered { 0.36 } else { 0.24 }),
                rgba(0.08, 0.58, 0.34, if hovered { 0.22 } else { 0.14 }),
                rgba(0.36, 0.94, 0.64, if hovered { 0.78 } else { 0.50 }),
                rgba(0.06, 0.54, 0.30, if hovered { 0.58 } else { 0.34 }),
                rgba(0.46, 0.96, 0.68, 0.98),
                rgba(0.04, 0.48, 0.26, 0.98),
            )
        } else {
            (
                rgba(0.18, 0.54, 1.0, if hovered { 0.36 } else { 0.24 }),
                rgba(0.06, 0.46, 0.94, if hovered { 0.20 } else { 0.12 }),
                rgba(0.46, 0.78, 1.0, if hovered { 0.78 } else { 0.50 }),
                rgba(0.06, 0.46, 0.94, if hovered { 0.58 } else { 0.34 }),
                rgba(0.56, 0.84, 1.0, 0.98),
                rgba(0.04, 0.40, 0.88, 0.98),
            )
        };
        let fill = lerp_rgba(fill_dark, fill_light, self.light_t.pos);
        let rim = lerp_rgba(rim_dark, rim_light, self.light_t.pos);
        let accent = lerp_rgba(accent_dark, accent_light, self.light_t.pos);
        let txt_col = lerp_rgba(
            rgba(0.96, 0.98, 1.0, if hovered { 1.0 } else { 0.94 }),
            accent_light,
            self.light_t.pos,
        );

        self.renderer.fill_rr(r, rad, fill);
        if let Some(frac) = progress {
            let prog_w = ((r.right - r.left) * frac.clamp(0.0, 1.0)).max(rad);
            let prog_col = lerp_rgba(
                rgba(0.28, 0.66, 1.0, 0.32),
                rgba(0.06, 0.46, 0.94, 0.20),
                self.light_t.pos,
            );
            self.renderer.push_clip(rect(r.left, r.top, (r.left + prog_w).min(r.right), r.bottom));
            self.renderer.fill_rr(r, rad, prog_col);
            self.renderer.pop_clip();
        }
        self.renderer.stroke_rr(r, rad, 0.9, rim);

        // Crisp downward download arrow (available/downloading) or upward install arrow (ready)
        let cy = (r.top + r.bottom) * 0.5;
        let ix = r.left + 13.0;
        if is_green {
            self.renderer.draw_line(ix, cy + 4.0, ix, cy - 3.6, 1.45, accent);
            self.renderer.draw_line(ix - 3.0, cy - 0.8, ix, cy - 3.8, 1.45, accent);
            self.renderer.draw_line(ix + 3.0, cy - 0.8, ix, cy - 3.8, 1.45, accent);
        } else {
            self.renderer.draw_line(ix, cy - 4.0, ix, cy + 2.8, 1.45, accent);
            self.renderer.draw_line(ix - 2.9, cy + 0.1, ix, cy + 3.0, 1.45, accent);
            self.renderer.draw_line(ix + 2.9, cy + 0.1, ix, cy + 3.0, 1.45, accent);
            self.renderer.draw_line(ix - 3.6, cy + 4.8, ix + 3.6, cy + 4.8, 1.25, accent);
        }

        self.renderer.draw_text(
            label,
            &self.renderer.fmt_small,
            rect(ix + 7.5, r.top, r.right - 7.0, r.bottom),
            txt_col,
        );
    }

    fn draw_tray_chevron(&self, r: D2D_RECT_F, hovered: bool) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let col = self.ink(if hovered { 0.98 } else { 0.80 });
        self.renderer
            .draw_line(cx - 4.0, cy - 2.0, cx, cy + 2.0, 1.5, col);
        self.renderer
            .draw_line(cx, cy + 2.0, cx + 4.0, cy - 2.0, 1.5, col);
        if self.tray_has_hidden_alert {
            // Subtle macOS coral-red indicator dot signaling an unread message inside the collapsed tray
            let dx = cx + 6.0;
            let dy = cy - 4.4;
            self.renderer
                .fill_circle(dx, dy, 4.0, rgba(1.0, 0.32, 0.30, 0.28));
            self.renderer
                .fill_circle(dx, dy, 2.4, rgba(1.0, 0.30, 0.28, 0.98));
        } else if self.tray_count > 0 && !hovered {
            self.renderer
                .fill_circle(cx, r.bottom - 2.5, 1.2, self.accent(0.76));
        }
    }

    pub fn set_control_states(&mut self, keep_awake: bool, do_not_disturb: bool) {
        if self.keep_awake != keep_awake || self.do_not_disturb != do_not_disturb {
            self.keep_awake = keep_awake;
            self.do_not_disturb = do_not_disturb;
            if self.visible && !self.suppressed_for_launchpad {
                self.render_frame();
            } else {
                self.dirty_while_suppressed = true;
            }
        }
    }

    fn draw_keep_awake_btn(&self, r: D2D_RECT_F, hovered: bool) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5 + 1.0;
        let col = if self.light_theme {
            rgba(0.80, 0.44, 0.04, if hovered { 1.0 } else { 0.92 })
        } else {
            rgba(1.0, 0.78, 0.34, if hovered { 1.0 } else { 0.94 })
        };
        // Minimalist coffee cup + handle + rising steam wisps
        self.renderer
            .stroke_rr(rect(cx - 5.2, cy - 3.0, cx + 3.2, cy + 4.8), 2.2, 1.35, col);
        self.renderer
            .draw_arc(cx + 3.4, cy + 0.8, 2.3, -90.0, 90.0, 1.3, col);
        self.renderer
            .draw_line(cx - 2.4, cy - 5.2, cx - 2.4, cy - 7.4, 1.2, col);
        self.renderer
            .draw_line(cx + 0.6, cy - 5.2, cx + 0.6, cy - 7.4, 1.2, col);
    }

    fn draw_dnd_btn(&self, r: D2D_RECT_F, hovered: bool) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let col = if self.light_theme {
            rgba(0.38, 0.24, 0.84, if hovered { 1.0 } else { 0.92 })
        } else {
            rgba(0.76, 0.66, 1.0, if hovered { 1.0 } else { 0.94 })
        };
        // Crisp crescent moon glyph
        self.renderer.draw_arc(cx, cy, 5.4, 35.0, 295.0, 1.55, col);
        self.renderer.draw_arc(cx + 2.4, cy - 1.6, 3.8, 70.0, 255.0, 1.45, col);
    }

    fn draw_bluetooth_btn(&self, r: D2D_RECT_F, hovered: bool) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let enabled = self.conn.bt_enabled;
        let col = if enabled {
            self.ink(if hovered { 0.99 } else { 0.90 })
        } else {
            self.ink(if hovered { 0.72 } else { 0.42 })
        };

        let x0 = cx - 0.5;
        let w = 4.2;
        let h = 6.2;
        self.renderer.draw_line(x0, cy - h, x0, cy + h, 1.35, col);
        self.renderer
            .draw_line(x0, cy - h, x0 + w, cy - h * 0.48, 1.35, col);
        self.renderer
            .draw_line(x0 + w, cy - h * 0.48, x0 - w * 0.82, cy + h * 0.48, 1.35, col);
        self.renderer
            .draw_line(x0, cy + h, x0 + w, cy + h * 0.48, 1.35, col);
        self.renderer
            .draw_line(x0 + w, cy + h * 0.48, x0 - w * 0.82, cy - h * 0.48, 1.35, col);

        if enabled && self.conn.bt_connected_count > 0 {
            self.renderer
                .fill_circle(cx + 5.8, cy + 4.4, 2.0, self.accent(0.98));
        }
    }

    fn draw_network_btn(&self, r: D2D_RECT_F, hovered: bool) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;

        if self.conn.ethernet_connected && !self.conn.wifi_connected {
            let col = self.ink(if hovered { 0.99 } else { 0.90 });
            self.renderer
                .stroke_rr(rect(cx - 6.2, cy - 5.2, cx + 6.2, cy + 2.6), 1.8, 1.3, col);
            self.renderer
                .draw_line(cx, cy + 2.6, cx, cy + 5.4, 1.35, col);
            self.renderer
                .draw_line(cx - 4.2, cy + 5.4, cx + 4.2, cy + 5.4, 1.35, col);
            return;
        }

        let origin_y = cy + 4.6;
        let active_col = self.ink(if hovered { 0.99 } else { 0.90 });
        let dim_col = self.ink(if hovered { 0.44 } else { 0.28 });

        let bars: u8 = if self.conn.wifi_connected {
            if self.conn.wifi_signal >= 66 {
                3
            } else if self.conn.wifi_signal >= 32 {
                2
            } else {
                1
            }
        } else {
            0
        };

        self.renderer
            .fill_circle(cx, origin_y - 0.5, 1.35, if bars >= 1 { active_col } else { dim_col });
        self.renderer.draw_arc(
            cx,
            origin_y,
            4.2,
            -132.0,
            -48.0,
            1.35,
            if bars >= 1 { active_col } else { dim_col },
        );
        self.renderer.draw_arc(
            cx,
            origin_y,
            7.4,
            -134.0,
            -46.0,
            1.35,
            if bars >= 2 { active_col } else { dim_col },
        );
        self.renderer.draw_arc(
            cx,
            origin_y,
            10.6,
            -136.0,
            -44.0,
            1.35,
            if bars >= 3 { active_col } else { dim_col },
        );

        if !self.conn.wifi_enabled && !self.conn.wifi_connected {
            self.renderer.draw_line(
                cx - 6.0,
                cy - 5.2,
                cx + 6.0,
                cy + 5.2,
                1.4,
                rgba(0.95, 0.34, 0.36, 0.92),
            );
        }
    }

    fn draw_brightness_btn(&self, r: D2D_RECT_F, hovered: bool) {
        let cx = (r.left + r.right) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let col = self.ink(if hovered { 0.99 } else { 0.88 });
        self.renderer.fill_circle(cx, cy, 2.7, col);
        let ray_len = 1.6 + (self.brightness_percent as f32 / 100.0) * 1.0;
        for k in 0..8 {
            let ang = (k as f32) * std::f32::consts::FRAC_PI_4;
            let (s, c) = ang.sin_cos();
            self.renderer.draw_line(
                cx + c * 4.5,
                cy + s * 4.5,
                cx + c * (4.5 + ray_len),
                cy + s * (4.5 + ray_len),
                1.25,
                col,
            );
        }
    }

    fn draw_volume_btn(&self, r: D2D_RECT_F, hovered: bool) {
        // Optically center the full drawn speaker + active sound waves (or mute X) inside `r`
        let right_extent = if self.status.muted || self.status.volume_percent == 0 {
            8.5
        } else if self.status.volume_percent > 45 {
            7.2
        } else {
            4.5
        };
        let left_extent = -5.5;
        let cx = (r.left + r.right) * 0.5 - (left_extent + right_extent) * 0.5;
        let cy = (r.top + r.bottom) * 0.5;
        let col = self.ink(if hovered { 0.98 } else { 0.88 });
        self.renderer
            .fill_rr(rect(cx - 5.5, cy - 2.5, cx - 2.0, cy + 2.5), 0.8, col);
        self.renderer
            .draw_line(cx - 2.0, cy - 2.5, cx + 1.5, cy - 5.2, 1.5, col);
        self.renderer
            .draw_line(cx + 1.5, cy - 5.2, cx + 1.5, cy + 5.2, 1.5, col);
        self.renderer
            .draw_line(cx + 1.5, cy + 5.2, cx - 2.0, cy + 2.5, 1.5, col);

        if self.status.muted || self.status.volume_percent == 0 {
            let red = rgba(0.95, 0.34, 0.36, 0.95);
            self.renderer
                .draw_line(cx + 4.0, cy - 2.8, cx + 8.5, cy + 2.8, 1.5, red);
            self.renderer
                .draw_line(cx + 8.5, cy - 2.8, cx + 4.0, cy + 2.8, 1.5, red);
        } else {
            self.renderer
                .draw_line(cx + 4.5, cy - 2.2, cx + 4.5, cy + 2.2, 1.4, col);
            if self.status.volume_percent > 45 {
                self.renderer
                    .draw_line(cx + 7.2, cy - 4.0, cx + 7.2, cy + 4.0, 1.4, col);
            }
        }
    }

    fn draw_battery_or_power_btn(&self, r: D2D_RECT_F, hovered: bool) {
        let col = self.ink(if hovered { 0.98 } else { 0.88 });
        if self.status.has_battery {
            let pct_txt = format!("{}%", self.status.battery_percent);
            let pct_w = self
                .renderer
                .measure_text_width(&pct_txt, &self.renderer.fmt_small_center, 44.0);
            let gap = 5.0;
            let icon_w = 17.5; // body (15.0) + nub gap (0.5) + nub (2.0)
            let group_w = pct_w + gap + icon_w;
            let group_left = (r.left + r.right) * 0.5 - group_w * 0.5;

            let txt_r = rect(group_left, r.top, group_left + pct_w, r.bottom);
            self.renderer.draw_text(
                &pct_txt,
                &self.renderer.fmt_small_center,
                txt_r,
                self.ink(0.92),
            );
            let body_left = group_left + pct_w + gap;
            let cy = (r.top + r.bottom) * 0.5;
            let body = rect(body_left, cy - 4.5, body_left + 15.0, cy + 4.5);
            self.renderer.stroke_rr(body, 2.0, 1.25, col);
            self.renderer
                .fill_rr(rect(body.right + 0.5, cy - 1.8, body.right + 2.3, cy + 1.8), 0.7, col);
            let fill_w = (11.5 * (self.status.battery_percent as f32 / 100.0)).max(1.5);
            let fill_col = if self.status.charging {
                lerp_rgba(
                    rgba(0.40, 0.95, 0.58, 0.96),
                    rgba(0.10, 0.68, 0.34, 0.96),
                    self.light_t.pos,
                )
            } else if self.status.battery_percent <= 20 {
                rgba(0.96, 0.32, 0.34, 0.96)
            } else {
                col
            };
            self.renderer.fill_rr(
                rect(body.left + 1.7, cy - 2.6, body.left + 1.7 + fill_w, cy + 2.6),
                0.8,
                fill_col,
            );
        } else {
            let cx = (r.left + r.right) * 0.5;
            let cy = (r.top + r.bottom) * 0.5;
            self.renderer
                .stroke_rr(rect(cx - 5.5, cy - 5.5, cx + 5.5, cy + 5.5), 5.5, 1.4, col);
            self.renderer
                .draw_line(cx, cy - 6.5, cx, cy - 1.0, 1.6, col);
        }
    }

    fn draw_clock_btn(&self, r: D2D_RECT_F) {
        let text = format!("{}  {}", self.status.date_str, self.status.time_str);
        let shadow_a = 0.40 * (1.0 - self.light_t.pos).clamp(0.0, 1.0);
        if shadow_a > 0.02 {
            self.renderer.draw_text(
                &text,
                &self.renderer.fmt_small_center,
                rect(r.left, r.top + 0.8, r.right, r.bottom + 0.8),
                rgba(0.0, 0.0, 0.0, shadow_a),
            );
        }
        self.renderer.draw_text(
            &text,
            &self.renderer.fmt_small_center,
            r,
            self.ink(0.96),
        );
    }

    fn draw_show_desktop_btn(&self, r: D2D_RECT_F, hovered: bool) {
        let cy = (r.top + r.bottom) * 0.5;
        self.renderer.draw_line(
            r.left - 4.0,
            cy - 6.0,
            r.left - 4.0,
            cy + 6.0,
            1.0,
            self.ink(0.20),
        );
        let cx = (r.left + r.right) * 0.5;
        let col = self.ink(if hovered { 0.98 } else { 0.86 });
        self.renderer
            .stroke_rr(rect(cx - 6.5, cy - 4.6, cx + 6.5, cy + 4.6), 2.0, 1.25, col);
        self.renderer
            .draw_line(cx - 3.5, cy + 2.0, cx + 3.5, cy + 2.0, 1.35, col);
    }

    fn rect_to_screen(&self, r: D2D_RECT_F) -> RECT {
        let s = self.dpi / 96.0;
        RECT {
            left: self.mon_rect.left + (r.left * s).round() as i32,
            top: self.mon_rect.top + (r.top * s).round() as i32,
            right: self.mon_rect.left + (r.right * s).round() as i32,
            bottom: self.mon_rect.top + (r.bottom * s).round() as i32,
        }
    }

    fn anchor_cx_screen(&self, r: D2D_RECT_F) -> i32 {
        let s = self.dpi / 96.0;
        self.mon_rect.left + (((r.left + r.right) * 0.5) * s).round() as i32
    }

    fn dip_from_lparam(&self, lparam: LPARAM) -> (f32, f32) {
        let px = (lparam.0 & 0xFFFF) as i16 as f32;
        let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
        let s = 96.0 / self.dpi;
        (px * s, py * s)
    }

    fn on_mouse_move(&mut self, x: f32, y: f32) {
        if !self.tracking_leave {
            self.tracking_leave = true;
            unsafe {
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: self.hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
            }
        }
        let next = self.hit_test(x, y);
        if next != self.hover {
            self.hover = next;
            self.start_anim_timer();
        }
    }

    fn on_mouse_leave(&mut self) {
        self.tracking_leave = false;
        if self.hover.is_some() {
            self.hover = None;
            self.start_anim_timer();
        }
    }

    fn on_lbutton_down(&mut self, x: f32, y: f32) {
        if let Some(TopHit::PinnedTray(idx)) = self.hit_test(x, y) {
            if let Some(item) = self.pinned_tray_icons.get(idx).cloned() {
                let is_dbl = self
                    .last_tray_click
                    .map(|(prev_id, t)| prev_id == item.id && t.elapsed().as_millis() <= 420)
                    .unwrap_or(false);
                self.last_tray_click = if is_dbl {
                    None
                } else {
                    Some((item.id, Instant::now()))
                };
                let layout = self.compute_layout();
                let anchor = layout
                    .pinned_trays
                    .get(idx)
                    .map(|&r| self.rect_to_screen(r))
                    .unwrap_or_default();
                self.push_action(TopBarAction::PinnedTrayMouse {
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

    fn on_lbutton_up(&mut self, x: f32, y: f32) {
        let layout = self.compute_layout();
        let bottom_y = self.bar_bottom_screen_y();
        match self.hit_test(x, y) {
            Some(TopHit::Logo) => self.push_action(TopBarAction::OpenWindowsSettings),
            Some(TopHit::PerfMonitor) => self.push_action(TopBarAction::OpenTaskManager),
            Some(TopHit::Media) => {
                if let Some(mr) = layout.media_pill {
                    self.push_action(TopBarAction::OpenFlyout {
                        kind: FlyoutKind::Media,
                        anchor_screen_cx: self.anchor_cx_screen(mr),
                        bar_bottom_screen_y: bottom_y,
                        mon_rect: self.mon_rect,
                        dpi: self.dpi,
                    });
                }
            }
            Some(TopHit::Update) => {
                if let Some(ur) = layout.update_btn {
                    self.push_action(TopBarAction::OpenUpdatePanel {
                        anchor_screen_cx: self.anchor_cx_screen(ur),
                        bar_bottom_screen_y: bottom_y,
                        mon_rect: self.mon_rect,
                        dpi: self.dpi,
                    });
                }
            }
            Some(TopHit::TrayToggle) => self.push_action(TopBarAction::OpenFlyout {
                kind: FlyoutKind::Tray,
                anchor_screen_cx: self.anchor_cx_screen(layout.tray_btn),
                bar_bottom_screen_y: bottom_y,
                mon_rect: self.mon_rect,
                dpi: self.dpi,
            }),
            Some(TopHit::PinnedTray(idx)) => {
                if let Some(item) = self.pinned_tray_icons.get(idx).cloned() {
                    let anchor = layout
                        .pinned_trays
                        .get(idx)
                        .map(|&r| self.rect_to_screen(r))
                        .unwrap_or_default();
                    self.push_action(TopBarAction::PinnedTrayMouse {
                        id: item.id,
                        ev: TrayMouseEvent::LeftUp,
                        anchor,
                    });
                }
            }
            Some(TopHit::KeepAwake) => self.push_action(TopBarAction::ToggleKeepAwake),
            Some(TopHit::DoNotDisturb) => self.push_action(TopBarAction::ToggleDoNotDisturb),
            Some(TopHit::Bluetooth) => self.push_action(TopBarAction::OpenFlyout {
                kind: FlyoutKind::Bluetooth,
                anchor_screen_cx: self.anchor_cx_screen(layout.bt_btn),
                bar_bottom_screen_y: bottom_y,
                mon_rect: self.mon_rect,
                dpi: self.dpi,
            }),
            Some(TopHit::Network) => self.push_action(TopBarAction::OpenFlyout {
                kind: FlyoutKind::Network,
                anchor_screen_cx: self.anchor_cx_screen(layout.net_btn),
                bar_bottom_screen_y: bottom_y,
                mon_rect: self.mon_rect,
                dpi: self.dpi,
            }),
            Some(TopHit::Brightness) => {
                if let Some(br) = layout.bright_btn {
                    self.push_action(TopBarAction::OpenFlyout {
                        kind: FlyoutKind::Brightness,
                        anchor_screen_cx: self.anchor_cx_screen(br),
                        bar_bottom_screen_y: bottom_y,
                        mon_rect: self.mon_rect,
                        dpi: self.dpi,
                    });
                }
            }
            Some(TopHit::Volume) => self.push_action(TopBarAction::OpenFlyout {
                kind: FlyoutKind::Volume,
                anchor_screen_cx: self.anchor_cx_screen(layout.vol_btn),
                bar_bottom_screen_y: bottom_y,
                mon_rect: self.mon_rect,
                dpi: self.dpi,
            }),
            Some(TopHit::Battery) => self.push_action(TopBarAction::OpenFlyout {
                kind: FlyoutKind::Battery,
                anchor_screen_cx: self.anchor_cx_screen(layout.bat_btn),
                bar_bottom_screen_y: bottom_y,
                mon_rect: self.mon_rect,
                dpi: self.dpi,
            }),
            Some(TopHit::Clock) => self.push_action(TopBarAction::OpenFlyout {
                kind: FlyoutKind::Clock,
                anchor_screen_cx: self.anchor_cx_screen(layout.clock_btn),
                bar_bottom_screen_y: bottom_y,
                mon_rect: self.mon_rect,
                dpi: self.dpi,
            }),
            Some(TopHit::ShowDesktop) => self.push_action(TopBarAction::ShowDesktop),
            _ => {}
        }
    }

    fn on_rbutton_down(&mut self, x: f32, y: f32) {
        if let Some(TopHit::PinnedTray(idx)) = self.hit_test(x, y) {
            if let Some(item) = self.pinned_tray_icons.get(idx).cloned() {
                let layout = self.compute_layout();
                let anchor = layout
                    .pinned_trays
                    .get(idx)
                    .map(|&r| self.rect_to_screen(r))
                    .unwrap_or_default();
                self.push_action(TopBarAction::PinnedTrayMouse {
                    id: item.id,
                    ev: TrayMouseEvent::RightDown,
                    anchor,
                });
            }
        }
    }

    fn on_rbutton_up(&mut self, x: f32, y: f32) {
        if self.hit_test(x, y) == Some(TopHit::Update) {
            if let UpdatePhase::Available { version, .. } = &self.update_snap.phase {
                let ver = version.clone();
                self.dismissed_update_version = Some(ver.clone());
                self.hover = None;
                self.render_frame();
                self.push_action(TopBarAction::DismissUpdateBadge { version: ver });
            }
            return;
        }
        if self.hit_test(x, y) == Some(TopHit::Media) {
            self.push_action(TopBarAction::MediaTogglePlayPause);
            return;
        }
        if let Some(TopHit::PinnedTray(idx)) = self.hit_test(x, y) {
            if let Some(item) = self.pinned_tray_icons.get(idx).cloned() {
                let layout = self.compute_layout();
                let anchor = layout
                    .pinned_trays
                    .get(idx)
                    .map(|&r| self.rect_to_screen(r))
                    .unwrap_or_default();
                self.push_action(TopBarAction::PinnedTrayMouse {
                    id: item.id,
                    ev: TrayMouseEvent::RightUp,
                    anchor,
                });
                return;
            }
        }
        self.push_action(TopBarAction::OpenContextMenu {
            active_app_label: self.active_app_label.clone(),
            active_exe_lower: self.active_exe_lower.clone(),
            mon_rect: self.mon_rect,
            dpi: self.dpi,
        });
    }

    fn on_mbutton_up(&mut self, x: f32, y: f32) {
        match self.hit_test(x, y) {
            Some(TopHit::PinnedTray(idx)) => {
                if let Some(pin_key) = self.pinned_tray_icons.get(idx).map(|it| it.pin_key.clone())
                {
                    self.push_action(TopBarAction::UnpinTray { pin_key });
                }
            }
            Some(TopHit::Volume) => self.push_action(TopBarAction::ToggleMute),
            Some(TopHit::Media) => self.push_action(TopBarAction::MediaTogglePlayPause),
            _ => {}
        }
    }

    fn on_mouse_wheel(&mut self, delta: i16) {
        match self.hover {
            Some(TopHit::Volume) => self.push_action(TopBarAction::VolumeWheel { delta }),
            Some(TopHit::Brightness) => self.push_action(TopBarAction::BrightnessWheel { delta }),
            _ => {}
        }
    }
}

unsafe extern "system" fn top_bar_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_CLOSE | WM_DESTROY => return LRESULT(0),
        WM_APPBAR_CALLBACK
        | WM_DWMCOMPOSITIONCHANGED
        | 0x02E0
        | WM_VSYNC_TICK
        | WM_TIMER
        | WM_PAINT
        | WM_MOUSEMOVE
        | WM_MOUSELEAVE
        | WM_LBUTTONDOWN
        | WM_LBUTTONUP
        | WM_RBUTTONDOWN
        | WM_RBUTTONUP
        | WM_MBUTTONUP
        | WM_MOUSEWHEEL
        | WM_SETCURSOR => {}
        _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
    }

    if let Some(rc) = crate::win32_util::clone_wnd_rc::<TopMenuBarInner>(hwnd) {
        let Ok(mut bar) = rc.try_borrow_mut() else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        match msg {
            WM_APPBAR_CALLBACK => {
                match wparam.0 as u32 {
                    ABN_POSCHANGED => {
                        bar.set_appbar_pos();
                    }
                    ABN_FULLSCREENAPP => {
                        bar.push_action(TopBarAction::AppBarFullscreenPing);
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_DWMCOMPOSITIONCHANGED => {
                let light = bar.light_theme;
                drop(bar);
                apply_dwm_topbar_glass(hwnd, light);
                return LRESULT(0);
            }
            0x02E0 /* WM_DPICHANGED */ => {
                bar.push_action(TopBarAction::DisplayChanged);
                return LRESULT(0);
            }
            WM_VSYNC_TICK => {
                let matched = bar
                    .vsync
                    .as_ref()
                    .map(|sub| sub.ack_msg(wparam))
                    .unwrap_or(false);
                if matched {
                    bar.tick_animation();
                }
                return LRESULT(0);
            }
            WM_TIMER => {
                if wparam.0 == TOP_ANIM_TIMER {
                    bar.tick_animation();
                }
                return LRESULT(0);
            }
            WM_PAINT => {
                let _ = ValidateRect(hwnd, None);
                bar.render_frame();
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                let (x, y) = bar.dip_from_lparam(lparam);
                bar.on_mouse_move(x, y);
                return LRESULT(0);
            }
            WM_MOUSELEAVE => {
                bar.on_mouse_leave();
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                let (x, y) = bar.dip_from_lparam(lparam);
                bar.on_lbutton_down(x, y);
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                let (x, y) = bar.dip_from_lparam(lparam);
                bar.on_lbutton_up(x, y);
                return LRESULT(0);
            }
            WM_RBUTTONDOWN => {
                let (x, y) = bar.dip_from_lparam(lparam);
                bar.on_rbutton_down(x, y);
                return LRESULT(0);
            }
            WM_RBUTTONUP => {
                let (x, y) = bar.dip_from_lparam(lparam);
                bar.on_rbutton_up(x, y);
                return LRESULT(0);
            }
            WM_MBUTTONUP => {
                let (x, y) = bar.dip_from_lparam(lparam);
                bar.on_mbutton_up(x, y);
                return LRESULT(0);
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
                bar.on_mouse_wheel(delta);
                return LRESULT(0);
            }
            WM_SETCURSOR => {
                let cid = if bar.hover.is_some() {
                    IDC_HAND
                } else {
                    IDC_ARROW
                };
                if let Ok(h) = LoadCursorW(None, cid) {
                    SetCursor(h);
                }
                return LRESULT(1);
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Applies genuine Windows 11 DWM real-time Acrylic transparent blur (zero screenshots, edge-to-edge
/// borderless top strip without DWM non-client frame artifacts, remains translucent even when unfocused!).
fn apply_dwm_topbar_glass(hwnd: HWND, light: bool) {
    unsafe {
        let dark: i32 = if light { 0 } else { 1 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        let corner = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            &corner as *const _ as *const _,
            std::mem::size_of_val(&corner) as u32,
        );
        let border_none: u32 = 0xFFFF_FFFE; // DWMWA_COLOR_NONE
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border_none as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );

        // Dark mode: airy 16% crystal obsidian (0x28_BBGGRR)
        // Light mode: frosted pearl glass (0x84_F6F4F0 -> clean dark-ink contrast over white webpages/bright wallpapers)
        let mut policy = AccentPolicy {
            accent_state: 4,
            accent_flags: 2,
            gradient_color: if light { 0x84F6_F4F0 } else { 0x2816_120E },
            animation_id: 0,
        };
        let mut data = WindowCompositionAttribData {
            attrib: 19,
            pv_data: &mut policy as *mut AccentPolicy as *mut std::ffi::c_void,
            cb_data: std::mem::size_of::<AccentPolicy>(),
        };
        let _ = SetWindowCompositionAttribute(hwnd, &mut data);
    }
}

/// Top-edge summon strip during fullscreen video / browser F11 (extreme top 3px of monitor).
fn point_in_top_trigger_strip(pt: POINT, mon_rect: RECT) -> bool {
    pt.x >= mon_rect.left
        && pt.x <= mon_rect.right
        && pt.y >= mon_rect.top - 2
        && pt.y <= mon_rect.top + 2
}

/// Keep-alive zone for the revealed Top Menu Bar in fullscreen (strict superset of trigger strip
/// covering the full bar height + generous 28 DIP downward cushion -> zero show/hide twitching!).
fn point_in_top_keep_alive_zone(pt: POINT, mon_rect: RECT, bar_height_px: i32, dpi: f32) -> bool {
    let cushion_px = (28.0 * (dpi / 96.0)).round() as i32;
    pt.x >= mon_rect.left
        && pt.x <= mon_rect.right
        && pt.y >= mon_rect.top - 2
        && pt.y <= mon_rect.top + bar_height_px + cushion_px
}

/// Maps an `UpdateSnapshot` + optional dismissed version into a concise TopBar pill label,
/// green/ready flag, and optional download progress `[0.0..=1.0]`.
fn update_pill_spec_for(
    snap: &UpdateSnapshot,
    dismissed_version: Option<&str>,
) -> Option<(String, bool, Option<f32>)> {
    match &snap.phase {
        UpdatePhase::Available { version, .. } => {
            if dismissed_version == Some(version.as_str()) {
                return None;
            }
            Some((format!("新版本 v{}", version), false, None))
        }
        UpdatePhase::Downloading {
            downloaded, total, ..
        } => {
            let frac = snap.download_fraction();
            let label = if *total > 0 {
                let pct = ((*downloaded as f64 / *total as f64) * 100.0)
                    .round()
                    .clamp(0.0, 100.0) as u32;
                format!("更新 {}%", pct)
            } else {
                "下载更新中".to_string()
            };
            Some((label, false, frac))
        }
        UpdatePhase::ReadyToInstall { version, .. } => {
            Some((format!("安装 v{}", version), true, None))
        }
        UpdatePhase::Installing { .. } => Some(("安装中...".to_string(), true, None)),
        UpdatePhase::Idle
        | UpdatePhase::Checking
        | UpdatePhase::UpToDate
        | UpdatePhase::Error(_) => None,
    }
}

/// Places the NetEase / QQ Music live lyric capsule cleanly in the exact horizontal CENTER
/// between the left zone (App Name / Perf Monitor) and the right zone (Tray chevron).
fn place_center_lyrics(
    bar_w: f32,
    top: f32,
    bot: f32,
    left_zone_right: f32,
    tray_left: f32,
    lyric_desired_w: Option<f32>,
) -> Option<D2D_RECT_F> {
    let left_bound = left_zone_right + 14.0;
    let right_bound = tray_left - 10.0;
    let avail_w = (right_bound - left_bound).max(0.0);
    let desired_w = lyric_desired_w?;
    if avail_w < 72.0 {
        return None;
    }
    let mw = desired_w.min(avail_w);
    let ml = (bar_w * 0.5 - mw * 0.5).clamp(left_bound, (right_bound - mw).max(left_bound));
    Some(rect(ml, top, ml + mw, bot))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn places_lyrics_in_exact_center_without_colliding_with_left_or_tray() {
        let mp = place_center_lyrics(1707.0, 4.0, 26.0, 420.0, 1260.0, Some(300.0))
            .expect("lyrics visible");
        let center_x = (mp.left + mp.right) * 0.5;
        assert!((center_x - 853.5).abs() < 0.5);
        assert!(mp.left >= 434.0);
        assert!(mp.right <= 1250.0);
    }

    #[test]
    fn top_trigger_strip_is_strict_subset_of_keep_alive_zone() {
        let mon = RECT {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1600,
        };
        let bar_h = 45;
        let dpi = 144.0;
        for x in [0, 100, 640, 1280, 2000, 2559] {
            for y in [0, 1, 2] {
                let pt = POINT { x, y };
                assert!(point_in_top_trigger_strip(pt, mon));
                assert!(point_in_top_keep_alive_zone(pt, mon, bar_h, dpi));
            }
        }
        assert!(point_in_top_keep_alive_zone(POINT { x: 1280, y: 60 }, mon, bar_h, dpi));
        assert!(!point_in_top_keep_alive_zone(POINT { x: 1280, y: 120 }, mon, bar_h, dpi));
    }

    #[test]
    fn update_pill_spec_tracks_phases_and_respects_version_dismissal() {
        let mut snap = UpdateSnapshot::default();
        assert!(update_pill_spec_for(&snap, None).is_none());

        snap.phase = UpdatePhase::Available {
            version: "4.11.0".into(),
            asset_name: "DeskPad-Setup-4.11.0.exe".into(),
            download_url: "https://github.com/LukeNcCode/DeskPad/releases/download/v4.11.0/DeskPad-Setup-4.11.0.exe".into(),
            size_bytes: 3_300_000,
            via_node: "GitHub 直连".into(),
            sha256: None,
        };
        assert_eq!(
            update_pill_spec_for(&snap, None),
            Some(("新版本 v4.11.0".to_string(), false, None))
        );
        // Right-clicking dismisses only the dismissed version, never a newer release!
        assert!(update_pill_spec_for(&snap, Some("4.11.0")).is_none());
        assert!(update_pill_spec_for(&snap, Some("4.10.0")).is_some());

        // Downloading / ReadyToInstall always display even if Available was dismissed earlier
        snap.phase = UpdatePhase::Downloading {
            version: "4.11.0".into(),
            downloaded: 500,
            total: 1000,
            via_node: "GH-Proxy".into(),
        };
        let (lbl, is_green, frac) = update_pill_spec_for(&snap, Some("4.11.0")).unwrap();
        assert_eq!(lbl, "更新 50%");
        assert!(!is_green);
        assert!((frac.unwrap() - 0.5).abs() < 0.001);

        snap.phase = UpdatePhase::ReadyToInstall {
            version: "4.11.0".into(),
            installer_path: std::path::PathBuf::from("DeskPad-Setup-4.11.0.exe"),
            sha256: "a".repeat(64),
        };
        assert_eq!(
            update_pill_spec_for(&snap, Some("4.11.0")),
            Some(("安装 v4.11.0".to_string(), true, None))
        );
    }

    #[test]
    fn qa12_narrow_high_dpi_topbar_never_overlaps_app_name_and_tray() {
        let gpu = SharedGpuContext::new().expect("SharedGpuContext");
        for (mon_w, dpi) in [(1366, 192.0f32), (1280, 192.0f32)] {
            let mon = RECT {
                left: 0,
                top: 0,
                right: mon_w,
                bottom: 768,
            };
            let tb = TopMenuBar::create(&gpu, HWND::default(), mon, dpi, false, false, true, false)
                .expect("TopMenuBar::create");
            let mut inner = tb.inner.borrow_mut();
            inner.active_app_label = "Visual Studio Code".to_string();
            inner.status.has_battery = true;
            inner.status.battery_percent = 88;
            inner.brightness_available = true;
            inner.do_not_disturb = true;
            inner.keep_awake = true;
            inner.pinned_tray_icons = (0..6)
                .map(|i| TrayIconItem {
                    id: crate::tray_proxy::TrayIconId {
                        hwnd_raw: 0x100 + i as isize,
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

            let layout = inner.compute_layout();
            assert!(
                layout.app_name.right <= layout.tray_btn.left + 0.1,
                "{mon_w}@{dpi}: app_name.right ({:.1}) overlaps tray_btn.left ({:.1})",
                layout.app_name.right,
                layout.tray_btn.left
            );
            assert!(
                layout.tray_btn.left >= layout.logo.right,
                "{mon_w}@{dpi}: tray_btn.left ({:.1}) overlaps logo.right ({:.1})",
                layout.tray_btn.left,
                layout.logo.right
            );
            if let Some(first_pin) = layout.pinned_trays.first() {
                assert!(
                    layout.tray_btn.right <= first_pin.left + 0.1,
                    "{mon_w}@{dpi}: tray_btn overlaps first pinned tray"
                );
            }
        }
    }
}
