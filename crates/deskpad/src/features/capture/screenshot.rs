//! Full-featured native Windows 11 Screenshot, Annotation, Color Picker & Screen Pin (`贴图`) suite:
//! - Instant atomic full-virtual-screen freeze capture (all monitors, zero flicker, zero idle VRAM).
//! - Smart window & child-panel auto-snap using `DWMWA_EXTENDED_FRAME_BOUNDS`.
//! - Real-time 11×11 zoomed Pixel Magnifier + HEX / RGB Color Picker (`C` copies `#RRGGBB`, `Shift+C` copies `rgb(...)`).
//! - Crisp GPU Direct2D annotations: Rectangle, Ellipse, Tapered Arrow, Freehand Brush, True Pixelate
//!   Mosaic, Inline DirectWrite Text (with full Chinese IME), 6 colors, 3 stroke weights, `Ctrl+Z` undo.
//! - Lossless baking to Windows Clipboard (`CF_DIB` + `PNG`), native Save PNG dialog (`Ctrl+S`),
//!   and unlimited floating topmost Screen Pins (`贴图`: drag, wheel zoom, `Alt+Wheel` opacity, double-click close).

use std::ffi::c_void;
use std::time::{SystemTime, UNIX_EPOCH};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{BOOL, COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED,
    D2D1_PIXEL_FORMAT, D2D_POINT_2F, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, ID2D1DCRenderTarget,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_WORD_WRAPPING_NO_WRAP, IDWriteFactory,
};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND, DwmGetWindowAttribute, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BeginPaint, BitBlt, CAPTUREBLT, CreateCompatibleBitmap,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC, DeleteObject, EndPaint,
    GetDC, GetDIBits, GetMonitorInfoW, HALFTONE, InvalidateRect, MONITORINFO,
    MONITOR_DEFAULTTONEAREST, MonitorFromPoint, PAINTSTRUCT, ReleaseDC, SRCCOPY, SelectObject,
    SetBrushOrgEx, SetStretchBltMode, StretchDIBits, ValidateRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::Ime::{
    CFS_POINT, COMPOSITIONFORM, GCS_COMPSTR, GCS_RESULTSTR, ImmGetCompositionStringW,
    ImmGetContext, ImmReleaseContext, ImmSetCompositionWindow,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, ReleaseCapture, SetCapture, SetFocus, VIRTUAL_KEY, VK_BACK, VK_C, VK_CONTROL,
    VK_DOWN, VK_ESCAPE, VK_L, VK_LEFT, VK_MENU, VK_RETURN, VK_RIGHT, VK_S, VK_SHIFT, VK_T, VK_UP,
    VK_Z,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, AppendMenuW, BringWindowToTop, CS_DBLCLKS,
    CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu, DestroyWindow, EnumChildWindows,
    EnumWindows, GWL_EXSTYLE, GWLP_USERDATA, GetClassNameW, GetClientRect, GetCursorPos,
    GetForegroundWindow, GetLayeredWindowAttributes, GetSystemMetrics, GetWindowLongPtrW,
    GetWindowRect, GetWindowThreadProcessId, HWND_TOPMOST, IDC_ARROW, IDC_CROSS, IDC_HAND,
    IDC_IBEAM, IDC_SIZEALL, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE, IsHungAppWindow,
    IsIconic,
    IsWindowVisible, LWA_ALPHA, LoadCursorW, MF_SEPARATOR, MF_STRING, PostMessageW, RegisterClassW,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SW_SHOW, SW_SHOWNOACTIVATE, SetCursor, SetForegroundWindow,
    SetLayeredWindowAttributes, SetWindowPos, ShowWindow, TPM_LEFTALIGN,
    TPM_RETURNCMD, TPM_TOPALIGN, TrackPopupMenu, WM_APP, WM_CHAR, WM_CLOSE, WM_DESTROY,
    WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION, WM_IME_STARTCOMPOSITION, WM_KEYDOWN,
    WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_PAINT,
    WM_RBUTTONUP, WM_SETCURSOR, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE,
    WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::graphics::image_codec;
use crate::graphics::liquid_glass::{LiquidGlassRenderer, SharedGpuContext};
use crate::features::capture::long_screenshot::LongCaptureSession;
use crate::graphics::renderer::{point_in_rect, rect, rgba};

const SCREENSHOT_CLASS: PCWSTR = w!("DeskPad_Screenshot_Overlay_v1");
const PIN_CLASS: PCWSTR = w!("DeskPad_Pinned_Image_v1");

/// Posted to `owner_hwnd` (`ipc_hwnd`) when a screenshot overlay closes or wants to spawn a Pin.
pub const WM_SCREENSHOT_FINISHED: u32 = WM_APP + 66;
/// Posted to `owner_hwnd` when a pinned image window requests removal (`wparam = pin_id`).
pub const WM_PIN_CLOSED: u32 = WM_APP + 67;
/// Posted to `owner_hwnd` when user selects "关闭全部贴图" from a pin's right-click menu.
pub const WM_PIN_CLOSE_ALL: u32 = WM_APP + 68;

const PRESET_COLORS: [(f32, f32, f32); 6] = [
    (1.00, 0.24, 0.22), // Red
    (1.00, 0.58, 0.05), // Orange
    (1.00, 0.82, 0.08), // Yellow
    (0.20, 0.82, 0.40), // Green
    (0.08, 0.56, 1.00), // Blue
    (0.98, 0.98, 0.99), // White
];

const STROKE_WIDTHS: [f32; 3] = [2.5, 4.5, 7.5];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CapturePhase {
    HoverSnap,
    DraggingNew,
    Editing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolKind {
    Select,
    Rect,
    Ellipse,
    Arrow,
    Brush,
    Mosaic,
    Text,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ResizeHandle {
    Move,
    TopLeft,
    Top,
    TopRight,
    Right,
    BottomRight,
    Bottom,
    BottomLeft,
    Left,
}

#[derive(Debug, Clone)]
enum Annotation {
    Rect {
        r: RECT,
        color: D2D1_COLOR_F,
        stroke: f32,
    },
    Ellipse {
        r: RECT,
        color: D2D1_COLOR_F,
        stroke: f32,
    },
    Arrow {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        color: D2D1_COLOR_F,
        stroke: f32,
    },
    Brush {
        pts: Vec<(f32, f32)>,
        color: D2D1_COLOR_F,
        stroke: f32,
    },
    Mosaic {
        /// Overlay-local pixel centers stamped with real block pixelation
        pts: Vec<(i32, i32)>,
        radius: i32,
        block: i32,
    },
    Text {
        x: f32,
        y: f32,
        text: String,
        color: D2D1_COLOR_F,
        font_px: f32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ToolbarBtn {
    Tool(ToolKind),
    Color(usize),
    Stroke(usize),
    Undo,
    LongShot,
    Pin,
    Save,
    Cancel,
    Copy,
}

#[derive(Debug, Clone)]
struct PendingPinRequest {
    width: u32,
    height: u32,
    bgra: Vec<u8>,
    screen_x: i32,
    screen_y: i32,
}

/// Manages active fullscreen screenshot capture sessions AND unlimited floating pinned images (`贴图`).
/// Allocates 0 MB VRAM while idle when no capture or pin is open!
pub struct ScreenshotManager {
    owner_hwnd: HWND,
    shared_gpu: SharedGpuContext,
    overlay: Option<Box<ScreenshotOverlay>>,
    long_session: Option<Box<LongCaptureSession>>,
    pins: Vec<Box<PinnedWindow>>,
    next_pin_id: usize,
}

impl ScreenshotManager {
    pub fn new(owner_hwnd: HWND, shared_gpu: SharedGpuContext) -> Self {
        Self {
            owner_hwnd,
            shared_gpu,
            overlay: None,
            long_session: None,
            pins: Vec::new(),
            next_pin_id: 1,
        }
    }

    pub fn is_capturing(&self) -> bool {
        self.overlay.is_some() || self.long_session.is_some()
    }

    pub fn own_hwnds(&self) -> Vec<HWND> {
        let mut out = Vec::with_capacity(self.pins.len() + 3);
        if let Some(ref ov) = self.overlay {
            out.push(ov.hwnd);
        }
        if let Some(ref ls) = self.long_session {
            out.extend_from_slice(&ls.own_hwnds());
        }
        for pin in &self.pins {
            out.push(pin.hwnd);
        }
        out
    }

    pub fn start_capture(&mut self) {
        if self.overlay.is_some() || self.long_session.is_some() {
            return;
        }
        // Refresh SharedGpuContext automatically if a GPU TDR / driver reset occurred!
        if self.shared_gpu.is_device_lost() {
            if let Ok(fresh) = SharedGpuContext::new() {
                self.shared_gpu = fresh;
            }
        }
        if let Ok(ov) = ScreenshotOverlay::create(&self.shared_gpu, self.owner_hwnd) {
            self.overlay = Some(ov);
        }
    }

    pub fn on_overlay_finished(&mut self) {
        if let Some(mut ov) = self.overlay.take() {
            let pin_req = ov.take_pending_pin();
            let long_req = ov.take_pending_long_capture();
            drop(ov); // Free 100% of full-virtual-screen GPU swapchain + capture buffer immediately!
            if let Some((screen_rect, init_bgra)) = long_req {
                if self.shared_gpu.is_device_lost() {
                    if let Ok(fresh) = SharedGpuContext::new() {
                        self.shared_gpu = fresh;
                    }
                }
                if let Ok(session) = LongCaptureSession::start(
                    &self.shared_gpu,
                    self.owner_hwnd,
                    screen_rect,
                    init_bgra,
                ) {
                    self.long_session = Some(session);
                }
            } else if let Some(req) = pin_req {
                self.pin_image_at(req.width, req.height, req.bgra, req.screen_x, req.screen_y);
            }
        }
    }

    pub fn on_long_capture_finished(&mut self) {
        if let Some(mut ls) = self.long_session.take() {
            let pin_req = ls.take_pending_pin();
            drop(ls);
            if let Some(req) = pin_req {
                self.pin_image_at(req.width, req.height, req.bgra, req.screen_x, req.screen_y);
            }
        }
    }

    /// Spawns a floating topmost Screen Pin (`贴图`) centered on the cursor's active monitor.
    pub fn pin_image_centered(&mut self, width: u32, height: u32, bgra: Vec<u8>) {
        let mon = cursor_monitor_rect();
        let x = mon.left + ((mon.right - mon.left) - width as i32) / 2;
        let y = mon.top + ((mon.bottom - mon.top) - height as i32) / 2;
        self.pin_image_at(width, height, bgra, x, y);
    }

    pub fn pin_image_at(
        &mut self,
        width: u32,
        height: u32,
        bgra: Vec<u8>,
        screen_x: i32,
        screen_y: i32,
    ) {
        let Some(expected) = (width as usize)
            .checked_mul(height as usize)
            .and_then(|n| n.checked_mul(4))
        else {
            return;
        };
        if width == 0 || height == 0 || bgra.len() < expected {
            return;
        }
        let id = self.next_pin_id;
        self.next_pin_id = self.next_pin_id.wrapping_add(1).max(1);
        if let Ok(pin) = PinnedWindow::create(
            self.owner_hwnd,
            id,
            width,
            height,
            bgra,
            screen_x,
            screen_y,
        ) {
            self.pins.push(pin);
        }
    }

    pub fn close_pin(&mut self, id: usize) {
        self.pins.retain(|p| p.id != id);
    }

    pub fn close_all_pins(&mut self) {
        self.pins.clear();
    }
}

/// One visible top-level window in exact front-to-back Z-order plus its clipped child UI panels.
#[derive(Debug, Clone)]
struct SnapWindow {
    bounds: RECT,
    children: Vec<RECT>,
}

/// Full-virtual-screen interactive Screenshot, Color Picker & Annotation overlay.
struct ScreenshotOverlay {
    hwnd: HWND,
    inner: std::rc::Rc<std::cell::RefCell<ScreenshotOverlayInner>>,
}

struct ScreenshotOverlayInner {
    hwnd: HWND,
    owner_hwnd: HWND,
    shared_gpu: SharedGpuContext,
    renderer: LiquidGlassRenderer,

    vx: i32,
    vy: i32,
    vw: i32,
    vh: i32,
    capture_bgra: Vec<u8>,
    snap_windows: Vec<SnapWindow>,
    monitor_rects: Vec<RECT>,

    phase: CapturePhase,
    cursor_px: POINT,
    drag_start: POINT,
    sel: RECT,
    active_handle: Option<ResizeHandle>,
    handle_start_sel: RECT,
    handle_start_pt: POINT,

    tool: ToolKind,
    color_idx: usize,
    stroke_idx: usize,
    annotations: Vec<Annotation>,
    in_progress: Option<Annotation>,
    editing_text: Option<(f32, f32, String, String)>, // (x, y, committed, ime_comp)
    hovered_btn: Option<ToolbarBtn>,
    toolbar_items: Vec<(ToolbarBtn, D2D_RECT_F)>,

    pending_pin: Option<PendingPinRequest>,
    pending_long_capture: Option<(RECT, Vec<u8>)>,
    finished: bool,
}

impl ScreenshotOverlay {
    fn create(
        shared_gpu: &SharedGpuContext,
        owner_hwnd: HWND,
    ) -> windows::core::Result<Box<Self>> {
        unsafe {
            let vx = GetSystemMetrics(SM_XVIRTUALSCREEN);
            let vy = GetSystemMetrics(SM_YVIRTUALSCREEN);
            let vw = GetSystemMetrics(SM_CXVIRTUALSCREEN).max(320);
            let vh = GetSystemMetrics(SM_CYVIRTUALSCREEN).max(240);
            let capture_bgra = capture_virtual_screen_bgra(vx, vy, vw, vh)
                .unwrap_or_else(|| vec![0u8; (vw as usize) * (vh as usize) * 4]);
            let snap_windows = enumerate_snap_windows(vx, vy, vw, vh);
            let monitor_rects: Vec<RECT> = crate::platform::system_status::enumerate_all_monitors()
                .into_iter()
                .map(|m| clamp_to_virtual(m.rect, vx, vy, vw, vh))
                .collect();

            let hinst = GetModuleHandleW(None)?;
            RegisterClassW(&WNDCLASSW {
                style: CS_DBLCLKS,
                lpfnWndProc: Some(screenshot_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: SCREENSHOT_CLASS,
                hCursor: LoadCursorW(None, IDC_CROSS)?,
                ..Default::default()
            });

            let owned_hwnd = crate::core::win32_util::OwnedHwnd::new(CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                SCREENSHOT_CLASS,
                w!("DeskPad 截图"),
                WS_POPUP,
                vx,
                vy,
                vw,
                vh,
                None,
                None,
                hinst,
                None,
            )?);
            let hwnd = owned_hwnd.raw();

            let mut renderer = LiquidGlassRenderer::new_with_shared(
                shared_gpu,
                hwnd,
                vw as u32,
                vh as u32,
                96.0,
                false,
            )?;
            // Zero-copy upload directly from `capture_bgra` (avoids ~66 MB clone on dual-4K!)
            let _ = renderer.set_icon_bgra("ss:bg", vw as u32, vh as u32, &capture_bgra);

            let mut cur = POINT::default();
            let _ = GetCursorPos(&mut cur);
            let local_cur = POINT {
                x: (cur.x - vx).clamp(0, vw - 1),
                y: (cur.y - vy).clamp(0, vh - 1),
            };
            let init_sel =
                find_best_snap_rect(&snap_windows, &monitor_rects, local_cur, vw, vh);

            let inner = std::rc::Rc::new(std::cell::RefCell::new(ScreenshotOverlayInner {
                hwnd,
                owner_hwnd,
                shared_gpu: shared_gpu.clone(),
                renderer,
                vx,
                vy,
                vw,
                vh,
                capture_bgra,
                snap_windows,
                monitor_rects,
                phase: CapturePhase::HoverSnap,
                cursor_px: local_cur,
                drag_start: local_cur,
                sel: init_sel,
                active_handle: None,
                handle_start_sel: init_sel,
                handle_start_pt: local_cur,
                tool: ToolKind::Select,
                color_idx: 0,
                stroke_idx: 1,
                annotations: Vec::new(),
                in_progress: None,
                editing_text: None,
                hovered_btn: None,
                toolbar_items: Vec::new(),
                pending_pin: None,
                pending_long_capture: None,
                finished: false,
            }));

            let hwnd = owned_hwnd.disarm();
            crate::core::win32_util::bind_wnd_rc(hwnd, &inner);
            if let Ok(mut ov) = inner.try_borrow_mut() {
                ov.render_frame();
            }

            let _ = SetWindowPos(hwnd, HWND_TOPMOST, vx, vy, vw, vh, SWP_SHOWWINDOW);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let fg = GetForegroundWindow();
            let fg_tid = if !fg.is_invalid() && !IsHungAppWindow(fg).as_bool() {
                GetWindowThreadProcessId(fg, None)
            } else {
                0
            };
            let cur_tid = GetCurrentThreadId();
            let attached = fg_tid != 0
                && fg_tid != cur_tid
                && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            let _ = SetFocus(hwnd);
            if attached {
                let _ = AttachThreadInput(cur_tid, fg_tid, false);
            }
            Ok(Box::new(Self { hwnd, inner }))
        }
    }

    fn take_pending_pin(&mut self) -> Option<PendingPinRequest> {
        self.inner
            .try_borrow_mut()
            .ok()
            .and_then(|mut ov| ov.pending_pin.take())
    }

    fn take_pending_long_capture(&mut self) -> Option<(RECT, Vec<u8>)> {
        self.inner
            .try_borrow_mut()
            .ok()
            .and_then(|mut ov| ov.pending_long_capture.take())
    }
}

impl Drop for ScreenshotOverlay {
    fn drop(&mut self) {
        unsafe {
            crate::core::win32_util::unbind_wnd_rc::<ScreenshotOverlayInner>(self.hwnd);
            if !self.hwnd.is_invalid() {
                let _ = DestroyWindow(self.hwnd);
                self.hwnd = HWND::default();
            }
        }
    }
}

impl ScreenshotOverlayInner {
    fn monitor_bounds_at(&self, pt: POINT) -> RECT {
        for &mr in &self.monitor_rects {
            if pt.x >= mr.left && pt.x < mr.right && pt.y >= mr.top && pt.y < mr.bottom {
                return mr;
            }
        }
        // Fallback to nearest monitor rectangle (or full virtual screen)
        self.monitor_rects
            .iter()
            .copied()
            .min_by_key(|mr| {
                let dx = if pt.x < mr.left {
                    mr.left - pt.x
                } else if pt.x >= mr.right {
                    pt.x - mr.right + 1
                } else {
                    0
                };
                let dy = if pt.y < mr.top {
                    mr.top - pt.y
                } else if pt.y >= mr.bottom {
                    pt.y - mr.bottom + 1
                } else {
                    0
                };
                (dx as i64) * (dx as i64) + (dy as i64) * (dy as i64)
            })
            .unwrap_or(RECT {
                left: 0,
                top: 0,
                right: self.vw,
                bottom: self.vh,
            })
    }

    fn current_color(&self) -> D2D1_COLOR_F {
        let (r, g, b) = PRESET_COLORS[self.color_idx.min(PRESET_COLORS.len() - 1)];
        rgba(r, g, b, 1.0)
    }

    fn current_stroke(&self) -> f32 {
        STROKE_WIDTHS[self.stroke_idx.min(STROKE_WIDTHS.len() - 1)]
    }

    fn ui_scale_at(&self, local_x: i32, local_y: i32) -> f32 {
        let screen_pt = POINT {
            x: self.vx + local_x,
            y: self.vy + local_y,
        };
        unsafe {
            let hmon = MonitorFromPoint(screen_pt, MONITOR_DEFAULTTONEAREST);
            let mut dx = 96u32;
            let mut dy = 96u32;
            let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
            (dx.max(96) as f32 / 96.0).clamp(1.0, 2.5)
        }
    }

    fn finish_and_notify(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        unsafe {
            let _ = ShowWindow(
                self.hwnd,
                windows::Win32::UI::WindowsAndMessaging::SW_HIDE,
            );
            let _ = PostMessageW(self.owner_hwnd, WM_SCREENSHOT_FINISHED, WPARAM(0), LPARAM(0));
        }
    }

    fn commit_active_text(&mut self) {
        if let Some((x, y, text, ime)) = self.editing_text.take() {
            let full = format!("{}{}", text, ime);
            if !full.trim().is_empty() {
                let s = self.ui_scale_at(x as i32, y as i32);
                let font_px = (14.0 + self.stroke_idx as f32 * 5.0) * s;
                self.annotations.push(Annotation::Text {
                    x,
                    y,
                    text: full,
                    color: self.current_color(),
                    font_px,
                });
            }
        }
    }

    fn sample_pixel_rgb(&self, x: i32, y: i32) -> (u8, u8, u8) {
        let cx = x.clamp(0, self.vw - 1) as usize;
        let cy = y.clamp(0, self.vh - 1) as usize;
        let off = (cy * self.vw as usize + cx) * 4;
        if off + 3 < self.capture_bgra.len() {
            (
                self.capture_bgra[off + 2],
                self.capture_bgra[off + 1],
                self.capture_bgra[off],
            )
        } else {
            (0, 0, 0)
        }
    }

    fn copy_color_at_cursor(&mut self, rgb_format: bool) {
        let (r, g, b) = self.sample_pixel_rgb(self.cursor_px.x, self.cursor_px.y);
        let txt = if rgb_format {
            format!("rgb({}, {}, {})", r, g, b)
        } else {
            format!("#{:02X}{:02X}{:02X}", r, g, b)
        };
        let _ = image_codec::write_text_to_clipboard(&txt);
        self.finish_and_notify();
    }

    fn bake_selection(&mut self) -> Option<(u32, u32, Vec<u8>)> {
        self.commit_active_text();
        let r = normalize_rect(self.sel, self.vw, self.vh);
        let w = (r.right - r.left).max(0) as u32;
        let h = (r.bottom - r.top).max(0) as u32;
        if w < 2 || h < 2 {
            return None;
        }
        bake_crop_with_annotations(
            &self.shared_gpu,
            &self.capture_bgra,
            self.vw as u32,
            self.vh as u32,
            r,
            &self.annotations,
        )
    }

    fn action_copy(&mut self) {
        if let Some((w, h, bgra)) = self.bake_selection() {
            let _ = image_codec::write_bgra_image_to_clipboard(w, h, &bgra);
        }
        self.finish_and_notify();
    }

    fn action_save(&mut self) {
        if let Some((w, h, bgra)) = self.bake_selection() {
            let ts = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let name = format!("DeskPad_截图_{}.png", ts);
            image_codec::save_bgra_png_dialog_async(w, h, bgra, name);
        }
        self.finish_and_notify();
    }

    fn action_pin(&mut self) {
        let r = normalize_rect(self.sel, self.vw, self.vh);
        if let Some((w, h, bgra)) = self.bake_selection() {
            self.pending_pin = Some(PendingPinRequest {
                width: w,
                height: h,
                bgra,
                screen_x: self.vx + r.left,
                screen_y: self.vy + r.top,
            });
        }
        self.finish_and_notify();
    }

    fn action_long_screenshot(&mut self) {
        let r = normalize_rect(self.sel, self.vw, self.vh);
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        if w < 24 || h < 48 {
            return;
        }
        if let Some((_, _, bgra)) = self.bake_selection() {
            let screen_rect = RECT {
                left: self.vx + r.left,
                top: self.vy + r.top,
                right: self.vx + r.right,
                bottom: self.vy + r.bottom,
            };
            self.pending_long_capture = Some((screen_rect, bgra));
            self.finish_and_notify();
        }
    }

    fn hit_resize_handle(&self, pt: POINT) -> Option<ResizeHandle> {
        let r = normalize_rect(self.sel, self.vw, self.vh);
        let tol = 8;
        let cx = (r.left + r.right) / 2;
        let cy = (r.top + r.bottom) / 2;
        let near = |px: i32, py: i32| (pt.x - px).abs() <= tol && (pt.y - py).abs() <= tol;
        if near(r.left, r.top) {
            return Some(ResizeHandle::TopLeft);
        }
        if near(r.right, r.top) {
            return Some(ResizeHandle::TopRight);
        }
        if near(r.left, r.bottom) {
            return Some(ResizeHandle::BottomLeft);
        }
        if near(r.right, r.bottom) {
            return Some(ResizeHandle::BottomRight);
        }
        if near(cx, r.top) {
            return Some(ResizeHandle::Top);
        }
        if near(cx, r.bottom) {
            return Some(ResizeHandle::Bottom);
        }
        if near(r.left, cy) {
            return Some(ResizeHandle::Left);
        }
        if near(r.right, cy) {
            return Some(ResizeHandle::Right);
        }
        if self.tool == ToolKind::Select
            && pt.x >= r.left
            && pt.x <= r.right
            && pt.y >= r.top
            && pt.y <= r.bottom
        {
            return Some(ResizeHandle::Move);
        }
        None
    }

    fn hit_toolbar(&self, x: f32, y: f32) -> Option<ToolbarBtn> {
        self.toolbar_items
            .iter()
            .find(|(_, r)| point_in_rect(x, y, *r))
            .map(|(b, _)| *b)
    }

    fn handle_toolbar_click(&mut self, btn: ToolbarBtn) {
        if self.finished {
            return;
        }
        match btn {
            ToolbarBtn::Tool(t) => {
                self.commit_active_text();
                self.tool = if self.tool == t && t != ToolKind::Select {
                    ToolKind::Select
                } else {
                    t
                };
                self.render_frame();
            }
            ToolbarBtn::Color(idx) => {
                self.color_idx = idx.min(PRESET_COLORS.len() - 1);
                self.render_frame();
            }
            ToolbarBtn::Stroke(idx) => {
                self.stroke_idx = idx.min(STROKE_WIDTHS.len() - 1);
                self.render_frame();
            }
            ToolbarBtn::Undo => {
                if self.editing_text.is_some() {
                    self.editing_text = None;
                } else {
                    self.annotations.pop();
                }
                self.render_frame();
            }
            ToolbarBtn::LongShot => self.action_long_screenshot(),
            ToolbarBtn::Pin => self.action_pin(),
            ToolbarBtn::Save => self.action_save(),
            ToolbarBtn::Cancel => self.finish_and_notify(),
            ToolbarBtn::Copy => self.action_copy(),
        }
    }

    fn on_lbutton_down(&mut self, pt: POINT) {
        self.cursor_px = pt;
        match self.phase {
            CapturePhase::HoverSnap => {
                self.drag_start = pt;
                self.phase = CapturePhase::DraggingNew;
                unsafe {
                    SetCapture(self.hwnd);
                }
            }
            CapturePhase::DraggingNew => {}
            CapturePhase::Editing => {
                if let Some(btn) = self.hit_toolbar(pt.x as f32, pt.y as f32) {
                    self.handle_toolbar_click(btn);
                    return;
                }
                if self.tool == ToolKind::Text {
                    self.commit_active_text();
                    let r = normalize_rect(self.sel, self.vw, self.vh);
                    if pt.x >= r.left && pt.x <= r.right && pt.y >= r.top && pt.y <= r.bottom {
                        self.editing_text =
                            Some((pt.x as f32, pt.y as f32, String::new(), String::new()));
                        self.update_ime_pos(pt.x, pt.y);
                        self.render_frame();
                    }
                    return;
                }
                if let Some(h) = self.hit_resize_handle(pt) {
                    self.active_handle = Some(h);
                    self.handle_start_sel = normalize_rect(self.sel, self.vw, self.vh);
                    self.handle_start_pt = pt;
                    unsafe {
                        SetCapture(self.hwnd);
                    }
                    return;
                }
                let r = normalize_rect(self.sel, self.vw, self.vh);
                if self.tool != ToolKind::Select
                    && pt.x >= r.left
                    && pt.x <= r.right
                    && pt.y >= r.top
                    && pt.y <= r.bottom
                {
                    let col = self.current_color();
                    let sw = self.current_stroke() * self.ui_scale_at(pt.x, pt.y);
                    self.in_progress = Some(match self.tool {
                        ToolKind::Rect => Annotation::Rect {
                            r: RECT {
                                left: pt.x,
                                top: pt.y,
                                right: pt.x,
                                bottom: pt.y,
                            },
                            color: col,
                            stroke: sw,
                        },
                        ToolKind::Ellipse => Annotation::Ellipse {
                            r: RECT {
                                left: pt.x,
                                top: pt.y,
                                right: pt.x,
                                bottom: pt.y,
                            },
                            color: col,
                            stroke: sw,
                        },
                        ToolKind::Arrow => Annotation::Arrow {
                            x0: pt.x as f32,
                            y0: pt.y as f32,
                            x1: pt.x as f32,
                            y1: pt.y as f32,
                            color: col,
                            stroke: sw,
                        },
                        ToolKind::Brush => Annotation::Brush {
                            pts: vec![(pt.x as f32, pt.y as f32)],
                            color: col,
                            stroke: sw,
                        },
                        ToolKind::Mosaic => {
                            let block = [10, 16, 24][self.stroke_idx.min(2)];
                            let radius = [14, 22, 34][self.stroke_idx.min(2)];
                            Annotation::Mosaic {
                                pts: vec![(pt.x, pt.y)],
                                radius,
                                block,
                            }
                        }
                        ToolKind::Select | ToolKind::Text => unreachable!(),
                    });
                    unsafe {
                        SetCapture(self.hwnd);
                    }
                    self.render_frame();
                }
            }
        }
    }

    fn on_mouse_move(&mut self, pt: POINT) {
        self.cursor_px = pt;
        match self.phase {
            CapturePhase::HoverSnap => {
                self.sel = find_best_snap_rect(
                    &self.snap_windows,
                    &self.monitor_rects,
                    pt,
                    self.vw,
                    self.vh,
                );
                self.render_frame();
            }
            CapturePhase::DraggingNew => {
                let dx = (pt.x - self.drag_start.x).abs();
                let dy = (pt.y - self.drag_start.y).abs();
                if dx >= 4 || dy >= 4 {
                    self.sel = normalize_rect(
                        RECT {
                            left: self.drag_start.x,
                            top: self.drag_start.y,
                            right: pt.x,
                            bottom: pt.y,
                        },
                        self.vw,
                        self.vh,
                    );
                }
                self.render_frame();
            }
            CapturePhase::Editing => {
                if let Some(h) = self.active_handle {
                    let dx = pt.x - self.handle_start_pt.x;
                    let dy = pt.y - self.handle_start_pt.y;
                    let mut r = self.handle_start_sel;
                    match h {
                        ResizeHandle::Move => {
                            let w = r.right - r.left;
                            let hh = r.bottom - r.top;
                            r.left = (r.left + dx).clamp(0, (self.vw - w).max(0));
                            r.top = (r.top + dy).clamp(0, (self.vh - hh).max(0));
                            r.right = r.left + w;
                            r.bottom = r.top + hh;
                        }
                        ResizeHandle::TopLeft => {
                            r.left += dx;
                            r.top += dy;
                        }
                        ResizeHandle::Top => r.top += dy,
                        ResizeHandle::TopRight => {
                            r.right += dx;
                            r.top += dy;
                        }
                        ResizeHandle::Right => r.right += dx,
                        ResizeHandle::BottomRight => {
                            r.right += dx;
                            r.bottom += dy;
                        }
                        ResizeHandle::Bottom => r.bottom += dy,
                        ResizeHandle::BottomLeft => {
                            r.left += dx;
                            r.bottom += dy;
                        }
                        ResizeHandle::Left => r.left += dx,
                    }
                    self.sel = normalize_rect(r, self.vw, self.vh);
                    self.render_frame();
                    return;
                }
                if let Some(ref mut ann) = self.in_progress {
                    let bounds = normalize_rect(self.sel, self.vw, self.vh);
                    let cx = pt.x.clamp(bounds.left, bounds.right);
                    let cy = pt.y.clamp(bounds.top, bounds.bottom);
                    match ann {
                        Annotation::Rect { r, .. } | Annotation::Ellipse { r, .. } => {
                            r.right = cx;
                            r.bottom = cy;
                        }
                        Annotation::Arrow { x1, y1, .. } => {
                            *x1 = cx as f32;
                            *y1 = cy as f32;
                        }
                        Annotation::Brush { pts, .. } => {
                            let push = pts
                                .last()
                                .map(|&(lx, ly)| (cx as f32 - lx).hypot(cy as f32 - ly) >= 2.5)
                                .unwrap_or(true);
                            if push {
                                pts.push((cx as f32, cy as f32));
                            }
                        }
                        Annotation::Mosaic { pts, block, .. } => {
                            let min_step = (*block / 2).max(4) as f32;
                            let push = pts
                                .last()
                                .map(|&(lx, ly)| ((cx - lx) as f32).hypot((cy - ly) as f32) >= min_step)
                                .unwrap_or(true);
                            if push {
                                pts.push((cx, cy));
                            }
                        }
                        Annotation::Text { .. } => {}
                    }
                    self.render_frame();
                    return;
                }
                let hb = self.hit_toolbar(pt.x as f32, pt.y as f32);
                if hb != self.hovered_btn {
                    self.hovered_btn = hb;
                    self.render_frame();
                }
            }
        }
    }

    fn on_lbutton_up(&mut self, pt: POINT) {
        self.cursor_px = pt;
        unsafe {
            let _ = ReleaseCapture();
        }
        match self.phase {
            CapturePhase::DraggingNew => {
                let dx = (pt.x - self.drag_start.x).abs();
                let dy = (pt.y - self.drag_start.y).abs();
                if dx >= 4 || dy >= 4 {
                    self.sel = normalize_rect(
                        RECT {
                            left: self.drag_start.x,
                            top: self.drag_start.y,
                            right: pt.x,
                            bottom: pt.y,
                        },
                        self.vw,
                        self.vh,
                    );
                }
                if (self.sel.right - self.sel.left) >= 4 && (self.sel.bottom - self.sel.top) >= 4 {
                    self.phase = CapturePhase::Editing;
                } else {
                    self.phase = CapturePhase::HoverSnap;
                }
                self.render_frame();
            }
            CapturePhase::Editing => {
                if self.active_handle.take().is_some() {
                    self.render_frame();
                    return;
                }
                if let Some(ann) = self.in_progress.take() {
                    let keep = match &ann {
                        Annotation::Rect { r, .. } | Annotation::Ellipse { r, .. } => {
                            (r.right - r.left).abs() >= 3 || (r.bottom - r.top).abs() >= 3
                        }
                        Annotation::Arrow { x0, y0, x1, y1, .. } => (*x1 - *x0).hypot(*y1 - *y0) >= 6.0,
                        Annotation::Brush { pts, .. } => pts.len() >= 2,
                        Annotation::Mosaic { pts, .. } => !pts.is_empty(),
                        Annotation::Text { text, .. } => !text.is_empty(),
                    };
                    if keep {
                        self.annotations.push(ann);
                    }
                    self.render_frame();
                }
            }
            CapturePhase::HoverSnap => {}
        }
    }

    fn on_rbutton_up(&mut self) {
        if self.editing_text.is_some() {
            self.editing_text = None;
            self.render_frame();
            return;
        }
        if self.phase == CapturePhase::Editing {
            if self.tool != ToolKind::Select {
                self.tool = ToolKind::Select;
                self.render_frame();
                return;
            }
            if !self.annotations.is_empty() {
                self.annotations.pop();
                self.render_frame();
                return;
            }
            // Right-clicking once after selecting resets cleanly back to HoverSnap (Snipaste/PixPin habit!)
            self.phase = CapturePhase::HoverSnap;
            self.sel = find_best_snap_rect(
                &self.snap_windows,
                &self.monitor_rects,
                self.cursor_px,
                self.vw,
                self.vh,
            );
            self.render_frame();
            return;
        }
        self.finish_and_notify();
    }

    fn on_keydown(&mut self, vk: u32) {
        let ctrl = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
        let shift = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };

        if self.editing_text.is_some() {
            match VIRTUAL_KEY(vk as u16) {
                VK_ESCAPE => {
                    self.editing_text = None;
                    self.render_frame();
                }
                VK_RETURN => {
                    self.commit_active_text();
                    self.render_frame();
                }
                VK_BACK => {
                    if let Some((_, _, ref mut txt, _)) = self.editing_text {
                        txt.pop();
                    }
                    self.render_frame();
                }
                _ => {}
            }
            return;
        }

        match VIRTUAL_KEY(vk as u16) {
            VK_ESCAPE => self.finish_and_notify(),
            VK_C if self.phase == CapturePhase::HoverSnap || self.phase == CapturePhase::DraggingNew => {
                self.copy_color_at_cursor(shift);
            }
            VK_C if ctrl && self.phase == CapturePhase::Editing => self.action_copy(),
            VK_RETURN if self.phase == CapturePhase::Editing => self.action_copy(),
            VK_S if ctrl && self.phase == CapturePhase::Editing => self.action_save(),
            VK_T if self.phase == CapturePhase::Editing => self.action_pin(),
            VK_L if self.phase == CapturePhase::Editing => self.action_long_screenshot(),
            VK_Z if ctrl && self.phase == CapturePhase::Editing => {
                self.annotations.pop();
                self.render_frame();
            }
            VK_UP if self.phase == CapturePhase::Editing => {
                self.nudge_selection(0, -1);
            }
            VK_DOWN if self.phase == CapturePhase::Editing => {
                self.nudge_selection(0, 1);
            }
            VK_LEFT if self.phase == CapturePhase::Editing => {
                self.nudge_selection(-1, 0);
            }
            VK_RIGHT if self.phase == CapturePhase::Editing => {
                self.nudge_selection(1, 0);
            }
            _ => {
                if self.phase == CapturePhase::Editing && !ctrl {
                    let tool = match vk {
                        0x31 => Some(ToolKind::Rect),
                        0x32 => Some(ToolKind::Ellipse),
                        0x33 => Some(ToolKind::Arrow),
                        0x34 => Some(ToolKind::Brush),
                        0x35 => Some(ToolKind::Mosaic),
                        0x36 => Some(ToolKind::Text),
                        _ => None,
                    };
                    if let Some(t) = tool {
                        self.tool = t;
                        self.render_frame();
                    }
                }
            }
        }
    }

    fn nudge_selection(&mut self, dx: i32, dy: i32) {
        let mut r = normalize_rect(self.sel, self.vw, self.vh);
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        r.left = (r.left + dx).clamp(0, (self.vw - w).max(0));
        r.top = (r.top + dy).clamp(0, (self.vh - h).max(0));
        r.right = r.left + w;
        r.bottom = r.top + h;
        self.sel = r;
        self.render_frame();
    }

    fn update_ime_pos(&self, x: i32, y: i32) {
        unsafe {
            let himc = ImmGetContext(self.hwnd);
            if !himc.is_invalid() {
                let cf = COMPOSITIONFORM {
                    dwStyle: CFS_POINT,
                    ptCurrentPos: POINT { x, y: y + 26 },
                    ..Default::default()
                };
                let _ = ImmSetCompositionWindow(himc, &cf);
                let _ = ImmReleaseContext(self.hwnd, himc);
            }
        }
    }

    fn render_frame(&mut self) {
        self.toolbar_items.clear();
        let vw = self.vw as f32;
        let vh = self.vh as f32;
        let sel = normalize_rect(self.sel, self.vw, self.vh);
        let sl = sel.left as f32;
        let st = sel.top as f32;
        let sr = sel.right as f32;
        let sb = sel.bottom as f32;
        let ui_s = self.ui_scale_at(
            if self.phase == CapturePhase::Editing { sel.left } else { self.cursor_px.x },
            if self.phase == CapturePhase::Editing { sel.bottom } else { self.cursor_px.y },
        );

        self.renderer.begin_transparent_overlay_frame();

        // 1. Frozen full-virtual-screen screenshot at 1:1 physical pixels
        if let Some(bmp) = self.renderer.get_icon("ss:bg") {
            self.renderer.draw_bitmap(bmp, rect(0.0, 0.0, vw, vh), 1.0);
        }

        // 2. Soft 46% dark scrim outside selection (4 exact non-overlapping strips!)
        let dim = rgba(0.0, 0.0, 0.0, 0.46);
        self.renderer.fill_rect(rect(0.0, 0.0, vw, st), dim);
        self.renderer.fill_rect(rect(0.0, sb, vw, vh), dim);
        self.renderer.fill_rect(rect(0.0, st, sl, sb), dim);
        self.renderer.fill_rect(rect(sr, st, vw, sb), dim);

        // 3. Render committed + in-progress annotations clipped strictly to selection rect
        if sr > sl && sb > st {
            self.renderer.push_clip(rect(sl, st, sr, sb));
            for ann in &self.annotations {
                self.draw_annotation_live(ann);
            }
            if let Some(ref ann) = self.in_progress {
                self.draw_annotation_live(ann);
            }
            if let Some((tx, ty, ref txt, ref ime)) = self.editing_text {
                let s = self.ui_scale_at(tx as i32, ty as i32);
                let font_px = (14.0 + self.stroke_idx as f32 * 5.0) * s;
                let shown = format!("{}{}|", txt, ime);
                if let Some(fmt) = self.renderer.create_text_format_px(font_px) {
                    let tw = self.renderer.measure_text_width(&shown, &fmt, (sr - tx).max(60.0)) + 14.0;
                    let th = font_px * 1.45;
                    let box_r = rect(tx - 4.0, ty - 3.0, (tx + tw).min(sr - 2.0), (ty + th).min(sb - 2.0));
                    self.renderer.fill_rr(box_r, 4.0, rgba(0.06, 0.08, 0.12, 0.55));
                    self.renderer.stroke_rr(box_r, 4.0, 1.2, self.current_color());
                    self.renderer.draw_text(
                        &shown,
                        &fmt,
                        rect(tx + 2.0, ty, box_r.right, box_r.bottom),
                        self.current_color(),
                    );
                }
            }
            self.renderer.pop_clip();
        }

        // 4. Crisp selection frame + 8 resize handles
        let accent = rgba(0.24, 0.64, 1.0, 0.98);
        let border_w = (2.0 * ui_s).round().max(2.0);
        self.renderer.stroke_rect(rect(sl, st, sr, sb), border_w, accent);

        if self.phase == CapturePhase::Editing {
            let hr = 4.2 * ui_s;
            let cx = (sl + sr) * 0.5;
            let cy = (st + sb) * 0.5;
            for (hx, hy) in [
                (sl, st),
                (cx, st),
                (sr, st),
                (sr, cy),
                (sr, sb),
                (cx, sb),
                (sl, sb),
                (sl, cy),
            ] {
                self.renderer.fill_circle(hx, hy, hr + 1.0, accent);
                self.renderer.fill_circle(hx, hy, hr - 0.8, rgba(1.0, 1.0, 1.0, 0.98));
            }
        }

        // 5. Dimensions badge (`W × H`) clamped strictly to the active monitor (never into dead zones!)
        let dim_txt = format!("{} × {}", (sel.right - sel.left).max(0), (sel.bottom - sel.top).max(0));
        let badge_w = 96.0 * ui_s;
        let badge_h = 24.0 * ui_s;
        let badge_mon = self.monitor_bounds_at(POINT {
            x: sel.left.clamp(0, self.vw - 1),
            y: sel.top.clamp(0, self.vh - 1),
        });
        let ml = badge_mon.left as f32;
        let mt = badge_mon.top as f32;
        let mr = badge_mon.right as f32;
        let bx = sl.clamp(ml + 6.0, (mr - badge_w - 6.0).max(ml + 6.0));
        let by = if st - badge_h - 8.0 >= mt + 4.0 {
            st - badge_h - 8.0
        } else {
            st + 8.0
        };
        let br = rect(bx, by, bx + badge_w, by + badge_h);
        self.renderer.fill_rr(br, 6.0 * ui_s, rgba(0.08, 0.10, 0.15, 0.86));
        self.renderer.stroke_rr(br, 6.0 * ui_s, 1.0, rgba(1.0, 1.0, 1.0, 0.18));
        if let Some(fmt) = self.renderer.create_text_format_px(12.0 * ui_s) {
            self.renderer.draw_text(
                &dim_txt,
                &fmt,
                rect(br.left + 8.0 * ui_s, br.top + 3.5 * ui_s, br.right, br.bottom),
                rgba(1.0, 1.0, 1.0, 0.96),
            );
        }

        // 6. Live 11×11 Zoomed Magnifier & Color Picker (during HoverSnap / DraggingNew!)
        if self.phase == CapturePhase::HoverSnap || self.phase == CapturePhase::DraggingNew {
            self.draw_magnifier_color_picker(ui_s);
        }

        // 7. Floating Glass Toolbar (during Editing)
        if self.phase == CapturePhase::Editing {
            self.draw_floating_toolbar(sel, ui_s);
        }

        if self.renderer.end_frame() {
            let _ = self
                .renderer
                .set_icon_bgra("ss:bg", self.vw as u32, self.vh as u32, &self.capture_bgra);
            let _ = unsafe { InvalidateRect(self.hwnd, None, false) };
        }
    }

    fn draw_annotation_live(&self, ann: &Annotation) {
        match ann {
            Annotation::Rect { r, color, stroke } => {
                let nr = normalize_rect(*r, self.vw, self.vh);
                self.renderer.stroke_rect(
                    rect(nr.left as f32, nr.top as f32, nr.right as f32, nr.bottom as f32),
                    *stroke,
                    *color,
                );
            }
            Annotation::Ellipse { r, color, stroke } => {
                let nr = normalize_rect(*r, self.vw, self.vh);
                self.renderer.stroke_ellipse(
                    rect(nr.left as f32, nr.top as f32, nr.right as f32, nr.bottom as f32),
                    *stroke,
                    *color,
                );
            }
            Annotation::Arrow {
                x0,
                y0,
                x1,
                y1,
                color,
                stroke,
            } => {
                let (shaft_end, p1, p2) = compute_arrow_head(*x0, *y0, *x1, *y1, *stroke);
                self.renderer
                    .draw_line(*x0, *y0, shaft_end.0, shaft_end.1, *stroke, *color);
                self.renderer.fill_triangle((*x1, *y1), p1, p2, *color);
            }
            Annotation::Brush { pts, color, stroke } => {
                for win in pts.windows(2) {
                    self.renderer
                        .draw_line(win[0].0, win[0].1, win[1].0, win[1].1, *stroke, *color);
                }
            }
            Annotation::Mosaic { pts, radius, block } => {
                let blk = (*block).max(4);
                let mut drawn = std::collections::HashSet::new();
                for &(px, py) in pts {
                    let gx0 = ((px - *radius).max(0)) / blk;
                    let gx1 = ((px + *radius).min(self.vw - 1)) / blk;
                    let gy0 = ((py - *radius).max(0)) / blk;
                    let gy1 = ((py + *radius).min(self.vh - 1)) / blk;
                    for gy in gy0..=gy1 {
                        for gx in gx0..=gx1 {
                            if !drawn.insert((gx, gy)) {
                                continue;
                            }
                            let x0 = gx * blk;
                            let y0 = gy * blk;
                            let x1 = (x0 + blk).min(self.vw);
                            let y1 = (y0 + blk).min(self.vh);
                            let (r, g, b) = average_block_rgb(
                                &self.capture_bgra,
                                self.vw,
                                self.vh,
                                x0,
                                y0,
                                x1,
                                y1,
                            );
                            self.renderer.fill_rect(
                                rect(x0 as f32, y0 as f32, x1 as f32, y1 as f32),
                                rgba(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0),
                            );
                        }
                    }
                }
            }
            Annotation::Text {
                x,
                y,
                text,
                color,
                font_px,
            } => {
                if let Some(fmt) = self.renderer.create_text_format_px(*font_px) {
                    self.renderer.draw_text(
                        text,
                        &fmt,
                        rect(*x, *y, self.vw as f32, self.vh as f32),
                        *color,
                    );
                }
            }
        }
    }

    fn draw_magnifier_color_picker(&self, ui_s: f32) {
        let Some(bmp) = self.renderer.get_icon("ss:bg") else {
            return;
        };
        let box_w = 152.0 * ui_s;
        let loupe_h = 112.0 * ui_s;
        let info_h = 56.0 * ui_s;
        let box_h = loupe_h + info_h;
        let offset = 20.0 * ui_s;

        let mon = self.monitor_bounds_at(self.cursor_px);
        let ml = mon.left as f32;
        let mt = mon.top as f32;
        let mr = mon.right as f32;
        let mb = mon.bottom as f32;

        let mut mx = self.cursor_px.x as f32 + offset;
        let mut my = self.cursor_px.y as f32 + offset;
        if mx + box_w + 8.0 > mr {
            mx = (self.cursor_px.x as f32 - box_w - offset).max(ml + 6.0);
        }
        if my + box_h + 8.0 > mb {
            my = (self.cursor_px.y as f32 - box_h - offset).max(mt + 6.0);
        }

        let card = rect(mx, my, mx + box_w, my + box_h);
        self.renderer
            .fill_rr(card, 10.0 * ui_s, rgba(0.08, 0.10, 0.14, 0.92));

        // 13×9 pixel nearest-neighbor zoom centered on cursor
        let half_x = 6.0;
        let half_y = 4.0;
        let sx0 = (self.cursor_px.x as f32 - half_x).clamp(0.0, (self.vw as f32 - 13.0).max(0.0));
        let sy0 = (self.cursor_px.y as f32 - half_y).clamp(0.0, (self.vh as f32 - 9.0).max(0.0));
        let loupe_r = rect(mx + 3.0, my + 3.0, mx + box_w - 3.0, my + loupe_h);
        self.renderer.draw_bitmap_src_nearest(
            bmp,
            loupe_r,
            rect(sx0, sy0, sx0 + 13.0, sy0 + 9.0),
            1.0,
        );

        // Center pixel crosshair
        let lcx = (loupe_r.left + loupe_r.right) * 0.5;
        let lcy = (loupe_r.top + loupe_r.bottom) * 0.5;
        let cross_col = rgba(0.24, 0.72, 1.0, 0.90);
        self.renderer
            .draw_line(loupe_r.left, lcy, loupe_r.right, lcy, 1.2, cross_col);
        self.renderer
            .draw_line(lcx, loupe_r.top, lcx, loupe_r.bottom, 1.2, cross_col);
        self.renderer
            .stroke_rect(rect(lcx - 5.0 * ui_s, lcy - 5.0 * ui_s, lcx + 5.0 * ui_s, lcy + 5.0 * ui_s), 1.5, rgba(1.0, 1.0, 1.0, 0.96));

        let (r, g, b) = self.sample_pixel_rgb(self.cursor_px.x, self.cursor_px.y);
        let swatch = rect(
            mx + 8.0 * ui_s,
            my + loupe_h + 8.0 * ui_s,
            mx + 26.0 * ui_s,
            my + loupe_h + 26.0 * ui_s,
        );
        self.renderer.fill_rr(
            swatch,
            4.0 * ui_s,
            rgba(r as f32 / 255.0, g as f32 / 255.0, b as f32 / 255.0, 1.0),
        );
        self.renderer
            .stroke_rr(swatch, 4.0 * ui_s, 1.0, rgba(1.0, 1.0, 1.0, 0.55));

        if let Some(fmt) = self.renderer.create_text_format_px(11.5 * ui_s) {
            let line1 = format!("#{:02X}{:02X}{:02X}  ({}, {})", r, g, b, self.cursor_px.x, self.cursor_px.y);
            let line2 = format!("RGB({},{},{}) · C 复制", r, g, b);
            self.renderer.draw_text(
                &line1,
                &fmt,
                rect(mx + 32.0 * ui_s, my + loupe_h + 8.0 * ui_s, mx + box_w - 6.0, my + loupe_h + 28.0 * ui_s),
                rgba(1.0, 1.0, 1.0, 0.96),
            );
            self.renderer.draw_text(
                &line2,
                &fmt,
                rect(mx + 8.0 * ui_s, my + loupe_h + 32.0 * ui_s, mx + box_w - 6.0, my + box_h - 4.0),
                rgba(0.76, 0.84, 0.96, 0.84),
            );
        }
        self.renderer
            .stroke_rr(card, 10.0 * ui_s, 1.2, rgba(1.0, 1.0, 1.0, 0.24));
    }

    fn draw_floating_toolbar(&mut self, sel: RECT, ui_s: f32) {
        let btn_w = 36.0 * ui_s;
        let btn_h = 32.0 * ui_s;
        let gap = 3.0 * ui_s;
        let pad = 6.0 * ui_s;
        let primary_btns: &[(ToolbarBtn, &str, bool)] = &[
            (ToolbarBtn::Tool(ToolKind::Rect), "□", false),
            (ToolbarBtn::Tool(ToolKind::Ellipse), "○", false),
            (ToolbarBtn::Tool(ToolKind::Arrow), "↗", false),
            (ToolbarBtn::Tool(ToolKind::Brush), "✎", false),
            (ToolbarBtn::Tool(ToolKind::Mosaic), "▦", false),
            (ToolbarBtn::Tool(ToolKind::Text), "T", false),
            (ToolbarBtn::Undo, "↶", false),
            (ToolbarBtn::LongShot, "长图", false),
            (ToolbarBtn::Pin, "贴图", false),
            (ToolbarBtn::Save, "保存", false),
            (ToolbarBtn::Cancel, "✕", false),
            (ToolbarBtn::Copy, "完成", true),
        ];

        let total_w: f32 = pad * 2.0
            + primary_btns
                .iter()
                .map(|(_, lbl, is_ok)| {
                    if *is_ok || lbl.chars().count() >= 2 {
                        44.0 * ui_s
                    } else {
                        btn_w
                    }
                })
                .sum::<f32>()
            + (primary_btns.len().saturating_sub(1) as f32) * gap;
        let bar_h = btn_h + pad * 2.0;

        let show_style = self.tool != ToolKind::Select;
        let style_h = if show_style { 34.0 * ui_s } else { 0.0 };
        let style_gap = if show_style { 6.0 * ui_s } else { 0.0 };
        let combined_h = bar_h + style_gap + style_h;

        let tb_mon = self.monitor_bounds_at(POINT {
            x: (sel.right - 1).clamp(0, self.vw - 1),
            y: (sel.bottom - 1).clamp(0, self.vh - 1),
        });
        let ml = tb_mon.left as f32;
        let mt = tb_mon.top as f32;
        let mr = tb_mon.right as f32;
        let mb = tb_mon.bottom as f32;

        let bx = (sel.right as f32 - total_w)
            .clamp(ml + 8.0, (mr - total_w - 8.0).max(ml + 8.0));
        let by = if sel.bottom as f32 + combined_h + 12.0 <= mb {
            sel.bottom as f32 + 10.0
        } else if sel.top as f32 - combined_h - 12.0 >= mt + 4.0 {
            sel.top as f32 - combined_h - 10.0
        } else {
            (sel.bottom as f32 - combined_h - 10.0).clamp(mt + 8.0, (mb - combined_h - 8.0).max(mt + 8.0))
        };

        let bar_r = rect(bx, by, bx + total_w, by + bar_h);
        self.renderer
            .fill_rr(bar_r, 10.0 * ui_s, rgba(0.10, 0.12, 0.17, 0.92));
        self.renderer
            .stroke_rr(bar_r, 10.0 * ui_s, 1.0, rgba(1.0, 1.0, 1.0, 0.22));

        let fmt = self.renderer.create_text_format_px(12.5 * ui_s);
        let mut x = bx + pad;
        for &(btn, label, is_ok) in primary_btns {
            let w = if is_ok || label.chars().count() >= 2 {
                44.0 * ui_s
            } else {
                btn_w
            };
            let r = rect(x, by + pad, x + w, by + pad + btn_h);
            x += w + gap;
            self.toolbar_items.push((btn, r));

            let active = matches!(btn, ToolbarBtn::Tool(t) if t == self.tool);
            let hov = self.hovered_btn == Some(btn);
            let bg = if is_ok {
                rgba(0.16, 0.64, 0.96, if hov { 0.98 } else { 0.88 })
            } else if active {
                rgba(0.24, 0.64, 1.0, 0.34)
            } else if hov {
                rgba(1.0, 1.0, 1.0, 0.16)
            } else {
                rgba(1.0, 1.0, 1.0, 0.0)
            };
            if bg.a > 0.01 {
                self.renderer.fill_rr(r, 7.0 * ui_s, bg);
            }
            if active {
                self.renderer
                    .stroke_rr(r, 7.0 * ui_s, 1.0, rgba(0.45, 0.78, 1.0, 0.78));
            }
            let txt_col = if btn == ToolbarBtn::Cancel && hov {
                rgba(1.0, 0.45, 0.45, 0.98)
            } else {
                rgba(1.0, 1.0, 1.0, 0.96)
            };
            if let Some(ref f) = fmt {
                let tw = self.renderer.measure_text_width(label, f, w);
                let tx = r.left + ((w - tw) * 0.5).max(2.0);
                let ty = r.top + ((btn_h - 16.0 * ui_s) * 0.5).max(1.0);
                self.renderer
                    .draw_text(label, f, rect(tx, ty, r.right, r.bottom), txt_col);
            }
        }

        // Secondary style pill (3 stroke sizes + 6 preset colors) when any drawing tool is active
        if show_style {
            let sy = by + bar_h + style_gap;
            let sw_w = 248.0 * ui_s;
            let sx = bx.clamp(ml + 8.0, (mr - sw_w - 8.0).max(ml + 8.0));
            let sr = rect(sx, sy, sx + sw_w, sy + style_h);
            self.renderer
                .fill_rr(sr, 9.0 * ui_s, rgba(0.10, 0.12, 0.17, 0.92));
            self.renderer
                .stroke_rr(sr, 9.0 * ui_s, 1.0, rgba(1.0, 1.0, 1.0, 0.20));

            let cy = (sr.top + sr.bottom) * 0.5;
            let mut cx = sr.left + 16.0 * ui_s;
            for (i, rad) in [3.0f32, 4.8, 6.8].iter().enumerate() {
                let r = rect(cx - 11.0 * ui_s, sr.top + 4.0, cx + 11.0 * ui_s, sr.bottom - 4.0);
                self.toolbar_items.push((ToolbarBtn::Stroke(i), r));
                let active = self.stroke_idx == i;
                if active {
                    self.renderer
                        .fill_rr(r, 6.0 * ui_s, rgba(0.24, 0.64, 1.0, 0.32));
                }
                self.renderer.fill_circle(
                    cx,
                    cy,
                    rad * ui_s,
                    rgba(1.0, 1.0, 1.0, if active { 0.98 } else { 0.65 }),
                );
                cx += 24.0 * ui_s;
            }
            self.renderer.draw_line(
                cx - 4.0 * ui_s,
                sr.top + 8.0 * ui_s,
                cx - 4.0 * ui_s,
                sr.bottom - 8.0 * ui_s,
                1.0,
                rgba(1.0, 1.0, 1.0, 0.20),
            );
            cx += 10.0 * ui_s;
            for (i, &(cr, cg, cb)) in PRESET_COLORS.iter().enumerate() {
                let r = rect(cx - 11.0 * ui_s, sr.top + 4.0, cx + 11.0 * ui_s, sr.bottom - 4.0);
                self.toolbar_items.push((ToolbarBtn::Color(i), r));
                let active = self.color_idx == i;
                if active {
                    self.renderer
                        .fill_circle(cx, cy, 9.0 * ui_s, rgba(1.0, 1.0, 1.0, 0.96));
                }
                self.renderer
                    .fill_circle(cx, cy, 7.0 * ui_s, rgba(cr, cg, cb, 1.0));
                cx += 25.0 * ui_s;
            }
        }
    }
}

unsafe extern "system" fn screenshot_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    const WM_CAPTURECHANGED_U32: u32 = 0x0215;
    match msg {
        WM_PAINT
        | WM_MOUSEMOVE
        | WM_LBUTTONDOWN
        | WM_LBUTTONUP
        | WM_LBUTTONDBLCLK
        | WM_RBUTTONUP
        | WM_KEYDOWN
        | WM_CHAR
        | WM_IME_STARTCOMPOSITION
        | WM_IME_COMPOSITION
        | WM_IME_ENDCOMPOSITION
        | WM_SETCURSOR
        | WM_CAPTURECHANGED_U32
        | WM_CLOSE
        | WM_DESTROY => {}
        _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
    }
    if msg == WM_CLOSE || msg == WM_DESTROY {
        return LRESULT(0);
    }

    if let Some(rc) = crate::core::win32_util::clone_wnd_rc::<ScreenshotOverlayInner>(hwnd) {
        let Ok(mut ov) = rc.try_borrow_mut() else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        match msg {
            WM_PAINT => {
                let _ = ValidateRect(hwnd, None);
                ov.render_frame();
                return LRESULT(0);
            }
            WM_CAPTURECHANGED_U32 => {
                ov.active_handle = None;
                ov.in_progress = None;
                if ov.phase == CapturePhase::DraggingNew {
                    ov.phase = CapturePhase::HoverSnap;
                }
                ov.render_frame();
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                let pt = POINT {
                    x: (lparam.0 & 0xFFFF) as i16 as i32,
                    y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                ov.on_mouse_move(pt);
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                let pt = POINT {
                    x: (lparam.0 & 0xFFFF) as i16 as i32,
                    y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                ov.on_lbutton_down(pt);
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                let pt = POINT {
                    x: (lparam.0 & 0xFFFF) as i16 as i32,
                    y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
                };
                ov.on_lbutton_up(pt);
                return LRESULT(0);
            }
            WM_LBUTTONDBLCLK => {
                if !ov.finished && ov.phase == CapturePhase::Editing && ov.tool == ToolKind::Select {
                    let pt = POINT {
                        x: (lparam.0 & 0xFFFF) as i16 as i32,
                        y: ((lparam.0 >> 16) & 0xFFFF) as i16 as i32,
                    };
                    let r = normalize_rect(ov.sel, ov.vw, ov.vh);
                    if pt.x >= r.left && pt.x <= r.right && pt.y >= r.top && pt.y <= r.bottom {
                        ov.action_copy();
                    }
                }
                return LRESULT(0);
            }
            WM_RBUTTONUP => {
                ov.on_rbutton_up();
                return LRESULT(0);
            }
            WM_KEYDOWN => {
                ov.on_keydown(wparam.0 as u32);
                return LRESULT(0);
            }
            WM_CHAR => {
                if let Some((_, _, ref mut txt, _)) = ov.editing_text {
                    if let Some(ch) = char::from_u32(wparam.0 as u32) {
                        if !ch.is_control() {
                            txt.push(ch);
                            ov.render_frame();
                        }
                    }
                }
                return LRESULT(0);
            }
            WM_IME_STARTCOMPOSITION => {
                if let Some((tx, ty, _, _)) = ov.editing_text {
                    ov.update_ime_pos(tx as i32, ty as i32);
                }
            }
            WM_IME_COMPOSITION => {
                if ov.editing_text.is_some() {
                    let himc = ImmGetContext(hwnd);
                    if !himc.is_invalid() {
                        if (lparam.0 as u32 & GCS_COMPSTR.0) != 0 {
                            let bytes = ImmGetCompositionStringW(himc, GCS_COMPSTR, None, 0);
                            if bytes >= 0 {
                                let u16_len = (bytes as usize) / 2;
                                let byte_cap = (u16_len * 2) as u32;
                                let mut buf = vec![0u16; u16_len];
                                let actual_u16 = if byte_cap > 0 {
                                    let got = ImmGetCompositionStringW(
                                        himc,
                                        GCS_COMPSTR,
                                        Some(buf.as_mut_ptr() as *mut _),
                                        byte_cap,
                                    );
                                    if got > 0 {
                                        ((got as usize) / 2).min(u16_len)
                                    } else {
                                        0
                                    }
                                } else {
                                    0
                                };
                                if let Some((_, _, _, ref mut ime)) = ov.editing_text {
                                    *ime = String::from_utf16_lossy(&buf[..actual_u16]);
                                }
                                ov.render_frame();
                            }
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
                                    if let Some((_, _, ref mut txt, ref mut ime)) = ov.editing_text {
                                        ime.clear();
                                        if !res.is_empty() {
                                            txt.push_str(&res);
                                        }
                                    }
                                    ov.render_frame();
                                }
                            }
                        }
                        let _ = ImmReleaseContext(hwnd, himc);
                    }
                    return LRESULT(0);
                }
            }
            WM_IME_ENDCOMPOSITION => {
                if let Some((_, _, _, ref mut ime)) = ov.editing_text {
                    ime.clear();
                    ov.render_frame();
                }
                return LRESULT(0);
            }
            WM_SETCURSOR => {
                let cid = if ov.hovered_btn.is_some() {
                    IDC_HAND
                } else if ov.phase == CapturePhase::Editing {
                    if ov.tool == ToolKind::Text {
                        IDC_IBEAM
                    } else if let Some(h) = ov.hit_resize_handle(ov.cursor_px) {
                        match h {
                            ResizeHandle::Move => IDC_SIZEALL,
                            ResizeHandle::TopLeft | ResizeHandle::BottomRight => IDC_SIZENWSE,
                            ResizeHandle::TopRight | ResizeHandle::BottomLeft => IDC_SIZENESW,
                            ResizeHandle::Top | ResizeHandle::Bottom => IDC_SIZENS,
                            ResizeHandle::Left | ResizeHandle::Right => IDC_SIZEWE,
                        }
                    } else if ov.tool == ToolKind::Select {
                        IDC_ARROW
                    } else {
                        IDC_CROSS
                    }
                } else {
                    IDC_CROSS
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

/// Floating topmost Screen Pin (`贴图`) window: drag, wheel zoom (20%..400%), `Alt+Wheel` opacity,
/// double-click close, right-click copy/save/reset/close!
/// Backed by `Rc<RefCell<PinnedWindowInner>>` so modal `TrackPopupMenu` can NEVER cause UAF or UB!
struct PinnedWindow {
    id: usize,
    hwnd: HWND,
    _inner: std::rc::Rc<std::cell::RefCell<PinnedWindowInner>>,
}

struct PinnedWindowInner {
    id: usize,
    hwnd: HWND,
    owner_hwnd: HWND,
    src_w: u32,
    src_h: u32,
    bgra: Vec<u8>,
    zoom: f32,
    min_zoom: f32,
    max_zoom: f32,
    opacity: u8,
    dragging: bool,
    drag_offset: POINT,
}

impl PinnedWindow {
    fn create(
        owner_hwnd: HWND,
        id: usize,
        src_w: u32,
        src_h: u32,
        bgra: Vec<u8>,
        screen_x: i32,
        screen_y: i32,
    ) -> windows::core::Result<Box<Self>> {
        unsafe {
            let hinst = GetModuleHandleW(None)?;
            RegisterClassW(&WNDCLASSW {
                style: CS_DBLCLKS,
                lpfnWndProc: Some(pin_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: PIN_CLASS,
                hCursor: LoadCursorW(None, IDC_SIZEALL)?,
                ..Default::default()
            });

            // Resolve monitor containing the TARGET pin coordinates (NOT live mouse cursor!)
            let target_center = POINT {
                x: screen_x.saturating_add((src_w as i32) / 2),
                y: screen_y.saturating_add((src_h as i32) / 2),
            };
            const MAX_PIN_DIM_PX: f32 = 8192.0;
            let mon = monitor_rect_at_point(target_center);
            let max_w = ((mon.right - mon.left) * 85 / 100).max(320) as f32;
            let max_h = ((mon.bottom - mon.top) * 85 / 100).max(320) as f32;
            let fit_zoom = (max_w / src_w.max(1) as f32).min(max_h / src_h.max(1) as f32);
            let min_zoom = fit_zoom.min(0.10).max(0.02);
            let max_zoom = (MAX_PIN_DIM_PX / src_w.max(1) as f32)
                .min(MAX_PIN_DIM_PX / src_h.max(1) as f32)
                .clamp(min_zoom, 4.0);
            let init_zoom = if (src_w as f32) > max_w || (src_h as f32) > max_h {
                fit_zoom.clamp(min_zoom, 1.0)
            } else {
                1.0f32.min(max_zoom)
            };
            let init_w = ((src_w as f32 * init_zoom).round() as i32).clamp(24, MAX_PIN_DIM_PX as i32);
            let init_h = ((src_h as f32 * init_zoom).round() as i32).clamp(24, MAX_PIN_DIM_PX as i32);
            // Only inset by 8px when downscaled to fit; keep 1:1 edge-aligned captures pixel-exact!
            let pad = if init_zoom < 0.999 { 8 } else { 0 };
            let clamped_x = screen_x.clamp(mon.left + pad, (mon.right - init_w - pad).max(mon.left + pad));
            let clamped_y = screen_y.clamp(mon.top + pad, (mon.bottom - init_h - pad).max(mon.top + pad));

            let owned_hwnd = crate::core::win32_util::OwnedHwnd::new(CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
                PIN_CLASS,
                w!("DeskPad 贴图"),
                WS_POPUP,
                clamped_x,
                clamped_y,
                init_w,
                init_h,
                None,
                None,
                hinst,
                None,
            )?);
            let hwnd = owned_hwnd.raw();

            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
            let corner = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const _ as *const _,
                std::mem::size_of_val(&corner) as u32,
            );
            let border: u32 = 0x00FF_AA38; // crisp subtle sapphire rim (0x00BBGGRR)
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_BORDER_COLOR,
                &border as *const u32 as *const _,
                std::mem::size_of::<u32>() as u32,
            );

            let inner = std::rc::Rc::new(std::cell::RefCell::new(PinnedWindowInner {
                id,
                hwnd,
                owner_hwnd,
                src_w,
                src_h,
                bgra,
                zoom: init_zoom,
                min_zoom,
                max_zoom,
                opacity: 255,
                dragging: false,
                drag_offset: POINT::default(),
            }));

            let hwnd = owned_hwnd.disarm();
            crate::core::win32_util::bind_wnd_rc(hwnd, &inner);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = InvalidateRect(hwnd, None, false);
            Ok(Box::new(Self {
                id,
                hwnd,
                _inner: inner,
            }))
        }
    }
}

impl Drop for PinnedWindow {
    fn drop(&mut self) {
        unsafe {
            crate::core::win32_util::unbind_wnd_rc::<PinnedWindowInner>(self.hwnd);
            if !self.hwnd.is_invalid() {
                let _ = DestroyWindow(self.hwnd);
                self.hwnd = HWND::default();
            }
        }
    }
}

impl PinnedWindowInner {
    fn compute_zoom_rect(&mut self, next_zoom: f32) -> Option<(i32, i32, i32, i32)> {
        self.zoom = next_zoom.clamp(self.min_zoom, self.max_zoom);
        unsafe {
            let mut rc = RECT::default();
            if GetWindowRect(self.hwnd, &mut rc).is_ok() {
                let cx = (rc.left + rc.right) / 2;
                let cy = (rc.top + rc.bottom) / 2;
                let nw = ((self.src_w as f32 * self.zoom).round() as i32).clamp(28, 8192);
                let nh = ((self.src_h as f32 * self.zoom).round() as i32).clamp(28, 8192);
                return Some((cx - nw / 2, cy - nh / 2, nw, nh));
            }
        }
        None
    }

    fn paint(&self) {
        unsafe {
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(self.hwnd, &mut ps);
            let mut client = RECT::default();
            let _ = GetClientRect(self.hwnd, &mut client);
            let cw = (client.right - client.left).max(1);
            let ch = (client.bottom - client.top).max(1);
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: self.src_w as i32,
                    biHeight: -(self.src_h as i32), // top-down BGRA
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let _ = SetStretchBltMode(hdc, HALFTONE);
            let _ = SetBrushOrgEx(hdc, 0, 0, None);
            let _ = StretchDIBits(
                hdc,
                0,
                0,
                cw,
                ch,
                0,
                0,
                self.src_w as i32,
                self.src_h as i32,
                Some(self.bgra.as_ptr() as *const c_void),
                &bmi,
                DIB_RGB_COLORS,
                SRCCOPY,
            );
            let _ = EndPaint(self.hwnd, &ps);
        }
    }

    fn show_context_menu_cmd(hwnd: HWND) -> i32 {
        unsafe {
            let Ok(hmenu) = CreatePopupMenu() else {
                return 0;
            };
            let _ = AppendMenuW(hmenu, MF_STRING, 1, w!("复制图片"));
            let _ = AppendMenuW(hmenu, MF_STRING, 2, w!("保存为 PNG..."));
            let _ = AppendMenuW(hmenu, MF_STRING, 3, w!("重置大小 (100%)"));
            let _ = AppendMenuW(hmenu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(hmenu, MF_STRING, 4, w!("关闭此贴图"));
            let _ = AppendMenuW(hmenu, MF_STRING, 5, w!("关闭全部贴图"));
            let mut pt = POINT::default();
            let _ = GetCursorPos(&mut pt);
            let _ = SetForegroundWindow(hwnd);
            let cmd = TrackPopupMenu(
                hmenu,
                TPM_LEFTALIGN | TPM_TOPALIGN | TPM_RETURNCMD,
                pt.x,
                pt.y,
                0,
                hwnd,
                None,
            );
            let _ = DestroyMenu(hmenu);
            cmd.0
        }
    }
}

unsafe extern "system" fn pin_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    const WM_CAPTURECHANGED_U32: u32 = 0x0215;
    match msg {
        WM_PAINT
        | WM_LBUTTONDOWN
        | WM_MOUSEMOVE
        | WM_LBUTTONUP
        | WM_CAPTURECHANGED_U32
        | WM_LBUTTONDBLCLK
        | WM_RBUTTONUP
        | WM_MOUSEWHEEL
        | WM_KEYDOWN
        | WM_CLOSE
        | WM_DESTROY => {}
        _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
    }
    if msg == WM_CLOSE || msg == WM_DESTROY {
        return LRESULT(0);
    }

    if let Some(rc) = crate::core::win32_util::clone_wnd_rc::<PinnedWindowInner>(hwnd) {
        match msg {
            WM_PAINT => {
                if let Ok(pin) = rc.try_borrow() {
                    pin.paint();
                }
                return LRESULT(0);
            }
            WM_CAPTURECHANGED_U32 => {
                if let Ok(mut pin) = rc.try_borrow_mut() {
                    pin.dragging = false;
                }
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                let mut cur = POINT::default();
                let mut wrc = RECT::default();
                if GetCursorPos(&mut cur).is_ok() && GetWindowRect(hwnd, &mut wrc).is_ok() {
                    if let Ok(mut pin) = rc.try_borrow_mut() {
                        pin.dragging = true;
                        pin.drag_offset = POINT {
                            x: cur.x - wrc.left,
                            y: cur.y - wrc.top,
                        };
                    }
                    SetCapture(hwnd);
                }
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                let target_pos = rc.try_borrow().ok().and_then(|pin| {
                    if !pin.dragging {
                        return None;
                    }
                    let mut cur = POINT::default();
                    let mut wrc = RECT::default();
                    if GetCursorPos(&mut cur).is_ok() && GetWindowRect(hwnd, &mut wrc).is_ok() {
                        Some((
                            cur.x - pin.drag_offset.x,
                            cur.y - pin.drag_offset.y,
                            wrc.right - wrc.left,
                            wrc.bottom - wrc.top,
                        ))
                    } else {
                        None
                    }
                });
                // Borrow is released BEFORE synchronous SetWindowPos!
                if let Some((nx, ny, nw, nh)) = target_pos {
                    let _ = SetWindowPos(hwnd, HWND_TOPMOST, nx, ny, nw, nh, SWP_NOACTIVATE);
                }
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                let was_dragging = rc
                    .try_borrow_mut()
                    .map(|mut pin| std::mem::replace(&mut pin.dragging, false))
                    .unwrap_or(false);
                // Borrow is released BEFORE synchronous ReleaseCapture -> WM_CAPTURECHANGED!
                if was_dragging {
                    let _ = ReleaseCapture();
                }
                return LRESULT(0);
            }
            WM_LBUTTONDBLCLK => {
                if let Ok(pin) = rc.try_borrow() {
                    let _ = PostMessageW(pin.owner_hwnd, WM_PIN_CLOSED, WPARAM(pin.id), LPARAM(0));
                }
                return LRESULT(0);
            }
            WM_RBUTTONUP => {
                // CRITICAL: Zero RefCell borrow held across modal `TrackPopupMenu` nested loop,
                // while `rc` on our stack guarantees zero UAF even if the pin closes mid-menu!
                let cmd = PinnedWindowInner::show_context_menu_cmd(hwnd);
                // Verify the window wasn't closed/unbound while the modal menu was open
                if GetWindowLongPtrW(hwnd, GWLP_USERDATA) == 0 {
                    return LRESULT(0);
                }
                let zoom_rect = if let Ok(mut pin) = rc.try_borrow_mut() {
                    match cmd {
                        1 => {
                            let _ = image_codec::write_bgra_image_to_clipboard(
                                pin.src_w,
                                pin.src_h,
                                &pin.bgra,
                            );
                            None
                        }
                        2 => {
                            let ts = SystemTime::now()
                                .duration_since(UNIX_EPOCH)
                                .map(|d| d.as_secs())
                                .unwrap_or(0);
                            image_codec::save_bgra_png_dialog_async(
                                pin.src_w,
                                pin.src_h,
                                pin.bgra.clone(),
                                format!("DeskPad_贴图_{}.png", ts),
                            );
                            None
                        }
                        3 => {
                            pin.opacity = 255;
                            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 255, LWA_ALPHA);
                            pin.compute_zoom_rect(1.0)
                        }
                        4 => {
                            let _ = PostMessageW(
                                pin.owner_hwnd,
                                WM_PIN_CLOSED,
                                WPARAM(pin.id),
                                LPARAM(0),
                            );
                            None
                        }
                        5 => {
                            let _ = PostMessageW(
                                pin.owner_hwnd,
                                WM_PIN_CLOSE_ALL,
                                WPARAM(0),
                                LPARAM(0),
                            );
                            None
                        }
                        _ => None,
                    }
                } else {
                    None
                };
                if let Some((nx, ny, nw, nh)) = zoom_rect {
                    let _ = SetWindowPos(hwnd, HWND_TOPMOST, nx, ny, nw, nh, SWP_NOACTIVATE);
                    let _ = InvalidateRect(hwnd, None, false);
                }
                return LRESULT(0);
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
                let alt = (GetKeyState(VK_MENU.0 as i32) as u16 & 0x8000) != 0;
                let zoom_rect = if let Ok(mut pin) = rc.try_borrow_mut() {
                    if alt {
                        let step = if delta > 0 { 18i32 } else { -18i32 };
                        pin.opacity = (pin.opacity as i32 + step).clamp(64, 255) as u8;
                        let _ = SetLayeredWindowAttributes(
                            hwnd,
                            COLORREF(0),
                            pin.opacity,
                            LWA_ALPHA,
                        );
                        None
                    } else {
                        let factor = if delta > 0 { 1.12 } else { 1.0 / 1.12 };
                        let next_z = pin.zoom * factor;
                        pin.compute_zoom_rect(next_z)
                    }
                } else {
                    None
                };
                if let Some((nx, ny, nw, nh)) = zoom_rect {
                    let _ = SetWindowPos(hwnd, HWND_TOPMOST, nx, ny, nw, nh, SWP_NOACTIVATE);
                    let _ = InvalidateRect(hwnd, None, false);
                }
                return LRESULT(0);
            }
            WM_KEYDOWN => {
                if VIRTUAL_KEY(wparam.0 as u16) == VK_ESCAPE {
                    if let Ok(pin) = rc.try_borrow() {
                        let _ =
                            PostMessageW(pin.owner_hwnd, WM_PIN_CLOSED, WPARAM(pin.id), LPARAM(0));
                    }
                }
                return LRESULT(0);
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

/// Captures the entire virtual multi-monitor desktop into top-down opaque 32-bit BGRA.
fn capture_virtual_screen_bgra(vx: i32, vy: i32, vw: i32, vh: i32) -> Option<Vec<u8>> {
    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return None;
        }
        let mem_dc = CreateCompatibleDC(screen_dc);
        if mem_dc.is_invalid() {
            ReleaseDC(None, screen_dc);
            return None;
        }
        let hbmp = CreateCompatibleBitmap(screen_dc, vw, vh);
        if hbmp.is_invalid() {
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            return None;
        }
        let old = SelectObject(mem_dc, hbmp);
        let ok = BitBlt(
            mem_dc,
            0,
            0,
            vw,
            vh,
            screen_dc,
            vx,
            vy,
            SRCCOPY | CAPTUREBLT,
        )
        .is_ok();
        SelectObject(mem_dc, old);

        let mut out = if ok {
            let mut buf = vec![0u8; (vw as usize) * (vh as usize) * 4];
            let mut bi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: vw,
                    biHeight: -vh, // top-down
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            if GetDIBits(
                mem_dc,
                hbmp,
                0,
                vh as u32,
                Some(buf.as_mut_ptr() as *mut c_void),
                &mut bi,
                DIB_RGB_COLORS,
            ) > 0
            {
                for px in buf.chunks_exact_mut(4) {
                    px[3] = 255;
                }
                Some(buf)
            } else {
                None
            }
        } else {
            None
        };
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(mem_dc);
        ReleaseDC(None, screen_dc);
        out.take()
    }
}

/// Enumerates visible top-level windows in **exact front-to-back Z-order** (plus each window's
/// own visible child panels clipped strictly inside its parent frame) so smart snap ALWAYS locks
/// onto the topmost visible window under the cursor and NEVER snaps through to occluded background windows!
fn enumerate_snap_windows(vx: i32, vy: i32, vw: i32, vh: i32) -> Vec<SnapWindow> {
    struct ChildCtx {
        vx: i32,
        vy: i32,
        vw: i32,
        vh: i32,
        parent: RECT,
        children: Vec<RECT>,
    }

    unsafe extern "system" fn child_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut ChildCtx);
        if ctx.children.len() >= 48 || !IsWindowVisible(hwnd).as_bool() {
            return BOOL(1);
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        if (ex & WS_EX_TRANSPARENT.0) != 0 {
            return BOOL(1);
        }
        let mut rc = RECT::default();
        if GetWindowRect(hwnd, &mut rc).is_ok() {
            let local = intersect_rect(clamp_to_virtual(rc, ctx.vx, ctx.vy, ctx.vw, ctx.vh), ctx.parent);
            let w = local.right - local.left;
            let h = local.bottom - local.top;
            let pw = (ctx.parent.right - ctx.parent.left).max(1);
            let ph = (ctx.parent.bottom - ctx.parent.top).max(1);
            // Keep meaningful child sub-panels (skip tiny controls & full-frame duplicate wrappers)
            if w >= 48 && h >= 32 && !(w >= pw - 4 && h >= ph - 4) {
                ctx.children.push(local);
            }
        }
        BOOL(1)
    }

    struct TopCtx {
        own_pid: u32,
        vx: i32,
        vy: i32,
        vw: i32,
        vh: i32,
        windows: Vec<SnapWindow>,
    }

    unsafe extern "system" fn top_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut TopCtx);
        if ctx.windows.len() >= 80
            || !IsWindowVisible(hwnd).as_bool()
            || IsIconic(hwnd).as_bool()
        {
            return BOOL(1);
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if pid == ctx.own_pid {
            return BOOL(1);
        }
        let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        // Skip click-through / ghost transparent overlays (e.g. invisible HUDs, Input sinks, FPS overlays)
        if (ex & WS_EX_TRANSPARENT.0) != 0 {
            return BOOL(1);
        }
        if (ex & WS_EX_LAYERED.0) != 0 {
            let mut alpha = 255u8;
            let mut flags = Default::default();
            if GetLayeredWindowAttributes(hwnd, None, Some(&mut alpha), Some(&mut flags)).is_ok()
                && (flags.0 & LWA_ALPHA.0) != 0
                && alpha < 8
            {
                return BOOL(1);
            }
        }
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            &mut cloaked as *mut u32 as *mut c_void,
            std::mem::size_of::<u32>() as u32,
        );
        if cloaked != 0 {
            return BOOL(1);
        }
        let mut cls_buf = [0u16; 64];
        let clen = GetClassNameW(hwnd, &mut cls_buf) as usize;
        let cls = String::from_utf16_lossy(&cls_buf[..clen]);
        if matches!(
            cls.as_str(),
            "Progman"
                | "WorkerW"
                | "Shell_TrayWnd"
                | "Shell_SecondaryTrayWnd"
                | "Windows.UI.Core.CoreWindow"
                | "EdgeUiInputTopWndClass"
                | "Shell_InputSwitchTopLevelWindow"
        ) {
            return BOOL(1);
        }
        let mut rc = RECT::default();
        if DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut rc as *mut RECT as *mut c_void,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_err()
            && GetWindowRect(hwnd, &mut rc).is_err()
        {
            return BOOL(1);
        }
        let local = clamp_to_virtual(rc, ctx.vx, ctx.vy, ctx.vw, ctx.vh);
        let w = local.right - local.left;
        let h = local.bottom - local.top;
        if w >= 60 && h >= 40 {
            let mut cctx = ChildCtx {
                vx: ctx.vx,
                vy: ctx.vy,
                vw: ctx.vw,
                vh: ctx.vh,
                parent: local,
                children: Vec::new(),
            };
            let _ = EnumChildWindows(
                hwnd,
                Some(child_proc),
                LPARAM(&mut cctx as *mut ChildCtx as isize),
            );
            ctx.windows.push(SnapWindow {
                bounds: local,
                children: cctx.children,
            });
        }
        BOOL(1)
    }

    let mut ctx = TopCtx {
        own_pid: unsafe { GetCurrentProcessId() },
        vx,
        vy,
        vw,
        vh,
        windows: Vec::with_capacity(32),
    };
    unsafe {
        let _ = EnumWindows(Some(top_proc), LPARAM(&mut ctx as *mut TopCtx as isize));
    }
    ctx.windows
}

fn intersect_rect(a: RECT, b: RECT) -> RECT {
    let l = a.left.max(b.left);
    let t = a.top.max(b.top);
    let r = a.right.min(b.right).max(l);
    let bot = a.bottom.min(b.bottom).max(t);
    RECT {
        left: l,
        top: t,
        right: r,
        bottom: bot,
    }
}

fn clamp_to_virtual(rc: RECT, vx: i32, vy: i32, vw: i32, vh: i32) -> RECT {
    RECT {
        left: (rc.left - vx).clamp(0, vw),
        top: (rc.top - vy).clamp(0, vh),
        right: (rc.right - vx).clamp(0, vw),
        bottom: (rc.bottom - vy).clamp(0, vh),
    }
}

/// Z-order occlusion-accurate smart window snap:
/// 1. Walks top-level windows strictly from **frontmost to backmost** (`windows[0..]`).
/// 2. Stops at the **VERY FIRST** top-level window containing `pt` (which visibly occludes all
///    windows behind it!), and optionally snaps to the tightest visible child panel inside THAT
///    frontmost window ONLY — never snapping through to occluded background windows!
/// 3. Over empty desktop, snaps cleanly to the individual monitor containing `pt`.
fn find_best_snap_rect(
    windows: &[SnapWindow],
    monitor_rects: &[RECT],
    pt: POINT,
    vw: i32,
    vh: i32,
) -> RECT {
    for win in windows {
        let r = win.bounds;
        if pt.x >= r.left && pt.x <= r.right && pt.y >= r.top && pt.y <= r.bottom {
            let mut best_child: Option<(i64, RECT)> = None;
            for &cr in &win.children {
                if pt.x >= cr.left && pt.x <= cr.right && pt.y >= cr.top && pt.y <= cr.bottom {
                    let area = (cr.right - cr.left) as i64 * (cr.bottom - cr.top) as i64;
                    if area > 0 && best_child.map(|(ba, _)| area < ba).unwrap_or(true) {
                        best_child = Some((area, cr));
                    }
                }
            }
            return best_child.map(|(_, cr)| cr).unwrap_or(r);
        }
    }
    for &mr in monitor_rects {
        if pt.x >= mr.left && pt.x <= mr.right && pt.y >= mr.top && pt.y <= mr.bottom {
            return mr;
        }
    }
    RECT {
        left: 0,
        top: 0,
        right: vw,
        bottom: vh,
    }
}

fn normalize_rect(r: RECT, vw: i32, vh: i32) -> RECT {
    let l = r.left.min(r.right).clamp(0, vw);
    let t = r.top.min(r.bottom).clamp(0, vh);
    let ri = r.left.max(r.right).clamp(0, vw);
    let b = r.top.max(r.bottom).clamp(0, vh);
    RECT {
        left: l,
        top: t,
        right: ri,
        bottom: b,
    }
}

fn average_block_rgb(
    bgra: &[u8],
    vw: i32,
    vh: i32,
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
) -> (u8, u8, u8) {
    let mut sb = 0u64;
    let mut sg = 0u64;
    let mut sr = 0u64;
    let mut n = 0u64;
    let cx0 = x0.clamp(0, vw);
    let cx1 = x1.clamp(0, vw);
    let cy0 = y0.clamp(0, vh);
    let cy1 = y1.clamp(0, vh);
    for y in cy0..cy1 {
        let row = (y as usize) * (vw as usize) * 4;
        for x in cx0..cx1 {
            let off = row + (x as usize) * 4;
            if off + 2 < bgra.len() {
                sb += bgra[off] as u64;
                sg += bgra[off + 1] as u64;
                sr += bgra[off + 2] as u64;
                n += 1;
            }
        }
    }
    if n == 0 {
        (0, 0, 0)
    } else {
        ((sr / n) as u8, (sg / n) as u8, (sb / n) as u8)
    }
}

fn compute_arrow_head(
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    stroke: f32,
) -> ((f32, f32), (f32, f32), (f32, f32)) {
    let dx = x1 - x0;
    let dy = y1 - y0;
    let len = dx.hypot(dy).max(1.0);
    let ux = dx / len;
    let uy = dy / len;
    let head_len = (stroke * 4.2).clamp(12.0, 28.0).min(len * 0.65);
    let head_w = head_len * 0.56;
    let bx = x1 - ux * head_len;
    let by = y1 - uy * head_len;
    let shaft_end = (x1 - ux * (head_len * 0.72), y1 - uy * (head_len * 0.72));
    let px = -uy * head_w;
    let py = ux * head_w;
    (shaft_end, (bx + px, by + py), (bx - px, by - py))
}

/// Pixel-accurately bakes the cropped screen photo + real pixelate mosaic + anti-aliased Direct2D
/// shapes & DirectWrite text into a clean opaque 32-bit BGRA buffer!
fn bake_crop_with_annotations(
    shared_gpu: &SharedGpuContext,
    capture_bgra: &[u8],
    vw: u32,
    vh: u32,
    crop: RECT,
    annotations: &[Annotation],
) -> Option<(u32, u32, Vec<u8>)> {
    let cw = (crop.right - crop.left).max(0) as u32;
    let ch = (crop.bottom - crop.top).max(0) as u32;
    if cw == 0 || ch == 0 {
        return None;
    }

    // 1. Copy clean crop pixels
    let mut pixels = vec![0u8; (cw as usize) * (ch as usize) * 4];
    for y in 0..ch as usize {
        let src_y = crop.top as usize + y;
        let src_off = (src_y * vw as usize + crop.left as usize) * 4;
        let dst_off = y * cw as usize * 4;
        let row_bytes = cw as usize * 4;
        if src_off + row_bytes <= capture_bgra.len() {
            pixels[dst_off..dst_off + row_bytes]
                .copy_from_slice(&capture_bgra[src_off..src_off + row_bytes]);
        }
    }

    // 2. Bake real pixelation mosaic directly into `pixels`
    for ann in annotations {
        if let Annotation::Mosaic { pts, radius, block } = ann {
            let blk = (*block).max(4);
            let mut done = std::collections::HashSet::new();
            for &(px, py) in pts {
                let gx0 = ((px - *radius).max(crop.left)) / blk;
                let gx1 = ((px + *radius).min(crop.right - 1)) / blk;
                let gy0 = ((py - *radius).max(crop.top)) / blk;
                let gy1 = ((py + *radius).min(crop.bottom - 1)) / blk;
                for gy in gy0..=gy1 {
                    for gx in gx0..=gx1 {
                        if !done.insert((gx, gy)) {
                            continue;
                        }
                        let x0 = gx * blk;
                        let y0 = gy * blk;
                        let x1 = (x0 + blk).min(vw as i32);
                        let y1 = (y0 + blk).min(vh as i32);
                        let (r, g, b) = average_block_rgb(
                            capture_bgra,
                            vw as i32,
                            vh as i32,
                            x0,
                            y0,
                            x1,
                            y1,
                        );
                        let lx0 = (x0 - crop.left).clamp(0, cw as i32);
                        let lx1 = (x1 - crop.left).clamp(0, cw as i32);
                        let ly0 = (y0 - crop.top).clamp(0, ch as i32);
                        let ly1 = (y1 - crop.top).clamp(0, ch as i32);
                        for ly in ly0..ly1 {
                            let row = (ly as usize) * (cw as usize) * 4;
                            for lx in lx0..lx1 {
                                let off = row + (lx as usize) * 4;
                                pixels[off] = b;
                                pixels[off + 1] = g;
                                pixels[off + 2] = r;
                                pixels[off + 3] = 255;
                            }
                        }
                    }
                }
            }
        }
    }

    let has_vector = annotations
        .iter()
        .any(|a| !matches!(a, Annotation::Mosaic { .. }));
    if !has_vector {
        return Some((cw, ch, pixels));
    }

    // 3. Render anti-aliased D2D shapes & DirectWrite text straight onto a 32-bit DIB DC
    unsafe {
        let hdc = CreateCompatibleDC(None);
        if hdc.is_invalid() {
            return Some((cw, ch, pixels));
        }
        let bmi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: cw as i32,
                biHeight: -(ch as i32), // top-down
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let Ok(hbmp) = CreateDIBSection(hdc, &bmi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(hdc);
            return Some((cw, ch, pixels));
        };
        let old = SelectObject(hdc, hbmp);
        if !bits.is_null() {
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits as *mut u8, pixels.len());
        }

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
        if let Ok(dc_rt) = shared_gpu.d2d_factory.CreateDCRenderTarget(&dc_props) {
            let bind_rc = RECT {
                left: 0,
                top: 0,
                right: cw as i32,
                bottom: ch as i32,
            };
            if dc_rt.BindDC(hdc, &bind_rc).is_ok() {
                dc_rt.BeginDraw();
                let ox = crop.left as f32;
                let oy = crop.top as f32;
                for ann in annotations {
                    draw_annotation_on_dc(
                        &dc_rt,
                        &shared_gpu.d2d_factory,
                        &shared_gpu.dwrite,
                        ann,
                        ox,
                        oy,
                        cw as f32,
                        ch as f32,
                    );
                }
                let _ = dc_rt.EndDraw(None, None);
            }
            drop(dc_rt);
        }
        // Per Win32 `CreateDIBSection` spec: flush pending GDI/D2D commands before CPU reads `bits`!
        let _ = windows::Win32::Graphics::Gdi::GdiFlush();

        if !bits.is_null() {
            std::ptr::copy_nonoverlapping(bits as *const u8, pixels.as_mut_ptr(), pixels.len());
            for px in pixels.chunks_exact_mut(4) {
                px[3] = 255;
            }
        }
        SelectObject(hdc, old);
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(hdc);
    }

    Some((cw, ch, pixels))
}

#[allow(clippy::too_many_arguments)]
unsafe fn draw_annotation_on_dc(
    rt: &ID2D1DCRenderTarget,
    d2d_factory: &windows::Win32::Graphics::Direct2D::ID2D1Factory1,
    dwrite: &IDWriteFactory,
    ann: &Annotation,
    ox: f32,
    oy: f32,
    cw: f32,
    ch: f32,
) {
    match ann {
        Annotation::Rect { r, color, stroke } => {
            if let Ok(br) = rt.CreateSolidColorBrush(color, None) {
                let l = r.left.min(r.right) as f32 - ox;
                let t = r.top.min(r.bottom) as f32 - oy;
                let ri = r.left.max(r.right) as f32 - ox;
                let b = r.top.max(r.bottom) as f32 - oy;
                rt.DrawRectangle(&rect(l, t, ri, b), &br, *stroke, None);
            }
        }
        Annotation::Ellipse { r, color, stroke } => {
            if let Ok(br) = rt.CreateSolidColorBrush(color, None) {
                let l = r.left.min(r.right) as f32 - ox;
                let t = r.top.min(r.bottom) as f32 - oy;
                let ri = r.left.max(r.right) as f32 - ox;
                let b = r.top.max(r.bottom) as f32 - oy;
                rt.DrawEllipse(
                    &D2D1_ELLIPSE {
                        point: D2D_POINT_2F {
                            x: (l + ri) * 0.5,
                            y: (t + b) * 0.5,
                        },
                        radiusX: (ri - l) * 0.5,
                        radiusY: (b - t) * 0.5,
                    },
                    &br,
                    *stroke,
                    None,
                );
            }
        }
        Annotation::Arrow {
            x0,
            y0,
            x1,
            y1,
            color,
            stroke,
        } => {
            if let Ok(br) = rt.CreateSolidColorBrush(color, None) {
                let (ax0, ay0, ax1, ay1) = (*x0 - ox, *y0 - oy, *x1 - ox, *y1 - oy);
                let (shaft_end, p1, p2) = compute_arrow_head(ax0, ay0, ax1, ay1, *stroke);
                rt.DrawLine(
                    D2D_POINT_2F { x: ax0, y: ay0 },
                    D2D_POINT_2F {
                        x: shaft_end.0,
                        y: shaft_end.1,
                    },
                    &br,
                    *stroke,
                    None,
                );
                if let Ok(geo) = d2d_factory.CreatePathGeometry() {
                    if let Ok(sink) = geo.Open() {
                        sink.BeginFigure(D2D_POINT_2F { x: ax1, y: ay1 }, D2D1_FIGURE_BEGIN_FILLED);
                        sink.AddLine(D2D_POINT_2F { x: p1.0, y: p1.1 });
                        sink.AddLine(D2D_POINT_2F { x: p2.0, y: p2.1 });
                        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
                        if sink.Close().is_ok() {
                            rt.FillGeometry(&geo, &br, None);
                        }
                    }
                }
            }
        }
        Annotation::Brush { pts, color, stroke } => {
            if let Ok(br) = rt.CreateSolidColorBrush(color, None) {
                for w in pts.windows(2) {
                    rt.DrawLine(
                        D2D_POINT_2F {
                            x: w[0].0 - ox,
                            y: w[0].1 - oy,
                        },
                        D2D_POINT_2F {
                            x: w[1].0 - ox,
                            y: w[1].1 - oy,
                        },
                        &br,
                        *stroke,
                        None,
                    );
                }
            }
        }
        Annotation::Text {
            x,
            y,
            text,
            color,
            font_px,
        } => {
            if let (Ok(br), Ok(fmt)) = (
                rt.CreateSolidColorBrush(color, None),
                dwrite.CreateTextFormat(
                    w!("Segoe UI Variable Display"),
                    None,
                    DWRITE_FONT_WEIGHT_SEMI_BOLD,
                    DWRITE_FONT_STYLE_NORMAL,
                    DWRITE_FONT_STRETCH_NORMAL,
                    font_px.clamp(10.0, 72.0),
                    w!("zh-CN"),
                ),
            ) {
                let _ = fmt.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_LEADING);
                let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_NEAR);
                let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
                let wide: Vec<u16> = text.encode_utf16().collect();
                rt.DrawText(
                    &wide,
                    &fmt,
                    &rect(*x - ox, *y - oy, cw, ch),
                    &br,
                    D2D1_DRAW_TEXT_OPTIONS_CLIP
                        | windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_ENABLE_COLOR_FONT,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
        }
        Annotation::Mosaic { .. } => {}
    }
}

fn monitor_rect_at_point(pt: POINT) -> RECT {
    unsafe {
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            mi.rcMonitor
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }
        }
    }
}

fn cursor_monitor_rect() -> RECT {
    let mut pt = POINT::default();
    let _ = unsafe { GetCursorPos(&mut pt) };
    monitor_rect_at_point(pt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snap_rect_picks_frontmost_zorder_window_never_occluded_background() {
        let mon = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let front_large = SnapWindow {
            bounds: RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            children: vec![RECT {
                left: 50,
                top: 50,
                right: 450,
                bottom: 350,
            }],
        };
        let occluded_small_behind = SnapWindow {
            bounds: RECT {
                left: 600,
                top: 200,
                right: 900,
                bottom: 500,
            },
            children: Vec::new(),
        };
        let wins = vec![front_large.clone(), occluded_small_behind.clone()];

        // Over the front window where a smaller background window sits BEHIND it ->
        // MUST snap to front_large, NEVER peek through to occluded_small_behind!
        assert_eq!(
            find_best_snap_rect(&wins, &[mon], POINT { x: 750, y: 350 }, 1920, 1080),
            front_large.bounds
        );
        // Over a child panel inside the frontmost window -> snaps cleanly to that child panel!
        assert_eq!(
            find_best_snap_rect(&wins, &[mon], POINT { x: 200, y: 200 }, 1920, 1080),
            front_large.children[0]
        );
        // Over empty desktop (no windows) -> snaps cleanly to the individual monitor!
        assert_eq!(
            find_best_snap_rect(&[], &[mon], POINT { x: 900, y: 900 }, 3840, 1080),
            mon
        );

        // Verify average_block_rgb computes exact channel mean
        let mut bgra = vec![0u8; 4 * 4 * 4];
        for px in bgra.chunks_exact_mut(4) {
            px[0] = 60;  // B
            px[1] = 120; // G
            px[2] = 240; // R
            px[3] = 255;
        }
        assert_eq!(average_block_rgb(&bgra, 4, 4, 0, 0, 4, 4), (240, 120, 60));

        // Arrow head geometry stays well-formed
        let (shaft, p1, p2) = compute_arrow_head(10.0, 10.0, 110.0, 10.0, 4.0);
        assert!(shaft.0 > 10.0 && shaft.0 < 110.0);
        assert!((p1.1 - 10.0).abs() > 4.0 && (p2.1 - 10.0).abs() > 4.0);
    }
}
