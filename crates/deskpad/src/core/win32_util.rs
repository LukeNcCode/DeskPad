use std::cell::RefCell;
use std::ffi::{c_void, OsStr};
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use windows::core::w;
use windows::Win32::Foundation::{GlobalFree, HGLOBAL, HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Gdi::{DeleteObject, HBITMAP, HGDIOBJ};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows::Win32::System::Com::{
    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_MULTITHREADED,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
};
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_KEYUP, SendInput, SetActiveWindow, VIRTUAL_KEY, VK_LMENU, VK_MENU, VK_RMENU,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, BringWindowToTop, DestroyWindow, GetForegroundWindow,
    GetWindowLongPtrW, GetWindowThreadProcessId, GWLP_USERDATA, IsHungAppWindow,
    SetForegroundWindow, SetWindowLongPtrW,
};

const CF_UNICODETEXT_U32: u32 = 13;
/// Magic `dwExtraInfo` tag on DeskPad's synthetic mask/unlock keystrokes so `WH_KEYBOARD_LL`
/// ignores its own injected events without risking feedback loops.
pub const DESKPAD_MASK_TAG: usize = 0x4450_574B; // "DPWK"
/// Official Windows-unassigned virtual key code used by PowerToys & AutoHotkey (#MenuMaskKey)
/// to cleanly cancel the Windows Start Menu / foreground Alt Menu without sticking modifiers.
pub const VK_MENU_MASK: VIRTUAL_KEY = VIRTUAL_KEY(0xE8);

/// RAII wrapper for a newly created `HWND` that destroys the window if initialization fails early.
pub struct OwnedHwnd(HWND);

impl OwnedHwnd {
    pub fn new(hwnd: HWND) -> Self {
        Self(hwnd)
    }

    #[inline]
    pub fn raw(&self) -> HWND {
        self.0
    }

    #[inline]
    pub fn disarm(mut self) -> HWND {
        let h = self.0;
        self.0 = HWND::default();
        h
    }
}

impl Drop for OwnedHwnd {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DestroyWindow(self.0);
            }
            self.0 = HWND::default();
        }
    }
}

/// RAII COM initialization guard that calls `CoUninitialize()` ONLY when `CoInitializeEx` succeeded.
pub struct ComGuard {
    initialized: bool,
}

impl ComGuard {
    pub fn init_sta() -> Self {
        let initialized = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() };
        Self { initialized }
    }

    #[allow(dead_code)]
    pub fn init_mta() -> Self {
        let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).is_ok() };
        Self { initialized }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.initialized {
            unsafe {
                CoUninitialize();
            }
            self.initialized = false;
        }
    }
}

/// RAII wrapper for a `GlobalAlloc(GMEM_MOVEABLE, ...)` block that frees it on error unless
/// disarmed after ownership transfers to the OS clipboard (`SetClipboardData`).
pub struct OwnedHGlobal(HGLOBAL);

impl OwnedHGlobal {
    pub fn alloc_moveable(bytes: usize) -> Option<Self> {
        let h = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes).ok()? };
        if h.0.is_null() {
            return None;
        }
        Some(Self(h))
    }

    #[inline]
    pub fn raw(&self) -> HGLOBAL {
        self.0
    }

    #[inline]
    pub fn disarm(mut self) -> HGLOBAL {
        let h = self.0;
        self.0 = HGLOBAL::default();
        h
    }
}

impl Drop for OwnedHGlobal {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            unsafe {
                let _ = GlobalFree(self.0);
            }
            self.0 = HGLOBAL::default();
        }
    }
}

/// RAII wrapper for a GDI `HBITMAP` calling `DeleteObject` on drop.
pub struct OwnedHBitmap(HBITMAP);

impl OwnedHBitmap {
    pub fn new(h: HBITMAP) -> Self {
        Self(h)
    }

    #[inline]
    pub fn raw(&self) -> HBITMAP {
        self.0
    }

    #[inline]
    pub fn is_valid(&self) -> bool {
        !self.0.is_invalid()
    }
}

impl Drop for OwnedHBitmap {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0.0));
            }
            self.0 = HBITMAP::default();
        }
    }
}

pub fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn path_to_wide(p: &Path) -> Vec<u16> {
    OsStr::new(p).encode_wide().chain(std::iter::once(0)).collect()
}

fn windows_directory() -> PathBuf {
    unsafe {
        let mut buf = [0u16; 260];
        let len = GetWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) as usize;
        if len > 0 && len < buf.len() {
            return PathBuf::from(String::from_utf16_lossy(&buf[..len]));
        }
    }
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
}

fn system32_directory() -> PathBuf {
    unsafe {
        let mut buf = [0u16; 260];
        let len = GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32) as usize;
        if len > 0 && len < buf.len() {
            return PathBuf::from(String::from_utf16_lossy(&buf[..len]));
        }
    }
    windows_directory().join("System32")
}

/// Resolves an executable strictly inside `%SystemRoot%` (e.g. `explorer.exe`) via `GetWindowsDirectoryW`.
pub fn windows_exe(exe_name: &str) -> PathBuf {
    windows_directory().join(exe_name)
}

/// Resolves an executable strictly inside `%SystemRoot%\System32` via `GetSystemDirectoryW` so
/// callers never rely on untrusted `PATH` or environment variables when spawning system utilities.
pub fn system32_exe(exe_name: &str) -> PathBuf {
    system32_directory().join(exe_name)
}

/// Resolves `%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe`.
pub fn system_powershell_exe() -> PathBuf {
    system32_directory()
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe")
}

/// Returns `true` if `path` itself is a Windows reparse point (symlink or junction).
pub fn is_reparse_point(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .map(|m| (m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0)
        .unwrap_or(false)
}

/// Returns `true` if `path` or ANY existing ancestor component from the volume root down to `path`
/// is a Windows reparse point (junction / symlink).
pub fn has_reparse_point_in_ancestors(path: &Path) -> bool {
    let mut cur = PathBuf::new();
    for comp in path.components() {
        cur.push(comp.as_os_str());
        if matches!(comp, std::path::Component::Prefix(_) | std::path::Component::RootDir) {
            continue;
        }
        if is_reparse_point(&cur) {
            return true;
        }
    }
    false
}

/// Creates `dir` (and any missing ancestors) ONLY after verifying no existing ancestor is a
/// Windows reparse point, then verifies `dir` itself is not a reparse point.
pub fn safe_create_dir_all(dir: &Path) -> std::io::Result<()> {
    if dir.as_os_str().is_empty() {
        return Ok(());
    }
    if has_reparse_point_in_ancestors(dir) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "refusing to traverse or create directory under a reparse point",
        ));
    }
    fs::create_dir_all(dir)?;
    if has_reparse_point_in_ancestors(dir) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "directory became a reparse point after creation",
        ));
    }
    Ok(())
}

/// Returns `true` (fail-closed) if `target` is NOT strictly under `base` (case-insensitive on
/// Windows), OR if `base`, any ancestor of `base`, `target`, or any intermediate component between
/// `base` and `target` is a Windows reparse point.
pub fn has_reparse_point_under(base: &Path, target: &Path) -> bool {
    if has_reparse_point_in_ancestors(base) || is_reparse_point(target) {
        return true;
    }
    let base_comps: Vec<std::path::Component<'_>> = base.components().collect();
    let target_comps: Vec<std::path::Component<'_>> = target.components().collect();
    if base_comps.is_empty() || target_comps.len() < base_comps.len() {
        return true;
    }
    for (bc, tc) in base_comps.iter().zip(target_comps.iter()) {
        let bs = bc.as_os_str().to_string_lossy();
        let ts = tc.as_os_str().to_string_lossy();
        if !bs.eq_ignore_ascii_case(&ts) {
            return true;
        }
    }
    let mut cur = base.to_path_buf();
    for comp in &target_comps[base_comps.len()..] {
        if matches!(comp, std::path::Component::ParentDir) {
            return true;
        }
        cur.push(comp.as_os_str());
        if is_reparse_point(&cur) {
            return true;
        }
    }
    false
}

/// Securely zeroes a byte slice in place using volatile writes so the compiler cannot elide it.
pub fn zeroize_bytes(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        unsafe {
            std::ptr::write_volatile(b, 0);
        }
    }
    std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
}

/// Safely reads `CF_UNICODETEXT` from the Windows clipboard with strict `GlobalSize` bounds
/// and guaranteed `GlobalUnlock` / `CloseClipboard` pairing.
pub fn read_clipboard_text_safe(max_chars: usize) -> Option<String> {
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT_U32).is_err() {
            return None;
        }
        if OpenClipboard(HWND::default()).is_err() {
            return None;
        }
        let mut out = None;
        if let Ok(h) = GetClipboardData(CF_UNICODETEXT_U32) {
            let hg = HGLOBAL(h.0);
            let byte_size = GlobalSize(hg);
            if byte_size >= 2 {
                let ptr = GlobalLock(hg) as *const u16;
                if !ptr.is_null() {
                    let max_units = (byte_size / 2).min(max_chars);
                    let slice = std::slice::from_raw_parts(ptr, max_units);
                    let len = slice.iter().position(|&c| c == 0).unwrap_or(max_units);
                    let s = String::from_utf16_lossy(&slice[..len]);
                    if !s.is_empty() {
                        out = Some(s);
                    }
                    let _ = GlobalUnlock(hg);
                }
            }
        }
        let _ = CloseClipboard();
        out
    }
}

#[inline]
fn make_tagged_key_input(vk: VIRTUAL_KEY, flags: KEYBD_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: flags,
                dwExtraInfo: DESKPAD_MASK_TAG,
                ..Default::default()
            },
        },
    }
}

/// Builds the masked synthetic key sequence used when Windows Foreground Lock refuses
/// `SetForegroundWindow`:
/// - When neither Alt key is held, wraps `VK_MENU` with `VK_MENU_MASK (0xE8)` down/up so the
///   foreground app's menu bar / Ribbon KeyTips are never activated.
/// - When only Right Alt is held, wraps `VK_LMENU` with `VK_MENU_MASK`.
/// - When Left Alt is already held, avoids injecting `VK_RMENU` (which maps to `Ctrl+Alt` on
///   international AltGr layouts) and avoids releasing the user's held `VK_LMENU`; emits only a
///   harmless `VK_MENU_MASK` pulse tagged with `DESKPAD_MASK_TAG`.
fn build_foreground_unlock_inputs(lalt_down: bool, ralt_down: bool) -> ([INPUT; 4], usize) {
    let empty = make_tagged_key_input(VK_MENU_MASK, KEYBD_EVENT_FLAGS::default());
    let mut inputs = [empty; 4];
    if !lalt_down {
        let alt_vk = if ralt_down { VK_LMENU } else { VK_MENU };
        inputs[0] = make_tagged_key_input(alt_vk, KEYBD_EVENT_FLAGS::default());
        inputs[1] = make_tagged_key_input(VK_MENU_MASK, KEYBD_EVENT_FLAGS::default());
        inputs[2] = make_tagged_key_input(VK_MENU_MASK, KEYEVENTF_KEYUP);
        inputs[3] = make_tagged_key_input(alt_vk, KEYEVENTF_KEYUP);
        (inputs, 4)
    } else {
        inputs[0] = make_tagged_key_input(VK_MENU_MASK, KEYBD_EVENT_FLAGS::default());
        inputs[1] = make_tagged_key_input(VK_MENU_MASK, KEYEVENTF_KEYUP);
        (inputs, 2)
    }
}

/// Reliably activates a window across thread input queues (for Spotlight / Launchpad / Flyout),
/// including when foreground focus sits in an AppContainer (`StartMenuExperienceHost.exe`) or
/// elevated (High IL) process where `AttachThreadInput` may be rejected by Windows UIPI.
pub fn force_activate_window(hwnd: HWND) {
    unsafe {
        let mut target_pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut target_pid));
        if target_pid != 0 {
            let _ = AllowSetForegroundWindow(target_pid);
        }
        let fg = GetForegroundWindow();
        let fg_tid = if !fg.is_invalid() && fg != hwnd && !IsHungAppWindow(fg).as_bool() {
            GetWindowThreadProcessId(fg, None)
        } else {
            0
        };
        let cur_tid = GetCurrentThreadId();
        let attached = fg_tid != 0
            && fg_tid != cur_tid
            && AttachThreadInput(fg_tid, cur_tid, true).as_bool();
        let _ = SetForegroundWindow(hwnd);
        let _ = BringWindowToTop(hwnd);
        let _ = SetActiveWindow(hwnd);
        if attached {
            let _ = AttachThreadInput(fg_tid, cur_tid, false);
        }

        // Fallback when Windows Foreground Lock refuses `SetForegroundWindow` (e.g. AppContainer
        // Start Menu or elevated foreground window): inject a `VK_MENU_MASK`-protected unlock
        // sequence tagged with `DESKPAD_MASK_TAG` so our hook ignores it and menus never activate.
        if GetForegroundWindow() != hwnd {
            let lalt_down = (GetAsyncKeyState(VK_LMENU.0 as i32) as u16 & 0x8000) != 0;
            let ralt_down = (GetAsyncKeyState(VK_RMENU.0 as i32) as u16 & 0x8000) != 0;
            let (inputs, count) = build_foreground_unlock_inputs(lalt_down, ralt_down);
            let _ = SendInput(&inputs[..count], std::mem::size_of::<INPUT>() as i32);
            let _ = SetForegroundWindow(hwnd);
            let _ = BringWindowToTop(hwnd);
            let _ = SetActiveWindow(hwnd);
        }
    }
}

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
    pv_data: *mut c_void,
    cb_data: usize,
}

type SetWindowCompositionAttributeFn =
    unsafe extern "system" fn(HWND, *mut WindowCompositionAttribData) -> i32;

const WCA_ACCENT_POLICY: u32 = 19;

/// Single shared wrapper around undocumented `user32!SetWindowCompositionAttribute`.
pub fn set_window_accent_policy(
    hwnd: HWND,
    accent_state: u32,
    accent_flags: u32,
    gradient_color: u32,
) -> bool {
    unsafe {
        let Ok(hmod) = GetModuleHandleW(w!("user32.dll")) else {
            return false;
        };
        let Some(proc_addr) =
            GetProcAddress(hmod, windows::core::s!("SetWindowCompositionAttribute"))
        else {
            return false;
        };
        let func: SetWindowCompositionAttributeFn = std::mem::transmute(proc_addr);
        let mut policy = AccentPolicy {
            accent_state,
            accent_flags,
            gradient_color,
            animation_id: 0,
        };
        let mut data = WindowCompositionAttribData {
            attrib: WCA_ACCENT_POLICY,
            pv_data: &mut policy as *mut _ as *mut c_void,
            cb_data: std::mem::size_of::<AccentPolicy>(),
        };
        func(hwnd, &mut data) != 0
    }
}

// Kernel32 / Crypt32 minimal FFI for ANSI codepage decoding (GBK schtasks output) & DPAPI encryption.
#[repr(C)]
struct DataBlob {
    cb_data: u32,
    pb_data: *mut u8,
}

const CP_ACP: u32 = 0;
const CRYPTPROTECT_UI_FORBIDDEN: u32 = 0x1;

#[link(name = "kernel32")]
extern "system" {
    fn MultiByteToWideChar(
        code_page: u32,
        flags: u32,
        multi_byte_str: *const u8,
        cb_multi_byte: i32,
        wide_char_str: *mut u16,
        cch_wide_char: i32,
    ) -> i32;
    fn LocalFree(hmem: *mut c_void) -> *mut c_void;
    fn GetSystemDirectoryW(lp_buffer: *mut u16, u_size: u32) -> u32;
    fn GetWindowsDirectoryW(lp_buffer: *mut u16, u_size: u32) -> u32;
}

#[link(name = "crypt32")]
extern "system" {
    fn CryptProtectData(
        p_data_in: *const DataBlob,
        sz_data_descr: *const u16,
        p_optional_entropy: *const DataBlob,
        pv_reserved: *mut c_void,
        p_prompt_struct: *mut c_void,
        dw_flags: u32,
        p_data_out: *mut DataBlob,
    ) -> i32;
    fn CryptUnprotectData(
        p_data_in: *const DataBlob,
        ppsz_data_descr: *mut *mut u16,
        p_optional_entropy: *const DataBlob,
        pv_reserved: *mut c_void,
        p_prompt_struct: *mut c_void,
        dw_flags: u32,
        p_data_out: *mut DataBlob,
    ) -> i32;
}

/// Combines Windows `WM_CHAR` UTF-16 code units into Unicode scalar values so surrogate pairs
/// (supplementary CJK ideographs like `𠮷` and emoji like `🚀`) are never dropped.
pub fn decode_utf16_wm_char(pending_high: &mut Option<u16>, code_unit: u32) -> Option<char> {
    if (0xD800..=0xDBFF).contains(&code_unit) {
        *pending_high = Some(code_unit as u16);
        return None;
    }
    if (0xDC00..=0xDFFF).contains(&code_unit) {
        let hi = pending_high.take()? as u32;
        let cp = 0x10000 + (((hi - 0xD800) << 10) | (code_unit - 0xDC00));
        return char::from_u32(cp);
    }
    *pending_high = None;
    char::from_u32(code_unit)
}

/// Decodes console/command output that may be UTF-8 or the host Windows ANSI codepage (e.g., GBK/CP936).
pub fn decode_windows_output(bytes: &[u8]) -> String {
    if let Ok(s) = std::str::from_utf8(bytes) {
        return s.to_string();
    }
    if bytes.is_empty() {
        return String::new();
    }
    let Ok(in_len) = i32::try_from(bytes.len()) else {
        return String::from_utf8_lossy(bytes).into_owned();
    };
    unsafe {
        let needed = MultiByteToWideChar(CP_ACP, 0, bytes.as_ptr(), in_len, std::ptr::null_mut(), 0);
        if needed <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        let mut wide = vec![0u16; needed as usize];
        let written = MultiByteToWideChar(
            CP_ACP,
            0,
            bytes.as_ptr(),
            in_len,
            wide.as_mut_ptr(),
            needed,
        );
        if written <= 0 {
            return String::from_utf8_lossy(bytes).into_owned();
        }
        String::from_utf16_lossy(&wide[..written as usize])
    }
}

/// Encrypts sensitive user data at rest using Windows DPAPI bound to the current user account.
pub fn dpapi_protect(plaintext: &[u8]) -> Option<Vec<u8>> {
    let cb = u32::try_from(plaintext.len()).ok()?;
    let mut in_buf = plaintext.to_vec();
    let in_blob = DataBlob {
        cb_data: cb,
        pb_data: in_buf.as_mut_ptr(),
    };
    let mut out_blob = DataBlob {
        cb_data: 0,
        pb_data: std::ptr::null_mut(),
    };
    unsafe {
        let ok = CryptProtectData(
            &in_blob,
            std::ptr::null(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        );
        zeroize_bytes(&mut in_buf);
        if ok == 0 || out_blob.pb_data.is_null() {
            return None;
        }
        let out = std::slice::from_raw_parts(out_blob.pb_data, out_blob.cb_data as usize).to_vec();
        LocalFree(out_blob.pb_data as *mut c_void);
        Some(out)
    }
}

/// Decrypts DPAPI-protected bytes encrypted for the current user account.
pub fn dpapi_unprotect(ciphertext: &[u8]) -> Option<Vec<u8>> {
    let cb = u32::try_from(ciphertext.len()).ok()?;
    let mut in_buf = ciphertext.to_vec();
    let in_blob = DataBlob {
        cb_data: cb,
        pb_data: in_buf.as_mut_ptr(),
    };
    let mut out_blob = DataBlob {
        cb_data: 0,
        pb_data: std::ptr::null_mut(),
    };
    unsafe {
        let ok = CryptUnprotectData(
            &in_blob,
            std::ptr::null_mut(),
            std::ptr::null(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            CRYPTPROTECT_UI_FORBIDDEN,
            &mut out_blob,
        );
        if ok == 0 || out_blob.pb_data.is_null() {
            return None;
        }
        let plain_slice = std::slice::from_raw_parts_mut(out_blob.pb_data, out_blob.cb_data as usize);
        let out = plain_slice.to_vec();
        zeroize_bytes(plain_slice);
        LocalFree(out_blob.pb_data as *mut c_void);
        Some(out)
    }
}

/// Minimal hex encoding/decoding for DPAPI ciphertext serialization without extra crates.
pub fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0F) as usize] as char);
    }
    out
}

pub fn decode_hex(s: &str) -> Option<Vec<u8>> {
    let bytes = s.as_bytes();
    if bytes.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let hi = hex_nibble(pair[0])?;
        let lo = hex_nibble(pair[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

#[inline]
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[allow(dead_code)]
pub fn post_empty(hwnd: HWND, msg: u32) {
    unsafe {
        if !hwnd.is_invalid() {
            let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(
                hwnd,
                msg,
                WPARAM(0),
                LPARAM(0),
            );
        }
    }
}

/// Stores a strong `Rc<RefCell<T>>` reference in `hwnd`'s `GWLP_USERDATA`.
/// Eliminates `Box<T>` raw-pointer invalidation and `&mut *ptr` re-entrancy UB.
/// Caller MUST pair with `unbind_wnd_rc::<T>(hwnd)` before `DestroyWindow(hwnd)`.
pub unsafe fn bind_wnd_rc<T>(hwnd: HWND, rc: &Rc<RefCell<T>>) {
    let prev = SetWindowLongPtrW(hwnd, GWLP_USERDATA, Rc::into_raw(Rc::clone(rc)) as isize);
    if prev != 0 {
        drop(Rc::from_raw(prev as *const RefCell<T>));
    }
}

/// Atomically detaches and drops the `Rc<RefCell<T>>` stored in `hwnd`'s `GWLP_USERDATA`.
/// MUST be called BEFORE `ShowWindow`/`DestroyWindow` during teardown.
pub unsafe fn unbind_wnd_rc<T>(hwnd: HWND) {
    if !hwnd.is_invalid() {
        let prev = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        if prev != 0 {
            drop(Rc::from_raw(prev as *const RefCell<T>));
        }
    }
}

/// Clones an owning `Rc<RefCell<T>>` from `hwnd`'s `GWLP_USERDATA` for the duration of a WndProc
/// call, guaranteeing zero Use-After-Free even across nested modal loops (`TrackPopupMenu`).
pub unsafe fn clone_wnd_rc<T>(hwnd: HWND) -> Option<Rc<RefCell<T>>> {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const RefCell<T>;
    if ptr.is_null() {
        return None;
    }
    Rc::increment_strong_count(ptr);
    Some(Rc::from_raw(ptr))
}

/// Thread-safe `Arc<T>` counterpart to `bind_wnd_rc` (for `TrayProxy` interior-mutability state).
pub unsafe fn bind_wnd_arc<T>(hwnd: HWND, arc: &Arc<T>) {
    let prev = SetWindowLongPtrW(hwnd, GWLP_USERDATA, Arc::into_raw(Arc::clone(arc)) as isize);
    if prev != 0 {
        drop(Arc::from_raw(prev as *const T));
    }
}

/// Atomically detaches and drops the `Arc<T>` stored in `hwnd`'s `GWLP_USERDATA`.
pub unsafe fn unbind_wnd_arc<T>(hwnd: HWND) {
    if !hwnd.is_invalid() {
        let prev = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        if prev != 0 {
            drop(Arc::from_raw(prev as *const T));
        }
    }
}

/// Clones an owning `Arc<T>` from `hwnd`'s `GWLP_USERDATA` for a WndProc call without ever
/// constructing `&mut T`.
pub unsafe fn clone_wnd_arc<T>(hwnd: HWND) -> Option<Arc<T>> {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const T;
    if ptr.is_null() {
        return None;
    }
    Arc::increment_strong_count(ptr);
    Some(Arc::from_raw(ptr))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dpapi_roundtrip_protects_and_restores_payload() {
        let secret = b"DeskPad_Secret_Token_2026_!@#";
        let enc = dpapi_protect(secret).expect("DPAPI protect should succeed");
        assert_ne!(enc.as_slice(), secret);
        let dec = dpapi_unprotect(&enc).expect("DPAPI unprotect should succeed");
        assert_eq!(dec.as_slice(), secret);
    }

    #[test]
    fn hex_roundtrip_and_invalid_rejected() {
        let raw = [0x00u8, 0xAB, 0xCD, 0xEF, 0x19];
        let hex = encode_hex(&raw);
        assert_eq!(hex, "00abcdef19");
        assert_eq!(decode_hex(&hex).unwrap(), raw);
        assert!(decode_hex("abc").is_none());
        assert!(decode_hex("zz").is_none());
    }

    #[test]
    fn system32_exe_resolves_absolute_path() {
        let p = system32_exe("schtasks.exe");
        assert!(p.is_absolute());
        assert!(p.to_string_lossy().to_ascii_lowercase().ends_with(r"\system32\schtasks.exe"));
        let exp = windows_exe("explorer.exe");
        assert!(exp.is_absolute());
        assert!(exp.to_string_lossy().to_ascii_lowercase().ends_with(r"\explorer.exe"));
    }

    #[test]
    fn has_reparse_point_under_fails_closed_outside_base_and_is_case_insensitive() {
        let tmp = std::env::temp_dir();
        let child = tmp.join("deskpad_nonexistent_child_check.txt");
        assert!(
            !has_reparse_point_under(&tmp, &child),
            "Normal child under temp_dir should be accepted"
        );
        let upper_tmp = PathBuf::from(tmp.to_string_lossy().to_ascii_uppercase());
        assert!(
            !has_reparse_point_under(&upper_tmp, &child),
            "Case-different Windows base prefix must still match"
        );
        assert!(
            has_reparse_point_under(&tmp, Path::new(r"C:\Windows\System32\cmd.exe")),
            "Path outside base MUST fail closed (true)"
        );
    }

    #[test]
    fn foreground_unlock_inputs_wrap_alt_with_menu_mask_and_avoid_ralt() {
        let unpack = |inputs: &[INPUT]| -> Vec<(VIRTUAL_KEY, bool, usize)> {
            inputs
                .iter()
                .map(|inp| {
                    let ki = unsafe { inp.Anonymous.ki };
                    (
                        ki.wVk,
                        (ki.dwFlags & KEYEVENTF_KEYUP) != KEYBD_EVENT_FLAGS::default(),
                        ki.dwExtraInfo,
                    )
                })
                .collect()
        };

        let (seq, len) = build_foreground_unlock_inputs(false, false);
        assert_eq!(len, 4);
        assert_eq!(
            unpack(&seq[..len]),
            vec![
                (VK_MENU, false, DESKPAD_MASK_TAG),
                (VK_MENU_MASK, false, DESKPAD_MASK_TAG),
                (VK_MENU_MASK, true, DESKPAD_MASK_TAG),
                (VK_MENU, true, DESKPAD_MASK_TAG),
            ]
        );

        let (seq, len) = build_foreground_unlock_inputs(false, true);
        assert_eq!(len, 4);
        assert_eq!(
            unpack(&seq[..len]),
            vec![
                (VK_LMENU, false, DESKPAD_MASK_TAG),
                (VK_MENU_MASK, false, DESKPAD_MASK_TAG),
                (VK_MENU_MASK, true, DESKPAD_MASK_TAG),
                (VK_LMENU, true, DESKPAD_MASK_TAG),
            ]
        );

        for ralt_down in [false, true] {
            let (seq, len) = build_foreground_unlock_inputs(true, ralt_down);
            assert_eq!(len, 2);
            assert_eq!(
                unpack(&seq[..len]),
                vec![
                    (VK_MENU_MASK, false, DESKPAD_MASK_TAG),
                    (VK_MENU_MASK, true, DESKPAD_MASK_TAG),
                ]
            );
            assert!(
                seq[..len].iter().all(|inp| unsafe { inp.Anonymous.ki.wVk } != VK_RMENU),
                "must never inject VK_RMENU when AltGr layouts may interpret it as Ctrl+Alt"
            );
        }
    }
}
