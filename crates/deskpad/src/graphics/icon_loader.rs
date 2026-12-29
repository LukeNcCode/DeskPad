use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use windows::core::PCWSTR;
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDIBits, GetObjectW, HBITMAP, SelectObject,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapPaletteTypeMedianCut, WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree};
use windows::Win32::UI::Shell::{
    FOLDERID_AppsFolder, IShellItemImageFactory, KF_FLAG_DEFAULT, SHCreateItemFromIDList,
    SHCreateItemFromParsingName, SHCreateItemInKnownFolder, SHGetStockIconInfo, SHGSI_ICON,
    SHGSI_ICONLOCATION, SHGSI_LARGEICON, SHSTOCKICONINFO, SIID_RECYCLER, SIID_RECYCLERFULL,
    SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY, SIIGBF_RESIZETOFIT,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DI_NORMAL, DestroyIcon, DrawIconEx, GetIconInfo, HICON, ICONINFO, IMAGE_ICON, LR_LOADFROMFILE,
    LoadImageW, PrivateExtractIconsW,
};

use crate::platform::shortcuts::{read_lnk_pidl, IconSource, LaunchTarget};

#[derive(Debug, Clone)]
pub struct IconPixels {
    pub width: u32,
    pub height: u32,
    /// Premultiplied BGRA8 bytes ready for Direct2D `ID2D1Bitmap` upload.
    pub bgra: Vec<u8>,
}

const TARGET_ICON_SIZE: i32 = 128;

fn to_wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// Extracts a high-resolution premultiplied BGRA icon for either a Desktop shortcut or a
/// Windows `shell:AppsFolder` item (Win32 / UWP / MSIX).
pub fn load_app_icon(target: &LaunchTarget, source: &IconSource) -> IconPixels {
    match target {
        LaunchTarget::File(p) => load_shortcut_icon(p, source),
        LaunchTarget::AppsFolder { aumid, target_path } => {
            if let Some(px) =
                extract_via_apps_folder(aumid, TARGET_ICON_SIZE).filter(has_visible_pixels)
            {
                return px;
            }
            if let Some(tp) = target_path {
                if let Some(px) =
                    extract_via_shell_factory_path(tp, TARGET_ICON_SIZE).filter(has_visible_pixels)
                {
                    return px;
                }
            }
            make_fallback_icon(64)
        }
    }
}

/// Extracts a high-resolution premultiplied BGRA icon, avoiding the ugly shortcut arrow overlay.
pub fn load_shortcut_icon(shortcut_path: &Path, source: &IconSource) -> IconPixels {
    // 1. Primary path: explicit file+index, resolved target executable, or AppsFolder AUMID
    match source {
        IconSource::AppsFolder(aumid) => {
            if let Some(px) =
                extract_via_apps_folder(aumid, TARGET_ICON_SIZE).filter(has_visible_pixels)
            {
                return px;
            }
        }
        IconSource::FileIndex(file, index) => {
            let ext = file
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .unwrap_or_default();
            if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "bmp" | "webp") {
                if let Some(px) = load_raster_icon_file(file).filter(has_visible_pixels) {
                    return px;
                }
            } else if ext == "ico" && *index == 0 {
                // Multi-resolution & PNG-compressed `.ico` files (Chrome/Edge saved web apps):
                // try `PrivateExtractIconsW`, `LoadImageW(LR_LOADFROMFILE)` (no 260-char cap),
                // and native Shell `IShellItemImageFactory`.
                if let Some(px) =
                    extract_from_file_index(file, 0, TARGET_ICON_SIZE).filter(has_visible_pixels)
                {
                    return px;
                }
                if let Some(px) =
                    extract_ico_via_load_image(file, TARGET_ICON_SIZE).filter(has_visible_pixels)
                {
                    return px;
                }
                if let Some(px) = extract_via_shell_factory_path(file, TARGET_ICON_SIZE)
                    .filter(has_visible_pixels)
                {
                    return px;
                }
                if let Some(px) = extract_ico_via_wic(file, TARGET_ICON_SIZE as u32)
                    .filter(has_visible_pixels)
                {
                    return px;
                }
            } else {
                if let Some(px) = extract_from_file_index(file, *index, TARGET_ICON_SIZE)
                    .filter(has_visible_pixels)
                {
                    return px;
                }
                if *index == 0 {
                    if let Some(px) = extract_via_shell_factory_path(file, TARGET_ICON_SIZE)
                        .filter(has_visible_pixels)
                    {
                        return px;
                    }
                }
            }
        }
        IconSource::TargetPath(target) => {
            if let Some(px) =
                extract_via_shell_factory_path(target, TARGET_ICON_SIZE).filter(has_visible_pixels)
            {
                return px;
            }
            if let Some(px) =
                extract_from_file_index(target, 0, TARGET_ICON_SIZE).filter(has_visible_pixels)
            {
                return px;
            }
        }
        IconSource::ShortcutFile(file) => {
            // For UWP .lnk shortcuts (no filesystem target), resolve target PIDL to avoid shortcut arrow
            if file
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("lnk"))
                .unwrap_or(false)
            {
                if let Some(pidl) = read_lnk_pidl(file) {
                    let res = extract_via_shell_factory_pidl(pidl, TARGET_ICON_SIZE)
                        .filter(has_visible_pixels);
                    unsafe {
                        CoTaskMemFree(Some(pidl as *const _));
                    }
                    if let Some(px) = res {
                        return px;
                    }
                }
            }
            if let Some(px) =
                extract_via_shell_factory_path(file, TARGET_ICON_SIZE).filter(has_visible_pixels)
            {
                return px;
            }
        }
    }

    // 2. Fallback to the shortcut file itself
    if let Some(px) =
        extract_via_shell_factory_path(shortcut_path, TARGET_ICON_SIZE).filter(has_visible_pixels)
    {
        return px;
    }

    // 3. Final fallback: clean rounded generic app tile
    make_fallback_icon(64)
}

const MAX_ICON_FILE_BYTES: u64 = 32 * 1024 * 1024;

fn load_raster_icon_file(path: &Path) -> Option<IconPixels> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() == 0 || meta.len() > MAX_ICON_FILE_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    let (width, height, mut bgra) = crate::graphics::image_codec::decode_png_to_bgra(&bytes)?;
    let cap = TARGET_ICON_SIZE as u32;
    if width > cap || height > cap {
        let (dw, dh, scaled_pbgra) =
            crate::graphics::image_codec::make_thumbnail_pbgra(width, height, &bgra, cap, cap);
        return Some(IconPixels {
            width: dw,
            height: dh,
            bgra: scaled_pbgra,
        });
    }
    premultiply_bgra(&mut bgra);
    Some(IconPixels {
        width,
        height,
        bgra,
    })
}

/// WIC-backed `.ico` fallback that handles long paths (>260 chars) and multi-frame PNG-compressed
/// `.ico` files by selecting the highest-resolution frame and scaling to `<= max_size`.
fn extract_ico_via_wic(path: &Path, max_size: u32) -> Option<IconPixels> {
    let meta = std::fs::metadata(path).ok()?;
    if meta.len() == 0 || meta.len() > MAX_ICON_FILE_BYTES {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.is_empty() {
        return None;
    }
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_ALL).ok()?;
        let stream = factory.CreateStream().ok()?;
        stream.InitializeFromMemory(&bytes).ok()?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
            .ok()?;
        let count = decoder.GetFrameCount().ok()?.min(32);
        if count == 0 {
            return None;
        }
        let mut best_idx = 0u32;
        let mut best_score = 0u64;
        for i in 0..count {
            if let Ok(frame) = decoder.GetFrame(i) {
                let mut w = 0u32;
                let mut h = 0u32;
                if frame.GetSize(&mut w, &mut h).is_ok() && w > 0 && h > 0 {
                    let score = ((w.min(h) as u64) << 32) | ((w as u64).saturating_mul(h as u64) & 0xFFFF_FFFF);
                    if score > best_score {
                        best_score = score;
                        best_idx = i;
                    }
                }
            }
        }
        let frame = decoder.GetFrame(best_idx).ok()?;
        let mut w = 0u32;
        let mut h = 0u32;
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 || w > 16384 || h > 32768 {
            return None;
        }
        let stride = w.checked_mul(4)?;
        let len = (stride as usize).checked_mul(h as usize)?;
        if len > crate::graphics::image_codec::MAX_DECODED_BYTES {
            return None;
        }
        let conv = factory.CreateFormatConverter().ok()?;
        conv.Initialize(
            &frame,
            &GUID_WICPixelFormat32bppBGRA,
            WICBitmapDitherTypeNone,
            None,
            0.0,
            WICBitmapPaletteTypeMedianCut,
        )
        .ok()?;
        let mut bgra = vec![0u8; len];
        conv.CopyPixels(std::ptr::null(), stride, &mut bgra).ok()?;
        if w > max_size || h > max_size {
            let (dw, dh, scaled_pbgra) =
                crate::graphics::image_codec::make_thumbnail_pbgra(w, h, &bgra, max_size, max_size);
            return Some(IconPixels {
                width: dw,
                height: dh,
                bgra: scaled_pbgra,
            });
        }
        premultiply_bgra(&mut bgra);
        Some(IconPixels {
            width: w,
            height: h,
            bgra,
        })
    }
}

fn extract_ico_via_load_image(path: &Path, size: i32) -> Option<IconPixels> {
    let wide = to_wide(path.as_os_str());
    unsafe {
        let h = LoadImageW(
            None,
            PCWSTR(wide.as_ptr()),
            IMAGE_ICON,
            size,
            size,
            LR_LOADFROMFILE,
        )
        .ok()?;
        let hicon = HICON(h.0);
        if hicon.is_invalid() {
            return None;
        }
        let px = hicon_to_pixels(hicon);
        let _ = DestroyIcon(hicon);
        px
    }
}

fn extract_from_file_index(path: &Path, index: i32, size: i32) -> Option<IconPixels> {
    let wide = to_wide(path.as_os_str());
    if wide.len() > 260 {
        return None;
    }
    let mut fixed = [0u16; 260];
    fixed[..wide.len()].copy_from_slice(&wide);
    let mut hicon = [HICON::default()];
    let mut icon_id: u32 = 0;
    unsafe {
        let count = PrivateExtractIconsW(
            &fixed,
            index,
            size,
            size,
            Some(&mut hicon),
            Some(&mut icon_id),
            0,
        );
        if count == 0 || count == u32::MAX || hicon[0].is_invalid() {
            return None;
        }
        let px = hicon_to_pixels(hicon[0]);
        let _ = DestroyIcon(hicon[0]);
        px
    }
}

fn extract_via_apps_folder(aumid: &str, size: i32) -> Option<IconPixels> {
    if aumid.starts_with("deskpad.sys:") {
        return None;
    }
    let aumid_w = to_wide(OsStr::new(aumid));
    unsafe {
        let factory: Option<IShellItemImageFactory> = if aumid.starts_with("::{") {
            // Virtual Shell namespace CLSIDs (e.g. "此电脑" ::{20D04FE0-...}, "回收站")
            SHCreateItemFromParsingName(PCWSTR(aumid_w.as_ptr()), None).ok()
        } else {
            SHCreateItemInKnownFolder(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, PCWSTR(aumid_w.as_ptr()))
                .ok()
                .or_else(|| {
                    let shell_path = format!("shell:AppsFolder\\{}", aumid);
                    let wide = to_wide(OsStr::new(&shell_path));
                    SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()
                })
        };
        let factory = factory?;
        // Prefer clean transparent app icon (`SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK`) first,
        // then fall back to full tile image (`SIIGBF_RESIZETOFIT | SIIGBF_BIGGERSIZEOK`).
        let hbmp = factory
            .GetImage(
                SIZE { cx: size, cy: size },
                SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK,
            )
            .or_else(|_| {
                factory.GetImage(
                    SIZE { cx: size, cy: size },
                    SIIGBF_RESIZETOFIT | SIIGBF_BIGGERSIZEOK,
                )
            })
            .ok()?;
        let px = hbitmap_to_pixels(hbmp, true);
        let _ = DeleteObject(hbmp);
        px
    }
}

fn extract_via_shell_factory_path(path: &Path, size: i32) -> Option<IconPixels> {
    let wide = to_wide(path.as_os_str());
    unsafe {
        let factory: IShellItemImageFactory =
            SHCreateItemFromParsingName(PCWSTR(wide.as_ptr()), None).ok()?;
        let hbmp = factory
            .GetImage(
                SIZE { cx: size, cy: size },
                SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK,
            )
            .ok()?;
        let px = hbitmap_to_pixels(hbmp, true);
        let _ = DeleteObject(hbmp);
        px
    }
}

fn extract_via_shell_factory_pidl(
    pidl: *const windows::Win32::UI::Shell::Common::ITEMIDLIST,
    size: i32,
) -> Option<IconPixels> {
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromIDList(pidl).ok()?;
        let hbmp = factory
            .GetImage(
                SIZE { cx: size, cy: size },
                SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK,
            )
            .ok()?;
        let px = hbitmap_to_pixels(hbmp, true);
        let _ = DeleteObject(hbmp);
        px
    }
}

pub fn pixels_from_hicon(hicon: HICON) -> Option<IconPixels> {
    hicon_to_pixels(hicon)
}

fn has_visible_pixels(px: &IconPixels) -> bool {
    let expected = (px.width as usize)
        .checked_mul(px.height as usize)
        .and_then(|n| n.checked_mul(4));
    if px.width == 0 || px.height == 0 || expected != Some(px.bgra.len()) {
        return false;
    }
    px.bgra.chunks_exact(4).any(|p| p[3] > 8)
}

fn expand_env_path(raw: &str) -> PathBuf {
    if !raw.contains('%') {
        return PathBuf::from(raw);
    }
    let mut out = String::with_capacity(raw.len() + 32);
    let mut rest = raw;
    while let Some(start) = rest.find('%') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        if let Some(end) = after.find('%') {
            let var = &after[..end];
            if !var.is_empty() {
                if let Some(val) = std::env::var_os(var) {
                    out.push_str(&val.to_string_lossy());
                    rest = &after[end + 1..];
                    continue;
                }
            }
            out.push('%');
            out.push_str(var);
            out.push('%');
            rest = &after[end + 1..];
        } else {
            out.push_str(&rest[start..]);
            rest = "";
            break;
        }
    }
    out.push_str(rest);
    PathBuf::from(out)
}

/// Loads the authentic high-DPI Windows 11 File Explorer (访达) icon (128×128).
pub fn load_finder_icon() -> IconPixels {
    let explorer = std::env::var_os("SystemRoot")
        .map(|s| PathBuf::from(s).join("explorer.exe"))
        .filter(|p| p.exists())
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows\explorer.exe"));
    if let Some(px) = extract_via_shell_factory_path(&explorer, TARGET_ICON_SIZE)
        .filter(has_visible_pixels)
    {
        return px;
    }
    if let Some(px) =
        extract_from_file_index(&explorer, 0, TARGET_ICON_SIZE).filter(has_visible_pixels)
    {
        return px;
    }
    extract_via_apps_folder("Microsoft.Windows.Explorer", TARGET_ICON_SIZE)
        .filter(has_visible_pixels)
        .unwrap_or_else(|| make_fallback_icon(64))
}

/// Loads the authentic high-DPI Windows 11 Recycle Bin icon (`empty` or `full`, 128×128).
pub fn load_recycle_bin_icon(full: bool) -> IconPixels {
    let siid = if full {
        SIID_RECYCLERFULL
    } else {
        SIID_RECYCLER
    };
    unsafe {
        // 1. Prefer high-resolution 128×128 extraction from the stock icon resource file+index (imageres.dll),
        //    expanding `%SystemRoot%` / env placeholders in case the shell returns an unexpanded path.
        let mut info = SHSTOCKICONINFO {
            cbSize: std::mem::size_of::<SHSTOCKICONINFO>() as u32,
            ..Default::default()
        };
        if SHGetStockIconInfo(siid, SHGSI_ICONLOCATION, &mut info).is_ok() {
            let len = info
                .szPath
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(info.szPath.len());
            if len > 0 {
                let raw_path = String::from_utf16_lossy(&info.szPath[..len]);
                let res_path = expand_env_path(raw_path.trim());
                if let Some(px) = extract_from_file_index(&res_path, info.iIcon, TARGET_ICON_SIZE)
                    .filter(has_visible_pixels)
                {
                    return px;
                }
            }
        }
        // 2. Direct Windows 10/11 `imageres.dll` resource-ID fallback (-55 empty / -54 full)
        let imageres = std::env::var_os("SystemRoot")
            .map(|s| PathBuf::from(s).join("System32").join("imageres.dll"))
            .filter(|p| p.exists())
            .unwrap_or_else(|| PathBuf::from(r"C:\Windows\System32\imageres.dll"));
        let res_id = if full { -54 } else { -55 };
        if let Some(px) =
            extract_from_file_index(&imageres, res_id, TARGET_ICON_SIZE).filter(has_visible_pixels)
        {
            return px;
        }
        // 3. Fallback to stock HICON directly
        let mut info_h = SHSTOCKICONINFO {
            cbSize: std::mem::size_of::<SHSTOCKICONINFO>() as u32,
            ..Default::default()
        };
        if SHGetStockIconInfo(siid, SHGSI_ICON | SHGSI_LARGEICON, &mut info_h).is_ok()
            && !info_h.hIcon.is_invalid()
        {
            let px = hicon_to_pixels(info_h.hIcon).filter(has_visible_pixels);
            let _ = DestroyIcon(info_h.hIcon);
            if let Some(px) = px {
                return px;
            }
        }
    }
    // 4. Final fallback via shell namespace CLSID
    extract_via_apps_folder("::{645FF040-5081-101B-9F08-00AA002F954E}", TARGET_ICON_SIZE)
        .filter(has_visible_pixels)
        .unwrap_or_else(|| make_fallback_icon(64))
}

/// Loads a crisp native file/folder icon directly from any filesystem path (used by Spotlight Everything results).
pub fn load_path_icon(path: &Path) -> IconPixels {
    extract_via_shell_factory_path(path, 64).unwrap_or_else(|| make_fallback_icon(64))
}

fn hicon_to_pixels(hicon: HICON) -> Option<IconPixels> {
    unsafe {
        let mut info = ICONINFO::default();
        if GetIconInfo(hicon, &mut info).is_err() {
            return None;
        }
        // RAII guards guarantee `DeleteObject` runs on EVERY early return (zero GDI handle leaks!)
        let color_bmp = crate::core::win32_util::OwnedHBitmap::new(info.hbmColor);
        let mask_bmp = crate::core::win32_util::OwnedHBitmap::new(info.hbmMask);

        if color_bmp.is_valid() {
            let mut color_px = hbitmap_to_pixels(color_bmp.raw(), false)?;
            // If all alpha bytes are zero (legacy 24-bit icon), reconstruct alpha from hbmMask
            let has_alpha = color_px.bgra.chunks_exact(4).any(|p| p[3] != 0);
            if !has_alpha {
                let mut applied_mask = false;
                if mask_bmp.is_valid() {
                    if let Some(mask_px) = hbitmap_to_pixels(mask_bmp.raw(), false) {
                        if mask_px.width == color_px.width && mask_px.height == color_px.height {
                            for (c, m) in color_px
                                .bgra
                                .chunks_exact_mut(4)
                                .zip(mask_px.bgra.chunks_exact(4))
                            {
                                // In AND mask, white (255) = transparent, black (0) = opaque
                                c[3] = if m[0] > 127 { 0 } else { 255 };
                            }
                            applied_mask = true;
                        }
                    }
                }
                if !applied_mask {
                    for c in color_px.bgra.chunks_exact_mut(4) {
                        c[3] = 255;
                    }
                }
            }
            premultiply_bgra(&mut color_px.bgra);
            Some(color_px)
        } else if mask_bmp.is_valid() {
            // Monochrome / mask-only HICON (no hbmColor): render cleanly via DrawIconEx onto a 32-bit DIB!
            draw_hicon_via_dib(hicon, 32)
        } else {
            None
        }
    }
}

/// Fallback HICON rasterizer using dual-background (black + white) `DrawIconEx` onto 32-bit
/// top-down DIBs so pure-black monochrome glyphs recover exact alpha without being erased.
fn draw_hicon_via_dib(hicon: HICON, size: u32) -> Option<IconPixels> {
    let byte_len = (size as usize).checked_mul(size as usize)?.checked_mul(4)?;
    unsafe fn render_on_bg(hicon: HICON, size: u32, byte_len: usize, bg_fill: u8) -> Option<Vec<u8>> {
        let hdc = CreateCompatibleDC(None);
        if hdc.is_invalid() {
            return None;
        }
        let mut bi = BITMAPINFO::default();
        bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = size as i32;
        bi.bmiHeader.biHeight = -(size as i32);
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        bi.bmiHeader.biCompression = BI_RGB.0;

        let mut bits: *mut std::ffi::c_void = std::ptr::null_mut();
        let Ok(hbmp) = CreateDIBSection(hdc, &bi, DIB_RGB_COLORS, &mut bits, None, 0) else {
            let _ = DeleteDC(hdc);
            return None;
        };
        if bits.is_null() {
            let _ = DeleteObject(hbmp);
            let _ = DeleteDC(hdc);
            return None;
        }
        std::ptr::write_bytes(bits as *mut u8, bg_fill, byte_len);
        let old = SelectObject(hdc, hbmp);
        let ok = DrawIconEx(
            hdc,
            0,
            0,
            hicon,
            size as i32,
            size as i32,
            0,
            None,
            DI_NORMAL,
        )
        .is_ok();
        let _ = GdiFlush();
        SelectObject(hdc, old);

        let buf = if ok {
            Some(std::slice::from_raw_parts(bits as *const u8, byte_len).to_vec())
        } else {
            None
        };
        let _ = DeleteObject(hbmp);
        let _ = DeleteDC(hdc);
        buf
    }

    unsafe {
        let mut black = render_on_bg(hicon, size, byte_len, 0x00)?;
        let any_alpha = black.chunks_exact(4).any(|p| p[3] != 0);
        if any_alpha {
            premultiply_bgra(&mut black);
            return Some(IconPixels {
                width: size,
                height: size,
                bgra: black,
            });
        }
        if let Some(white) = render_on_bg(hicon, size, byte_len, 0xFF) {
            for (b_px, w_px) in black.chunks_exact_mut(4).zip(white.chunks_exact(4)) {
                // `white - black == 255 * (1 - alpha)`; `black` is already premultiplied RGB.
                let diff = w_px[0]
                    .saturating_sub(b_px[0])
                    .max(w_px[1].saturating_sub(b_px[1]))
                    .max(w_px[2].saturating_sub(b_px[2]));
                let a = 255u8.saturating_sub(diff);
                b_px[0] = b_px[0].min(a);
                b_px[1] = b_px[1].min(a);
                b_px[2] = b_px[2].min(a);
                b_px[3] = a;
            }
        } else {
            for p in black.chunks_exact_mut(4) {
                if p[0] != 0 || p[1] != 0 || p[2] != 0 {
                    p[3] = 255;
                }
            }
            premultiply_bgra(&mut black);
        }
        Some(IconPixels {
            width: size,
            height: size,
            bgra: black,
        })
    }
}

fn hbitmap_to_pixels(hbmp: HBITMAP, premultiply: bool) -> Option<IconPixels> {
    unsafe {
        let mut bm = BITMAP::default();
        let got = GetObjectW(
            hbmp,
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut _ as *mut _),
        );
        if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
            return None;
        }

        let w = bm.bmWidth as u32;
        let h = bm.bmHeight as u32;
        if w > 16384 || h > 32768 {
            return None;
        }
        let byte_len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
        let mut bi = BITMAPINFO::default();
        bi.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        bi.bmiHeader.biWidth = w as i32;
        bi.bmiHeader.biHeight = -(h as i32); // top-down DIB
        bi.bmiHeader.biPlanes = 1;
        bi.bmiHeader.biBitCount = 32;
        bi.bmiHeader.biCompression = BI_RGB.0;

        let mut buf = vec![0u8; byte_len];
        let hdc = CreateCompatibleDC(None);
        if hdc.is_invalid() {
            return None;
        }
        // Per MSDN: `hbmp` MUST NOT be selected into `hdc` when calling `GetDIBits`!
        let lines = GetDIBits(
            hdc,
            hbmp,
            0,
            h,
            Some(buf.as_mut_ptr() as *mut _),
            &mut bi,
            DIB_RGB_COLORS,
        );
        let _ = DeleteDC(hdc);

        if lines == 0 {
            return None;
        }

        if premultiply {
            // Check whether alpha is completely empty (rare non-alpha shell bitmap)
            let any_alpha = buf.chunks_exact(4).any(|p| p[3] != 0);
            if !any_alpha {
                for p in buf.chunks_exact_mut(4) {
                    if p[0] != 0 || p[1] != 0 || p[2] != 0 {
                        p[3] = 255;
                    }
                }
            }
            premultiply_bgra(&mut buf);
        }

        Some(IconPixels {
            width: w,
            height: h,
            bgra: buf,
        })
    }
}

fn premultiply_bgra(buf: &mut [u8]) {
    for px in buf.chunks_exact_mut(4) {
        let a = px[3] as u32;
        if a == 0 {
            px[0] = 0;
            px[1] = 0;
            px[2] = 0;
        } else if a < 255 {
            px[0] = ((px[0] as u32 * a + 127) / 255) as u8;
            px[1] = ((px[1] as u32 * a + 127) / 255) as u8;
            px[2] = ((px[2] as u32 * a + 127) / 255) as u8;
        }
    }
}

pub fn make_fallback_icon(size: u32) -> IconPixels {
    let mut bgra = vec![0u8; (size * size * 4) as usize];
    for y in 0..size {
        for x in 0..size {
            let idx = ((y * size + x) * 4) as usize;
            let dx = (x as f32 + 0.5) / size as f32 - 0.5;
            let dy = (y as f32 + 0.5) / size as f32 - 0.5;
            let r = dx.abs().max(dy.abs());
            if r <= 0.42 {
                bgra[idx] = 220;
                bgra[idx + 1] = 175;
                bgra[idx + 2] = 120;
                bgra[idx + 3] = 255;
            }
        }
    }
    IconPixels {
        width: size,
        height: size,
        bgra,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_env_icon_paths_and_loads_visible_recycle_bin_icons() {
        let expanded = expand_env_path(r"%SystemRoot%\System32\imageres.dll");
        assert!(
            !expanded.to_string_lossy().contains("%SystemRoot%"),
            "SystemRoot placeholder must expand cleanly: {:?}",
            expanded
        );
        assert!(
            expanded.to_string_lossy().to_ascii_lowercase().ends_with(r"\system32\imageres.dll"),
            "Unexpected expanded path: {:?}",
            expanded
        );

        let empty = load_recycle_bin_icon(false);
        let full = load_recycle_bin_icon(true);
        assert!(empty.width >= 64 && has_visible_pixels(&empty));
        assert!(full.width >= 64 && has_visible_pixels(&full));
        assert_ne!(
            empty.bgra, full.bgra,
            "Empty and full Recycle Bin icons must remain distinct bitmaps"
        );
    }
}
