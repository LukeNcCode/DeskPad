mod input;
mod layout;
mod render;
#[cfg(test)]
mod tests;

use layout::*;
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

use crate::core::anim::{Spring1D, VsyncSubscription, WM_VSYNC_TICK};
use crate::platform::connectivity::ConnectivitySummary;
use crate::graphics::liquid_glass::{LiquidGlassRenderer, SharedGpuContext};
use crate::platform::media_control::MediaSnapshot;
use crate::core::perf_monitor::PerfSnapshot;
use crate::graphics::renderer::{point_in_rect, rect, rgba};
use crate::features::flyout::FlyoutKind;
use crate::platform::system_status::SystemStatus;
use crate::core::theme::lerp_rgba;
use crate::platform::tray_proxy::{TrayIconId, TrayIconItem, TrayMouseEvent};
use crate::features::updater::{UpdatePhase, UpdateSnapshot};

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
    crate::platform::system_status::enumerate_all_monitors()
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

            let owned_hwnd = crate::core::win32_util::OwnedHwnd::new(CreateWindowExW(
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
            crate::core::win32_util::bind_wnd_rc(hwnd, &inner);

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
            crate::core::win32_util::unbind_wnd_rc::<TopMenuBarInner>(self.hwnd);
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

    if let Some(rc) = crate::core::win32_util::clone_wnd_rc::<TopMenuBarInner>(hwnd) {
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
