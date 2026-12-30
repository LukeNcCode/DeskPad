//! Shared native Windows 11 image codec (WIC PNG), Win32 Clipboard I/O (Text / DIB+PNG / HDROP
//! with password-manager & privacy format exclusion), native Save-PNG dialog, and safe auto-paste.
//! Zero external image crates — uses Windows 11's hardware-tuned WIC & GDI APIs directly.

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HANDLE, HGLOBAL, HWND};
use windows::Win32::Graphics::Gdi::{
    BI_BITFIELDS, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS,
    DeleteDC, GetDIBits, GetObjectW, BITMAP, HBITMAP,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_ContainerFormatPng, GUID_WICPixelFormat32bppBGRA,
    IWICImagingFactory, WICBitmapDitherTypeNone, WICBitmapEncoderNoCache,
    WICBitmapPaletteTypeMedianCut, WICDecodeMetadataCacheOnLoad,
};
use windows::Win32::System::Com::StructuredStorage::{
    CreateStreamOnHGlobal, GetHGlobalFromStream,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalLock, GlobalSize, GlobalUnlock};
use windows::Win32::System::Ole::{CF_BITMAP, CF_DIB, CF_DIBV5, CF_HDROP, CF_UNICODETEXT};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    VIRTUAL_KEY, VK_CONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RMENU, VK_RSHIFT, VK_RWIN,
    VK_SHIFT, VK_V,
};
use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use windows::Win32::UI::Shell::{
    DROPFILES, DragQueryFileW, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FileSaveDialog, HDROP,
    IFileSaveDialog, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, BringWindowToTop, GetForegroundWindow,
    GetWindowThreadProcessId, IsIconic, IsWindow, SW_RESTORE, SetForegroundWindow, ShowWindow,
};

#[derive(Debug, Clone)]
pub enum ClipboardPayload {
    Text(String),
    Image {
        width: u32,
        height: u32,
        /// Straight (non-premultiplied) 32-bit BGRA pixels, top-down.
        bgra: Vec<u8>,
    },
    Files(Vec<PathBuf>),
}

/// Deterministic 64-bit FNV-1a hash for fast clipboard deduplication.
pub fn fnv1a_64(bytes: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in bytes {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h
}

/// Encodes top-down 32-bit BGRA pixels to lossless PNG bytes using native Windows WIC.
pub fn encode_bgra_to_png(width: u32, height: u32, bgra: &[u8]) -> Option<Vec<u8>> {
    let expected = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    if width == 0 || height == 0 || bgra.len() < expected {
        return None;
    }
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_ALL).ok()?;
        let istream = CreateStreamOnHGlobal(HGLOBAL::default(), true).ok()?;
        let encoder = factory.CreateEncoder(&GUID_ContainerFormatPng, std::ptr::null()).ok()?;
        encoder.Initialize(&istream, WICBitmapEncoderNoCache).ok()?;

        let mut frame = None;
        let mut props = None;
        encoder.CreateNewFrame(&mut frame, &mut props).ok()?;
        let frame = frame?;
        frame.Initialize(props.as_ref()).ok()?;
        frame.SetSize(width, height).ok()?;
        let mut fmt = GUID_WICPixelFormat32bppBGRA;
        frame.SetPixelFormat(&mut fmt).ok()?;

        let stride = width.checked_mul(4)?;
        frame
            .WritePixels(height, stride, &bgra[..expected])
            .ok()?;
        frame.Commit().ok()?;
        encoder.Commit().ok()?;

        // Query exact logical stream size via IStream::Stat — NEVER copy GlobalSize() slack bytes
        // past PNG IEND!
        let mut stat = windows::Win32::System::Com::STATSTG::default();
        istream
            .Stat(&mut stat, windows::Win32::System::Com::STATFLAG_NONAME)
            .ok()?;
        let stream_len = usize::try_from(stat.cbSize).ok()?;
        let hglobal = GetHGlobalFromStream(&istream).ok()?;
        let alloc_size = GlobalSize(hglobal);
        let size = stream_len.min(alloc_size);
        if size == 0 {
            return None;
        }
        let ptr = GlobalLock(hglobal) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let out = std::slice::from_raw_parts(ptr, size).to_vec();
        let _ = GlobalUnlock(hglobal);
        Some(out)
    }
}

/// Maximum uncompressed decoded RGBA/BGRA image budget (256 MiB) to defend against image bombs.
pub const MAX_DECODED_BYTES: usize = 256 * 1024 * 1024;

/// Decodes PNG (or any WIC-supported raster image) bytes into top-down 32-bit straight BGRA pixels.
pub fn decode_png_to_bgra(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if bytes.is_empty() {
        return None;
    }
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_ALL).ok()?;
        let stream = factory.CreateStream().ok()?;
        stream.InitializeFromMemory(bytes).ok()?;
        let decoder = factory
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnLoad)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let mut w = 0u32;
        let mut h = 0u32;
        frame.GetSize(&mut w, &mut h).ok()?;
        if w == 0 || h == 0 || w > 16384 || h > 32768 {
            return None;
        }
        let stride = w.checked_mul(4)?;
        let len = (stride as usize).checked_mul(h as usize)?;
        if len > MAX_DECODED_BYTES {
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
        let mut buf = vec![0u8; len];
        conv.CopyPixels(std::ptr::null(), stride, &mut buf).ok()?;
        Some((w, h, buf))
    }
}

/// Downsamples a straight BGRA image into a crisp aspect-fit premultiplied PBGRA thumbnail.
pub fn make_thumbnail_pbgra(
    src_w: u32,
    src_h: u32,
    bgra: &[u8],
    max_w: u32,
    max_h: u32,
) -> (u32, u32, Vec<u8>) {
    let Some(expected) = (src_w as usize)
        .checked_mul(src_h as usize)
        .and_then(|n| n.checked_mul(4))
    else {
        return (1, 1, vec![0, 0, 0, 0]);
    };
    if src_w == 0 || src_h == 0 || bgra.len() < expected {
        return (1, 1, vec![0, 0, 0, 0]);
    }
    let scale = (max_w as f32 / src_w as f32)
        .min(max_h as f32 / src_h as f32)
        .min(1.0);
    let dst_w = ((src_w as f32 * scale).round() as u32).clamp(1, max_w.max(1));
    let dst_h = ((src_h as f32 * scale).round() as u32).clamp(1, max_h.max(1));
    let mut out = vec![0u8; (dst_w as usize) * (dst_h as usize) * 4];

    for dy in 0..dst_h {
        let y0 = (dy as u64 * src_h as u64 / dst_h as u64) as u32;
        let y1 = (((dy + 1) as u64 * src_h as u64 / dst_h as u64) as u32)
            .max(y0 + 1)
            .min(src_h);
        for dx in 0..dst_w {
            let x0 = (dx as u64 * src_w as u64 / dst_w as u64) as u32;
            let x1 = (((dx + 1) as u64 * src_w as u64 / dst_w as u64) as u32)
                .max(x0 + 1)
                .min(src_w);
            let mut sb = 0u64;
            let mut sg = 0u64;
            let mut sr = 0u64;
            let mut sa = 0u64;
            let mut count = 0u64;
            // Stride sample large blocks so 4K thumbnails finish in < 0.8ms!
            let step_y = ((y1 - y0) / 4).max(1);
            let step_x = ((x1 - x0) / 4).max(1);
            let mut sy = y0;
            while sy < y1 {
                let row_off = (sy as usize) * (src_w as usize) * 4;
                let mut sx = x0;
                while sx < x1 {
                    let off = row_off + (sx as usize) * 4;
                    let a = bgra[off + 3] as u64;
                    sb += bgra[off] as u64 * a;
                    sg += bgra[off + 1] as u64 * a;
                    sr += bgra[off + 2] as u64 * a;
                    sa += a;
                    count += 1;
                    sx += step_x;
                }
                sy += step_y;
            }
            let dst_off = ((dy * dst_w + dx) as usize) * 4;
            if count > 0 {
                out[dst_off] = (sb / (count * 255)).min(255) as u8;
                out[dst_off + 1] = (sg / (count * 255)).min(255) as u8;
                out[dst_off + 2] = (sr / (count * 255)).min(255) as u8;
                out[dst_off + 3] = (sa / count).min(255) as u8;
            }
        }
    }
    (dst_w, dst_h, out)
}

/// Returns true if an executable filename belongs to a known password manager whose clipboard
/// copies must NEVER be recorded into DeskPad Clipboard History!
pub fn is_password_manager_exe(exe_lower: &str) -> bool {
    let fname = Path::new(exe_lower)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(exe_lower);
    matches!(
        fname,
        "keepass.exe"
            | "keepassxc.exe"
            | "1password.exe"
            | "bitwarden.exe"
            | "enpass.exe"
            | "lastpass.exe"
            | "dashlane.exe"
            | "roboform.exe"
            | "nordpass.exe"
            | "protonpass.exe"
            | "keeper.exe"
            | "keeperpasswordmanager.exe"
            | "authpass.exe"
            | "buttercup.exe"
            | "stickypassword.exe"
            | "vaultwarden.exe"
    )
}

/// Opens the Windows clipboard with brief retry (other apps briefly hold it on copy).
fn open_clipboard_retry() -> bool {
    for _ in 0..8 {
        if unsafe { OpenClipboard(HWND::default()) }.is_ok() {
            return true;
        }
        thread::sleep(Duration::from_millis(8));
    }
    false
}

/// Returns `true` if the current open clipboard carries a Windows privacy/exclusion marker
/// (`ExcludeClipboardContentFromMonitorProcessing`, `Clipboard Viewer Ignore`, or
/// `CanIncludeInClipboardHistory == 0`). Caller must hold `OpenClipboard`.
unsafe fn clipboard_has_privacy_exclusion() -> bool {
    let fmt_excl = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing"));
    if fmt_excl != 0 && IsClipboardFormatAvailable(fmt_excl).is_ok() {
        return true;
    }
    let fmt_ignore = RegisterClipboardFormatW(w!("Clipboard Viewer Ignore"));
    if fmt_ignore != 0 && IsClipboardFormatAvailable(fmt_ignore).is_ok() {
        return true;
    }
    let fmt_hist = RegisterClipboardFormatW(w!("CanIncludeInClipboardHistory"));
    if fmt_hist != 0 && IsClipboardFormatAvailable(fmt_hist).is_ok() {
        // Fail closed if `CanIncludeInClipboardHistory` is present and unreadable or false (0).
        let Ok(h) = GetClipboardData(fmt_hist) else {
            return true;
        };
        let hg = HGLOBAL(h.0);
        let sz = GlobalSize(hg);
        let ptr = GlobalLock(hg) as *const u8;
        if ptr.is_null() {
            return true;
        }
        let allow = if sz >= std::mem::size_of::<u32>() {
            std::ptr::read_unaligned(ptr as *const u32)
        } else if sz >= 1 {
            *ptr as u32
        } else {
            0
        };
        let _ = GlobalUnlock(hg);
        if allow == 0 {
            return true;
        }
    }
    false
}

enum LockedClipboardRead {
    Ready(ClipboardPayload),
    RawPng(Vec<u8>),
    RawDib(Vec<u8>),
}

/// Reads the current Windows clipboard payload, respecting privacy markers & password managers.
/// Heavy PNG/DIB decoding runs strictly AFTER `CloseClipboard()` so DeskPad never stalls
/// other apps waiting for the global clipboard lock.
pub fn read_clipboard_payload(source_exe_lower: Option<&str>) -> Option<ClipboardPayload> {
    if let Some(exe) = source_exe_lower {
        if is_password_manager_exe(exe) {
            return None;
        }
    }
    if !open_clipboard_retry() {
        return None;
    }
    let locked = unsafe { read_clipboard_payload_locked(true) };
    unsafe {
        let _ = CloseClipboard();
    }
    match locked? {
        LockedClipboardRead::Ready(p) => Some(p),
        LockedClipboardRead::RawPng(bytes) => {
            if let Some((w, h, bgra)) = decode_png_to_bgra(&bytes) {
                return Some(ClipboardPayload::Image {
                    width: w,
                    height: h,
                    bgra,
                });
            }
            // Rare malformed PNG: fall back to DIB/Bitmap/Text without holding lock during decode
            if !open_clipboard_retry() {
                return None;
            }
            let fallback = unsafe { read_clipboard_payload_locked(false) };
            unsafe {
                let _ = CloseClipboard();
            }
            match fallback? {
                LockedClipboardRead::Ready(p) => Some(p),
                LockedClipboardRead::RawDib(dib) => {
                    parse_dib_bytes(&dib).map(|(w, h, bgra)| ClipboardPayload::Image {
                        width: w,
                        height: h,
                        bgra,
                    })
                }
                LockedClipboardRead::RawPng(_) => None,
            }
        }
        LockedClipboardRead::RawDib(dib) => {
            parse_dib_bytes(&dib).map(|(w, h, bgra)| ClipboardPayload::Image {
                width: w,
                height: h,
                bgra,
            })
        }
    }
}

unsafe fn read_clipboard_payload_locked(allow_png: bool) -> Option<LockedClipboardRead> {
    if clipboard_has_privacy_exclusion() {
        return None;
    }

    // 1. File list (CF_HDROP)
    if IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok() {
        if let Ok(h) = GetClipboardData(CF_HDROP.0 as u32) {
            let hdrop = HDROP(h.0);
            let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, None);
            if count > 0 {
                let mut paths = Vec::with_capacity(count.min(256) as usize);
                for i in 0..count.min(256) {
                    let len = DragQueryFileW(hdrop, i, None);
                    if len == 0 {
                        continue;
                    }
                    let mut buf = vec![0u16; len as usize + 1];
                    let got = DragQueryFileW(hdrop, i, Some(&mut buf));
                    if got > 0 {
                        paths.push(PathBuf::from(String::from_utf16_lossy(&buf[..got as usize])));
                    }
                }
                if !paths.is_empty() {
                    return Some(LockedClipboardRead::Ready(ClipboardPayload::Files(paths)));
                }
            }
        }
    }

    // 2. Registered "PNG" format: copy raw bytes out under the lock and decode AFTER CloseClipboard()!
    if allow_png {
        let fmt_png = RegisterClipboardFormatW(w!("PNG"));
        if fmt_png != 0 && IsClipboardFormatAvailable(fmt_png).is_ok() {
            if let Ok(h) = GetClipboardData(fmt_png) {
                let hg = HGLOBAL(h.0);
                let sz = GlobalSize(hg);
                if sz > 0 && sz <= 48 * 1024 * 1024 {
                    let ptr = GlobalLock(hg) as *const u8;
                    if !ptr.is_null() {
                        let bytes = std::slice::from_raw_parts(ptr, sz).to_vec();
                        let _ = GlobalUnlock(hg);
                        return Some(LockedClipboardRead::RawPng(bytes));
                    }
                }
            }
        }
    }

    // 3. CF_DIBV5 / CF_DIB (copy raw bytes out and parse AFTER CloseClipboard) / CF_BITMAP
    for fmt in [CF_DIBV5.0 as u32, CF_DIB.0 as u32] {
        if IsClipboardFormatAvailable(fmt).is_ok() {
            if let Ok(h) = GetClipboardData(fmt) {
                let hg = HGLOBAL(h.0);
                let sz = GlobalSize(hg);
                if sz >= std::mem::size_of::<BITMAPINFOHEADER>() && sz <= MAX_DECODED_BYTES + 4096 {
                    let ptr = GlobalLock(hg) as *const u8;
                    if !ptr.is_null() {
                        let bytes = std::slice::from_raw_parts(ptr, sz).to_vec();
                        let _ = GlobalUnlock(hg);
                        return Some(LockedClipboardRead::RawDib(bytes));
                    }
                }
            }
        }
    }
    if IsClipboardFormatAvailable(CF_BITMAP.0 as u32).is_ok() {
        if let Ok(h) = GetClipboardData(CF_BITMAP.0 as u32) {
            if let Some((w, h, bgra)) = decode_hbitmap_to_bgra(HBITMAP(h.0)) {
                return Some(LockedClipboardRead::Ready(ClipboardPayload::Image {
                    width: w,
                    height: h,
                    bgra,
                }));
            }
        }
    }

    // 4. Unicode Text
    if IsClipboardFormatAvailable(CF_UNICODETEXT.0 as u32).is_ok() {
        if let Ok(h) = GetClipboardData(CF_UNICODETEXT.0 as u32) {
            let hg = HGLOBAL(h.0);
            let max_bytes = GlobalSize(hg).min(2 * 1024 * 1024);
            if max_bytes >= 2 {
                let ptr = GlobalLock(hg) as *const u16;
                if !ptr.is_null() {
                    let max_u16 = max_bytes / 2;
                    let slice = std::slice::from_raw_parts(ptr, max_u16);
                    let len = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
                    let text = String::from_utf16_lossy(&slice[..len]);
                    let _ = GlobalUnlock(hg);
                    if !text.trim().is_empty() {
                        return Some(LockedClipboardRead::Ready(ClipboardPayload::Text(text)));
                    }
                }
            }
        }
    }

    None
}

#[inline]
fn extract_bitfield_channel(px: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let max_val = mask >> shift;
    if max_val == 0 {
        return 0;
    }
    let raw = (px & mask) >> shift;
    if max_val == 255 {
        raw as u8
    } else {
        ((raw as u64 * 255 + (max_val as u64 / 2)) / max_val as u64).min(255) as u8
    }
}

/// Parses uncompressed 24-bit or 32-bit `CF_DIB` / `CF_DIBV5` bytes into top-down 32-bit BGRA,
/// honoring custom `BI_BITFIELDS` R/G/B/A channel masks accurately.
pub fn parse_dib_bytes(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    if bytes.len() < std::mem::size_of::<BITMAPINFOHEADER>() {
        return None;
    }
    let hdr = unsafe { std::ptr::read_unaligned(bytes.as_ptr() as *const BITMAPINFOHEADER) };
    let hdr_size = hdr.biSize as usize;
    if hdr_size < std::mem::size_of::<BITMAPINFOHEADER>() || hdr_size > bytes.len() {
        return None;
    }
    let w = hdr.biWidth;
    let h_signed = hdr.biHeight;
    if w <= 0 || h_signed == 0 || w > 16384 || h_signed.unsigned_abs() > 32768 {
        return None;
    }
    let width = w as u32;
    let height = h_signed.unsigned_abs();
    let top_down = h_signed < 0;
    let bpp = hdr.biBitCount;
    if bpp != 32 && bpp != 24 {
        return None;
    }
    let comp = hdr.biCompression;
    if comp != BI_RGB.0 && comp != BI_BITFIELDS.0 {
        return None;
    }
    // Win32 GDI BI_BITFIELDS is only defined for 16bpp / 32bpp DIBs — reject invalid 24bpp BI_BITFIELDS
    if comp == BI_BITFIELDS.0 && bpp != 32 {
        return None;
    }

    let (bitfield_masks, mask_extra) = if comp == BI_BITFIELDS.0 {
        if hdr_size == 40 {
            if bytes.len() < 52 {
                return None;
            }
            let r = u32::from_le_bytes(bytes[40..44].try_into().ok()?);
            let g = u32::from_le_bytes(bytes[44..48].try_into().ok()?);
            let b = u32::from_le_bytes(bytes[48..52].try_into().ok()?);
            let a = !(r | g | b);
            (Some((r, g, b, a)), 12usize)
        } else if hdr_size >= 56 {
            let r = u32::from_le_bytes(bytes[40..44].try_into().ok()?);
            let g = u32::from_le_bytes(bytes[44..48].try_into().ok()?);
            let b = u32::from_le_bytes(bytes[48..52].try_into().ok()?);
            let a = u32::from_le_bytes(bytes[52..56].try_into().ok()?);
            (Some((r, g, b, a)), 0usize)
        } else {
            return None;
        }
    } else {
        (None, 0usize)
    };

    let palette_bytes = (hdr.biClrUsed as usize).checked_mul(4)?;
    let data_offset = hdr_size.checked_add(mask_extra)?.checked_add(palette_bytes)?;
    let src_stride = (((width as usize * bpp as usize) + 31) / 32) * 4;
    let needed = data_offset.checked_add(src_stride.checked_mul(height as usize)?)?;
    if needed > bytes.len() {
        return None;
    }

    let out_bytes = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    if out_bytes > MAX_DECODED_BYTES {
        return None;
    }
    let mut out = vec![0u8; out_bytes];
    let mut any_non_zero_alpha = false;
    for y in 0..height as usize {
        let src_y = if top_down {
            y
        } else {
            (height as usize) - 1 - y
        };
        let src_row = &bytes[data_offset + src_y * src_stride..data_offset + (src_y + 1) * src_stride];
        let dst_row = &mut out[y * width as usize * 4..(y + 1) * width as usize * 4];
        if bpp == 32 {
            if let Some((rm, gm, bm, am)) = bitfield_masks {
                for x in 0..width as usize {
                    let s = x * 4;
                    let px = u32::from_le_bytes([
                        src_row[s],
                        src_row[s + 1],
                        src_row[s + 2],
                        src_row[s + 3],
                    ]);
                    dst_row[s] = extract_bitfield_channel(px, bm);
                    dst_row[s + 1] = extract_bitfield_channel(px, gm);
                    dst_row[s + 2] = extract_bitfield_channel(px, rm);
                    let a = if am != 0 {
                        extract_bitfield_channel(px, am)
                    } else {
                        0
                    };
                    if a != 0 {
                        any_non_zero_alpha = true;
                    }
                    dst_row[s + 3] = a;
                }
            } else {
                for x in 0..width as usize {
                    let s = x * 4;
                    dst_row[s] = src_row[s];
                    dst_row[s + 1] = src_row[s + 1];
                    dst_row[s + 2] = src_row[s + 2];
                    let a = src_row[s + 3];
                    if a != 0 {
                        any_non_zero_alpha = true;
                    }
                    dst_row[s + 3] = a;
                }
            }
        } else {
            any_non_zero_alpha = true;
            for x in 0..width as usize {
                let s = x * 3;
                let d = x * 4;
                dst_row[d] = src_row[s];
                dst_row[d + 1] = src_row[s + 1];
                dst_row[d + 2] = src_row[s + 2];
                dst_row[d + 3] = 255;
            }
        }
    }
    // Many Windows apps (Snipping Tool / GDI BitBlt) leave alpha byte = 0 on opaque 32-bit DIBs.
    if !any_non_zero_alpha {
        for px in out.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }
    Some((width, height, out))
}

unsafe fn decode_hbitmap_to_bgra(hbmp: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    if hbmp.is_invalid() {
        return None;
    }
    let mut bm = BITMAP::default();
    if GetObjectW(
        hbmp,
        std::mem::size_of::<BITMAP>() as i32,
        Some(&mut bm as *mut BITMAP as *mut c_void),
    ) == 0
    {
        return None;
    }
    let w = bm.bmWidth;
    let h = bm.bmHeight.abs();
    if w <= 0 || h <= 0 || w > 16384 || h > 32768 {
        return None;
    }
    let out_bytes = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
    if out_bytes > MAX_DECODED_BYTES {
        return None;
    }
    let hdc = CreateCompatibleDC(None);
    if hdc.is_invalid() {
        return None;
    }
    let mut bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut out = vec![0u8; out_bytes];
    let lines = GetDIBits(
        hdc,
        hbmp,
        0,
        h as u32,
        Some(out.as_mut_ptr() as *mut c_void),
        &mut bi,
        DIB_RGB_COLORS,
    );
    let _ = DeleteDC(hdc);
    if lines == 0 {
        return None;
    }
    if out.chunks_exact(4).all(|px| px[3] == 0) {
        for px in out.chunks_exact_mut(4) {
            px[3] = 255;
        }
    }
    Some((w as u32, h as u32, out))
}

/// Writes UTF-16 text to the Windows clipboard cleanly (freeing `HGLOBAL` on any error).
pub fn write_text_to_clipboard(text: &str) -> bool {
    if !open_clipboard_retry() {
        return false;
    }
    let ok = unsafe {
        let _ = EmptyClipboard();
        let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
        let bytes = wide.len() * 2;
        if let Some(hmem) = crate::core::win32_util::OwnedHGlobal::alloc_moveable(bytes) {
            let dst = GlobalLock(hmem.raw()) as *mut u16;
            if !dst.is_null() {
                std::ptr::copy_nonoverlapping(wide.as_ptr(), dst, wide.len());
                let _ = GlobalUnlock(hmem.raw());
                if SetClipboardData(CF_UNICODETEXT.0 as u32, HANDLE(hmem.raw().0)).is_ok() {
                    let _ = hmem.disarm();
                    true
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            false
        }
    };
    unsafe {
        let _ = CloseClipboard();
    }
    ok
}

/// Builds a standard bottom-up 32-bit `CF_DIB` payload from top-down BGRA pixels.
pub fn encode_bgra_to_dib(width: u32, height: u32, bgra: &[u8]) -> Option<Vec<u8>> {
    let px_bytes = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    if width == 0 || height == 0 || bgra.len() < px_bytes {
        return None;
    }
    let bi_width = i32::try_from(width).ok()?;
    let bi_height = i32::try_from(height).ok()?;
    let bi_size_image = u32::try_from(px_bytes).ok()?;
    let hdr_size = std::mem::size_of::<BITMAPINFOHEADER>();
    let total_bytes = hdr_size.checked_add(px_bytes)?;
    let hdr = BITMAPINFOHEADER {
        biSize: hdr_size as u32,
        biWidth: bi_width,
        biHeight: bi_height, // bottom-up for universal legacy + modern app compatibility
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB.0,
        biSizeImage: bi_size_image,
        ..Default::default()
    };
    let mut out = vec![0u8; total_bytes];
    unsafe {
        std::ptr::copy_nonoverlapping(
            &hdr as *const BITMAPINFOHEADER as *const u8,
            out.as_mut_ptr(),
            hdr_size,
        );
    }
    let row_bytes = (width as usize) * 4;
    for y in 0..height as usize {
        let src_row = (height as usize - 1 - y) * row_bytes;
        let dst_row = hdr_size + y * row_bytes;
        out[dst_row..dst_row + row_bytes].copy_from_slice(&bgra[src_row..src_row + row_bytes]);
    }
    Some(out)
}

/// Writes a BGRA image to the Windows clipboard in BOTH `CF_DIB` (universal compatibility with
/// WeChat/QQ/Office/Paint) AND registered `"PNG"` format (lossless alpha in Chrome/Figma/Discord).
pub fn write_bgra_image_to_clipboard(width: u32, height: u32, bgra: &[u8]) -> bool {
    let Some(dib) = encode_bgra_to_dib(width, height, bgra) else {
        return false;
    };
    let png = encode_bgra_to_png(width, height, bgra);
    if !open_clipboard_retry() {
        return false;
    }
    let ok = unsafe {
        let _ = EmptyClipboard();
        let mut any_ok = false;
        if let Some(hmem) = crate::core::win32_util::OwnedHGlobal::alloc_moveable(dib.len()) {
            let dst = GlobalLock(hmem.raw()) as *mut u8;
            if !dst.is_null() {
                std::ptr::copy_nonoverlapping(dib.as_ptr(), dst, dib.len());
                let _ = GlobalUnlock(hmem.raw());
                if SetClipboardData(CF_DIB.0 as u32, HANDLE(hmem.raw().0)).is_ok() {
                    let _ = hmem.disarm();
                    any_ok = true;
                }
            }
        }
        if let Some(ref png_bytes) = png {
            let fmt_png = RegisterClipboardFormatW(w!("PNG"));
            if fmt_png != 0 {
                if let Some(hmem) = crate::core::win32_util::OwnedHGlobal::alloc_moveable(png_bytes.len()) {
                    let dst = GlobalLock(hmem.raw()) as *mut u8;
                    if !dst.is_null() {
                        std::ptr::copy_nonoverlapping(png_bytes.as_ptr(), dst, png_bytes.len());
                        let _ = GlobalUnlock(hmem.raw());
                        if SetClipboardData(fmt_png, HANDLE(hmem.raw().0)).is_ok() {
                            let _ = hmem.disarm();
                            any_ok = true;
                        }
                    }
                }
            }
        }
        any_ok
    };
    unsafe {
        let _ = CloseClipboard();
    }
    ok
}

/// Writes file paths to the Windows clipboard as standard `CF_HDROP` (`DROPFILES`).
pub fn write_files_to_clipboard(paths: &[PathBuf]) -> bool {
    if paths.is_empty() {
        return false;
    }
    let mut wide_list: Vec<u16> = Vec::new();
    for p in paths {
        wide_list.extend(p.as_os_str().encode_wide());
        wide_list.push(0);
    }
    wide_list.push(0); // double NUL terminator
    let hdr_size = std::mem::size_of::<DROPFILES>();
    let total = hdr_size + wide_list.len() * 2;
    if !open_clipboard_retry() {
        return false;
    }
    let ok = unsafe {
        let _ = EmptyClipboard();
        if let Some(hmem) = crate::core::win32_util::OwnedHGlobal::alloc_moveable(total) {
            let dst = GlobalLock(hmem.raw()) as *mut u8;
            if !dst.is_null() {
                let df = DROPFILES {
                    pFiles: hdr_size as u32,
                    fWide: true.into(),
                    ..Default::default()
                };
                std::ptr::copy_nonoverlapping(
                    &df as *const DROPFILES as *const u8,
                    dst,
                    hdr_size,
                );
                std::ptr::copy_nonoverlapping(
                    wide_list.as_ptr() as *const u8,
                    dst.add(hdr_size),
                    wide_list.len() * 2,
                );
                let _ = GlobalUnlock(hmem.raw());
                if SetClipboardData(CF_HDROP.0 as u32, HANDLE(hmem.raw().0)).is_ok() {
                    let _ = hmem.disarm();
                    true
                } else {
                    false
                }
            } else {
                false
            }
        } else {
            false
        }
    };
    unsafe {
        let _ = CloseClipboard();
    }
    ok
}

/// Opens a native Windows 11 Save File dialog defaulting to `*.png` on a dedicated STA thread
/// and writes the encoded PNG file to disk.
pub fn save_bgra_png_dialog_async(width: u32, height: u32, bgra: Vec<u8>, default_name: String) {
    thread::spawn(move || {
        let _com = crate::core::win32_util::ComGuard::init_sta();
        if let Some(path) = save_png_dialog(&default_name) {
            if let Some(png) = encode_bgra_to_png(width, height, &bgra) {
                let _ = std::fs::write(path, png);
            }
        }
    });
}

fn save_png_dialog(default_name: &str) -> Option<PathBuf> {
    unsafe {
        let dialog: IFileSaveDialog =
            CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).ok()?;
        let opts = dialog.GetOptions().ok()?;
        let _ = dialog.SetOptions(opts | FOS_OVERWRITEPROMPT | FOS_FORCEFILESYSTEM);
        let _ = dialog.SetTitle(w!("保存截图为 PNG"));
        let filters = [COMDLG_FILTERSPEC {
            pszName: w!("PNG 图片 (*.png)"),
            pszSpec: w!("*.png"),
        }];
        let _ = dialog.SetFileTypes(&filters);
        let _ = dialog.SetDefaultExtension(w!("png"));
        let wide_name: Vec<u16> = default_name
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let _ = dialog.SetFileName(PCWSTR(wide_name.as_ptr()));
        if dialog.Show(None).is_err() {
            return None;
        }
        let item = dialog.GetResult().ok()?;
        let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
        let s = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0 as *const _));
        s.map(PathBuf::from)
    }
}

/// Restores focus cleanly to `prev_hwnd` and dispatches a synthetic `Ctrl + V` keystroke
/// on a short-lived worker thread (releasing any held Alt/Shift/Win modifiers so `Alt + V`
/// never collides with `Ctrl + V`).
pub fn paste_into_window_async(prev_hwnd: HWND) {
    let raw = prev_hwnd.0 as isize;
    thread::spawn(move || {
        let target = HWND(raw as *mut c_void);
        unsafe {
            if !target.is_invalid() && IsWindow(target).as_bool() {
                if IsIconic(target).as_bool() {
                    let _ = ShowWindow(target, SW_RESTORE);
                }
                let _ = AllowSetForegroundWindow(ASFW_ANY);
                let fg = GetForegroundWindow();
                let fg_tid = if !fg.is_invalid() {
                    GetWindowThreadProcessId(fg, None)
                } else {
                    0
                };
                let cur_tid = GetCurrentThreadId();
                let attached = fg_tid != 0
                    && fg_tid != cur_tid
                    && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
                let _ = BringWindowToTop(target);
                let _ = SetForegroundWindow(target);
                if attached {
                    let _ = AttachThreadInput(cur_tid, fg_tid, false);
                }
            }
            thread::sleep(Duration::from_millis(55));

            // Release any held Alt / Shift / Win modifiers cleanly before pressing Ctrl + V
            let mut inputs: Vec<INPUT> = Vec::with_capacity(12);
            for vk in [VK_MENU, VK_LMENU, VK_RMENU, VK_SHIFT, VK_LSHIFT, VK_RSHIFT, VK_LWIN, VK_RWIN] {
                if (GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000) != 0 {
                    inputs.push(key_input(vk, true));
                }
            }
            inputs.push(key_input(VK_CONTROL, false));
            inputs.push(key_input(VK_V, false));
            inputs.push(key_input(VK_V, true));
            inputs.push(key_input(VK_CONTROL, true));
            let _ = SendInput(&inputs, std::mem::size_of::<INPUT>() as i32);
        }
    });
}

fn key_input(vk: VIRTUAL_KEY, key_up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: if key_up { KEYEVENTF_KEYUP } else { Default::default() },
                ..Default::default()
            },
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_and_dib_codecs_roundtrip_bgra_pixels_losslessly() {
        let _com = crate::core::win32_util::ComGuard::init_sta();
        let w = 16u32;
        let h = 12u32;
        let mut bgra = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                bgra.push(((x * 15) & 0xFF) as u8); // B
                bgra.push(((y * 20) & 0xFF) as u8); // G
                bgra.push((((x + y) * 9) & 0xFF) as u8); // R
                bgra.push(255); // A
            }
        }

        // 1. WIC PNG lossless roundtrip
        let png = encode_bgra_to_png(w, h, &bgra).expect("WIC PNG encode failed");
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G']));
        let (dw, dh, decoded) = decode_png_to_bgra(&png).expect("WIC PNG decode failed");
        assert_eq!((dw, dh), (w, h));
        assert_eq!(decoded, bgra);

        // 2. CF_DIB roundtrip
        let dib = encode_bgra_to_dib(w, h, &bgra).expect("DIB encode failed");
        let (bw, bh, dib_decoded) = parse_dib_bytes(&dib).expect("DIB decode failed");
        assert_eq!((bw, bh), (w, h));
        assert_eq!(dib_decoded, bgra);

        // 3. Thumbnail preserves aspect ratio cleanly
        let (tw, th, thumb) = make_thumbnail_pbgra(w, h, &bgra, 8, 8);
        assert_eq!((tw, th), (8, 6));
        assert_eq!(thumb.len(), (tw * th * 4) as usize);

        // 4. Password manager filter
        assert!(is_password_manager_exe(r"c:\program files\keepassxc\keepassxc.exe"));
        assert!(is_password_manager_exe(r"c:\users\u\appdata\local\1password\1password.exe"));
        assert!(!is_password_manager_exe(r"c:\program files\google\chrome\chrome.exe"));
    }

    #[test]
    fn dib_bitfields_respects_channel_masks_and_rejects_24bpp_bitfields() {
        // Build a 1x1 32bpp top-down BI_BITFIELDS DIB with RGBA masks (R=0x000000FF, G=0x0000FF00, B=0x00FF0000)
        let mut dib = Vec::new();
        let hdr = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: 1,
            biHeight: -1,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_BITFIELDS.0,
            biSizeImage: 4,
            ..Default::default()
        };
        let hdr_bytes = unsafe {
            std::slice::from_raw_parts(
                &hdr as *const BITMAPINFOHEADER as *const u8,
                std::mem::size_of::<BITMAPINFOHEADER>(),
            )
        };
        dib.extend_from_slice(hdr_bytes);
        dib.extend_from_slice(&0x0000_00FFu32.to_le_bytes()); // R mask
        dib.extend_from_slice(&0x0000_FF00u32.to_le_bytes()); // G mask
        dib.extend_from_slice(&0x00FF_0000u32.to_le_bytes()); // B mask
        // Pixel: R=0x11, G=0x22, B=0x33, A=0xFF -> little-endian u32 = 0xFF332211
        dib.extend_from_slice(&[0x11, 0x22, 0x33, 0xFF]);

        let (dw, dh, bgra) = parse_dib_bytes(&dib).expect("32bpp BI_BITFIELDS must decode");
        assert_eq!((dw, dh), (1, 1));
        assert_eq!(bgra, vec![0x33, 0x22, 0x11, 0xFF]);

        // 24bpp BI_BITFIELDS is invalid in Win32 DIB spec and must be rejected cleanly
        let mut bad_hdr = hdr;
        bad_hdr.biBitCount = 24;
        let bad_hdr_bytes = unsafe {
            std::slice::from_raw_parts(
                &bad_hdr as *const BITMAPINFOHEADER as *const u8,
                std::mem::size_of::<BITMAPINFOHEADER>(),
            )
        };
        let mut bad_dib = Vec::from(bad_hdr_bytes);
        bad_dib.extend_from_slice(&[0u8; 16]);
        assert!(parse_dib_bytes(&bad_dib).is_none());
    }
}
