//! macOS-style floating Spotlight Search Bar (`Alt + Space`):
//! - **Lazy-created** on first summon (0ms startup overhead, 0% idle CPU/GPU when hidden).
//! - Shares `SharedGpuContext` (zero new D3D device, pure DWM Acrylic, zero HLSL compile).
//! - Unified instant results:
//!   1. Inline math, percentages, radix/base & unit conversions (`eval.rs`) -> Enter copies result.
//!   2. Built-in system commands (Keep Awake, Do Not Disturb, Empty Trash, Lock, Sleep, Restart, etc.).
//!   3. All installed Win32 + Store apps (shared `AppShortcut` catalog with Pinyin search + lazy icon load).
//!   4. Native built-in NTFS MFT + USN Journal full-disk file index (`ntfs_index.rs`, zero third-party
//!      dependencies; auto-unloads 100% of index RAM 15s after Spotlight closes!).
//!   5. Default web search fallback.

pub mod eval;
pub mod ntfs_index;

use std::collections::HashSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, InvalidateRect, MONITORINFO, MONITOR_DEFAULTTONEAREST, MonitorFromPoint,
    ValidateRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::Ime::{
    CFS_POINT, COMPOSITIONFORM, GCS_COMPSTR, GCS_RESULTSTR, ImmGetCompositionStringW,
    ImmGetContext, ImmReleaseContext, ImmSetCompositionWindow,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, SendInput, SetFocus, VIRTUAL_KEY, VK_BACK, VK_CONTROL,
    VK_DELETE, VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LBUTTON, VK_LEFT, VK_LMENU, VK_MBUTTON,
    VK_MENU, VK_RBUTTON, VK_RETURN, VK_RIGHT, VK_RMENU, VK_TAB, VK_UP, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, BringWindowToTop, CreateWindowExW, DefWindowProcW,
    DestroyWindow, GetClassNameW, GetCursorPos, GetForegroundWindow, GetWindowRect,
    GetWindowThreadProcessId, HWND_TOPMOST, IDC_ARROW, IDC_HAND, IDC_IBEAM, IsHungAppWindow,
    KillTimer, LoadCursorW, PostMessageW, RegisterClassW, SC_KEYMENU, SWP_NOACTIVATE, SWP_NOMOVE,
    SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOW, SetCursor, SetForegroundWindow, SetTimer,
    SetWindowPos, ShowWindow, WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_CHAR, WM_CLOSE, WM_DESTROY,
    WM_DWMCOMPOSITIONCHANGED, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION,
    WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT, WM_SETCURSOR,
    WM_SYSCOMMAND, WM_TIMER, WNDCLASSW, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_POPUP, WindowFromPoint,
};

use crate::platform::hotkey_hook;

use crate::graphics::icon_loader::{self, IconPixels};
use crate::graphics::liquid_glass::{LiquidGlassRenderer, SharedGpuContext};
use crate::features::spotlight::ntfs_index::{FileHit, FileIndexManager, IndexStatus};
use crate::graphics::renderer::{point_in_rect, rect, rgba};
use crate::platform::shortcuts::{self, AppShortcut, IconSource, LaunchTarget};
use self::eval::{CalcResult, SpotlightCommandId};
use crate::platform::system_status;
use crate::core::theme::PanelPalette;

const SPOTLIGHT_CLASS: PCWSTR = w!("DeskPad_Spotlight_Bar_v1");
const SPOTLIGHT_CARET_TIMER: usize = 501;
const SPOTLIGHT_FILE_DEBOUNCE_TIMER: usize = 502;
const SPOTLIGHT_TOAST_TIMER: usize = 503;
const SPOTLIGHT_OUTSIDE_WATCH_TIMER: usize = 504;
const SPOTLIGHT_UNLOAD_TIMER: usize = 505;

const WM_SPOTLIGHT_FILES_READY: u32 = WM_APP + 60;
const WM_SPOTLIGHT_ICON_READY: u32 = WM_APP + 61;
/// Posted to `owner_hwnd` (`ipc_hwnd`) when a built-in Spotlight system command is executed.
pub const WM_SPOTLIGHT_COMMAND: u32 = WM_APP + 62;
const WM_SPOTLIGHT_INDEX_READY: u32 = WM_APP + 71;

const BAR_W_DIP: f32 = 640.0;
const INPUT_H_DIP: f32 = 58.0;
const ROW_H_DIP: f32 = 48.0;
const FOOTER_H_DIP: f32 = 28.0;
const MAX_VISIBLE_ROWS: usize = 8;

#[derive(Debug, Clone)]
enum SpotlightEntry {
    Calc(CalcResult),
    Command {
        id: SpotlightCommandId,
        title: String,
        subtitle: String,
    },
    App {
        id: String,
        name: String,
        subtitle: String,
        target: LaunchTarget,
    },
    File {
        hit: FileHit,
    },
    WebSearch {
        query: String,
    },
}

struct PendingFileBatch {
    gen_id: u64,
    hits: Vec<FileHit>,
    icons: Vec<(String, IconPixels)>,
}

enum SpotlightWorkerJob {
    FileQuery {
        gen_id: u64,
        query: String,
    },
    AppIcons(Vec<(String, LaunchTarget, IconSource)>),
}

pub struct SpotlightBar {
    pub hwnd: HWND,
    inner: std::rc::Rc<std::cell::RefCell<SpotlightBarInner>>,
}

struct SpotlightBarInner {
    hwnd: HWND,
    owner_hwnd: HWND,
    renderer: LiquidGlassRenderer,

    dpi: f32,
    mon_rect: RECT,
    win_left_px: i32,
    win_top_px: i32,
    win_h_dip: f32,
    is_light: bool,
    open: bool,

    query: String,
    cursor_char: usize,
    query_selected_all: bool,
    ime_comp: String,
    pending_high_surrogate: Option<u16>,
    caret_on: bool,
    selected: usize,
    scroll_offset: usize,
    visible_rows_cap: usize,
    pending_confirm_cmd: Option<SpotlightCommandId>,
    hovered_row: Option<usize>,
    in_input_box: bool,
    copied_toast: Option<(String, Instant)>,
    opened_at: Instant,
    prev_mouse_down: bool,
    focus_reassert_count: u8,

    catalog: Vec<AppShortcut>,
    file_hits: Vec<FileHit>,
    entries: Vec<SpotlightEntry>,
    loaded_icons: HashSet<String>,
    pending_icon_loads: HashSet<String>,

    file_query_gen: Arc<AtomicU64>,
    pending_files: Arc<Mutex<Option<PendingFileBatch>>>,
    pending_app_icons: Arc<Mutex<Vec<(String, IconPixels)>>>,
    pending_commands: Arc<Mutex<Vec<SpotlightCommandId>>>,
    index_mgr: Arc<FileIndexManager>,
    worker_tx: Option<Sender<SpotlightWorkerJob>>,
}

impl SpotlightBar {
    pub fn create(
        shared_gpu: &SharedGpuContext,
        owner_hwnd: HWND,
        is_light: bool,
    ) -> windows::core::Result<Box<Self>> {
        unsafe {
            let hinst = GetModuleHandleW(None)?;
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(spotlight_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: SPOTLIGHT_CLASS,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            });

            let (mon_rect, dpi) = monitor_under_cursor();
            let scale = dpi / 96.0;
            let w_px = (BAR_W_DIP * scale).round() as i32;
            let h_px = (INPUT_H_DIP * scale).round() as i32;
            let left_px = mon_rect.left + ((mon_rect.right - mon_rect.left) - w_px) / 2;
            let top_px = mon_rect.top + ((mon_rect.bottom - mon_rect.top) as f32 * 0.21) as i32;

            let owned_hwnd = crate::core::win32_util::OwnedHwnd::new(CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                SPOTLIGHT_CLASS,
                w!("DeskPad Spotlight"),
                WS_POPUP,
                left_px,
                top_px,
                w_px,
                h_px,
                None,
                None,
                hinst,
                None,
            )?);
            let hwnd = owned_hwnd.raw();

            let corner = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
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
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
            apply_spotlight_acrylic(hwnd, is_light);

            let renderer = LiquidGlassRenderer::new_with_shared(
                shared_gpu,
                hwnd,
                w_px as u32,
                h_px as u32,
                dpi,
                false,
            )?;

            let inner = std::rc::Rc::new(std::cell::RefCell::new(SpotlightBarInner {
                hwnd,
                owner_hwnd,
                renderer,
                dpi,
                mon_rect,
                win_left_px: left_px,
                win_top_px: top_px,
                win_h_dip: INPUT_H_DIP,
                is_light,
                open: false,
                query: String::new(),
                cursor_char: 0,
                query_selected_all: false,
                ime_comp: String::new(),
                pending_high_surrogate: None,
                caret_on: true,
                selected: 0,
                scroll_offset: 0,
                visible_rows_cap: MAX_VISIBLE_ROWS,
                pending_confirm_cmd: None,
                hovered_row: None,
                in_input_box: true,
                copied_toast: None,
                opened_at: Instant::now(),
                prev_mouse_down: false,
                focus_reassert_count: 0,
                catalog: Vec::new(),
                file_hits: Vec::new(),
                entries: Vec::new(),
                loaded_icons: HashSet::new(),
                pending_icon_loads: HashSet::new(),
                file_query_gen: Arc::new(AtomicU64::new(0)),
                pending_files: Arc::new(Mutex::new(None)),
                pending_app_icons: Arc::new(Mutex::new(Vec::new())),
                pending_commands: Arc::new(Mutex::new(Vec::new())),
                index_mgr: FileIndexManager::new(),
                worker_tx: None,
            }));

            let hwnd = owned_hwnd.disarm();
            crate::core::win32_util::bind_wnd_rc(hwnd, &inner);
            Ok(Box::new(Self { hwnd, inner }))
        }
    }

    pub fn is_open(&self) -> bool {
        self.inner.try_borrow().map(|b| b.open).unwrap_or(false)
    }

    pub fn take_commands(&self) -> Vec<SpotlightCommandId> {
        self.inner
            .try_borrow()
            .ok()
            .and_then(|b| b.pending_commands.lock().ok().map(|mut q| std::mem::take(&mut *q)))
            .unwrap_or_default()
    }

    pub fn open_with_catalog(&mut self, catalog: Vec<AppShortcut>, is_light: bool) {
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.open_with_catalog(catalog, is_light);
        }
    }

    pub fn close(&mut self) {
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.close();
        }
    }
}

impl Drop for SpotlightBar {
    fn drop(&mut self) {
        unsafe {
            crate::core::win32_util::unbind_wnd_rc::<SpotlightBarInner>(self.hwnd);
        }
        if let Ok(mut b) = self.inner.try_borrow_mut() {
            b.close();
            b.worker_tx = None;
            b.index_mgr.unload_immediately();
        }
        unsafe {
            if !self.hwnd.is_invalid() {
                let _ = KillTimer(self.hwnd, SPOTLIGHT_UNLOAD_TIMER);
                let _ = DestroyWindow(self.hwnd);
                self.hwnd = HWND::default();
            }
        }
    }
}

impl SpotlightBarInner {
    fn open_with_catalog(&mut self, catalog: Vec<AppShortcut>, is_light: bool) {
        self.catalog = catalog;
        self.is_light = is_light;
        self.query.clear();
        self.cursor_char = 0;
        self.query_selected_all = false;
        self.ime_comp.clear();
        self.pending_high_surrogate = None;
        self.file_hits.clear();
        self.entries.clear();
        self.selected = 0;
        self.scroll_offset = 0;
        self.visible_rows_cap = MAX_VISIBLE_ROWS;
        self.pending_confirm_cmd = None;
        self.hovered_row = None;
        self.copied_toast = None;
        self.caret_on = true;
        self.opened_at = Instant::now();
        self.prev_mouse_down = true;
        self.focus_reassert_count = 0;
        self.file_query_gen.fetch_add(1, Ordering::SeqCst);
        unsafe {
            let _ = KillTimer(self.hwnd, SPOTLIGHT_UNLOAD_TIMER);
        }
        self.index_mgr
            .ensure_loaded_async(self.hwnd, WM_SPOTLIGHT_INDEX_READY);

        let (mon_rect, dpi) = monitor_under_cursor();
        self.mon_rect = mon_rect;
        self.dpi = dpi;
        self.win_h_dip = INPUT_H_DIP;
        let scale = dpi / 96.0;
        let w_px = (BAR_W_DIP * scale).round() as i32;
        let h_px = (self.win_h_dip * scale).round() as i32;
        self.win_left_px = mon_rect.left + ((mon_rect.right - mon_rect.left) - w_px) / 2;
        self.win_top_px = mon_rect.top + ((mon_rect.bottom - mon_rect.top) as f32 * 0.21) as i32;

        let _ = self.renderer.resize(w_px as u32, h_px as u32, dpi);
        apply_spotlight_acrylic(self.hwnd, is_light);
        self.open = true;

        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                self.win_left_px,
                self.win_top_px,
                w_px,
                h_px,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(self.hwnd, SW_SHOW);
        }
        self.force_activate();
        unsafe {
            let _ = SetTimer(self.hwnd, SPOTLIGHT_CARET_TIMER, 520, None);
            // Flush stale mouse flags & start lightweight 25ms outside-click detector (killed immediately on close!)
            let _ = GetAsyncKeyState(VK_LBUTTON.0 as i32);
            let _ = GetAsyncKeyState(VK_RBUTTON.0 as i32);
            let _ = GetAsyncKeyState(VK_MBUTTON.0 as i32);
            let _ = SetTimer(self.hwnd, SPOTLIGHT_OUTSIDE_WATCH_TIMER, 25, None);
        }
        self.render();
    }

    /// Reliably brings Spotlight to foreground & keyboard focus even when triggered via `WH_KEYBOARD_LL`
    /// while focus sits in Chromium/Electron/VS Code/Qt/UWP/elevated apps.
    fn force_activate(&self) {
        unsafe {
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let cur_tid = GetCurrentThreadId();
            let fg = GetForegroundWindow();
            let fg_tid = if !fg.is_invalid() && fg != self.hwnd && !IsHungAppWindow(fg).as_bool() {
                GetWindowThreadProcessId(fg, None)
            } else {
                0
            };
            let attached =
                fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            );
            let _ = BringWindowToTop(self.hwnd);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = SetFocus(self.hwnd);
            if attached {
                let _ = AttachThreadInput(cur_tid, fg_tid, false);
            }

            // Fallback if Windows Foreground Lock refused SetForegroundWindow (e.g. AttachThreadInput
            // denied by UIPI / sandboxed foreground process): tap an unheld Alt key tagged with
            // DESKPAD_MASK_TAG so our hook ignores it, unlocking foreground transfer cleanly.
            if GetForegroundWindow() != self.hwnd {
                let lalt_down = (GetAsyncKeyState(VK_LMENU.0 as i32) as u16 & 0x8000) != 0;
                let ralt_down = (GetAsyncKeyState(VK_RMENU.0 as i32) as u16 & 0x8000) != 0;
                let unlock_key = if !lalt_down && !ralt_down {
                    Some((VK_MENU, Default::default()))
                } else if !ralt_down {
                    Some((VK_RMENU, KEYEVENTF_EXTENDEDKEY))
                } else if !lalt_down {
                    Some((VK_LMENU, Default::default()))
                } else {
                    None
                };
                if let Some((vk, ext)) = unlock_key {
                    let inputs = [
                        INPUT {
                            r#type: INPUT_KEYBOARD,
                            Anonymous: INPUT_0 {
                                ki: KEYBDINPUT {
                                    wVk: vk,
                                    dwFlags: ext,
                                    dwExtraInfo: hotkey_hook::DESKPAD_MASK_TAG,
                                    ..Default::default()
                                },
                            },
                        },
                        INPUT {
                            r#type: INPUT_KEYBOARD,
                            Anonymous: INPUT_0 {
                                ki: KEYBDINPUT {
                                    wVk: vk,
                                    dwFlags: ext | KEYEVENTF_KEYUP,
                                    dwExtraInfo: hotkey_hook::DESKPAD_MASK_TAG,
                                    ..Default::default()
                                },
                            },
                        },
                    ];
                    let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
                    let _ = BringWindowToTop(self.hwnd);
                    let _ = SetForegroundWindow(self.hwnd);
                    let _ = SetFocus(self.hwnd);
                }
            }
        }
    }

    pub fn close(&mut self) {
        if !self.open {
            return;
        }
        self.open = false;
        self.file_query_gen.fetch_add(1, Ordering::SeqCst);
        self.copied_toast = None;
        self.query_selected_all = false;
        self.pending_high_surrogate = None;
        self.pending_confirm_cmd = None;
        // Release duplicated app catalog, search results, and transient query buffers on close;
        // `open_with_catalog` always refreshes `self.catalog` from Launchpad on next summon.
        self.query.clear();
        self.query.shrink_to_fit();
        self.cursor_char = 0;
        self.ime_comp.clear();
        self.ime_comp.shrink_to_fit();
        self.catalog.clear();
        self.catalog.shrink_to_fit();
        self.file_hits.clear();
        self.file_hits.shrink_to_fit();
        self.entries.clear();
        self.entries.shrink_to_fit();
        self.selected = 0;
        self.scroll_offset = 0;
        self.hovered_row = None;
        self.pending_icon_loads.clear();
        self.pending_icon_loads.shrink_to_fit();
        if let Ok(mut g) = self.pending_files.lock() {
            *g = None;
        }
        if let Ok(mut g) = self.pending_app_icons.lock() {
            g.clear();
            g.shrink_to_fit();
        }
        unsafe {
            let _ = KillTimer(self.hwnd, SPOTLIGHT_CARET_TIMER);
            let _ = KillTimer(self.hwnd, SPOTLIGHT_FILE_DEBOUNCE_TIMER);
            let _ = KillTimer(self.hwnd, SPOTLIGHT_TOAST_TIMER);
            let _ = KillTimer(self.hwnd, SPOTLIGHT_OUTSIDE_WATCH_TIMER);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            // Release 100% of read-only mmap working set 3s after Spotlight closes (re-maps in 0.1ms!)
            let _ = SetTimer(self.hwnd, SPOTLIGHT_UNLOAD_TIMER, 3_000, None);
        }
        // Release cached icons & trim GPU staging memory whenever Spotlight closes.
        if !self.loaded_icons.is_empty() {
            self.loaded_icons.clear();
            self.loaded_icons.shrink_to_fit();
            self.renderer.retain_icons(|_| false);
        }
        self.renderer.trim_gpu();
    }

    fn compute_window_bounds(&self) -> (i32, f32, usize) {
        let scale = (self.dpi / 96.0).max(1.0);
        let mon_h_px = (self.mon_rect.bottom - self.mon_rect.top).max(120);
        let mon_h_dip = mon_h_px as f32 / scale;
        let margin_dip = 12.0f32;
        let max_win_h_dip = (mon_h_dip - margin_dip * 2.0).max(INPUT_H_DIP);

        let total_rows = self.entries.len().min(MAX_VISIBLE_ROWS);
        let (want_h_dip, vis_cap) = if total_rows == 0 {
            (INPUT_H_DIP, MAX_VISIBLE_ROWS)
        } else {
            let chrome = INPUT_H_DIP + 1.0 + 6.0 + 6.0 + FOOTER_H_DIP;
            let fit_rows = ((max_win_h_dip - chrome) / ROW_H_DIP).floor().max(1.0) as usize;
            let vis = total_rows.min(fit_rows);
            let h = (chrome + vis as f32 * ROW_H_DIP).min(mon_h_dip);
            (h, vis)
        };

        let h_px = (want_h_dip * scale).round() as i32;
        let margin_px = (margin_dip * scale).round() as i32;
        let preferred_top = self.mon_rect.top + (mon_h_px as f32 * 0.21) as i32;
        let max_top = (self.mon_rect.bottom - h_px - margin_px).max(self.mon_rect.top);
        let min_top = (self.mon_rect.top + margin_px).min(max_top);
        let clamped_top = preferred_top.clamp(min_top, max_top);
        // Final safety clamp: bottom MUST never exceed mon_rect.bottom
        let final_top = if clamped_top + h_px > self.mon_rect.bottom {
            (self.mon_rect.bottom - h_px).max(self.mon_rect.top)
        } else {
            clamped_top
        };
        (final_top, want_h_dip, vis_cap)
    }

    fn ensure_selected_in_view(&mut self) {
        let total = self.entries.len().min(MAX_VISIBLE_ROWS);
        let cap = self.visible_rows_cap.max(1);
        if total <= cap {
            self.scroll_offset = 0;
            return;
        }
        if self.selected < self.scroll_offset {
            self.scroll_offset = self.selected;
        } else if self.selected >= self.scroll_offset + cap {
            self.scroll_offset = self.selected + 1 - cap;
        }
        self.scroll_offset = self.scroll_offset.min(total.saturating_sub(cap));
    }

    fn sync_window_height(&mut self) {
        let (new_top_px, want, vis_cap) = self.compute_window_bounds();
        self.visible_rows_cap = vis_cap;
        self.ensure_selected_in_view();
        if (want - self.win_h_dip).abs() < 0.5 && new_top_px == self.win_top_px {
            return;
        }
        self.win_h_dip = want;
        self.win_top_px = new_top_px;
        let scale = self.dpi / 96.0;
        let w_px = (BAR_W_DIP * scale).round() as i32;
        let h_px = (want * scale).round() as i32;
        let _ = self.renderer.resize(w_px as u32, h_px as u32, self.dpi);
        let flags = if self.open {
            SWP_SHOWWINDOW
        } else {
            SWP_NOACTIVATE
        };
        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                self.win_left_px,
                self.win_top_px,
                w_px,
                h_px,
                flags,
            );
        }
    }

    fn effective_query(&self) -> String {
        if self.ime_comp.is_empty() {
            self.query.clone()
        } else {
            let split = byte_idx_at_char(&self.query, self.cursor_char);
            let mut out = String::with_capacity(self.query.len() + self.ime_comp.len());
            out.push_str(&self.query[..split]);
            out.push_str(&self.ime_comp);
            out.push_str(&self.query[split..]);
            out
        }
    }

    fn reset_caret_blink(&mut self) {
        self.caret_on = true;
        unsafe {
            let _ = SetTimer(self.hwnd, SPOTLIGHT_CARET_TIMER, 520, None);
        }
    }

    fn on_char(&mut self, ch_u32: u32) {
        if ch_u32 < 0x20 || ch_u32 == 0x7F || ch_u32 == 0xFEFF {
            self.pending_high_surrogate = None;
            return;
        }
        if let Some(ch) =
            crate::core::win32_util::decode_utf16_wm_char(&mut self.pending_high_surrogate, ch_u32)
        {
            if ch.is_control() {
                return;
            }
            let mut tmp = [0u8; 4];
            let s = ch.encode_utf8(&mut tmp);
            self.insert_text_at_caret(s);
        }
    }

    fn insert_text_at_caret(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        if self.query_selected_all {
            self.query.clear();
            self.cursor_char = 0;
            self.query_selected_all = false;
        }
        let cur_len = self.query.chars().count();
        let remaining = 120usize.saturating_sub(cur_len);
        if remaining == 0 {
            return;
        }
        let to_insert: String = text.chars().take(remaining).collect();
        let added = to_insert.chars().count();
        if added == 0 {
            return;
        }
        self.cursor_char = insert_str_at_char(&mut self.query, self.cursor_char, &to_insert);
        self.on_query_edited();
    }

    fn backspace_at_caret(&mut self, delete_word: bool) {
        if self.query_selected_all {
            self.query.clear();
            self.cursor_char = 0;
            self.query_selected_all = false;
            self.on_query_edited();
            return;
        }
        if self.cursor_char == 0 {
            return;
        }
        let new_pos = if delete_word {
            prev_word_boundary(&self.query, self.cursor_char)
        } else {
            self.cursor_char - 1
        };
        let b_start = byte_idx_at_char(&self.query, new_pos);
        let b_end = byte_idx_at_char(&self.query, self.cursor_char);
        self.query.drain(b_start..b_end);
        self.cursor_char = new_pos;
        self.on_query_edited();
    }

    fn delete_at_caret(&mut self, delete_word: bool) {
        if self.query_selected_all {
            self.query.clear();
            self.cursor_char = 0;
            self.query_selected_all = false;
            self.on_query_edited();
            return;
        }
        let total = self.query.chars().count();
        if self.cursor_char >= total {
            return;
        }
        let end_pos = if delete_word {
            next_word_boundary(&self.query, self.cursor_char)
        } else {
            self.cursor_char + 1
        };
        let b_start = byte_idx_at_char(&self.query, self.cursor_char);
        let b_end = byte_idx_at_char(&self.query, end_pos);
        self.query.drain(b_start..b_end);
        self.on_query_edited();
    }

    fn move_caret_to_x(&mut self, x_dip: f32) {
        self.query_selected_all = false;
        let text_left = 50.0;
        let max_w = BAR_W_DIP - 188.0;
        let rel_x = (x_dip - text_left).max(0.0);
        let total = self.query.chars().count();
        if total == 0 || rel_x <= 1.0 {
            self.cursor_char = 0;
        } else {
            let mut best_idx = total;
            let mut prev_w = 0.0f32;
            for i in 1..=total {
                let b = byte_idx_at_char(&self.query, i);
                let w = self
                    .renderer
                    .measure_text_width(&self.query[..b], &self.renderer.fmt_title, max_w);
                if rel_x <= w {
                    best_idx = if (rel_x - prev_w) < (w - rel_x) { i - 1 } else { i };
                    break;
                }
                prev_w = w;
            }
            self.cursor_char = best_idx;
        }
        self.reset_caret_blink();
        self.update_ime_pos();
        self.render();
    }

    fn tick_outside_click_watch(&mut self) {
        if !self.open {
            return;
        }
        unsafe {
            let ldown = (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0;
            let rdown = (GetAsyncKeyState(VK_RBUTTON.0 as i32) as u16 & 0x8000) != 0;
            let mdown = (GetAsyncKeyState(VK_MBUTTON.0 as i32) as u16 & 0x8000) != 0;
            let down = ldown || rdown || mdown;
            let fresh_down = down && !self.prev_mouse_down;
            self.prev_mouse_down = down;

            if !fresh_down || self.opened_at.elapsed() < Duration::from_millis(180) {
                return;
            }

            let mut pt = POINT::default();
            let mut rc = RECT::default();
            if GetCursorPos(&mut pt).is_err() || GetWindowRect(self.hwnd, &mut rc).is_err() {
                return;
            }
            let inside = pt.x >= rc.left && pt.x <= rc.right && pt.y >= rc.top && pt.y <= rc.bottom;
            if inside {
                return;
            }

            // Never close when clicking an active Chinese/CJK IME candidate popup!
            if !self.ime_comp.is_empty() {
                let target = WindowFromPoint(pt);
                if !target.is_invalid() {
                    let mut cls = [0u16; 64];
                    let len = GetClassNameW(target, &mut cls) as usize;
                    let cls_name = String::from_utf16_lossy(&cls[..len]);
                    if cls_name.contains("IME")
                        || cls_name.contains("CicMarshal")
                        || cls_name.contains("Candidate")
                        || cls_name.contains("TextInput")
                        || cls_name.contains("CoreWindow")
                    {
                        return;
                    }
                }
            }

            self.close();
        }
    }

    fn is_pure_math_query(qt: &str) -> bool {
        eval::evaluate_query(qt).is_some()
            && qt
                .chars()
                .all(|c| c.is_ascii_digit() || "+-*/%^().,= ×÷·（）＋－％".contains(c))
    }

    fn on_query_edited(&mut self) {
        self.cursor_char = self.cursor_char.min(self.query.chars().count());
        self.reset_caret_blink();
        self.copied_toast = None;
        self.pending_confirm_cmd = None;
        self.selected = 0;
        self.scroll_offset = 0;
        self.hovered_row = None;

        // Always invalidate any in-flight file search generation on query change so stale results
        // can NEVER backfill after switching directly to a math expression or another query!
        self.file_query_gen.fetch_add(1, Ordering::SeqCst);

        let q = self.effective_query();
        let qt = q.trim();
        let file_eligible = (qt.chars().count() >= 2 || qt.chars().any(|c| !c.is_ascii()))
            && !Self::is_pure_math_query(qt);
        if !file_eligible {
            self.file_hits.clear();
            unsafe {
                let _ = KillTimer(self.hwnd, SPOTLIGHT_FILE_DEBOUNCE_TIMER);
            }
        } else {
            unsafe {
                let _ = SetTimer(self.hwnd, SPOTLIGHT_FILE_DEBOUNCE_TIMER, 50, None);
            }
        }

        self.rebuild_entries();
        self.sync_window_height();
        self.render();
    }

    fn ensure_worker_tx(&mut self) -> Option<&Sender<SpotlightWorkerJob>> {
        if self.worker_tx.is_none() {
            let (tx, rx) = mpsc::channel::<SpotlightWorkerJob>();
            let gen_arc = Arc::clone(&self.file_query_gen);
            let mgr = Arc::clone(&self.index_mgr);
            let files_slot = Arc::clone(&self.pending_files);
            let icons_slot = Arc::clone(&self.pending_app_icons);
            let raw_hwnd = self.hwnd.0 as isize;
            let spawned = std::thread::Builder::new()
                .name("deskpad-spotlight-worker".to_string())
                .spawn(move || {
                    let _com = crate::core::win32_util::ComGuard::init_sta();
                    while let Ok(job) = rx.recv() {
                        match job {
                            SpotlightWorkerJob::FileQuery { gen_id, query } => {
                                if gen_arc.load(Ordering::Relaxed) != gen_id {
                                    continue;
                                }
                                let hits = mgr.search(&query, 5);
                                if gen_arc.load(Ordering::Relaxed) != gen_id {
                                    continue;
                                }
                                let mut icons = Vec::new();
                                for h in &hits {
                                    if gen_arc.load(Ordering::Relaxed) != gen_id {
                                        break;
                                    }
                                    let key = file_icon_key(&h.path);
                                    let px = icon_loader::load_path_icon(&h.path);
                                    icons.push((key, px));
                                }
                                if gen_arc.load(Ordering::Relaxed) != gen_id {
                                    continue;
                                }
                                if let Ok(mut g) = files_slot.lock() {
                                    *g = Some(PendingFileBatch { gen_id, hits, icons });
                                }
                                unsafe {
                                    let _ = PostMessageW(
                                        HWND(raw_hwnd as *mut _),
                                        WM_SPOTLIGHT_FILES_READY,
                                        WPARAM(0),
                                        LPARAM(0),
                                    );
                                }
                            }
                            SpotlightWorkerJob::AppIcons(items) => {
                                let mut loaded = Vec::with_capacity(items.len());
                                for (key, target, src) in items {
                                    let px = icon_loader::load_app_icon(&target, &src);
                                    loaded.push((key, px));
                                }
                                if !loaded.is_empty() {
                                    if let Ok(mut g) = icons_slot.lock() {
                                        g.extend(loaded);
                                    }
                                    unsafe {
                                        let _ = PostMessageW(
                                            HWND(raw_hwnd as *mut _),
                                            WM_SPOTLIGHT_ICON_READY,
                                            WPARAM(0),
                                            LPARAM(0),
                                        );
                                    }
                                }
                            }
                        }
                    }
                });
            if spawned.is_ok() {
                self.worker_tx = Some(tx);
            }
        }
        self.worker_tx.as_ref()
    }

    fn trigger_file_query(&mut self) {
        unsafe {
            let _ = KillTimer(self.hwnd, SPOTLIGHT_FILE_DEBOUNCE_TIMER);
        }
        if !self.open || self.index_mgr.status() != IndexStatus::Ready {
            return;
        }
        let q = self.effective_query().trim().to_string();
        if q.chars().count() < 2 && !q.chars().any(|c| !c.is_ascii()) {
            return;
        }
        // Skip file queries for pure math expressions (and drop any stale file hits first!)
        if Self::is_pure_math_query(&q) {
            self.file_query_gen.fetch_add(1, Ordering::SeqCst);
            if !self.file_hits.is_empty() {
                self.file_hits.clear();
                self.rebuild_entries();
                self.sync_window_height();
                self.render();
            }
            return;
        }

        let gen_id = self.file_query_gen.fetch_add(1, Ordering::SeqCst) + 1;
        if let Some(tx) = self.ensure_worker_tx() {
            if tx
                .send(SpotlightWorkerJob::FileQuery { gen_id, query: q })
                .is_err()
            {
                self.worker_tx = None;
            }
        }
    }

    fn handle_index_ready(&mut self) {
        if !self.open {
            return;
        }
        if self.index_mgr.status() == IndexStatus::Ready {
            let q = self.effective_query();
            let qt = q.trim();
            if qt.chars().count() >= 2 || qt.chars().any(|c| !c.is_ascii()) {
                self.trigger_file_query();
            }
        }
        self.render();
    }

    fn handle_files_ready(&mut self) {
        let batch = self.pending_files.lock().ok().and_then(|mut g| g.take());
        let Some(batch) = batch else {
            return;
        };
        if batch.gen_id != self.file_query_gen.load(Ordering::Relaxed) || !self.open {
            return;
        }
        for (k, px) in batch.icons {
            self.renderer.ensure_icon(&k, &px);
            self.loaded_icons.insert(k);
        }
        self.file_hits = batch.hits;
        self.rebuild_entries();
        self.sync_window_height();
        self.render();
    }

    fn handle_app_icons_ready(&mut self) {
        let ready = self
            .pending_app_icons
            .lock()
            .map(|mut v| std::mem::take(&mut *v))
            .unwrap_or_default();
        if ready.is_empty() {
            return;
        }
        if !self.open {
            self.pending_icon_loads.clear();
            return;
        }
        for (k, px) in ready {
            self.pending_icon_loads.remove(&k);
            self.renderer.ensure_icon(&k, &px);
            self.loaded_icons.insert(k);
        }
        self.render();
    }

    fn rebuild_entries(&mut self) {
        self.entries.clear();
        let q = self.effective_query();
        let qt = q.trim();
        if qt.is_empty() {
            return;
        }

        // 1. Instant Calculator / Base / Unit Conversion
        if let Some(calc) = eval::evaluate_query(qt) {
            self.entries.push(SpotlightEntry::Calc(calc));
        }

        // 2. Match Built-in System Commands (split exact vs fuzzy so fuzzy prefixes NEVER preempt apps!)
        let cmd_matches = eval::match_system_commands(qt);
        let mut exact_cmds = Vec::new();
        let mut fuzzy_cmds = Vec::new();
        for cmd in cmd_matches.into_iter().take(2) {
            if cmd.exact {
                exact_cmds.push(cmd);
            } else {
                fuzzy_cmds.push(cmd);
            }
        }
        for cmd in exact_cmds {
            self.entries.push(SpotlightEntry::Command {
                id: cmd.id,
                title: cmd.title,
                subtitle: cmd.subtitle,
            });
        }

        // 3. Installed Apps (reusing shared `AppShortcut` catalog + Pinyin search)
        let mut app_hits: Vec<(i32, &AppShortcut)> = self
            .catalog
            .iter()
            .filter_map(|it| {
                let mut sc = it.search.match_score(qt)?;
                if it.in_main_grid {
                    sc += 18;
                }
                Some((sc, it))
            })
            .collect();
        app_hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));

        let max_apps = if self.file_hits.is_empty() { 5 } else { 4 };
        let mut to_load_icons: Vec<(String, LaunchTarget, IconSource)> = Vec::new();
        for (_, it) in app_hits.into_iter().take(max_apps) {
            let sub = if it.is_apps_folder() {
                "应用程序 · Windows 应用".to_string()
            } else {
                match &it.target {
                    LaunchTarget::File(p) => p
                        .parent()
                        .map(|d| format!("应用程序 · {}", d.display()))
                        .unwrap_or_else(|| "应用程序".to_string()),
                    LaunchTarget::AppsFolder { .. } => "应用程序".to_string(),
                }
            };
            let key = app_icon_key(&it.id);
            if !self.loaded_icons.contains(&key) && !self.pending_icon_loads.contains(&key) {
                self.pending_icon_loads.insert(key.clone());
                to_load_icons.push((key, it.target.clone(), it.icon_source.clone()));
            }
            self.entries.push(SpotlightEntry::App {
                id: it.id.clone(),
                name: it.name.clone(),
                subtitle: sub,
                target: it.target.clone(),
            });
        }

        // Fuzzy non-destructive system commands appear cleanly AFTER matching apps
        for cmd in fuzzy_cmds {
            if self.entries.len() >= MAX_VISIBLE_ROWS.saturating_sub(1) {
                break;
            }
            self.entries.push(SpotlightEntry::Command {
                id: cmd.id,
                title: cmd.title,
                subtitle: cmd.subtitle,
            });
        }

        if !to_load_icons.is_empty() {
            if let Some(tx) = self.ensure_worker_tx() {
                if tx.send(SpotlightWorkerJob::AppIcons(to_load_icons)).is_err() {
                    self.worker_tx = None;
                }
            }
        }

        // 4. Everything Local Files
        let remaining_slots = MAX_VISIBLE_ROWS.saturating_sub(self.entries.len() + 1);
        for hit in self.file_hits.iter().take(remaining_slots) {
            self.entries.push(SpotlightEntry::File { hit: hit.clone() });
        }

        // 5. Web Search fallback
        if self.entries.len() < MAX_VISIBLE_ROWS {
            self.entries.push(SpotlightEntry::WebSearch {
                query: qt.to_string(),
            });
        }

        if self.selected >= self.entries.len() {
            self.selected = 0;
        }
    }

    fn activate_entry(&mut self, idx: usize, reveal_mode: bool) {
        let Some(entry) = self.entries.get(idx).cloned() else {
            return;
        };
        match entry {
            SpotlightEntry::Calc(c) => {
                copy_text_to_clipboard(&c.copy_value);
                self.copied_toast = Some((format!("已复制 {}", c.copy_value), Instant::now()));
                self.render();
                unsafe {
                    let _ = SetTimer(self.hwnd, SPOTLIGHT_TOAST_TIMER, 420, None);
                }
            }
            SpotlightEntry::Command { id, .. } => {
                if id.requires_confirmation() && self.pending_confirm_cmd != Some(id) {
                    self.pending_confirm_cmd = Some(id);
                    self.render();
                    return;
                }
                self.pending_confirm_cmd = None;
                if let Ok(mut q) = self.pending_commands.lock() {
                    q.push(id);
                }
                self.close();
                unsafe {
                    let _ = PostMessageW(
                        self.owner_hwnd,
                        WM_SPOTLIGHT_COMMAND,
                        WPARAM(0),
                        LPARAM(0),
                    );
                }
            }
            SpotlightEntry::App { target, .. } => {
                self.close();
                if reveal_mode {
                    if let LaunchTarget::File(p) = &target {
                        shortcuts::reveal_in_explorer(p);
                        return;
                    } else if let LaunchTarget::AppsFolder {
                        target_path: Some(p),
                        ..
                    } = &target
                    {
                        shortcuts::reveal_in_explorer(p);
                        return;
                    }
                }
                shortcuts::launch_item(&target, false);
            }
            SpotlightEntry::File { hit } => {
                self.close();
                if reveal_mode {
                    system_status::reveal_in_explorer(&hit.path);
                } else {
                    shortcuts::launch_shortcut(&hit.path, false);
                }
            }
            SpotlightEntry::WebSearch { query } => {
                self.close();
                let url = format!("https://www.bing.com/search?q={}", url_encode(&query));
                system_status::open_uri(&url);
            }
        }
    }

    fn row_rect(&self, vis_slot: usize) -> D2D_RECT_F {
        let top = INPUT_H_DIP + 7.0 + vis_slot as f32 * ROW_H_DIP;
        rect(8.0, top, BAR_W_DIP - 8.0, top + ROW_H_DIP - 2.0)
    }

    fn hit_test_row(&self, x: f32, y: f32) -> Option<usize> {
        let total = self.entries.len().min(MAX_VISIBLE_ROWS);
        let vis_count = total.saturating_sub(self.scroll_offset).min(self.visible_rows_cap.max(1));
        for slot in 0..vis_count {
            if point_in_rect(x, y, self.row_rect(slot)) {
                return Some(self.scroll_offset + slot);
            }
        }
        None
    }

    fn render(&mut self) {
        if !self.open {
            return;
        }
        let pal = PanelPalette::for_light(self.is_light);
        let w = self.renderer.width_dip();
        let h = self.renderer.height_dip();

        self.renderer.begin_transparent_overlay_frame();

        // Crisp subtle glass rim (matching status_flyout & context_menu — zero white top line!)
        self.renderer.stroke_rr(
            rect(0.5, 0.5, w - 0.5, h - 0.5),
            12.0,
            1.0,
            if self.is_light {
                rgba(0.08, 0.12, 0.18, 0.14)
            } else {
                rgba(1.0, 1.0, 1.0, 0.16)
            },
        );

        let ink = |a: f32| rgba(pal.text_primary.r, pal.text_primary.g, pal.text_primary.b, a);
        let accent = |a: f32| rgba(pal.accent.r, pal.accent.g, pal.accent.b, a);

        // 1. Magnifying glass glyph on left
        let icon_cx = 28.0;
        let icon_cy = INPUT_H_DIP * 0.5 - 1.0;
        let mag_col = ink(0.70);
        self.renderer
            .draw_arc(icon_cx - 1.5, icon_cy - 1.5, 7.2, 0.0, 360.0, 1.8, mag_col);
        self.renderer.draw_line(
            icon_cx + 3.6,
            icon_cy + 3.6,
            icon_cx + 8.6,
            icon_cy + 8.6,
            2.0,
            mag_col,
        );

        // 2. Search text / placeholder / IME composition + caret
        let text_left = 50.0;
        let text_right = w - 138.0;
        let max_text_w = text_right - text_left;
        let text_r = rect(text_left, 6.0, text_right, INPUT_H_DIP - 6.0);
        let full_text = self.effective_query();

        if full_text.is_empty() {
            let ph = match self.index_mgr.status() {
                IndexStatus::Loading => "Spotlight 搜索应用、算式或文件（正在载入全盘索引...）",
                IndexStatus::NotElevated => "Spotlight 搜索应用、算式、换算或系统指令...",
                _ => "Spotlight 搜索应用、全盘文件、算式、换算或指令...",
            };
            self.renderer
                .draw_text(ph, &self.renderer.fmt_title, text_r, ink(0.42));
        } else {
            // Select-all highlight pill when Ctrl+A is active
            if self.query_selected_all && self.ime_comp.is_empty() {
                let all_w = self
                    .renderer
                    .measure_text_width(&full_text, &self.renderer.fmt_title, max_text_w)
                    .min(max_text_w);
                self.renderer.fill_rr(
                    rect(text_left - 2.0, 15.0, text_left + all_w + 3.0, INPUT_H_DIP - 15.0),
                    5.0,
                    rgba(pal.accent.r, pal.accent.g, pal.accent.b, if self.is_light { 0.28 } else { 0.36 }),
                );
            }
            self.renderer
                .draw_text(&full_text, &self.renderer.fmt_title, text_r, ink(0.96));
            // IME composition underline strictly beneath `ime_comp` at current caret position
            if !self.ime_comp.is_empty() {
                let split = byte_idx_at_char(&self.query, self.cursor_char);
                let prefix = &self.query[..split];
                let prefix_w = if prefix.is_empty() {
                    0.0
                } else {
                    self.renderer
                        .measure_text_width(prefix, &self.renderer.fmt_title, max_text_w)
                };
                let comp_w = self.renderer.measure_text_width(
                    &self.ime_comp,
                    &self.renderer.fmt_title,
                    max_text_w,
                );
                let ux0 = (text_left + prefix_w).min(text_right);
                let ux1 = (ux0 + comp_w).min(text_right);
                self.renderer
                    .draw_line(ux0, INPUT_H_DIP - 14.0, ux1, INPUT_H_DIP - 14.0, 1.5, accent(0.9));
            }
        }

        // Caret positioned accurately at `cursor_char` (+ `ime_comp` while composing)
        if self.caret_on && !self.query_selected_all {
            let split = byte_idx_at_char(&self.query, self.cursor_char);
            let before_caret = if self.ime_comp.is_empty() {
                self.query[..split].to_string()
            } else {
                format!("{}{}", &self.query[..split], &self.ime_comp)
            };
            let tw = if before_caret.is_empty() {
                0.0
            } else {
                self.renderer
                    .measure_text_width(&before_caret, &self.renderer.fmt_title, max_text_w)
            };
            let cx = (text_left + tw + 1.0).min(text_right);
            self.renderer
                .draw_line(cx, 17.0, cx, INPUT_H_DIP - 17.0, 1.6, accent(0.94));
        }

        // Right badge: copied toast or shortcut hint
        let badge_r = rect(w - 132.0, 16.0, w - 16.0, INPUT_H_DIP - 16.0);
        if let Some((ref msg, _)) = self.copied_toast {
            self.renderer.fill_rr(
                badge_r,
                8.0,
                rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.22),
            );
            self.renderer
                .draw_text(msg, &self.renderer.fmt_small_center, badge_r, accent(0.98));
        } else {
            self.renderer.draw_text(
                if full_text.is_empty() { "Alt + Space" } else { "Esc 关闭" },
                &self.renderer.fmt_body_right,
                rect(w - 128.0, 12.0, w - 18.0, INPUT_H_DIP - 12.0),
                ink(0.42),
            );
        }

        // 3. Results list
        let total_count = self.entries.len().min(MAX_VISIBLE_ROWS);
        let vis_count = total_count
            .saturating_sub(self.scroll_offset)
            .min(self.visible_rows_cap.max(1));
        if vis_count > 0 {
            self.renderer.draw_line(
                14.0,
                INPUT_H_DIP,
                w - 14.0,
                INPUT_H_DIP,
                1.0,
                if self.is_light {
                    rgba(0.06, 0.08, 0.12, 0.10)
                } else {
                    rgba(1.0, 1.0, 1.0, 0.11)
                },
            );

            for slot in 0..vis_count {
                let i = self.scroll_offset + slot;
                let r = self.row_rect(slot);
                let is_sel = i == self.selected;
                let is_hov = self.hovered_row == Some(i);
                if is_sel {
                    self.renderer.fill_rr(
                        r,
                        9.0,
                        rgba(pal.accent.r, pal.accent.g, pal.accent.b, if self.is_light { 0.88 } else { 0.34 }),
                    );
                    self.renderer.stroke_rr(
                        r,
                        9.0,
                        1.0,
                        rgba(pal.accent.r, pal.accent.g, pal.accent.b, if self.is_light { 0.95 } else { 0.56 }),
                    );
                } else if is_hov {
                    self.renderer.fill_rr(
                        r,
                        9.0,
                        if self.is_light {
                            rgba(0.06, 0.08, 0.12, 0.07)
                        } else {
                            rgba(1.0, 1.0, 1.0, 0.08)
                        },
                    );
                }

                let sel_fg = is_sel && self.is_light;
                let title_col = if sel_fg {
                    rgba(1.0, 1.0, 1.0, 0.98)
                } else {
                    ink(0.95)
                };
                let sub_col = if sel_fg {
                    rgba(1.0, 1.0, 1.0, 0.80)
                } else {
                    ink(0.56)
                };
                let tag_col = if sel_fg {
                    rgba(1.0, 1.0, 1.0, 0.86)
                } else {
                    ink(0.46)
                };

                let icon_box = rect(r.left + 10.0, r.top + 8.0, r.left + 40.0, r.top + 38.0);
                let title_box = rect(r.left + 50.0, r.top + 4.0, r.right - 92.0, r.top + 25.0);
                let sub_box = rect(r.left + 50.0, r.top + 24.0, r.right - 92.0, r.top + 42.0);
                let tag_box = rect(r.right - 88.0, r.top + 6.0, r.right - 12.0, r.bottom - 6.0);

                match &self.entries[i] {
                    SpotlightEntry::Calc(c) => {
                        self.renderer.fill_rr(
                            icon_box,
                            8.0,
                            rgba(pal.accent.r, pal.accent.g, pal.accent.b, if sel_fg { 0.28 } else { 0.24 }),
                        );
                        self.renderer.draw_text(
                            "=",
                            &self.renderer.fmt_title,
                            rect(icon_box.left + 8.0, icon_box.top - 1.0, icon_box.right, icon_box.bottom),
                            if sel_fg { rgba(1.0, 1.0, 1.0, 0.98) } else { accent(0.98) },
                        );
                        self.renderer
                            .draw_text(&c.display, &self.renderer.fmt_title, title_box, title_col);
                        self.renderer
                            .draw_text(&c.subtitle, &self.renderer.fmt_small, sub_box, sub_col);
                        self.renderer
                            .draw_text("计算", &self.renderer.fmt_body_right, tag_box, tag_col);
                    }
                    SpotlightEntry::Command { id, title, subtitle } => {
                        let armed = self.pending_confirm_cmd == Some(*id);
                        self.renderer.fill_rr(
                            icon_box,
                            8.0,
                            if armed {
                                rgba(0.95, 0.34, 0.30, 0.32)
                            } else if sel_fg {
                                rgba(1.0, 1.0, 1.0, 0.22)
                            } else if self.is_light {
                                rgba(0.06, 0.08, 0.12, 0.09)
                            } else {
                                rgba(1.0, 1.0, 1.0, 0.11)
                            },
                        );
                        self.renderer.draw_text(
                            if armed { "!" } else { "⌘" },
                            &self.renderer.fmt_small_center,
                            icon_box,
                            title_col,
                        );
                        self.renderer
                            .draw_text(title, &self.renderer.fmt_body, title_box, title_col);
                        let sub_txt = if armed {
                            "再次按回车确认立即执行（按 Esc 取消）"
                        } else {
                            subtitle.as_str()
                        };
                        self.renderer
                            .draw_text(sub_txt, &self.renderer.fmt_small, sub_box, sub_col);
                        self.renderer.draw_text(
                            if armed { "确认?" } else { "指令" },
                            &self.renderer.fmt_body_right,
                            tag_box,
                            tag_col,
                        );
                    }
                    SpotlightEntry::App { id, name, subtitle, .. } => {
                        let key = app_icon_key(id);
                        if let Some(bmp) = self.renderer.get_icon(&key) {
                            self.renderer.draw_bitmap(bmp, icon_box, 1.0);
                        } else {
                            self.renderer.fill_rr(
                                icon_box,
                                8.0,
                                rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.18),
                            );
                        }
                        self.renderer
                            .draw_text(name, &self.renderer.fmt_body, title_box, title_col);
                        self.renderer
                            .draw_text(subtitle, &self.renderer.fmt_small, sub_box, sub_col);
                        self.renderer
                            .draw_text("应用", &self.renderer.fmt_body_right, tag_box, tag_col);
                    }
                    SpotlightEntry::File { hit } => {
                        let key = file_icon_key(&hit.path);
                        if let Some(bmp) = self.renderer.get_icon(&key) {
                            self.renderer.draw_bitmap(bmp, icon_box, 1.0);
                        } else {
                            self.renderer.fill_rr(
                                icon_box,
                                8.0,
                                if self.is_light {
                                    rgba(0.06, 0.08, 0.12, 0.08)
                                } else {
                                    rgba(1.0, 1.0, 1.0, 0.10)
                                },
                            );
                        }
                        self.renderer
                            .draw_text(&hit.name, &self.renderer.fmt_body, title_box, title_col);
                        self.renderer
                            .draw_text(&hit.parent, &self.renderer.fmt_small, sub_box, sub_col);
                        self.renderer.draw_text(
                            if hit.is_folder { "文件夹" } else { "文件" },
                            &self.renderer.fmt_body_right,
                            tag_box,
                            tag_col,
                        );
                    }
                    SpotlightEntry::WebSearch { query } => {
                        self.renderer.fill_rr(
                            icon_box,
                            8.0,
                            rgba(pal.accent.r, pal.accent.g, pal.accent.b, 0.18),
                        );
                        self.renderer.draw_text(
                            "↗",
                            &self.renderer.fmt_small_center,
                            icon_box,
                            if sel_fg { rgba(1.0, 1.0, 1.0, 0.98) } else { accent(0.95) },
                        );
                        let label = format!("在网页中搜索「{}」", query);
                        self.renderer
                            .draw_text(&label, &self.renderer.fmt_body, title_box, title_col);
                        self.renderer.draw_text(
                            "使用默认浏览器打开搜索结果",
                            &self.renderer.fmt_small,
                            sub_box,
                            sub_col,
                        );
                        self.renderer
                            .draw_text("网页", &self.renderer.fmt_body_right, tag_box, tag_col);
                    }
                }
            }

            // Footer keyboard hint bar
            let foot_y = h - FOOTER_H_DIP;
            self.renderer.draw_line(
                14.0,
                foot_y,
                w - 14.0,
                foot_y,
                1.0,
                if self.is_light {
                    rgba(0.06, 0.08, 0.12, 0.08)
                } else {
                    rgba(1.0, 1.0, 1.0, 0.09)
                },
            );
            let idx_tag = match self.index_mgr.status() {
                IndexStatus::Ready => {
                    let n = self.index_mgr.live_count();
                    if n >= 10_000 {
                        format!("内置索引 {:.1} 万项", n as f64 / 10_000.0)
                    } else {
                        format!("内置索引 {} 项", n)
                    }
                }
                IndexStatus::Loading => "正在载入全盘 NTFS 索引...".to_string(),
                IndexStatus::NotElevated => "需管理员权限启用全盘文件索引".to_string(),
                _ => "Esc 关闭".to_string(),
            };
            let hint = format!(
                "↵ 打开 / 复制  ·  Ctrl+↵ 定位文件  ·  ↑↓ 选择  ·  {}",
                idx_tag
            );
            self.renderer.draw_text(
                &hint,
                &self.renderer.fmt_small,
                rect(16.0, foot_y + 2.0, w - 16.0, h - 2.0),
                ink(0.46),
            );
        }

        if self.renderer.end_frame() {
            self.loaded_icons.clear();
            self.pending_icon_loads.clear();
            apply_spotlight_acrylic(self.hwnd, self.is_light);
            self.rebuild_entries();
            let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
        }
    }

    fn update_ime_pos(&self) {
        unsafe {
            let himc = ImmGetContext(self.hwnd);
            if !himc.is_invalid() {
                let scale = self.dpi / 96.0;
                let split = byte_idx_at_char(&self.query, self.cursor_char);
                let prefix = if self.ime_comp.is_empty() {
                    self.query[..split].to_string()
                } else {
                    format!("{}{}", &self.query[..split], &self.ime_comp)
                };
                let tw = if prefix.is_empty() {
                    0.0
                } else {
                    self.renderer.measure_text_width(
                        &prefix,
                        &self.renderer.fmt_title,
                        BAR_W_DIP - 188.0,
                    )
                };
                let cf = COMPOSITIONFORM {
                    dwStyle: CFS_POINT,
                    ptCurrentPos: POINT {
                        x: ((50.0 + tw) * scale).round() as i32,
                        y: ((INPUT_H_DIP - 10.0) * scale).round() as i32,
                    },
                    ..Default::default()
                };
                let _ = ImmSetCompositionWindow(himc, &cf);
                let _ = ImmReleaseContext(self.hwnd, himc);
            }
        }
    }

    fn handle_ime_composition(&mut self, lparam: LPARAM) {
        unsafe {
            let himc = ImmGetContext(self.hwnd);
            if himc.is_invalid() {
                return;
            }
            if (lparam.0 as u32 & GCS_RESULTSTR.0) != 0 {
                let bytes = ImmGetCompositionStringW(himc, GCS_RESULTSTR, None, 0);
                if bytes > 0 {
                    let u16_len = (bytes as usize) / 2;
                    let byte_cap = (u16_len * 2) as u32;
                    if byte_cap > 0 {
                        let mut buf = vec![0u16; u16_len];
                        let got = ImmGetCompositionStringW(
                            himc,
                            GCS_RESULTSTR,
                            Some(buf.as_mut_ptr() as *mut _),
                            byte_cap,
                        );
                        let actual_u16 = if got > 0 {
                            ((got as usize) / 2).min(u16_len)
                        } else {
                            0
                        };
                        let res = String::from_utf16_lossy(&buf[..actual_u16]);
                        self.ime_comp.clear();
                        if !res.is_empty() {
                            self.insert_text_at_caret(&res);
                        }
                    }
                }
            }
            if (lparam.0 as u32 & GCS_COMPSTR.0) != 0 {
                let bytes = ImmGetCompositionStringW(himc, GCS_COMPSTR, None, 0);
                if bytes > 0 {
                    let u16_len = (bytes as usize) / 2;
                    let byte_cap = (u16_len * 2) as u32;
                    if byte_cap > 0 {
                        let mut buf = vec![0u16; u16_len];
                        let got = ImmGetCompositionStringW(
                            himc,
                            GCS_COMPSTR,
                            Some(buf.as_mut_ptr() as *mut _),
                            byte_cap,
                        );
                        let actual_u16 = if got > 0 {
                            ((got as usize) / 2).min(u16_len)
                        } else {
                            0
                        };
                        self.ime_comp = String::from_utf16_lossy(&buf[..actual_u16]);
                    } else {
                        self.ime_comp.clear();
                    }
                } else {
                    self.ime_comp.clear();
                }
                self.on_query_edited();
            }
            let _ = ImmReleaseContext(self.hwnd, himc);
            self.update_ime_pos();
        }
    }

    fn paste_clipboard(&mut self) {
        if let Some(text) = crate::core::win32_util::read_clipboard_text_safe(256) {
            let clean: String = text
                .chars()
                .filter(|&c| !c.is_control())
                .take(120)
                .collect();
            if !clean.is_empty() {
                self.insert_text_at_caret(&clean);
            }
        }
    }
}

unsafe extern "system" fn spotlight_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT
        | WM_DWMCOMPOSITIONCHANGED
        | WM_ACTIVATE
        | WM_SYSCOMMAND
        | WM_TIMER
        | WM_SPOTLIGHT_FILES_READY
        | WM_SPOTLIGHT_INDEX_READY
        | WM_SPOTLIGHT_ICON_READY
        | WM_IME_STARTCOMPOSITION
        | WM_IME_COMPOSITION
        | WM_IME_ENDCOMPOSITION
        | WM_KEYDOWN
        | WM_CHAR
        | WM_MOUSEMOVE
        | WM_LBUTTONDOWN
        | WM_LBUTTONUP
        | WM_MOUSEWHEEL
        | WM_SETCURSOR
        | WM_CLOSE
        | WM_DESTROY => {}
        _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
    }

    if let Some(rc) = crate::core::win32_util::clone_wnd_rc::<SpotlightBarInner>(hwnd) {
        let Ok(mut bar) = rc.try_borrow_mut() else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        match msg {
            WM_PAINT => {
                let _ = ValidateRect(hwnd, None);
                bar.render();
                return LRESULT(0);
            }
            WM_DWMCOMPOSITIONCHANGED => {
                apply_spotlight_acrylic(hwnd, bar.is_light);
                return LRESULT(0);
            }
            WM_ACTIVATE => {
                let state = (wparam.0 & 0xFFFF) as u32;
                if state == WA_INACTIVE && bar.open {
                    // Guard against transient Alt-release / IME / Electron / Qt focus bounce
                    // within the first 220ms right after Alt+Space summon!
                    if bar.opened_at.elapsed() < Duration::from_millis(220) {
                        if bar.focus_reassert_count < 3 {
                            bar.focus_reassert_count += 1;
                            bar.force_activate();
                        }
                    } else {
                        bar.close();
                    }
                }
                return LRESULT(0);
            }
            WM_SYSCOMMAND => {
                // Suppress Alt-release ghost system menu activation/beep inside Spotlight!
                if (wparam.0 & 0xFFF0) == SC_KEYMENU as usize {
                    return LRESULT(0);
                }
            }
            WM_TIMER => {
                if wparam.0 == SPOTLIGHT_CARET_TIMER {
                    bar.caret_on = !bar.caret_on;
                    if bar.open {
                        bar.render();
                    }
                } else if wparam.0 == SPOTLIGHT_FILE_DEBOUNCE_TIMER {
                    bar.trigger_file_query();
                } else if wparam.0 == SPOTLIGHT_TOAST_TIMER {
                    bar.close();
                } else if wparam.0 == SPOTLIGHT_OUTSIDE_WATCH_TIMER {
                    bar.tick_outside_click_watch();
                } else if wparam.0 == SPOTLIGHT_UNLOAD_TIMER {
                    let _ = KillTimer(hwnd, SPOTLIGHT_UNLOAD_TIMER);
                    if !bar.open {
                        bar.index_mgr.unload_immediately();
                    }
                }
                return LRESULT(0);
            }
            WM_SPOTLIGHT_FILES_READY => {
                bar.handle_files_ready();
                return LRESULT(0);
            }
            WM_SPOTLIGHT_INDEX_READY => {
                bar.handle_index_ready();
                return LRESULT(0);
            }
            WM_SPOTLIGHT_ICON_READY => {
                bar.handle_app_icons_ready();
                return LRESULT(0);
            }
            WM_IME_STARTCOMPOSITION => {
                bar.update_ime_pos();
            }
            WM_IME_COMPOSITION => {
                bar.handle_ime_composition(lparam);
                return LRESULT(0);
            }
            WM_IME_ENDCOMPOSITION => {
                if !bar.ime_comp.is_empty() {
                    bar.ime_comp.clear();
                    bar.on_query_edited();
                }
            }
            WM_KEYDOWN => {
                let vk = VIRTUAL_KEY(wparam.0 as u16);
                let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                match vk {
                    VK_ESCAPE => {
                        if !bar.query.is_empty() || !bar.ime_comp.is_empty() {
                            bar.query.clear();
                            bar.cursor_char = 0;
                            bar.query_selected_all = false;
                            bar.ime_comp.clear();
                            bar.on_query_edited();
                        } else {
                            bar.close();
                        }
                        return LRESULT(0);
                    }
                    VK_LEFT => {
                        if bar.query_selected_all {
                            bar.query_selected_all = false;
                            bar.cursor_char = 0;
                        } else if ctrl {
                            bar.cursor_char = prev_word_boundary(&bar.query, bar.cursor_char);
                        } else if bar.cursor_char > 0 {
                            bar.cursor_char -= 1;
                        }
                        bar.reset_caret_blink();
                        bar.update_ime_pos();
                        bar.render();
                        return LRESULT(0);
                    }
                    VK_RIGHT => {
                        let total = bar.query.chars().count();
                        if bar.query_selected_all {
                            bar.query_selected_all = false;
                            bar.cursor_char = total;
                        } else if ctrl {
                            bar.cursor_char = next_word_boundary(&bar.query, bar.cursor_char);
                        } else if bar.cursor_char < total {
                            bar.cursor_char += 1;
                        }
                        bar.reset_caret_blink();
                        bar.update_ime_pos();
                        bar.render();
                        return LRESULT(0);
                    }
                    VK_HOME => {
                        bar.query_selected_all = false;
                        bar.cursor_char = 0;
                        bar.reset_caret_blink();
                        bar.update_ime_pos();
                        bar.render();
                        return LRESULT(0);
                    }
                    VK_END => {
                        bar.query_selected_all = false;
                        bar.cursor_char = bar.query.chars().count();
                        bar.reset_caret_blink();
                        bar.update_ime_pos();
                        bar.render();
                        return LRESULT(0);
                    }
                    VK_RETURN => {
                        if !bar.entries.is_empty() {
                            let sel = bar.selected;
                            bar.activate_entry(sel, ctrl);
                        }
                        return LRESULT(0);
                    }
                    VK_DOWN | VK_TAB => {
                        let n = bar.entries.len().min(MAX_VISIBLE_ROWS);
                        if n > 0 {
                            bar.pending_confirm_cmd = None;
                            bar.selected = (bar.selected + 1) % n;
                            bar.ensure_selected_in_view();
                            bar.render();
                        }
                        return LRESULT(0);
                    }
                    VK_UP => {
                        let n = bar.entries.len().min(MAX_VISIBLE_ROWS);
                        if n > 0 {
                            bar.pending_confirm_cmd = None;
                            bar.selected = if bar.selected == 0 { n - 1 } else { bar.selected - 1 };
                            bar.ensure_selected_in_view();
                            bar.render();
                        }
                        return LRESULT(0);
                    }
                    VK_BACK => {
                        bar.backspace_at_caret(ctrl);
                        return LRESULT(0);
                    }
                    VK_DELETE => {
                        bar.delete_at_caret(ctrl);
                        return LRESULT(0);
                    }
                    VK_V if ctrl => {
                        bar.paste_clipboard();
                        return LRESULT(0);
                    }
                    _ if ctrl && vk.0 == b'C' as u16 => {
                        if !bar.query.is_empty() {
                            copy_text_to_clipboard(&bar.query);
                            bar.copied_toast = Some(("已复制文本".to_string(), Instant::now()));
                            bar.render();
                        }
                        return LRESULT(0);
                    }
                    _ if ctrl && vk.0 == b'A' as u16 => {
                        if !bar.query.is_empty() {
                            bar.query_selected_all = true;
                            bar.cursor_char = bar.query.chars().count();
                            bar.render();
                        }
                        return LRESULT(0);
                    }
                    _ => {}
                }
            }
            WM_CHAR => {
                bar.on_char(wparam.0 as u32);
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                let x = (lparam.0 & 0xFFFF) as i16 as f32 * 96.0 / bar.dpi;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 * 96.0 / bar.dpi;
                bar.in_input_box = y < INPUT_H_DIP;
                let next_hov = bar.hit_test_row(x, y);
                if next_hov != bar.hovered_row {
                    bar.hovered_row = next_hov;
                    if let Some(i) = next_hov {
                        bar.selected = i;
                    }
                    bar.render();
                }
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                let x = (lparam.0 & 0xFFFF) as i16 as f32 * 96.0 / bar.dpi;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 * 96.0 / bar.dpi;
                if y < INPUT_H_DIP {
                    bar.move_caret_to_x(x);
                }
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                let x = (lparam.0 & 0xFFFF) as i16 as f32 * 96.0 / bar.dpi;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 * 96.0 / bar.dpi;
                if let Some(i) = bar.hit_test_row(x, y) {
                    let ctrl = (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0;
                    bar.activate_entry(i, ctrl);
                }
                return LRESULT(0);
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
                let n = bar.entries.len().min(MAX_VISIBLE_ROWS);
                if n > 0 {
                    bar.pending_confirm_cmd = None;
                    if delta < 0 {
                        bar.selected = (bar.selected + 1) % n;
                    } else {
                        bar.selected = if bar.selected == 0 { n - 1 } else { bar.selected - 1 };
                    }
                    bar.ensure_selected_in_view();
                    bar.render();
                }
                return LRESULT(0);
            }
            WM_SETCURSOR => {
                let cur = if bar.hovered_row.is_some() {
                    IDC_HAND
                } else if bar.in_input_box {
                    IDC_IBEAM
                } else {
                    IDC_ARROW
                };
                if let Ok(h) = LoadCursorW(None, cur) {
                    SetCursor(h);
                }
                return LRESULT(1);
            }
            WM_CLOSE | WM_DESTROY => {
                return LRESULT(0);
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn app_icon_key(id: &str) -> String {
    format!("sp_app:{}", id)
}

fn file_icon_key(path: &std::path::Path) -> String {
    format!("sp_file:{}", path.to_string_lossy().to_lowercase())
}

fn apply_spotlight_acrylic(hwnd: HWND, is_light: bool) {
    unsafe {
        let dark: i32 = if is_light { 0 } else { 1 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        let border_color: u32 = if is_light { 0x00D6_DCE4 } else { 0x0048_4E5C };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border_color as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
    }
    let _ = crate::core::win32_util::set_window_accent_policy(
        hwnd,
        4,
        2,
        if is_light { 0xD4FA_F8F5 } else { 0xC816_1A26 },
    );
}

fn monitor_under_cursor() -> (RECT, f32) {
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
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

fn copy_text_to_clipboard(text: &str) {
    let _ = crate::graphics::image_codec::write_text_to_clipboard(text);
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*b as char);
            }
            b' ' => out.push('+'),
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

fn byte_idx_at_char(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}

fn insert_str_at_char(s: &mut String, char_idx: usize, text: &str) -> usize {
    let clamped = char_idx.min(s.chars().count());
    let b = byte_idx_at_char(s, clamped);
    s.insert_str(b, text);
    clamped + text.chars().count()
}

fn is_word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

fn prev_word_boundary(s: &str, char_idx: usize) -> usize {
    let chars: Vec<char> = s.chars().collect();
    let mut i = char_idx.min(chars.len());
    while i > 0 && !is_word_char(chars[i - 1]) {
        i -= 1;
    }
    while i > 0 && is_word_char(chars[i - 1]) {
        i -= 1;
    }
    i
}

fn next_word_boundary(s: &str, char_idx: usize) -> usize {
    let chars: Vec<char> = s.chars().collect();
    let mut i = char_idx.min(chars.len());
    while i < chars.len() && is_word_char(chars[i]) {
        i += 1;
    }
    while i < chars.len() && !is_word_char(chars[i]) {
        i += 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caret_utf8_insert_and_word_jumps_work_accurately() {
        let mut s = String::from("你好 world");
        let pos = insert_str_at_char(&mut s, 2, "呀");
        assert_eq!(s, "你好呀 world");
        assert_eq!(pos, 3);
        assert_eq!(prev_word_boundary(&s, s.chars().count()), 4);
        assert_eq!(prev_word_boundary(&s, 4), 0);
        assert_eq!(next_word_boundary(&s, 0), 4);
        assert_eq!(next_word_boundary(&s, 4), 9);
    }

    fn make_test_shortcut(name: &str) -> AppShortcut {
        AppShortcut {
            id: format!("{}.lnk", name.to_lowercase()),
            name: name.to_string(),
            target: LaunchTarget::File(std::path::PathBuf::from(format!("C:\\Apps\\{}.exe", name))),
            icon_source: IconSource::ShortcutFile(std::path::PathBuf::from(format!("C:\\Apps\\{}.lnk", name))),
            affinity: crate::platform::app_catalog::AffinityRank {
                category: crate::platform::app_catalog::AppCategory::Other,
                sub_rank: 0,
            },
            in_main_grid: true,
            search: crate::features::launchpad::search::SearchIndex::build_with_aliases(name, &[]),
        }
    }

    #[test]
    fn issue1_1_spotlight_apps_beat_power_commands_and_confirm_before_shutdown() {
        let gpu = SharedGpuContext::new().expect("SharedGpuContext");
        let sp = SpotlightBar::create(&gpu, HWND::default(), false).expect("SpotlightBar");
        let mut inner = sp.inner.borrow_mut();
        inner.catalog = vec![
            make_test_shortcut("Git"),
            make_test_shortcut("Reader"),
            make_test_shortcut("PowerPoint"),
        ];

        for (q, expected_app) in [("g", "Git"), ("re", "Reader"), ("power", "PowerPoint")] {
            inner.query = q.to_string();
            inner.cursor_char = q.chars().count();
            inner.on_query_edited();
            match inner.entries.get(inner.selected) {
                Some(SpotlightEntry::App { name, .. }) => assert_eq!(
                    name, expected_app,
                    "query {:?} should select app {:?} by default",
                    q, expected_app
                ),
                other => panic!(
                    "query {:?} MUST select app {:?} (never Shutdown/Restart!), got {:?}",
                    q, expected_app, other
                ),
            }
        }

        // Exact "shutdown" MUST require 2-step confirmation (1st Enter arms, 2nd Enter dispatches)
        inner.query = "shutdown".to_string();
        inner.cursor_char = 8;
        inner.on_query_edited();
        assert!(matches!(
            inner.entries.get(0),
            Some(SpotlightEntry::Command {
                id: SpotlightCommandId::Shutdown,
                ..
            })
        ));
        inner.activate_entry(0, false);
        assert!(
            inner.pending_commands.lock().unwrap().is_empty(),
            "first Enter on Shutdown MUST arm confirmation instead of shutting down immediately"
        );
        inner.activate_entry(0, false);
        assert_eq!(
            *inner.pending_commands.lock().unwrap(),
            vec![SpotlightCommandId::Shutdown],
            "second Enter on Shutdown MUST confirm and dispatch"
        );
    }

    #[test]
    fn issue1_6_switching_from_file_search_to_math_clears_stale_file_hits() {
        let gpu = SharedGpuContext::new().expect("SharedGpuContext");
        let sp = SpotlightBar::create(&gpu, HWND::default(), false).expect("SpotlightBar");
        let mut inner = sp.inner.borrow_mut();

        // Simulate existing file hits from an earlier `report` search
        let stale_gen = inner.file_query_gen.load(Ordering::SeqCst);
        inner.file_hits = vec![FileHit {
            name: "report.pdf".to_string(),
            path: std::path::PathBuf::from(r"D:\Docs\report.pdf"),
            parent: r"D:\Docs".to_string(),
            is_folder: false,
        }];
        inner.query = "2+2".to_string();
        inner.cursor_char = 3;
        inner.on_query_edited();
        inner.trigger_file_query();

        assert!(
            inner.file_hits.is_empty(),
            "switching directly to math `2+2` must clear stale file_hits"
        );
        assert!(
            !inner
                .entries
                .iter()
                .any(|e| matches!(e, SpotlightEntry::File { .. })),
            "math results must not include stale report.pdf"
        );
        // Late async file batch from `stale_gen` must be rejected cleanly
        *inner.pending_files.lock().unwrap() = Some(PendingFileBatch {
            gen_id: stale_gen,
            hits: vec![FileHit {
                name: "late.pdf".to_string(),
                path: std::path::PathBuf::from(r"D:\Docs\late.pdf"),
                parent: r"D:\Docs".to_string(),
                is_folder: false,
            }],
            icons: Vec::new(),
        });
        inner.handle_files_ready();
        assert!(inner.file_hits.is_empty(), "late file batch from old generation must be ignored");
    }

    #[test]
    fn qa06_spotlight_wm_char_preserves_utf16_surrogate_pairs() {
        let gpu = SharedGpuContext::new().expect("SharedGpuContext");
        let sp = SpotlightBar::create(&gpu, HWND::default(), false).expect("SpotlightBar");
        let mut inner = sp.inner.borrow_mut();
        for unit in "甲𠮷乙🚀".encode_utf16() {
            inner.on_char(unit as u32);
        }
        assert_eq!(
            inner.query, "甲𠮷乙🚀",
            "Spotlight WM_CHAR must combine UTF-16 surrogate pairs cleanly"
        );
    }

    #[test]
    fn qa10_spotlight_8_rows_stays_within_monitor_work_area() {
        let gpu = SharedGpuContext::new().expect("SharedGpuContext");
        let sp = SpotlightBar::create(&gpu, HWND::default(), false).expect("SpotlightBar");
        let mut inner = sp.inner.borrow_mut();
        inner.file_hits = (0..12)
            .map(|i| FileHit {
                name: format!("file_{:02}.txt", i),
                path: std::path::PathBuf::from(format!("D:\\Docs\\file_{:02}.txt", i)),
                parent: r"D:\Docs".to_string(),
                is_folder: false,
            })
            .collect();
        inner.query = "file_".to_string();
        inner.cursor_char = 5;
        inner.rebuild_entries();

        for (w, h, dpi) in [
            (1280, 720, 120.0f32),  // 125%
            (1280, 720, 144.0f32),  // 150%
            (1920, 1080, 192.0f32), // 200%
        ] {
            inner.mon_rect = RECT {
                left: 0,
                top: 0,
                right: w,
                bottom: h,
            };
            inner.dpi = dpi;
            inner.win_top_px = (h as f32 * 0.21) as i32;
            inner.win_h_dip = INPUT_H_DIP;
            inner.sync_window_height();
            let scale = dpi / 96.0;
            let h_px = (inner.win_h_dip * scale).round() as i32;
            assert!(
                inner.win_top_px >= inner.mon_rect.top,
                "{w}x{h}@{dpi}: top_px={} < mon.top",
                inner.win_top_px
            );
            assert!(
                inner.win_top_px + h_px <= inner.mon_rect.bottom,
                "{w}x{h}@{dpi}: bottom={} overflows mon.bottom={}",
                inner.win_top_px + h_px,
                inner.mon_rect.bottom
            );
        }
    }

    #[test]
    fn fs1_spotlight_close_releases_catalog_results_query_and_icons() {
        let gpu = SharedGpuContext::new().expect("SharedGpuContext");
        let sp = SpotlightBar::create(&gpu, HWND::default(), false).expect("SpotlightBar");
        let mut inner = sp.inner.borrow_mut();
        let fb = icon_loader::make_fallback_icon(32);
        inner.open = true;
        inner.catalog = (0..40)
            .map(|i| make_test_shortcut(&format!("SpotApp{i:02}")))
            .collect();
        inner.file_hits = (0..5)
            .map(|i| FileHit {
                name: format!("doc_{i}.md"),
                path: std::path::PathBuf::from(format!(r"D:\Docs\doc_{i}.md")),
                parent: r"D:\Docs".to_string(),
                is_folder: false,
            })
            .collect();
        inner.query = "doc".to_string();
        inner.cursor_char = 3;
        inner.ime_comp = "wendang".to_string();
        inner.rebuild_entries();
        inner.renderer.ensure_icon("sp_app:0", &fb);
        inner.loaded_icons.insert("sp_app:0".to_string());
        inner.pending_icon_loads.insert("sp_app:1".to_string());
        *inner.pending_files.lock().unwrap() = Some(PendingFileBatch {
            gen_id: 99,
            hits: Vec::new(),
            icons: Vec::new(),
        });
        inner
            .pending_app_icons
            .lock()
            .unwrap()
            .push(("sp_app:late".to_string(), fb.clone()));

        inner.close();

        assert!(!inner.open);
        assert!(inner.catalog.is_empty(), "close() must clear duplicated catalog");
        assert!(inner.file_hits.is_empty(), "close() must clear file_hits");
        assert!(inner.entries.is_empty(), "close() must clear entries");
        assert!(inner.query.is_empty(), "close() must clear query");
        assert!(inner.ime_comp.is_empty(), "close() must clear ime_comp");
        assert!(inner.loaded_icons.is_empty(), "close() must clear loaded_icons");
        assert!(
            inner.pending_icon_loads.is_empty(),
            "close() must clear pending_icon_loads"
        );
        assert!(
            inner.pending_files.lock().unwrap().is_none(),
            "close() must drop queued pending_files batch"
        );
        assert!(
            inner.pending_app_icons.lock().unwrap().is_empty(),
            "close() must clear queued pending_app_icons"
        );
        assert!(
            inner.renderer.get_icon("sp_app:0").is_none(),
            "close() must release cached renderer icons"
        );

        // Late worker icon callback while closed must NOT repopulate icon caches
        inner
            .pending_app_icons
            .lock()
            .unwrap()
            .push(("sp_app:late2".to_string(), fb));
        inner.handle_app_icons_ready();
        assert!(inner.loaded_icons.is_empty());
        assert!(inner.renderer.get_icon("sp_app:late2").is_none());
    }
}
