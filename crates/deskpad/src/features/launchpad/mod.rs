mod input;
mod layout;
mod render;
pub mod search;
#[cfg(test)]
mod tests;

use layout::*;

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
    CreateWindowExW, DefWindowProcW, GetCursorPos, GetForegroundWindow, HICON, HWND_TOPMOST,
    ICON_BIG, ICON_SMALL,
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

use crate::core::anim::{self, Spring1D, VsyncSubscription, WM_VSYNC_TICK};
use crate::platform::app_catalog::{self, AppsFolderEntry};
use crate::platform::app_vault::{self, VaultState};
use crate::core::autostart;
use crate::features::capture::clipboard_history::{ClipboardPanel, ClipboardStore, PendingPinImage};
use crate::core::config::AppConfig;
use crate::platform::desktop_icons;
use crate::features::dock::LiquidGlassDock;
#[cfg(test)]
use crate::features::dock::config::DockConfig;
use crate::graphics::icon_loader::{self, IconPixels};
use crate::graphics::image_codec;
use crate::core::ipc::{
    self, IPC_WINDOW_CLASS, IPC_WINDOW_TITLE, WM_DESKPAD_APPS_INDEXED, WM_DESKPAD_COLLECT,
    WM_DESKPAD_PIN_IMAGE, WM_DESKPAD_QUIT, WM_DESKPAD_REFRESH, WM_DESKPAD_RESTORE,
    WM_DESKPAD_SHOW, WM_DESKPAD_START_SCREENSHOT, WM_DESKPAD_SYNC_CLIPBOARD_CFG, WM_DESKPAD_TOGGLE,
    WM_DESKPAD_TOGGLE_CLIPBOARD, WM_DESKPAD_TOGGLE_SPOTLIGHT,
};
use crate::graphics::liquid_glass::SharedGpuContext;
use crate::features::capture::long_screenshot::WM_LONG_CAPTURE_FINISHED;
use crate::graphics::renderer::{mat_identity, point_in_rect, rect, rgba, Renderer};
use crate::features::capture::screenshot::{ScreenshotManager, WM_PIN_CLOSE_ALL, WM_PIN_CLOSED, WM_SCREENSHOT_FINISHED};
use crate::platform::shortcuts::{self, AppShortcut, LaunchTarget};
use crate::features::spotlight::{SpotlightBar, WM_SPOTLIGHT_COMMAND};
use crate::features::spotlight::eval::SpotlightCommandId;
use crate::platform::system_status;
use crate::graphics::wallpaper::{self, WallpaperPreview};
use crate::core::win32_util::{self, ComGuard, OwnedHwnd, bind_wnd_rc, clone_wnd_rc, unbind_wnd_rc};
use crate::platform::window_tracker;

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
const START_MENU_DEACTIVATE_GUARD_MS: u64 = 320;
const START_MENU_DEACTIVATE_TAKEOVER_WINDOW_MS: u64 = 450;
const START_MENU_DEACTIVATE_MAX_DISMISSES: u8 = 2;
const START_MENU_DEACTIVATE_COOLDOWN_MS: u64 = 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DeactivateAction {
    DismissStartMenuAndReactivate,
    ReactivateOnly,
    Close,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn classify_deactivate_action(
    elapsed_ms: u64,
    is_opening: bool,
    is_open: bool,
    is_searching: bool,
    fg_is_start_or_search: bool,
    recent_elevated_takeover: bool,
    dismiss_attempts: u8,
    ms_since_last_local_dismiss: u64,
    ms_since_last_synthetic_esc: u64,
) -> DeactivateAction {
    let eligible_for_start_guard = elapsed_ms < START_MENU_DEACTIVATE_GUARD_MS
        && fg_is_start_or_search
        && !is_searching
        && (is_opening || (is_open && recent_elevated_takeover));
    if eligible_for_start_guard && dismiss_attempts < START_MENU_DEACTIVATE_MAX_DISMISSES {
        let cooldown_elapsed = ms_since_last_local_dismiss >= START_MENU_DEACTIVATE_COOLDOWN_MS
            && ms_since_last_synthetic_esc >= START_MENU_DEACTIVATE_COOLDOWN_MS;
        return if cooldown_elapsed {
            DeactivateAction::DismissStartMenuAndReactivate
        } else {
            DeactivateAction::ReactivateOnly
        };
    }
    if elapsed_ms < 120 && is_opening {
        DeactivateAction::ReactivateOnly
    } else {
        DeactivateAction::Close
    }
}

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
    /// Tracks icon IDs currently uploaded to `self.renderer` (no duplicate CPU BGRA buffers!).
    loaded_icon_ids: HashSet<String>,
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
    start_menu_dismiss_attempts: u8,
    last_start_menu_dismiss_at: Option<Instant>,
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
        override_dock_cfg: Option<crate::features::dock::config::DockConfig>,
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
                loaded_icon_ids: HashSet::new(),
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
                start_menu_dismiss_attempts: 0,
                last_start_menu_dismiss_at: None,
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

        // Retain already-uploaded GPU textures for still-valid items; eagerly decode ONLY
        // main-grid icons and drop CPU BGRA buffers immediately after GPU upload!
        let mut new_loaded = HashSet::with_capacity(self.main_grid_count.max(16));
        for item in &items {
            if self.loaded_icon_ids.contains(&item.id) && self.renderer.get_icon(&item.id).is_some()
            {
                new_loaded.insert(item.id.clone());
            } else if item.in_main_grid {
                let px = icon_loader::load_app_icon(&item.target, &item.icon_source);
                if self.renderer.ensure_icon(&item.id, &px).is_some() {
                    new_loaded.insert(item.id.clone());
                }
            }
        }
        new_loaded.shrink_to_fit();
        self.loaded_icon_ids = new_loaded;
        self.items = items;

        self.renderer
            .retain_icons(|id| id == SHARED_PLACEHOLDER_KEY || self.loaded_icon_ids.contains(id));

        // Remove stale visual slots
        self.visuals
            .retain(|id, _| self.items.iter().any(|it| &it.id == id));

        self.rebuild_filter_preserving_selection();
        self.dirty_shortcuts = false;
        self.mark_full_redraw();
    }

    /// Re-uploads shared placeholder + main-grid icons on demand from disk/Shell after a GPU
    /// device reset (TDR) without keeping duplicate CPU BGRA buffers resident during normal use.
    pub(super) fn restore_icons_after_device_reset(&mut self) {
        let shared_ph = icon_loader::make_fallback_icon(64);
        let _ = self.renderer.ensure_icon(SHARED_PLACEHOLDER_KEY, &shared_ph);
        self.loaded_icon_ids.clear();
        self.loading_search_icon_ids.clear();
        self.search_only_icon_ids.clear();
        let main_count = self.main_grid_count.min(self.items.len());
        for i in 0..main_count {
            let (id, target, icon_source) = (
                self.items[i].id.clone(),
                self.items[i].target.clone(),
                self.items[i].icon_source.clone(),
            );
            let px = icon_loader::load_app_icon(&target, &icon_source);
            if self.renderer.ensure_icon(&id, &px).is_some() {
                self.loaded_icon_ids.insert(id);
            }
        }
        self.loaded_icon_ids.shrink_to_fit();
        if self.is_searching() && self.state != VisibilityState::Hidden {
            self.ensure_visible_icons_loaded();
        }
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
            if !self.loaded_icon_ids.contains(&item.id)
                && self.loading_search_icon_ids.insert(item.id.clone())
            {
                // Rely on `SHARED_PLACEHOLDER_KEY` via `tile_bitmap_for` while decoding off-thread
                // to avoid per-item fallback CPU/GPU bitmap duplication.
                self.loaded_icon_ids.insert(item.id.clone());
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
                    self.loaded_icon_ids.remove(&id);
                    continue;
                }
                if self.renderer.set_icon(&id, &px).is_some() {
                    self.loaded_icon_ids.insert(id.clone());
                }
                if is_search_only {
                    self.search_only_icon_ids.insert(id);
                }
                updated = true;
            } else if self.search_only_icon_ids.remove(&id) {
                self.loaded_icon_ids.remove(&id);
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
                self.loaded_icon_ids.remove(&id);
            }
        }
        self.loaded_icon_ids.retain(|id| main_ids.contains(id));
        self.loaded_icon_ids.shrink_to_fit();
        self.search_only_icon_ids.shrink_to_fit();
        self.loading_search_icon_ids.shrink_to_fit();
        self.renderer
            .retain_icons(|id| id == SHARED_PLACEHOLDER_KEY || self.loaded_icon_ids.contains(id));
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

    fn reverse_closing_to_opening(&mut self) {
        // Smoothly reverse mid-flight close back into Opening via native 240Hz DComp curve!
        let cur_alpha = self.current_presentation_alpha();
        let cur_scale = 1.0 + (1.0 - cur_alpha) * 0.055;
        self.last_deactivate_hide = None;
        self.state = VisibilityState::Opening;
        self.phase_from_alpha = cur_alpha;
        self.phase_started_at = Instant::now();
        self.opened_at = Some(self.phase_started_at);
        self.start_menu_dismiss_attempts = 0;
        self.last_start_menu_dismiss_at = None;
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

    pub fn handle_toggle(&mut self) {
        match self.state {
            VisibilityState::Open | VisibilityState::Opening => {
                self.start_close(false);
            }
            VisibilityState::Closing => {
                self.reverse_closing_to_opening();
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
        let _show_guard = crate::platform::hotkey_hook::begin_launchpad_show_guard();
        if let Some(ref mut sp) = self.spotlight {
            if sp.is_open() {
                sp.close();
            }
        }
        if self.state == VisibilityState::Open || self.state == VisibilityState::Opening {
            force_activate_window(self.overlay_hwnd);
            return;
        }
        if self.state == VisibilityState::Closing {
            self.reverse_closing_to_opening();
            if system_status::dismiss_native_start_menu_if_foreground() {
                force_activate_window(self.overlay_hwnd);
            }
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

        // Resize/rebuild swapchain on open (0ms no-op if geometry unchanged & warm).
        let _ = self.renderer.resize(w_px, h_px, dpi);
        if self.renderer.get_icon(SHARED_PLACEHOLDER_KEY).is_none() {
            self.restore_icons_after_device_reset();
        }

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
        self.start_menu_dismiss_attempts = 0;
        self.last_start_menu_dismiss_at = None;
        self.pause_anim_timer();
        self.render_frame();
        self.renderer.set_presentation_state(0.0, 0.0, 1.055);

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
        // Force foreground + keyboard focus ABOVE TopMenuBar BEFORE sending Esc to Start Menu so
        // focus transitions directly StartMenu (AppContainer, elev=0) -> Launchpad instead of
        // bouncing back to an elevated Admin window where UIPI blocks foreground activation.
        force_activate_window(self.overlay_hwnd);
        // If Windows Start Menu / Search still holds foreground (`ZBID_IMMERSIVE_START` sits above
        // `HWND_TOPMOST`), dismiss it via SendInput(VK_ESCAPE) and re-activate Launchpad cleanly.
        if system_status::dismiss_native_start_menu_if_foreground() {
            force_activate_window(self.overlay_hwnd);
        }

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
        // Resume TopBar/Dock immediately; release idle fullscreen SwapChain & DirectWrite
        // label_layouts while keeping the tiny ~1 MB pre-baked blurred wallpaper surface warm!
        self.evict_search_only_icons();
        self.renderer.release_idle_resources();
        self.visuals.shrink_to_fit();
        self.filtered_indices.shrink_to_fit();
        if let Some(ref mut dock) = self.dock {
            dock.on_launchpad_closed();
        }
        self.trim_idle_memory();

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

        // Refresh SharedGpuContext if a GPU driver reset (TDR) occurred before lazy creation
        if self.shared_gpu.is_device_lost() {
            if let Ok(fresh) = crate::graphics::liquid_glass::SharedGpuContext::acquire_recovered(
                &self.shared_gpu.d3d_device,
            ) {
                self.shared_gpu = fresh;
            }
        }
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
            if self.shared_gpu.is_device_lost() {
                if let Ok(fresh) = crate::graphics::liquid_glass::SharedGpuContext::acquire_recovered(
                    &self.shared_gpu.d3d_device,
                ) {
                    self.shared_gpu = fresh;
                }
            }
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
                    // Never auto-collect while an explicit collect/restore operation is in flight!
                    let moved = if app.vault_op_in_flight.load(Ordering::Acquire) {
                        false
                    } else {
                        app_vault::auto_collect_new_user_shortcuts()
                    };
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
                        // Guard against transient focus bounce in the first 120ms right after Win-key / Dock open,
                        // or up to 320ms (bounded attempts + shared Esc cooldown, never while searching) if
                        // Windows 11 Start Menu / SearchHost transiently steals focus while closing.
                        let elapsed_ms = app
                            .opened_at
                            .map(|t| t.elapsed().as_millis() as u64)
                            .unwrap_or(u64::MAX);
                        let is_opening = app.state == VisibilityState::Opening;
                        let is_open = app.state == VisibilityState::Open;
                        let is_searching = app.is_searching();
                        let recent_elevated_takeover =
                            crate::platform::hotkey_hook::ms_since_last_elevated_start_takeover()
                                < START_MENU_DEACTIVATE_TAKEOVER_WINDOW_MS;
                        let fg_is_start_or_search = if elapsed_ms < START_MENU_DEACTIVATE_GUARD_MS
                            && !is_searching
                            && (is_opening || (is_open && recent_elevated_takeover))
                        {
                            system_status::is_start_menu_or_search_window(GetForegroundWindow())
                        } else {
                            false
                        };
                        let ms_since_last_local_dismiss = app
                            .last_start_menu_dismiss_at
                            .map(|t| t.elapsed().as_millis() as u64)
                            .unwrap_or(u64::MAX);
                        let ms_since_last_synthetic_esc =
                            system_status::ms_since_last_synthetic_start_menu_esc();
                        match classify_deactivate_action(
                            elapsed_ms,
                            is_opening,
                            is_open,
                            is_searching,
                            fg_is_start_or_search,
                            recent_elevated_takeover,
                            app.start_menu_dismiss_attempts,
                            ms_since_last_local_dismiss,
                            ms_since_last_synthetic_esc,
                        ) {
                            DeactivateAction::DismissStartMenuAndReactivate => {
                                app.start_menu_dismiss_attempts =
                                    app.start_menu_dismiss_attempts.saturating_add(1);
                                app.last_start_menu_dismiss_at = Some(Instant::now());
                                let _ = system_status::dismiss_native_start_menu_if_foreground();
                                force_activate_window(hwnd);
                            }
                            DeactivateAction::ReactivateOnly => {
                                force_activate_window(hwnd);
                            }
                            DeactivateAction::Close => {
                                app.start_close(true);
                            }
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
