use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::FromRawHandle;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use windows::core::{PCWSTR, w};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_MORE_DATA, GENERIC_READ, GetLastError, HANDLE, HWND,
    LPARAM, WPARAM,
};
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_ADDREQ_FLAG_ADD,
    WINHTTP_ADDREQ_FLAG_REPLACE, WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS,
    WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP,
    WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::Win32::Security::{
    ACCESS_ALLOWED_ACE, ACE_HEADER, ACL, CreateWellKnownSid, EqualSid, GetAce,
    GetSecurityDescriptorControl, GetSecurityDescriptorDacl, GetSecurityDescriptorOwner,
    PSECURITY_DESCRIPTOR, PSID, SE_DACL_PRESENT, SE_DACL_PROTECTED, SECURITY_ATTRIBUTES,
    WinBuiltinAdministratorsSid, WinLocalSystemSid,
};
use windows::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_DIRECTORY,
    FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, GetFileInformationByHandle,
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW, OPEN_EXISTING,
};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_ProgramData, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, SW_SHOWNORMAL, WM_APP};

use crate::core::win32_util;

const MIN_INSTALLER_SIZE: u64 = 512 * 1024;
const MAX_INSTALLER_SIZE: u64 = 200 * 1024 * 1024;

/// Posted to `dock_hwnd` whenever auto-update check/download/install state changes.
pub const WM_UPDATE_STATE_CHANGED: u32 = WM_APP + 57;

/// Current DeskPad release version (single source of truth synced with `Cargo.toml`).
pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");

/// Official GitHub repository (`owner/repo`) hosting DeskPad Releases.
pub const GITHUB_REPO: &str = "LukeNcCode/DeskPad";

/// Built-in China GitHub acceleration nodes for Releases metadata (`api.github.com`)
/// followed by direct GitHub (automatically respects Windows system proxy when present).
pub const API_MIRROR_NODES: &[(&str, &str)] = &[
    ("GH-Proxy 加速", "https://gh-proxy.com/"),
    ("GH-Proxy 备用", "https://gh-proxy.org/"),
    ("GH-Proxy 香港", "https://hk.gh-proxy.com/"),
    ("GH-Proxy EdgeOne", "https://edgeone.gh-proxy.com/"),
    ("GitHub 直连", ""),
];

/// Built-in China GitHub acceleration nodes for Release installer downloads (`.exe`),
/// ordered by empirically verified mainland China availability & latency, with direct fallback.
pub const DOWNLOAD_MIRROR_NODES: &[(&str, &str)] = &[
    ("GH-Proxy 加速", "https://gh-proxy.com/"),
    ("GH-Proxy 备用", "https://gh-proxy.org/"),
    ("GH-Proxy 香港", "https://hk.gh-proxy.com/"),
    ("GH-Proxy EdgeOne", "https://edgeone.gh-proxy.com/"),
    ("GitHub 直连", ""),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdatePhase {
    Idle,
    Checking,
    UpToDate,
    Available {
        version: String,
        download_url: String,
        asset_name: String,
        size_bytes: u64,
        sha256: Option<String>,
        via_node: String,
    },
    Downloading {
        version: String,
        downloaded: u64,
        total: u64,
        via_node: String,
    },
    ReadyToInstall {
        version: String,
        installer_path: PathBuf,
        sha256: String,
    },
    Installing {
        version: String,
    },
    Error(String),
}

#[derive(Debug, Clone)]
pub struct UpdateSnapshot {
    pub phase: UpdatePhase,
    /// Preferred mirror prefix remembered from the last successful metadata fetch.
    pub preferred_prefix: Option<String>,
    /// When a release was discovered from a single uncorroborated mirror (no GitHub Direct and
    /// no second agreeing mirror while other mirrors are reachable), forbid downloading the `.exe`
    /// from that same mirror so a second independent node must corroborate the SHA-256!
    pub exclude_download_prefix: Option<String>,
    /// Timestamp of the last completed release metadata fetch (used to avoid installing stale
    /// intermediate versions when the user clicks "立即更新" hours after an earlier check!).
    pub checked_at: Option<Instant>,
}

impl Default for UpdateSnapshot {
    fn default() -> Self {
        Self {
            phase: UpdatePhase::Idle,
            preferred_prefix: None,
            exclude_download_prefix: None,
            checked_at: None,
        }
    }
}

impl UpdateSnapshot {
    /// Returns the available version string when a newer release is waiting to be installed.
    pub fn available_version(&self) -> Option<&str> {
        match &self.phase {
            UpdatePhase::Available { version, .. }
            | UpdatePhase::ReadyToInstall { version, .. } => Some(version.as_str()),
            _ => None,
        }
    }

    /// Concise Chinese status line rendered inside DeskPad Preferences.
    pub fn status_text(&self) -> String {
        match &self.phase {
            UpdatePhase::Idle => format!("当前 v{} · 内置国内加速节点", CURRENT_VERSION),
            UpdatePhase::Checking => "正在通过国内加速节点检查更新...".to_string(),
            UpdatePhase::UpToDate => format!("已是最新版本 (v{})", CURRENT_VERSION),
            UpdatePhase::Available {
                version, via_node, ..
            } => format!("发现新版本 v{}（{}）", version, via_node),
            UpdatePhase::Downloading {
                version,
                downloaded,
                total,
                via_node,
            } => {
                if *total > 0 {
                    let pct = ((*downloaded as f64 / *total as f64) * 100.0).clamp(0.0, 100.0);
                    format!("下载 v{} · {:.0}%（{}）", version, pct, via_node)
                } else {
                    let mb = *downloaded as f64 / (1024.0 * 1024.0);
                    format!("下载 v{} · {:.1} MB（{}）", version, mb, via_node)
                }
            }
            UpdatePhase::ReadyToInstall { version, .. } => {
                format!("v{} 已下载就绪，点击安装", version)
            }
            UpdatePhase::Installing { version } => {
                format!("正在启动 v{} 安装程序...", version)
            }
            UpdatePhase::Error(msg) => msg.clone(),
        }
    }

    pub fn download_fraction(&self) -> Option<f32> {
        match &self.phase {
            UpdatePhase::Downloading {
                downloaded, total, ..
            } if *total > 0 => Some((*downloaded as f32 / *total as f32).clamp(0.0, 1.0)),
            _ => None,
        }
    }
}

static STATE: OnceLock<Mutex<UpdateSnapshot>> = OnceLock::new();
static IN_FLIGHT: AtomicBool = AtomicBool::new(false);

struct InFlightGuard;
impl Drop for InFlightGuard {
    fn drop(&mut self) {
        IN_FLIGHT.store(false, Ordering::SeqCst);
    }
}

/// Computes lowercase hex FIPS 180-4 SHA-256 digest of `data` (shared with clipboard dedup).
pub fn sha256_hex(data: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize_hex()
}

/// Computes lowercase hex FIPS 180-4 SHA-256 digest across multiple slices without cloning buffers.
pub fn sha256_hex_slices(chunks: &[&[u8]]) -> String {
    let mut h = Sha256::new();
    for c in chunks {
        h.update(c);
    }
    h.finalize_hex()
}

fn state_cell() -> &'static Mutex<UpdateSnapshot> {
    STATE.get_or_init(|| Mutex::new(UpdateSnapshot::default()))
}

pub fn get_snapshot() -> UpdateSnapshot {
    state_cell()
        .lock()
        .map(|g| g.clone())
        .unwrap_or_default()
}

fn update_phase(notify_hwnd: HWND, phase: UpdatePhase, preferred_prefix: Option<String>) {
    update_phase_full(notify_hwnd, phase, preferred_prefix, None, false);
}

fn update_phase_with_time(
    notify_hwnd: HWND,
    phase: UpdatePhase,
    preferred_prefix: Option<String>,
    mark_checked_now: bool,
) {
    update_phase_full(notify_hwnd, phase, preferred_prefix, None, mark_checked_now);
}

fn update_phase_full(
    notify_hwnd: HWND,
    phase: UpdatePhase,
    preferred_prefix: Option<String>,
    exclude_download_prefix: Option<Option<String>>,
    mark_checked_now: bool,
) {
    if let Ok(mut g) = state_cell().lock() {
        g.phase = phase;
        if let Some(pref) = preferred_prefix {
            g.preferred_prefix = Some(pref);
        }
        if let Some(excl) = exclude_download_prefix {
            g.exclude_download_prefix = excl;
        }
        if mark_checked_now {
            g.checked_at = Some(Instant::now());
        }
    }
    notify(notify_hwnd);
}

fn notify(hwnd: HWND) {
    if !hwnd.is_invalid() {
        unsafe {
            let _ = PostMessageW(hwnd, WM_UPDATE_STATE_CHANGED, WPARAM(0), LPARAM(0));
        }
    }
}

/// Removes leftover `.part` or old downloaded installers from the active updates cache directory.
pub fn cleanup_old_installers() {
    if IN_FLIGHT.load(Ordering::Acquire) {
        return;
    }
    let Ok(dir) = resolve_updates_dir() else {
        return;
    };
    if crate::platform::shortcuts::is_current_process_elevated() {
        let Some(base) = dir.parent() else {
            return;
        };
        if verify_existing_admin_dir_strict(base).is_err()
            || verify_existing_admin_dir_strict(&dir).is_err()
        {
            return;
        }
    }
    if win32_util::has_reparse_point_in_ancestors(&dir) {
        return;
    }
    let Ok(rd) = fs::read_dir(&dir) else {
        return;
    };
    for entry in rd.flatten() {
        if IN_FLIGHT.load(Ordering::Acquire) {
            return;
        }
        let p = entry.path();
        if win32_util::has_reparse_point_under(&dir, &p) || p.is_dir() {
            continue;
        }
        let name = p
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_ours = name.starts_with("deskpad-setup-")
            && (name.ends_with(".exe") || name.ends_with(".exe.part") || name.ends_with(".part"));
        if is_ours {
            let _ = fs::remove_file(&p);
        }
    }
}

/// Protected DACL applied to elevated `%ProgramData%\DeskPad` and `%ProgramData%\DeskPad\Updates`:
/// - `D:P`: protected DACL (blocks inheriting permissive `Users`/`CREATOR OWNER` ACEs from `ProgramData`)
/// - `SY` / `BA`: Full Control (`FA`) with object+container inherit
/// - `BU`: Read & Execute only (`0x1200a9` = `FILE_GENERIC_READ | FILE_GENERIC_EXECUTE`, zero write/delete bits)
const HARDENED_ADMIN_DIR_SDDL: &str = "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)";
const ALLOWED_NON_ADMIN_ACE_MASK: u32 = 0x0012_00A9;
const SDDL_REVISION_1: u32 = 1;
const SE_FILE_OBJECT: u32 = 1;
const OWNER_SECURITY_INFORMATION: u32 = 0x0000_0001;
const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
const PROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x8000_0000;
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const ACCESS_DENIED_ACE_TYPE: u8 = 1;
const DIR_FILE_LIST_DIRECTORY: u32 = 0x0000_0001;
const DIR_READ_CONTROL: u32 = 0x0002_0000;
const DIR_WRITE_DAC: u32 = 0x0004_0000;

#[link(name = "advapi32")]
extern "system" {
    fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
        string_security_descriptor: *const u16,
        string_sd_revision: u32,
        security_descriptor: *mut *mut std::ffi::c_void,
        security_descriptor_size: *mut u32,
    ) -> i32;
    fn GetSecurityInfo(
        handle: *mut std::ffi::c_void,
        object_type: u32,
        security_info: u32,
        ppsid_owner: *mut *mut std::ffi::c_void,
        ppsid_group: *mut *mut std::ffi::c_void,
        pp_dacl: *mut *mut std::ffi::c_void,
        pp_sacl: *mut *mut std::ffi::c_void,
        pp_security_descriptor: *mut *mut std::ffi::c_void,
    ) -> u32;
    fn SetSecurityInfo(
        handle: *mut std::ffi::c_void,
        object_type: u32,
        security_info: u32,
        psid_owner: *mut std::ffi::c_void,
        psid_group: *mut std::ffi::c_void,
        p_dacl: *mut std::ffi::c_void,
        p_sacl: *mut std::ffi::c_void,
    ) -> u32;
}

#[link(name = "kernel32")]
extern "system" {
    fn LocalFree(hmem: *mut std::ffi::c_void) -> *mut std::ffi::c_void;
}

struct LocalSecurityDescriptor(*mut std::ffi::c_void);
impl Drop for LocalSecurityDescriptor {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                LocalFree(self.0);
            }
            self.0 = std::ptr::null_mut();
        }
    }
}

struct OwnedDirHandle(HANDLE);
impl Drop for OwnedDirHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
            self.0 = HANDLE::default();
        }
    }
}

fn parse_sddl(sddl: &str) -> Result<LocalSecurityDescriptor, String> {
    let wide = to_wide_nul(sddl);
    let mut sd_ptr: *mut std::ffi::c_void = std::ptr::null_mut();
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            wide.as_ptr(),
            SDDL_REVISION_1,
            &mut sd_ptr,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 || sd_ptr.is_null() {
        return Err("无法构建更新目录安全描述符".to_string());
    }
    Ok(LocalSecurityDescriptor(sd_ptr))
}

fn is_non_admin_ace_mask_safe(mask: u32) -> bool {
    (mask & !ALLOWED_NON_ADMIN_ACE_MASK) == 0
}

fn is_trusted_admin_sid(psid: PSID) -> bool {
    if psid.0.is_null() {
        return false;
    }
    let mut sy_buf = [0u8; 68];
    let mut sy_len = sy_buf.len() as u32;
    let mut ba_buf = [0u8; 68];
    let mut ba_len = ba_buf.len() as u32;
    unsafe {
        let sy_sid = PSID(sy_buf.as_mut_ptr() as *mut std::ffi::c_void);
        if CreateWellKnownSid(WinLocalSystemSid, None, sy_sid, &mut sy_len).is_ok()
            && EqualSid(psid, sy_sid).is_ok()
        {
            return true;
        }
        let ba_sid = PSID(ba_buf.as_mut_ptr() as *mut std::ffi::c_void);
        if CreateWellKnownSid(WinBuiltinAdministratorsSid, None, ba_sid, &mut ba_len).is_ok()
            && EqualSid(psid, ba_sid).is_ok()
        {
            return true;
        }
    }
    false
}

fn verify_sd_admin_owner(sd: PSECURITY_DESCRIPTOR) -> Result<(), String> {
    if sd.0.is_null() {
        return Err("更新目录安全描述符为空".to_string());
    }
    let mut owner_sid = PSID::default();
    let mut defaulted = windows::Win32::Foundation::BOOL(0);
    unsafe {
        GetSecurityDescriptorOwner(sd, &mut owner_sid, &mut defaulted)
            .map_err(|_| "无法读取更新目录所有者".to_string())?;
    }
    if !is_trusted_admin_sid(owner_sid) {
        return Err("更新目录所有者不受信任，已中止更新".to_string());
    }
    Ok(())
}

fn verify_sd_admin_only(sd: PSECURITY_DESCRIPTOR) -> Result<(), String> {
    verify_sd_admin_owner(sd)?;
    let mut control = 0u16;
    let mut revision = 0u32;
    unsafe {
        GetSecurityDescriptorControl(sd, &mut control, &mut revision)
            .map_err(|_| "无法读取更新目录安全控制标志".to_string())?;
    }
    if (control & SE_DACL_PRESENT.0) == 0 || (control & SE_DACL_PROTECTED.0) == 0 {
        return Err("更新目录未启用受保护 DACL".to_string());
    }
    let mut dacl_present = windows::Win32::Foundation::BOOL(0);
    let mut dacl_defaulted = windows::Win32::Foundation::BOOL(0);
    let mut dacl_ptr: *mut ACL = std::ptr::null_mut();
    unsafe {
        GetSecurityDescriptorDacl(sd, &mut dacl_present, &mut dacl_ptr, &mut dacl_defaulted)
            .map_err(|_| "无法读取更新目录 DACL".to_string())?;
        if !dacl_present.as_bool() || dacl_ptr.is_null() {
            return Err("更新目录缺少有效 DACL".to_string());
        }
        let ace_count = (*dacl_ptr).AceCount as u32;
        for i in 0..ace_count {
            let mut ace_raw: *mut std::ffi::c_void = std::ptr::null_mut();
            if GetAce(dacl_ptr, i, &mut ace_raw).is_err() || ace_raw.is_null() {
                return Err("无法读取更新目录权限项".to_string());
            }
            let hdr = &*(ace_raw as *const ACE_HEADER);
            match hdr.AceType {
                ACCESS_DENIED_ACE_TYPE => continue,
                ACCESS_ALLOWED_ACE_TYPE => {
                    if (hdr.AceSize as usize) < std::mem::size_of::<ACCESS_ALLOWED_ACE>() {
                        return Err("更新目录权限项长度异常".to_string());
                    }
                    let ace = &*(ace_raw as *const ACCESS_ALLOWED_ACE);
                    let sid = PSID(std::ptr::addr_of!(ace.SidStart) as *mut std::ffi::c_void);
                    if !is_trusted_admin_sid(sid) && !is_non_admin_ace_mask_safe(ace.Mask) {
                        return Err("更新目录存在非管理员写/管理权限，已中止更新".to_string());
                    }
                }
                _ => {
                    return Err("更新目录包含不受支持的权限项类型，已中止更新".to_string());
                }
            }
        }
    }
    Ok(())
}

fn read_handle_security_descriptor(handle: HANDLE) -> Result<LocalSecurityDescriptor, String> {
    let mut sd_raw: *mut std::ffi::c_void = std::ptr::null_mut();
    let rc = unsafe {
        GetSecurityInfo(
            handle.0,
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut sd_raw,
        )
    };
    if rc != 0 || sd_raw.is_null() {
        return Err("无法获取更新目录安全信息".to_string());
    }
    Ok(LocalSecurityDescriptor(sd_raw))
}

fn open_dir_non_reparse_locked(dir: &Path, desired_access: u32) -> Result<OwnedDirHandle, String> {
    let wide = win32_util::path_to_wide(dir);
    let h = unsafe {
        CreateFileW(
            PCWSTR(wide.as_ptr()),
            desired_access,
            FILE_SHARE_READ,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
        .map_err(|_| "无法安全打开更新目录".to_string())?
    };
    if h.is_invalid() {
        return Err("无法安全打开更新目录".to_string());
    }
    let owned = OwnedDirHandle(h);
    let mut bhfi = BY_HANDLE_FILE_INFORMATION::default();
    if unsafe { GetFileInformationByHandle(owned.0, &mut bhfi) }.is_err() {
        return Err("无法校验更新目录属性".to_string());
    }
    if (bhfi.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) == 0
        || (bhfi.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0
    {
        return Err("更新缓存目录异常（非真实目录或符号链接）".to_string());
    }
    Ok(owned)
}

fn verify_existing_admin_dir_strict(dir: &Path) -> Result<OwnedDirHandle, String> {
    if win32_util::has_reparse_point_in_ancestors(dir) {
        return Err("更新缓存目录异常（符号链接）".to_string());
    }
    let handle = open_dir_non_reparse_locked(dir, DIR_FILE_LIST_DIRECTORY | DIR_READ_CONTROL)?;
    let sd = read_handle_security_descriptor(handle.0)?;
    verify_sd_admin_only(PSECURITY_DESCRIPTOR(sd.0))?;
    Ok(handle)
}

/// Ensures `dir` exists as a non-reparse directory owned by `SYSTEM` or `Administrators` with a
/// protected DACL granting write/full control ONLY to `SYSTEM`/`Administrators` (`Users`: RX only).
/// Returns `Ok(true)` if an existing legacy directory's DACL had to be tightened.
fn ensure_hardened_admin_dir(dir: &Path) -> Result<bool, String> {
    if win32_util::has_reparse_point_in_ancestors(dir) {
        return Err("更新缓存目录异常（符号链接）".to_string());
    }
    let desired_sd = parse_sddl(HARDENED_ADMIN_DIR_SDDL)?;
    let sa = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: desired_sd.0,
        bInheritHandle: windows::Win32::Foundation::BOOL(0),
    };
    let wide = win32_util::path_to_wide(dir);
    let create_res = unsafe { CreateDirectoryW(PCWSTR(wide.as_ptr()), Some(&sa)) };
    if create_res.is_err() && unsafe { GetLastError() } != ERROR_ALREADY_EXISTS {
        return Err("无法创建受保护的更新目录".to_string());
    }
    // Hold `FILE_SHARE_READ`-only handle (no write/delete sharing) while verifying/hardening.
    let handle = open_dir_non_reparse_locked(dir, DIR_FILE_LIST_DIRECTORY | DIR_READ_CONTROL | DIR_WRITE_DAC)?;
    let current_sd = read_handle_security_descriptor(handle.0)?;
    // Fail closed if a non-admin user pre-created the directory (never take over attacker dirs).
    verify_sd_admin_owner(PSECURITY_DESCRIPTOR(current_sd.0))?;
    if verify_sd_admin_only(PSECURITY_DESCRIPTOR(current_sd.0)).is_ok() {
        return Ok(false);
    }

    // Legacy admin-owned directory with inherited permissive DACL: tighten directly on the handle.
    let mut dacl_present = windows::Win32::Foundation::BOOL(0);
    let mut dacl_defaulted = windows::Win32::Foundation::BOOL(0);
    let mut desired_dacl: *mut ACL = std::ptr::null_mut();
    unsafe {
        GetSecurityDescriptorDacl(
            PSECURITY_DESCRIPTOR(desired_sd.0),
            &mut dacl_present,
            &mut desired_dacl,
            &mut dacl_defaulted,
        )
        .map_err(|_| "无法提取受保护 DACL".to_string())?;
    }
    if !dacl_present.as_bool() || desired_dacl.is_null() {
        return Err("无法提取受保护 DACL".to_string());
    }
    let set_rc = unsafe {
        SetSecurityInfo(
            handle.0 .0,
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            desired_dacl as *mut std::ffi::c_void,
            std::ptr::null_mut(),
        )
    };
    if set_rc != 0 {
        return Err("无法加固更新目录权限，已中止更新".to_string());
    }
    let verified_sd = read_handle_security_descriptor(handle.0)?;
    verify_sd_admin_only(PSECURITY_DESCRIPTOR(verified_sd.0))?;
    Ok(true)
}

fn elevated_program_data_dir() -> Result<PathBuf, String> {
    let pd = unsafe {
        let pwstr = SHGetKnownFolderPath(&FOLDERID_ProgramData, KF_FLAG_DEFAULT, None)
            .map_err(|_| "无法定位系统 ProgramData 目录，已中止更新".to_string())?;
        let parsed = pwstr.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(pwstr.0 as *const _));
        parsed
    }
    .ok_or_else(|| "无法解析系统 ProgramData 目录，已中止更新".to_string())?;
    if !pd.is_absolute() || win32_util::has_reparse_point_in_ancestors(&pd) {
        return Err("系统 ProgramData 目录校验失败，已中止更新".to_string());
    }
    Ok(pd)
}

fn resolve_updates_dir() -> Result<PathBuf, String> {
    // When running elevated (`DeskPadAutoStart` / RunLevel Highest), stage and verify downloaded
    // installers strictly under `FOLDERID_ProgramData\DeskPad\Updates` (never trust env vars or
    // fall back to Medium-IL user-writable `%LOCALAPPDATA%`).
    if crate::platform::shortcuts::is_current_process_elevated() {
        return Ok(elevated_program_data_dir()?.join("DeskPad").join("Updates"));
    }
    Ok(std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("DeskPad")
        .join("Updates"))
}

fn prepare_updates_dir() -> Result<PathBuf, String> {
    let dir = resolve_updates_dir()?;
    if crate::platform::shortcuts::is_current_process_elevated() {
        let base = dir
            .parent()
            .ok_or_else(|| "更新目录层级异常".to_string())?;
        let _ = ensure_hardened_admin_dir(base)?;
        let tightened = ensure_hardened_admin_dir(&dir)?;
        if tightened {
            // If `Updates` previously allowed non-admin writes, purge any stale pre-existing files
            // (e.g. planted DLLs) before staging a new installer, and fail closed if any remain.
            purge_updates_dir_contents_strict(&dir)?;
        }
        verify_no_unexpected_files_in_updates_dir(&dir)?;
        Ok(dir)
    } else {
        win32_util::safe_create_dir_all(&dir)
            .map_err(|_| "更新缓存目录异常（符号链接）".to_string())?;
        Ok(dir)
    }
}

fn purge_updates_dir_contents_strict(dir: &Path) -> Result<(), String> {
    let rd = fs::read_dir(dir).map_err(|_| "无法检查更新目录内容".to_string())?;
    for entry in rd {
        let entry = entry.map_err(|_| "无法读取更新目录条目".to_string())?;
        let p = entry.path();
        if win32_util::has_reparse_point_under(dir, &p) || p.is_dir() {
            return Err("更新目录包含异常子目录或符号链接，已中止更新".to_string());
        }
        fs::remove_file(&p).map_err(|_| "无法清理旧的更新目录文件，已中止更新".to_string())?;
    }
    Ok(())
}

fn is_allowed_updates_dir_file_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("deskpad-setup-") && lower.ends_with(".exe")
}

fn verify_no_unexpected_files_in_updates_dir(dir: &Path) -> Result<(), String> {
    let rd = fs::read_dir(dir).map_err(|_| "无法检查更新目录内容".to_string())?;
    for entry in rd {
        let entry = entry.map_err(|_| "无法读取更新目录条目".to_string())?;
        let p = entry.path();
        if win32_util::has_reparse_point_under(dir, &p) || p.is_dir() {
            return Err("更新目录包含异常子目录或符号链接，已中止更新".to_string());
        }
        let name = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let lower = name.to_ascii_lowercase();
        let allowed = is_allowed_updates_dir_file_name(name)
            || (lower.starts_with("deskpad-setup-") && lower.ends_with(".part"));
        if !allowed {
            return Err("更新目录包含非预期文件（防 DLL 劫持），已中止更新".to_string());
        }
    }
    Ok(())
}

fn verify_elevated_installer_dir(installer_path: &Path) -> Result<OwnedDirHandle, String> {
    let expected_dir = resolve_updates_dir()?;
    let parent = installer_path
        .parent()
        .ok_or_else(|| "安装包路径异常".to_string())?;
    if !parent
        .to_string_lossy()
        .eq_ignore_ascii_case(&expected_dir.to_string_lossy())
    {
        return Err("安装包不在受保护的更新目录中，已中止更新".to_string());
    }
    let base = expected_dir
        .parent()
        .ok_or_else(|| "更新目录层级异常".to_string())?;
    let _base_lock = verify_existing_admin_dir_strict(base)?;
    let dir_lock = verify_existing_admin_dir_strict(&expected_dir)?;
    verify_no_unexpected_files_in_updates_dir(&expected_dir)?;
    Ok(dir_lock)
}

/// Starts a non-blocking update check across built-in China GitHub acceleration nodes + direct GitHub.
/// When `silent == true` (background automatic check), network errors or private-repo 404s stay quiet
/// (`Idle`) so users are never disturbed with error banners.
pub fn check_for_updates_async(notify_hwnd: HWND, silent: bool) {
    if IN_FLIGHT
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    if !silent {
        update_phase(notify_hwnd, UpdatePhase::Checking, None);
    }
    let raw_hwnd = notify_hwnd.0 as isize;
    std::thread::spawn(move || {
        let _guard = InFlightGuard;
        let hwnd = HWND(raw_hwnd as *mut _);
        match fetch_latest_release() {
            Ok((rel, node_name, prefix, exclude_dl)) => {
                if is_newer_version(CURRENT_VERSION, &rel.version) {
                    crate::core::logger::log_info(
                        "updater",
                        &format!(
                            "update available: v{} -> v{} via {} ({} bytes)",
                            CURRENT_VERSION, rel.version, node_name, rel.size_bytes
                        ),
                    );
                    update_phase_full(
                        hwnd,
                        UpdatePhase::Available {
                            version: rel.version,
                            download_url: rel.download_url,
                            asset_name: rel.asset_name,
                            size_bytes: rel.size_bytes,
                            sha256: rel.sha256,
                            via_node: node_name,
                        },
                        Some(prefix),
                        Some(exclude_dl),
                        true,
                    );
                } else {
                    crate::core::logger::log_info(
                        "updater",
                        &format!(
                            "up to date: current=v{} latest=v{} via {}",
                            CURRENT_VERSION, rel.version, node_name
                        ),
                    );
                    if !silent {
                        update_phase_full(
                            hwnd,
                            UpdatePhase::UpToDate,
                            Some(prefix),
                            Some(None),
                            true,
                        );
                    } else {
                        // Silent check found we are up-to-date: leave UI clean or confirm up-to-date
                        if let Ok(mut g) = state_cell().lock() {
                            if matches!(g.phase, UpdatePhase::Idle | UpdatePhase::Checking) {
                                g.phase = UpdatePhase::UpToDate;
                            }
                            g.preferred_prefix = Some(prefix);
                            g.exclude_download_prefix = None;
                            g.checked_at = Some(Instant::now());
                        }
                        notify(hwnd);
                    }
                }
            }
            Err(err) => {
                crate::core::logger::log_warn(
                    "updater",
                    &format!("update check failed (silent={}): {}", silent, err),
                );
                if !silent {
                    update_phase(hwnd, UpdatePhase::Error(err), None);
                }
            }
        }
    });
}

/// Downloads the ABSOLUTE LATEST installer via built-in China acceleration nodes (with PE header &
/// size verification + automatic multi-node failover) and launches the Inno Setup installer cleanly.
/// Always verifies against live release metadata if the cached check is >15s old so users NEVER
/// step through intermediate versions one-by-one!
pub fn download_and_install_async(notify_hwnd: HWND) {
    let snap = get_snapshot();
    let check_is_stale = snap
        .checked_at
        .map(|t| t.elapsed() > Duration::from_secs(15))
        .unwrap_or(true);

    match snap.phase {
        UpdatePhase::ReadyToInstall {
            version,
            installer_path,
            sha256,
        } if installer_path.exists() && !check_is_stale => {
            if IN_FLIGHT
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                return;
            }
            let raw_hwnd = notify_hwnd.0 as isize;
            std::thread::spawn(move || {
                let _guard = InFlightGuard;
                let hwnd = HWND(raw_hwnd as *mut _);
                update_phase(
                    hwnd,
                    UpdatePhase::Installing {
                        version: version.clone(),
                    },
                    None,
                );
                match launch_installer(&installer_path, &sha256) {
                    LaunchInstallerOutcome::Launched => {}
                    LaunchInstallerOutcome::CancelledOrBlocked => {
                        update_phase(
                            hwnd,
                            UpdatePhase::ReadyToInstall {
                                version,
                                installer_path,
                                sha256,
                            },
                            None,
                        );
                    }
                    LaunchInstallerOutcome::IntegrityFailed => {
                        update_phase(
                            hwnd,
                            UpdatePhase::Error("安装包完整性校验失败，请重新下载".to_string()),
                            None,
                        );
                    }
                }
            });
            return;
        }
        UpdatePhase::ReadyToInstall {
            version,
            installer_path,
            sha256,
        } => {
            if IN_FLIGHT
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                return;
            }
            let preferred = snap.preferred_prefix.clone();
            let raw_hwnd = notify_hwnd.0 as isize;
            std::thread::spawn(move || {
                let _guard = InFlightGuard;
                let hwnd = HWND(raw_hwnd as *mut _);
                let live_probe = fetch_latest_release();
                // Re-check live releases before launching a cached older `.exe` so we jump straight to latest!
                if let Ok((ref fresh, _, ref fresh_pref, ref fresh_excl)) = live_probe {
                    if is_newer_version(&version, &fresh.version) {
                        crate::core::logger::log_info(
                            "updater",
                            &format!(
                                "skipping cached v{} installer and jumping straight to v{}",
                                version, fresh.version
                            ),
                        );
                        run_download_and_launch(
                            hwnd,
                            &fresh.version,
                            &fresh.download_url,
                            &fresh.asset_name,
                            fresh.size_bytes,
                            fresh.sha256.as_deref(),
                            Some(fresh_pref.as_str()),
                            fresh_excl.as_deref(),
                        );
                        return;
                    }
                }
                if installer_path.exists() {
                    update_phase(
                        hwnd,
                        UpdatePhase::Installing {
                            version: version.clone(),
                        },
                        None,
                    );
                    match launch_installer(&installer_path, &sha256) {
                        LaunchInstallerOutcome::Launched => {}
                        LaunchInstallerOutcome::CancelledOrBlocked => {
                            update_phase(
                                hwnd,
                                UpdatePhase::ReadyToInstall {
                                    version,
                                    installer_path,
                                    sha256,
                                },
                                None,
                            );
                        }
                        LaunchInstallerOutcome::IntegrityFailed => {
                            update_phase(
                                hwnd,
                                UpdatePhase::Error("安装包完整性校验失败，请重新下载".to_string()),
                                None,
                            );
                        }
                    }
                } else if let Ok((fresh, _node, fresh_pref, fresh_excl)) = live_probe {
                    run_download_and_launch(
                        hwnd,
                        &fresh.version,
                        &fresh.download_url,
                        &fresh.asset_name,
                        fresh.size_bytes,
                        fresh.sha256.as_deref(),
                        Some(fresh_pref.as_str()).or(preferred.as_deref()),
                        fresh_excl.as_deref(),
                    );
                } else {
                    update_phase(
                        hwnd,
                        UpdatePhase::Error("安装包已失效，请重新检查更新".to_string()),
                        None,
                    );
                }
            });
        }
        UpdatePhase::Available {
            mut version,
            mut download_url,
            mut asset_name,
            mut size_bytes,
            mut sha256,
            ..
        } => {
            if IN_FLIGHT
                .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
                .is_err()
            {
                return;
            }
            let mut preferred = snap.preferred_prefix.clone();
            let mut exclude_dl = snap.exclude_download_prefix.clone();
            let raw_hwnd = notify_hwnd.0 as isize;
            std::thread::spawn(move || {
                let _guard = InFlightGuard;
                let hwnd = HWND(raw_hwnd as *mut _);
                if check_is_stale {
                    update_phase(hwnd, UpdatePhase::Checking, None);
                    if let Ok((fresh, _node, fresh_pref, fresh_excl)) = fetch_latest_release() {
                        if is_newer_version(&version, &fresh.version) {
                            crate::core::logger::log_info(
                                "updater",
                                &format!(
                                    "skipping stale v{} and jumping straight to v{}",
                                    version, fresh.version
                                ),
                            );
                            version = fresh.version;
                            download_url = fresh.download_url;
                            asset_name = fresh.asset_name;
                            size_bytes = fresh.size_bytes;
                            sha256 = fresh.sha256;
                            preferred = Some(fresh_pref);
                            exclude_dl = fresh_excl;
                        }
                    }
                }
                run_download_and_launch(
                    hwnd,
                    &version,
                    &download_url,
                    &asset_name,
                    size_bytes,
                    sha256.as_deref(),
                    preferred.as_deref(),
                    exclude_dl.as_deref(),
                );
            });
        }
        _ => {
            check_for_updates_async(notify_hwnd, false);
        }
    }
}

fn run_download_and_launch(
    hwnd: HWND,
    version: &str,
    download_url: &str,
    asset_name: &str,
    size_bytes: u64,
    expected_sha256: Option<&str>,
    preferred: Option<&str>,
    exclude_download_prefix: Option<&str>,
) {
    match download_installer_with_mirrors(
        hwnd,
        version,
        download_url,
        asset_name,
        size_bytes,
        expected_sha256,
        preferred,
        exclude_download_prefix,
    ) {
        Ok((installer_path, verified_sha256)) => {
            crate::core::logger::log_info(
                "updater",
                &format!("downloaded & verified v{} installer, launching setup", version),
            );
            update_phase_with_time(
                hwnd,
                UpdatePhase::Installing {
                    version: version.to_string(),
                },
                None,
                true,
            );
            match launch_installer(&installer_path, &verified_sha256) {
                LaunchInstallerOutcome::Launched => {}
                LaunchInstallerOutcome::CancelledOrBlocked => {
                    crate::core::logger::log_warn(
                        "updater",
                        &format!("installer launch cancelled or blocked for v{}", version),
                    );
                    update_phase(
                        hwnd,
                        UpdatePhase::ReadyToInstall {
                            version: version.to_string(),
                            installer_path,
                            sha256: verified_sha256,
                        },
                        None,
                    );
                }
                LaunchInstallerOutcome::IntegrityFailed => {
                    crate::core::logger::log_error(
                        "updater",
                        &format!("pre-launch integrity check failed for v{}", version),
                    );
                    update_phase(
                        hwnd,
                        UpdatePhase::Error("安装包完整性校验失败，请重试".to_string()),
                        None,
                    );
                }
            }
        }
        Err(err) => {
            crate::core::logger::log_error(
                "updater",
                &format!("download/verify failed for v{}: {}", version, err),
            );
            update_phase(hwnd, UpdatePhase::Error(err), None);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ReleaseInfo {
    version: String,
    asset_name: String,
    download_url: String,
    size_bytes: u64,
    sha256: Option<String>,
}

#[derive(Deserialize)]
struct GhReleaseJson {
    #[serde(default)]
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    body: String,
    #[serde(default)]
    assets: Vec<GhAssetJson>,
}

#[derive(Deserialize)]
struct GhAssetJson {
    #[serde(default)]
    name: String,
    #[serde(default)]
    browser_download_url: String,
    #[serde(default)]
    size: u64,
    /// Native GitHub Release asset digest field (e.g. `"sha256:abcdef..."`).
    #[serde(default)]
    digest: Option<String>,
}

fn is_safe_url_segment(seg: &str) -> bool {
    !seg.is_empty()
        && seg != "."
        && seg != ".."
        && !seg.contains("..")
        && seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

/// Strictly validates that a download URL points over HTTPS to the official DeskPad GitHub
/// Releases path with strictly two clean path segments `<tag>/<asset>` (defeating mirror URL
/// injection, percent-encoding traversal `%2e%2e`/`%2f`, query/fragment smuggling & HTTP downgrade).
fn is_trusted_release_download_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    let expected_prefix = format!(
        "https://github.com/{}/releases/download/",
        GITHUB_REPO.to_ascii_lowercase()
    );
    let Some(rest) = lower.strip_prefix(&expected_prefix) else {
        return false;
    };
    let mut parts = rest.split('/');
    let Some(tag) = parts.next() else {
        return false;
    };
    let Some(asset) = parts.next() else {
        return false;
    };
    if parts.next().is_some() {
        return false;
    }
    is_safe_url_segment(tag) && is_safe_url_segment(asset) && asset.ends_with(".exe")
}

fn parse_sha256_token(raw: &str) -> Option<String> {
    let hex = raw
        .trim()
        .strip_prefix("sha256:")
        .or_else(|| raw.trim().strip_prefix("SHA256:"))
        .unwrap_or(raw.trim());
    if hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(hex.to_ascii_lowercase())
    } else {
        None
    }
}

fn extract_sha256_from_body(body: &str, asset_name: &str) -> Option<String> {
    let asset_lower = asset_name.to_ascii_lowercase();
    let scan_line = |line: &str| -> Option<String> {
        for token in line.split(|c: char| {
            c.is_whitespace() || matches!(c, '`' | '|' | ',' | ';' | ':' | '：' | '(' | ')')
        }) {
            if let Some(h) = parse_sha256_token(token) {
                return Some(h);
            }
        }
        None
    };
    // Pass 1: strictly prefer lines explicitly naming this installer asset (prevents multi-asset mismatch)
    for line in body.lines() {
        if line.to_ascii_lowercase().contains(&asset_lower) {
            if let Some(h) = scan_line(line) {
                return Some(h);
            }
        }
    }
    // Pass 2: fallback to generic SHA-256 lines when release notes contain a single digest
    for line in body.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("sha256") || lower.contains("sha-256") {
            if let Some(h) = scan_line(line) {
                return Some(h);
            }
        }
    }
    None
}

fn build_mirrored_url(prefix: &str, raw_url: &str) -> String {
    if prefix.is_empty() {
        raw_url.to_string()
    } else if prefix.ends_with('/') {
        format!("{}{}", prefix, raw_url)
    } else {
        format!("{}/{}", prefix, raw_url)
    }
}

fn canonical_stable_version_from_tag(tag: &str) -> Option<String> {
    let trimmed = tag.trim();
    if !is_safe_url_segment(trimmed) || trimmed.contains('-') || trimmed.contains('+') {
        return None;
    }
    let (maj, min, pat) = parse_semver(trimmed)?;
    Some(format!("{}.{}.{}", maj, min, pat))
}

fn extract_release_info(parsed: &GhReleaseJson) -> Result<ReleaseInfo, String> {
    if parsed.draft || parsed.prerelease {
        return Err("暂无正式版发布".to_string());
    }
    let Some(version) = canonical_stable_version_from_tag(&parsed.tag_name) else {
        return Err("无法解析最新版本号".to_string());
    };
    let asset = parsed
        .assets
        .iter()
        .find(|a| {
            let l = a.name.to_ascii_lowercase();
            l.ends_with(".exe") && l.contains("setup")
        })
        .or_else(|| {
            parsed
                .assets
                .iter()
                .find(|a| a.name.to_ascii_lowercase().ends_with(".exe"))
        })
        .ok_or_else(|| "最新发布中未找到安装程序".to_string())?;
    if !is_trusted_release_download_url(&asset.browser_download_url) {
        return Err("更新下载地址未通过安全校验".to_string());
    }
    if asset.size > 0 && (asset.size < MIN_INSTALLER_SIZE || asset.size > MAX_INSTALLER_SIZE) {
        return Err("安装包大小超出安全范围".to_string());
    }
    let sha256 = asset
        .digest
        .as_deref()
        .and_then(parse_sha256_token)
        .or_else(|| extract_sha256_from_body(&parsed.body, &asset.name));
    Ok(ReleaseInfo {
        version,
        asset_name: asset.name.clone(),
        download_url: asset.browser_download_url.clone(),
        size_bytes: asset.size,
        sha256,
    })
}

/// Parses either a single GitHub Release JSON object (`/releases/latest`) OR an array of releases
/// (`/releases?per_page=10`), always returning the strictly highest non-draft, non-prerelease
/// semver release that carries an `.exe` setup installer from the official GitHub repo.
fn parse_release_json(body: &str) -> Result<ReleaseInfo, String> {
    let trimmed = body.trim_start();
    if trimmed.starts_with('[') {
        let list: Vec<GhReleaseJson> =
            serde_json::from_str(trimmed).map_err(|_| "更新信息格式无效".to_string())?;
        let mut best: Option<(ReleaseInfo, (u32, u32, u32))> = None;
        for item in &list {
            if let Ok(info) = extract_release_info(item) {
                if let Some(sv) = parse_semver(&info.version) {
                    let take = best.as_ref().map(|(_, bsv)| sv > *bsv).unwrap_or(true);
                    if take {
                        best = Some((info, sv));
                    }
                }
            }
        }
        best.map(|(info, _)| info)
            .ok_or_else(|| "暂无可用正式版安装包".to_string())
    } else {
        let parsed: GhReleaseJson =
            serde_json::from_str(trimmed).map_err(|_| "更新信息格式无效".to_string())?;
        extract_release_info(&parsed)
    }
}

/// Parses GitHub's zero-rate-limit Atom feed (`/releases.atom`), picking the strictly highest
/// stable semver release and extracting its canonical `.exe` download URL and SHA-256 digest from
/// the release notes `<content>` (used automatically whenever `api.github.com` hits 403 rate limit).
fn parse_releases_atom(xml: &str) -> Result<ReleaseInfo, String> {
    let repo_lower = GITHUB_REPO.to_ascii_lowercase();
    let tag_marker = format!("/{}/releases/tag/", repo_lower);
    let mut best: Option<(ReleaseInfo, (u32, u32, u32))> = None;

    for raw_entry in xml.split("<entry").skip(1) {
        let entry = match raw_entry.find("</entry>") {
            Some(end) => &raw_entry[..end],
            None => raw_entry,
        };
        let entry_lower = entry.to_ascii_lowercase();
        let tag_opt = entry_lower
            .find(&tag_marker)
            .and_then(|pos| {
                let start = pos + tag_marker.len();
                let tail = &entry[start..];
                let end = tail.find(|c: char| matches!(c, '"' | '\'' | '<' | ' ' | '?' | '#'))?;
                Some(tail[..end].trim())
            })
            .or_else(|| {
                let id_start = entry.find("<id>")? + 4;
                let id_end = entry[id_start..].find("</id>")?;
                let id_val = entry[id_start..id_start + id_end].trim();
                id_val.rsplit('/').next()
            });
        let Some(tag) = tag_opt else {
            continue;
        };
        let Some(version) = canonical_stable_version_from_tag(tag) else {
            continue;
        };
        let Some(sv) = parse_semver(&version) else {
            continue;
        };
        let asset_name = format!("DeskPad-Setup-{}.exe", version);
        let download_url = format!(
            "https://github.com/{}/releases/download/{}/{}",
            GITHUB_REPO, tag, asset_name
        );
        if !is_trusted_release_download_url(&download_url) {
            continue;
        }
        let sha256 = entry
            .find("<content")
            .and_then(|s| entry[s..].find('>').map(|gt| s + gt + 1))
            .and_then(|start| entry[start..].find("</content>").map(|end| &entry[start..start + end]))
            .and_then(|html_enc| {
                let decoded = html_enc
                    .replace("&lt;", "<")
                    .replace("&gt;", ">")
                    .replace("&quot;", "\"")
                    .replace("&amp;", "&");
                let mut plain = String::with_capacity(decoded.len());
                let mut in_tag = false;
                let mut tag_buf = String::new();
                for ch in decoded.chars() {
                    match ch {
                        '<' => {
                            in_tag = true;
                            tag_buf.clear();
                        }
                        '>' => {
                            in_tag = false;
                            let tl = tag_buf.trim().to_ascii_lowercase();
                            if tl.starts_with("br")
                                || tl.starts_with("/li")
                                || tl.starts_with("/p")
                                || tl.starts_with("/tr")
                                || tl.starts_with("/div")
                            {
                                plain.push('\n');
                            } else {
                                plain.push(' ');
                            }
                        }
                        c if in_tag => {
                            if tag_buf.len() < 16 {
                                tag_buf.push(c);
                            }
                        }
                        c => plain.push(c),
                    }
                }
                extract_sha256_from_body(&plain, &asset_name)
            });

        let info = ReleaseInfo {
            version,
            asset_name,
            download_url,
            size_bytes: 0,
            sha256,
        };
        let take = best.as_ref().map(|(_, bsv)| sv > *bsv).unwrap_or(true);
        if take {
            best = Some((info, sv));
        }
    }

    best.map(|(info, _)| info)
        .ok_or_else(|| "Atom 源中未找到可用正式版".to_string())
}

/// Anti-hijack, cache-resilient release selection across GitHub Direct + China mirrors.
/// Returns `(release, display_node_name, preferred_download_prefix, exclude_download_prefix)`:
/// 1. When **GitHub Direct** (`prefix == ""`) responds, it is strictly authoritative — an untrusted
///    mirror can NEVER override GitHub Direct with a spoofed higher version! We still pick the
///    fastest China acceleration mirror that agrees on the same version for fast downloads.
/// 2. When GitHub Direct is unreachable (e.g. mainland China without VPN), NEVER let stale CDN
///    caches on slower mirrors trap users on an older version or return `None` on cache lag:
///    always jump straight to the strictly highest semver that carries a verified 64-hex SHA-256
///    digest (or multi-mirror agreement), while still rejecting lone unsigned spoofed releases!
/// 3. If a higher version was reported by only ONE mirror while other mirrors are reachable, we
///    set `exclude_download_prefix = Some(claiming_mirror)` so the `.exe` MUST be fetched from an
///    independent node and verified against that SHA-256 — defeating single-mirror forgery too!
/// Extracts the registrable root operator domain (eTLD+1) from a mirror prefix so subdomains of
/// the same operator (`gh-proxy.com`, `hk.gh-proxy.com`, `edgeone.gh-proxy.com`) collapse to a
/// single trust entity and can never form a fake multi-mirror quorum with themselves.
/// Note: intentionally uses a lightweight list of common multi-label public suffixes rather than
/// bundling a full Public Suffix List; extend `COMMON_SECOND_LEVEL_SUFFIXES` before adding mirrors
/// under other multi-label ccTLDs. Also note that when two independent mirrors lag behind on edge
/// caches, the quorum-first rule intentionally delays discovery until corroborated (security first).
fn mirror_operator_domain(prefix: &str) -> String {
    const COMMON_SECOND_LEVEL_SUFFIXES: &[&str] = &[
        "co.uk", "org.uk", "ac.uk", "gov.uk",
        "com.cn", "net.cn", "org.cn", "gov.cn", "edu.cn",
        "com.hk", "org.hk", "com.tw", "org.tw",
        "co.jp", "ne.jp", "or.jp",
        "com.au", "net.au", "org.au",
        "com.sg", "com.br",
    ];
    let trimmed = prefix.trim();
    if trimmed.is_empty() {
        return "github.com".to_string();
    }
    let host = parse_http_url(trimmed)
        .map(|(_, h, _, _)| h.to_ascii_lowercase())
        .unwrap_or_else(|| trimmed.to_ascii_lowercase());
    let labels: Vec<&str> = host.split('.').filter(|s| !s.is_empty()).collect();
    if labels.len() >= 3 {
        let tail2 = format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1]);
        if COMMON_SECOND_LEVEL_SUFFIXES.contains(&tail2.as_str()) {
            return format!("{}.{}", labels[labels.len() - 3], tail2);
        }
    }
    if labels.len() >= 2 {
        format!("{}.{}", labels[labels.len() - 2], labels[labels.len() - 1])
    } else {
        host
    }
}

fn select_highest_release(
    candidates: Vec<(ReleaseInfo, String, String, usize)>,
) -> Option<(ReleaseInfo, String, String, Option<String>)> {
    let valid: Vec<(ReleaseInfo, String, String, usize)> = candidates
        .into_iter()
        .filter(|(info, _, _, _)| {
            parse_semver(&info.version).is_some()
                && is_trusted_release_download_url(&info.download_url)
                && info.sha256.is_some()
        })
        .collect();
    if valid.is_empty() {
        return None;
    }

    // 1. Authoritative GitHub Direct path: NEVER allow any mirror to override Direct's sha256 or
    //    size_bytes! Only pick a China mirror for fast download when it matches Direct's EXACT
    //    (version, download_url, sha256).
    let best_direct = valid
        .iter()
        .filter(|(_, _, pref, _)| pref.is_empty())
        .filter_map(|(info, node, _, _)| {
            parse_semver(&info.version).map(|sv| (sv, info, node.as_str()))
        })
        .max_by_key(|(sv, _, _)| *sv);
    if let Some((_, direct_info, direct_node)) = best_direct {
        let mut chosen_info = direct_info.clone();
        let agreeing_mirror = valid
            .iter()
            .filter(|(info, _, pref, _)| {
                !pref.is_empty()
                    && info.version == direct_info.version
                    && info.download_url == direct_info.download_url
                    && info.sha256 == direct_info.sha256
            })
            .min_by_key(|(_, _, _, idx)| *idx);
        if let Some((m_info, m_node, m_pref, _)) = agreeing_mirror {
            if chosen_info.size_bytes == 0 && m_info.size_bytes > 0 {
                chosen_info.size_bytes = m_info.size_bytes;
            }
            return Some((chosen_info, m_node.clone(), m_pref.clone(), None));
        }
        return Some((chosen_info, direct_node.to_string(), String::new(), None));
    }

    // 2. GitHub Direct unreachable: require valid 64-hex SHA-256 ALWAYS.
    //    Count quorum by DISTINCT root operator domains (so `gh-proxy.com`, `hk.gh-proxy.com`,
    //    and `edgeone.gh-proxy.com` count as ONE operator and cannot self-quorum!), and NEVER
    //    allow an uncorroborated single operator to override a verified multi-operator quorum.
    let mut best_verified: Option<((u32, u32, u32), bool, usize, &ReleaseInfo)> = None;
    for (info, _, _, idx) in &valid {
        let Some(sv) = parse_semver(&info.version) else {
            continue;
        };
        let mut agreeing_ops = std::collections::HashSet::new();
        for (other, _, other_pref, _) in &valid {
            if other.version == info.version
                && other.download_url == info.download_url
                && other.sha256 == info.sha256
            {
                agreeing_ops.insert(mirror_operator_domain(other_pref));
            }
        }
        let has_quorum = agreeing_ops.len() >= 2;
        let take = match best_verified {
            None => true,
            Some((bsv, bq, bidx, _)) => {
                (has_quorum && !bq)
                    || (has_quorum == bq && (sv > bsv || (sv == bsv && *idx < bidx)))
            }
        };
        if take {
            best_verified = Some((sv, has_quorum, *idx, info));
        }
    }
    let (_, has_quorum, _, target_info) = best_verified?;

    let mut best_info = target_info.clone();
    let mut best_mirror: Option<(&str, &str, usize)> = None;
    for (info, node, pref, idx) in &valid {
        if info.version == target_info.version
            && info.download_url == target_info.download_url
            && info.sha256 == target_info.sha256
        {
            if best_info.size_bytes == 0 && info.size_bytes > 0 {
                best_info.size_bytes = info.size_bytes;
            }
            if !pref.is_empty() && best_mirror.map(|(_, _, bidx)| *idx < bidx).unwrap_or(true) {
                best_mirror = Some((node.as_str(), pref.as_str(), *idx));
            }
        }
    }
    let (node, pref, _) = best_mirror?;
    // Cross-operator cryptographic corroboration: ANY uncorroborated single-operator claim MUST
    // exclude the entire claiming operator domain from `.exe` download so an independent operator
    // (or GitHub Direct) MUST cryptographically corroborate that exact SHA-256!
    let exclude_dl = if !has_quorum {
        Some(pref.to_string())
    } else {
        None
    };
    let excluded_op = exclude_dl.as_deref().map(mirror_operator_domain);
    let dl_pref = if let Some(ref ex_op) = excluded_op {
        valid
            .iter()
            .filter(|(_, _, p, _)| !p.is_empty() && mirror_operator_domain(p) != *ex_op)
            .min_by_key(|(_, _, _, idx)| *idx)
            .map(|(_, _, p, _)| p.clone())
            .unwrap_or_default()
    } else {
        pref.to_string()
    };
    Some((best_info, node.to_string(), dl_pref, exclude_dl))
}

enum NodeProbeOutcome {
    Found(ReleaseInfo, String, String, usize),
    HttpError(u32),
    NetworkError,
}

fn fetch_latest_release() -> Result<(ReleaseInfo, String, String, Option<String>), String> {
    // Unique cache-busting timestamp defeats Cloudflare / EdgeOne / gh-proxy stale edge caches!
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let list_api_url = format!(
        "https://api.github.com/repos/{}/releases?per_page=10&_t={}",
        GITHUB_REPO, ts
    );
    let atom_url_raw = format!(
        "https://github.com/{}/releases.atom?_t={}",
        GITHUB_REPO, ts
    );
    let latest_api_url = format!(
        "https://api.github.com/repos/{}/releases/latest?_t={}",
        GITHUB_REPO, ts
    );
    let use_sys_proxy = has_windows_system_proxy();

    // Query ALL acceleration nodes + GitHub Direct IN PARALLEL (JSON API with zero-rate-limit
    // `releases.atom` fallback!) so we ALWAYS jump straight to the latest version in 1 hop.
    let (tx, rx) = mpsc::channel::<NodeProbeOutcome>();
    let cancel = Arc::new(AtomicBool::new(false));
    let total_nodes = API_MIRROR_NODES.len();
    for (idx, &(node_name, prefix)) in API_MIRROR_NODES.iter().enumerate() {
        let tx = tx.clone();
        let cancel_flag = Arc::clone(&cancel);
        let list_url = build_mirrored_url(prefix, &list_api_url);
        let atom_url = build_mirrored_url(prefix, &atom_url_raw);
        let latest_url = build_mirrored_url(prefix, &latest_api_url);
        std::thread::spawn(move || {
            let mut last_http_code: Option<u32> = None;
            let mut found = if cancel_flag.load(Ordering::Acquire) {
                None
            } else {
                match winhttp_get_text(&list_url, 3600, "application/vnd.github+json", use_sys_proxy) {
                    Ok((200, body)) => parse_release_json(&body).ok(),
                    Ok((code, _)) => {
                        last_http_code = Some(code);
                        None
                    }
                    Err(()) => None,
                }
            };
            if found.is_none() && !cancel_flag.load(Ordering::Acquire) {
                // Zero-rate-limit Atom feed fallback (defeats shared-IP 60 req/hr GitHub API 403!)
                found = match winhttp_get_text(
                    &atom_url,
                    3200,
                    "application/atom+xml, application/xml, */*",
                    use_sys_proxy,
                ) {
                    Ok((200, xml)) => parse_releases_atom(&xml).ok(),
                    Ok((code, _)) => {
                        if last_http_code.is_none() {
                            last_http_code = Some(code);
                        }
                        None
                    }
                    Err(()) => None,
                };
            }
            if found.is_none() && !cancel_flag.load(Ordering::Acquire) {
                found = match winhttp_get_text(
                    &latest_url,
                    2800,
                    "application/vnd.github+json",
                    use_sys_proxy,
                ) {
                    Ok((200, body2)) => parse_release_json(&body2).ok(),
                    Ok((code, _)) => {
                        last_http_code = Some(code);
                        None
                    }
                    Err(()) => None,
                };
            }

            let outcome = if let Some(info) = found {
                NodeProbeOutcome::Found(info, node_name.to_string(), prefix.to_string(), idx)
            } else if let Some(code) = last_http_code {
                NodeProbeOutcome::HttpError(code)
            } else {
                NodeProbeOutcome::NetworkError
            };
            let _ = tx.send(outcome);
        });
    }
    drop(tx);

    let deadline = Instant::now() + Duration::from_millis(7000);
    let mut found = Vec::with_capacity(total_nodes);
    let mut saw_404 = false;
    let mut saw_rate_limit = false;

    for _ in 0..total_nodes {
        let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
            break;
        };
        match rx.recv_timeout(rem) {
            Ok(NodeProbeOutcome::Found(info, node, pref, idx)) => {
                found.push((info, node, pref, idx));
            }
            Ok(NodeProbeOutcome::HttpError(404)) => saw_404 = true,
            Ok(NodeProbeOutcome::HttpError(403 | 429)) => saw_rate_limit = true,
            Ok(_) => {}
            Err(_) => break,
        }
    }
    cancel.store(true, Ordering::Release);

    if !found.is_empty() {
        let summary: Vec<String> = found
            .iter()
            .map(|(info, node, _, _)| format!("{}=v{}", node, info.version))
            .collect();
        crate::core::logger::log_info(
            "updater",
            &format!("probe results (sys_proxy={}): {}", use_sys_proxy, summary.join(", ")),
        );
    }

    if let Some(best) = select_highest_release(found) {
        return Ok(best);
    }

    if saw_404 {
        Err("未找到公开 Release（仓库为私有或暂无发布）".to_string())
    } else if saw_rate_limit {
        Err("请求过于频繁，请稍后再试".to_string())
    } else {
        Err("检查更新失败，请检查网络连接".to_string())
    }
}

fn build_download_node_order(
    preferred_prefix: Option<&str>,
    exclude_prefix: Option<&str>,
) -> Vec<(&'static str, &'static str)> {
    let excluded_op = exclude_prefix
        .filter(|ex| !ex.is_empty())
        .map(mirror_operator_domain);
    let mut nodes: Vec<(&'static str, &'static str)> = DOWNLOAD_MIRROR_NODES
        .iter()
        .copied()
        .filter(|&(_, p)| {
            excluded_op
                .as_ref()
                .map(|ex_op| p.is_empty() || mirror_operator_domain(p) != *ex_op)
                .unwrap_or(true)
        })
        .collect();
    // Never promote GitHub Direct ("") ahead of China acceleration mirrors: in China,
    // `api.github.com` Direct often answers while `github.com/.../*.exe` Direct times out!
    if let Some(pref) = preferred_prefix.filter(|p| !p.is_empty()) {
        if let Some(pos) = nodes.iter().position(|&(_, p)| p == pref) {
            let chosen = nodes.remove(pos);
            nodes.insert(0, chosen);
        }
    }
    nodes
}

fn download_installer_with_mirrors(
    notify_hwnd: HWND,
    version: &str,
    raw_download_url: &str,
    _asset_name: &str,
    expected_size: u64,
    expected_sha256: Option<&str>,
    preferred_prefix: Option<&str>,
    exclude_download_prefix: Option<&str>,
) -> Result<(PathBuf, String), String> {
    if !is_trusted_release_download_url(raw_download_url) {
        return Err("更新下载地址未通过安全校验".to_string());
    }
    let Some(expected_sha) = expected_sha256.filter(|s| parse_sha256_token(s).is_some()) else {
        return Err("更新元数据缺少有效的 SHA-256 校验值".to_string());
    };
    let Some((maj, min, pat)) = parse_semver(version) else {
        return Err("更新版本号格式非法".to_string());
    };
    let dir = prepare_updates_dir()?;
    // Always derive the output filename strictly from canonical numeric semver (defeats traversal tags!)
    let final_name = format!("DeskPad-Setup-{}.{}.{}.exe", maj, min, pat);
    let final_path = dir.join(&final_name);
    if final_path.parent() != Some(dir.as_path()) || win32_util::has_reparse_point_under(&dir, &final_path) {
        return Err("更新目标路径异常".to_string());
    }
    let part_path = dir.join(format!("{}.{}.part", final_name, std::process::id()));

    let nodes = build_download_node_order(preferred_prefix, exclude_download_prefix);
    for (node_name, prefix) in nodes {
        let url = build_mirrored_url(prefix, raw_download_url);
        let _ = fs::remove_file(&part_path);
        update_phase(
            notify_hwnd,
            UpdatePhase::Downloading {
                version: version.to_string(),
                downloaded: 0,
                total: expected_size,
                via_node: node_name.to_string(),
            },
            None,
        );
        if let Ok(actual_sha256) = winhttp_download_pe_file(
            &url,
            &part_path,
            expected_size,
            expected_sha,
            |downloaded, total| {
                update_phase(
                    notify_hwnd,
                    UpdatePhase::Downloading {
                        version: version.to_string(),
                        downloaded,
                        total,
                        via_node: node_name.to_string(),
                    },
                    None,
                );
            },
        ) {
            if win32_util::has_reparse_point_under(&dir, &final_path) {
                let _ = fs::remove_file(&part_path);
                return Err("更新目标路径异常".to_string());
            }
            let src_w = win32_util::path_to_wide(&part_path);
            let dst_w = win32_util::path_to_wide(&final_path);
            let moved = unsafe {
                MoveFileExW(
                    PCWSTR(src_w.as_ptr()),
                    PCWSTR(dst_w.as_ptr()),
                    MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
                )
                .is_ok()
            };
            if moved {
                return Ok((final_path, actual_sha256));
            }
        }
        let _ = fs::remove_file(&part_path);
    }

    Err("所有加速节点下载或完整性校验失败，请稍后重试".to_string())
}

/// Opens `path` with `FILE_SHARE_READ` ONLY (forbidding concurrent write/delete/rename by any
/// local process) and `FILE_FLAG_OPEN_REPARSE_POINT`, verifies PE header & SHA-256 over the
/// locked handle, and returns the open `File` lock so callers can hold it across `ShellExecuteW`
/// to eliminate local verification-to-execution TOCTOU swapping!
fn verify_and_lock_installer_file(path: &Path, expected_sha256: &str) -> Option<File> {
    if win32_util::has_reparse_point_in_ancestors(path) {
        return None;
    }
    let wide = win32_util::path_to_wide(path);
    let mut f = unsafe {
        let h = CreateFileW(
            PCWSTR(wide.as_ptr()),
            GENERIC_READ.0,
            FILE_SHARE_READ,
            None,
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
        .ok()?;
        if h.is_invalid() {
            return None;
        }
        File::from_raw_handle(h.0 as *mut std::ffi::c_void)
    };
    let meta = f.metadata().ok()?;
    let len = meta.len();
    if !(MIN_INSTALLER_SIZE..=MAX_INSTALLER_SIZE).contains(&len) {
        return None;
    }
    let mut header = Vec::with_capacity(4096);
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 32 * 1024];
    loop {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if header.len() < 4096 {
                    let take = (4096 - header.len()).min(n);
                    header.extend_from_slice(&buf[..take]);
                }
                hasher.update(&buf[..n]);
            }
            Err(_) => return None,
        }
    }
    if !is_valid_pe_header(&header) {
        return None;
    }
    if hasher.finalize_hex().eq_ignore_ascii_case(expected_sha256) {
        Some(f)
    } else {
        None
    }
}

fn is_valid_pe_header(head: &[u8]) -> bool {
    if head.len() < 64 || &head[0..2] != b"MZ" {
        return false;
    }
    let pe_off = u32::from_le_bytes([head[60], head[61], head[62], head[63]]) as usize;
    pe_off >= 64 && pe_off + 4 <= head.len() && &head[pe_off..pe_off + 4] == b"PE\0\0"
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LaunchInstallerOutcome {
    Launched,
    IntegrityFailed,
    CancelledOrBlocked,
}

fn launch_installer(installer_path: &Path, expected_sha256: &str) -> LaunchInstallerOutcome {
    // When running elevated, verify and lock the parent `ProgramData\DeskPad\Updates` directory
    // against non-admin ownership/write ACEs and planted DLLs across `ShellExecuteW`.
    let _elevated_dir_lock = if crate::platform::shortcuts::is_current_process_elevated() {
        match verify_elevated_installer_dir(installer_path) {
            Ok(lock) => Some(lock),
            Err(msg) => {
                crate::core::logger::log_error("updater", &msg);
                return LaunchInstallerOutcome::IntegrityFailed;
            }
        }
    } else {
        None
    };
    // Re-verify PE structure and SHA-256 while holding a `FILE_SHARE_READ`-only lock handle across
    // `ShellExecuteW` so no local process can write, delete, or swap the installer mid-launch!
    let Some(_locked_file) = verify_and_lock_installer_file(installer_path, expected_sha256) else {
        return LaunchInstallerOutcome::IntegrityFailed;
    };
    let file_w: Vec<u16> = installer_path
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    // `/SILENT` displays Inno Setup's clean progress bar with zero manual prompts,
    // gracefully stops running DeskPad via `PrepareToInstall`, updates binaries, and restarts DeskPad!
    let params_w: Vec<u16> = "/SILENT /SUPPRESSMSGBOXES /NORESTART"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let ok = unsafe {
        let hinst = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(file_w.as_ptr()),
            PCWSTR(params_w.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        hinst.0 as usize > 32
    };
    drop(_locked_file);
    if ok {
        LaunchInstallerOutcome::Launched
    } else {
        LaunchInstallerOutcome::CancelledOrBlocked
    }
}

/// Parses a `semver` string like `"v4.7.6"`, `"4.7.6"`, or `"4.8.0-beta.1"` into `(major, minor, patch)`.
/// Rejects malformed 4+ segment strings like `"1.2.3.4"`.
pub fn parse_semver(raw: &str) -> Option<(u32, u32, u32)> {
    let core = raw
        .trim()
        .trim_start_matches(['v', 'V'])
        .split(['-', '+'])
        .next()?;
    let mut parts = core.split('.');
    let major = parts.next()?.parse::<u32>().ok()?;
    let minor = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    let patch = parts.next().unwrap_or("0").parse::<u32>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((major, minor, patch))
}

pub fn is_newer_version(current: &str, remote: &str) -> bool {
    match (parse_semver(current), parse_semver(remote)) {
        (Some(c), Some(r)) => r > c,
        _ => false,
    }
}

/// Strictly parses `https://` URLs ONLY — rejects plaintext `http://` to prevent MITM downgrade.
fn parse_http_url(url: &str) -> Option<(bool, String, u16, String)> {
    let rest = url.strip_prefix("https://")?;
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, "/".to_string()),
    };
    if authority.is_empty() || authority.contains('@') {
        return None;
    }
    let default_port = 443u16;
    let (host, port) = match authority.rfind(':') {
        Some(idx) if !authority[idx + 1..].is_empty() => {
            if let Ok(p) = authority[idx + 1..].parse::<u16>() {
                (authority[..idx].to_string(), p)
            } else {
                return None;
            }
        }
        _ => (authority.to_string(), default_port),
    };
    if host.is_empty() {
        return None;
    }
    Some((true, host, port, path))
}

/// Self-contained FIPS 180-4 SHA-256 implementation (zero external crate dependencies).
struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_bits: u64,
}

impl Sha256 {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c,
                0x1f83d9ab, 0x5be0cd19,
            ],
            buf: [0u8; 64],
            buf_len: 0,
            total_bits: 0,
        }
    }

    fn compress(&mut self, block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for i in 0..16 {
            w[i] = u32::from_be_bytes([
                block[i * 4],
                block[i * 4 + 1],
                block[i * 4 + 2],
                block[i * 4 + 3],
            ]);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let t1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(Self::K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, delta) in self.state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *slot = slot.wrapping_add(delta);
        }
    }

    fn update(&mut self, mut data: &[u8]) {
        self.total_bits = self.total_bits.wrapping_add((data.len() as u64) * 8);
        if self.buf_len > 0 {
            let need = 64 - self.buf_len;
            let take = need.min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                let blk = self.buf;
                self.compress(&blk);
                self.buf_len = 0;
            }
        }
        while data.len() >= 64 {
            let blk: [u8; 64] = data[..64].try_into().unwrap();
            self.compress(&blk);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.buf[..data.len()].copy_from_slice(data);
            self.buf_len = data.len();
        }
    }

    fn finalize_hex(mut self) -> String {
        let bit_len = self.total_bits;
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            let blk = self.buf;
            self.compress(&blk);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        let blk = self.buf;
        self.compress(&blk);
        let mut digest = [0u8; 32];
        for (i, &w) in self.state.iter().enumerate() {
            digest[i * 4..i * 4 + 4].copy_from_slice(&w.to_be_bytes());
        }
        win32_util::encode_hex(&digest)
    }
}

fn to_wide_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

struct WinHttpHandle(*mut std::ffi::c_void);
impl Drop for WinHttpHandle {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                let _ = WinHttpCloseHandle(self.0);
            }
        }
    }
}

fn open_winhttp_request(
    url: &str,
    timeout_ms: i32,
    receive_timeout_ms: i32,
    accept_header: &str,
    use_auto_proxy: bool,
) -> Result<(WinHttpHandle, WinHttpHandle, WinHttpHandle, u32, u64), ()> {
    let (secure, host, port, path) = parse_http_url(url).ok_or(())?;
    let ua_w = to_wide_nul(&format!("DeskPad/{}", CURRENT_VERSION));
    let host_w = to_wide_nul(&host);
    let path_w = to_wide_nul(&path);
    let headers_w: Vec<u16> = format!(
        "Accept: {}\r\nCache-Control: no-cache, no-store\r\nPragma: no-cache\r\n",
        accept_header
    )
    .encode_utf16()
    .collect();

    unsafe {
        let access = if use_auto_proxy {
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY
        } else {
            WINHTTP_ACCESS_TYPE_NO_PROXY
        };
        let session_raw = WinHttpOpen(
            PCWSTR(ua_w.as_ptr()),
            access,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if session_raw.is_null() {
            return Err(());
        }
        let session = WinHttpHandle(session_raw);
        let _ = WinHttpSetTimeouts(
            session.0,
            timeout_ms,
            timeout_ms,
            timeout_ms,
            receive_timeout_ms,
        );

        let conn_raw = WinHttpConnect(session.0, PCWSTR(host_w.as_ptr()), port, 0);
        if conn_raw.is_null() {
            return Err(());
        }
        let conn = WinHttpHandle(conn_raw);

        let flags = if secure {
            WINHTTP_FLAG_SECURE
        } else {
            WINHTTP_OPEN_REQUEST_FLAGS(0)
        };
        let req_raw = WinHttpOpenRequest(
            conn.0,
            w!("GET"),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            flags,
        );
        if req_raw.is_null() {
            return Err(());
        }
        let req = WinHttpHandle(req_raw);

        let redir_policy: u32 = WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP;
        let _ = WinHttpSetOption(
            Some(req.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&redir_policy.to_le_bytes()),
        );
        let _ = WinHttpAddRequestHeaders(
            req.0,
            &headers_w,
            WINHTTP_ADDREQ_FLAG_ADD | WINHTTP_ADDREQ_FLAG_REPLACE,
        );

        if WinHttpSendRequest(req.0, None, None, 0, 0, 0).is_err() {
            return Err(());
        }
        if WinHttpReceiveResponse(req.0, std::ptr::null_mut()).is_err() {
            return Err(());
        }

        let mut status: u32 = 0;
        let mut status_len = std::mem::size_of::<u32>() as u32;
        if WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut _),
            &mut status_len,
            std::ptr::null_mut(),
        )
        .is_err()
        {
            return Err(());
        }

        let mut content_len: u32 = 0;
        let mut cl_len = std::mem::size_of::<u32>() as u32;
        let total_bytes = if WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_CONTENT_LENGTH | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut content_len as *mut u32 as *mut _),
            &mut cl_len,
            std::ptr::null_mut(),
        )
        .is_ok()
        {
            content_len as u64
        } else {
            0
        };

        Ok((session, conn, req, status, total_bytes))
    }
}

/// Returns `true` when Windows has an active manual system proxy (`ProxyEnable == 1`) or PAC
/// script (`AutoConfigURL`). Proxy-free mainland China machines skip `AUTOMATIC_PROXY` completely
/// to avoid 3–5s Windows WPAD auto-discovery stalls!
fn has_windows_system_proxy() -> bool {
    use windows::Win32::System::Registry::{
        HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RRF_RT_REG_SZ, RegGetValueW,
    };
    unsafe {
        let subkey = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings");
        let mut enabled: u32 = 0;
        let mut sz = std::mem::size_of::<u32>() as u32;
        if RegGetValueW(
            HKEY_CURRENT_USER,
            subkey,
            w!("ProxyEnable"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut enabled as *mut u32 as *mut _),
            Some(&mut sz),
        )
        .is_ok()
            && enabled != 0
        {
            return true;
        }
        let mut pac_buf = [0u16; 260];
        let mut pac_bytes = (pac_buf.len() * 2) as u32;
        let pac_rc = RegGetValueW(
            HKEY_CURRENT_USER,
            subkey,
            w!("AutoConfigURL"),
            RRF_RT_REG_SZ,
            None,
            Some(pac_buf.as_mut_ptr() as *mut _),
            Some(&mut pac_bytes),
        );
        if pac_rc == ERROR_MORE_DATA || (pac_rc.is_ok() && pac_bytes > 2 && pac_buf[0] != 0) {
            return true;
        }
    }
    false
}

fn open_winhttp_smart(
    url: &str,
    timeout_ms: i32,
    receive_timeout_ms: i32,
    accept_header: &str,
    prefer_sys_proxy: bool,
) -> Result<(WinHttpHandle, WinHttpHandle, WinHttpHandle, u32, u64), ()> {
    if prefer_sys_proxy {
        open_winhttp_request(url, timeout_ms, receive_timeout_ms, accept_header, true)
            .or_else(|_| {
                open_winhttp_request(url, timeout_ms, receive_timeout_ms, accept_header, false)
            })
    } else {
        open_winhttp_request(url, timeout_ms, receive_timeout_ms, accept_header, false)
    }
}

fn winhttp_get_text(
    url: &str,
    timeout_ms: i32,
    accept_header: &str,
    prefer_sys_proxy: bool,
) -> Result<(u32, String), ()> {
    let (_s, _c, req, status, _) =
        open_winhttp_smart(url, timeout_ms, timeout_ms, accept_header, prefer_sys_proxy)?;

    let mut body = Vec::with_capacity(8192);
    let mut chunk = [0u8; 8192];
    unsafe {
        loop {
            let mut avail: u32 = 0;
            if WinHttpQueryDataAvailable(req.0, &mut avail).is_err() {
                return Err(());
            }
            if avail == 0 {
                break;
            }
            let want = (avail as usize).min(chunk.len()) as u32;
            let mut got: u32 = 0;
            if WinHttpReadData(req.0, chunk.as_mut_ptr() as *mut _, want, &mut got).is_err() {
                return Err(());
            }
            if got == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..got as usize]);
            if body.len() > 2 * 1024 * 1024 {
                return Err(());
            }
        }
    }
    Ok((status, String::from_utf8_lossy(&body).into_owned()))
}

fn winhttp_download_pe_file<F: FnMut(u64, u64)>(
    url: &str,
    dest_path: &Path,
    expected_size: u64,
    expected_sha256: &str,
    mut on_progress: F,
) -> Result<String, ()> {
    let use_sys_proxy = has_windows_system_proxy();
    let (_s, _c, req, status, resp_len) = open_winhttp_smart(
        url,
        8000,
        15_000,
        "application/octet-stream",
        use_sys_proxy,
    )?;
    if status != 200 {
        return Err(());
    }
    if resp_len > MAX_INSTALLER_SIZE {
        return Err(());
    }

    let total = if resp_len > 0 { resp_len } else { expected_size };
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(dest_path)
        .map_err(|_| ())?;
    let mut buf = [0u8; 32 * 1024];
    let mut written: u64 = 0;
    let mut header_buf = Vec::with_capacity(4096);
    let mut mz_checked = false;
    let mut hasher = Sha256::new();
    let mut last_cb = Instant::now();

    unsafe {
        loop {
            let mut avail: u32 = 0;
            if WinHttpQueryDataAvailable(req.0, &mut avail).is_err() {
                return Err(());
            }
            if avail == 0 {
                break;
            }
            let want = (avail as usize).min(buf.len()) as u32;
            let mut got: u32 = 0;
            if WinHttpReadData(req.0, buf.as_mut_ptr() as *mut _, want, &mut got).is_err() {
                return Err(());
            }
            if got == 0 {
                break;
            }
            let slice = &buf[..got as usize];
            if written.saturating_add(got as u64) > MAX_INSTALLER_SIZE {
                return Err(());
            }

            if header_buf.len() < 4096 {
                let take = (4096 - header_buf.len()).min(slice.len());
                header_buf.extend_from_slice(&slice[..take]);
                if !mz_checked && header_buf.len() >= 2 {
                    mz_checked = true;
                    if &header_buf[0..2] != b"MZ" {
                        return Err(());
                    }
                }
            }

            hasher.update(slice);
            file.write_all(slice).map_err(|_| ())?;
            written += got as u64;
            if last_cb.elapsed() >= Duration::from_millis(120) {
                last_cb = Instant::now();
                on_progress(written, total);
            }
        }
    }

    file.sync_all().map_err(|_| ())?;
    on_progress(written, total);

    if !is_valid_pe_header(&header_buf) || written < MIN_INSTALLER_SIZE {
        return Err(());
    }
    if resp_len > 0 && written != resp_len {
        return Err(());
    }
    if expected_size > 0 && written != expected_size {
        return Err(());
    }
    let actual_sha = hasher.finalize_hex();
    if !actual_sha.eq_ignore_ascii_case(expected_sha256) {
        return Err(());
    }
    Ok(actual_sha)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_compares_semver_tags_accurately() {
        assert_eq!(parse_semver("4.7.6"), Some((4, 7, 6)));
        assert_eq!(parse_semver("v4.8.0"), Some((4, 8, 0)));
        assert_eq!(parse_semver("V5.0.1-rc.1"), Some((5, 0, 1)));
        assert_eq!(parse_semver("1.2.3.4"), None);
        assert_eq!(parse_semver("not-a-version"), None);

        assert!(is_newer_version("4.7.6", "v4.7.7"));
        assert!(is_newer_version("4.7.6", "4.8.0"));
        assert!(is_newer_version("4.7.6", "5.0.0"));
        assert!(!is_newer_version("4.7.6", "v4.7.6"));
        assert!(!is_newer_version("4.7.6", "v4.7.5"));
    }

    #[test]
    fn sha256_matches_standard_test_vectors() {
        let mut h = Sha256::new();
        h.update(b"abc");
        assert_eq!(
            h.finalize_hex(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn parses_github_release_json_and_builds_mirrored_urls() {
        let json = r#"{
            "tag_name": "v4.8.0",
            "draft": false,
            "prerelease": false,
            "assets": [
                {
                    "name": "checksums.txt",
                    "browser_download_url": "https://github.com/LukeNcCode/DeskPad/releases/download/v4.8.0/checksums.txt",
                    "size": 128
                },
                {
                    "name": "DeskPad-Setup-4.8.0.exe",
                    "browser_download_url": "https://github.com/LukeNcCode/DeskPad/releases/download/v4.8.0/DeskPad-Setup-4.8.0.exe",
                    "size": 2450000,
                    "digest": "sha256:ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
                }
            ]
        }"#;
        let info = parse_release_json(json).expect("valid release JSON must parse");
        assert_eq!(info.version, "4.8.0");
        assert_eq!(info.asset_name, "DeskPad-Setup-4.8.0.exe");
        assert_eq!(info.size_bytes, 2_450_000);
        assert_eq!(
            info.sha256.as_deref(),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        assert_eq!(
            build_mirrored_url("https://gh-proxy.com/", &info.download_url),
            "https://gh-proxy.com/https://github.com/LukeNcCode/DeskPad/releases/download/v4.8.0/DeskPad-Setup-4.8.0.exe"
        );
        assert_eq!(
            build_mirrored_url("", &info.download_url),
            info.download_url
        );

        let order = build_download_node_order(Some("https://gh-proxy.org/"), None);
        assert_eq!(order[0].1, "https://gh-proxy.org/");
        assert!(order.iter().any(|(_, p)| p.is_empty())); // Direct fallback always included
    }

    #[test]
    fn rejects_plaintext_http_and_untrusted_download_hosts() {
        assert_eq!(
            parse_http_url("https://gh-proxy.com/https://api.github.com/repos/a/b/releases/latest"),
            Some((
                true,
                "gh-proxy.com".to_string(),
                443,
                "/https://api.github.com/repos/a/b/releases/latest".to_string()
            ))
        );
        assert_eq!(parse_http_url("http://127.0.0.1:7897/test"), None);
        assert!(!is_trusted_release_download_url("https://evil.example.com/DeskPad-Setup-9.9.9.exe"));
        assert!(!is_trusted_release_download_url(
            "https://github.com/LukeNcCode/DeskPad/releases/download/v4.9.4/%2e%2e/evil.exe"
        ));
        assert!(!is_trusted_release_download_url(
            "https://github.com/LukeNcCode/DeskPad/releases/download/v4.9.4/DeskPad-Setup-4.9.4.exe?x=1"
        ));
        assert!(canonical_stable_version_from_tag(r"v9.9.9+\..\..\Windows\pwn").is_none());
        assert!(canonical_stable_version_from_tag(r"v9.9.9-\..\..\Windows\pwn").is_none());
        assert_eq!(
            canonical_stable_version_from_tag("v4.9.9"),
            Some("4.9.9".to_string())
        );
        assert!(is_trusted_release_download_url(
            "https://github.com/LukeNcCode/DeskPad/releases/download/v4.9.4/DeskPad-Setup-4.9.4.exe"
        ));
    }

    #[test]
    fn prevents_rogue_mirror_hijack_while_jumping_to_latest_verified_release() {
        let list_json = r#"[
            {
                "tag_name": "v5.0.0",
                "draft": true,
                "prerelease": false,
                "assets": [{"name": "DeskPad-Setup-5.0.0.exe", "browser_download_url": "https://github.com/LukeNcCode/DeskPad/releases/download/v5.0.0/DeskPad-Setup-5.0.0.exe", "size": 3000000}]
            },
            {
                "tag_name": "v4.9.5-beta.1",
                "draft": false,
                "prerelease": true,
                "assets": [{"name": "DeskPad-Setup-4.9.5.exe", "browser_download_url": "https://github.com/LukeNcCode/DeskPad/releases/download/v4.9.5/DeskPad-Setup-4.9.5.exe", "size": 3000000}]
            },
            {
                "tag_name": "v4.9.1",
                "draft": false,
                "prerelease": false,
                "assets": [{"name": "DeskPad-Setup-4.9.1.exe", "browser_download_url": "https://github.com/LukeNcCode/DeskPad/releases/download/v4.9.1/DeskPad-Setup-4.9.1.exe", "size": 3189783}]
            },
            {
                "tag_name": "v4.9.3",
                "draft": false,
                "prerelease": false,
                "assets": [{"name": "DeskPad-Setup-4.9.3.exe", "browser_download_url": "https://github.com/LukeNcCode/DeskPad/releases/download/v4.9.3/DeskPad-Setup-4.9.3.exe", "size": 3192000}]
            },
            {
                "tag_name": "v4.9.2",
                "draft": false,
                "prerelease": false,
                "assets": [{"name": "DeskPad-Setup-4.9.2.exe", "browser_download_url": "https://github.com/LukeNcCode/DeskPad/releases/download/v4.9.2/DeskPad-Setup-4.9.2.exe", "size": 3190944}]
            }
        ]"#;
        let highest = parse_release_json(list_json).expect("releases array must pick highest stable release");
        assert_eq!(highest.version, "4.9.3");

        let mk = |ver: &str, sha: Option<&str>| ReleaseInfo {
            version: ver.to_string(),
            asset_name: format!("DeskPad-Setup-{ver}.exe"),
            download_url: format!("https://github.com/LukeNcCode/DeskPad/releases/download/v{ver}/DeskPad-Setup-{ver}.exe"),
            size_bytes: 3_190_000,
            sha256: sha.map(String::from),
        };
        let real_493_sha = "1111111111111111111111111111111111111111111111111111111111111111";
        let rogue_sha = "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff";
        // Rogue mirror 0 arrives FIRST with SAME version + URL as Direct but FORGED sha256,
        // and another rogue mirror returns v9.9.9 -> MUST keep GitHub Direct's EXACT sha256 and
        // prefer ONLY a mirror matching Direct's exact sha256!
        let mut direct_493_atom = mk("4.9.3", Some(real_493_sha));
        direct_493_atom.size_bytes = 0; // simulate Direct Atom fallback (score=2 vs rogue score=3)
        let picked = select_highest_release(vec![
            (mk("4.9.3", Some(rogue_sha)), "GH-Proxy 加速".into(), "https://gh-proxy.com/".into(), 0),
            (mk("9.9.9", Some(rogue_sha)), "GH-Proxy 备用".into(), "https://gh-proxy.org/".into(), 1),
            (direct_493_atom, "GitHub 直连".into(), "".into(), 4),
            (mk("4.9.3", Some(real_493_sha)), "GH-Proxy 香港".into(), "https://hk.gh-proxy.com/".into(), 2),
        ])
        .expect("must select authoritative release");
        assert_eq!(picked.0.version, "4.9.3");
        assert_eq!(picked.0.sha256.as_deref(), Some(real_493_sha));
        assert_eq!(picked.1, "GH-Proxy 香港");

        // Without GitHub Direct: unsigned candidates are strictly rejected; quorum agrees on (ver, url, sha256)
        let quorum = select_highest_release(vec![
            (mk("9.9.9", None), "GH-Proxy 加速".into(), "https://gh-proxy.com/".into(), 0),
            (mk("4.9.3", Some(real_493_sha)), "GH-Proxy 备用".into(), "https://gh-proxy.org/".into(), 1),
            (mk("4.9.3", Some(real_493_sha)), "GH-Proxy 香港".into(), "https://hk.gh-proxy.com/".into(), 2),
        ])
        .expect("must pick quorum release");
        assert_eq!(quorum.0.version, "4.9.3");
        assert_eq!(quorum.3, None);

        // Stale CDN cache on 2 mirrors (v4.9.7) vs 1 fresh mirror with SHA-256 (v4.9.8) -> MUST jump straight to v4.9.8!
        let fresh_498 = mk(
            "4.9.8",
            Some("60ef44b5dae0b2aa80bf2d489d7b52ed69ca08d59c605307041f5a7f9e2c6f61"),
        );
        let stale_497 = mk(
            "4.9.7",
            Some("8b7de6bc66d0dfb0714fba3f77693dc1cc47429498b51ee1be4e94b8b3e762ca"),
        );
        let jump = select_highest_release(vec![
            (stale_497.clone(), "GH-Proxy 加速".into(), "https://gh-proxy.com/".into(), 0),
            (stale_497.clone(), "GH-Proxy 备用".into(), "https://gh-proxy.org/".into(), 1),
            (fresh_498.clone(), "GH-Proxy 香港".into(), "https://hk.gh-proxy.com/".into(), 2),
        ])
        .expect("multi-operator quorum must win over uncorroborated single mirror");
        assert_eq!(jump.1, "GH-Proxy 加速");
        // Multi-operator quorum (`gh-proxy.com` + `gh-proxy.org`) on 4.9.7 MUST NOT be overridden
        // by a single uncorroborated subdomain (`hk.gh-proxy.com`) claiming 4.9.8!
        assert_eq!(jump.0.version, "4.9.7");
        assert_eq!(jump.3, None);

        // When only same-operator subdomains (`gh-proxy.com` + `hk.gh-proxy.com`) agree,
        // they count as ONE operator (`has_quorum == false`) and exclude ALL `gh-proxy.com`
        // subdomains from `.exe` download so `gh-proxy.org` or GitHub Direct must corroborate!
        let same_op = select_highest_release(vec![
            (fresh_498.clone(), "GH-Proxy 加速".into(), "https://gh-proxy.com/".into(), 0),
            (fresh_498.clone(), "GH-Proxy 香港".into(), "https://hk.gh-proxy.com/".into(), 2),
        ])
        .expect("same-operator subdomains must require cross-operator download");
        assert_eq!(same_op.0.version, "4.9.8");
        assert_eq!(same_op.3.as_deref(), Some("https://gh-proxy.com/"));
        let cross_dl = build_download_node_order(Some(same_op.2.as_str()), same_op.3.as_deref());
        assert_eq!(cross_dl[0].1, "https://gh-proxy.org/");
        assert!(!cross_dl.iter().any(|(_, p)| *p == "https://gh-proxy.com/" || *p == "https://hk.gh-proxy.com/" || *p == "https://edgeone.gh-proxy.com/"));

        // Even when ONLY 1 mirror responds, it STILL excludes its operator domain from `.exe` download!
        let lone = select_highest_release(vec![(
            fresh_498.clone(),
            "GH-Proxy 香港".into(),
            "https://hk.gh-proxy.com/".into(),
            2,
        )])
        .expect("lone verified mirror must cross-download from another operator");
        assert_eq!(lone.3.as_deref(), Some("https://hk.gh-proxy.com/"));

        // Even with only 2 disagreeing operators (1 stale + 1 fresh), pick highest verified & cross-download!
        let two_disagree = select_highest_release(vec![
            (stale_497, "GH-Proxy 加速".into(), "https://gh-proxy.com/".into(), 0),
            (fresh_498, "GH-Proxy 备用".into(), "https://gh-proxy.org/".into(), 1),
        ])
        .expect("2 disagreeing mirrors must pick highest verified release instead of failing");
        assert_eq!(two_disagree.0.version, "4.9.8");
        assert_eq!(two_disagree.3.as_deref(), Some("https://gh-proxy.org/"));

        // Direct preferred ("") must NEVER jump ahead of China acceleration mirrors for .exe download!
        let dl_order = build_download_node_order(Some(""), None);
        assert!(!dl_order[0].1.is_empty(), "China mirror must stay ahead of GitHub Direct for downloads");
        assert!(dl_order.last().unwrap().1.is_empty(), "GitHub Direct must remain final fallback");
    }

    #[test]
    fn parses_releases_atom_feed_with_sha256_and_skips_prereleases() {
        let atom = r#"<?xml version="1.0" encoding="UTF-8"?>
<feed xmlns="http://www.w3.org/2005/Atom">
  <entry>
    <id>tag:github.com,2008:Repository/1512036880/v5.0.0-beta.1</id>
    <link rel="alternate" type="text/html" href="https://github.com/LukeNcCode/DeskPad/releases/tag/v5.0.0-beta.1"/>
    <title>DeskPad v5.0.0-beta.1</title>
    <content type="html">&lt;p&gt;beta&lt;/p&gt;</content>
  </entry>
  <entry>
    <id>tag:github.com,2008:Repository/1512036880/v4.9.7</id>
    <link rel="alternate" type="text/html" href="https://github.com/LukeNcCode/DeskPad/releases/tag/v4.9.7"/>
    <title>DeskPad v4.9.7</title>
    <content type="html">&lt;li&gt;&lt;code&gt;DeskPad-Setup-4.9.7.exe&lt;/code&gt; SHA256: &lt;code&gt;8b7de6bc66d0dfb0714fba3f77693dc1cc47429498b51ee1be4e94b8b3e762ca&lt;/code&gt;&lt;/li&gt;</content>
  </entry>
  <entry>
    <id>tag:github.com,2008:Repository/1512036880/v4.9.8</id>
    <link rel="alternate" type="text/html" href="https://github.com/LukeNcCode/DeskPad/releases/tag/v4.9.8"/>
    <title>DeskPad v4.9.8</title>
    <content type="html">&lt;li&gt;&lt;code&gt;DeskPad-Setup-4.9.8.exe&lt;/code&gt; SHA256: &lt;code&gt;60ef44b5dae0b2aa80bf2d489d7b52ed69ca08d59c605307041f5a7f9e2c6f61&lt;/code&gt;&lt;/li&gt;</content>
  </entry>
</feed>"#;
        let info = parse_releases_atom(atom).expect("Atom feed must parse cleanly");
        assert_eq!(info.version, "4.9.8");
        assert_eq!(info.asset_name, "DeskPad-Setup-4.9.8.exe");
        assert_eq!(
            info.download_url,
            "https://github.com/LukeNcCode/DeskPad/releases/download/v4.9.8/DeskPad-Setup-4.9.8.exe"
        );
        assert_eq!(
            info.sha256.as_deref(),
            Some("60ef44b5dae0b2aa80bf2d489d7b52ed69ca08d59c605307041f5a7f9e2c6f61")
        );
    }

    #[test]
    fn verify_and_lock_installer_file_blocks_concurrent_modification() {
        let dir = std::env::temp_dir().join(format!(
            "deskpad_updater_lock_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let file_path = dir.join("DeskPad-Setup-4.10.0.exe");

        // Build a synthetic valid PE payload meeting MIN_INSTALLER_SIZE
        let mut payload = vec![0u8; MIN_INSTALLER_SIZE as usize];
        payload[0..2].copy_from_slice(b"MZ");
        payload[60..64].copy_from_slice(&0x80u32.to_le_bytes());
        payload[0x80..0x84].copy_from_slice(b"PE\0\0");
        let digest = sha256_hex(&payload);
        fs::write(&file_path, &payload).unwrap();

        // Wrong SHA-256 must be rejected
        assert!(verify_and_lock_installer_file(
            &file_path,
            "0000000000000000000000000000000000000000000000000000000000000000"
        )
        .is_none());

        // Valid SHA-256 locks out concurrent writers & deletion until dropped (H-07 TOCTOU defense!)
        let locked = verify_and_lock_installer_file(&file_path, &digest)
            .expect("valid PE + SHA-256 must lock cleanly");
        assert!(
            fs::OpenOptions::new().write(true).open(&file_path).is_err(),
            "concurrent write MUST fail while FILE_SHARE_READ-only lock is held"
        );
        assert!(
            fs::remove_file(&file_path).is_err(),
            "concurrent delete MUST fail while FILE_SHARE_READ-only lock is held"
        );
        // Concurrent read (e.g. Windows loader / ShellExecuteW) MUST still succeed!
        assert!(fs::File::open(&file_path).is_ok());

        drop(locked);
        fs::remove_file(&file_path).expect("file unlocks cleanly after drop");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn mirror_operator_domain_handles_subdomains_and_common_public_suffixes() {
        assert_eq!(mirror_operator_domain(""), "github.com");
        assert_eq!(mirror_operator_domain("https://gh-proxy.com/"), "gh-proxy.com");
        assert_eq!(
            mirror_operator_domain("https://hk.gh-proxy.com/"),
            "gh-proxy.com"
        );
        assert_eq!(
            mirror_operator_domain("https://edgeone.gh-proxy.com/"),
            "gh-proxy.com"
        );
        assert_eq!(mirror_operator_domain("https://gh-proxy.org/"), "gh-proxy.org");
        assert_eq!(
            mirror_operator_domain("https://a.mirror1.com.cn/"),
            "mirror1.com.cn"
        );
        assert_eq!(
            mirror_operator_domain("https://b.mirror2.com.cn/"),
            "mirror2.com.cn"
        );
        assert_ne!(
            mirror_operator_domain("https://cdn.alpha.co.uk/"),
            mirror_operator_domain("https://cdn.beta.co.uk/")
        );
    }

    #[test]
    fn hardened_admin_dir_sddl_validation_blocks_users_and_creator_owner_writes() {
        assert!(is_non_admin_ace_mask_safe(0x0012_00A9)); // RX only
        assert!(is_non_admin_ace_mask_safe(0x0012_0089)); // Read only
        assert!(!is_non_admin_ace_mask_safe(0x0012_01BF)); // Modify
        assert!(!is_non_admin_ace_mask_safe(0x0000_0002)); // FILE_WRITE_DATA / ADD_FILE
        assert!(!is_non_admin_ace_mask_safe(0x0000_0004)); // FILE_APPEND_DATA / ADD_SUBDIRECTORY
        assert!(!is_non_admin_ace_mask_safe(0x0004_0000)); // WRITE_DAC
        assert!(!is_non_admin_ace_mask_safe(0x0008_0000)); // WRITE_OWNER
        assert!(!is_non_admin_ace_mask_safe(0x1000_0000)); // GENERIC_ALL

        let check = |sddl: &str| -> Result<(), String> {
            let sd = parse_sddl(sddl)?;
            verify_sd_admin_only(PSECURITY_DESCRIPTOR(sd.0))
        };

        // Canonical hardened SD with Administrators or SYSTEM owner MUST pass
        assert!(check(&format!("O:BA{}", HARDENED_ADMIN_DIR_SDDL)).is_ok());
        assert!(check(&format!("O:SY{}", HARDENED_ADMIN_DIR_SDDL)).is_ok());
        assert!(check("O:BAD:P").is_ok());

        // Non-admin owner (e.g. directory pre-created by standard user) MUST be rejected
        assert!(check(&format!("O:BU{}", HARDENED_ADMIN_DIR_SDDL)).is_err());

        // Unprotected DACL (inherits permissive ProgramData ACEs) MUST be rejected
        assert!(check("O:BAD:(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)").is_err());

        // NULL DACL (grants Everyone Full Control) MUST be rejected
        assert!(check("O:BAD:NO_ACCESS_CONTROL").is_err());

        // CREATOR OWNER full control or Users write/append/create MUST be rejected
        assert!(check("O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;CO)").is_err());
        assert!(check("O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1201bf;;;BU)").is_err());
        assert!(check("O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;CI;WDAD;;;BU)").is_err());

        assert!(is_allowed_updates_dir_file_name("DeskPad-Setup-4.12.0.exe"));
        assert!(!is_allowed_updates_dir_file_name("dwmapi.dll"));
        assert!(!is_allowed_updates_dir_file_name("DeskPad-Setup-4.12.0.exe.local"));
    }

    #[test]
    fn elevated_dir_verification_rejects_untrusted_temp_dir_or_hardens_when_elevated() {
        let dir = std::env::temp_dir().join(format!(
            "deskpad_updater_acl_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        if crate::platform::shortcuts::is_current_process_elevated() {
            // Elevated runner: verify atomic creation & strict validation in an isolated temp dir.
            let nested = dir.join("protected");
            assert!(ensure_hardened_admin_dir(&nested).is_ok());
            assert!(verify_existing_admin_dir_strict(&nested).is_ok());
            let planted_dll = nested.join("version.dll");
            fs::write(&planted_dll, b"fake").unwrap();
            assert!(verify_no_unexpected_files_in_updates_dir(&nested).is_err());
            fs::remove_file(&planted_dll).unwrap();
            assert!(verify_no_unexpected_files_in_updates_dir(&nested).is_ok());
        } else {
            // Standard user runner: directory owned by the test user MUST fail owner verification.
            assert!(verify_existing_admin_dir_strict(&dir).is_err());
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
