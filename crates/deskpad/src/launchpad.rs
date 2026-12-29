use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITORINFO, MONITOR_DEFAULTTONEAREST, MonitorFromPoint, ValidateRect,
};
use windows::Win32::System::DataExchange::{
    AddClipboardFormatListener, GetClipboardOwner, RemoveClipboardFormatListener,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::Ime::{
    CFS_POINT, COMPOSITIONFORM, GCS_COMPSTR, GCS_RESULTSTR, ImmGetCompositionStringW,
    ImmGetContext, ImmReleaseContext, ImmSetCompositionWindow,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VIRTUAL_KEY, VK_BACK, VK_CONTROL, VK_DELETE,
    VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LEFT, VK_MENU, VK_NEXT, VK_PRIOR, VK_RETURN, VK_RIGHT,
    VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetCursorPos, HICON, HWND_TOPMOST, ICON_BIG, ICON_SMALL,
    IDC_ARROW, IDC_HAND, IDC_IBEAM, IMAGE_ICON, KillTimer, LR_DEFAULTCOLOR, LoadCursorW,
    LoadImageW, PostMessageW, PostQuitMessage, RegisterClassW, SC_MINIMIZE, SPI_SETDESKWALLPAPER,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOW, SendMessageW, SetCursor, SetTimer,
    SetWindowPos, ShowWindow, WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_CAPTURECHANGED, WM_CHAR,
    WM_CLOSE, WM_DESTROY, WM_DISPLAYCHANGE, WM_ENDSESSION, WM_ERASEBKGND, WM_IME_COMPOSITION,
    WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_QUERYENDSESSION, WM_RBUTTONUP,
    WM_SETCURSOR, WM_SETICON, WM_SETTINGCHANGE, WM_SYSCOMMAND, WM_TIMER, WNDCLASSW,
    WS_EX_APPWINDOW, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOPMOST, WS_POPUP,
};

use crate::anim::{self, Spring1D, VsyncSubscription, WM_VSYNC_TICK};
use crate::app_catalog::{self, AppsFolderEntry};
use crate::app_vault::{self, VaultState};
use crate::autostart;
use crate::clipboard_history::{ClipboardPanel, ClipboardStore, PendingPinImage};
use crate::config::AppConfig;
use crate::desktop_icons;
use crate::dock::LiquidGlassDock;
#[cfg(test)]
use crate::dock_config::DockConfig;
use crate::icon_loader::{self, IconPixels};
use crate::image_codec;
use crate::ipc::{
    self, IPC_WINDOW_CLASS, IPC_WINDOW_TITLE, WM_DESKPAD_APPS_INDEXED, WM_DESKPAD_COLLECT,
    WM_DESKPAD_PIN_IMAGE, WM_DESKPAD_QUIT, WM_DESKPAD_REFRESH, WM_DESKPAD_RESTORE,
    WM_DESKPAD_SHOW, WM_DESKPAD_START_SCREENSHOT, WM_DESKPAD_SYNC_CLIPBOARD_CFG, WM_DESKPAD_TOGGLE,
    WM_DESKPAD_TOGGLE_CLIPBOARD, WM_DESKPAD_TOGGLE_SPOTLIGHT,
};
use crate::liquid_glass::SharedGpuContext;
use crate::long_screenshot::WM_LONG_CAPTURE_FINISHED;
use crate::renderer::{mat_identity, point_in_rect, rect, rgba, Renderer};
use crate::screenshot::{ScreenshotManager, WM_PIN_CLOSE_ALL, WM_PIN_CLOSED, WM_SCREENSHOT_FINISHED};
use crate::search;
use crate::shortcuts::{self, AppShortcut, LaunchTarget};
use crate::spotlight::{SpotlightBar, WM_SPOTLIGHT_COMMAND};
use crate::spotlight_eval::SpotlightCommandId;
use crate::system_status;
use crate::wallpaper::{self, WallpaperPreview};
use crate::win32_util::{self, ComGuard, OwnedHwnd, bind_wnd_rc, clone_wnd_rc, unbind_wnd_rc};
use crate::window_tracker;

const OVERLAY_CLASS: PCWSTR = w!("DeskPad_Launchpad_Overlay_v1");
const WM_LAUNCHPAD_WALLPAPER_READY: u32 = WM_APP + 63;
const WM_LP_ICON_READY: u32 = WM_APP + 90;
const WM_LP_VAULT_DONE: u32 = WM_APP + 91;
const WM_CLIPBOARDUPDATE: u32 = 0x031D;
const CARET_TIMER_ID: usize = 2;
const STARTUP_WARMUP_TIMER_ID: usize = 3;
const LAUNCHPAD_PHASE_TIMER_ID: usize = 4;
const LAUNCHPAD_OPEN_SECS: f32 = 0.22;
const LAUNCHPAD_CLOSE_SECS: f32 = 0.16;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum VisibilityState {
    Hidden,
    Opening,
    Open,
    Closing,
}

#[derive(Debug, Clone)]
struct VisualSlot {
    x: Spring1D,
    y: Spring1D,
    scale: Spring1D,
    hover: Spring1D,
    initialized: bool,
}

impl Default for VisualSlot {
    fn default() -> Self {
        Self {
            x: Spring1D::new(0.0),
            y: Spring1D::new(0.0),
            scale: Spring1D::new(1.0),
            hover: Spring1D::new(0.0),
            initialized: false,
        }
    }
}

#[derive(Debug, Clone)]
struct DragState {
    item_id: String,
    start_x: f32,
    start_y: f32,
    cur_x: f32,
    cur_y: f32,
    grab_dx: f32,
    grab_dy: f32,
    active: bool,
    edge_since: Option<(i32, Instant)>,
}

#[derive(Debug, Clone)]
struct ContextMenu {
    x: f32,
    y: f32,
    width: f32,
    content_h: f32,
    visible_h: f32,
    scroll_y: f32,
    entries: Vec<MenuEntry>,
    hovered: Option<usize>,
}

const SHARED_PLACEHOLDER_KEY: &str = "__deskpad_shared_placeholder__";

#[derive(Debug, Clone)]
struct MenuEntry {
    label: String,
    checked: bool,
    separator_before: bool,
    action: MenuAction,
}

#[derive(Debug, Clone)]
enum MenuAction {
    CollectOrRestoreApps,
    ToggleAutoCollect,
    TogglePureWallpaper,
    ToggleDockEnabled,
    ToggleTopBarEnabled,
    ToggleDockAutoHide,
    ToggleDockOnDesktop,
    ToggleWinKeyLaunchpad,
    ToggleHideNativeTaskbar,
    OpenDesktopFolder,
    ToggleAutostart,
    SortByAffinity,
    RestoreHiddenItems,
    RefreshApps,
    QuitApp,
    LaunchItem(LaunchTarget, bool),
    RevealItem(PathBuf),
    PinToDock(PathBuf, String),
    UnpinFromDock(String),
    PinSystemApp(String),
    UnpinSystemApp(String),
    HideItem(String),
    UnhideItem(String),
}

#[derive(Debug, Clone, Copy)]
struct GridLayout {
    cols: usize,
    rows: usize,
    per_page: usize,
    cell_w: f32,
    cell_h: f32,
    icon_size: f32,
    grid_left: f32,
    grid_top: f32,
    search_rect: D2D_RECT_F,
    btn_folder: D2D_RECT_F,
    btn_settings: D2D_RECT_F,
    dots_y: f32,
}

pub struct LaunchpadApp {
    pub ipc_hwnd: HWND,
    pub overlay_hwnd: HWND,
    inner: Rc<RefCell<LaunchpadAppInner>>,
}

struct LaunchpadAppInner {
    ipc_hwnd: HWND,
    overlay_hwnd: HWND,
    vsync: Option<VsyncSubscription>,
    dock: Option<Box<LiquidGlassDock>>,
    spotlight: Option<Box<SpotlightBar>>,
    clipboard_panel: Option<Box<ClipboardPanel>>,
    screenshot: ScreenshotManager,
    renderer: Renderer,
    shared_gpu: SharedGpuContext,
    clipboard_store: Arc<Mutex<ClipboardStore>>,
    clipboard_listener_registered: bool,
    pending_pin_image: Arc<Mutex<Option<PendingPinImage>>>,
    config: AppConfig,
    vault_state: VaultState,
    vault_op_in_flight: Arc<AtomicBool>,
    pending_vault_state: Arc<Mutex<Option<VaultState>>>,
    items: Vec<AppShortcut>,
    /// Number of leading items in `self.items` that belong to the Launchpad main grid (`in_main_grid == true`).
    /// Trailing items `main_grid_count..` are indexed `shell:AppsFolder` / hidden items shown on search.
    main_grid_count: usize,
    apps_folder_cache: Vec<AppsFolderEntry>,
    apps_folder_pending: Arc<Mutex<Option<Vec<AppsFolderEntry>>>>,
    apps_folder_in_flight: Arc<AtomicBool>,
    last_catalog_scan: Instant,
    icon_cache: HashMap<String, IconPixels>,
    search_only_icon_ids: HashSet<String>,
    loading_search_icon_ids: HashSet<String>,
    icon_session_gen: u64,
    pending_search_icons: Arc<Mutex<Vec<(u64, String, Option<IconPixels>)>>>,
    visuals: HashMap<String, VisualSlot>,

    state: VisibilityState,
    phase_started_at: Instant,
    phase_from_alpha: f32,
    wallpaper_key: Option<String>,
    wallpaper_pending: Arc<Mutex<Option<WallpaperPreview>>>,
    wallpaper_in_flight: Arc<AtomicBool>,
    anim_timer_running: bool,
    needs_render: bool,
    last_render: Instant,
    last_frame: Instant,
    opened_at: Option<Instant>,
    last_deactivate_hide: Option<Instant>,
    pending_launch: Option<(LaunchTarget, bool)>,
    pending_web_url: Option<String>,
    pending_open_folder: bool,
    pending_vault_action: Option<bool>, // Some(true) = collect, Some(false) = restore

    // Search & IME
    query: String,
    ime_comp: String,
    pending_high_surrogate: Option<u16>,
    query_selected_all: bool,
    caret_visible: bool,
    filtered_indices: Vec<usize>,
    selected_idx: Option<usize>,

    // Pagination & Interaction
    current_page: usize,
    page_offset: Spring1D,
    wheel_accum_y: i32,
    wheel_accum_x: i32,
    last_wheel_at: Instant,
    hover_item_id: Option<String>,
    hover_toolbar: Option<u8>, // 1 = folder, 2 = settings, 3 = clear search
    hover_web_btn: Option<u8>, // 0 = main web search button, 1 = bing, 2 = baidu, 3 = google
    mouse_x: f32,
    mouse_y: f32,
    open_cursor_px: POINT,
    cursor_moved_since_open: bool,
    /// Double-buffered `FLIP_SEQUENTIAL` synchronization counter:
    /// `> 0` forces full-screen redraws until BOTH swapchain backbuffers match; once `0`,
    /// pure icon hover animations run via partial `Present1(pDirtyRects)` (~98% fewer pixels!).
    full_frames_remaining: u8,
    prev_dirty_tiles: Vec<usize>,
    pending_dirty_tiles: Vec<usize>,
    drag: Option<DragState>,
    menu: Option<ContextMenu>,

    // Deferred reload flag when shortcuts change while hidden
    dirty_shortcuts: bool,

    // Declared LAST so `vsync`, `dock`, `renderer`, and child windows drop strictly before `DestroyWindow`.
    _owned_overlay_hwnd: OwnedHwnd,
    _owned_ipc_hwnd: OwnedHwnd,
}

impl LaunchpadApp {
    pub fn create(defer_launchpad_load: bool) -> windows::core::Result<Box<Self>> {
        Self::create_internal(None, defer_launchpad_load)
    }

    #[cfg(test)]
    pub fn create_for_test(
        dock_cfg: DockConfig,
        defer_launchpad_load: bool,
    ) -> windows::core::Result<Box<Self>> {
        Self::create_internal(Some(dock_cfg), defer_launchpad_load)
    }

    #[cfg(test)]
    pub fn with_dock<R>(&self, f: impl FnOnce(Option<&LiquidGlassDock>) -> R) -> R {
        let g = self.inner.borrow();
        f(g.dock.as_deref())
    }

    pub fn open(&mut self) {
        if let Ok(mut app) = self.inner.try_borrow_mut() {
            app.open();
        }
    }

    pub fn handle_collect_apps(&mut self) {
        if let Ok(mut app) = self.inner.try_borrow_mut() {
            app.handle_collect_apps();
        }
    }

    pub fn handle_restore_apps(&mut self) {
        if let Ok(mut app) = self.inner.try_borrow_mut() {
            app.handle_restore_apps();
        }
    }

    fn create_internal(
        override_dock_cfg: Option<crate::dock_config::DockConfig>,
        defer_launchpad_load: bool,
    ) -> windows::core::Result<Box<Self>> {
        unsafe {
            let hinst = GetModuleHandleW(None)?;

            // Register hidden IPC window class
            let ipc_wc = WNDCLASSW {
                lpfnWndProc: Some(ipc_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: IPC_WINDOW_CLASS,
                ..Default::default()
            };
            RegisterClassW(&ipc_wc);

            // Load embedded sapphire 3x3 DeskPad icon resource (#1 from deskpad.rc)
            let icon_big = LoadImageW(
                hinst,
                PCWSTR(1 as *const u16),
                IMAGE_ICON,
                48,
                48,
                LR_DEFAULTCOLOR,
            )
            .ok()
            .map(|h| HICON(h.0))
            .unwrap_or_default();
            let icon_small = LoadImageW(
                hinst,
                PCWSTR(1 as *const u16),
                IMAGE_ICON,
                16,
                16,
                LR_DEFAULTCOLOR,
            )
            .ok()
            .map(|h| HICON(h.0))
            .unwrap_or(icon_big);

            // Register fullscreen overlay window class (uses WS_EX_APPWINDOW only while open,
            // merges with pinned Taskbar icon, and vanishes cleanly when hidden)
            let ov_wc = WNDCLASSW {
                lpfnWndProc: Some(overlay_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: OVERLAY_CLASS,
                hIcon: icon_big,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            };
            RegisterClassW(&ov_wc);

            let owned_ipc_hwnd = OwnedHwnd::new(CreateWindowExW(
                Default::default(),
                IPC_WINDOW_CLASS,
                IPC_WINDOW_TITLE,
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
            let ipc_hwnd = owned_ipc_hwnd.raw();
            ipc::allow_uipi_messages(ipc_hwnd);

            let owned_overlay_hwnd = OwnedHwnd::new(CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_APPWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                OVERLAY_CLASS,
                w!("DeskPad 启动台"),
                WS_POPUP,
                0,
                0,
                1280,
                720,
                None,
                None,
                hinst,
                None,
            )?);
            let overlay_hwnd = owned_overlay_hwnd.raw();
            let corner = DWMWCP_DONOTROUND;
            let _ = DwmSetWindowAttribute(
                overlay_hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const _ as *const _,
                std::mem::size_of_val(&corner) as u32,
            );
            let border_none: u32 = 0xFFFF_FFFE; // DWMWA_COLOR_NONE
            let _ = DwmSetWindowAttribute(
                overlay_hwnd,
                DWMWA_BORDER_COLOR,
                &border_none as *const u32 as *const _,
                std::mem::size_of::<u32>() as u32,
            );
            if !icon_big.is_invalid() {
                SendMessageW(
                    overlay_hwnd,
                    WM_SETICON,
                    WPARAM(ICON_BIG as usize),
                    LPARAM(icon_big.0 as isize),
                );
            }
            if !icon_small.is_invalid() {
                SendMessageW(
                    overlay_hwnd,
                    WM_SETICON,
                    WPARAM(ICON_SMALL as usize),
                    LPARAM(icon_small.0 as isize),
                );
            }

            // Create ONE shared D3D11 + Direct2D + DirectComposition + DirectWrite GPU device for the
            // entire process (Dock + TopBar + Flyout + ContextMenu + Launchpad) -> eliminates 4x cold
            // GPU driver startups on reboot!
            let shared_gpu = SharedGpuContext::new()?;

            let is_test_mode = override_dock_cfg.is_some();
            // Bring up TopMenuBar + LiquidGlassDock FIRST so the user sees them immediately at boot!
            let dock = match override_dock_cfg {
                Some(cfg) => {
                    LiquidGlassDock::create_with_config(ipc_hwnd, &shared_gpu, cfg, false).ok()
                }
                None => LiquidGlassDock::create(ipc_hwnd, &shared_gpu).ok(),
            };

            let init_cover_top = dock
                .as_ref()
                .map(|d| d.is_top_bar_active())
                .unwrap_or(false);
            let (init_rect, init_dpi) = target_monitor_launch_rect(init_cover_top);
            let init_w = (init_rect.right - init_rect.left).max(320) as u32;
            let init_h = (init_rect.bottom - init_rect.top).max(240) as u32;
            let _ = SetWindowPos(
                overlay_hwnd,
                None,
                init_rect.left,
                init_rect.top,
                init_w as i32,
                init_h as i32,
                SWP_NOACTIVATE | windows::Win32::UI::WindowsAndMessaging::SWP_NOZORDER,
            );
            let mut renderer =
                Renderer::new_with_shared(&shared_gpu, overlay_hwnd, init_w, init_h, init_dpi)?;
            let shared_placeholder = icon_loader::make_fallback_icon(64);
            let _ = renderer.ensure_icon(SHARED_PLACEHOLDER_KEY, &shared_placeholder);
            let config = AppConfig::load();
            let vault_state = VaultState::load();
            let init_clip_days = dock
                .as_ref()
                .map(|d| d.config_snapshot().clipboard_retention_days)
                .unwrap_or(7);
            let clipboard_store = Arc::new(Mutex::new(ClipboardStore::load_default(init_clip_days)));
            let pending_pin_image = Arc::new(Mutex::new(None));
            let screenshot = ScreenshotManager::new(ipc_hwnd, shared_gpu.clone());
            let clipboard_listener_registered = if !is_test_mode {
                AddClipboardFormatListener(ipc_hwnd).is_ok()
            } else {
                false
            };

            let inner = Rc::new(RefCell::new(LaunchpadAppInner {
                ipc_hwnd,
                overlay_hwnd,
                vsync: None,
                dock,
                spotlight: None,
                clipboard_panel: None,
                screenshot,
                renderer,
                shared_gpu,
                clipboard_store,
                clipboard_listener_registered,
                pending_pin_image,
                config,
                vault_state,
                vault_op_in_flight: Arc::new(AtomicBool::new(false)),
                pending_vault_state: Arc::new(Mutex::new(None)),
                items: Vec::new(),
                main_grid_count: 0,
                apps_folder_cache: Vec::new(),
                apps_folder_pending: Arc::new(Mutex::new(None)),
                apps_folder_in_flight: Arc::new(AtomicBool::new(false)),
                last_catalog_scan: Instant::now() - Duration::from_secs(600),
                icon_cache: HashMap::new(),
                search_only_icon_ids: HashSet::new(),
                loading_search_icon_ids: HashSet::new(),
                icon_session_gen: 1,
                pending_search_icons: Arc::new(Mutex::new(Vec::new())),
                visuals: HashMap::new(),
                state: VisibilityState::Hidden,
                phase_started_at: Instant::now(),
                phase_from_alpha: 0.0,
                wallpaper_key: None,
                wallpaper_pending: Arc::new(Mutex::new(None)),
                wallpaper_in_flight: Arc::new(AtomicBool::new(false)),
                anim_timer_running: false,
                needs_render: false,
                last_render: Instant::now() - Duration::from_secs(1),
                last_frame: Instant::now(),
                opened_at: None,
                last_deactivate_hide: None,
                pending_launch: None,
                pending_web_url: None,
                pending_open_folder: false,
                pending_vault_action: None,
                query: String::new(),
                ime_comp: String::new(),
                pending_high_surrogate: None,
                query_selected_all: false,
                caret_visible: true,
                filtered_indices: Vec::new(),
                selected_idx: None,
                current_page: 0,
                page_offset: Spring1D::new(0.0),
                wheel_accum_y: 0,
                wheel_accum_x: 0,
                last_wheel_at: Instant::now() - Duration::from_secs(10),
                hover_item_id: None,
                hover_toolbar: None,
                hover_web_btn: None,
                mouse_x: -1000.0,
                mouse_y: -1000.0,
                open_cursor_px: POINT::default(),
                cursor_moved_since_open: false,
                full_frames_remaining: 2,
                prev_dirty_tiles: Vec::new(),
                pending_dirty_tiles: Vec::new(),
                drag: None,
                menu: None,
                dirty_shortcuts: false,
                _owned_overlay_hwnd: owned_overlay_hwnd,
                _owned_ipc_hwnd: owned_ipc_hwnd,
            }));

            bind_wnd_rc(ipc_hwnd, &inner);
            bind_wnd_rc(overlay_hwnd, &inner);

            if defer_launchpad_load {
                // Silent logon startup: DO NOT block TopBar/Dock first paint with cold-disk icon
                // or wallpaper loads! Defer Launchpad warmup until TopBar & Dock are already live.
                inner.borrow_mut().dirty_shortcuts = true;
                let _ = SetTimer(ipc_hwnd, STARTUP_WARMUP_TIMER_ID, 800, None);
            } else {
                let mut app = inner.borrow_mut();
                app.reload_shortcuts();
                app.trigger_apps_folder_refresh();
                app.spawn_wallpaper_refresh(false);
            }
            Ok(Box::new(Self {
                ipc_hwnd,
                overlay_hwnd,
                inner,
            }))
        }
    }
}

impl Drop for LaunchpadApp {
    fn drop(&mut self) {
        if let Ok(mut app) = self.inner.try_borrow_mut() {
            app.stop_timers();
            unsafe {
                let _ = KillTimer(app.ipc_hwnd, STARTUP_WARMUP_TIMER_ID);
            }
            app.spotlight = None;
            app.clipboard_panel = None;
            app.screenshot.close_all_pins();
            app.restore_dock_on_exit();
            app.dock = None;
            unsafe {
                if app.clipboard_listener_registered && !app.ipc_hwnd.is_invalid() {
                    let _ = RemoveClipboardFormatListener(app.ipc_hwnd);
                    app.clipboard_listener_registered = false;
                }
            }
        }
        unsafe {
            unbind_wnd_rc::<LaunchpadAppInner>(self.overlay_hwnd);
            unbind_wnd_rc::<LaunchpadAppInner>(self.ipc_hwnd);
        }
    }
}

impl LaunchpadAppInner {

    pub fn trigger_apps_folder_refresh(&self) {
        app_catalog::spawn_apps_folder_refresh(
            self.ipc_hwnd,
            Arc::clone(&self.apps_folder_pending),
            Arc::clone(&self.apps_folder_in_flight),
        );
    }

    pub fn consume_apps_folder_refresh(&mut self) {
        let ready = self
            .apps_folder_pending
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        if let Some(entries) = ready {
            let changed = entries.len() != self.apps_folder_cache.len()
                || entries.iter().zip(self.apps_folder_cache.iter()).any(|(a, b)| {
                    a.id != b.id
                        || a.name != b.name
                        || a.aumid != b.aumid
                        || a.target_path != b.target_path
                });
            self.apps_folder_cache = entries;
            self.last_catalog_scan = Instant::now();
            if !changed {
                // Catalog is 100% unchanged: skip expensive reload_shortcuts() completely!
                return;
            }
            // NEVER run synchronous shortcut/icon reload mid-animation (causes visible frame drops!)
            if matches!(self.state, VisibilityState::Opening | VisibilityState::Closing) {
                self.dirty_shortcuts = true;
                return;
            }
            self.reload_shortcuts();
            if self.state != VisibilityState::Hidden {
                self.render_frame();
            }
        }
    }

    pub fn reload_shortcuts(&mut self) {
        let desktop = shortcuts::scan_desktop_shortcuts();
        let all = shortcuts::merge_launchpad_catalog(
            desktop,
            &self.apps_folder_cache,
            &self.config.pinned_system_apps,
            &self.config.hidden_items,
        );
        let mut main_items: Vec<AppShortcut> = Vec::with_capacity(all.len());
        let mut search_only: Vec<AppShortcut> = Vec::new();
        for it in all {
            if it.in_main_grid {
                main_items.push(it);
            } else {
                search_only.push(it);
            }
        }

        // Main grid sorted by smart category affinity (or custom drag order with affinity insertion)
        self.config.apply_affinity_order(
            &mut main_items,
            |it| it.id.as_str(),
            |it| it.name.as_str(),
            |it| it.affinity,
        );
        // Search-only system/store apps sorted by affinity as well
        search_only.sort_by(|a, b| {
            a.affinity
                .cmp(&b.affinity)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });

        self.main_grid_count = main_items.len();
        main_items.extend(search_only);
        let items = main_items;

        // Retain already-decoded icons; eagerly decode ONLY main-grid icons (keep search-only
        // AppsFolder icons lazy so startup stays instant and idle RAM stays minimal!)
        let mut new_cache = HashMap::with_capacity(self.main_grid_count.max(16));
        for item in &items {
            if let Some(existing) = self.icon_cache.remove(&item.id) {
                new_cache.insert(item.id.clone(), existing);
            } else if item.in_main_grid {
                let px = icon_loader::load_app_icon(&item.target, &item.icon_source);
                new_cache.insert(item.id.clone(), px);
            }
        }
        self.icon_cache = new_cache;
        self.items = items;

        // Retain already-uploaded GPU textures for still-cached items
        let valid_ids: std::collections::HashSet<&str> =
            self.icon_cache.keys().map(String::as_str).collect();
        self.renderer
            .retain_icons(|id| id == SHARED_PLACEHOLDER_KEY || valid_ids.contains(id));
        for (id, px) in &self.icon_cache {
            let _ = self.renderer.ensure_icon(id, px);
        }

        // Remove stale visual slots
        self.visuals
            .retain(|id, _| self.items.iter().any(|it| &it.id == id));

        self.rebuild_filter_preserving_selection();
        self.dirty_shortcuts = false;
        self.mark_full_redraw();
    }

    /// Forces full-frame synchronization across both `FLIP_SEQUENTIAL` swapchain backbuffers
    /// before resuming partial dirty-rect hover compositing.
    fn mark_full_redraw(&mut self) {
        self.full_frames_remaining = 2;
        self.prev_dirty_tiles.clear();
        self.pending_dirty_tiles.clear();
    }

    /// Lazily decodes & uploads icons for currently visible search results (plus adjacent 1 page
    /// so spring page transitions never show blank gaps) asynchronously on a background STA worker.
    fn ensure_visible_icons_loaded(&mut self) {
        let layout = self.compute_layout();
        let per_page = layout.per_page.max(1);
        let total_pages = self.total_pages(&layout);
        let p_min = self.current_page.saturating_sub(1);
        let p_max = (self.current_page + 1).min(total_pages.saturating_sub(1));
        let start = p_min
            .saturating_mul(per_page)
            .min(self.filtered_indices.len());
        let end = (p_max + 1)
            .saturating_mul(per_page)
            .min(self.filtered_indices.len());
        let indices: Vec<usize> = self.filtered_indices[start..end].to_vec();
        let mut jobs: Vec<(String, LaunchTarget, shortcuts::IconSource)> = Vec::new();
        for item_idx in indices {
            let Some(item) = self.items.get(item_idx) else {
                continue;
            };
            if !self.icon_cache.contains_key(&item.id)
                && self.loading_search_icon_ids.insert(item.id.clone())
            {
                let fallback = icon_loader::make_fallback_icon(64);
                let _ = self.renderer.ensure_icon(&item.id, &fallback);
                self.icon_cache.insert(item.id.clone(), fallback);
                if !item.in_main_grid {
                    self.search_only_icon_ids.insert(item.id.clone());
                }
                jobs.push((
                    item.id.clone(),
                    item.target.clone(),
                    item.icon_source.clone(),
                ));
            }
        }
        if jobs.is_empty() {
            return;
        }
        let session_gen = self.icon_session_gen;
        let slot = Arc::clone(&self.pending_search_icons);
        let overlay_raw = self.overlay_hwnd.0 as isize;
        let _ = std::thread::Builder::new()
            .name("deskpad-lp-search-icons".to_string())
            .spawn(move || {
                struct SearchIconsDropGuard {
                    session_gen: u64,
                    remaining: Vec<String>,
                    slot: Arc<Mutex<Vec<(u64, String, Option<IconPixels>)>>>,
                    overlay_raw: isize,
                }
                impl Drop for SearchIconsDropGuard {
                    fn drop(&mut self) {
                        if !self.remaining.is_empty() {
                            if let Ok(mut q) = self.slot.lock() {
                                for id in self.remaining.drain(..) {
                                    q.push((self.session_gen, id, None));
                                }
                            }
                            unsafe {
                                let h = HWND(self.overlay_raw as *mut _);
                                if !h.is_invalid() {
                                    let _ = PostMessageW(h, WM_LP_ICON_READY, WPARAM(0), LPARAM(0));
                                }
                            }
                        }
                    }
                }
                let _com = ComGuard::init_sta();
                let mut guard = SearchIconsDropGuard {
                    session_gen,
                    remaining: jobs.iter().map(|(id, _, _)| id.clone()).collect(),
                    slot: Arc::clone(&slot),
                    overlay_raw,
                };
                for (id, target, icon_source) in jobs {
                    let px = icon_loader::load_app_icon(&target, &icon_source);
                    guard.remaining.retain(|x| x != &id);
                    if let Ok(mut q) = slot.lock() {
                        q.push((session_gen, id, Some(px)));
                    }
                    unsafe {
                        let h = HWND(overlay_raw as *mut _);
                        if !h.is_invalid() {
                            let _ = PostMessageW(h, WM_LP_ICON_READY, WPARAM(0), LPARAM(0));
                        }
                    }
                }
            });
    }

    fn consume_async_search_icons(&mut self) {
        let ready: Vec<(u64, String, Option<IconPixels>)> = self
            .pending_search_icons
            .lock()
            .map(|mut q| std::mem::take(&mut *q))
            .unwrap_or_default();
        if ready.is_empty() {
            return;
        }
        let mut updated = false;
        for (job_gen, id, px_opt) in ready {
            if job_gen == self.icon_session_gen {
                self.loading_search_icon_ids.remove(&id);
            }
            // QA-18: Reject stale-session callbacks AND never re-populate search-only icons while Hidden!
            if job_gen != self.icon_session_gen {
                continue;
            }
            let item_opt = self.items.iter().find(|it| it.id == id);
            let Some(item) = item_opt else {
                continue;
            };
            let is_search_only = !item.in_main_grid;
            if let Some(px) = px_opt {
                if self.state == VisibilityState::Hidden && is_search_only {
                    self.search_only_icon_ids.remove(&id);
                    self.icon_cache.remove(&id);
                    continue;
                }
                let _ = self.renderer.set_icon(&id, &px);
                self.icon_cache.insert(id.clone(), px);
                if is_search_only {
                    self.search_only_icon_ids.insert(id);
                }
                updated = true;
            } else if self.search_only_icon_ids.remove(&id) {
                self.icon_cache.remove(&id);
            }
        }
        if updated && self.state != VisibilityState::Hidden {
            self.mark_full_redraw();
            self.request_render();
        }
    }

    fn evict_search_only_icons(&mut self) {
        // Bump icon session generation so any in-flight worker callback from the closed session
        // is discarded cleanly and NEVER re-populates caches after close!
        self.icon_session_gen = self.icon_session_gen.wrapping_add(1).max(1);
        self.loading_search_icon_ids.clear();
        if let Ok(mut q) = self.pending_search_icons.lock() {
            q.clear();
        }
        let main_ids: HashSet<String> = self
            .items
            .iter()
            .take(self.main_grid_count.min(self.items.len()))
            .map(|it| it.id.clone())
            .collect();
        for id in self.search_only_icon_ids.drain() {
            if !main_ids.contains(&id) {
                self.icon_cache.remove(&id);
            }
        }
        self.icon_cache.retain(|id, _| main_ids.contains(id));
        self.renderer
            .retain_icons(|id| id == SHARED_PLACEHOLDER_KEY || self.icon_cache.contains_key(id));
    }

    fn rebuild_filter_preserving_selection(&mut self) {
        let prev_id = self
            .selected_idx
            .and_then(|pos| self.filtered_indices.get(pos))
            .and_then(|&idx| self.items.get(idx))
            .map(|it| it.id.clone());
        let prev_page = self.current_page;
        self.rebuild_filter_inner(Some((prev_id, prev_page)));
    }

    fn tile_bitmap_for(&self, id: &str) -> Option<&windows::Win32::Graphics::Direct2D::ID2D1Bitmap1> {
        self.renderer
            .get_icon(id)
            .or_else(|| self.renderer.get_icon(SHARED_PLACEHOLDER_KEY))
    }

    fn search_text_scroll_metrics(&self, text: &str, avail_w: f32) -> (f32, f32, f32) {
        let mut full_w = 0.0f32;
        if let Some(tl) =
            self.renderer
                .create_layout_no_trim(text, &self.renderer.fmt_search, 10_000.0, 40.0)
        {
            unsafe {
                let mut m =
                    windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
                if tl.GetMetrics(&mut m).is_ok() {
                    full_w = m.widthIncludingTrailingWhitespace;
                }
            }
        }
        let scroll_x = (full_w + 4.0 - avail_w).max(0.0);
        let caret_x = (full_w + 1.5 - scroll_x).clamp(0.0, (avail_w - 2.0).max(0.0));
        (full_w, scroll_x, caret_x)
    }

    #[cfg(test)]
    fn menu_visible_height(&self, menu: &ContextMenu) -> f32 {
        menu.visible_h
    }

    fn rebuild_filter(&mut self) {
        self.rebuild_filter_inner(None);
    }

    fn rebuild_filter_inner(&mut self, preserve: Option<(Option<String>, usize)>) {
        let effective = self.effective_query();
        if effective.trim().is_empty() {
            // Plan A: idle Launchpad main grid stays ultra-clean (Desktop + Vault + manually pinned system apps)
            self.filtered_indices = (0..self.main_grid_count).collect();
            self.selected_idx = None;
        } else {
            // Plan A: search spans BOTH main-grid apps AND all installed shell:AppsFolder Win32/Store apps!
            let mut scored: Vec<(usize, i32)> = self
                .items
                .iter()
                .enumerate()
                .filter_map(|(idx, item)| {
                    item.search.match_score(&effective).map(|s| {
                        // Gentle tie-break bonus so main-grid favorites rank ahead of unpinned system apps
                        let boost = if item.in_main_grid { 12 } else { 0 };
                        (idx, s + boost)
                    })
                })
                .collect();
            scored.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            self.filtered_indices = scored.into_iter().map(|(i, _)| i).collect();
            self.selected_idx = if self.filtered_indices.is_empty() {
                None
            } else {
                Some(0)
            };
        }

        let layout = self.compute_layout();
        let per_page = layout.per_page.max(1);
        let total_pages = self.total_pages(&layout);

        if let Some((prev_id, prev_page)) = preserve {
            if let Some(ref pid) = prev_id {
                if let Some(new_pos) = self
                    .filtered_indices
                    .iter()
                    .position(|&idx| self.items.get(idx).map(|it| it.id == *pid).unwrap_or(false))
                {
                    self.selected_idx = Some(new_pos);
                    self.current_page = new_pos / per_page;
                } else if !self.filtered_indices.is_empty() {
                    let page = prev_page.min(total_pages.saturating_sub(1));
                    self.current_page = page;
                    if self.is_searching() {
                        self.selected_idx =
                            Some((page * per_page).min(self.filtered_indices.len() - 1));
                    }
                } else {
                    self.current_page = 0;
                    self.selected_idx = None;
                }
            } else {
                self.current_page = prev_page.min(total_pages.saturating_sub(1));
            }
        } else {
            self.current_page = 0;
        }

        let target_page_f = self.current_page as f32;
        self.page_offset.snap(target_page_f);

        // QA-02: Any matched item whose previous visual coordinate was off-screen (e.g. page 6 ->
        // page 1 after narrowing a query) snaps directly to its new on-screen slot on frame 1,
        // while already-visible items retain smooth short-distance reflow!
        let w = self.renderer.width_dip();
        for (pos, &item_idx) in self.filtered_indices.iter().enumerate() {
            let id = &self.items[item_idx].id;
            let (tx, ty) = self.slot_center(&layout, pos, target_page_f);
            let on_target_page = tx + layout.cell_w * 0.5 >= 0.0 && tx - layout.cell_w * 0.5 <= w;
            if on_target_page {
                if let Some(slot) = self.visuals.get_mut(id) {
                    let was_offscreen = slot.x.pos + layout.cell_w * 0.5 < 0.0
                        || slot.x.pos - layout.cell_w * 0.5 > w;
                    if was_offscreen {
                        slot.x.snap(tx);
                        slot.y.snap(ty);
                    }
                }
            }
        }

        self.mark_full_redraw();
        if self.is_searching() {
            self.ensure_visible_icons_loaded();
        }
        // Always wake the animation timer when results change while visible so icons glide cleanly into slots!
        if self.state != VisibilityState::Hidden {
            self.ensure_anim_timer();
            self.needs_render = true;
        }
    }

    fn effective_query(&self) -> String {
        if self.ime_comp.is_empty() {
            self.query.clone()
        } else {
            format!("{}{}", self.query, self.ime_comp)
        }
    }

    fn is_searching(&self) -> bool {
        !self.query.trim().is_empty() || !self.ime_comp.trim().is_empty()
    }

    pub fn handle_toggle(&mut self) {
        match self.state {
            VisibilityState::Open | VisibilityState::Opening => {
                self.start_close(false);
            }
            VisibilityState::Closing => {
                // Smoothly reverse mid-flight close back into Opening via native 240Hz DComp curve!
                let cur_alpha = self.current_presentation_alpha();
                let cur_scale = 1.0 + (1.0 - cur_alpha) * 0.055;
                self.last_deactivate_hide = None;
                self.state = VisibilityState::Opening;
                self.phase_from_alpha = cur_alpha;
                self.phase_started_at = Instant::now();
                self.opened_at = Some(self.phase_started_at);
                force_activate_window(self.overlay_hwnd);
                let dur = (LAUNCHPAD_OPEN_SECS * (1.0 - cur_alpha).max(0.25)).max(0.06);
                self.renderer
                    .animate_presentation(cur_alpha, 1.0, cur_scale, 1.0, dur, false);
                unsafe {
                    let _ = SetTimer(
                        self.overlay_hwnd,
                        LAUNCHPAD_PHASE_TIMER_ID,
                        (dur * 1000.0) as u32 + 12,
                        None,
                    );
                }
            }
            VisibilityState::Hidden => {
                // Guard against taskbar click causing WA_INACTIVE -> immediate re-open
                if let Some(t) = self.last_deactivate_hide {
                    if t.elapsed() < Duration::from_millis(260) {
                        self.last_deactivate_hide = None;
                        return;
                    }
                }
                self.open();
            }
        }
    }

    pub fn handle_collect_apps(&mut self) {
        if self.state != VisibilityState::Hidden {
            self.finish_close();
        }
        self.spawn_vault_operation(true);
    }

    pub fn handle_restore_apps(&mut self) {
        if self.state != VisibilityState::Hidden {
            self.finish_close();
        }
        self.spawn_vault_operation(false);
    }

    fn spawn_vault_operation(&mut self, do_collect: bool) {
        if self.vault_op_in_flight.swap(true, Ordering::AcqRel) {
            return;
        }
        let flag = Arc::clone(&self.vault_op_in_flight);
        let slot = Arc::clone(&self.pending_vault_state);
        let ipc_raw = self.ipc_hwnd.0 as isize;
        let _ = std::thread::Builder::new()
            .name("deskpad-vault-op".to_string())
            .spawn(move || {
                struct ResetFlag(Arc<AtomicBool>);
                impl Drop for ResetFlag {
                    fn drop(&mut self) {
                        self.0.store(false, Ordering::Release);
                    }
                }
                let _reset = ResetFlag(flag);
                let _com = ComGuard::init_sta();
                let next_state = if do_collect {
                    app_vault::collect_desktop_apps()
                } else {
                    app_vault::restore_desktop_apps()
                };
                if let Ok(mut g) = slot.lock() {
                    *g = Some(next_state);
                }
                unsafe {
                    let h = HWND(ipc_raw as *mut _);
                    if !h.is_invalid() {
                        let _ = PostMessageW(h, WM_LP_VAULT_DONE, WPARAM(0), LPARAM(0));
                    }
                }
            });
    }

    fn consume_vault_operation(&mut self) {
        let next_state = self
            .pending_vault_state
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        if let Some(st) = next_state {
            self.vault_state = st;
            self.dirty_shortcuts = true;
            self.reload_shortcuts();
            if let Some(ref mut dock) = self.dock {
                dock.on_vault_changed();
            }
            self.trim_idle_memory();
        }
    }

    pub fn open(&mut self) {
        if let Some(ref mut sp) = self.spotlight {
            if sp.is_open() {
                sp.close();
            }
        }
        if self.state == VisibilityState::Open || self.state == VisibilityState::Opening {
            return;
        }
        if self.dirty_shortcuts {
            self.reload_shortcuts();
        }
        // NOTE: Do NOT kick off `trigger_apps_folder_refresh()` inside `open()`!
        // Running it on open previously caused `WM_DESKPAD_APPS_INDEXED` -> `reload_shortcuts()`
        // to fire 40ms later DEAD IN THE MIDDLE of the 260ms opening zoom animation after >2 min idle!
        // Instead, background catalog refresh is triggered silently after `finish_close()` / file watchers.

        // Reset transient state for a crisp fresh opening
        self.query.clear();
        self.ime_comp.clear();
        self.query_selected_all = false;
        self.menu = None;
        self.drag = None;
        self.hover_item_id = None;
        self.hover_toolbar = None;
        self.hover_web_btn = None;
        self.pending_launch = None;
        self.pending_web_url = None;
        self.pending_open_folder = false;
        self.pending_vault_action = None;
        self.rebuild_filter();
        self.caret_visible = true;

        // Cover full monitor top seamlessly (TopMenuBar stays warm underneath and smoothly blurs out!)
        let cover_top = self
            .dock
            .as_ref()
            .map(|d| d.is_top_bar_active())
            .unwrap_or(false);
        let (work_rect, dpi) = target_monitor_launch_rect(cover_top);
        let w_px = (work_rect.right - work_rect.left).max(320) as u32;
        let h_px = (work_rect.bottom - work_rect.top).max(240) as u32;

        // Resize swapchain only if display geometry changed (0ms no-op on normal opens!).
        let _ = self.renderer.resize(w_px, h_px, dpi);

        // Authentic macOS Launchpad backdrop: pre-baked blurred desktop wallpaper (ZERO screenshot,
        // ZERO freeze-frame!). If startup warmup hasn't finished yet, immediately seed a sleek dark
        // gradient surface so frame 0 is never blank, then silently check for wallpaper updates.
        if !self.renderer.has_wallpaper_surface() {
            let (wp_w, wp_h) = wallpaper::target_wallpaper_size(w_px, h_px);
            let placeholder = wallpaper::synthesize_gradient_wallpaper(wp_w, wp_h, 0x0024_1812);
            let _ = self.renderer.set_blurred_wallpaper_from_bgra(
                placeholder.width,
                placeholder.height,
                &placeholder.bgra,
            );
        }
        self.spawn_wallpaper_refresh_for_rect(work_rect, w_px, h_px, false);

        // Snap all icons to their exact target positions and render the transparent UI swapchain
        // ONCE at full clarity before revealing! DWM then runs the entire 220ms fade+zoom curve
        // natively inside GPU hardware at locked monitor refresh rate (e.g. exact 240.00Hz) with
        // ZERO CPU wakeups, ZERO D2D calls, and ZERO SwapChain flips!
        let mut init_cursor = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut init_cursor);
        }
        self.open_cursor_px = init_cursor;
        self.cursor_moved_since_open = false;
        self.mark_full_redraw();

        self.snap_visual_slots();
        self.state = VisibilityState::Opening;
        self.phase_from_alpha = 0.0;
        self.phase_started_at = Instant::now();
        self.opened_at = Some(self.phase_started_at);
        self.pause_anim_timer();
        self.render_frame();
        self.renderer.set_presentation_state(0.0, 0.0, 1.055);

        // If Windows Start Menu / Search is currently open (`ZBID_IMMERSIVE_START` sits above
        // `HWND_TOPMOST`), dismiss it cleanly before showing & activating DeskPad Launchpad!
        system_status::dismiss_native_start_menu_if_foreground();

        unsafe {
            let _ = SetWindowPos(
                self.overlay_hwnd,
                HWND_TOPMOST,
                work_rect.left,
                work_rect.top,
                w_px as i32,
                h_px as i32,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(self.overlay_hwnd, SW_SHOW);
        }
        // Suppress TopBar Z-order & hide Dock cleanly BEFORE activating Launchpad so any
        // immediate foreground WinEvent never races to slide TopBar out over fullscreen video!
        if let Some(ref mut dock) = self.dock {
            dock.on_launchpad_opened();
        }
        // Force foreground + keyboard focus ABOVE TopMenuBar even when opened via WinKeyHook or Dock!
        force_activate_window(self.overlay_hwnd);

        // Launch native 240Hz DWM hardware animation ONCE and arm a single completion timer!
        self.phase_started_at = Instant::now();
        self.renderer
            .animate_presentation(0.0, 1.0, 1.055, 1.0, LAUNCHPAD_OPEN_SECS, false);
        unsafe {
            let _ = SetTimer(
                self.overlay_hwnd,
                LAUNCHPAD_PHASE_TIMER_ID,
                (LAUNCHPAD_OPEN_SECS * 1000.0) as u32 + 12,
                None,
            );
            let _ = SetTimer(self.overlay_hwnd, CARET_TIMER_ID, 530, None);
        }
    }

    fn current_presentation_alpha(&self) -> f32 {
        match self.state {
            VisibilityState::Hidden => 0.0,
            VisibilityState::Open => 1.0,
            VisibilityState::Opening => {
                let u = (self.phase_started_at.elapsed().as_secs_f32() / LAUNCHPAD_OPEN_SECS)
                    .clamp(0.0, 1.0);
                let eased = 1.0 - (1.0 - u).powi(3);
                self.phase_from_alpha + (1.0 - self.phase_from_alpha) * eased
            }
            VisibilityState::Closing => {
                let u = (self.phase_started_at.elapsed().as_secs_f32() / LAUNCHPAD_CLOSE_SECS)
                    .clamp(0.0, 1.0);
                let eased = anim::ease_in_out_cubic(u);
                self.phase_from_alpha * (1.0 - eased)
            }
        }
    }

    pub fn start_close(&mut self, from_deactivate: bool) {
        if self.state == VisibilityState::Hidden || self.state == VisibilityState::Closing {
            return;
        }
        let cur_alpha = self.current_presentation_alpha();
        let cur_scale = 1.0 + (1.0 - cur_alpha) * 0.055;
        if from_deactivate {
            self.last_deactivate_hide = Some(Instant::now());
        } else {
            self.last_deactivate_hide = None;
        }
        self.menu = None;
        self.drag = None;
        self.pause_anim_timer();
        unsafe {
            let _ = ReleaseCapture();
        }
        self.state = VisibilityState::Closing;
        self.phase_from_alpha = cur_alpha;
        self.phase_started_at = Instant::now();
        let dur = (LAUNCHPAD_CLOSE_SECS * cur_alpha.max(0.25)).max(0.05);
        self.renderer
            .animate_presentation(cur_alpha, 0.0, cur_scale, 1.055, dur, true);
        unsafe {
            let _ = SetTimer(
                self.overlay_hwnd,
                LAUNCHPAD_PHASE_TIMER_ID,
                (dur * 1000.0) as u32 + 12,
                None,
            );
        }
    }

    fn spawn_wallpaper_refresh(&self, force: bool) {
        let cover_top = self
            .dock
            .as_ref()
            .map(|d| d.is_top_bar_active())
            .unwrap_or(false);
        let (work_rect, _dpi) = target_monitor_launch_rect(cover_top);
        let w_px = (work_rect.right - work_rect.left).max(320) as u32;
        let h_px = (work_rect.bottom - work_rect.top).max(240) as u32;
        self.spawn_wallpaper_refresh_for_rect(work_rect, w_px, h_px, force);
    }

    fn spawn_wallpaper_refresh_for_rect(
        &self,
        mon_rect: RECT,
        w_px: u32,
        h_px: u32,
        force: bool,
    ) {
        if self
            .wallpaper_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let existing_key = if force {
            None
        } else {
            self.wallpaper_key.clone()
        };
        let slot = Arc::clone(&self.wallpaper_pending);
        let in_flight = Arc::clone(&self.wallpaper_in_flight);
        let raw_hwnd = self.overlay_hwnd.0 as isize;
        std::thread::spawn(move || {
            let preview = wallpaper::load_monitor_wallpaper_if_changed(
                mon_rect,
                w_px,
                h_px,
                existing_key.as_deref(),
            );
            in_flight.store(false, Ordering::Release);
            if let Some(wp) = preview {
                if let Ok(mut g) = slot.lock() {
                    *g = Some(wp);
                }
                if raw_hwnd != 0 {
                    unsafe {
                        let _ = PostMessageW(
                            HWND(raw_hwnd as *mut _),
                            WM_LAUNCHPAD_WALLPAPER_READY,
                            WPARAM(0),
                            LPARAM(0),
                        );
                    }
                }
            }
        });
    }

    fn on_wallpaper_ready(&mut self) {
        let ready = self.wallpaper_pending.lock().ok().and_then(|mut g| g.take());
        let Some(wp) = ready else {
            return;
        };
        if self
            .renderer
            .set_blurred_wallpaper_from_bgra(wp.width, wp.height, &wp.bgra)
            .is_ok()
        {
            self.wallpaper_key = Some(wp.key);
            if self.state == VisibilityState::Open {
                self.renderer.set_presentation_state(1.0, 1.0, 1.0);
            }
        }
    }

    fn on_phase_timer(&mut self) {
        unsafe {
            let _ = KillTimer(self.overlay_hwnd, LAUNCHPAD_PHASE_TIMER_ID);
        }
        match self.state {
            VisibilityState::Opening => {
                self.state = VisibilityState::Open;
                self.renderer.set_presentation_state(1.0, 1.0, 1.0);
                if self.dirty_shortcuts {
                    self.reload_shortcuts();
                    self.render_frame();
                }
            }
            VisibilityState::Closing => {
                self.finish_close();
            }
            VisibilityState::Hidden | VisibilityState::Open => {}
        }
    }

    fn finish_close(&mut self) {
        self.state = VisibilityState::Hidden;
        self.phase_from_alpha = 0.0;
        self.pending_high_surrogate = None;
        self.stop_timers();
        self.renderer.set_presentation_state(0.0, 0.0, 1.0);
        unsafe {
            // Instantly reveals the ALREADY-VISIBLE, DWM-composited TopMenuBar underneath with 0ms lag!
            let _ = ShowWindow(self.overlay_hwnd, SW_HIDE);
        }
        // Resume TopBar/Dock immediately; keep the tiny ~1 MB pre-baked blurred wallpaper surface
        // warm in VRAM so every subsequent Launchpad open fades in instantaneously at 0ms cost!
        self.evict_search_only_icons();
        if let Some(ref mut dock) = self.dock {
            dock.on_launchpad_closed();
        }
        // Refresh AppsFolder catalog silently in the background AFTER closing if stale (>3 min)
        if self.apps_folder_cache.is_empty()
            || self.last_catalog_scan.elapsed() >= Duration::from_secs(180)
        {
            self.trigger_apps_folder_refresh();
        }

        if let Some((target, as_admin)) = self.pending_launch.take() {
            shortcuts::launch_item(&target, as_admin);
        }
        if let Some(url) = self.pending_web_url.take() {
            system_status::open_uri(&url);
        }
        if self.pending_open_folder {
            self.pending_open_folder = false;
            desktop_icons::open_desktop_folder();
        }
        if let Some(do_collect) = self.pending_vault_action.take() {
            if do_collect {
                self.handle_collect_apps();
            } else {
                self.handle_restore_apps();
            }
        }
    }

    pub fn trim_idle_memory(&mut self) {
        // Keep the tiny 1/4-res blurred wallpaper & icon atlas warm in VRAM so reopening
        // Launchpad after idle never suffers cold shader/texture eviction stutter.
        if self.apps_folder_cache.is_empty()
            || self.last_catalog_scan.elapsed() >= Duration::from_secs(180)
        {
            self.trigger_apps_folder_refresh();
        }
        unsafe {
            let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
        }
    }

    pub fn handle_toggle_spotlight(&mut self) {
        if self.state != VisibilityState::Hidden {
            self.finish_close();
        }
        if let Some(ref mut sp) = self.spotlight {
            if sp.is_open() {
                sp.close();
                return;
            }
        }
        if self.dirty_shortcuts || self.items.is_empty() {
            self.dirty_shortcuts = false;
            self.reload_shortcuts();
        }
        if self.apps_folder_cache.is_empty() {
            self.trigger_apps_folder_refresh();
        }

        let is_light = self
            .dock
            .as_ref()
            .map(|d| d.panel_light_theme())
            .unwrap_or_else(system_status::is_system_light_theme);

        // Lazy-create SpotlightBar strictly on first summon (0ms startup overhead!)
        if self.spotlight.is_none() {
            self.spotlight = SpotlightBar::create(&self.shared_gpu, self.ipc_hwnd, is_light).ok();
        }
        if let Some(ref mut sp) = self.spotlight {
            sp.open_with_catalog(self.items.clone(), is_light);
        }
    }

    fn handle_spotlight_commands(&mut self) {
        let cmds = self
            .spotlight
            .as_ref()
            .map(|sp| sp.take_commands())
            .unwrap_or_default();
        for cmd in cmds {
            match cmd {
                SpotlightCommandId::LockScreen => system_status::lock_pc(),
                SpotlightCommandId::Sleep => system_status::sleep_pc(),
                SpotlightCommandId::Restart => system_status::restart_pc(),
                SpotlightCommandId::Shutdown => system_status::shutdown_pc(),
                SpotlightCommandId::EmptyRecycleBin => {
                    if let Some(ref mut dock) = self.dock {
                        dock.empty_trash();
                    }
                }
                SpotlightCommandId::ToggleKeepAwake => {
                    if let Some(ref mut dock) = self.dock {
                        dock.toggle_keep_awake();
                    }
                }
                SpotlightCommandId::ToggleDoNotDisturb => {
                    if let Some(ref mut dock) = self.dock {
                        dock.toggle_do_not_disturb();
                    }
                }
                SpotlightCommandId::CollectDesktopApps => self.handle_collect_apps(),
                SpotlightCommandId::RestoreDesktopApps => self.handle_restore_apps(),
                SpotlightCommandId::OpenSettings => {
                    if let Some(ref mut dock) = self.dock {
                        dock.open_settings_panel();
                    }
                }
                SpotlightCommandId::OpenWindowsSettings => {
                    system_status::open_uri("ms-settings:");
                }
                SpotlightCommandId::StartScreenshot => {
                    self.handle_start_screenshot();
                }
                SpotlightCommandId::OpenClipboardHistory => {
                    self.handle_toggle_clipboard();
                }
            }
        }
    }

    pub fn handle_start_screenshot(&mut self) {
        if self.state != VisibilityState::Hidden {
            self.finish_close();
        }
        if let Some(ref mut sp) = self.spotlight {
            sp.close();
        }
        if let Some(ref mut cb) = self.clipboard_panel {
            cb.hide();
        }
        self.screenshot.start_capture();
    }

    pub fn handle_toggle_clipboard(&mut self) {
        if self.state != VisibilityState::Hidden {
            self.finish_close();
        }
        if let Some(ref mut sp) = self.spotlight {
            sp.close();
        }
        let is_light = self
            .dock
            .as_ref()
            .map(|d| d.panel_light_theme())
            .unwrap_or(false);
        if self.clipboard_panel.is_none() {
            if let Ok(panel) = ClipboardPanel::create(
                &self.shared_gpu,
                self.ipc_hwnd,
                Arc::clone(&self.clipboard_store),
                Arc::clone(&self.pending_pin_image),
            ) {
                self.clipboard_panel = Some(panel);
            }
        }
        if let Some(ref mut panel) = self.clipboard_panel {
            panel.toggle(is_light);
        }
    }

    fn handle_clipboard_update(&mut self) {
        let enabled = self
            .dock
            .as_ref()
            .map(|d| d.config_snapshot().clipboard_enabled)
            .unwrap_or(true);
        if !enabled {
            return;
        }
        let ignore = self
            .clipboard_store
            .lock()
            .map(|st| st.should_ignore_update())
            .unwrap_or(false);
        if ignore {
            return;
        }
        // Check actual clipboard owner first (protects background auto-copy from KeePass / 1Password / Bitwarden)
        let owner_exe_lower: Option<String> = unsafe {
            GetClipboardOwner().ok().and_then(|owner| {
                if owner.is_invalid() {
                    return None;
                }
                window_tracker::get_window_exe_path(owner).and_then(|p| {
                    p.file_name()
                        .and_then(|s| s.to_str())
                        .map(|s| s.to_ascii_lowercase())
                })
            })
        };
        if let Some(ref owner_exe) = owner_exe_lower {
            if image_codec::is_password_manager_exe(owner_exe) {
                return;
            }
        }
        let mut own = vec![self.ipc_hwnd, self.overlay_hwnd];
        own.extend(self.screenshot.own_hwnds());
        if let Some(ref cb) = self.clipboard_panel {
            own.push(cb.hwnd);
        }
        let (mut label, exe_lower) = system_status::query_foreground_app_label(&own);
        if self.screenshot.is_capturing() {
            label = "DeskPad 截图".to_string();
        }
        if let Some(payload) = image_codec::read_clipboard_payload(exe_lower.as_deref()) {
            let changed = self
                .clipboard_store
                .lock()
                .map(|mut st| st.record_payload(payload, label))
                .unwrap_or(false);
            if changed {
                if let Some(ref mut panel) = self.clipboard_panel {
                    panel.notify_store_changed();
                }
            }
        }
    }

    fn shutdown_for_quit(&mut self) {
        self.pending_launch = None;
        self.pending_web_url = None;
        self.pending_open_folder = false;
        self.pending_vault_action = None;
        self.state = VisibilityState::Hidden;
        self.stop_timers();
        unsafe {
            let _ = KillTimer(self.ipc_hwnd, STARTUP_WARMUP_TIMER_ID);
            let _ = ShowWindow(self.overlay_hwnd, SW_HIDE);
        }
        self.restore_dock_on_exit();
    }

    fn handle_pin_image_from_clipboard(&mut self) {
        let req = self
            .pending_pin_image
            .lock()
            .ok()
            .and_then(|mut g| g.take());
        if let Some(img) = req {
            self.screenshot
                .pin_image_centered(img.width, img.height, img.bgra);
        }
    }

    pub fn restore_dock_on_exit(&mut self) {
        if let Some(ref mut dock) = self.dock {
            dock.restore_on_exit();
        }
    }

    fn ensure_anim_timer(&mut self) {
        if !self.anim_timer_running && self.state != VisibilityState::Hidden {
            self.last_frame = Instant::now();
            self.anim_timer_running = true;
            if self.vsync.is_none() {
                self.vsync = Some(VsyncSubscription::start(self.overlay_hwnd));
            }
        }
    }

    fn pause_anim_timer(&mut self) {
        self.anim_timer_running = false;
        self.vsync = None;
    }

    fn stop_timers(&mut self) {
        self.pause_anim_timer();
        unsafe {
            let _ = KillTimer(self.overlay_hwnd, CARET_TIMER_ID);
            let _ = KillTimer(self.overlay_hwnd, LAUNCHPAD_PHASE_TIMER_ID);
        }
    }

    fn compute_layout(&self) -> GridLayout {
        let w = self.renderer.width_dip();
        let h = self.renderer.height_dip();

        let (cols, base_rows) = if w >= 1800.0 {
            (8, 5)
        } else if w >= 1200.0 {
            (7, 5)
        } else {
            (6, 4)
        };

        let search_w = (w * 0.24).clamp(240.0, 420.0).min((w - 130.0).max(160.0));
        let search_h = 40.0;
        let search_top = (h * 0.045).clamp(16.0, 48.0);
        let search_rect = rect(
            (w - search_w) * 0.5,
            search_top,
            (w + search_w) * 0.5,
            search_top + search_h,
        );

        // Minimalist corner buttons (top-right): Folder + Settings
        let btn_size = 36.0;
        let right_margin = 26.0;
        let btn_y = search_top + (search_h - btn_size) * 0.5;
        let btn_settings = rect(
            w - right_margin - btn_size,
            btn_y,
            w - right_margin,
            btn_y + btn_size,
        );
        let btn_folder = rect(
            btn_settings.left - 10.0 - btn_size,
            btn_y,
            btn_settings.left - 10.0,
            btn_y + btn_size,
        );

        let top_area = search_rect.bottom + (h * 0.032).clamp(14.0, 44.0);
        let bottom_area = (h * 0.075).clamp(40.0, 78.0);
        let avail_h = (h - top_area - bottom_area).max(180.0);

        // QA-08: Choose row count considering BOTH width and height so each cell comfortably fits
        // icon + 2-line label without spilling into the next row on small/high-DPI screens!
        let max_fit_rows = (avail_h / 96.0).floor().max(2.0) as usize;
        let rows = base_rows.min(max_fit_rows).max(2);
        let per_page = cols * rows;

        let side_margin = (w * 0.095).clamp(32.0, 180.0);
        let avail_w = (w - side_margin * 2.0).max(280.0);

        let cell_w = avail_w / cols as f32;
        let cell_h = avail_h / rows as f32;
        // Reserve 34 DIP label + 6 DIP gap + 12 DIP vertical padding inside each cell
        let icon_max_from_h = (cell_h - 52.0).max(32.0);
        let icon_max_from_w = (cell_w * 0.54).max(32.0);
        let icon_size = (cell_w.min(cell_h) * 0.50)
            .min(icon_max_from_h)
            .min(icon_max_from_w)
            .clamp(32.0, 76.0);
        let dots_y = h - bottom_area * 0.5;

        GridLayout {
            cols,
            rows,
            per_page,
            cell_w,
            cell_h,
            icon_size,
            grid_left: side_margin,
            grid_top: top_area,
            search_rect,
            btn_folder,
            btn_settings,
            dots_y,
        }
    }

    fn total_pages(&self, layout: &GridLayout) -> usize {
        let count = self.filtered_indices.len();
        if count == 0 {
            1
        } else {
            count.div_ceil(layout.per_page)
        }
    }

    fn clamp_page(&mut self) {
        let layout = self.compute_layout();
        let total = self.total_pages(&layout);
        if self.current_page >= total {
            self.current_page = total.saturating_sub(1);
        }
    }

    fn set_current_page(&mut self, new_page: usize, sync_selection: bool) {
        let layout = self.compute_layout();
        let total = self.total_pages(&layout);
        let target = new_page.min(total.saturating_sub(1));
        if target == self.current_page {
            return;
        }
        // QA-01: For long jumps (> 1.5 pages away), snap spring start to within 1 page of target
        // so we never drag uncached distant intermediate pages across the viewport.
        let target_f = target as f32;
        if (target_f - self.page_offset.pos).abs() > 1.5 {
            let start = if target_f > self.page_offset.pos {
                target_f - 1.0
            } else {
                target_f + 1.0
            };
            self.page_offset.snap(start);
        }
        self.current_page = target;
        if sync_selection && !self.filtered_indices.is_empty() {
            if self.is_searching() || self.selected_idx.is_some() {
                let first_on_page = (target * layout.per_page).min(self.filtered_indices.len() - 1);
                self.selected_idx = Some(first_on_page);
            }
        }
        self.mark_full_redraw();
        if self.is_searching() {
            self.ensure_visible_icons_loaded();
        }
        self.ensure_anim_timer();
        self.render_frame();
    }

    fn on_display_geometry_changed(&mut self, w_px: u32, h_px: u32, dpi: f32) {
        // QA-19: Save selected item position, dismiss any menu (which would sit off-screen),
        // recompute page from new per_page capacity, and trigger visible-page icon loads!
        let prev_sel_pos = self.selected_idx;
        self.menu = None;
        let _ = self.renderer.resize(w_px, h_px, dpi);
        let layout = self.compute_layout();
        let per_page = layout.per_page.max(1);
        if let Some(pos) = prev_sel_pos.filter(|&p| p < self.filtered_indices.len()) {
            self.current_page = pos / per_page;
        } else {
            self.clamp_page();
        }
        let page_f = self.current_page as f32;
        self.page_offset.snap(page_f);
        self.snap_visual_slots();
        if self.is_searching() {
            self.ensure_visible_icons_loaded();
        }
        self.mark_full_redraw();
        self.request_render();
    }

    fn slot_center(&self, layout: &GridLayout, list_pos: usize, page_slide: f32) -> (f32, f32) {
        let page = list_pos / layout.per_page;
        let idx_in_page = list_pos % layout.per_page;
        let row = idx_in_page / layout.cols;
        let col = idx_in_page % layout.cols;

        let page_stride = self.renderer.width_dip();
        let page_dx = (page as f32 - page_slide) * page_stride;

        let cx = layout.grid_left + (col as f32 + 0.5) * layout.cell_w + page_dx;
        let cy = layout.grid_top + (row as f32 + 0.5) * layout.cell_h;
        (cx, cy)
    }

    fn snap_visual_slots(&mut self) {
        let layout = self.compute_layout();
        for (pos, &item_idx) in self.filtered_indices.iter().enumerate() {
            let id = self.items[item_idx].id.clone();
            let (tx, ty) = self.slot_center(&layout, pos, self.page_offset.pos);
            let slot = self.visuals.entry(id).or_default();
            slot.x.snap(tx);
            slot.y.snap(ty);
            slot.scale.snap(1.0);
            slot.hover.snap(0.0);
            slot.initialized = true;
        }
    }

    /// Advances interactive Launchpad springs (pagination, hover lift, drag reflow) and returns
    /// `(still_animating, ui_surface_changed)`. Opening & Closing fade/zoom run 100% natively in
    /// DWM GPU hardware (`IDCompositionAnimation`), never waking this loop!
    fn tick_animation(&mut self) -> (bool, bool) {
        if self.state == VisibilityState::Hidden || self.state == VisibilityState::Closing {
            return (false, false);
        }
        let now = Instant::now();
        let dt = now
            .duration_since(self.last_frame)
            .as_secs_f32()
            .clamp(0.001, 0.05);
        self.last_frame = now;

        let mut animating = false;
        let mut ui_changed = false;

        // True 2nd-order macOS spring pagination glide
        let target_page = self.current_page as f32;
        let prev_page_pos = self.page_offset.pos;
        if self
            .page_offset
            .step(target_page, dt, 260.0, 28.5, 0.0008, 0.008)
        {
            animating = true;
            ui_changed = true;
            self.mark_full_redraw();
        } else if (self.page_offset.pos - prev_page_pos).abs() > 1e-5 {
            ui_changed = true;
            self.mark_full_redraw();
        }

        // Drag edge auto-paging
        let layout = self.compute_layout();
        let total_pages = self.total_pages(&layout);
        let screen_w = self.renderer.width_dip();
        let mut flipped_drag: Option<(String, f32, f32)> = None;
        if let Some(ref mut drag) = self.drag {
            if drag.active {
                let edge_dir = if drag.cur_x < 64.0 {
                    -1
                } else if drag.cur_x > screen_w - 64.0 {
                    1
                } else {
                    0
                };
                if edge_dir != 0 {
                    match drag.edge_since {
                        Some((d, since)) if d == edge_dir => {
                            if since.elapsed() >= Duration::from_millis(440) {
                                let new_page = if edge_dir < 0 {
                                    self.current_page.saturating_sub(1)
                                } else {
                                    (self.current_page + 1).min(total_pages.saturating_sub(1))
                                };
                                if new_page != self.current_page {
                                    self.current_page = new_page;
                                    drag.edge_since = Some((edge_dir, Instant::now()));
                                    flipped_drag =
                                        Some((drag.item_id.clone(), drag.cur_x, drag.cur_y));
                                    animating = true;
                                    ui_changed = true;
                                }
                            } else {
                                animating = true;
                            }
                        }
                        _ => {
                            drag.edge_since = Some((edge_dir, Instant::now()));
                            animating = true;
                        }
                    }
                } else {
                    drag.edge_since = None;
                }
            }
        }
        if let Some((id, dx, dy)) = flipped_drag {
            self.reorder_dragged_item(&id, dx, dy);
        }

        // True 2nd-order per-icon spring physics (silky drag-and-drop reflow + hover lift)
        let dragged_id = self
            .drag
            .as_ref()
            .filter(|d| d.active)
            .map(|d| d.item_id.clone());

        let mut any_pos_changed = false;
        for (pos, &item_idx) in self.filtered_indices.iter().enumerate() {
            let id = self.items[item_idx].id.clone();
            let (tx, ty) = self.slot_center(&layout, pos, self.page_offset.pos);
            let is_dragged = dragged_id.as_deref() == Some(id.as_str());
            let is_hovered = !is_dragged
                && (self.hover_item_id.as_deref() == Some(id.as_str())
                    || self.selected_idx == Some(pos));

            let slot = self.visuals.entry(id).or_default();
            let (prev_x, prev_y, prev_hover, prev_scale) =
                (slot.x.pos, slot.y.pos, slot.hover.pos, slot.scale.pos);
            let mut tile_moved = false;
            if !slot.initialized {
                slot.x.snap(tx);
                slot.y.snap(ty);
                slot.scale.snap(1.0);
                slot.hover.snap(0.0);
                slot.initialized = true;
            } else if !is_dragged {
                if slot.x.step(tx, dt, 320.0, 31.0, 0.2, 1.0) {
                    animating = true;
                    tile_moved = true;
                }
                if slot.y.step(ty, dt, 320.0, 31.0, 0.2, 1.0) {
                    animating = true;
                    tile_moved = true;
                }
            }

            let target_hover = if is_hovered { 1.0 } else { 0.0 };
            if slot.hover.step(target_hover, dt, 440.0, 34.0, 0.003, 0.01) {
                animating = true;
            }

            let target_scale = if is_dragged {
                1.14
            } else if is_hovered {
                1.07
            } else {
                1.0
            };
            if slot.scale.step(target_scale, dt, 440.0, 34.0, 0.0015, 0.01) {
                animating = true;
            }

            let pos_changed = (slot.x.pos - prev_x).abs() > 1e-4
                || (slot.y.pos - prev_y).abs() > 1e-4
                || tile_moved;
            let visual_changed = pos_changed
                || (slot.hover.pos - prev_hover).abs() > 1e-4
                || (slot.scale.pos - prev_scale).abs() > 1e-4;
            if pos_changed {
                ui_changed = true;
                any_pos_changed = true;
            } else if visual_changed {
                ui_changed = true;
                if !self.pending_dirty_tiles.contains(&pos) {
                    self.pending_dirty_tiles.push(pos);
                }
            }
        }
        if any_pos_changed {
            self.mark_full_redraw();
        }

        (animating, ui_changed)
    }

    /// Marks frame dirty; renders immediately only when idle and unthrottled, otherwise coalesces
    /// cleanly onto the hardware VSync ticker so high-polling-rate mice never flood GPU renders!
    fn request_render(&mut self) {
        if self.state == VisibilityState::Hidden {
            return;
        }
        self.needs_render = true;
        if !self.anim_timer_running && self.last_render.elapsed() >= Duration::from_millis(8) {
            self.render_frame();
        } else {
            self.ensure_anim_timer();
        }
    }

    fn tile_bounds_dip(&self, pos: usize, layout: &GridLayout) -> D2D_RECT_F {
        let (cx, cy) = self
            .filtered_indices
            .get(pos)
            .and_then(|&idx| self.items.get(idx))
            .and_then(|it| self.visuals.get(&it.id))
            .map(|s| (s.x.pos, s.y.pos))
            .unwrap_or_else(|| self.slot_center(layout, pos, self.page_offset.pos));
        let tile_w = (layout.cell_w * 0.84).min(132.0);
        let tile_h = (layout.cell_h * 0.86).min(132.0);
        // Generous padding to cover the 1.07x hovered icon scale, glass halo border, and label shadow
        let pad = 10.0;
        let half_w = tile_w * 0.5 + pad;
        let half_h = (tile_h * 0.5).max(layout.icon_size * 0.56 + 44.0) + pad;
        rect(cx - half_w, cy - half_h, cx + half_w, cy + half_h)
    }

    fn dip_rect_to_clamped_px(&self, r: D2D_RECT_F) -> RECT {
        let scale = self.renderer.dpi / 96.0;
        let max_w = self.renderer.width_px as i32;
        let max_h = self.renderer.height_px as i32;
        RECT {
            left: ((r.left * scale).floor() as i32).clamp(0, max_w),
            top: ((r.top * scale).floor() as i32).clamp(0, max_h),
            right: ((r.right * scale).ceil() as i32).clamp(0, max_w),
            bottom: ((r.bottom * scale).ceil() as i32).clamp(0, max_h),
        }
    }

    fn render_frame(&mut self) {
        if self.state == VisibilityState::Hidden {
            return;
        }
        self.needs_render = false;
        self.last_render = Instant::now();
        let layout = self.compute_layout();

        // Fast path: when both FLIP_SEQUENTIAL buffers are synchronized and ONLY 1–4 stationary
        // icon hover springs changed, clip & redraw ONLY those tiny tile rectangles and present
        // via `IDXGISwapChain1::Present1(pDirtyRects)` (~98% fewer pixels for BOTH DeskPad & DWM!).
        let can_partial = self.full_frames_remaining == 0
            && !self.pending_dirty_tiles.is_empty()
            && self.pending_dirty_tiles.len() <= 4
            && self.menu.is_none()
            && self.drag.is_none()
            && !self.is_searching()
            && !self.filtered_indices.is_empty()
            && self.page_offset.vel.abs() < 1e-4
            && (self.page_offset.pos - self.current_page as f32).abs() < 1e-3;

        if can_partial {
            let cur_tiles: Vec<usize> = std::mem::take(&mut self.pending_dirty_tiles);
            let mut union_tiles = cur_tiles.clone();
            for &prev_pos in &self.prev_dirty_tiles {
                if !union_tiles.contains(&prev_pos) {
                    union_tiles.push(prev_pos);
                }
            }
            if union_tiles.len() <= 6 {
                let mut dirty_px: Vec<RECT> = union_tiles
                    .iter()
                    .filter(|&&pos| pos < self.filtered_indices.len())
                    .map(|&pos| {
                        let r_dip = self.tile_bounds_dip(pos, &layout);
                        self.dip_rect_to_clamped_px(r_dip)
                    })
                    .filter(|r| r.right > r.left && r.bottom > r.top)
                    .collect();
                merge_overlapping_rects(&mut dirty_px);

                if !dirty_px.is_empty() {
                    let inv_scale = 96.0 / self.renderer.dpi;
                    self.renderer.begin_partial_frame();
                    let count = self.filtered_indices.len();
                    for &px_r in &dirty_px {
                        let clip_dip = rect(
                            px_r.left as f32 * inv_scale,
                            px_r.top as f32 * inv_scale,
                            px_r.right as f32 * inv_scale,
                            px_r.bottom as f32 * inv_scale,
                        );
                        self.renderer.begin_dirty_clip(clip_dip);
                        for pos in 0..count {
                            let tr = self.tile_bounds_dip(pos, &layout);
                            if !rects_overlap(tr, clip_dip) {
                                continue;
                            }
                            let item_idx = self.filtered_indices[pos];
                            let item_id = self.items[item_idx].id.clone();
                            let (sx, sy, sscale, shover) =
                                if let Some(slot) = self.visuals.get(&item_id) {
                                    (
                                        slot.x.pos,
                                        slot.y.pos,
                                        slot.scale.pos,
                                        slot.hover.pos.clamp(0.0, 1.0),
                                    )
                                } else {
                                    let (tx, ty) =
                                        self.slot_center(&layout, pos, self.page_offset.pos);
                                    (tx, ty, 1.0, 0.0)
                                };
                            let is_selected = self.selected_idx == Some(pos);
                            self.draw_app_tile(
                                item_idx,
                                sx,
                                sy,
                                sscale,
                                shover,
                                is_selected,
                                false,
                                1.0,
                                &layout,
                            );
                        }
                        self.renderer.end_dirty_clip();
                    }

                    if self.renderer.end_frame_dirty(&dirty_px) {
                        let shared_ph = icon_loader::make_fallback_icon(64);
                        let _ = self.renderer.ensure_icon(SHARED_PLACEHOLDER_KEY, &shared_ph);
                        for (id, px) in &self.icon_cache {
                            let _ = self.renderer.ensure_icon(id, px);
                        }
                        self.wallpaper_key = None;
                        self.spawn_wallpaper_refresh(true);
                        if self.state == VisibilityState::Open {
                            self.renderer.set_presentation_state(1.0, 1.0, 1.0);
                        }
                        self.mark_full_redraw();
                        self.needs_render = true;
                        self.ensure_anim_timer();
                    } else {
                        self.prev_dirty_tiles = cur_tiles;
                    }
                    return;
                }
            }
            // Too many tiles changed at once -> fall through to synchronized full frame
            self.mark_full_redraw();
        }

        // Full-frame render path (synchronizes FLIP_SEQUENTIAL backbuffers cleanly)
        let had_dynamic_overlay = self.menu.is_some()
            || self.drag.is_some()
            || self.is_searching()
            || self.page_offset.vel.abs() >= 1e-4
            || (self.page_offset.pos - self.current_page as f32).abs() >= 1e-3;
        self.pending_dirty_tiles.clear();
        self.prev_dirty_tiles.clear();

        let w = self.renderer.width_dip();
        let h = self.renderer.height_dip();

        // Layer 2 (ui_visual) always renders crisp alpha=1.0 icons & HUD on a 100% transparent
        // swapchain; DirectComposition hardware drives the wallpaper fade + UI zoom & opacity!
        let alpha = 1.0f32;
        self.renderer.begin_frame();
        self.renderer.set_transform(&mat_identity());

        let dragged_id = self
            .drag
            .as_ref()
            .filter(|d| d.active)
            .map(|d| d.item_id.clone());

        if self.filtered_indices.is_empty() {
            if self.is_searching() {
                self.draw_web_search_card(w, h, alpha);
            } else {
                self.renderer.draw_text_in_rect(
                    "桌面暂无应用快捷方式",
                    &self.renderer.fmt_empty,
                    rect(0.0, h * 0.42, w, h * 0.52),
                    rgba(1.0, 1.0, 1.0, 0.72),
                );
            }
        } else {
            // Draw non-dragged tiles first
            let mut dragged_render: Option<usize> = None;
            let count = self.filtered_indices.len();
            for pos in 0..count {
                let item_idx = self.filtered_indices[pos];
                let item_id = self.items[item_idx].id.clone();
                if dragged_id.as_deref() == Some(item_id.as_str()) {
                    dragged_render = Some(item_idx);
                    continue;
                }
                let (sx, sy, sscale, shover) = if let Some(slot) = self.visuals.get(&item_id) {
                    (slot.x.pos, slot.y.pos, slot.scale.pos, slot.hover.pos.clamp(0.0, 1.0))
                } else {
                    let (tx, ty) = self.slot_center(&layout, pos, self.page_offset.pos);
                    (tx, ty, 1.0, 0.0)
                };
                // Skip off-screen icons from distant pages
                if sx + layout.cell_w < -40.0 || sx - layout.cell_w > w + 40.0 {
                    continue;
                }
                let is_selected = self.selected_idx == Some(pos);
                self.draw_app_tile(item_idx, sx, sy, sscale, shover, is_selected, false, alpha, &layout);
            }

            // Draw dragged tile last on top of all other tiles
            if let (Some(item_idx), Some(ref drag)) = (dragged_render, &self.drag) {
                let scale = self
                    .visuals
                    .get(&self.items[item_idx].id)
                    .map(|s| s.scale.pos)
                    .unwrap_or(1.14);
                let (gx, gy) = (drag.cur_x - drag.grab_dx, drag.cur_y - drag.grab_dy);
                self.draw_app_tile(
                    item_idx,
                    gx,
                    gy,
                    scale,
                    1.0,
                    false,
                    true,
                    alpha,
                    &layout,
                );
            }
        }

        // HUD elements (search bar, corner controls, page dots, menus)
        self.renderer.set_transform(&mat_identity());
        self.draw_search_bar(&layout, 0.0, alpha);
        self.draw_corner_buttons(&layout, 0.0, alpha);
        self.draw_page_dots(&layout, alpha);
        self.draw_context_menu(alpha);

        // Auto-recover from GPU device reset / D2DERR_RECREATE_TARGET (e.g. sleep/wake, 3D game exit, GPU switch)
        if self.renderer.end_frame() {
            let shared_ph = icon_loader::make_fallback_icon(64);
            let _ = self.renderer.ensure_icon(SHARED_PLACEHOLDER_KEY, &shared_ph);
            for (id, px) in &self.icon_cache {
                let _ = self.renderer.ensure_icon(id, px);
            }
            self.wallpaper_key = None;
            self.spawn_wallpaper_refresh(true);
            if self.state == VisibilityState::Open {
                self.renderer.set_presentation_state(1.0, 1.0, 1.0);
            }
            self.mark_full_redraw();
            self.needs_render = true;
            self.ensure_anim_timer();
        } else if had_dynamic_overlay {
            self.full_frames_remaining = 2;
        } else {
            self.full_frames_remaining = self.full_frames_remaining.saturating_sub(1);
        }
    }

    fn web_search_card_rects(&self, w: f32, h: f32) -> (D2D_RECT_F, D2D_RECT_F, [D2D_RECT_F; 3]) {
        let card_w = (w * 0.36).clamp(360.0, 480.0);
        let card_h = 152.0;
        let left = (w - card_w) * 0.5;
        let top = (h * 0.35).clamp(130.0, (h - card_h - 80.0).max(130.0));
        let card = rect(left, top, left + card_w, top + card_h);
        let btn = rect(left + 20.0, top + 46.0, left + card_w - 20.0, top + 92.0);
        let pill_w = 78.0;
        let pill_h = 28.0;
        let gap = 10.0;
        let total_pills_w = pill_w * 3.0 + gap * 2.0;
        let px0 = left + (card_w - total_pills_w) * 0.5;
        let py0 = top + 108.0;
        let pills = [
            rect(px0, py0, px0 + pill_w, py0 + pill_h),
            rect(px0 + pill_w + gap, py0, px0 + pill_w * 2.0 + gap, py0 + pill_h),
            rect(
                px0 + (pill_w + gap) * 2.0,
                py0,
                px0 + total_pills_w,
                py0 + pill_h,
            ),
        ];
        (card, btn, pills)
    }

    fn draw_web_search_card(&self, w: f32, h: f32, alpha: f32) {
        let query = self.effective_query();
        let query_trimmed = query.trim();
        let (card, btn, pills) = self.web_search_card_rects(w, h);

        // Frosted floating action card
        self.renderer
            .fill_rounded_rect(card, 18.0, rgba(1.0, 1.0, 1.0, 0.10 * alpha));
        self.renderer
            .stroke_rounded_rect(card, 18.0, 1.0, rgba(1.0, 1.0, 1.0, 0.20 * alpha));

        self.renderer.draw_text_in_rect(
            "未找到匹配的本地应用",
            &self.renderer.fmt_hint,
            rect(card.left + 16.0, card.top + 14.0, card.right - 16.0, card.top + 36.0),
            rgba(1.0, 1.0, 1.0, 0.64 * alpha),
        );

        // Primary web search / direct URL button
        let btn_hov = self.hover_web_btn == Some(0);
        self.renderer.fill_rounded_rect(
            btn,
            12.0,
            rgba(0.36, 0.64, 1.0, (if btn_hov { 0.42 } else { 0.28 }) * alpha),
        );
        self.renderer.stroke_rounded_rect(
            btn,
            12.0,
            1.0,
            rgba(0.72, 0.88, 1.0, (if btn_hov { 0.72 } else { 0.46 }) * alpha),
        );

        // Minimalist globe icon on left of primary button
        let gcx = btn.left + 22.0;
        let gcy = (btn.top + btn.bottom) * 0.5;
        let gcol = rgba(1.0, 1.0, 1.0, 0.92 * alpha);
        self.renderer.stroke_circle(gcx, gcy, 7.5, 1.35, gcol);
        self.renderer
            .draw_line(gcx - 7.0, gcy, gcx + 7.0, gcy, 1.1, gcol);
        self.renderer
            .draw_line(gcx, gcy - 7.0, gcx, gcy + 7.0, 1.1, gcol);

        let is_direct_url = detect_direct_url(query_trimmed).is_some();
        let eng_label = engine_display_name(&self.config.web_search_engine);
        let snippet: String = if query_trimmed.chars().count() > 22 {
            format!("{}…", query_trimmed.chars().take(21).collect::<String>())
        } else {
            query_trimmed.to_string()
        };
        let label = if is_direct_url {
            format!("直接打开网址「{}」", snippet)
        } else {
            format!("使用 {} 搜索「{}」", eng_label, snippet)
        };
        self.renderer.draw_text_in_rect(
            &label,
            &self.renderer.fmt_menu,
            rect(btn.left + 38.0, btn.top, btn.right - 74.0, btn.bottom),
            rgba(1.0, 1.0, 1.0, 0.98 * alpha),
        );

        // Right-aligned Enter keycap badge
        let badge = rect(btn.right - 66.0, btn.top + 10.0, btn.right - 10.0, btn.bottom - 10.0);
        self.renderer
            .fill_rounded_rect(badge, 6.0, rgba(1.0, 1.0, 1.0, 0.16 * alpha));
        self.renderer.draw_text_in_rect(
            "Enter ↵",
            &self.renderer.fmt_hint,
            badge,
            rgba(1.0, 1.0, 1.0, 0.88 * alpha),
        );

        // Engine switcher pills: Bing / Baidu / Google
        const ENGINES: [(&str, &str); 3] = [
            ("bing", "必应"),
            ("baidu", "百度"),
            ("google", "Google"),
        ];
        for (i, ((id, name), &pr)) in ENGINES.iter().zip(pills.iter()).enumerate() {
            let active = self.config.web_search_engine.eq_ignore_ascii_case(id);
            let hov = self.hover_web_btn == Some((i + 1) as u8);
            let bg = if active {
                rgba(0.42, 0.72, 1.0, (if hov { 0.40 } else { 0.30 }) * alpha)
            } else {
                rgba(1.0, 1.0, 1.0, (if hov { 0.18 } else { 0.08 }) * alpha)
            };
            let rim = if active {
                rgba(0.75, 0.90, 1.0, 0.56 * alpha)
            } else {
                rgba(1.0, 1.0, 1.0, 0.16 * alpha)
            };
            self.renderer.fill_rounded_rect(pr, 9.0, bg);
            self.renderer.stroke_rounded_rect(pr, 9.0, 1.0, rim);
            self.renderer.draw_text_in_rect(
                name,
                &self.renderer.fmt_hint,
                pr,
                rgba(1.0, 1.0, 1.0, (if active { 0.98 } else { 0.78 }) * alpha),
            );
        }
    }

    fn trigger_web_search(&mut self) {
        let q = self.effective_query();
        let trimmed = q.trim();
        if trimmed.is_empty() {
            return;
        }
        let url = build_web_search_url(trimmed, &self.config.web_search_engine);
        self.pending_web_url = Some(url);
        self.start_close(false);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_app_tile(
        &mut self,
        item_idx: usize,
        cx: f32,
        cy: f32,
        scale: f32,
        hover: f32,
        selected: bool,
        dragging: bool,
        alpha: f32,
        layout: &GridLayout,
    ) {
        let item_id = self.items[item_idx].id.clone();
        let item_name = self.items[item_idx].name.clone();
        let in_main_grid = self.items[item_idx].in_main_grid;
        let is_apps_folder = self.items[item_idx].is_apps_folder();
        let geom = tile_geometry(cx, cy, layout);
        let tile_r = geom.tile_r;

        // Subtle glass halo on hover / keyboard selection / drag
        let halo = hover.max(if selected { 0.85 } else { 0.0 });
        if halo > 0.01 {
            let bg_a = if dragging { 0.20 } else { 0.12 * halo } * alpha;
            let rim_a = if selected { 0.38 } else { 0.20 * halo } * alpha;
            self.renderer
                .fill_rounded_rect(tile_r, 16.0, rgba(1.0, 1.0, 1.0, bg_a));
            self.renderer
                .stroke_rounded_rect(tile_r, 16.0, 1.0, rgba(1.0, 1.0, 1.0, rim_a));
        }

        // Icon scaled cleanly around `geom.icon_r` center (shares exact geometry with hit_test_item!)
        let icon_s = layout.icon_size * scale;
        let icon_cx = (geom.icon_r.left + geom.icon_r.right) * 0.5;
        let icon_cy = (geom.icon_r.top + geom.icon_r.bottom) * 0.5;
        let icon_r = rect(
            icon_cx - icon_s * 0.5,
            icon_cy - icon_s * 0.5,
            icon_cx + icon_s * 0.5,
            icon_cy + icon_s * 0.5,
        );

        if let Some(bmp) = self.tile_bitmap_for(&item_id) {
            self.renderer.draw_bitmap(bmp, icon_r, alpha);
        }

        // Subtle frosted corner pill on search-only hits (system/store or hidden desktop apps)
        if !in_main_grid {
            let tag = if is_apps_folder { "系统" } else { "隐藏" };
            let pill_w = 32.0;
            let pill_h = 16.0;
            let pr = rect(
                (icon_r.right - pill_w * 0.65).min(tile_r.right - pill_w - 4.0),
                (icon_r.top - 4.0).max(tile_r.top + 4.0),
                (icon_r.right - pill_w * 0.65).min(tile_r.right - pill_w - 4.0) + pill_w,
                (icon_r.top - 4.0).max(tile_r.top + 4.0) + pill_h,
            );
            self.renderer
                .fill_rounded_rect(pr, 8.0, rgba(0.16, 0.34, 0.58, 0.82 * alpha));
            self.renderer
                .stroke_rounded_rect(pr, 8.0, 0.8, rgba(0.75, 0.90, 1.0, 0.42 * alpha));
            self.renderer.draw_text_in_rect(
                tag,
                &self.renderer.fmt_hint,
                pr,
                rgba(0.92, 0.97, 1.0, 0.95 * alpha),
            );
        }

        // Crisp 2-line centered label with drop shadow (uses cached DirectWrite IDWriteTextLayout!)
        let label_w = (geom.label_r.right - geom.label_r.left).max(16.0);
        let label_top = geom.label_r.top;
        let label_h = (geom.label_r.bottom - geom.label_r.top).max(16.0);
        if let Some(text_layout) =
            self.renderer
                .get_or_create_label_layout(&item_id, &item_name, label_w, label_h)
        {
            let lx = geom.label_r.left;
            self.renderer
                .draw_layout(&text_layout, lx, label_top + 1.0, rgba(0.0, 0.0, 0.0, 0.58 * alpha));
            self.renderer
                .draw_layout(&text_layout, lx, label_top, rgba(1.0, 1.0, 1.0, 0.96 * alpha));
        }
    }

    fn draw_search_bar(&self, layout: &GridLayout, slide_y: f32, alpha: f32) {
        let r = rect(
            layout.search_rect.left,
            layout.search_rect.top + slide_y,
            layout.search_rect.right,
            layout.search_rect.bottom + slide_y,
        );
        let radius = (r.bottom - r.top) * 0.5;

        // Frosted glass pill
        self.renderer
            .fill_rounded_rect(r, radius, rgba(1.0, 1.0, 1.0, 0.14 * alpha));
        let border_a = if self.is_searching() { 0.42 } else { 0.24 };
        self.renderer
            .stroke_rounded_rect(r, radius, 1.0, rgba(1.0, 1.0, 1.0, border_a * alpha));

        // Magnifying glass vector icon
        let mag_cx = r.left + 21.0;
        let mag_cy = (r.top + r.bottom) * 0.5 - 1.0;
        let icon_col = rgba(1.0, 1.0, 1.0, 0.72 * alpha);
        self.renderer.stroke_circle(mag_cx, mag_cy, 5.5, 1.5, icon_col);
        self.renderer
            .draw_line(mag_cx + 4.0, mag_cy + 4.0, mag_cx + 8.0, mag_cy + 8.0, 1.6, icon_col);

        let text_left = r.left + 38.0;
        let text_right = if self.is_searching() {
            r.right - 34.0
        } else {
            r.right - 16.0
        };
        let text_rect = rect(text_left, r.top, text_right, r.bottom);

        let display_text = self.effective_query();
        if display_text.is_empty() {
            self.renderer.draw_text_in_rect(
                "搜索全部应用（支持拼音首字母）...",
                &self.renderer.fmt_search,
                text_rect,
                rgba(1.0, 1.0, 1.0, 0.54 * alpha),
            );
        } else {
            let avail_w = (text_right - text_left).max(16.0);
            let (_, scroll_x, caret_rel_x) = self.search_text_scroll_metrics(&display_text, avail_w);
            if let Some(tl) = self.renderer.create_layout_no_trim(
                &display_text,
                &self.renderer.fmt_search,
                10_000.0,
                r.bottom - r.top,
            ) {
                self.renderer.push_clip(text_rect);
                let draw_x = text_left - scroll_x;
                let caret_x = text_left + caret_rel_x;
                if self.query_selected_all && !self.query.is_empty() {
                    self.renderer.fill_rounded_rect(
                        rect(draw_x.max(text_left) - 2.0, r.top + 8.0, caret_x + 2.0, r.bottom - 8.0),
                        4.0,
                        rgba(0.35, 0.62, 1.0, 0.36 * alpha),
                    );
                }
                self.renderer
                    .draw_layout(&tl, draw_x, r.top, rgba(1.0, 1.0, 1.0, 0.96 * alpha));
                if !self.ime_comp.is_empty() {
                    // Subtle underline during active Chinese IME composition using the exact same scroll_x
                    let mut base_w = 0.0f32;
                    if !self.query.is_empty() {
                        if let Some(ql) = self.renderer.create_layout_no_trim(
                            &self.query,
                            &self.renderer.fmt_search,
                            10_000.0,
                            r.bottom - r.top,
                        ) {
                            unsafe {
                                let mut qm =
                                    windows::Win32::Graphics::DirectWrite::DWRITE_TEXT_METRICS::default();
                                if ql.GetMetrics(&mut qm).is_ok() {
                                    base_w = qm.widthIncludingTrailingWhitespace;
                                }
                            }
                        }
                    }
                    let u_y = r.bottom - 9.0;
                    self.renderer.draw_line(
                        (draw_x + base_w).max(text_left),
                        u_y,
                        caret_x,
                        u_y,
                        1.4,
                        rgba(0.65, 0.85, 1.0, 0.9 * alpha),
                    );
                }
                if self.caret_visible {
                    self.renderer.draw_line(
                        caret_x,
                        r.top + 10.0,
                        caret_x,
                        r.bottom - 10.0,
                        1.5,
                        rgba(1.0, 1.0, 1.0, 0.9 * alpha),
                    );
                }
                self.renderer.pop_clip();
            }

            // Clear 'x' button inside search pill
            let cx = r.right - 19.0;
            let cy = (r.top + r.bottom) * 0.5;
            if self.hover_toolbar == Some(3) {
                self.renderer
                    .fill_circle(cx, cy, 10.0, rgba(1.0, 1.0, 1.0, 0.22 * alpha));
            }
            let xcol = rgba(1.0, 1.0, 1.0, 0.78 * alpha);
            self.renderer.draw_line(cx - 4.0, cy - 4.0, cx + 4.0, cy + 4.0, 1.5, xcol);
            self.renderer.draw_line(cx + 4.0, cy - 4.0, cx - 4.0, cy + 4.0, 1.5, xcol);
        }
    }

    fn draw_corner_buttons(&self, layout: &GridLayout, slide_y: f32, alpha: f32) {
        // 1. Minimalist "打开桌面文件夹" button
        let bf = rect(
            layout.btn_folder.left,
            layout.btn_folder.top + slide_y,
            layout.btn_folder.right,
            layout.btn_folder.bottom + slide_y,
        );
        let hf = self.hover_toolbar == Some(1);
        self.renderer.fill_rounded_rect(
            bf,
            18.0,
            rgba(1.0, 1.0, 1.0, (if hf { 0.22 } else { 0.10 }) * alpha),
        );
        self.renderer.stroke_rounded_rect(
            bf,
            18.0,
            1.0,
            rgba(1.0, 1.0, 1.0, (if hf { 0.38 } else { 0.18 }) * alpha),
        );
        // Clean folder glyph
        let fcx = (bf.left + bf.right) * 0.5;
        let fcy = (bf.top + bf.bottom) * 0.5;
        let fcol = rgba(1.0, 1.0, 1.0, (if hf { 0.96 } else { 0.76 }) * alpha);
        self.renderer.stroke_rounded_rect(
            rect(fcx - 7.5, fcy - 4.5, fcx + 7.5, fcy + 6.0),
            2.2,
            1.4,
            fcol,
        );
        self.renderer
            .draw_line(fcx - 7.0, fcy - 6.5, fcx - 1.5, fcy - 6.5, 1.5, fcol);

        // 2. Minimalist settings / more button (three horizontal dots)
        let bs = rect(
            layout.btn_settings.left,
            layout.btn_settings.top + slide_y,
            layout.btn_settings.right,
            layout.btn_settings.bottom + slide_y,
        );
        let hs = self.hover_toolbar == Some(2) || self.menu.is_some();
        self.renderer.fill_rounded_rect(
            bs,
            18.0,
            rgba(1.0, 1.0, 1.0, (if hs { 0.22 } else { 0.10 }) * alpha),
        );
        self.renderer.stroke_rounded_rect(
            bs,
            18.0,
            1.0,
            rgba(1.0, 1.0, 1.0, (if hs { 0.38 } else { 0.18 }) * alpha),
        );
        let scx = (bs.left + bs.right) * 0.5;
        let scy = (bs.top + bs.bottom) * 0.5;
        let scol = rgba(1.0, 1.0, 1.0, (if hs { 0.96 } else { 0.76 }) * alpha);
        for dx in [-5.5f32, 0.0, 5.5] {
            self.renderer.fill_circle(scx + dx, scy, 1.6, scol);
        }

        // Subtle floating tooltip under hovered corner button
        if self.menu.is_none() {
            if hf {
                self.draw_tooltip(fcx, bf.bottom + 8.0, "打开桌面文件夹", alpha);
            } else if hs && self.hover_toolbar == Some(2) {
                self.draw_tooltip(scx - 8.0, bs.bottom + 8.0, "设置", alpha);
            }
        }
    }

    fn draw_tooltip(&self, cx: f32, top: f32, text: &str, alpha: f32) {
        let w = (text.chars().count() as f32 * 13.0 + 18.0).clamp(52.0, 150.0);
        let max_r = self.renderer.width_dip() - 12.0;
        let left = (cx - w * 0.5).clamp(12.0, max_r - w);
        let r = rect(left, top, left + w, top + 26.0);
        self.renderer
            .fill_rounded_rect(r, 8.0, rgba(0.08, 0.10, 0.15, 0.84 * alpha));
        self.renderer
            .stroke_rounded_rect(r, 8.0, 1.0, rgba(1.0, 1.0, 1.0, 0.18 * alpha));
        self.renderer
            .draw_text_in_rect(text, &self.renderer.fmt_hint, r, rgba(1.0, 1.0, 1.0, 0.92 * alpha));
    }

    fn draw_page_dots(&self, layout: &GridLayout, alpha: f32) {
        let total = self.total_pages(layout);
        if total <= 1 {
            return;
        }
        let dots = visible_page_dots(total, self.current_page, self.renderer.width_dip());
        let y = layout.dots_y;
        for (p, x) in dots {
            let active = p == self.current_page;
            let r = if active { 4.2 } else { 3.2 };
            let a = if active { 0.95 } else { 0.34 };
            self.renderer
                .fill_circle(x, y, r, rgba(1.0, 1.0, 1.0, a * alpha));
        }
    }

    fn draw_context_menu(&self, alpha: f32) {
        let Some(ref menu) = self.menu else {
            return;
        };
        let row_h = 34.0;
        let pad_y = 6.0;
        let box_r = rect(menu.x, menu.y, menu.x + menu.width, menu.y + menu.visible_h);
        // Subtle shadow
        self.renderer.fill_rounded_rect(
            rect(box_r.left + 2.0, box_r.top + 6.0, box_r.right + 2.0, box_r.bottom + 8.0),
            12.0,
            rgba(0.0, 0.0, 0.0, 0.36 * alpha),
        );
        // Frosted dark menu panel
        self.renderer
            .fill_rounded_rect(box_r, 12.0, rgba(0.11, 0.13, 0.19, 0.94 * alpha));
        self.renderer
            .stroke_rounded_rect(box_r, 12.0, 1.0, rgba(1.0, 1.0, 1.0, 0.18 * alpha));

        let clip_r = rect(box_r.left + 2.0, box_r.top + 4.0, box_r.right - 2.0, box_r.bottom - 4.0);
        self.renderer.push_clip(clip_r);
        let mut y = menu.y + pad_y - menu.scroll_y;
        for (idx, entry) in menu.entries.iter().enumerate() {
            if entry.separator_before {
                let sep_y = y + 4.5;
                self.renderer.draw_line(
                    menu.x + 12.0,
                    sep_y,
                    menu.x + menu.width - 12.0,
                    sep_y,
                    1.0,
                    rgba(1.0, 1.0, 1.0, 0.12 * alpha),
                );
                y += 9.0;
            }
            let item_r = rect(menu.x + 5.0, y, menu.x + menu.width - 5.0, y + row_h);
            if item_r.bottom >= box_r.top && item_r.top <= box_r.bottom {
                if menu.hovered == Some(idx) {
                    self.renderer
                        .fill_rounded_rect(item_r, 7.0, rgba(1.0, 1.0, 1.0, 0.14 * alpha));
                }
                let prefix = if entry.checked { "✓  " } else { "    " };
                let text = format!("{}{}", prefix, entry.label);
                let is_quit = matches!(entry.action, MenuAction::QuitApp);
                let col = if is_quit {
                    rgba(1.0, 0.54, 0.54, 0.95 * alpha)
                } else {
                    rgba(1.0, 1.0, 1.0, 0.94 * alpha)
                };
                self.renderer.draw_text_in_rect(
                    &text,
                    &self.renderer.fmt_menu,
                    rect(item_r.left + 8.0, item_r.top, item_r.right - 8.0, item_r.bottom),
                    col,
                );
            }
            y += row_h;
        }
        self.renderer.pop_clip();

        // Subtle scrollbar thumb when menu scrolls on compact screens
        if menu.content_h > menu.visible_h + 1.0 {
            let track_h = (menu.visible_h - 16.0).max(20.0);
            let max_scroll = (menu.content_h - menu.visible_h).max(1.0);
            let thumb_h = (track_h * (menu.visible_h / menu.content_h)).clamp(20.0, track_h);
            let thumb_y = menu.y + 8.0 + (menu.scroll_y / max_scroll) * (track_h - thumb_h);
            self.renderer.fill_rounded_rect(
                rect(box_r.right - 5.0, thumb_y, box_r.right - 2.0, thumb_y + thumb_h),
                1.5,
                rgba(1.0, 1.0, 1.0, 0.34 * alpha),
            );
        }
    }

    fn hit_test_menu(&self, x: f32, y: f32) -> Option<usize> {
        let menu = self.menu.as_ref()?;
        let box_r = rect(menu.x, menu.y, menu.x + menu.width, menu.y + menu.visible_h);
        if !point_in_rect(x, y, box_r) {
            return None;
        }
        let row_h = 34.0;
        let pad_y = 6.0;
        let mut cy = menu.y + pad_y - menu.scroll_y;
        for (idx, entry) in menu.entries.iter().enumerate() {
            if entry.separator_before {
                cy += 9.0;
            }
            let item_r = rect(menu.x + 5.0, cy, menu.x + menu.width - 5.0, cy + row_h);
            if point_in_rect(x, y, item_r) {
                return Some(idx);
            }
            cy += row_h;
        }
        None
    }

    fn hit_test_item(&self, x: f32, y: f32) -> Option<(usize, usize)> {
        let layout = self.compute_layout();

        for (pos, &item_idx) in self.filtered_indices.iter().enumerate() {
            let id = &self.items[item_idx].id;
            let (cx, cy) = if let Some(slot) = self.visuals.get(id) {
                (slot.x.pos, slot.y.pos)
            } else {
                self.slot_center(&layout, pos, self.page_offset.pos)
            };
            let geom = tile_geometry(cx, cy, &layout);
            if point_in_rect(x, y, geom.tile_r) {
                return Some((pos, item_idx));
            }
        }
        None
    }

    fn hit_test_page_dot(&self, x: f32, y: f32, layout: &GridLayout) -> Option<usize> {
        let total = self.total_pages(layout);
        if total <= 1 {
            return None;
        }
        if (y - layout.dots_y).abs() > 14.0 {
            return None;
        }
        for (p, px) in visible_page_dots(total, self.current_page, self.renderer.width_dip()) {
            if (x - px).abs() <= 9.0 {
                return Some(p);
            }
        }
        None
    }

    fn open_settings_menu(&mut self, anchor_x: f32, anchor_y: f32) {
        self.vault_state = VaultState::load();
        let collected = self.vault_state.collected;
        let auto_collect = self.vault_state.auto_collect_new;
        let pure_wallpaper = !desktop_icons::are_desktop_icons_visible();
        let auto_on = autostart::is_autostart_enabled();
        let (dock_on, top_bar_on, dock_auto_hide, dock_on_desk, win_key_lp, hide_native_tb) = self
            .dock
            .as_ref()
            .map(|d| {
                let c = d.config_snapshot();
                (
                    c.enabled,
                    c.top_bar_enabled,
                    c.auto_hide,
                    c.dock_always_on_desktop,
                    c.win_key_launchpad,
                    c.hide_native_taskbar,
                )
            })
            .unwrap_or((false, true, true, true, true, false));

        let mut entries = vec![
            MenuEntry {
                label: if collected {
                    "还原桌面应用图标（按原位置）".to_string()
                } else {
                    "收纳桌面应用到启动台".to_string()
                },
                checked: collected,
                separator_before: false,
                action: MenuAction::CollectOrRestoreApps,
            },
            MenuEntry {
                label: "自动收纳新装软件快捷方式".to_string(),
                checked: auto_collect,
                separator_before: false,
                action: MenuAction::ToggleAutoCollect,
            },
            MenuEntry {
                label: "临时隐藏全部桌面图标（纯壁纸）".to_string(),
                checked: pure_wallpaper,
                separator_before: true,
                action: MenuAction::TogglePureWallpaper,
            },
        ];

        if self.dock.is_some() {
            entries.push(MenuEntry {
                label: "启用液态玻璃 Dock 栏".to_string(),
                checked: dock_on,
                separator_before: true,
                action: MenuAction::ToggleDockEnabled,
            });
            entries.push(MenuEntry {
                label: "启用顶部 macOS 状态横条".to_string(),
                checked: top_bar_on,
                separator_before: false,
                action: MenuAction::ToggleTopBarEnabled,
            });
            entries.push(MenuEntry {
                label: "自动隐藏 Dock（触底呼出）".to_string(),
                checked: dock_auto_hide,
                separator_before: false,
                action: MenuAction::ToggleDockAutoHide,
            });
            entries.push(MenuEntry {
                label: "回到桌面时常驻 Dock".to_string(),
                checked: dock_on_desk,
                separator_before: false,
                action: MenuAction::ToggleDockOnDesktop,
            });
            entries.push(MenuEntry {
                label: "Win 键呼出启动台（屏蔽开始菜单）".to_string(),
                checked: win_key_lp,
                separator_before: false,
                action: MenuAction::ToggleWinKeyLaunchpad,
            });
            entries.push(MenuEntry {
                label: "屏蔽 Windows 自带任务栏".to_string(),
                checked: hide_native_tb,
                separator_before: false,
                action: MenuAction::ToggleHideNativeTaskbar,
            });
        }

        entries.extend([
            MenuEntry {
                label: "按同类相关性重新排序".to_string(),
                checked: !self.config.custom_order_enabled,
                separator_before: true,
                action: MenuAction::SortByAffinity,
            },
        ]);
        if !self.config.hidden_items.is_empty() {
            entries.push(MenuEntry {
                label: format!("恢复已隐藏图标（{}）", self.config.hidden_items.len()),
                checked: false,
                separator_before: false,
                action: MenuAction::RestoreHiddenItems,
            });
        }
        entries.extend([
            MenuEntry {
                label: "打开桌面文件夹".to_string(),
                checked: false,
                separator_before: true,
                action: MenuAction::OpenDesktopFolder,
            },
            MenuEntry {
                label: "开机无感自启动".to_string(),
                checked: auto_on,
                separator_before: false,
                action: MenuAction::ToggleAutostart,
            },
            MenuEntry {
                label: "刷新应用列表".to_string(),
                checked: false,
                separator_before: false,
                action: MenuAction::RefreshApps,
            },
            MenuEntry {
                label: "退出 DeskPad".to_string(),
                checked: false,
                separator_before: true,
                action: MenuAction::QuitApp,
            },
        ]);
        self.show_popup_menu(anchor_x, anchor_y, 276.0, entries);
    }

    fn open_item_menu(&mut self, anchor_x: f32, anchor_y: f32, item_idx: usize) {
        let Some(item) = self.items.get(item_idx) else {
            return;
        };
        let target = item.target.clone();
        let can_admin = item.can_run_as_admin();
        let file_path = item.file_path().map(PathBuf::from);
        let is_af = item.is_apps_folder();
        let in_grid = item.in_main_grid;
        let id = item.id.clone();
        let item_name = item.name.clone();

        let mut entries = vec![MenuEntry {
            label: "打开".to_string(),
            checked: false,
            separator_before: false,
            action: MenuAction::LaunchItem(target.clone(), false),
        }];
        if can_admin {
            entries.push(MenuEntry {
                label: "以管理员身份运行".to_string(),
                checked: false,
                separator_before: false,
                action: MenuAction::LaunchItem(target.clone(), true),
            });
        }
        let dock_pin_path = file_path.clone().or_else(|| match &target {
            LaunchTarget::AppsFolder { aumid, .. }
                if !aumid.starts_with("::{") && !aumid.starts_with("deskpad.sys:") =>
            {
                Some(PathBuf::from(format!("shell:AppsFolder\\{}", aumid)))
            }
            _ => None,
        });
        if let Some(ref fp) = file_path {
            entries.push(MenuEntry {
                label: "打开文件所在位置".to_string(),
                checked: false,
                separator_before: true,
                action: MenuAction::RevealItem(fp.clone()),
            });
        }
        if let Some(ref pin_p) = dock_pin_path {
            if let Some(ref dock) = self.dock {
                if let Some(pinned_key) = dock.is_path_pinned(pin_p) {
                    entries.push(MenuEntry {
                        label: "从程序坞取消固定".to_string(),
                        checked: false,
                        separator_before: file_path.is_none(),
                        action: MenuAction::UnpinFromDock(pinned_key),
                    });
                } else {
                    entries.push(MenuEntry {
                        label: "固定到程序坞".to_string(),
                        checked: false,
                        separator_before: file_path.is_none(),
                        action: MenuAction::PinToDock(pin_p.clone(), item_name),
                    });
                }
            }
        }

        // Plan A curation actions: pin system/store search hits into main grid, unpin, or hide
        if is_af && !in_grid {
            entries.push(MenuEntry {
                label: "固定到启动台".to_string(),
                checked: false,
                separator_before: true,
                action: MenuAction::PinSystemApp(id),
            });
        } else if is_af && in_grid {
            entries.push(MenuEntry {
                label: "从启动台取消固定".to_string(),
                checked: false,
                separator_before: true,
                action: MenuAction::UnpinSystemApp(id),
            });
        } else if !is_af && in_grid {
            entries.push(MenuEntry {
                label: "从启动台隐藏".to_string(),
                checked: false,
                separator_before: true,
                action: MenuAction::HideItem(id),
            });
        } else if !is_af && !in_grid && self.config.is_item_hidden(&id) {
            entries.push(MenuEntry {
                label: "恢复显示到启动台".to_string(),
                checked: false,
                separator_before: true,
                action: MenuAction::UnhideItem(id),
            });
        }

        self.show_popup_menu(anchor_x, anchor_y, 214.0, entries);
    }

    fn show_popup_menu(&mut self, anchor_x: f32, anchor_y: f32, width: f32, entries: Vec<MenuEntry>) {
        let mut content_h: f32 = 12.0;
        for e in &entries {
            if e.separator_before {
                content_h += 9.0;
            }
            content_h += 34.0;
        }
        let view_h = self.renderer.height_dip();
        let max_vis_h = (view_h - 24.0).max(120.0);
        let visible_h = content_h.min(max_vis_h);
        let max_x = (self.renderer.width_dip() - width - 12.0).max(12.0);
        let max_y = (view_h - visible_h - 12.0).max(12.0);
        self.menu = Some(ContextMenu {
            x: anchor_x.clamp(12.0, max_x),
            y: anchor_y.clamp(12.0, max_y),
            width,
            content_h,
            visible_h,
            scroll_y: 0.0,
            entries,
            hovered: None,
        });
        self.render_frame();
    }

    fn execute_menu_action(&mut self, action: MenuAction) {
        self.menu = None;
        match action {
            MenuAction::CollectOrRestoreApps => {
                self.pending_vault_action = Some(!self.vault_state.collected);
                self.start_close(false);
            }
            MenuAction::ToggleAutoCollect => {
                let next = !self.vault_state.auto_collect_new;
                self.vault_state = app_vault::set_auto_collect_new(next);
            }
            MenuAction::TogglePureWallpaper => {
                let visible = desktop_icons::are_desktop_icons_visible();
                desktop_icons::set_desktop_icons_visible(!visible);
            }
            MenuAction::ToggleDockEnabled => {
                if let Some(ref mut dock) = self.dock {
                    let next = !dock.config_snapshot().enabled;
                    dock.set_enabled(next);
                }
            }
            MenuAction::ToggleTopBarEnabled => {
                if let Some(ref mut dock) = self.dock {
                    let next = !dock.config_snapshot().top_bar_enabled;
                    dock.set_top_bar_enabled(next);
                }
            }
            MenuAction::ToggleDockAutoHide => {
                if let Some(ref mut dock) = self.dock {
                    let next = !dock.config_snapshot().auto_hide;
                    dock.set_auto_hide(next);
                }
            }
            MenuAction::ToggleDockOnDesktop => {
                if let Some(ref mut dock) = self.dock {
                    let next = !dock.config_snapshot().dock_always_on_desktop;
                    dock.set_always_on_desktop(next);
                }
            }
            MenuAction::ToggleWinKeyLaunchpad => {
                if let Some(ref mut dock) = self.dock {
                    let next = !dock.config_snapshot().win_key_launchpad;
                    dock.set_win_key_launchpad(next);
                }
            }
            MenuAction::ToggleHideNativeTaskbar => {
                if let Some(ref mut dock) = self.dock {
                    let next = !dock.config_snapshot().hide_native_taskbar;
                    dock.set_hide_native_taskbar(next);
                }
            }
            MenuAction::OpenDesktopFolder => {
                self.pending_open_folder = true;
                self.start_close(false);
            }
            MenuAction::ToggleAutostart => {
                let on = autostart::is_autostart_enabled();
                autostart::set_autostart_enabled(!on);
            }
            MenuAction::SortByAffinity => {
                self.config.reset_to_affinity_sort();
                let mut main_slice: Vec<AppShortcut> =
                    self.items.drain(..self.main_grid_count).collect();
                self.config.apply_affinity_order(
                    &mut main_slice,
                    |it| it.id.as_str(),
                    |it| it.name.as_str(),
                    |it| it.affinity,
                );
                self.main_grid_count = main_slice.len();
                main_slice.extend(self.items.drain(..));
                self.items = main_slice;
                self.rebuild_filter();
                // Do NOT snap visual slots so icons fluidly spring-glide into category clusters!
                self.ensure_anim_timer();
            }
            MenuAction::RestoreHiddenItems => {
                self.config.clear_hidden_items();
                self.reload_shortcuts();
                self.ensure_anim_timer();
            }
            MenuAction::RefreshApps => {
                self.reload_shortcuts();
                self.snap_visual_slots();
                self.trigger_apps_folder_refresh();
            }
            MenuAction::QuitApp => {
                self.shutdown_for_quit();
                unsafe {
                    PostQuitMessage(0);
                }
                return;
            }
            MenuAction::LaunchItem(target, as_admin) => {
                self.pending_launch = Some((target, as_admin));
                self.start_close(false);
            }
            MenuAction::RevealItem(path) => {
                self.start_close(false);
                shortcuts::reveal_in_explorer(&path);
            }
            MenuAction::PinToDock(path, name) => {
                if let Some(ref mut dock) = self.dock {
                    dock.pin_path_from_launchpad(&path, &name);
                }
            }
            MenuAction::UnpinFromDock(match_key) => {
                if let Some(ref mut dock) = self.dock {
                    dock.unpin_by_match_key(&match_key);
                }
            }
            MenuAction::PinSystemApp(id) => {
                self.config.pin_system_app(&id);
                self.reload_shortcuts();
                self.ensure_anim_timer();
            }
            MenuAction::UnpinSystemApp(id) => {
                self.config.unpin_system_app(&id);
                self.reload_shortcuts();
                self.ensure_anim_timer();
            }
            MenuAction::HideItem(id) => {
                self.config.hide_item(&id);
                self.reload_shortcuts();
                self.ensure_anim_timer();
            }
            MenuAction::UnhideItem(id) => {
                self.config.unhide_item(&id);
                self.reload_shortcuts();
                self.ensure_anim_timer();
            }
        }
        self.render_frame();
    }

    fn dip_from_lparam(&self, lparam: LPARAM) -> (f32, f32) {
        let px = (lparam.0 & 0xFFFF) as i16 as f32;
        let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
        let scale = 96.0 / self.renderer.dpi;
        (px * scale, py * scale)
    }

    fn on_mouse_move(&mut self, x: f32, y: f32) {
        // Ignore the synthetic WM_MOUSEMOVE Windows emits on ShowWindow(SW_SHOW) when the cursor
        // hasn't physically moved yet -> guarantees ZERO D2D redraws during Launchpad's 220ms Opening!
        if !self.cursor_moved_since_open {
            let mut cur = POINT::default();
            unsafe {
                let _ = GetCursorPos(&mut cur);
            }
            let thresh = (4.0 * self.renderer.dpi / 96.0).round() as i32;
            if (cur.x - self.open_cursor_px.x).abs() < thresh
                && (cur.y - self.open_cursor_px.y).abs() < thresh
            {
                return;
            }
            self.cursor_moved_since_open = true;
        }

        self.mouse_x = x;
        self.mouse_y = y;

        // If popup menu is open, track menu item hover only
        if self.menu.is_some() {
            let hit = self.hit_test_menu(x, y);
            if let Some(ref mut m) = self.menu {
                if m.hovered != hit {
                    m.hovered = hit;
                    self.mark_full_redraw();
                    self.request_render();
                }
            }
            return;
        }

        // Handle active or pending drag-and-drop reordering
        let searching = self.is_searching();
        if let Some(ref mut drag) = self.drag {
            drag.cur_x = x;
            drag.cur_y = y;
            if !drag.active {
                let dist = ((x - drag.start_x).powi(2) + (y - drag.start_y).powi(2)).sqrt();
                if dist >= 6.0 && !searching {
                    drag.active = true;
                }
            }
            if drag.active {
                let item_id = drag.item_id.clone();
                self.reorder_dragged_item(&item_id, x, y);
                self.ensure_anim_timer();
                self.needs_render = true;
                return;
            }
        }

        let layout = self.compute_layout();
        let clear_rect = rect(
            layout.search_rect.right - 32.0,
            layout.search_rect.top,
            layout.search_rect.right,
            layout.search_rect.bottom,
        );

        let new_toolbar = if point_in_rect(x, y, layout.btn_folder) {
            Some(1)
        } else if point_in_rect(x, y, layout.btn_settings) {
            Some(2)
        } else if self.is_searching() && point_in_rect(x, y, clear_rect) {
            Some(3)
        } else {
            None
        };

        let new_web_btn = if new_toolbar.is_none() && self.is_searching() && self.filtered_indices.is_empty() {
            let (_, btn, pills) =
                self.web_search_card_rects(self.renderer.width_dip(), self.renderer.height_dip());
            if point_in_rect(x, y, btn) {
                Some(0)
            } else if point_in_rect(x, y, pills[0]) {
                Some(1)
            } else if point_in_rect(x, y, pills[1]) {
                Some(2)
            } else if point_in_rect(x, y, pills[2]) {
                Some(3)
            } else {
                None
            }
        } else {
            None
        };

        let new_hover_item = if new_toolbar.is_none() && new_web_btn.is_none() {
            self.hit_test_item(x, y)
                .map(|(_, idx)| self.items[idx].id.clone())
        } else {
            None
        };

        let toolbar_changed = new_toolbar != self.hover_toolbar || new_web_btn != self.hover_web_btn;
        let item_changed = new_hover_item != self.hover_item_id;
        if toolbar_changed || item_changed {
            let old_item = self.hover_item_id.take();
            self.hover_toolbar = new_toolbar;
            self.hover_item_id = new_hover_item;
            self.hover_web_btn = new_web_btn;
            if toolbar_changed {
                self.mark_full_redraw();
                self.request_render();
            } else {
                // Queue ONLY the old & new hovered tile slots for fast partial dirty-rect redraw!
                for target_id in [old_item.as_deref(), self.hover_item_id.as_deref()]
                    .into_iter()
                    .flatten()
                {
                    if let Some(pos) = self
                        .filtered_indices
                        .iter()
                        .position(|&idx| self.items[idx].id == target_id)
                    {
                        if !self.pending_dirty_tiles.contains(&pos) {
                            self.pending_dirty_tiles.push(pos);
                        }
                    }
                }
                self.ensure_anim_timer();
            }
        }
    }

    fn reorder_dragged_item(&mut self, item_id: &str, x: f32, y: f32) {
        if self.is_searching() || self.main_grid_count == 0 {
            return;
        }
        let layout = self.compute_layout();
        let col = ((x - layout.grid_left) / layout.cell_w)
            .floor()
            .clamp(0.0, (layout.cols - 1) as f32) as usize;
        let row = ((y - layout.grid_top) / layout.cell_h)
            .floor()
            .clamp(0.0, (layout.rows - 1) as f32) as usize;
        let mut target_idx = self.current_page * layout.per_page + row * layout.cols + col;
        target_idx = target_idx.min(self.main_grid_count - 1);

        if let Some(cur_idx) = self.items[..self.main_grid_count]
            .iter()
            .position(|it| it.id == item_id)
        {
            if cur_idx != target_idx {
                let moved = self.items.remove(cur_idx);
                self.items.insert(target_idx, moved);
                self.filtered_indices = (0..self.main_grid_count).collect();
            }
        }
    }

    fn on_lbutton_down(&mut self, x: f32, y: f32) {
        self.mouse_x = x;
        self.mouse_y = y;

        // Handle click inside/outside popup menu
        if self.menu.is_some() {
            if let Some(idx) = self.hit_test_menu(x, y) {
                let action = self.menu.as_ref().unwrap().entries[idx].action.clone();
                self.execute_menu_action(action);
            } else {
                self.menu = None;
                self.mark_full_redraw();
                self.render_frame();
            }
            return;
        }

        let layout = self.compute_layout();

        // Corner button: Open Desktop Folder
        if point_in_rect(x, y, layout.btn_folder) {
            self.pending_open_folder = true;
            self.start_close(false);
            return;
        }

        // Corner button: Settings popup
        if point_in_rect(x, y, layout.btn_settings) {
            self.open_settings_menu(layout.btn_settings.right - 266.0, layout.btn_settings.bottom + 8.0);
            return;
        }

        // Search bar click & clear button
        if point_in_rect(x, y, layout.search_rect) {
            if self.is_searching() && x >= layout.search_rect.right - 32.0 {
                self.query.clear();
                self.ime_comp.clear();
                self.rebuild_filter();
                self.render_frame();
            }
            return;
        }

        // Web Search / Direct URL action card when search matches 0 desktop apps
        if self.is_searching() && self.filtered_indices.is_empty() {
            let (card, btn, pills) =
                self.web_search_card_rects(self.renderer.width_dip(), self.renderer.height_dip());
            if point_in_rect(x, y, btn) {
                self.trigger_web_search();
                return;
            }
            const ENGINE_IDS: [&str; 3] = ["bing", "baidu", "google"];
            for (i, &pr) in pills.iter().enumerate() {
                if point_in_rect(x, y, pr) {
                    self.config.web_search_engine = ENGINE_IDS[i].to_string();
                    self.config.save();
                    self.request_render();
                    return;
                }
            }
            if point_in_rect(x, y, card) {
                return;
            }
        }

        // Page indicator dot click
        if let Some(page) = self.hit_test_page_dot(x, y, &layout) {
            self.set_current_page(page, true);
            return;
        }

        // App icon press (begins potential drag or click-to-launch)
        if let Some((pos, item_idx)) = self.hit_test_item(x, y) {
            let id = self.items[item_idx].id.clone();
            let (cx, cy) = self
                .visuals
                .get(&id)
                .map(|s| (s.x.pos, s.y.pos))
                .unwrap_or_else(|| self.slot_center(&layout, pos, self.page_offset.pos));
            self.drag = Some(DragState {
                item_id: id,
                start_x: x,
                start_y: y,
                cur_x: x,
                cur_y: y,
                grab_dx: x - cx,
                grab_dy: y - cy,
                active: false,
                edge_since: None,
            });
            unsafe {
                SetCapture(self.overlay_hwnd);
            }
            return;
        }

        // Clicked empty frosted background -> smoothly dismiss Launchpad!
        self.start_close(false);
    }

    fn on_lbutton_up(&mut self, x: f32, y: f32) {
        self.mouse_x = x;
        self.mouse_y = y;

        let Some(drag) = self.drag.take() else {
            return;
        };
        unsafe {
            let _ = ReleaseCapture();
        }

        if drag.active {
            // Update visual slot to dropped position so it glides neatly into its new grid slot
            if let Some(slot) = self.visuals.get_mut(&drag.item_id) {
                slot.x.snap(drag.cur_x - drag.grab_dx);
                slot.y.snap(drag.cur_y - drag.grab_dy);
            }
            // Persist custom order for main-grid items immediately
            self.config.update_order_from_ids(
                self.items[..self.main_grid_count]
                    .iter()
                    .map(|it| it.id.clone()),
            );
            self.ensure_anim_timer();
            self.render_frame();
        } else {
            // Normal click -> launch app and smoothly close Launchpad!
            if let Some(item) = self.items.iter().find(|it| it.id == drag.item_id) {
                self.pending_launch = Some((item.target.clone(), false));
                self.start_close(false);
            }
        }
    }

    fn on_rbutton_up(&mut self, x: f32, y: f32) {
        self.mouse_x = x;
        self.mouse_y = y;
        if let Some((_, item_idx)) = self.hit_test_item(x, y) {
            self.open_item_menu(x, y, item_idx);
        } else {
            self.open_settings_menu(x, y);
        }
    }

    fn on_mouse_wheel(&mut self, delta: i16, horizontal: bool) {
        if delta == 0 {
            return;
        }
        // QA-09: When a popup menu overflows on compact/high-DPI screens, wheel scrolls the menu!
        if let Some(ref mut menu) = self.menu {
            if !horizontal && menu.content_h > menu.visible_h + 0.5 {
                let max_scroll = (menu.content_h - menu.visible_h).max(0.0);
                let step = -(delta as f32 / 120.0) * 44.0;
                let next = (menu.scroll_y + step).clamp(0.0, max_scroll);
                if (next - menu.scroll_y).abs() > 0.25 {
                    menu.scroll_y = next;
                    self.render_frame();
                }
            }
            return;
        }
        let layout = self.compute_layout();
        let total = self.total_pages(&layout);
        if total <= 1 {
            return;
        }
        // QA-04: Accumulate fine-grained wheel/touchpad deltas cleanly on both axes so
        // 4 x (-30) matches 1 x (-120) and 1 x (-240) matches 2 x (-120)!
        if self.last_wheel_at.elapsed() > Duration::from_millis(350) {
            self.wheel_accum_y = 0;
            self.wheel_accum_x = 0;
        }
        self.last_wheel_at = Instant::now();
        let d = delta as i32;
        let accum = if horizontal {
            &mut self.wheel_accum_x
        } else {
            &mut self.wheel_accum_y
        };
        if *accum != 0 && accum.signum() != d.signum() {
            *accum = 0;
        }
        *accum += d;
        let notches = *accum / 120;
        if notches == 0 {
            return;
        }
        *accum %= 120;

        // Vertical wheel down (negative) advances pages; horizontal right (positive) advances pages
        let page_delta = if horizontal { notches } else { -notches };
        let new_page = (self.current_page as isize + page_delta as isize)
            .clamp(0, total.saturating_sub(1) as isize) as usize;
        self.set_current_page(new_page, true);
    }

    fn on_key_down(&mut self, vk: VIRTUAL_KEY) {
        if vk == VK_ESCAPE {
            if self.menu.is_some() {
                self.menu = None;
                self.render_frame();
            } else if self.is_searching() {
                self.query.clear();
                self.ime_comp.clear();
                self.rebuild_filter();
                self.render_frame();
            } else {
                self.start_close(false);
            }
            return;
        }

        if self.menu.is_some() {
            self.menu = None;
            self.render_frame();
            return;
        }

        let ctrl_down = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
        if ctrl_down {
            match vk.0 {
                0x56 => {
                    // Ctrl+V paste into search bar
                    if let Some(pasted) = win32_util::read_clipboard_text_safe(256) {
                        if self.query_selected_all {
                            self.query.clear();
                            self.query_selected_all = false;
                        }
                        self.query.push_str(pasted.trim());
                        self.rebuild_filter();
                        self.ensure_anim_timer();
                        self.render_frame();
                    }
                    return;
                }
                0x41 => {
                    // Ctrl+A selects all text in search bar
                    if !self.query.is_empty() {
                        self.query_selected_all = true;
                        self.render_frame();
                    }
                    return;
                }
                _ => {}
            }
        }

        let layout = self.compute_layout();
        let total = self.total_pages(&layout);

        match vk {
            VK_BACK => {
                if self.ime_comp.is_empty() {
                    let changed = if self.query_selected_all || ctrl_down {
                        self.query_selected_all = false;
                        let had = !self.query.is_empty();
                        self.query.clear();
                        had
                    } else {
                        self.query.pop().is_some()
                    };
                    if changed {
                        self.rebuild_filter();
                        self.caret_visible = true;
                        self.request_render();
                    }
                }
            }
            VK_DELETE => {
                if !self.query.is_empty() {
                    self.query.clear();
                    self.query_selected_all = false;
                    self.rebuild_filter();
                    self.ensure_anim_timer();
                    self.render_frame();
                }
            }
            VK_RETURN => {
                if self.is_searching() && self.filtered_indices.is_empty() {
                    self.trigger_web_search();
                    return;
                }
                let page_start = self.current_page.saturating_mul(layout.per_page);
                let page_end = (page_start + layout.per_page).min(self.filtered_indices.len());
                // Ensure Enter ALWAYS launches an item on the currently visible page!
                let target_pos = self
                    .selected_idx
                    .filter(|&p| p >= page_start && p < page_end)
                    .or_else(|| {
                        if self.is_searching() && page_start < self.filtered_indices.len() {
                            Some(page_start)
                        } else {
                            None
                        }
                    });
                if let Some(pos) = target_pos {
                    if let Some(&item_idx) = self.filtered_indices.get(pos) {
                        self.pending_launch = Some((self.items[item_idx].target.clone(), false));
                        self.start_close(false);
                    }
                }
            }
            VK_PRIOR => {
                if self.current_page > 0 {
                    self.set_current_page(self.current_page - 1, true);
                }
            }
            VK_NEXT => {
                if self.current_page + 1 < total {
                    self.set_current_page(self.current_page + 1, true);
                }
            }
            VK_LEFT | VK_RIGHT | VK_UP | VK_DOWN | VK_HOME | VK_END => {
                let count = self.filtered_indices.len();
                if count == 0 {
                    return;
                }
                // When not searching and nothing selected yet, Left/Right smoothly flips pages
                if !self.is_searching() && self.selected_idx.is_none() {
                    if vk == VK_LEFT && self.current_page > 0 {
                        self.current_page -= 1;
                        self.ensure_anim_timer();
                        self.render_frame();
                        return;
                    }
                    if vk == VK_RIGHT && self.current_page + 1 < total {
                        self.current_page += 1;
                        self.ensure_anim_timer();
                        self.render_frame();
                        return;
                    }
                }
                let cur = self
                    .selected_idx
                    .unwrap_or(self.current_page * layout.per_page)
                    .min(count - 1);
                let next = match vk {
                    VK_LEFT => cur.saturating_sub(1),
                    VK_RIGHT => (cur + 1).min(count - 1),
                    VK_UP => cur.saturating_sub(layout.cols),
                    VK_DOWN => (cur + layout.cols).min(count - 1),
                    VK_HOME => 0,
                    VK_END => count - 1,
                    _ => cur,
                };
                self.selected_idx = Some(next);
                let target_page = next / layout.per_page;
                let target_f = target_page as f32;
                if (target_f - self.page_offset.pos).abs() > 1.5 {
                    let start = if target_f > self.page_offset.pos {
                        target_f - 1.0
                    } else {
                        target_f + 1.0
                    };
                    self.page_offset.snap(start);
                }
                self.current_page = target_page;
                self.mark_full_redraw();
                if self.is_searching() {
                    self.ensure_visible_icons_loaded();
                }
                self.ensure_anim_timer();
                self.render_frame();
            }
            _ => {}
        }
    }

    fn on_char(&mut self, ch_code: u32) {
        if ch_code < 0x20 || ch_code == 0x7F || ch_code == 0xFEFF {
            self.pending_high_surrogate = None;
            return;
        }
        // Ignore Ctrl+<key> control echoes (while keeping AltGr = Ctrl+Alt printable characters)
        let ctrl_down = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
        let alt_down = unsafe { (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0 };
        if ctrl_down && !alt_down {
            self.pending_high_surrogate = None;
            return;
        }
        if let Some(ch) =
            crate::win32_util::decode_utf16_wm_char(&mut self.pending_high_surrogate, ch_code)
        {
            if ch.is_control() {
                return;
            }
            if self.menu.is_some() {
                self.menu = None;
            }
            if self.query_selected_all {
                self.query.clear();
                self.query_selected_all = false;
            }
            self.query.push(ch);
            self.caret_visible = true;
            self.rebuild_filter();
            self.request_render();
        }
    }

    fn update_ime_candidate_pos(&self) {
        let layout = self.compute_layout();
        let scale = self.renderer.dpi / 96.0;
        let x = ((layout.search_rect.left + 44.0) * scale) as i32;
        let y = ((layout.search_rect.bottom + 4.0) * scale) as i32;
        unsafe {
            let himc = ImmGetContext(self.overlay_hwnd);
            if !himc.is_invalid() {
                let cf = COMPOSITIONFORM {
                    dwStyle: CFS_POINT,
                    ptCurrentPos: POINT { x, y },
                    rcArea: RECT::default(),
                };
                let _ = ImmSetCompositionWindow(himc, &cf);
                let _ = ImmReleaseContext(self.overlay_hwnd, himc);
            }
        }
    }

    fn on_ime_composition(&mut self, lparam: LPARAM) {
        self.update_ime_candidate_pos();
        let flags = lparam.0 as u32;
        // lParam == 0 indicates the IME cancelled the active composition (e.g., user pressed Esc)
        if flags == 0 {
            if !self.ime_comp.is_empty() {
                self.ime_comp.clear();
                self.rebuild_filter();
                self.request_render();
            }
            return;
        }

        let mut changed = false;
        unsafe {
            let himc = ImmGetContext(self.overlay_hwnd);
            if himc.is_invalid() {
                return;
            }

            // IMPORTANT: Use TWO independent `if` checks (NOT `else if`!) because modern Win11 TSF IMEs
            // frequently set BOTH `GCS_RESULTSTR | GCS_COMPSTR` in the same WM_IME_COMPOSITION message!
            if (flags & GCS_RESULTSTR.0) != 0 {
                let bytes = ImmGetCompositionStringW(himc, GCS_RESULTSTR, None, 0);
                if bytes > 0 && bytes <= 65536 {
                    let u16_cap = (bytes as usize + 1) / 2;
                    let mut buf = vec![0u16; u16_cap];
                    let written = ImmGetCompositionStringW(
                        himc,
                        GCS_RESULTSTR,
                        Some(buf.as_mut_ptr() as *mut _),
                        (u16_cap * 2) as u32,
                    );
                    let valid_u16 = if written > 0 {
                        ((written as usize) / 2).min(buf.len())
                    } else {
                        0
                    };
                    // Strip trailing NULs & control chars that some IMEs (Sogou/WeType) append!
                    let committed =
                        search::sanitize_input_text(&String::from_utf16_lossy(&buf[..valid_u16]));
                    if self.menu.is_some() {
                        self.menu = None;
                    }
                    if !committed.is_empty() {
                        if self.query_selected_all {
                            self.query.clear();
                            self.query_selected_all = false;
                        }
                        self.query.push_str(&committed);
                    }
                    if (flags & GCS_COMPSTR.0) == 0 {
                        self.ime_comp.clear();
                    }
                    self.caret_visible = true;
                    changed = true;
                }
            }

            if (flags & GCS_COMPSTR.0) != 0 {
                let bytes = ImmGetCompositionStringW(himc, GCS_COMPSTR, None, 0);
                if bytes >= 0 && bytes <= 65536 {
                    let u16_cap = (bytes as usize + 1) / 2;
                    let mut buf = vec![0u16; u16_cap];
                    let valid_u16 = if bytes > 0 {
                        let written = ImmGetCompositionStringW(
                            himc,
                            GCS_COMPSTR,
                            Some(buf.as_mut_ptr() as *mut _),
                            (u16_cap * 2) as u32,
                        );
                        if written > 0 {
                            ((written as usize) / 2).min(buf.len())
                        } else {
                            0
                        }
                    } else {
                        0
                    };
                    let comp =
                        search::sanitize_input_text(&String::from_utf16_lossy(&buf[..valid_u16]));
                    if !comp.is_empty() && self.query_selected_all {
                        self.query.clear();
                        self.query_selected_all = false;
                    }
                    self.ime_comp = comp;
                    self.caret_visible = true;
                    changed = true;
                }
            }
            let _ = ImmReleaseContext(self.overlay_hwnd, himc);
        }

        if changed {
            self.rebuild_filter();
            self.request_render();
        }
    }

    fn update_cursor(&self) {
        let layout = self.compute_layout();
        let cursor_id = if self.menu.is_some()
            || self.hover_item_id.is_some()
            || self.hover_toolbar.is_some()
            || self.hover_web_btn.is_some()
            || self
                .hit_test_page_dot(self.mouse_x, self.mouse_y, &layout)
                .is_some()
        {
            IDC_HAND
        } else if point_in_rect(self.mouse_x, self.mouse_y, layout.search_rect) {
            IDC_IBEAM
        } else {
            IDC_ARROW
        };
        unsafe {
            if let Ok(hcur) = LoadCursorW(None, cursor_id) {
                SetCursor(hcur);
            }
        }
    }
}

unsafe extern "system" fn ipc_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(rc) = clone_wnd_rc::<LaunchpadAppInner>(hwnd) {
        if let Ok(mut app) = rc.try_borrow_mut() {
            match msg {
                WM_DESKPAD_TOGGLE => {
                    app.handle_toggle();
                    return LRESULT(0);
                }
                WM_DESKPAD_TOGGLE_SPOTLIGHT => {
                    app.handle_toggle_spotlight();
                    return LRESULT(0);
                }
                WM_DESKPAD_START_SCREENSHOT => {
                    app.handle_start_screenshot();
                    return LRESULT(0);
                }
                WM_DESKPAD_TOGGLE_CLIPBOARD => {
                    app.handle_toggle_clipboard();
                    return LRESULT(0);
                }
                WM_DESKPAD_SYNC_CLIPBOARD_CFG => {
                    let days = wparam.0 as u32;
                    if let Ok(mut st) = app.clipboard_store.lock() {
                        st.set_retention_days(days);
                    }
                    if let Some(ref mut panel) = app.clipboard_panel {
                        panel.notify_store_changed();
                    }
                    return LRESULT(0);
                }
                WM_DESKPAD_PIN_IMAGE => {
                    app.handle_pin_image_from_clipboard();
                    return LRESULT(0);
                }
                WM_SCREENSHOT_FINISHED => {
                    app.screenshot.on_overlay_finished();
                    return LRESULT(0);
                }
                WM_LONG_CAPTURE_FINISHED => {
                    app.screenshot.on_long_capture_finished();
                    return LRESULT(0);
                }
                WM_PIN_CLOSED => {
                    app.screenshot.close_pin(wparam.0);
                    return LRESULT(0);
                }
                WM_PIN_CLOSE_ALL => {
                    app.screenshot.close_all_pins();
                    return LRESULT(0);
                }
                WM_CLIPBOARDUPDATE => {
                    app.handle_clipboard_update();
                    return LRESULT(0);
                }
                WM_SPOTLIGHT_COMMAND => {
                    app.handle_spotlight_commands();
                    return LRESULT(0);
                }
                WM_DESKPAD_SHOW => {
                    app.open();
                    return LRESULT(0);
                }
                WM_DESKPAD_COLLECT => {
                    app.handle_collect_apps();
                    return LRESULT(0);
                }
                WM_DESKPAD_RESTORE => {
                    app.handle_restore_apps();
                    return LRESULT(0);
                }
                WM_LP_VAULT_DONE => {
                    app.consume_vault_operation();
                    return LRESULT(0);
                }
                WM_DESKPAD_REFRESH => {
                    let moved = app_vault::auto_collect_new_user_shortcuts();
                    if moved {
                        if let Some(ref mut dock) = app.dock {
                            dock.on_vault_changed();
                        }
                    }
                    if app.state == VisibilityState::Hidden {
                        app.dirty_shortcuts = true;
                    } else {
                        app.reload_shortcuts();
                        app.render_frame();
                    }
                    app.trigger_apps_folder_refresh();
                    return LRESULT(0);
                }
                WM_DESKPAD_APPS_INDEXED => {
                    app.consume_apps_folder_refresh();
                    return LRESULT(0);
                }
                WM_TIMER => {
                    if wparam.0 == STARTUP_WARMUP_TIMER_ID {
                        let _ = KillTimer(hwnd, STARTUP_WARMUP_TIMER_ID);
                        if app.dirty_shortcuts {
                            app.reload_shortcuts();
                        }
                        if app.apps_folder_cache.is_empty() {
                            app.trigger_apps_folder_refresh();
                        }
                        // Pre-bake blurred wallpaper silently in background while user settles into desktop
                        app.spawn_wallpaper_refresh(false);
                    }
                    return LRESULT(0);
                }
                WM_DESKPAD_QUIT => {
                    app.shutdown_for_quit();
                    PostQuitMessage(0);
                    return LRESULT(0);
                }
                WM_QUERYENDSESSION => {
                    return LRESULT(1);
                }
                WM_ENDSESSION => {
                    if wparam.0 != 0 {
                        app.restore_dock_on_exit();
                    }
                    return LRESULT(0);
                }
                _ => {}
            }
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe extern "system" fn overlay_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if let Some(rc) = clone_wnd_rc::<LaunchpadAppInner>(hwnd) {
        if let Ok(mut app) = rc.try_borrow_mut() {
            match msg {
                WM_ERASEBKGND => {
                    return LRESULT(1);
                }
                WM_LAUNCHPAD_WALLPAPER_READY => {
                    app.on_wallpaper_ready();
                    return LRESULT(0);
                }
                WM_LP_ICON_READY => {
                    app.consume_async_search_icons();
                    return LRESULT(0);
                }
                WM_CAPTURECHANGED => {
                    if app.drag.take().is_some() {
                        app.mark_full_redraw();
                        app.request_render();
                    }
                    return LRESULT(0);
                }
                WM_SETTINGCHANGE => {
                    if wparam.0 == SPI_SETDESKWALLPAPER.0 as usize || wparam.0 == 0 {
                        app.spawn_wallpaper_refresh(false);
                    }
                    return LRESULT(0);
                }
                WM_PAINT => {
                    let _ = ValidateRect(hwnd, None);
                    if !app.anim_timer_running {
                        app.mark_full_redraw();
                        app.render_frame();
                    }
                    return LRESULT(0);
                }
                WM_VSYNC_TICK => {
                    if let Some(ref sub) = app.vsync {
                        sub.ack_msg(wparam);
                    }
                    let (animating, ui_changed) = app.tick_animation();
                    if ui_changed || app.needs_render {
                        app.render_frame();
                    }
                    if !animating {
                        app.pause_anim_timer();
                        if app.state == VisibilityState::Open && app.dirty_shortcuts {
                            app.reload_shortcuts();
                            app.render_frame();
                        }
                    }
                    return LRESULT(0);
                }
                WM_TIMER => {
                    if wparam.0 == LAUNCHPAD_PHASE_TIMER_ID {
                        app.on_phase_timer();
                    } else if wparam.0 == CARET_TIMER_ID && app.is_searching() {
                        app.caret_visible = !app.caret_visible;
                        app.request_render();
                    }
                    return LRESULT(0);
                }
                WM_DISPLAYCHANGE | 0x02E0 /* WM_DPICHANGED */ => {
                    app.spawn_wallpaper_refresh(true);
                    if app.state != VisibilityState::Hidden {
                        let cover_top = app
                            .dock
                            .as_ref()
                            .map(|d| d.is_top_bar_active())
                            .unwrap_or(false);
                        let (work_rect, dpi) = target_monitor_launch_rect(cover_top);
                        let w_px = (work_rect.right - work_rect.left).max(320) as u32;
                        let h_px = (work_rect.bottom - work_rect.top).max(240) as u32;
                        let _ = SetWindowPos(
                            hwnd,
                            HWND_TOPMOST,
                            work_rect.left,
                            work_rect.top,
                            w_px as i32,
                            h_px as i32,
                            SWP_NOACTIVATE,
                        );
                        app.on_display_geometry_changed(w_px, h_px, dpi);
                    }
                    return LRESULT(0);
                }
                WM_SYSCOMMAND => {
                    let cmd = (wparam.0 & 0xFFF0) as u32;
                    if cmd == SC_MINIMIZE {
                        app.start_close(true);
                        return LRESULT(0);
                    }
                }
                WM_CLOSE => {
                    app.start_close(false);
                    return LRESULT(0);
                }
                WM_ACTIVATE => {
                    let active_state = (wparam.0 & 0xFFFF) as u32;
                    if active_state == WA_INACTIVE {
                        // Guard against transient focus bounce in the first 120ms right after Win-key / Dock open
                        let just_opened = app
                            .opened_at
                            .map(|t| t.elapsed() < Duration::from_millis(120))
                            .unwrap_or(false);
                        if just_opened && app.state == VisibilityState::Opening {
                            force_activate_window(hwnd);
                        } else {
                            app.start_close(true);
                        }
                    }
                    return LRESULT(0);
                }
                WM_MOUSEMOVE => {
                    let (x, y) = app.dip_from_lparam(lparam);
                    app.on_mouse_move(x, y);
                    return LRESULT(0);
                }
                WM_SETCURSOR => {
                    app.update_cursor();
                    return LRESULT(1);
                }
                WM_LBUTTONDOWN => {
                    let (x, y) = app.dip_from_lparam(lparam);
                    app.on_lbutton_down(x, y);
                    return LRESULT(0);
                }
                WM_LBUTTONUP => {
                    let (x, y) = app.dip_from_lparam(lparam);
                    app.on_lbutton_up(x, y);
                    return LRESULT(0);
                }
                WM_RBUTTONUP => {
                    let (x, y) = app.dip_from_lparam(lparam);
                    app.on_rbutton_up(x, y);
                    return LRESULT(0);
                }
                WM_MOUSEWHEEL => {
                    let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
                    app.on_mouse_wheel(delta, false);
                    return LRESULT(0);
                }
                WM_MOUSEHWHEEL => {
                    let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
                    app.on_mouse_wheel(delta, true);
                    return LRESULT(0);
                }
                WM_KEYDOWN => {
                    app.on_key_down(VIRTUAL_KEY(wparam.0 as u16));
                    return LRESULT(0);
                }
                WM_CHAR => {
                    app.on_char(wparam.0 as u32);
                    return LRESULT(0);
                }
                WM_IME_STARTCOMPOSITION => {
                    app.update_ime_candidate_pos();
                    return LRESULT(0);
                }
                WM_IME_COMPOSITION => {
                    app.on_ime_composition(lparam);
                    return LRESULT(0);
                }
                WM_IME_ENDCOMPOSITION => {
                    if !app.ime_comp.is_empty() {
                        app.ime_comp.clear();
                        app.rebuild_filter();
                        app.request_render();
                    }
                    return LRESULT(0);
                }
                WM_DESTROY => {
                    return LRESULT(0);
                }
                _ => {}
            }
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Reliably grants foreground + keyboard focus to Launchpad even when opened from a
/// `WS_EX_NOACTIVATE` Dock click or `WH_KEYBOARD_LL` Win-key trigger.
fn force_activate_window(hwnd: HWND) {
    win32_util::force_activate_window(hwnd);
    unsafe {
        let _ = SetFocus(hwnd);
    }
}

fn engine_display_name(engine: &str) -> &'static str {
    match engine.to_ascii_lowercase().as_str() {
        "baidu" => "百度",
        "google" => "Google",
        _ => "必应",
    }
}

fn percent_encode_url_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 3);
    for &b in input.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

fn detect_direct_url(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() || s.chars().any(char::is_whitespace) {
        return None;
    }
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return Some(s.to_string());
    }
    if lower.starts_with("localhost:") {
        return Some(format!("http://{}", s));
    }
    let host_part = s.split('/').next().unwrap_or(s);
    let host_no_port = host_part.split(':').next().unwrap_or(host_part);
    let dot_idx = host_no_port.rfind('.')?;
    let label = &host_no_port[..dot_idx];
    let tld = &host_no_port[dot_idx + 1..];
    if label.is_empty()
        || label.starts_with('.')
        || tld.len() < 2
        || tld.len() > 10
        || !tld.bytes().all(|b| b.is_ascii_alphabetic())
    {
        return None;
    }
    if !host_no_port
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'.')
    {
        return None;
    }
    Some(format!("https://{}", s))
}

fn build_web_search_url(query: &str, engine: &str) -> String {
    if let Some(direct) = detect_direct_url(query) {
        return direct;
    }
    let encoded = percent_encode_url_component(query.trim());
    match engine.to_ascii_lowercase().as_str() {
        "baidu" => format!("https://www.baidu.com/s?wd={}", encoded),
        "google" => format!("https://www.google.com/search?q={}", encoded),
        _ => format!("https://www.bing.com/search?q={}", encoded),
    }
}

fn target_monitor_launch_rect(cover_top: bool) -> (RECT, f32) {
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let rect = if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            let mut r = mi.rcWork;
            if cover_top {
                // TopMenuBar hides when Launchpad opens -> cover full top edge seamlessly like macOS!
                r.top = mi.rcMonitor.top;
            }
            r
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1032,
            }
        };
        let mut dpi_x: u32 = 96;
        let mut dpi_y: u32 = 96;
        let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y);
        (rect, dpi_x.max(96) as f32)
    }
}

#[derive(Debug, Clone, Copy)]
struct TileGeometry {
    tile_r: D2D_RECT_F,
    icon_r: D2D_RECT_F,
    label_r: D2D_RECT_F,
}

fn tile_geometry(cx: f32, cy: f32, layout: &GridLayout) -> TileGeometry {
    let tile_w = (layout.cell_w * 0.88).min(132.0);
    let label_h = 34.0f32;
    let gap = 6.0f32;
    let pad_y = 6.0f32;
    let icon_s = layout.icon_size;
    let content_h = icon_s + gap + label_h;
    let tile_h = (content_h + pad_y * 2.0).min((layout.cell_h - 2.0).max(content_h));
    let tile_r = rect(
        cx - tile_w * 0.5,
        cy - tile_h * 0.5,
        cx + tile_w * 0.5,
        cy + tile_h * 0.5,
    );
    let inner_top = (tile_r.top + (tile_h - content_h) * 0.5).max(tile_r.top + 2.0);
    let icon_r = rect(
        cx - icon_s * 0.5,
        inner_top,
        cx + icon_s * 0.5,
        inner_top + icon_s,
    );
    let label_w = (tile_w - 8.0).max(20.0);
    let label_top = icon_r.bottom + gap;
    let label_bottom = (label_top + label_h).min(tile_r.bottom - 1.0);
    let label_r = rect(cx - label_w * 0.5, label_top, cx + label_w * 0.5, label_bottom);
    TileGeometry {
        tile_r,
        icon_r,
        label_r,
    }
}

fn visible_page_dots(total: usize, current_page: usize, width_dip: f32) -> Vec<(usize, f32)> {
    if total <= 1 {
        return Vec::new();
    }
    let spacing = 18.0;
    let max_dots = ((width_dip - 80.0) / spacing).floor().max(5.0) as usize;
    let pages: Vec<usize> = if total <= max_dots {
        (0..total).collect()
    } else {
        // QA-13: Always include first page (0), last page (total - 1), and a sliding window
        // centered around `current_page` so every dot stays strictly inside viewport bounds!
        let mid_count = max_dots - 2;
        let cur = current_page.min(total - 1);
        let half = mid_count / 2;
        let mut win_start = cur.saturating_sub(half).max(1);
        if win_start + mid_count > total - 1 {
            win_start = (total - 1).saturating_sub(mid_count).max(1);
        }
        let mut out = Vec::with_capacity(max_dots);
        out.push(0);
        for p in win_start..(win_start + mid_count).min(total - 1) {
            out.push(p);
        }
        out.push(total - 1);
        out
    };
    let total_w = (pages.len().saturating_sub(1) as f32) * spacing;
    let start_x = width_dip * 0.5 - total_w * 0.5;
    pages
        .into_iter()
        .enumerate()
        .map(|(i, p)| (p, start_x + i as f32 * spacing))
        .collect()
}

fn rects_overlap(a: D2D_RECT_F, b: D2D_RECT_F) -> bool {
    a.left < b.right && a.right > b.left && a.top < b.bottom && a.bottom > b.top
}

/// Merges any overlapping or touching pixel `RECT`s so `IDXGISwapChain1::Present1` receives
/// minimal disjoint dirty rectangles and never double-clears overlapping icon boundaries.
fn merge_overlapping_rects(rects: &mut Vec<RECT>) {
    let mut merged = true;
    while merged {
        merged = false;
        'outer: for i in 0..rects.len() {
            for j in (i + 1)..rects.len() {
                let a = rects[i];
                let b = rects[j];
                if a.left <= b.right
                    && a.right >= b.left
                    && a.top <= b.bottom
                    && a.bottom >= b.top
                {
                    rects[i] = RECT {
                        left: a.left.min(b.left),
                        top: a.top.min(b.top),
                        right: a.right.max(b.right),
                        bottom: a.bottom.max(b.bottom),
                    };
                    rects.remove(j);
                    merged = true;
                    break 'outer;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_overlapping_dirty_rects_into_disjoint_regions() {
        let mut rects = vec![
            RECT { left: 10, top: 10, right: 110, bottom: 110 },
            RECT { left: 100, top: 20, right: 200, bottom: 120 },
            RECT { left: 500, top: 300, right: 620, bottom: 420 },
        ];
        merge_overlapping_rects(&mut rects);
        assert_eq!(rects.len(), 2);
        assert_eq!(rects[0], RECT { left: 10, top: 10, right: 200, bottom: 120 });
        assert_eq!(rects[1], RECT { left: 500, top: 300, right: 620, bottom: 420 });
    }

    #[test]
    fn builds_web_search_and_direct_urls_accurately() {
        assert_eq!(
            build_web_search_url("rust win32", "bing"),
            "https://www.bing.com/search?q=rust%20win32"
        );
        assert_eq!(
            build_web_search_url("必应搜索", "baidu"),
            "https://www.baidu.com/s?wd=%E5%BF%85%E5%BA%94%E6%90%9C%E7%B4%A2"
        );
        assert_eq!(
            build_web_search_url("a+b&c=1", "google"),
            "https://www.google.com/search?q=a%2Bb%26c%3D1"
        );
        assert_eq!(
            build_web_search_url("bilibili.com", "bing"),
            "https://bilibili.com"
        );
        assert_eq!(
            build_web_search_url("https://github.com/rust-lang/rust", "bing"),
            "https://github.com/rust-lang/rust"
        );
        assert_eq!(
            build_web_search_url("localhost:3000/app", "bing"),
            "http://localhost:3000/app"
        );
        // Version strings like "v3.4" must NOT be mistaken for direct URLs
        assert!(detect_direct_url("v3.4").is_none());
        assert!(detect_direct_url("foo bar.com").is_none());
    }

    fn create_headless_launchpad() -> Box<LaunchpadApp> {
        let cfg = crate::dock_config::DockConfig {
            enabled: false,
            top_bar_enabled: false,
            hide_native_taskbar: false,
            win_key_launchpad: false,
            spotlight_hotkey_enabled: false,
            clipboard_enabled: false,
            auto_update_enabled: false,
            load_failed_io: true,
            ..crate::dock_config::DockConfig::default()
        };
        LaunchpadApp::create_for_test(cfg, true).expect("headless LaunchpadApp")
    }

    fn mk_lp_item(id: &str, name: &str, in_main_grid: bool) -> AppShortcut {
        AppShortcut {
            id: id.to_string(),
            name: name.to_string(),
            target: LaunchTarget::AppsFolder {
                aumid: format!("Test.{}!App", id),
                target_path: None,
            },
            icon_source: shortcuts::IconSource::AppsFolder(format!("Test.{}!App", id)),
            affinity: crate::app_catalog::AffinityRank {
                category: crate::app_catalog::AppCategory::Other,
                sub_rank: 0,
            },
            in_main_grid,
            search: crate::search::SearchIndex::build_with_aliases(name, &[]),
        }
    }

    #[test]
    fn issue1_3_launchpad_page_flip_updates_enter_target() {
        let app = create_headless_launchpad();
        let mut inner = app.inner.borrow_mut();
        let _ = inner.renderer.resize(1024, 768, 96.0);
        inner.state = VisibilityState::Open;
        inner.items = (0..27)
            .map(|i| mk_lp_item(&format!("ex_{i:04}"), &format!("Example{i:04}"), true))
            .collect();
        inner.main_grid_count = 27;
        inner.query = "Example".to_string();
        inner.rebuild_filter();
        assert_eq!(inner.selected_idx, Some(0));

        // PageDown -> page 2 (items 24..26)
        inner.on_key_down(VK_NEXT);
        assert_eq!(inner.current_page, 1);
        assert_eq!(inner.selected_idx, Some(24), "PageDown must advance selected_idx to page 2");

        // PageUp -> back to page 1, then mouse wheel down -> page 2
        inner.on_key_down(VK_PRIOR);
        assert_eq!(inner.current_page, 0);
        inner.on_mouse_wheel(-120, false);
        assert_eq!(inner.current_page, 1);
        assert_eq!(inner.selected_idx, Some(24), "Wheel page flip must advance selected_idx to page 2");

        inner.on_key_down(VK_RETURN);
        let launched = inner.pending_launch.as_ref().expect("Enter must queue launch");
        assert!(
            matches!(&launched.0, LaunchTarget::AppsFolder { aumid, .. } if aumid.contains("ex_0024")),
            "Enter on page 2 MUST launch page 2 item (ex_0024), got {:?}",
            launched.0
        );
    }

    #[test]
    fn qa01_and_qa02_launchpad_jump_and_filter_keep_icons_and_frame1_visible() {
        let app = create_headless_launchpad();
        let mut inner = app.inner.borrow_mut();
        let _ = inner.renderer.resize(1024, 768, 96.0);
        inner.state = VisibilityState::Open;
        inner.items = (0..144)
            .map(|i| mk_lp_item(&format!("app_{i:03}"), &format!("QAApp{i:03}"), false))
            .collect();
        inner.main_grid_count = 0;
        inner.query = "QAApp".to_string();
        inner.rebuild_filter();
        inner.snap_visual_slots();

        // QA-01: Jump straight from page 1 to last page (page 6) via End -> every visible item
        // during animation must have either a real icon or shared placeholder bitmap (0 missing!)
        inner.on_key_down(VK_END);
        assert_eq!(inner.current_page, 5);
        let layout = inner.compute_layout();
        let w = inner.renderer.width_dip();
        let mut missing_steps = 0usize;
        for _step in 0..30 {
            inner.last_frame = Instant::now() - Duration::from_millis(16);
            let _ = inner.tick_animation();
            for (pos, &item_idx) in inner.filtered_indices.iter().enumerate() {
                let id = &inner.items[item_idx].id;
                let sx = inner
                    .visuals
                    .get(id)
                    .map(|s| s.x.pos)
                    .unwrap_or_else(|| inner.slot_center(&layout, pos, inner.page_offset.pos).0);
                if sx + layout.cell_w >= -40.0 && sx - layout.cell_w <= w + 40.0 {
                    if inner.tile_bitmap_for(id).is_none() {
                        missing_steps += 1;
                    }
                }
            }
        }
        assert_eq!(missing_steps, 0, "QA-01: no visible tile during page jump may miss a bitmap");

        // QA-02: Narrow filter directly to the last item (`QAApp143`, previously at page 6 ~5977 DIP)
        inner.query = "QAApp143".to_string();
        inner.rebuild_filter();
        let x1 = inner
            .visuals
            .get("app_143")
            .map(|s| s.x.pos)
            .unwrap_or(-9999.0);
        assert!(
            x1 >= 0.0 && x1 <= w,
            "QA-02: single filtered result from page 6 MUST be on-screen on frame 1 (got x={x1:.1}, w={w:.1})"
        );
    }

    #[test]
    fn qa03_long_search_query_scrolls_text_so_caret_tail_stays_visible() {
        let app = create_headless_launchpad();
        let mut inner = app.inner.borrow_mut();
        let _ = inner.renderer.resize(1024, 768, 96.0);
        let long_q = "asample-qa-long-query-for-deskpad-search-2026-end-98765";
        inner.query = long_q.to_string();
        let layout = inner.compute_layout();
        let text_left = layout.search_rect.left + 38.0;
        let text_right = layout.search_rect.right - 34.0;
        let avail_w = text_right - text_left;
        let (full_w, scroll_x, caret_x) = inner.search_text_scroll_metrics(long_q, avail_w);
        assert!(full_w > avail_w, "test query must overflow search box width");
        assert!(
            scroll_x > 100.0,
            "QA-03: long search query must scroll horizontally (scroll_x={scroll_x:.1})"
        );
        assert!(
            caret_x >= 0.0 && caret_x <= avail_w,
            "QA-03: caret ({caret_x:.1}) must remain inside visible box [0, {avail_w:.1}]"
        );
    }

    #[test]
    fn qa04_wheel_accumulation_matches_equivalent_total_delta() {
        let app = create_headless_launchpad();
        let mut inner = app.inner.borrow_mut();
        let _ = inner.renderer.resize(1024, 768, 96.0);
        inner.state = VisibilityState::Open;
        inner.items = (0..192)
            .map(|i| mk_lp_item(&format!("w_{i:03}"), &format!("Wheel{i:03}"), true))
            .collect();
        inner.main_grid_count = 192;
        inner.rebuild_filter();

        // 1x -120 vs 4x -30 -> both land on page 1
        inner.current_page = 0;
        inner.on_mouse_wheel(-120, false);
        let p_single = inner.current_page;
        inner.current_page = 0;
        for _ in 0..4 {
            inner.on_mouse_wheel(-30, false);
        }
        assert_eq!(p_single, 1);
        assert_eq!(inner.current_page, p_single, "4x -30 must match 1x -120");

        // 1x -240 vs 2x -120 -> both land on page 2
        inner.current_page = 0;
        inner.on_mouse_wheel(-240, false);
        let p_double = inner.current_page;
        inner.current_page = 0;
        inner.on_mouse_wheel(-120, false);
        inner.on_mouse_wheel(-120, false);
        assert_eq!(p_double, 2);
        assert_eq!(inner.current_page, p_double, "1x -240 must match 2x -120");

        // Horizontal: 1x +120 vs 4x +30 -> both land on page 1
        inner.current_page = 0;
        inner.on_mouse_wheel(120, true);
        let h_single = inner.current_page;
        inner.current_page = 0;
        for _ in 0..4 {
            inner.on_mouse_wheel(30, true);
        }
        assert_eq!(h_single, 1);
        assert_eq!(inner.current_page, h_single, "horizontal 4x +30 must match 1x +120");
    }

    #[test]
    fn qa05_unrelated_reload_preserves_page_and_selected_item() {
        let app = create_headless_launchpad();
        let mut inner = app.inner.borrow_mut();
        let _ = inner.renderer.resize(1024, 768, 96.0);
        inner.state = VisibilityState::Open;
        inner.items = (0..72)
            .map(|i| mk_lp_item(&format!("rld_{i:02}"), &format!("RldTest{i:02}"), true))
            .collect();
        inner.main_grid_count = 72;
        inner.query = "RldTest".to_string();
        inner.rebuild_filter();
        inner.on_key_down(VK_END);
        assert_eq!(inner.current_page, 2);
        assert_eq!(inner.selected_idx, Some(71));

        // Simulate adding an unrelated shortcut and reloading catalog filter preserving selection
        inner.items.push(mk_lp_item("unrelated", "ZzzOther", true));
        inner.main_grid_count = 73;
        inner.rebuild_filter_preserving_selection();
        assert_eq!(inner.current_page, 2, "QA-05: unrelated refresh must keep page 3 (idx 2)");
        let sel_pos = inner.selected_idx.expect("selection preserved");
        assert_eq!(
            inner.items[inner.filtered_indices[sel_pos]].id, "rld_71",
            "QA-05: unrelated refresh must preserve RldTest71 selection"
        );
    }

    #[test]
    fn qa06_launchpad_wm_char_preserves_utf16_surrogate_pairs() {
        let app = create_headless_launchpad();
        let mut inner = app.inner.borrow_mut();
        for unit in "甲𠮷乙🚀".encode_utf16() {
            inner.on_char(unit as u32);
        }
        assert_eq!(
            inner.query, "甲𠮷乙🚀",
            "Launchpad WM_CHAR must combine UTF-16 surrogate pairs cleanly"
        );
    }

    #[test]
    fn qa08_high_dpi_small_screen_tile_geometry_and_hit_test_aligned() {
        let app = create_headless_launchpad();
        let mut inner = app.inner.borrow_mut();
        inner.items = (0..24)
            .map(|i| mk_lp_item(&format!("hi_{i:02}"), &format!("Two Line App Name {i:02}"), true))
            .collect();
        inner.main_grid_count = 24;
        inner.rebuild_filter();

        for dpi in [144.0f32, 192.0f32] {
            let _ = inner.renderer.resize(1280, 720, dpi);
            inner.snap_visual_slots();
            let layout = inner.compute_layout();
            let (cx, cy) = inner.slot_center(&layout, 0, 0.0);
            let geom = tile_geometry(cx, cy, &layout);
            // Icon top + 4 DIP and label bottom - 2 DIP must BOTH hit item 0 (never miss or hit row 2!)
            assert_eq!(
                inner.hit_test_item(cx, geom.icon_r.top + 4.0).map(|(p, _)| p),
                Some(0),
                "dpi={dpi}: icon top edge missed item 0"
            );
            assert_eq!(
                inner.hit_test_item(cx, geom.label_r.bottom - 2.0).map(|(p, _)| p),
                Some(0),
                "dpi={dpi}: 2-line label bottom edge missed item 0 or hit next row"
            );
            assert!(
                geom.label_r.bottom <= geom.tile_r.bottom + 0.5,
                "dpi={dpi}: label spills out of tile_r"
            );
        }
    }

    #[test]
    fn qa09_settings_menu_fits_viewport_and_scrolls_to_bottom_items() {
        let app = create_headless_launchpad();
        let mut inner = app.inner.borrow_mut();
        let _ = inner.renderer.resize(1280, 720, 144.0); // 853.3 x 480 DIP
        inner.state = VisibilityState::Open;
        let layout = inner.compute_layout();
        inner.open_settings_menu(layout.btn_settings.left, layout.btn_settings.bottom + 6.0);
        let menu = inner.menu.as_ref().expect("settings menu open");
        let h_dip = inner.renderer.height_dip();
        let menu_bottom = menu.y + inner.menu_visible_height(menu);
        assert!(
            menu_bottom <= h_dip - 4.0,
            "QA-09: menu bottom ({menu_bottom:.1}) overflows viewport ({h_dip:.1})"
        );
        // Scroll to bottom and verify both "刷新应用列表" and "退出 DeskPad" are hittable!
        for _ in 0..20 {
            inner.on_mouse_wheel(-120, false);
        }
        let menu = inner.menu.as_ref().unwrap();
        let vis_h = inner.menu_visible_height(menu);
        let mx = menu.x + menu.width * 0.5;
        let mut hit_labels = Vec::new();
        let mut y = menu.y + 8.0;
        while y < menu.y + vis_h - 4.0 {
            if let Some(idx) = inner.hit_test_menu(mx, y) {
                let lbl = menu.entries[idx].label.clone();
                if !hit_labels.contains(&lbl) {
                    hit_labels.push(lbl);
                }
            }
            y += 12.0;
        }
        assert!(
            hit_labels.iter().any(|l| l.contains("刷新应用列表")),
            "QA-09: 刷新应用列表 must be reachable via scroll, saw {:?}",
            hit_labels
        );
        assert!(
            hit_labels.iter().any(|l| l.contains("退出 DeskPad")),
            "QA-09: 退出 DeskPad must be reachable via scroll, saw {:?}",
            hit_labels
        );
    }

    #[test]
    fn qa13_many_pages_page_dots_stay_within_viewport_with_first_last_reachable() {
        let app = create_headless_launchpad();
        let mut inner = app.inner.borrow_mut();
        let _ = inner.renderer.resize(1024, 768, 96.0);
        for total_items in [1440usize, 2000usize] {
            inner.items = (0..total_items)
                .map(|i| mk_lp_item(&format!("p_{i:04}"), &format!("PageApp{i:04}"), true))
                .collect();
            inner.main_grid_count = total_items;
            inner.rebuild_filter();
            let layout = inner.compute_layout();
            let total_pages = inner.total_pages(&layout);
            inner.current_page = total_pages / 2;
            let dots = visible_page_dots(total_pages, inner.current_page, inner.renderer.width_dip());
            assert!(
                dots.iter().all(|&(_, x)| x >= 12.0 && x <= 1012.0),
                "QA-13: all dots must stay inside viewport [12, 1012]"
            );
            assert!(dots.iter().any(|&(p, _)| p == 0), "first page dot must be reachable");
            assert!(
                dots.iter().any(|&(p, _)| p == total_pages - 1),
                "last page dot must be reachable"
            );
            assert!(
                dots.iter().any(|&(p, _)| p == inner.current_page),
                "current page dot must be reachable"
            );
            // Verify hit_test_page_dot matches first and last page dots
            let first_x = dots.iter().find(|&&(p, _)| p == 0).unwrap().1;
            let last_x = dots.iter().find(|&&(p, _)| p == total_pages - 1).unwrap().1;
            assert_eq!(inner.hit_test_page_dot(first_x, layout.dots_y, &layout), Some(0));
            assert_eq!(
                inner.hit_test_page_dot(last_x, layout.dots_y, &layout),
                Some(total_pages - 1)
            );
        }
    }

    #[test]
    fn qa18_closed_launchpad_rejects_late_search_only_icon_callbacks() {
        let app = create_headless_launchpad();
        let mut inner = app.inner.borrow_mut();
        inner.state = VisibilityState::Open;
        inner.items = (0..24)
            .map(|i| mk_lp_item(&format!("so_{i:02}"), &format!("SearchOnly{i:02}"), false))
            .collect();
        inner.main_grid_count = 0;

        // Simulate 24 search-only icons queued and then Launchpad closes & evicts before worker returns
        for i in 0..24 {
            let id = format!("so_{i:02}");
            let fb = icon_loader::make_fallback_icon(32);
            let _ = inner.renderer.ensure_icon(&id, &fb);
            inner.icon_cache.insert(id.clone(), fb);
            inner.search_only_icon_ids.insert(id.clone());
            inner.loading_search_icon_ids.insert(id);
        }
        inner.state = VisibilityState::Hidden;
        inner.evict_search_only_icons();
        assert_eq!(inner.icon_cache.len(), 0);

        // Late worker results arrive while Hidden (from the evicted previous session_gen!)
        let stale_gen = inner.icon_session_gen.saturating_sub(1);
        {
            let mut q = inner.pending_search_icons.lock().unwrap();
            for i in 0..24 {
                q.push((stale_gen, format!("so_{i:02}"), Some(icon_loader::make_fallback_icon(32))));
            }
        }
        inner.consume_async_search_icons();
        assert_eq!(
            inner.icon_cache.len(),
            0,
            "QA-18: late search-only icon callbacks after close MUST NOT re-populate icon_cache"
        );
        assert!(
            inner.renderer.get_icon("so_00").is_none(),
            "QA-18: late search-only icon callbacks after close MUST NOT re-populate renderer bitmaps"
        );
    }

    #[test]
    fn qa19_display_change_preserves_selected_page_loads_icons_and_clears_offscreen_menu() {
        let app = create_headless_launchpad();
        let mut inner = app.inner.borrow_mut();
        let _ = inner.renderer.resize(2560, 1600, 144.0); // 1706 x 1066 DIP -> 7x5 = 35/page
        inner.state = VisibilityState::Open;
        inner.items = (0..140)
            .map(|i| mk_lp_item(&format!("swap_{i:03}"), &format!("SwapX{i:03}"), false))
            .collect();
        inner.main_grid_count = 0;
        inner.query = "SwapX".to_string();
        inner.rebuild_filter();
        inner.on_key_down(VK_END);
        assert_eq!(inner.selected_idx, Some(139));
        let layout_big = inner.compute_layout();
        inner.open_settings_menu(layout_big.btn_settings.left, layout_big.btn_settings.bottom + 6.0);
        assert!(inner.menu.is_some());

        // Switch to 1024x600 @ 96 DPI (smaller capacity per page -> item 139 moves to a later page!)
        inner.on_display_geometry_changed(1024, 600, 96.0);
        assert!(inner.menu.is_none(), "QA-19: display change must dismiss off-screen menu");
        let layout_small = inner.compute_layout();
        let expected_page = 139 / layout_small.per_page;
        assert_eq!(
            inner.current_page, expected_page,
            "QA-19: display change must keep selected item 139 on current_page"
        );
        assert_eq!(inner.selected_idx, Some(139));
        // Visible page items must have icons/placeholders ready immediately
        let page_start = inner.current_page * layout_small.per_page;
        let sample_id = &inner.items[inner.filtered_indices[page_start]].id;
        assert!(
            inner.icon_cache.contains_key(sample_id),
            "QA-19: newly visible page after display change must trigger icon loading"
        );
    }
}
