use std::time::{Duration, Instant};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VIRTUAL_KEY, VK_DOWN, VK_ESCAPE, VK_LBUTTON, VK_RBUTTON, VK_RETURN, VK_UP,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetWindowRect, HWND_TOPMOST,
    IDC_ARROW, IDC_HAND, KillTimer, LoadCursorW, MA_NOACTIVATE, PostMessageW, RegisterClassW,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, SetCursor, SetTimer, SetWindowPos, ShowWindow,
    WA_INACTIVE, WM_ACTIVATE, WM_APP, WM_CLOSE, WM_DESTROY, WM_DWMCOMPOSITIONCHANGED, WM_KEYDOWN,
    WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_PAINT, WM_RBUTTONUP,
    WM_SETCURSOR, WM_TIMER, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::core::anim::{self, VsyncSubscription, WM_VSYNC_TICK};
use crate::graphics::liquid_glass::{LiquidGlassRenderer, SharedGpuContext};
use crate::graphics::renderer::{point_in_rect, rect, rgba};
use crate::core::theme::PanelPalette;

const MENU_CLASS: PCWSTR = w!("DeskPad_Acrylic_ContextMenu_v4");
const MENU_OUTSIDE_TIMER: usize = 402;

/// Posted to `owner_hwnd` (`dock_hwnd`) when a menu item is clicked (`wparam = cmd_id`).
pub const WM_CONTEXT_MENU_CMD: u32 = WM_APP + 47;
/// Posted to `owner_hwnd` when the menu closes without invoking a command (or after invoking).
pub const WM_CONTEXT_MENU_CLOSED: u32 = WM_APP + 48;

const PAD_X: f32 = 6.0;
const PAD_Y: f32 = 6.0;
const ITEM_H: f32 = 30.0;
const SEP_H: f32 = 9.0;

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
pub enum MenuItem {
    Action {
        id: u32,
        label: String,
        checked: Option<bool>,
        danger: bool,
        trailing: Option<String>,
    },
    Separator,
}

impl MenuItem {
    pub fn action(id: u32, label: impl Into<String>) -> Self {
        Self::Action {
            id,
            label: label.into(),
            checked: None,
            danger: false,
            trailing: None,
        }
    }

    pub fn action_with_trailing(
        id: u32,
        label: impl Into<String>,
        trailing: impl Into<String>,
    ) -> Self {
        Self::Action {
            id,
            label: label.into(),
            checked: None,
            danger: false,
            trailing: Some(trailing.into()),
        }
    }

    pub fn toggle(id: u32, label: impl Into<String>, checked: bool) -> Self {
        Self::Action {
            id,
            label: label.into(),
            checked: Some(checked),
            danger: false,
            trailing: None,
        }
    }

    pub fn danger(id: u32, label: impl Into<String>) -> Self {
        Self::Action {
            id,
            label: label.into(),
            checked: None,
            danger: true,
            trailing: None,
        }
    }
}

/// Non-modal genuine Windows 11 DWM real-time Acrylic context menu replacing Win32 GDI `TrackPopupMenuEx`.
pub struct AcrylicContextMenu {
    pub hwnd: HWND,
    inner: std::rc::Rc<std::cell::RefCell<AcrylicContextMenuInner>>,
}

struct AcrylicContextMenuInner {
    hwnd: HWND,
    owner_hwnd: HWND,
    renderer: LiquidGlassRenderer,

    dpi: f32,
    is_light: bool,
    open: bool,
    from_top: bool,
    anim_t: f32,
    last_frame: Instant,
    opened_at: Instant,
    vsync: Option<VsyncSubscription>,

    panel_w_dip: f32,
    panel_h_dip: f32,
    items: Vec<MenuItem>,
    item_rects: Vec<Option<D2D_RECT_F>>,
    hovered: Option<usize>,
    pressed: Option<usize>,
    prev_mouse_down: bool,
}

impl AcrylicContextMenu {
    pub fn create(
        shared_gpu: &SharedGpuContext,
        owner_hwnd: HWND,
        dpi: f32,
    ) -> windows::core::Result<Box<Self>> {
        unsafe {
            let hinstance = GetModuleHandleW(None)?;
            let wc = WNDCLASSW {
                lpfnWndProc: Some(menu_wnd_proc),
                hInstance: hinstance.into(),
                lpszClassName: MENU_CLASS,
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);

            let owned_hwnd = crate::core::win32_util::OwnedHwnd::new(CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
                MENU_CLASS,
                w!("DeskPad Acrylic Menu"),
                WS_POPUP,
                -4000,
                -4000,
                260,
                220,
                None,
                None,
                hinstance,
                None,
            )?);
            let hwnd = owned_hwnd.raw();

            let margins = MARGINS {
                cxLeftWidth: -1,
                cxRightWidth: -1,
                cyTopHeight: -1,
                cyBottomHeight: -1,
            };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
            apply_dwm_menu_glass(hwnd, PanelPalette::dark());

            let renderer =
                LiquidGlassRenderer::new_with_shared(shared_gpu, hwnd, 260, 220, dpi, false)?;
            let inner = std::rc::Rc::new(std::cell::RefCell::new(AcrylicContextMenuInner {
                hwnd,
                owner_hwnd,
                renderer,
                dpi,
                is_light: false,
                open: false,
                from_top: false,
                anim_t: 0.0,
                last_frame: Instant::now(),
                opened_at: Instant::now(),
                vsync: None,
                panel_w_dip: 232.0,
                panel_h_dip: 160.0,
                items: Vec::new(),
                item_rects: Vec::new(),
                hovered: None,
                pressed: None,
                prev_mouse_down: false,
            }));
            let hwnd = owned_hwnd.disarm();
            crate::core::win32_util::bind_wnd_rc(hwnd, &inner);
            Ok(Box::new(Self { hwnd, inner }))
        }
    }

    pub fn is_open(&self) -> bool {
        self.inner.try_borrow().map(|m| m.open).unwrap_or(false)
    }

    pub fn update_dpi(&mut self, dpi: f32) {
        if let Ok(mut m) = self.inner.try_borrow_mut() {
            m.update_dpi(dpi);
        }
    }

    pub fn set_light_theme(&mut self, is_light: bool) {
        if let Ok(mut m) = self.inner.try_borrow_mut() {
            m.set_light_theme(is_light);
        }
    }

    pub fn show(
        &mut self,
        items: Vec<MenuItem>,
        anchor_px: POINT,
        mon_rect: RECT,
        dpi: f32,
        from_top: bool,
        is_light: bool,
    ) {
        if let Ok(mut m) = self.inner.try_borrow_mut() {
            m.show(items, anchor_px, mon_rect, dpi, from_top, is_light);
        }
    }

    pub fn close(&mut self) {
        if let Ok(mut m) = self.inner.try_borrow_mut() {
            m.close();
        }
    }
}

impl Drop for AcrylicContextMenu {
    fn drop(&mut self) {
        unsafe {
            crate::core::win32_util::unbind_wnd_rc::<AcrylicContextMenuInner>(self.hwnd);
        }
        if let Ok(mut m) = self.inner.try_borrow_mut() {
            m.vsync = None;
        }
        unsafe {
            if !self.hwnd.is_invalid() {
                let _ = KillTimer(self.hwnd, MENU_OUTSIDE_TIMER);
                let _ = DestroyWindow(self.hwnd);
                self.hwnd = HWND::default();
            }
        }
    }
}

impl AcrylicContextMenuInner {
    fn update_dpi(&mut self, dpi: f32) {
        if (self.dpi - dpi).abs() < 0.5 {
            return;
        }
        self.close();
        self.dpi = dpi;
        let scale = dpi / 96.0;
        let w = (self.panel_w_dip.max(220.0) * scale).round() as u32;
        let h = (self.panel_h_dip.max(160.0) * scale).round() as u32;
        let _ = self.renderer.resize(w, h, dpi);
    }

    pub fn set_light_theme(&mut self, is_light: bool) {
        if self.is_light != is_light {
            self.is_light = is_light;
            apply_dwm_menu_glass(self.hwnd, PanelPalette::for_light(is_light));
            if self.open {
                self.render_frame();
            }
        }
    }

    pub fn show(
        &mut self,
        items: Vec<MenuItem>,
        anchor_px: POINT,
        mon_rect: RECT,
        dpi: f32,
        from_top: bool,
        is_light: bool,
    ) {
        if items.is_empty() {
            return;
        }
        self.dpi = dpi;
        self.is_light = is_light;
        self.from_top = from_top;
        self.items = items;
        self.hovered = None;
        self.pressed = None;
        apply_dwm_menu_glass(self.hwnd, PanelPalette::for_light(is_light));

        // Measure dynamic width cleanly based on longest Chinese/ASCII label
        let has_any_check = self
            .items
            .iter()
            .any(|it| matches!(it, MenuItem::Action { checked: Some(_), .. }));
        let mut max_w = 208.0f32;
        for it in &self.items {
            if let MenuItem::Action {
                label, trailing, ..
            } = it
            {
                let mut est = 32.0 + if has_any_check { 20.0 } else { 0.0 };
                for ch in label.chars() {
                    est += if ch.is_ascii() { 7.4 } else { 13.4 };
                }
                if let Some(t) = trailing {
                    est += 20.0 + measure_trailing_dip(t);
                }
                if est > max_w {
                    max_w = est;
                }
            }
        }
        self.panel_w_dip = max_w.clamp(210.0, 380.0);

        let mut y = PAD_Y;
        self.item_rects.clear();
        for it in &self.items {
            match it {
                MenuItem::Action { .. } => {
                    self.item_rects.push(Some(rect(
                        PAD_X,
                        y,
                        self.panel_w_dip - PAD_X,
                        y + ITEM_H,
                    )));
                    y += ITEM_H;
                }
                MenuItem::Separator => {
                    self.item_rects.push(None);
                    y += SEP_H;
                }
            }
        }
        self.panel_h_dip = y + PAD_Y;

        let scale = dpi / 96.0;
        let w_px = (self.panel_w_dip * scale).ceil() as i32;
        let h_px = (self.panel_h_dip * scale).ceil() as i32;
        let margin_px = (8.0 * scale).round() as i32;

        let mut left = anchor_px.x;
        let mut top = if from_top {
            anchor_px.y + (4.0 * scale).round() as i32
        } else {
            anchor_px.y - h_px - (6.0 * scale).round() as i32
        };

        if left + w_px > mon_rect.right - margin_px {
            left = mon_rect.right - margin_px - w_px;
        }
        if left < mon_rect.left + margin_px {
            left = mon_rect.left + margin_px;
        }
        if top + h_px > mon_rect.bottom - margin_px {
            top = mon_rect.bottom - margin_px - h_px;
        }
        if top < mon_rect.top + margin_px {
            top = mon_rect.top + margin_px;
        }

        let _ = self.renderer.resize(w_px.max(1) as u32, h_px.max(1) as u32, dpi);

        self.open = true;
        self.anim_t = 0.0;
        self.last_frame = Instant::now();
        self.opened_at = Instant::now();
        self.prev_mouse_down = unsafe {
            (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0
                || (GetAsyncKeyState(VK_RBUTTON.0 as i32) as u16 & 0x8000) != 0
        };
        if self.vsync.is_none() {
            self.vsync = Some(VsyncSubscription::start(self.hwnd));
        }

        self.render_frame();
        unsafe {
            let _ = GetAsyncKeyState(VK_ESCAPE.0 as i32);
            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                left,
                top,
                w_px,
                h_px,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = SetTimer(self.hwnd, MENU_OUTSIDE_TIMER, 20, None);
        }
    }

    pub fn close(&mut self) {
        if !self.open {
            return;
        }
        self.open = false;
        self.hovered = None;
        self.pressed = None;
        self.vsync = None;
        unsafe {
            let _ = KillTimer(self.hwnd, MENU_OUTSIDE_TIMER);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
            let _ = PostMessageW(self.owner_hwnd, WM_CONTEXT_MENU_CLOSED, WPARAM(0), LPARAM(0));
        }
    }

    fn trigger_item(&mut self, idx: usize) {
        let Some(MenuItem::Action { id, .. }) = self.items.get(idx).cloned() else {
            return;
        };
        self.close();
        unsafe {
            let _ = PostMessageW(
                self.owner_hwnd,
                WM_CONTEXT_MENU_CMD,
                WPARAM(id as usize),
                LPARAM(0),
            );
        }
    }

    fn tick_anim(&mut self) {
        if !self.open {
            return;
        }
        let now = Instant::now();
        let dt = now
            .duration_since(self.last_frame)
            .as_secs_f32()
            .clamp(0.001, 0.05);
        self.last_frame = now;

        self.anim_t = (self.anim_t + dt / 0.145).min(1.0);
        self.render_frame();
        if self.anim_t >= 1.0 {
            self.vsync = None;
        }
    }

    fn tick_outside_watch(&mut self) {
        if !self.open || self.opened_at.elapsed() < Duration::from_millis(120) {
            return;
        }
        unsafe {
            if (GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16 & 0x0001) != 0 {
                self.close();
                return;
            }
            let l_state = GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16;
            let r_state = GetAsyncKeyState(VK_RBUTTON.0 as i32) as u16;
            let down_now = ((l_state | r_state) & 0x8000) != 0;
            let pressed_since = ((l_state | r_state) & 0x0001) != 0;
            let newly_down = (down_now && !self.prev_mouse_down) || (!down_now && pressed_since);
            self.prev_mouse_down = down_now;
            if newly_down {
                let mut pt = POINT::default();
                let mut wr = RECT::default();
                if GetCursorPos(&mut pt).is_ok() && GetWindowRect(self.hwnd, &mut wr).is_ok() {
                    let inside = pt.x >= wr.left
                        && pt.x <= wr.right
                        && pt.y >= wr.top
                        && pt.y <= wr.bottom;
                    if !inside {
                        self.close();
                    }
                }
            }
        }
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<usize> {
        for (i, r) in self.item_rects.iter().enumerate() {
            if let Some(rr) = r {
                if point_in_rect(x, y, *rr) {
                    return Some(i);
                }
            }
        }
        None
    }

    fn move_selection(&mut self, dir: i32) {
        let action_indices: Vec<usize> = self
            .items
            .iter()
            .enumerate()
            .filter_map(|(i, it)| matches!(it, MenuItem::Action { .. }).then_some(i))
            .collect();
        if action_indices.is_empty() {
            return;
        }
        let next = match self.hovered.and_then(|cur| action_indices.iter().position(|&i| i == cur)) {
            Some(pos) => {
                let len = action_indices.len() as i32;
                let np = (pos as i32 + dir).rem_euclid(len) as usize;
                action_indices[np]
            }
            None => {
                if dir >= 0 {
                    action_indices[0]
                } else {
                    *action_indices.last().unwrap()
                }
            }
        };
        self.hovered = Some(next);
        self.render_frame();
    }

    fn render_frame(&mut self) {
        let ease = anim::ease_out_quint(self.anim_t);
        let alpha = (0.35 + 0.65 * ease).clamp(0.0, 1.0);
        let shift_y = if self.from_top {
            -(1.0 - ease) * 6.0
        } else {
            (1.0 - ease) * 6.0
        };
        let pal = PanelPalette::for_light(self.is_light);

        let has_any_check = self
            .items
            .iter()
            .any(|it| matches!(it, MenuItem::Action { checked: Some(_), .. }));

        self.renderer.begin_transparent_overlay_frame();

        // Crisp subtle inner edge highlight on top of DWM Acrylic
        let outer = rect(0.5, 0.5, self.panel_w_dip - 0.5, self.panel_h_dip - 0.5);
        self.renderer.stroke_rr(
            outer,
            8.0,
            1.0,
            rgba(
                pal.border_outer.r,
                pal.border_outer.g,
                pal.border_outer.b,
                pal.border_outer.a * alpha,
            ),
        );

        let mut sep_y = PAD_Y;
        for (idx, it) in self.items.iter().enumerate() {
            match it {
                MenuItem::Action {
                    label,
                    checked,
                    danger,
                    trailing,
                    ..
                } => {
                    let r0 = self.item_rects[idx].unwrap();
                    let r = rect(r0.left, r0.top + shift_y, r0.right, r0.bottom + shift_y);
                    let is_hov = self.hovered == Some(idx);

                    if is_hov {
                        let bg = if *danger { pal.danger_bg } else { pal.row_hover };
                        self.renderer.fill_rr(
                            r,
                            6.5,
                            rgba(bg.r, bg.g, bg.b, bg.a * alpha),
                        );
                    }

                    let text_left = if has_any_check { r.left + 26.0 } else { r.left + 12.0 };
                    if let Some(is_checked) = checked {
                        if *is_checked {
                            let cy = (r.top + r.bottom) * 0.5;
                            let cx = r.left + 13.0;
                            let col = rgba(pal.accent.r, pal.accent.g, pal.accent.b, pal.accent.a * alpha);
                            self.renderer.draw_line(cx - 4.0, cy + 0.2, cx - 1.2, cy + 3.2, 1.8, col);
                            self.renderer.draw_line(cx - 1.2, cy + 3.2, cx + 4.4, cy - 3.0, 1.8, col);
                        }
                    }

                    let text_col = if *danger {
                        rgba(pal.danger.r, pal.danger.g, pal.danger.b, pal.danger.a * alpha)
                    } else {
                        rgba(
                            pal.text_primary.r,
                            pal.text_primary.g,
                            pal.text_primary.b,
                            pal.text_primary.a * alpha,
                        )
                    };
                    let trailing_w = trailing.as_deref().map(measure_trailing_dip).unwrap_or(0.0);
                    let right_pad = if trailing.is_some() {
                        trailing_w + 16.0
                    } else {
                        10.0
                    };
                    self.renderer.draw_text(
                        label,
                        &self.renderer.fmt_body,
                        rect(text_left, r.top, (r.right - right_pad).max(text_left + 24.0), r.bottom),
                        text_col,
                    );

                    if let Some(tr) = trailing {
                        let tr_col = rgba(
                            pal.text_muted.r,
                            pal.text_muted.g,
                            pal.text_muted.b,
                            pal.text_muted.a * alpha,
                        );
                        let tr_right = r.right - 10.0;
                        let tr_left = (tr_right - trailing_w).max(text_left);
                        self.renderer.draw_text(
                            tr,
                            &self.renderer.fmt_body_right,
                            rect(tr_left, r.top, tr_right, r.bottom),
                            tr_col,
                        );
                    }
                    sep_y += ITEM_H;
                }
                MenuItem::Separator => {
                    let y = sep_y + SEP_H * 0.5 + shift_y;
                    self.renderer.draw_line(
                        PAD_X + 8.0,
                        y,
                        self.panel_w_dip - PAD_X - 8.0,
                        y,
                        1.0,
                        rgba(pal.divider.r, pal.divider.g, pal.divider.b, pal.divider.a * alpha),
                    );
                    sep_y += SEP_H;
                }
            }
        }

        if self.renderer.end_frame() {
            apply_dwm_menu_glass(self.hwnd, pal);
            let _ = unsafe { windows::Win32::Graphics::Gdi::InvalidateRect(self.hwnd, None, false) };
        }
    }
}

unsafe extern "system" fn menu_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT
        | WM_VSYNC_TICK
        | WM_TIMER
        | WM_MOUSEACTIVATE
        | WM_ACTIVATE
        | WM_KEYDOWN
        | WM_MOUSEMOVE
        | WM_LBUTTONDOWN
        | WM_LBUTTONUP
        | WM_RBUTTONUP
        | WM_SETCURSOR
        | WM_DWMCOMPOSITIONCHANGED
        | WM_CLOSE
        | WM_DESTROY => {}
        _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
    }

    if msg == WM_MOUSEACTIVATE {
        return LRESULT(MA_NOACTIVATE as isize);
    }
    if msg == WM_CLOSE || msg == WM_DESTROY {
        return LRESULT(0);
    }

    if let Some(rc) = crate::core::win32_util::clone_wnd_rc::<AcrylicContextMenuInner>(hwnd) {
        let Ok(mut menu) = rc.try_borrow_mut() else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        match msg {
            WM_PAINT => {
                let _ = windows::Win32::Graphics::Gdi::ValidateRect(hwnd, None);
                menu.render_frame();
                return LRESULT(0);
            }
            WM_VSYNC_TICK => {
                let matched = menu
                    .vsync
                    .as_ref()
                    .map(|sub| sub.ack_msg(wparam))
                    .unwrap_or(false);
                if matched {
                    menu.tick_anim();
                }
                return LRESULT(0);
            }
            WM_TIMER => {
                if wparam.0 == MENU_OUTSIDE_TIMER {
                    menu.tick_outside_watch();
                }
                return LRESULT(0);
            }
            WM_ACTIVATE => {
                let state = (wparam.0 & 0xFFFF) as u32;
                if state == WA_INACTIVE && menu.opened_at.elapsed() >= Duration::from_millis(120) {
                    menu.close();
                }
                return LRESULT(0);
            }
            WM_KEYDOWN => {
                let vk = VIRTUAL_KEY(wparam.0 as u16);
                match vk {
                    VK_ESCAPE => menu.close(),
                    VK_DOWN => menu.move_selection(1),
                    VK_UP => menu.move_selection(-1),
                    VK_RETURN => {
                        if let Some(i) = menu.hovered {
                            menu.trigger_item(i);
                        }
                    }
                    _ => {}
                }
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                let scale = menu.dpi / 96.0;
                let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
                let hit = menu.hit_test(x, y);
                if hit != menu.hovered {
                    menu.hovered = hit;
                    menu.render_frame();
                }
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                let scale = menu.dpi / 96.0;
                let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
                menu.pressed = menu.hit_test(x, y);
                return LRESULT(0);
            }
            WM_LBUTTONUP | WM_RBUTTONUP => {
                let scale = menu.dpi / 96.0;
                let x = (lparam.0 & 0xFFFF) as i16 as f32 / scale;
                let y = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32 / scale;
                if let Some(hit) = menu.hit_test(x, y) {
                    if msg == WM_LBUTTONUP || menu.opened_at.elapsed() > Duration::from_millis(240) {
                        menu.trigger_item(hit);
                    }
                }
                menu.pressed = None;
                return LRESULT(0);
            }
            WM_SETCURSOR => {
                let cid = if menu.hovered.is_some() {
                    IDC_HAND
                } else {
                    IDC_ARROW
                };
                if let Ok(h) = LoadCursorW(None, cid) {
                    SetCursor(h);
                }
                return LRESULT(1);
            }
            WM_DWMCOMPOSITIONCHANGED => {
                let is_light = menu.is_light;
                drop(menu);
                apply_dwm_menu_glass(hwnd, PanelPalette::for_light(is_light));
                return LRESULT(0);
            }
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn apply_dwm_menu_glass(hwnd: HWND, pal: PanelPalette) {
    unsafe {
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
        let mut policy = AccentPolicy {
            accent_state: 4, // ACCENT_ENABLE_ACRYLICBLURBEHIND
            accent_flags: 2,
            gradient_color: pal.dwm_acrylic_tint,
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

/// Estimates trailing hint / shortcut width in DIPs (e.g. `"›"`, `"Alt + A"`, `"Ctrl + Shift + V"`)
/// with enough horizontal room so right-aligned `fmt_body_right` text is never left-clipped.
fn measure_trailing_dip(text: &str) -> f32 {
    let mut w = 8.0f32;
    for ch in text.chars() {
        w += if ch.is_ascii() { 8.6 } else { 13.4 };
    }
    w.max(18.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trailing_shortcut_width_accommodates_full_hotkey_labels_without_clipping() {
        assert!(measure_trailing_dip("›") >= 18.0);
        // "Alt + A" is 7 ASCII chars (~68 DIP); old hardcoded 18 DIP clipped "Alt " into "+ A"!
        assert!(measure_trailing_dip("Alt + A") >= 64.0);
        assert!(measure_trailing_dip("Ctrl + Shift + A") >= 140.0);
    }
}
