//! Native Windows 11 Scrolling / Long Screenshot (`滚动长图`) Engine & Live Capture UI:
//! - Pure-Rust coarse-to-fine vertical stitcher (`LongStitcher`) with automatic sticky-header &
//!   sticky-footer deduplication, scrollbar masking, blank-margin immunity, and pixel-exact seams.
//! - Zero-interference capture UI:
//!   1. Hollow click-through DirectComposition border (`WS_EX_TRANSPARENT`, `WDA_EXCLUDEFROMCAPTURE`)
//!      strictly outside the capture region so mouse wheel, scrollbar drag, and keys pass straight through.
//!   2. Floating non-activating DWM Acrylic live preview & control panel (`自动滚动` / `重置` /
//!      `贴图` / `保存` / `✕` / `完成`), also excluded from screen capture (`WDA_EXCLUDEFROMCAPTURE`).

use std::ffi::c_void;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{D2D1_COLOR_F, D2D_RECT_F};
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleBitmap,
    CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject, GetDC, GetDIBits, GetMonitorInfoW,
    MONITORINFO, MONITOR_DEFAULTTONEAREST, MonitorFromPoint, ReleaseDC, SRCCOPY, SelectObject,
    ValidateRect,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_MOUSE, MOUSEEVENTF_WHEEL, MOUSEINPUT, SendInput,
    VK_ESCAPE, VK_LBUTTON, VK_RBUTTON,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, HWND_TOPMOST, IDC_ARROW,
    IDC_HAND, KillTimer, LoadCursorW, MA_NOACTIVATE, PostMessageW, RegisterClassW, SWP_NOACTIVATE,
    SWP_SHOWWINDOW, SW_SHOWNOACTIVATE, SetCursor, SetCursorPos, SetTimer, SetWindowDisplayAffinity,
    SetWindowPos, ShowWindow, WDA_EXCLUDEFROMCAPTURE, WM_APP, WM_CLOSE, WM_DESTROY,
    WM_DWMCOMPOSITIONCHANGED, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_PAINT, WM_SETCURSOR, WM_TIMER, WNDCLASSW, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::graphics::icon_loader::IconPixels;
use crate::graphics::image_codec;
use crate::graphics::liquid_glass::{LiquidGlassRenderer, SharedGpuContext};
use crate::graphics::renderer::{point_in_rect, rect, rgba};

const LONG_BORDER_CLASS: PCWSTR = w!("DeskPad_LongCapture_Border_v1");
const LONG_PANEL_CLASS: PCWSTR = w!("DeskPad_LongCapture_Panel_v1");

/// Posted to `owner_hwnd` (`ipc_hwnd`) when a long-screenshot session closes (or requests Pin).
pub const WM_LONG_CAPTURE_FINISHED: u32 = WM_APP + 69;

const CAPTURE_POLL_TIMER: usize = 701;
const AUTO_SCROLL_TIMER: usize = 702;

const SIG_BINS: usize = 64;
const DEFAULT_MAX_HEIGHT: usize = 24_000;
/// Cap raw uncompressed long-screenshot canvas to 256 MiB so 4K/5K ultrawide captures never spike >1 GB RAM.
const DEFAULT_MAX_CANVAS_BYTES: usize = 256 * 1024 * 1024;
const BORDER_PAD_PX: i32 = 4;

const PANEL_W_DIP: f32 = 244.0;
const PANEL_H_DIP: f32 = 446.0;

/// Request handed back to `ScreenshotManager` when user clicks `贴图` on the finished long image.
#[derive(Debug, Clone)]
pub struct LongPinRequest {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
    pub screen_x: i32,
    pub screen_y: i32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StitchOutcome {
    Appended { delta_px: usize, total_height: usize },
    Unchanged,
    ScrolledUp,
    NoOverlap,
    ReachedMaxHeight,
}

/// Pure-Rust vertical image stitcher supporting sticky headers, sticky footers, scrollbar masking,
/// blank-margin immunity, and pixel-exact coarse-to-fine overlap verification.
pub struct LongStitcher {
    width: usize,
    frame_h: usize,
    max_height: usize,
    body_bgra: Vec<u8>,
    body_h: usize,
    footer_h: usize,
    footer_bgra: Vec<u8>,
    prev_bgra: Vec<u8>,
    prev_sig: Vec<[u8; SIG_BINS]>,
    prev_tex: Vec<u16>,
    pub stitch_count: u32,
}

impl LongStitcher {
    pub fn new(width: u32, height: u32, first_frame_bgra: Vec<u8>) -> Option<Self> {
        let row_bytes = (width as usize).checked_mul(4)?;
        let budget_rows = (DEFAULT_MAX_CANVAS_BYTES / row_bytes.max(1)).min(DEFAULT_MAX_HEIGHT);
        Self::with_max_height(width, height, first_frame_bgra, budget_rows)
    }

    pub fn with_max_height(
        width: u32,
        height: u32,
        first_frame_bgra: Vec<u8>,
        max_height: usize,
    ) -> Option<Self> {
        let w = width as usize;
        let h = height as usize;
        let expected = w.checked_mul(h)?.checked_mul(4)?;
        if w < 16 || h < 24 || first_frame_bgra.len() < expected {
            return None;
        }
        let first = first_frame_bgra[..expected].to_vec();
        let (prev_sig, prev_tex) = compute_row_signatures(&first, w, h);
        Some(Self {
            width: w,
            frame_h: h,
            max_height: max_height.max(h),
            body_bgra: first.clone(),
            body_h: h,
            footer_h: 0,
            footer_bgra: Vec::new(),
            prev_bgra: first,
            prev_sig,
            prev_tex,
            stitch_count: 0,
        })
    }

    pub fn width(&self) -> u32 {
        self.width as u32
    }

    pub fn total_height(&self) -> usize {
        self.body_h + self.footer_h
    }

    pub fn max_height(&self) -> usize {
        self.max_height
    }

    pub fn reset(&mut self, fresh_frame_bgra: Vec<u8>) {
        let expected = self.width * self.frame_h * 4;
        if fresh_frame_bgra.len() < expected {
            return;
        }
        let frame = fresh_frame_bgra[..expected].to_vec();
        let (sig, tex) = compute_row_signatures(&frame, self.width, self.frame_h);
        self.body_bgra = frame.clone();
        self.body_h = self.frame_h;
        self.footer_h = 0;
        self.footer_bgra.clear();
        self.prev_bgra = frame;
        self.prev_sig = sig;
        self.prev_tex = tex;
        self.stitch_count = 0;
    }

    /// Attempts to stitch a newly captured frame (`width × frame_h` straight top-down BGRA)
    /// onto the growing vertical canvas.
    pub fn push_frame(&mut self, curr_bgra: &[u8]) -> StitchOutcome {
        let stride = self.width * 4;
        let expected = self.frame_h * stride;
        if curr_bgra.len() < expected {
            return StitchOutcome::Unchanged;
        }
        let curr = &curr_bgra[..expected];
        let (curr_sig, curr_tex) = compute_row_signatures(curr, self.width, self.frame_h);

        // 1. Ultra-fast unchanged / idle / cursor-blink short-circuit
        let mut total_zero_mad = 0.0f32;
        let mut changed_rows = 0usize;
        for y in 0..self.frame_h {
            let m = row_sig_mad(&self.prev_sig[y], &curr_sig[y]);
            total_zero_mad += m;
            if m > 2.5 {
                changed_rows += 1;
            }
        }
        let avg_zero_mad = total_zero_mad / self.frame_h as f32;
        if avg_zero_mad < 1.2 && changed_rows < (self.frame_h / 25).max(5) {
            return StitchOutcome::Unchanged;
        }

        // 2. Detect genuine sticky top header & sticky bottom footer (ignoring uniform blank margins!)
        let (static_top, static_bot) =
            detect_static_bands(&self.prev_sig, &self.prev_tex, &curr_sig, &curr_tex);
        let core_top = static_top;
        let core_bot = self.frame_h.saturating_sub(static_bot);
        if core_bot <= core_top + 24 {
            return StitchOutcome::Unchanged;
        }
        let core_h = core_bot - core_top;

        // Baseline exact pixel MAD inside dynamic core at dy = 0
        let core_zero_mad = eval_exact_shift_mad(
            &self.prev_bgra,
            curr,
            self.width,
            core_top,
            core_bot,
            0,
            &self.prev_tex,
            &curr_tex,
        )
        .0;
        if core_zero_mad < 1.6 {
            return StitchOutcome::Unchanged;
        }

        // 3. Phase 1: Coarse full-overlap downward shift search (allows up to ~85% jump per frame!)
        let min_overlap = (core_h / 7).clamp(20, 88).min(core_h.saturating_sub(2));
        let max_dy = core_h.saturating_sub(min_overlap);
        if max_dy < 3 {
            return StitchOutcome::Unchanged;
        }

        let mut top_candidates: Vec<(usize, f32)> = Vec::with_capacity(8);
        for dy in 1..=max_dy {
            let score = coarse_shift_score(
                &self.prev_sig,
                &self.prev_tex,
                &curr_sig,
                core_top,
                core_bot,
                dy as isize,
            );
            insert_top_candidate(&mut top_candidates, dy, score, 6);
        }

        // 4. Phase 2: Exact full-resolution RGB verification on top candidates (+ ±1px refinement)
        let mut best: Option<(usize, f32, f32)> = None; // (dy, exact_mad, inlier_ratio)
        let mut checked = [false; 8192];
        for (cand_dy, _) in top_candidates {
            let lo = cand_dy.saturating_sub(1).max(1);
            let hi = (cand_dy + 1).min(max_dy);
            for dy in lo..=hi {
                if dy < checked.len() {
                    if checked[dy] {
                        continue;
                    }
                    checked[dy] = true;
                }
                let (mad, inlier, tex_mad, tex_inlier) = eval_exact_shift_mad(
                    &self.prev_bgra,
                    curr,
                    self.width,
                    core_top,
                    core_bot,
                    dy as isize,
                    &self.prev_tex,
                    &curr_tex,
                );
                let accept = mad <= 8.0
                    && tex_mad <= 7.5
                    && inlier >= 0.78
                    && tex_inlier >= 0.75
                    && mad < core_zero_mad * 0.72;
                if accept {
                    let better = match best {
                        None => true,
                        Some((b_dy, b_mad, _)) => {
                            mad + 0.35 < b_mad || ((mad - b_mad).abs() <= 0.35 && dy < b_dy)
                        }
                    };
                    if better {
                        best = Some((dy, mad, inlier));
                    }
                }
            }
        }

        let Some((best_dy, _best_mad, _)) = best else {
            // Check if user scrolled upward so we show an accurate hint without corrupting prev_bgra!
            if check_upward_scroll(
                &self.prev_bgra,
                curr,
                &self.prev_sig,
                &self.prev_tex,
                &curr_sig,
                &curr_tex,
                self.width,
                core_top,
                core_bot,
                max_dy.min(core_h / 2),
                core_zero_mad,
            ) {
                return StitchOutcome::ScrolledUp;
            }
            return StitchOutcome::NoOverlap;
        };

        if best_dy < 3 {
            return StitchOutcome::Unchanged;
        }

        // Actual resulting height after body/footer adjustment is always `total_height() + best_dy`!
        let projected_h = self.total_height().saturating_add(best_dy);
        if projected_h > self.max_height {
            return StitchOutcome::ReachedMaxHeight;
        }

        // 5. Maintain exact body/footer split invariant before appending newly revealed dynamic rows:
        //    `body_bgra` always ends cleanly at row `frame_h - new_footer_h` of `prev_bgra`.
        if static_bot > self.footer_h {
            let pop_rows = (static_bot - self.footer_h).min(self.body_h);
            self.body_h -= pop_rows;
            self.body_bgra.truncate(self.body_h * stride);
        } else if static_bot < self.footer_h {
            let restore_rows = (self.footer_h - static_bot).min(self.footer_h);
            let restore_bytes = restore_rows * stride;
            if self.footer_bgra.len() >= restore_bytes {
                self.body_bgra
                    .extend_from_slice(&self.footer_bgra[..restore_bytes]);
                self.body_h += restore_rows;
            }
        }

        // Append newly revealed dynamic rows `[core_bot - best_dy .. core_bot]`
        let src_start = (core_bot - best_dy) * stride;
        let src_end = core_bot * stride;
        self.body_bgra.extend_from_slice(&curr[src_start..src_end]);
        self.body_h += best_dy;

        // Refresh sticky footer tail from current frame
        self.footer_h = static_bot;
        self.footer_bgra.clear();
        if static_bot > 0 {
            self.footer_bgra
                .extend_from_slice(&curr[(self.frame_h - static_bot) * stride..expected]);
        }

        self.prev_bgra.copy_from_slice(curr);
        self.prev_sig = curr_sig;
        self.prev_tex = curr_tex;
        self.stitch_count += 1;

        StitchOutcome::Appended {
            delta_px: best_dy,
            total_height: self.total_height(),
        }
    }

    /// Produces the final contiguous straight top-down 32-bit BGRA image (`body + sticky footer`).
    #[cfg(test)]
    pub fn build_final_bgra(&self) -> (u32, u32, Vec<u8>) {
        let total_h = self.total_height();
        let mut out = Vec::with_capacity(self.body_bgra.len() + self.footer_bgra.len());
        out.extend_from_slice(&self.body_bgra);
        out.extend_from_slice(&self.footer_bgra);
        (self.width as u32, total_h as u32, out)
    }

    /// Consuming export that moves `body_bgra` without cloning (cuts peak export RAM in half!).
    pub fn take_final_bgra(&mut self) -> (u32, u32, Vec<u8>) {
        let total_h = self.total_height();
        let mut out = std::mem::take(&mut self.body_bgra);
        out.extend_from_slice(&self.footer_bgra);
        self.footer_bgra.clear();
        self.body_h = 0;
        self.footer_h = 0;
        (self.width as u32, total_h as u32, out)
    }

    /// Reads one pixel row `y` (`0..total_height()`) from the virtual combined `(body + footer)` image.
    fn row_slice(&self, y: usize) -> &[u8] {
        let stride = self.width * 4;
        if y < self.body_h {
            &self.body_bgra[y * stride..(y + 1) * stride]
        } else {
            let fy = y - self.body_h;
            &self.footer_bgra[fy * stride..(fy + 1) * stride]
        }
    }

    /// Builds a crisp premultiplied PBGRA preview slice of width `dst_w` covering a vertical window
    /// of the stitched long image starting at `src_y_offset` (so even a 24,000px image previews at
    /// `< 0.3ms` and `< 300KB` VRAM!).
    pub fn build_preview_pbgra(
        &self,
        dst_w: u32,
        max_dst_h: u32,
        src_y_offset: usize,
    ) -> (IconPixels, usize, usize) {
        let total_h = self.total_height();
        if total_h == 0 || self.width == 0 {
            return (
                IconPixels {
                    width: 0,
                    height: 0,
                    bgra: Vec::new(),
                },
                0,
                0,
            );
        }
        let dw = dst_w.max(16) as usize;
        let max_dh = max_dst_h.max(16) as usize;
        let scale = dw as f32 / self.width as f32;
        let full_scaled_h = ((total_h as f32 * scale).round() as usize).max(1);
        let dh = full_scaled_h.min(max_dh);
        let visible_src_h = ((dh as f32 / scale).ceil() as usize).min(total_h);
        let max_scroll_src = total_h.saturating_sub(visible_src_h);
        let start_y = src_y_offset.min(max_scroll_src);

        let mut out = vec![0u8; dw * dh * 4];
        for dy in 0..dh {
            let sy0 = start_y + ((dy as f32 / scale).floor() as usize);
            let sy = sy0.min(total_h - 1);
            let row = self.row_slice(sy);
            let dst_row = dy * dw * 4;
            for dx in 0..dw {
                let sx = ((dx * self.width) / dw).min(self.width - 1);
                let so = sx * 4;
                let doff = dst_row + dx * 4;
                out[doff] = row[so];
                out[doff + 1] = row[so + 1];
                out[doff + 2] = row[so + 2];
                out[doff + 3] = 255;
            }
        }
        (
            IconPixels {
                width: dw as u32,
                height: dh as u32,
                bgra: out,
            },
            start_y,
            max_scroll_src,
        )
    }
}

fn active_x_range(width: usize) -> (usize, usize) {
    if width >= 80 {
        // Mask out leftmost 4px window border and rightmost 18px scrollbar thumb!
        (4, width - 18)
    } else if width >= 24 {
        (2, width - 4)
    } else {
        (0, width)
    }
}

fn compute_row_signatures(
    bgra: &[u8],
    width: usize,
    height: usize,
) -> (Vec<[u8; SIG_BINS]>, Vec<u16>) {
    let (x0, x1) = active_x_range(width);
    let span = (x1 - x0).max(1);
    let stride = width * 4;
    let mut sigs = vec![[0u8; SIG_BINS]; height];
    let mut tex = vec![0u16; height];

    for y in 0..height {
        let row = &bgra[y * stride..(y + 1) * stride];
        let mut bins = [0u8; SIG_BINS];
        for b in 0..SIG_BINS {
            let bx0 = x0 + (b * span) / SIG_BINS;
            let bx1 = (x0 + ((b + 1) * span) / SIG_BINS).max(bx0 + 1).min(x1);
            let step = ((bx1 - bx0) / 3).max(1);
            let mut sum = 0u32;
            let mut cnt = 0u32;
            let mut x = bx0;
            while x < bx1 {
                let o = x * 4;
                // Integer BT.601 luma
                let luma = (row[o] as u32 * 29 + row[o + 1] as u32 * 150 + row[o + 2] as u32 * 77)
                    >> 8;
                sum += luma;
                cnt += 1;
                x += step;
            }
            bins[b] = if cnt > 0 { (sum / cnt) as u8 } else { 0 };
        }
        let mut grad = 0u16;
        for b in 1..SIG_BINS {
            grad = grad.saturating_add(bins[b].abs_diff(bins[b - 1]) as u16);
        }
        sigs[y] = bins;
        tex[y] = grad;
    }
    (sigs, tex)
}

#[inline]
fn row_sig_mad(a: &[u8; SIG_BINS], b: &[u8; SIG_BINS]) -> f32 {
    let mut sum = 0u32;
    for i in 0..SIG_BINS {
        sum += a[i].abs_diff(b[i]) as u32;
    }
    sum as f32 / SIG_BINS as f32
}

/// Checks whether row `y` inside `[band_start .. band_end)` has real horizontal texture OR a
/// vertical border transition strictly inside that same band (never peeking across the boundary
/// into scrolling body rows!).
#[inline]
fn row_has_band_feature(
    sigs: &[[u8; SIG_BINS]],
    tex: &[u16],
    y: usize,
    band_start: usize,
    band_end: usize,
) -> bool {
    if tex[y] >= 22 {
        return true;
    }
    if y > band_start && row_sig_mad(&sigs[y], &sigs[y - 1]) >= 3.5 {
        return true;
    }
    if y + 1 < band_end && row_sig_mad(&sigs[y], &sigs[y + 1]) >= 3.5 {
        return true;
    }
    false
}

/// Detects genuine fixed/sticky headers and footers while trimming back blank uniform margins so
/// plain white/dark margins at the top or bottom of a page are NEVER mistaken for sticky chrome!
fn detect_static_bands(
    prev_sig: &[[u8; SIG_BINS]],
    prev_tex: &[u16],
    curr_sig: &[[u8; SIG_BINS]],
    curr_tex: &[u16],
) -> (usize, usize) {
    let h = prev_sig.len();
    let max_band = h / 3;

    let mut raw_top = 0usize;
    while raw_top < max_band && row_sig_mad(&prev_sig[raw_top], &curr_sig[raw_top]) < 3.0 {
        raw_top += 1;
    }
    let mut static_top = raw_top;
    while static_top > 0
        && !row_has_band_feature(prev_sig, prev_tex, static_top - 1, 0, raw_top)
        && !row_has_band_feature(curr_sig, curr_tex, static_top - 1, 0, raw_top)
    {
        static_top -= 1;
    }
    if static_top < 4 {
        static_top = 0;
    }

    let mut raw_bot = 0usize;
    while raw_bot < max_band
        && raw_bot + static_top + 32 < h
        && row_sig_mad(&prev_sig[h - 1 - raw_bot], &curr_sig[h - 1 - raw_bot]) < 3.0
    {
        raw_bot += 1;
    }
    let bot_band_start = h - raw_bot;
    let mut static_bot = raw_bot;
    while static_bot > 0 {
        let y = h - static_bot;
        if row_has_band_feature(prev_sig, prev_tex, y, bot_band_start, h)
            || row_has_band_feature(curr_sig, curr_tex, y, bot_band_start, h)
        {
            break;
        }
        static_bot -= 1;
    }
    if static_bot < 4 {
        static_bot = 0;
    }

    if static_top + static_bot > (h * 6) / 10 {
        return (0, 0);
    }
    (static_top, static_bot)
}

fn coarse_shift_score(
    prev_sig: &[[u8; SIG_BINS]],
    prev_tex: &[u16],
    curr_sig: &[[u8; SIG_BINS]],
    core_top: usize,
    core_bot: usize,
    dy: isize,
) -> f32 {
    let core_h = core_bot - core_top;
    let abs_dy = dy.unsigned_abs();
    if abs_dy >= core_h {
        return 255.0;
    }
    let ov = core_h - abs_dy;
    let samples = ov.min(44).max(1);
    let mut weighted_err = 0.0f32;
    let mut weight_sum = 0.0f32;
    for s in 0..samples {
        let k = if samples == 1 {
            0
        } else {
            (s * (ov - 1)) / (samples - 1)
        };
        let (py, cy) = if dy >= 0 {
            (core_top + abs_dy + k, core_top + k)
        } else {
            (core_top + k, core_top + abs_dy + k)
        };
        let w = if prev_tex[py] >= 24 { 2.5 } else { 1.0 };
        weighted_err += row_sig_mad(&prev_sig[py], &curr_sig[cy]) * w;
        weight_sum += w;
    }
    weighted_err / weight_sum.max(1.0)
}

fn insert_top_candidate(list: &mut Vec<(usize, f32)>, dy: usize, score: f32, limit: usize) {
    // Keep candidates well-separated when possible so multiple local minima can be verified
    if let Some(pos) = list.iter().position(|(d, _)| d.abs_diff(dy) <= 2) {
        if score < list[pos].1 {
            list[pos] = (dy, score);
            list.sort_by(|a, b| a.1.total_cmp(&b.1));
        }
        return;
    }
    if list.len() < limit {
        list.push((dy, score));
        list.sort_by(|a, b| a.1.total_cmp(&b.1));
    } else if score < list[limit - 1].1 {
        list[limit - 1] = (dy, score);
        list.sort_by(|a, b| a.1.total_cmp(&b.1));
    }
}

/// Evaluates exact full-resolution RGB match for shift `dy` (`> 0` downward scroll, `< 0` upward).
/// Returns `(overall_mad, inlier_row_ratio, textured_rows_mad, textured_inlier_ratio)`.
#[allow(clippy::too_many_arguments)]
fn eval_exact_shift_mad(
    prev: &[u8],
    curr: &[u8],
    width: usize,
    core_top: usize,
    core_bot: usize,
    dy: isize,
    prev_tex: &[u16],
    curr_tex: &[u16],
) -> (f32, f32, f32, f32) {
    let core_h = core_bot - core_top;
    let abs_dy = dy.unsigned_abs();
    if abs_dy >= core_h {
        return (255.0, 0.0, 255.0, 0.0);
    }
    let ov = core_h - abs_dy;
    let (x0, x1) = active_x_range(width);
    let x_step = if x1 - x0 > 600 { 3 } else { 2 };
    let stride = width * 4;
    let samples = ov.min(96).max(1);

    let mut mad_sum = 0.0f32;
    let mut inliers = 0usize;
    let mut tex_mad_sum = 0.0f32;
    let mut tex_inliers = 0usize;
    let mut tex_count = 0usize;

    for s in 0..samples {
        let k = if samples == 1 {
            0
        } else {
            (s * (ov - 1)) / (samples - 1)
        };
        let (py, cy) = if dy >= 0 {
            (core_top + abs_dy + k, core_top + k)
        } else {
            (core_top + k, core_top + abs_dy + k)
        };
        let prow = &prev[py * stride..(py + 1) * stride];
        let crow = &curr[cy * stride..(cy + 1) * stride];
        let mut row_err = 0u32;
        let mut px_cnt = 0u32;
        let mut x = x0;
        while x < x1 {
            let o = x * 4;
            row_err += prow[o].abs_diff(crow[o]) as u32
                + prow[o + 1].abs_diff(crow[o + 1]) as u32
                + prow[o + 2].abs_diff(crow[o + 2]) as u32;
            px_cnt += 3;
            x += x_step;
        }
        let row_mad = if px_cnt > 0 {
            row_err as f32 / px_cnt as f32
        } else {
            0.0
        };
        mad_sum += row_mad;
        if row_mad <= 7.0 {
            inliers += 1;
        }
        if prev_tex[py] >= 22 || curr_tex[cy] >= 22 {
            tex_mad_sum += row_mad;
            if row_mad <= 6.5 {
                tex_inliers += 1;
            }
            tex_count += 1;
        }
    }

    let overall_mad = mad_sum / samples as f32;
    let inlier_ratio = inliers as f32 / samples as f32;
    let (tex_mad, tex_inlier_ratio) = if tex_count > 0 {
        (
            tex_mad_sum / tex_count as f32,
            tex_inliers as f32 / tex_count as f32,
        )
    } else {
        (overall_mad, inlier_ratio)
    };
    (overall_mad, inlier_ratio, tex_mad, tex_inlier_ratio)
}

#[allow(clippy::too_many_arguments)]
fn check_upward_scroll(
    prev: &[u8],
    curr: &[u8],
    prev_sig: &[[u8; SIG_BINS]],
    prev_tex: &[u16],
    curr_sig: &[[u8; SIG_BINS]],
    curr_tex: &[u16],
    width: usize,
    core_top: usize,
    core_bot: usize,
    max_up_dy: usize,
    core_zero_mad: f32,
) -> bool {
    if max_up_dy < 4 {
        return false;
    }
    let mut best_up = (0usize, f32::MAX);
    for dy in 4..=max_up_dy {
        let sc = coarse_shift_score(prev_sig, prev_tex, curr_sig, core_top, core_bot, -(dy as isize));
        if sc < best_up.1 {
            best_up = (dy, sc);
        }
    }
    if best_up.0 == 0 || best_up.1 > 18.0 {
        return false;
    }
    let (mad, inlier, tex_mad, tex_inlier) = eval_exact_shift_mad(
        prev,
        curr,
        width,
        core_top,
        core_bot,
        -(best_up.0 as isize),
        prev_tex,
        curr_tex,
    );
    mad <= 8.0
        && tex_mad <= 7.5
        && inlier >= 0.78
        && tex_inlier >= 0.75
        && mad < core_zero_mad * 0.72
}

// ==================== LIVE LONG CAPTURE SESSION UI ====================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PanelBtn {
    ToggleAuto,
    Reset,
    Pin,
    Save,
    Cancel,
    Copy,
}

/// Active scrolling long-screenshot capture session:
/// - Renders a hollow click-through framing border strictly outside `capture_rect`.
/// - Renders a non-activating Acrylic live preview & control panel adjacent to `capture_rect`.
/// - Supports BOTH freehand manual scrolling AND one-click smooth auto-scrolling!
pub struct LongCaptureSession {
    border_hwnd: HWND,
    panel_hwnd: HWND,
    inner: std::rc::Rc<std::cell::RefCell<LongCaptureSessionInner>>,
}

struct LongCaptureSessionInner {
    owner_hwnd: HWND,
    border_hwnd: HWND,
    panel_hwnd: HWND,
    border_renderer: LiquidGlassRenderer,
    panel_renderer: LiquidGlassRenderer,

    capture_rect: RECT,
    dpi: f32,
    stitcher: LongStitcher,

    auto_scrolling: bool,
    auto_anchor: POINT,
    auto_stall_ticks: u8,
    status_hint: String,
    status_is_warn: bool,
    last_append_at: Instant,
    prev_esc_down: bool,

    preview_follow_bottom: bool,
    preview_scroll_src_y: usize,
    preview_max_scroll_src: usize,
    preview_dirty: bool,
    preview_size: (u32, u32),

    hovered_btn: Option<PanelBtn>,
    btn_rects: Vec<(PanelBtn, D2D_RECT_F)>,

    pending_pin: Option<LongPinRequest>,
    finished: bool,
}

impl LongCaptureSession {
    pub fn start(
        shared_gpu: &SharedGpuContext,
        owner_hwnd: HWND,
        capture_rect: RECT,
        initial_bgra: Vec<u8>,
    ) -> windows::core::Result<Box<Self>> {
        let w = (capture_rect.right - capture_rect.left).max(1) as u32;
        let h = (capture_rect.bottom - capture_rect.top).max(1) as u32;
        let stitcher = LongStitcher::new(w, h, initial_bgra).ok_or_else(|| {
            windows::core::Error::new(
                windows::Win32::Foundation::E_INVALIDARG,
                "Selected region too small for long screenshot",
            )
        })?;

        unsafe {
            let hinst = GetModuleHandleW(None)?;
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(long_border_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: LONG_BORDER_CLASS,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            });
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(long_panel_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: LONG_PANEL_CLASS,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            });

            let center_pt = POINT {
                x: (capture_rect.left + capture_rect.right) / 2,
                y: (capture_rect.top + capture_rect.bottom) / 2,
            };
            let (mon_rect, dpi) = monitor_info_at_point(center_pt);
            let scale = dpi / 96.0;

            let bx = capture_rect.left - BORDER_PAD_PX;
            let by = capture_rect.top - BORDER_PAD_PX;
            let bw = (capture_rect.right - capture_rect.left) + BORDER_PAD_PX * 2;
            let bh = (capture_rect.bottom - capture_rect.top) + BORDER_PAD_PX * 2;
            let owned_border = crate::core::win32_util::OwnedHwnd::new(CreateWindowExW(
                WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOREDIRECTIONBITMAP,
                LONG_BORDER_CLASS,
                w!("DeskPad 长图选区框"),
                WS_POPUP,
                bx,
                by,
                bw,
                bh,
                None,
                None,
                hinst,
                None,
            )?);
            let border_hwnd = owned_border.raw();
            let _ = SetWindowDisplayAffinity(border_hwnd, WDA_EXCLUDEFROMCAPTURE);
            let border_renderer = LiquidGlassRenderer::new_with_shared(
                shared_gpu,
                border_hwnd,
                bw.max(8) as u32,
                bh.max(8) as u32,
                96.0,
                false,
            )?;

            let pw = (PANEL_W_DIP * scale).round() as i32;
            let ph = (PANEL_H_DIP * scale).round() as i32;
            let (px, py) = choose_panel_position(
                capture_rect,
                mon_rect,
                pw,
                ph,
                (12.0 * scale).round() as i32,
            );

            let owned_panel = crate::core::win32_util::OwnedHwnd::new(CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP,
                LONG_PANEL_CLASS,
                w!("DeskPad 滚动长截图"),
                WS_POPUP,
                px,
                py,
                pw,
                ph,
                None,
                None,
                hinst,
                None,
            )?);
            let panel_hwnd = owned_panel.raw();
            let _ = SetWindowDisplayAffinity(panel_hwnd, WDA_EXCLUDEFROMCAPTURE);
            apply_panel_acrylic(panel_hwnd);

            let panel_renderer = LiquidGlassRenderer::new_with_shared(
                shared_gpu,
                panel_hwnd,
                pw as u32,
                ph as u32,
                dpi,
                false,
            )?;

            let esc_down = (GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16 & 0x8000) != 0;
            let inner = std::rc::Rc::new(std::cell::RefCell::new(LongCaptureSessionInner {
                owner_hwnd,
                border_hwnd,
                panel_hwnd,
                border_renderer,
                panel_renderer,
                capture_rect,
                dpi,
                stitcher,
                auto_scrolling: false,
                auto_anchor: center_pt,
                auto_stall_ticks: 0,
                status_hint: "向下滚动页面自动拼接 · 或点「自动滚动」".to_string(),
                status_is_warn: false,
                last_append_at: Instant::now(),
                prev_esc_down: esc_down,
                preview_follow_bottom: true,
                preview_scroll_src_y: 0,
                preview_max_scroll_src: 0,
                preview_dirty: true,
                preview_size: (1, 1),
                hovered_btn: None,
                btn_rects: Vec::new(),
                pending_pin: None,
                finished: false,
            }));

            let border_hwnd = owned_border.disarm();
            let panel_hwnd = owned_panel.disarm();
            crate::core::win32_util::bind_wnd_rc(border_hwnd, &inner);
            crate::core::win32_util::bind_wnd_rc(panel_hwnd, &inner);

            if let Ok(mut session) = inner.try_borrow_mut() {
                session.render_border();
                session.rebuild_preview_texture();
                session.render_panel();
            }

            let _ = SetWindowPos(
                border_hwnd,
                HWND_TOPMOST,
                bx,
                by,
                bw,
                bh,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(border_hwnd, SW_SHOWNOACTIVATE);
            let _ = SetWindowPos(
                panel_hwnd,
                HWND_TOPMOST,
                px,
                py,
                pw,
                ph,
                SWP_NOACTIVATE | SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(panel_hwnd, SW_SHOWNOACTIVATE);

            let _ = SetTimer(panel_hwnd, CAPTURE_POLL_TIMER, 65, None);
            Ok(Box::new(Self {
                border_hwnd,
                panel_hwnd,
                inner,
            }))
        }
    }

    pub fn own_hwnds(&self) -> [HWND; 2] {
        [self.border_hwnd, self.panel_hwnd]
    }

    pub fn take_pending_pin(&mut self) -> Option<LongPinRequest> {
        self.inner
            .try_borrow_mut()
            .ok()
            .and_then(|mut s| s.pending_pin.take())
    }
}

impl Drop for LongCaptureSession {
    fn drop(&mut self) {
        unsafe {
            crate::core::win32_util::unbind_wnd_rc::<LongCaptureSessionInner>(self.panel_hwnd);
            crate::core::win32_util::unbind_wnd_rc::<LongCaptureSessionInner>(self.border_hwnd);
        }
        if let Ok(mut s) = self.inner.try_borrow_mut() {
            s.stop_auto_scroll();
        }
        unsafe {
            if !self.panel_hwnd.is_invalid() {
                let _ = KillTimer(self.panel_hwnd, CAPTURE_POLL_TIMER);
                let _ = DestroyWindow(self.panel_hwnd);
                self.panel_hwnd = HWND::default();
            }
            if !self.border_hwnd.is_invalid() {
                let _ = DestroyWindow(self.border_hwnd);
                self.border_hwnd = HWND::default();
            }
        }
    }
}

impl LongCaptureSessionInner {
    fn finish_and_notify(&mut self) {
        if self.finished {
            return;
        }
        self.finished = true;
        self.stop_auto_scroll();
        unsafe {
            let _ = KillTimer(self.panel_hwnd, CAPTURE_POLL_TIMER);
            let _ = ShowWindow(
                self.panel_hwnd,
                windows::Win32::UI::WindowsAndMessaging::SW_HIDE,
            );
            let _ = ShowWindow(
                self.border_hwnd,
                windows::Win32::UI::WindowsAndMessaging::SW_HIDE,
            );
            let _ = PostMessageW(
                self.owner_hwnd,
                WM_LONG_CAPTURE_FINISHED,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }

    fn stop_auto_scroll(&mut self) {
        if self.auto_scrolling {
            self.auto_scrolling = false;
            self.auto_stall_ticks = 0;
            unsafe {
                let _ = KillTimer(self.panel_hwnd, AUTO_SCROLL_TIMER);
            }
        }
    }

    fn start_auto_scroll(&mut self) {
        let cx = (self.capture_rect.left + self.capture_rect.right) / 2;
        let cy = (self.capture_rect.top + self.capture_rect.bottom) / 2;
        unsafe {
            let _ = SetCursorPos(cx, cy);
        }
        self.auto_anchor = POINT { x: cx, y: cy };
        self.auto_scrolling = true;
        self.auto_stall_ticks = 0;
        self.status_hint = "自动滚动拼接中… 移动鼠标即可暂停".to_string();
        self.status_is_warn = false;
        unsafe {
            let _ = SetTimer(self.panel_hwnd, AUTO_SCROLL_TIMER, 230, None);
        }
        self.render_border();
        self.render_panel();
    }

    fn capture_and_stitch_once(&mut self) -> StitchOutcome {
        let w = (self.capture_rect.right - self.capture_rect.left).max(1);
        let h = (self.capture_rect.bottom - self.capture_rect.top).max(1);
        let Some(bgra) = capture_rect_bgra(self.capture_rect.left, self.capture_rect.top, w, h)
        else {
            return StitchOutcome::Unchanged;
        };
        let outcome = self.stitcher.push_frame(&bgra);
        match outcome {
            StitchOutcome::Appended { delta_px, .. } => {
                self.last_append_at = Instant::now();
                self.auto_stall_ticks = 0;
                self.status_is_warn = false;
                self.status_hint = if self.auto_scrolling {
                    format!("自动滚动拼接中 (+{} px)", delta_px)
                } else {
                    format!("已无缝拼接第 {} 段 (+{} px)", self.stitcher.stitch_count, delta_px)
                };
                self.preview_dirty = true;
                self.rebuild_preview_texture();
                self.render_panel();
            }
            StitchOutcome::ScrolledUp => {
                if !self.status_is_warn {
                    self.status_hint = "检测到向上滚动（已忽略，继续向下即可）".to_string();
                    self.render_panel();
                }
            }
            StitchOutcome::NoOverlap => {
                if !self.status_is_warn {
                    self.status_is_warn = true;
                    self.status_hint = "滚动过快未衔接，请稍微回滚一点".to_string();
                    self.render_panel();
                }
            }
            StitchOutcome::ReachedMaxHeight => {
                self.stop_auto_scroll();
                self.status_is_warn = true;
                self.status_hint = format!(
                    "已达最大高度 {} px，可直接保存/复制",
                    self.stitcher.max_height()
                );
                self.render_border();
                self.render_panel();
            }
            StitchOutcome::Unchanged => {}
        }
        outcome
    }

    fn on_poll_timer(&mut self) {
        if self.finished {
            return;
        }
        // Global zero-hook Esc cancel (rising edge)
        let esc_down = unsafe { (GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16 & 0x8000) != 0 };
        if esc_down && !self.prev_esc_down {
            self.finish_and_notify();
            return;
        }
        self.prev_esc_down = esc_down;

        // If user moves the mouse or clicks while auto-scrolling, pause immediately so we never fight the user!
        if self.auto_scrolling {
            let mut cur = POINT::default();
            let ldown = unsafe { (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0 };
            let rdown = unsafe { (GetAsyncKeyState(VK_RBUTTON.0 as i32) as u16 & 0x8000) != 0 };
            if ldown
                || rdown
                || (unsafe { GetCursorPos(&mut cur).is_ok() }
                    && ((cur.x - self.auto_anchor.x).abs() > 26
                        || (cur.y - self.auto_anchor.y).abs() > 26))
            {
                self.stop_auto_scroll();
                self.status_hint = "已暂停自动滚动 · 可手动微调或点完成".to_string();
                self.status_is_warn = false;
                self.render_border();
                self.render_panel();
            }
        }

        let _ = self.capture_and_stitch_once();
    }

    fn on_auto_scroll_timer(&mut self) {
        if !self.auto_scrolling || self.finished {
            return;
        }
        let outcome = self.capture_and_stitch_once();
        match outcome {
            StitchOutcome::Appended { .. } => {
                self.auto_stall_ticks = 0;
            }
            StitchOutcome::ReachedMaxHeight => {
                return;
            }
            _ => {
                self.auto_stall_ticks = self.auto_stall_ticks.saturating_add(1);
                if self.auto_stall_ticks >= 4 {
                    self.stop_auto_scroll();
                    self.status_hint = "已滚动到底部，点击「完成」或「保存」".to_string();
                    self.status_is_warn = false;
                    self.render_border();
                    self.render_panel();
                    return;
                }
            }
        }

        // Send smooth downward wheel notches scaled to the frame height (sweet spot: 2..=4 notches)
        let box_h = (self.capture_rect.bottom - self.capture_rect.top).max(120);
        let notches = (box_h / 260).clamp(2, 4);
        let wheel_delta = -(notches * 120);
        unsafe {
            let input = INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dwFlags: MOUSEEVENTF_WHEEL,
                        mouseData: wheel_delta as u32,
                        ..Default::default()
                    },
                },
            };
            let _ = SendInput(&[input], std::mem::size_of::<INPUT>() as i32);
        }
    }

    fn handle_button(&mut self, btn: PanelBtn) {
        if self.finished {
            return;
        }
        match btn {
            PanelBtn::ToggleAuto => {
                if self.auto_scrolling {
                    self.stop_auto_scroll();
                    self.status_hint = "已暂停自动滚动 · 可继续手动滚动".to_string();
                    self.status_is_warn = false;
                    self.render_border();
                    self.render_panel();
                } else {
                    self.start_auto_scroll();
                }
            }
            PanelBtn::Reset => {
                self.stop_auto_scroll();
                let w = (self.capture_rect.right - self.capture_rect.left).max(1);
                let h = (self.capture_rect.bottom - self.capture_rect.top).max(1);
                if let Some(fresh) = capture_rect_bgra(self.capture_rect.left, self.capture_rect.top, w, h) {
                    self.stitcher.reset(fresh);
                }
                self.preview_follow_bottom = true;
                self.preview_scroll_src_y = 0;
                self.status_hint = "已重置，从当前画面重新开始拼接".to_string();
                self.status_is_warn = false;
                self.preview_dirty = true;
                self.rebuild_preview_texture();
                self.render_border();
                self.render_panel();
            }
            PanelBtn::Copy => {
                let (w, h, bgra) = self.stitcher.take_final_bgra();
                let _ = image_codec::write_bgra_image_to_clipboard(w, h, &bgra);
                self.finish_and_notify();
            }
            PanelBtn::Save => {
                let (w, h, bgra) = self.stitcher.take_final_bgra();
                let ts = SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .map(|d| d.as_secs())
                    .unwrap_or(0);
                image_codec::save_bgra_png_dialog_async(w, h, bgra, format!("DeskPad_长截图_{}.png", ts));
                self.finish_and_notify();
            }
            PanelBtn::Pin => {
                let (w, h, bgra) = self.stitcher.take_final_bgra();
                self.pending_pin = Some(LongPinRequest {
                    width: w,
                    height: h,
                    bgra,
                    screen_x: self.capture_rect.left,
                    screen_y: self.capture_rect.top,
                });
                self.finish_and_notify();
            }
            PanelBtn::Cancel => {
                self.finish_and_notify();
            }
        }
    }

    fn preview_viewport_dip(&self) -> D2D_RECT_F {
        rect(12.0, 56.0, PANEL_W_DIP - 12.0, PANEL_H_DIP - 104.0)
    }

    fn rebuild_preview_texture(&mut self) {
        let vp = self.preview_viewport_dip();
        let scale = self.dpi / 96.0;
        let dst_w = ((vp.right - vp.left - 4.0) * scale).round().clamp(64.0, 420.0) as u32;
        let max_dh = ((vp.bottom - vp.top - 4.0) * scale).round().clamp(64.0, 640.0) as u32;
        let req_y = if self.preview_follow_bottom {
            usize::MAX
        } else {
            self.preview_scroll_src_y
        };
        let (px, actual_y, max_y) = self.stitcher.build_preview_pbgra(dst_w, max_dh, req_y);
        self.preview_scroll_src_y = actual_y;
        self.preview_max_scroll_src = max_y;
        if px.width == 0 || px.height == 0 {
            self.preview_size = (1, 1);
            self.preview_dirty = false;
            return;
        }
        self.preview_size = (px.width, px.height);
        self.panel_renderer.set_icon("long:preview", &px);
        self.preview_dirty = false;
    }

    fn render_border(&mut self) {
        if self.finished {
            return;
        }
        let bw = self.border_renderer.width_dip();
        let bh = self.border_renderer.height_dip();
        self.border_renderer.begin_transparent_overlay_frame();
        let col = if self.auto_scrolling {
            rgba(0.20, 0.86, 0.56, 0.96)
        } else {
            rgba(0.24, 0.68, 1.0, 0.96)
        };
        self.border_renderer.stroke_rect(
            rect(1.5, 1.5, bw - 1.5, bh - 1.5),
            2.6,
            col,
        );
        // Subtle outer glow rim
        self.border_renderer.stroke_rect(
            rect(0.5, 0.5, bw - 0.5, bh - 0.5),
            1.0,
            rgba(1.0, 1.0, 1.0, 0.35),
        );
        if self.border_renderer.end_frame() {
            let _ = unsafe {
                windows::Win32::Graphics::Gdi::InvalidateRect(self.border_hwnd, None, false)
            };
        }
    }

    fn render_panel(&mut self) {
        if self.finished {
            return;
        }
        if self.preview_dirty {
            self.rebuild_preview_texture();
        }
        self.btn_rects.clear();
        self.panel_renderer.begin_transparent_overlay_frame();

        // Outer glass rim
        self.panel_renderer.stroke_rr(
            rect(0.5, 0.5, PANEL_W_DIP - 0.5, PANEL_H_DIP - 0.5),
            8.0,
            1.0,
            rgba(1.0, 1.0, 1.0, 0.18),
        );

        // Header: Title + live dimensions badge
        self.panel_renderer.draw_text(
            "滚动长截图",
            &self.panel_renderer.fmt_body,
            rect(12.0, 10.0, 118.0, 30.0),
            rgba(1.0, 1.0, 1.0, 0.96),
        );
        let dims = format!("{} × {}", self.stitcher.width(), self.stitcher.total_height());
        self.panel_renderer.draw_text(
            &dims,
            &self.panel_renderer.fmt_body_right,
            rect(118.0, 10.0, PANEL_W_DIP - 12.0, 30.0),
            rgba(0.50, 0.84, 1.0, 0.96),
        );

        // Live status hint line
        let hint_col = if self.status_is_warn {
            rgba(1.0, 0.74, 0.30, 0.96)
        } else if self.auto_scrolling {
            rgba(0.36, 0.92, 0.64, 0.96)
        } else {
            rgba(0.84, 0.88, 0.96, 0.74)
        };
        self.panel_renderer.draw_text(
            &self.status_hint,
            &self.panel_renderer.fmt_small,
            rect(12.0, 31.0, PANEL_W_DIP - 12.0, 50.0),
            hint_col,
        );

        // Live preview viewport
        let vp = self.preview_viewport_dip();
        self.panel_renderer
            .fill_rr(vp, 8.0, rgba(0.0, 0.0, 0.0, 0.32));
        self.panel_renderer
            .stroke_rr(vp, 8.0, 1.0, rgba(1.0, 1.0, 1.0, 0.14));

        if let Some(bmp) = self.panel_renderer.get_icon("long:preview") {
            let scale = self.dpi / 96.0;
            let pw_dip = (self.preview_size.0 as f32 / scale).min(vp.right - vp.left - 4.0);
            let ph_dip = (self.preview_size.1 as f32 / scale).min(vp.bottom - vp.top - 4.0);
            let ix = vp.left + ((vp.right - vp.left) - pw_dip) * 0.5;
            let iy = vp.top + 2.0;
            self.panel_renderer
                .draw_bitmap(bmp, rect(ix, iy, ix + pw_dip, iy + ph_dip), 1.0);
        }

        // Scrollbar indicator inside preview viewport when stitched image exceeds viewport
        if self.preview_max_scroll_src > 0 {
            let track_h = (vp.bottom - vp.top - 12.0).max(20.0);
            let total_h = self.stitcher.total_height().max(1) as f32;
            let vis_frac = ((total_h - self.preview_max_scroll_src as f32) / total_h).clamp(0.10, 0.92);
            let thumb_h = (track_h * vis_frac).max(18.0);
            let pos_frac = self.preview_scroll_src_y as f32 / self.preview_max_scroll_src as f32;
            let ty = vp.top + 6.0 + (track_h - thumb_h) * pos_frac;
            self.panel_renderer.fill_rr(
                rect(vp.right - 6.0, ty, vp.right - 2.5, ty + thumb_h),
                1.75,
                rgba(1.0, 1.0, 1.0, 0.42),
            );
        }

        // Action Buttons Row 1: [自动滚动 / 暂停滚动] + [重置]
        let r1_y = vp.bottom + 10.0;
        let r1_h = 30.0;
        let auto_r = rect(12.0, r1_y, PANEL_W_DIP - 74.0, r1_y + r1_h);
        let reset_r = rect(PANEL_W_DIP - 68.0, r1_y, PANEL_W_DIP - 12.0, r1_y + r1_h);
        self.btn_rects.push((PanelBtn::ToggleAuto, auto_r));
        self.btn_rects.push((PanelBtn::Reset, reset_r));

        let auto_hov = self.hovered_btn == Some(PanelBtn::ToggleAuto);
        let auto_bg = if self.auto_scrolling {
            rgba(0.16, 0.72, 0.46, if auto_hov { 0.96 } else { 0.86 })
        } else {
            rgba(1.0, 1.0, 1.0, if auto_hov { 0.20 } else { 0.12 })
        };
        self.draw_btn(
            auto_r,
            if self.auto_scrolling { "暂停自动滚动" } else { "自动滚动" },
            auto_bg,
            rgba(1.0, 1.0, 1.0, 0.96),
        );
        let rst_hov = self.hovered_btn == Some(PanelBtn::Reset);
        self.draw_btn(
            reset_r,
            "重置",
            rgba(1.0, 1.0, 1.0, if rst_hov { 0.20 } else { 0.11 }),
            rgba(1.0, 1.0, 1.0, 0.88),
        );

        // Action Buttons Row 2: [贴图] [保存] [✕] [完成]
        let r2_y = r1_y + r1_h + 8.0;
        let r2_h = 32.0;
        let gap = 6.0;
        let cancel_w = 34.0;
        let ok_w = 60.0;
        let sub_w = ((PANEL_W_DIP - 24.0) - cancel_w - ok_w - gap * 3.0) * 0.5;
        let pin_r = rect(12.0, r2_y, 12.0 + sub_w, r2_y + r2_h);
        let save_r = rect(pin_r.right + gap, r2_y, pin_r.right + gap + sub_w, r2_y + r2_h);
        let cancel_r = rect(save_r.right + gap, r2_y, save_r.right + gap + cancel_w, r2_y + r2_h);
        let copy_r = rect(cancel_r.right + gap, r2_y, PANEL_W_DIP - 12.0, r2_y + r2_h);

        self.btn_rects.push((PanelBtn::Pin, pin_r));
        self.btn_rects.push((PanelBtn::Save, save_r));
        self.btn_rects.push((PanelBtn::Cancel, cancel_r));
        self.btn_rects.push((PanelBtn::Copy, copy_r));

        self.draw_btn(
            pin_r,
            "贴图",
            rgba(1.0, 1.0, 1.0, if self.hovered_btn == Some(PanelBtn::Pin) { 0.20 } else { 0.11 }),
            rgba(1.0, 1.0, 1.0, 0.92),
        );
        self.draw_btn(
            save_r,
            "保存",
            rgba(1.0, 1.0, 1.0, if self.hovered_btn == Some(PanelBtn::Save) { 0.20 } else { 0.11 }),
            rgba(1.0, 1.0, 1.0, 0.92),
        );
        let can_hov = self.hovered_btn == Some(PanelBtn::Cancel);
        self.draw_btn(
            cancel_r,
            "✕",
            if can_hov {
                rgba(0.90, 0.26, 0.28, 0.85)
            } else {
                rgba(1.0, 1.0, 1.0, 0.10)
            },
            rgba(1.0, 1.0, 1.0, 0.95),
        );
        let copy_hov = self.hovered_btn == Some(PanelBtn::Copy);
        self.draw_btn(
            copy_r,
            "完成",
            rgba(0.16, 0.64, 0.96, if copy_hov { 0.98 } else { 0.88 }),
            rgba(1.0, 1.0, 1.0, 0.98),
        );

        // Micro footer hint
        self.panel_renderer.draw_text(
            "滚轮预览长图 · Esc 取消",
            &self.panel_renderer.fmt_small_center,
            rect(10.0, r2_y + r2_h + 4.0, PANEL_W_DIP - 10.0, PANEL_H_DIP - 4.0),
            rgba(1.0, 1.0, 1.0, 0.44),
        );

        if self.panel_renderer.end_frame() {
            apply_panel_acrylic(self.panel_hwnd);
            self.preview_dirty = true;
            self.rebuild_preview_texture();
            let _ = unsafe {
                windows::Win32::Graphics::Gdi::InvalidateRect(self.panel_hwnd, None, false)
            };
        }
    }

    fn draw_btn(&self, r: D2D_RECT_F, label: &str, bg: D2D1_COLOR_F, fg: D2D1_COLOR_F) {
        self.panel_renderer.fill_rr(r, 7.5, bg);
        self.panel_renderer
            .stroke_rr(r, 7.5, 1.0, rgba(1.0, 1.0, 1.0, 0.14));
        self.panel_renderer
            .draw_text(label, &self.panel_renderer.fmt_small_center, r, fg);
    }

    fn hit_btn(&self, x: f32, y: f32) -> Option<PanelBtn> {
        self.btn_rects
            .iter()
            .find(|(_, r)| point_in_rect(x, y, *r))
            .map(|(b, _)| *b)
    }

    fn on_preview_wheel(&mut self, delta: i16) {
        if self.finished || self.preview_max_scroll_src == 0 {
            return;
        }
        let step = (self.stitcher.total_height() / 10).clamp(60, 480);
        if delta > 0 {
            self.preview_follow_bottom = false;
            self.preview_scroll_src_y = self.preview_scroll_src_y.saturating_sub(step);
        } else {
            let next = (self.preview_scroll_src_y + step).min(self.preview_max_scroll_src);
            self.preview_scroll_src_y = next;
            if next >= self.preview_max_scroll_src {
                self.preview_follow_bottom = true;
            }
        }
        self.preview_dirty = true;
        self.rebuild_preview_texture();
        self.render_panel();
    }
}

unsafe extern "system" fn long_border_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_CLOSE | WM_DESTROY => return LRESULT(0),
        WM_PAINT => {
            if let Some(rc) = crate::core::win32_util::clone_wnd_rc::<LongCaptureSessionInner>(hwnd) {
                if let Ok(mut s) = rc.try_borrow_mut() {
                    let _ = ValidateRect(hwnd, None);
                    s.render_border();
                    return LRESULT(0);
                }
            }
        }
        _ => {}
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

unsafe extern "system" fn long_panel_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_CLOSE | WM_DESTROY => return LRESULT(0),
        WM_PAINT
        | WM_DWMCOMPOSITIONCHANGED
        | WM_TIMER
        | WM_MOUSEMOVE
        | WM_LBUTTONUP
        | WM_MOUSEWHEEL
        | WM_SETCURSOR => {}
        _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
    }

    if let Some(rc) = crate::core::win32_util::clone_wnd_rc::<LongCaptureSessionInner>(hwnd) {
        let Ok(mut s) = rc.try_borrow_mut() else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        match msg {
            WM_PAINT => {
                let _ = ValidateRect(hwnd, None);
                if !s.finished {
                    s.render_panel();
                }
                return LRESULT(0);
            }
            WM_DWMCOMPOSITIONCHANGED => {
                drop(s);
                apply_panel_acrylic(hwnd);
                return LRESULT(0);
            }
            WM_TIMER => {
                if wparam.0 == CAPTURE_POLL_TIMER {
                    s.on_poll_timer();
                } else if wparam.0 == AUTO_SCROLL_TIMER {
                    s.on_auto_scroll_timer();
                }
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                if s.finished {
                    return LRESULT(0);
                }
                let scale = 96.0 / s.dpi;
                let x = ((lparam.0 & 0xFFFF) as i16 as f32) * scale;
                let y = (((lparam.0 >> 16) & 0xFFFF) as i16 as f32) * scale;
                let hb = s.hit_btn(x, y);
                if hb != s.hovered_btn {
                    s.hovered_btn = hb;
                    s.render_panel();
                }
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                if s.finished {
                    return LRESULT(0);
                }
                let scale = 96.0 / s.dpi;
                let x = ((lparam.0 & 0xFFFF) as i16 as f32) * scale;
                let y = (((lparam.0 >> 16) & 0xFFFF) as i16 as f32) * scale;
                if let Some(btn) = s.hit_btn(x, y) {
                    s.handle_button(btn);
                }
                return LRESULT(0);
            }
            WM_MOUSEWHEEL => {
                if s.finished {
                    return LRESULT(0);
                }
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
                s.on_preview_wheel(delta);
                return LRESULT(0);
            }
            WM_SETCURSOR => {
                let cid = if s.hovered_btn.is_some() {
                    IDC_HAND
                } else {
                    IDC_ARROW
                };
                if let Ok(h) = LoadCursorW(None, cid) {
                    SetCursor(h);
                }
                return LRESULT(1);
            }
            WM_CLOSE | WM_DESTROY => return LRESULT(0),
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn choose_panel_position(
    capture_rect: RECT,
    mon_rect: RECT,
    pw: i32,
    ph: i32,
    gap: i32,
) -> (i32, i32) {
    let min_x = mon_rect.left + 8;
    let max_x = (mon_rect.right - pw - 8).max(min_x);
    let min_y = mon_rect.top + 38;
    let max_y = (mon_rect.bottom - ph - 8).max(min_y);

    // Prefer right side of capture box, then left side, then anchored near right monitor edge
    let x = if capture_rect.right + gap + pw <= mon_rect.right - 6 {
        capture_rect.right + gap
    } else if capture_rect.left - gap - pw >= mon_rect.left + 6 {
        capture_rect.left - gap - pw
    } else {
        max_x
    };
    let y = capture_rect.top.clamp(min_y, max_y);
    (x.clamp(min_x, max_x), y)
}

fn capture_rect_bgra(x: i32, y: i32, w: i32, h: i32) -> Option<Vec<u8>> {
    if w <= 0 || h <= 0 {
        return None;
    }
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
        let hbmp = CreateCompatibleBitmap(screen_dc, w, h);
        if hbmp.is_invalid() {
            let _ = DeleteDC(mem_dc);
            ReleaseDC(None, screen_dc);
            return None;
        }
        let old = SelectObject(mem_dc, hbmp);
        let ok = BitBlt(mem_dc, 0, 0, w, h, screen_dc, x, y, SRCCOPY | CAPTUREBLT).is_ok();
        SelectObject(mem_dc, old);

        let out = if ok {
            let mut buf = vec![0u8; (w as usize) * (h as usize) * 4];
            let mut bi = BITMAPINFO {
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
            if GetDIBits(
                mem_dc,
                hbmp,
                0,
                h as u32,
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
        out
    }
}

fn monitor_info_at_point(pt: POINT) -> (RECT, f32) {
    unsafe {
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

fn apply_panel_acrylic(hwnd: HWND) {
    unsafe {
        let dark: i32 = 1;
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
        let margins = MARGINS {
            cxLeftWidth: -1,
            cxRightWidth: -1,
            cyTopHeight: -1,
            cyBottomHeight: -1,
        };
        let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
    }
    let _ = crate::core::win32_util::set_window_accent_policy(hwnd, 4, 2, 0xD218_1C24);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Synthesizes a realistic tall textured document (cards, text-like bars, distinct row colors)
    /// so stitching accuracy can be verified down to the exact single pixel.
    fn make_synthetic_document(w: usize, total_h: usize) -> Vec<u8> {
        let mut doc = vec![0u8; w * total_h * 4];
        for y in 0..total_h {
            // Distinct deterministic pattern per row so every vertical position has real text-like texture
            let card_id = y / 36;
            let in_card = y % 36;
            for x in 0..w {
                let off = (y * w + x) * 4;
                let (r, g, b) = if in_card == 0 || in_card == 35 {
                    (210u8, 214u8, 224u8)
                } else if in_card >= 8 && in_card <= 16 && x > 24 && x < 60 + ((card_id * 37) % (w.saturating_sub(90).max(1))) {
                    // Simulated heading glyph bars
                    let pulse = (((x + card_id * 7) / 5) % 2 == 0) as u8;
                    if pulse == 1 { (36, 44, 62) } else { (246, 248, 252) }
                } else if in_card >= 22 && in_card <= 28 && x > 24 && x < 48 + ((card_id * 53 + 19) % (w.saturating_sub(80).max(1))) {
                    let pulse = (((x * 3 + card_id * 11) / 4) % 2 == 0) as u8;
                    if pulse == 1 { (92, 102, 124) } else { (246, 248, 252) }
                } else {
                    (
                        242u8.wrapping_sub((card_id % 5) as u8 * 3),
                        245u8.wrapping_sub((card_id % 3) as u8 * 2),
                        250u8,
                    )
                };
                doc[off] = b;
                doc[off + 1] = g;
                doc[off + 2] = r;
                doc[off + 3] = 255;
            }
        }
        doc
    }

    fn slice_viewport(
        doc: &[u8],
        w: usize,
        scroll_y: usize,
        view_h: usize,
        sticky_hdr_h: usize,
        sticky_ftr_h: usize,
        scrollbar_thumb_y: Option<usize>,
    ) -> Vec<u8> {
        let stride = w * 4;
        let mut frame = vec![0u8; view_h * stride];
        let body_h = view_h - sticky_hdr_h - sticky_ftr_h;

        // Optional fixed sticky header (with text-like logo + bottom divider)
        for y in 0..sticky_hdr_h {
            for x in 0..w {
                let o = y * stride + x * 4;
                let (r, g, b) = if y == sticky_hdr_h - 1 {
                    (180, 184, 194)
                } else if y >= 12 && y <= 24 && x >= 16 && x <= 140 && ((x / 6) % 2 == 0) {
                    (40, 110, 230)
                } else {
                    (250, 251, 254)
                };
                frame[o] = b;
                frame[o + 1] = g;
                frame[o + 2] = r;
                frame[o + 3] = 255;
            }
        }

        // Scrollable body
        for y in 0..body_h {
            let src_y = scroll_y + y;
            let dst_off = (sticky_hdr_h + y) * stride;
            let src_off = src_y * stride;
            frame[dst_off..dst_off + stride].copy_from_slice(&doc[src_off..src_off + stride]);
        }

        // Optional fixed sticky footer (with top border + input bar)
        for fy in 0..sticky_ftr_h {
            let y = view_h - sticky_ftr_h + fy;
            for x in 0..w {
                let o = y * stride + x * 4;
                let (r, g, b) = if fy == 0 {
                    (185, 190, 200)
                } else if fy >= 10 && fy <= 26 && x >= 20 && x <= 180 && ((x / 8) % 2 == 0) {
                    (64, 72, 88)
                } else {
                    (244, 246, 250)
                };
                frame[o] = b;
                frame[o + 1] = g;
                frame[o + 2] = r;
                frame[o + 3] = 255;
            }
        }

        // Optional moving scrollbar thumb inside right 14px margin
        if let Some(thumb_y) = scrollbar_thumb_y {
            for y in thumb_y..(thumb_y + 42).min(view_h) {
                for x in (w - 12)..(w - 3) {
                    let o = y * stride + x * 4;
                    frame[o] = 120;
                    frame[o + 1] = 120;
                    frame[o + 2] = 120;
                    frame[o + 3] = 255;
                }
            }
        }

        frame
    }

    #[test]
    fn stitches_plain_scroll_with_exact_pixel_seams_and_ignores_scrollbar() {
        let w = 320;
        let view_h = 300;
        let doc = make_synthetic_document(w, 1100);

        let f0 = slice_viewport(&doc, w, 0, view_h, 0, 0, Some(10));
        let mut st = LongStitcher::new(w as u32, view_h as u32, f0).unwrap();

        // Duplicate frame -> Unchanged
        let f0_dup = slice_viewport(&doc, w, 0, view_h, 0, 0, Some(10));
        assert_eq!(st.push_frame(&f0_dup), StitchOutcome::Unchanged);

        // Scroll down 110px (with scrollbar thumb moving!)
        let f1 = slice_viewport(&doc, w, 110, view_h, 0, 0, Some(65));
        assert_eq!(
            st.push_frame(&f1),
            StitchOutcome::Appended {
                delta_px: 110,
                total_height: 410
            }
        );

        // Scroll down 195px (65% big jump)
        let f2 = slice_viewport(&doc, w, 305, view_h, 0, 0, Some(140));
        assert_eq!(
            st.push_frame(&f2),
            StitchOutcome::Appended {
                delta_px: 195,
                total_height: 605
            }
        );

        // Accidental upward scroll back to 220 -> ignored cleanly as ScrolledUp!
        let f_up = slice_viewport(&doc, w, 220, view_h, 0, 0, Some(110));
        assert_eq!(st.push_frame(&f_up), StitchOutcome::ScrolledUp);
        assert_eq!(st.total_height(), 605);

        // Continue scrolling downward past 305 -> seamlessly resumes!
        let f3 = slice_viewport(&doc, w, 460, view_h, 0, 0, Some(200));
        assert_eq!(
            st.push_frame(&f3),
            StitchOutcome::Appended {
                delta_px: 155,
                total_height: 760
            }
        );

        let (fw, fh, final_bgra) = st.build_final_bgra();
        assert_eq!((fw, fh), (w as u32, 760));
        // Verify interior pixels (excluding right scrollbar strip) match the ground-truth document 100%!
        for y in 0..760 {
            for x in 0..(w - 18) {
                let o = (y * w + x) * 4;
                assert_eq!(
                    &final_bgra[o..o + 3],
                    &doc[o..o + 3],
                    "pixel mismatch at ({}, {})",
                    x,
                    y
                );
            }
        }
    }

    #[test]
    fn deduplicates_sticky_header_and_sticky_footer_cleanly() {
        let w = 320;
        let view_h = 360;
        let hdr = 44;
        let ftr = 36;
        let doc = make_synthetic_document(w, 1200);

        let f0 = slice_viewport(&doc, w, 0, view_h, hdr, ftr, None);
        let mut st = LongStitcher::new(w as u32, view_h as u32, f0).unwrap();

        let f1 = slice_viewport(&doc, w, 130, view_h, hdr, ftr, None);
        assert_eq!(
            st.push_frame(&f1),
            StitchOutcome::Appended {
                delta_px: 130,
                total_height: view_h + 130
            }
        );

        let f2 = slice_viewport(&doc, w, 275, view_h, hdr, ftr, None);
        assert_eq!(
            st.push_frame(&f2),
            StitchOutcome::Appended {
                delta_px: 145,
                total_height: view_h + 275
            }
        );

        let (_, fh, final_bgra) = st.build_final_bgra();
        assert_eq!(fh as usize, view_h + 275);
        // Body rows `[hdr .. hdr + (view_h - hdr - ftr) + 275]` must match ground-truth document with ZERO duplicated footer!
        let expected_body_h = (view_h - hdr - ftr) + 275;
        for by in 0..expected_body_h {
            let fy = hdr + by;
            let o_out = (fy * w + 40) * 4;
            let o_doc = (by * w + 40) * 4;
            assert_eq!(
                &final_bgra[o_out..o_out + 3],
                &doc[o_doc..o_doc + 3],
                "sticky body mismatch at y={}",
                fy
            );
        }
    }

    #[test]
    fn rejects_non_overlapping_fast_jump_without_corrupting_canvas() {
        let w = 280;
        let view_h = 240;
        let doc = make_synthetic_document(w, 1000);
        let f0 = slice_viewport(&doc, w, 0, view_h, 0, 0, None);
        let mut st = LongStitcher::new(w as u32, view_h as u32, f0).unwrap();

        // Jump 500px (> 2x frame height, zero overlap) -> must NOT corrupt canvas!
        let f_far = slice_viewport(&doc, w, 500, view_h, 0, 0, None);
        assert_eq!(st.push_frame(&f_far), StitchOutcome::NoOverlap);
        assert_eq!(st.total_height(), view_h);
    }

    #[test]
    fn blank_margins_are_not_misclassified_as_sticky_chrome() {
        let w = 240;
        let h = 240;
        let mut prev = vec![255u8; w * h * 4];
        let mut curr = vec![255u8; w * h * 4];
        // Put textured content in middle rows 60..140 in prev, shifted up to 30..110 in curr
        for y in 60..140 {
            for x in 20..200 {
                let v = if ((x + y * 3) / 7) % 2 == 0 { 40 } else { 255 };
                let o1 = (y * w + x) * 4;
                let o2 = ((y - 30) * w + x) * 4;
                prev[o1..o1 + 3].copy_from_slice(&[v, v, v]);
                curr[o2..o2 + 3].copy_from_slice(&[v, v, v]);
            }
        }
        let (ps, pt) = compute_row_signatures(&prev, w, h);
        let (cs, ct) = compute_row_signatures(&curr, w, h);
        let (st_top, st_bot) = detect_static_bands(&ps, &pt, &cs, &ct);
        assert_eq!(st_top, 0);
        assert_eq!(st_bot, 0);
    }

    #[test]
    fn enforces_byte_budget_sticky_height_cap_and_zero_copy_take() {
        // 1. Wide 4K canvas must be capped by the 256 MiB byte budget instead of raw 24,000 rows!
        let wide_w = 3840usize;
        let first_h = 32usize;
        let f_wide = vec![0x80u8; wide_w * first_h * 4];
        let st_wide = LongStitcher::new(wide_w as u32, first_h as u32, f_wide).unwrap();
        assert!(
            st_wide.max_height <= DEFAULT_MAX_CANVAS_BYTES / (wide_w * 4),
            "4K stitcher max_height {} exceeded 256 MiB budget",
            st_wide.max_height
        );

        // 2. Tight max_height with sticky footer must stop cleanly at MaxHeightReached and take_final_bgra consumes canvas!
        let w = 240;
        let view_h = 260;
        let doc = make_synthetic_document(w, 1000);
        let f0 = slice_viewport(&doc, w, 0, view_h, 30, 30, None);
        let mut st = LongStitcher::with_max_height(w as u32, view_h as u32, f0, 340).unwrap();
        let f1 = slice_viewport(&doc, w, 120, view_h, 30, 30, None);
        assert_eq!(st.push_frame(&f1), StitchOutcome::ReachedMaxHeight);
        let (fw, fh, buf) = st.take_final_bgra();
        assert_eq!((fw, fh), (w as u32, view_h as u32));
        assert_eq!(buf.len(), w * view_h * 4);

        // Regression H-11: preview build AFTER consuming take_final_bgra() must never panic!
        assert_eq!(st.total_height(), 0);
        let (preview, start_y, max_y) = st.build_preview_pbgra(200, 300, 0);
        assert_eq!((preview.width, preview.height, start_y, max_y), (0, 0, 0, 0));
        assert!(preview.bgra.is_empty());
        assert_eq!(st.max_height(), 340);
    }
}
