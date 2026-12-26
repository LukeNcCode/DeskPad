use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{GENERIC_READ, RECT};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeFant, WICBitmapPaletteTypeCustom,
    WICDecodeMetadataCacheOnDemand, WICRect,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED,
};
use windows::Win32::UI::Shell::{DesktopWallpaper, IDesktopWallpaper};
use windows::Win32::UI::WindowsAndMessaging::{
    SystemParametersInfoW, SPI_GETDESKWALLPAPER, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
};

/// Decoded 1/4-resolution premultiplied BGRA desktop wallpaper ready for a single GPU blur bake.
#[derive(Debug, Clone)]
pub struct WallpaperPreview {
    /// Deterministic cache key (`path + mtime + len + bg_color + target_w + target_h`).
    pub key: String,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Computes the target 1/4-res dimensions for Launchpad's cached wallpaper blur surface.
pub fn target_wallpaper_size(mon_w_px: u32, mon_h_px: u32) -> (u32, u32) {
    let w = (mon_w_px / 4).clamp(240, 960);
    let h = (mon_h_px / 4).clamp(160, 600);
    (w, h)
}

/// Queries Windows for the current monitor's desktop wallpaper (supporting single images,
/// multi-monitor distinct wallpapers, Slideshow, Windows Spotlight, and solid colors) and
/// decodes + aspect-fill scales it on a worker thread via native Windows WIC into a lightweight
/// 1/4-res premultiplied BGRA buffer (~1 MB on 2560x1600).
///
/// If `existing_key` already matches the current wallpaper signature, returns `None` immediately
/// without decoding any image bytes!
pub fn load_monitor_wallpaper_if_changed(
    mon_rect: RECT,
    mon_w_px: u32,
    mon_h_px: u32,
    existing_key: Option<&str>,
) -> Option<WallpaperPreview> {
    let (dst_w, dst_h) = target_wallpaper_size(mon_w_px, mon_h_px);

    // Worker threads must initialize COM for `IDesktopWallpaper` and `IWICImagingFactory`
    let com_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
    let result = load_wallpaper_inner(mon_rect, dst_w, dst_h, existing_key);
    if com_ok {
        unsafe {
            CoUninitialize();
        }
    }
    result
}

/// Builds a sleek, immediate dark gradient placeholder matching `dst_w × dst_h` so Launchpad has
/// a polished blurred backdrop even if summoned before the background WIC decode finishes.
pub fn synthesize_gradient_wallpaper(dst_w: u32, dst_h: u32, colorref: u32) -> WallpaperPreview {
    let w = dst_w.max(32);
    let h = dst_h.max(32);
    // Windows COLORREF is 0x00BBGGRR
    let base_r = (colorref & 0xFF) as f32 / 255.0;
    let base_g = ((colorref >> 8) & 0xFF) as f32 / 255.0;
    let base_b = ((colorref >> 16) & 0xFF) as f32 / 255.0;
    // Blend gently toward deep macOS slate so pure black or neon colors still look classy
    let r0 = (base_r * 0.45 + 0.08).clamp(0.05, 0.42);
    let g0 = (base_g * 0.45 + 0.11).clamp(0.07, 0.46);
    let b0 = (base_b * 0.45 + 0.18).clamp(0.11, 0.56);

    let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
    let inv_w = 1.0 / (w as f32).max(1.0);
    let inv_h = 1.0 / (h as f32).max(1.0);
    for y in 0..h {
        let ny = y as f32 * inv_h;
        for x in 0..w {
            let nx = x as f32 * inv_w;
            let dx = nx - 0.5;
            let dy = ny - 0.36;
            let glow = (1.0 - (dx * dx * 1.4 + dy * dy * 1.8).sqrt()).clamp(0.0, 1.0);
            let boost = 0.72 + 0.48 * glow * glow;
            let r = (r0 * boost * 255.0).clamp(0.0, 255.0) as u8;
            let g = (g0 * boost * 255.0).clamp(0.0, 255.0) as u8;
            let b = (b0 * boost * 255.0).clamp(0.0, 255.0) as u8;
            let idx = ((y * w + x) as usize) * 4;
            bgra[idx] = b;
            bgra[idx + 1] = g;
            bgra[idx + 2] = r;
            bgra[idx + 3] = 255;
        }
    }
    WallpaperPreview {
        key: format!("solid:{:06x}:{}x{}", colorref & 0x00FF_FFFF, w, h),
        width: w,
        height: h,
        bgra,
    }
}

fn load_wallpaper_inner(
    mon_rect: RECT,
    dst_w: u32,
    dst_h: u32,
    existing_key: Option<&str>,
) -> Option<WallpaperPreview> {
    let (mut path, bg_color) = query_desktop_wallpaper_for_monitor(mon_rect);

    // Fallbacks if IDesktopWallpaper returned empty path (e.g. Slideshow / TranscodedWallpaper)
    if path.as_ref().map(|p| !p.is_file()).unwrap_or(true) {
        path = query_spi_wallpaper_path()
            .filter(|p| p.is_file())
            .or_else(|| transcoded_wallpaper_path().filter(|p| p.is_file()));
    }

    let key = build_wallpaper_cache_key(path.as_deref(), bg_color, dst_w, dst_h);
    if existing_key == Some(key.as_str()) {
        return None;
    }

    if let Some(ref img_path) = path {
        if let Some(bgra) = decode_wallpaper_wic(img_path, dst_w, dst_h) {
            return Some(WallpaperPreview {
                key,
                width: dst_w,
                height: dst_h,
                bgra,
            });
        }
    }

    // Fallback: TranscodedWallpaper if original file failed decode
    if let Some(transcoded) = transcoded_wallpaper_path().filter(|p| p.is_file()) {
        if path.as_deref() != Some(transcoded.as_path()) {
            if let Some(bgra) = decode_wallpaper_wic(&transcoded, dst_w, dst_h) {
                return Some(WallpaperPreview {
                    key,
                    width: dst_w,
                    height: dst_h,
                    bgra,
                });
            }
        }
    }

    // Solid color / graceful fallback
    let mut grad = synthesize_gradient_wallpaper(dst_w, dst_h, bg_color);
    grad.key = key;
    Some(grad)
}

fn build_wallpaper_cache_key(
    path: Option<&Path>,
    bg_color: u32,
    dst_w: u32,
    dst_h: u32,
) -> String {
    match path {
        Some(p) => {
            let (len, mtime_ms) = std::fs::metadata(p)
                .ok()
                .map(|m| {
                    let ms = m
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map(|d| d.as_millis())
                        .unwrap_or(0);
                    (m.len(), ms)
                })
                .unwrap_or((0, 0));
            format!(
                "img:{}|{}|{}|{:06x}|{}x{}",
                p.to_string_lossy().to_lowercase(),
                len,
                mtime_ms,
                bg_color & 0x00FF_FFFF,
                dst_w,
                dst_h
            )
        }
        None => format!("solid:{:06x}:{}x{}", bg_color & 0x00FF_FFFF, dst_w, dst_h),
    }
}

fn query_desktop_wallpaper_for_monitor(mon_rect: RECT) -> (Option<PathBuf>, u32) {
    let default_bg = 0x0024_1812u32; // subtle deep slate COLORREF fallback
    unsafe {
        let Ok(dw): windows::core::Result<IDesktopWallpaper> =
            CoCreateInstance(&DesktopWallpaper, None, CLSCTX_ALL)
        else {
            return (None, default_bg);
        };

        let bg_color = dw.GetBackgroundColor().map(|c| c.0).unwrap_or(default_bg);
        let target_cx = ((mon_rect.left as i64) + (mon_rect.right as i64)) / 2;
        let target_cy = ((mon_rect.top as i64) + (mon_rect.bottom as i64)) / 2;

        let count = dw.GetMonitorDevicePathCount().unwrap_or(0);
        let mut best_path: Option<PathBuf> = None;
        let mut best_dist = i64::MAX;

        for i in 0..count {
            let Ok(mon_id) = dw.GetMonitorDevicePathAt(i) else {
                continue;
            };
            let dist = if let Ok(rc) = dw.GetMonitorRECT(PCWSTR(mon_id.0)) {
                let cx = ((rc.left as i64) + (rc.right as i64)) / 2;
                let cy = ((rc.top as i64) + (rc.bottom as i64)) / 2;
                (cx - target_cx).abs() + (cy - target_cy).abs()
            } else {
                i64::MAX / 2
            };
            if dist < best_dist {
                if let Ok(wp) = dw.GetWallpaper(PCWSTR(mon_id.0)) {
                    let s = pwstr_to_string(wp);
                    CoTaskMemFree(Some(wp.0 as *const _));
                    if !s.is_empty() {
                        best_dist = dist;
                        best_path = Some(PathBuf::from(s));
                    }
                }
            }
            CoTaskMemFree(Some(mon_id.0 as *const _));
        }

        // If per-monitor query yielded nothing, try NULL monitor ID (global wallpaper)
        if best_path.is_none() {
            if let Ok(wp) = dw.GetWallpaper(PCWSTR::null()) {
                let s = pwstr_to_string(wp);
                CoTaskMemFree(Some(wp.0 as *const _));
                if !s.is_empty() {
                    best_path = Some(PathBuf::from(s));
                }
            }
        }

        (best_path, bg_color)
    }
}

fn query_spi_wallpaper_path() -> Option<PathBuf> {
    let mut buf = [0u16; 520];
    let ok = unsafe {
        SystemParametersInfoW(
            SPI_GETDESKWALLPAPER,
            buf.len() as u32,
            Some(buf.as_mut_ptr() as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
        .is_ok()
    };
    if !ok {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let s = String::from_utf16_lossy(&buf[..len]).trim().to_string();
    if s.is_empty() {
        None
    } else {
        Some(PathBuf::from(s))
    }
}

fn transcoded_wallpaper_path() -> Option<PathBuf> {
    let appdata = std::env::var_os("APPDATA")?;
    Some(
        PathBuf::from(appdata)
            .join("Microsoft")
            .join("Windows")
            .join("Themes")
            .join("TranscodedWallpaper"),
    )
}

unsafe fn pwstr_to_string(pw: PWSTR) -> String {
    if pw.0.is_null() {
        return String::new();
    }
    let mut len = 0usize;
    while *pw.0.add(len) != 0 && len < 1024 {
        len += 1;
    }
    String::from_utf16_lossy(std::slice::from_raw_parts(pw.0, len))
}

/// Computes an aspect-fill (cover) crop rectangle inside `(src_w, src_h)` matching `(dst_w, dst_h)`.
pub fn compute_cover_crop(src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> (i32, i32, i32, i32) {
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return (0, 0, src_w.max(1) as i32, src_h.max(1) as i32);
    }
    let src_aspect = src_w as f64 / src_h as f64;
    let dst_aspect = dst_w as f64 / dst_h as f64;
    if src_aspect > dst_aspect {
        // Source is wider than monitor -> crop left & right evenly
        let crop_w = ((src_h as f64 * dst_aspect).round() as u32).clamp(1, src_w);
        let x = ((src_w - crop_w) / 2) as i32;
        (x, 0, crop_w as i32, src_h as i32)
    } else {
        // Source is taller than monitor -> crop top & bottom evenly
        let crop_h = ((src_w as f64 / dst_aspect).round() as u32).clamp(1, src_h);
        let y = ((src_h - crop_h) / 2) as i32;
        (0, y, src_w as i32, crop_h as i32)
    }
}

fn decode_wallpaper_wic(path: &Path, dst_w: u32, dst_h: u32) -> Option<Vec<u8>> {
    let wide: Vec<u16> = OsStr::new(path.as_os_str())
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let decoder = factory
            .CreateDecoderFromFilename(
                PCWSTR(wide.as_ptr()),
                None,
                GENERIC_READ,
                WICDecodeMetadataCacheOnDemand,
            )
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let mut src_w = 0u32;
        let mut src_h = 0u32;
        frame.GetSize(&mut src_w, &mut src_h).ok()?;
        if src_w == 0 || src_h == 0 {
            return None;
        }

        let (cx, cy, cw, ch) = compute_cover_crop(src_w, src_h, dst_w, dst_h);
        let clipper = factory.CreateBitmapClipper().ok()?;
        let clip_rect = WICRect {
            X: cx,
            Y: cy,
            Width: cw,
            Height: ch,
        };
        clipper.Initialize(&frame, &clip_rect).ok()?;

        let scaler = factory.CreateBitmapScaler().ok()?;
        scaler
            .Initialize(&clipper, dst_w, dst_h, WICBitmapInterpolationModeFant)
            .ok()?;

        let converter = factory.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &scaler,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;

        let stride = dst_w.saturating_mul(4);
        let byte_len = (stride as usize).saturating_mul(dst_h as usize);
        let mut bgra = vec![0u8; byte_len];
        converter
            .CopyPixels(std::ptr::null(), stride, &mut bgra)
            .ok()?;
        Some(bgra)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_crop_preserves_target_aspect_ratio() {
        // 16:9 image cropped for 16:10 monitor (2560x1600 -> 640x400)
        let (x, y, w, h) = compute_cover_crop(3840, 2160, 640, 400);
        assert_eq!(y, 0);
        assert_eq!(h, 2160);
        assert_eq!(w, 3456);
        assert_eq!(x, 192);

        // Portrait image cropped for landscape monitor
        let (x2, y2, w2, h2) = compute_cover_crop(1080, 1920, 640, 400);
        assert_eq!(x2, 0);
        assert_eq!(w2, 1080);
        assert_eq!(h2, 675);
        assert_eq!(y2, 622);
    }

    #[test]
    fn gradient_fallback_produces_exact_bgra_size() {
        let wp = synthesize_gradient_wallpaper(320, 200, 0x0033_2211);
        assert_eq!(wp.width, 320);
        assert_eq!(wp.height, 200);
        assert_eq!(wp.bgra.len(), 320 * 200 * 4);
        assert_eq!(wp.bgra[3], 255);
    }

    #[test]
    fn live_monitor_wallpaper_loads_and_caches_cleanly() {
        let rc = RECT {
            left: 0,
            top: 0,
            right: 2560,
            bottom: 1600,
        };
        let first = load_monitor_wallpaper_if_changed(rc, 2560, 1600, None)
            .expect("must decode desktop wallpaper or synthesize fallback");
        assert_eq!(first.width, 640);
        assert_eq!(first.height, 400);
        assert_eq!(first.bgra.len(), 640 * 400 * 4);
        println!(
            "Live desktop wallpaper decoded: key={} size={}x{}",
            first.key, first.width, first.height
        );
        // Second check with same key must short-circuit with 0 decode work
        let second = load_monitor_wallpaper_if_changed(rc, 2560, 1600, Some(&first.key));
        assert!(second.is_none(), "unchanged wallpaper must short-circuit cache hit");
    }
}
