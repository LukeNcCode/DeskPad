use std::ffi::OsStr;
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM, MOVEFILE_COPY_ALLOWED, MOVEFILE_WRITE_THROUGH,
    MOVE_FILE_FLAGS, MoveFileExW,
};
use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

use crate::desktop_icons;
use crate::layout_store::{self, DesktopLayout};
use crate::persistence::{self, LoadOutcome};
use crate::shortcuts;
use crate::win32_util;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultState {
    #[serde(default)]
    pub collected: bool,
    /// When `collected == true`, automatically tuck newly installed User Desktop app shortcuts
    /// into DeskPad's Launchpad vault so Desktop stays clean like macOS.
    #[serde(default = "default_true")]
    pub auto_collect_new: bool,
    #[serde(skip)]
    pub load_failed_io: bool,
}

fn default_true() -> bool {
    true
}

impl Default for VaultState {
    fn default() -> Self {
        Self {
            collected: false,
            auto_collect_new: true,
            load_failed_io: false,
        }
    }
}

pub fn vault_root() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("DeskPad").join("Vault")
}

pub fn state_path() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("DeskPad").join("vault_state.json")
}

pub fn vault_user_dir() -> PathBuf {
    vault_root().join("user")
}

pub fn vault_public_dir() -> PathBuf {
    vault_root().join("public")
}

/// Snapshot #1: Original Desktop layout (all app shortcuts + real folders/documents + system icons).
pub fn original_layout_path() -> PathBuf {
    vault_root().join("original_layout.json")
}

/// Snapshot #2: Clean/Organized Desktop layout (independent positions of real folders/documents + system icons).
pub fn clean_layout_path() -> PathBuf {
    vault_root().join("clean_layout.json")
}

/// Legacy single-layout path from v2.1–v3.2 (migrated seamlessly into `original_layout.json` on first load).
fn legacy_layout_path() -> PathBuf {
    vault_root().join("layout.json")
}

fn load_original_layout() -> DesktopLayout {
    let p = original_layout_path();
    if p.exists() {
        DesktopLayout::load(&p)
    } else {
        DesktopLayout::load(&legacy_layout_path())
    }
}

pub fn ensure_vault_dirs() {
    let _ = win32_util::safe_create_dir_all(&vault_user_dir());
    let _ = win32_util::safe_create_dir_all(&vault_public_dir());
}

impl VaultState {
    pub fn load() -> Self {
        ensure_vault_dirs();
        match persistence::load_json_with_backup::<VaultState>(&state_path()) {
            LoadOutcome::Loaded(s) => s,
            LoadOutcome::NotFound | LoadOutcome::Corrupt { .. } => Self::default(),
            LoadOutcome::IoError => Self {
                load_failed_io: true,
                ..Self::default()
            },
        }
    }

    pub fn save(&self) {
        if self.load_failed_io {
            return;
        }
        ensure_vault_dirs();
        let _ = persistence::atomic_write_json(&state_path(), self, true);
    }
}

/// Strictly identifies ONLY application shortcuts/launchers (`.lnk` excluding folder shortcuts,
/// `.url`, `.appref-ms`, `.exe`). Real user documents, folders, and reparse points ALWAYS return
/// `false` and remain 100% untouched on the native Windows Desktop!
pub fn is_collectable_app_shortcut(path: &Path) -> bool {
    if win32_util::is_reparse_point(path) {
        return false;
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.is_dir() {
        return false;
    }
    let attrs = meta.file_attributes();
    if (attrs & FILE_ATTRIBUTE_HIDDEN.0) != 0 || (attrs & FILE_ATTRIBUTE_SYSTEM.0) != 0 {
        return false;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "lnk" => !shortcuts::is_folder_lnk(path),
        "url" | "appref-ms" | "exe" => true,
        _ => false,
    }
}

/// Strict allowlist for files permitted to be restored into Admin-protected `Public\Desktop`:
/// ONLY non-reparse-point shortcut files (`.lnk`, `.url`, `.appref-ms`), NEVER arbitrary executables
/// or scripts dropped into user-writable `%LOCALAPPDATA%\DeskPad\Vault\public`.
fn is_safe_public_restore_entry(path: &Path) -> bool {
    if win32_util::is_reparse_point(path) {
        return false;
    }
    let Ok(meta) = fs::symlink_metadata(path) else {
        return false;
    };
    if meta.is_dir() {
        return false;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    matches!(ext.as_str(), "lnk" | "url" | "appref-ms")
}

fn is_managed_vault_or_desktop_dir(dir: &Path) -> bool {
    if win32_util::has_reparse_point_in_ancestors(dir) {
        return false;
    }
    let target = norm_dir_key(dir);
    let mut allowed = vec![norm_dir_key(&vault_user_dir()), norm_dir_key(&vault_public_dir())];
    if let Some(u) = desktop_icons::get_user_desktop_path() {
        allowed.push(norm_dir_key(&u));
    }
    if let Some(p) = shortcuts::get_public_desktop_path() {
        allowed.push(norm_dir_key(&p));
    }
    allowed.iter().any(|a| a == &target)
}

fn is_vault_dir(dir: &Path) -> bool {
    let target = norm_dir_key(dir);
    target == norm_dir_key(&vault_user_dir()) || target == norm_dir_key(&vault_public_dir())
}

#[link(name = "advapi32")]
extern "system" {
    fn SetNamedSecurityInfoW(
        p_object_name: *mut u16,
        object_type: u32,
        security_info: u32,
        psid_owner: *mut std::ffi::c_void,
        psid_group: *mut std::ffi::c_void,
        p_dacl: *mut std::ffi::c_void,
        p_sacl: *mut std::ffi::c_void,
    ) -> u32;
}

/// Resets NTFS DACL inheritance on files moved into `C:\Users\Public\Desktop` so they inherit
/// Admin-protected Public Desktop ACLs instead of preserving a Medium-IL user-writable ACL.
fn reset_inherited_dacl(path: &Path) {
    const SE_FILE_OBJECT: u32 = 1;
    const DACL_SECURITY_INFORMATION: u32 = 0x0000_0004;
    const UNPROTECTED_DACL_SECURITY_INFORMATION: u32 = 0x2000_0000;
    let mut wide = win32_util::path_to_wide(path);
    unsafe {
        let _ = SetNamedSecurityInfoW(
            wide.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION | UNPROTECTED_DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
    }
}

fn is_public_desktop_dir(dir: &Path) -> bool {
    shortcuts::get_public_desktop_path()
        .map(|p| norm_dir_key(&p) == norm_dir_key(dir))
        .unwrap_or(false)
}

/// Switches to Clean/Organized Desktop:
/// 1. Saves current Original Desktop full coordinates into Snapshot #1 (`original_layout.json`).
/// 2. Collects ONLY app shortcuts into Vault (leaving all real documents/folders untouched in place!).
/// 3. Restores Snapshot #2 (`clean_layout.json`) so folders/documents/system icons glide into their
///    independent Clean Desktop arrangement!
pub fn collect_desktop_apps() -> VaultState {
    ensure_vault_dirs();
    desktop_icons::set_desktop_icons_visible(true);

    let prev_state = VaultState::load();

    // 1. If currently on Original Desktop, snapshot EVERY icon's position into original_layout.json
    if !prev_state.collected {
        if let Some(live_layout) = layout_store::capture_desktop_layout() {
            let mut orig = load_original_layout();
            orig.merge_from(&live_layout);
            orig.save(&original_layout_path());
        }
    }

    // 2. Move ONLY app shortcuts from User Desktop -> Vault\user\
    if let Some(user_desktop) = desktop_icons::get_user_desktop_path() {
        let _ = move_matching_entries(&user_desktop, &vault_user_dir(), true, false);
    }

    // 3. Move ONLY app shortcuts from Public Desktop -> Vault\public\ (elevated helper if needed)
    if let Some(public_desktop) = shortcuts::get_public_desktop_path() {
        move_public_shortcuts_with_elevation(&public_desktop, &vault_public_dir());
    }

    let mut state = VaultState::load();
    state.collected = true;
    state.save();

    // 4. Switch desktop icons to Snapshot #2 (`clean_layout.json`), or initialize it on first switch!
    let clean_path = clean_layout_path();
    let clean_layout = DesktopLayout::load(&clean_path);
    if !clean_layout.items.is_empty() {
        layout_store::restore_full_layout(&clean_layout, &[]);
    } else {
        layout_store::refresh_desktop_view();
        std::thread::sleep(std::time::Duration::from_millis(200));
        if let Some(initial_clean) = layout_store::capture_desktop_layout() {
            initial_clean.save(&clean_path);
        }
    }

    state
}

/// Silently collects any newly created app shortcuts on User Desktop when `collected && auto_collect_new`.
/// Never touches documents/folders and ONLY records the newly collected shortcuts' coordinates
/// without overwriting real folders' Original Desktop snapshot!
pub fn auto_collect_new_user_shortcuts() -> bool {
    let state = VaultState::load();
    if !state.collected || !state.auto_collect_new {
        return false;
    }
    let Some(user_desktop) = desktop_icons::get_user_desktop_path() else {
        return false;
    };
    if !has_collectable_shortcuts(&user_desktop) {
        return false;
    }

    let live_before = layout_store::capture_desktop_layout();
    let moved = move_matching_entries(&user_desktop, &vault_user_dir(), true, false);
    if !moved.is_empty() {
        if let Some(live) = live_before {
            let mut orig = load_original_layout();
            orig.merge_only_keys(&live, &moved);
            orig.save(&original_layout_path());
        }
        layout_store::refresh_desktop_view();
        return true;
    }
    false
}

/// Switches back to Original Desktop:
/// 1. Saves current Clean Desktop arrangement (folders/documents/system icons) into Snapshot #2 (`clean_layout.json`).
/// 2. Restores all collected app shortcuts from Vault back onto User + Public Desktop.
/// 3. Restores FULL Snapshot #1 (`original_layout.json`) — repositioning BOTH restored app shortcuts
///    AND all real folders/documents/system icons back to their exact Original Desktop coordinates!
pub fn restore_desktop_apps() -> VaultState {
    ensure_vault_dirs();
    desktop_icons::set_desktop_icons_visible(true);

    let prev_state = VaultState::load();

    // 1. Save Clean Desktop snapshot BEFORE switching back to Original Desktop!
    if prev_state.collected {
        if let Some(live_clean) = layout_store::capture_desktop_layout() {
            live_clean.save(&clean_layout_path());
        }
    }

    let mut restored_keys = Vec::new();
    if let Some(user_desktop) = desktop_icons::get_user_desktop_path() {
        restored_keys.extend(move_matching_entries(
            &vault_user_dir(),
            &user_desktop,
            false,
            false,
        ));
    }

    if let Some(public_desktop) = shortcuts::get_public_desktop_path() {
        restored_keys.extend(restore_public_with_elevation(
            &vault_public_dir(),
            &public_desktop,
        ));
        // Safety fallback: if UAC was cancelled and shortcuts remain in Vault\public\, restore to User Desktop
        if has_any_entries(&vault_public_dir()) {
            if let Some(user_desktop) = desktop_icons::get_user_desktop_path() {
                restored_keys.extend(move_matching_entries(
                    &vault_public_dir(),
                    &user_desktop,
                    false,
                    false,
                ));
            }
        }
    }

    let mut state = VaultState::load();
    state.collected = false;
    state.save();

    // 3. Apply FULL Original Desktop snapshot (restored shortcuts + folders + documents + system icons!)
    let original_layout = load_original_layout();
    layout_store::restore_full_layout(&original_layout, &restored_keys);
    state
}

pub fn set_auto_collect_new(enabled: bool) -> VaultState {
    let mut state = VaultState::load();
    state.auto_collect_new = enabled;
    state.save();
    state
}

/// Transparently resolves any app/executable/shortcut path across live Desktop (`User` / `Public`)
/// and DeskPad's Vault (`Vault\user` / `Vault\public`):
/// - If `path` already exists where it points, returns it immediately.
/// - If a Desktop `.exe` / shortcut was moved into Vault by "整理桌面" (or restored from Vault back
///   to Desktop), automatically locates its live copy so Dock icons, launching, and running-window
///   grouping NEVER break regardless of Desktop mode!
pub fn resolve_live_path(path: &Path) -> PathBuf {
    let mut dirs = Vec::with_capacity(4);
    if let Some(u) = desktop_icons::get_user_desktop_path() {
        dirs.push(u);
    }
    dirs.push(vault_user_dir());
    if let Some(p) = shortcuts::get_public_desktop_path() {
        dirs.push(p);
    }
    dirs.push(vault_public_dir());
    resolve_live_path_in_dirs(path, &dirs)
}

fn norm_dir_key(p: &Path) -> String {
    p.to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_lowercase()
}

fn resolve_live_path_in_dirs(path: &Path, sibling_dirs: &[PathBuf]) -> PathBuf {
    if path.exists() {
        return path.to_path_buf();
    }
    let Some(fname) = path.file_name() else {
        return path.to_path_buf();
    };
    let Some(parent) = path.parent() else {
        return path.to_path_buf();
    };
    let parent_norm = norm_dir_key(parent);
    let managed = sibling_dirs.iter().any(|d| norm_dir_key(d) == parent_norm);
    if !managed {
        return path.to_path_buf();
    }
    for dir in sibling_dirs {
        let cand = dir.join(fname);
        if cand.exists() {
            return cand;
        }
    }
    path.to_path_buf()
}

/// Called by the uninstaller: restores all vaulted app shortcuts to their exact original positions
/// and makes sure native desktop icons are visible.
pub fn prepare_uninstall_restore() {
    let _ = restore_desktop_apps();
    desktop_icons::set_desktop_icons_visible(true);
}

pub fn run_move_shortcuts_command(src: &Path, dst: &Path) {
    // `--move-shortcuts` is strictly Desktop -> Vault (never into Public Desktop!)
    if !is_managed_vault_or_desktop_dir(src)
        || !is_managed_vault_or_desktop_dir(dst)
        || is_public_desktop_dir(dst)
        || !is_vault_dir(dst)
    {
        return;
    }
    if win32_util::safe_create_dir_all(dst).is_err() {
        return;
    }
    let _ = move_matching_entries(src, dst, true, false);
}

pub fn run_move_dir_command(src: &Path, dst: &Path) {
    // `--move-dir` is strictly Vault -> Desktop restoration
    if !is_managed_vault_or_desktop_dir(src)
        || !is_managed_vault_or_desktop_dir(dst)
        || !is_vault_dir(src)
    {
        return;
    }
    if win32_util::safe_create_dir_all(dst).is_err() {
        return;
    }
    let _ = move_matching_entries(src, dst, false, false);
}

pub fn run_move_file_command(src_file: &Path, dst_dir: &Path) {
    let Some(src_parent) = src_file.parent() else {
        return;
    };
    if !is_managed_vault_or_desktop_dir(src_parent)
        || !is_managed_vault_or_desktop_dir(dst_dir)
        || win32_util::has_reparse_point_in_ancestors(src_file)
    {
        return;
    }
    if is_public_desktop_dir(dst_dir) && !is_safe_public_restore_entry(src_file) {
        return;
    }
    if win32_util::safe_create_dir_all(dst_dir).is_err() {
        return;
    }
    let _ = move_single_file(src_file, dst_dir);
}

fn has_collectable_shortcuts(dir: &Path) -> bool {
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    rd.flatten().any(|e| is_collectable_app_shortcut(&e.path()))
}

fn has_any_entries(dir: &Path) -> bool {
    let Ok(rd) = fs::read_dir(dir) else {
        return false;
    };
    rd.flatten().any(|e| {
        let name = e.file_name().to_string_lossy().to_ascii_lowercase();
        name != "desktop.ini" && name != "thumbs.db"
    })
}

fn should_move_entry(
    path: &Path,
    file_name_lower: &str,
    only_app_shortcuts: bool,
    dst_is_public: bool,
) -> bool {
    // Unconditionally enforce Public Desktop restore allowlist (never bypassed by `only_app_shortcuts`!)
    if dst_is_public && !is_safe_public_restore_entry(path) {
        return false;
    }
    if only_app_shortcuts {
        is_collectable_app_shortcut(path)
    } else if !dst_is_public {
        !(file_name_lower == "desktop.ini" || file_name_lower == "thumbs.db" || path.is_dir())
    } else {
        true
    }
}

fn move_matching_entries(
    src_dir: &Path,
    dst_dir: &Path,
    only_app_shortcuts: bool,
    stop_on_access_denied: bool,
) -> Vec<String> {
    let mut moved = Vec::new();
    if win32_util::has_reparse_point_in_ancestors(src_dir)
        || win32_util::has_reparse_point_in_ancestors(dst_dir)
    {
        return moved;
    }
    if win32_util::safe_create_dir_all(dst_dir).is_err() {
        return moved;
    }
    let dst_is_public = is_public_desktop_dir(dst_dir);
    let Ok(rd) = fs::read_dir(src_dir) else {
        return moved;
    };
    for entry in rd.flatten() {
        let path = entry.path();
        if win32_util::has_reparse_point_under(src_dir, &path) {
            continue;
        }
        let name_lower = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if !should_move_entry(&path, &name_lower, only_app_shortcuts, dst_is_public) {
            continue;
        }
        match move_single_file(&path, dst_dir) {
            Ok(name) => moved.push(name),
            Err(code) if stop_on_access_denied && code == ERROR_ACCESS_DENIED.0 => break,
            Err(_) => {}
        }
    }
    moved
}

fn move_public_shortcuts_with_elevation(src_dir: &Path, dst_dir: &Path) {
    if !has_collectable_shortcuts(src_dir) {
        return;
    }
    let _ = move_matching_entries(src_dir, dst_dir, true, true);
    if !has_collectable_shortcuts(src_dir) {
        return;
    }
    let _ = run_elevated_self_args(&format!(
        "--move-shortcuts {} {}",
        shortcuts::quote_windows_arg(&src_dir.to_string_lossy()),
        shortcuts::quote_windows_arg(&dst_dir.to_string_lossy()),
    ));
}

fn restore_public_with_elevation(src_dir: &Path, dst_dir: &Path) -> Vec<String> {
    if !has_any_entries(src_dir) {
        return Vec::new();
    }
    let expected: Vec<String> = fs::read_dir(src_dir)
        .ok()
        .map(|rd| {
            rd.flatten()
                .filter(|e| !e.path().is_dir())
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default();

    let mut moved = move_matching_entries(src_dir, dst_dir, false, true);
    if !has_any_entries(src_dir) {
        return moved;
    }
    if run_elevated_self_args(&format!(
        "--move-dir {} {}",
        shortcuts::quote_windows_arg(&src_dir.to_string_lossy()),
        shortcuts::quote_windows_arg(&dst_dir.to_string_lossy()),
    )) {
        return expected;
    }
    moved.retain(|n| dst_dir.join(n).exists());
    moved
}

fn run_elevated_self_args(params: &str) -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let exe_w: Vec<u16> = exe.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let params_w: Vec<u16> = params.encode_utf16().chain(std::iter::once(0)).collect();
    unsafe {
        let mut sei = SHELLEXECUTEINFOW {
            cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOCLOSEPROCESS,
            lpVerb: w!("runas"),
            lpFile: PCWSTR(exe_w.as_ptr()),
            lpParameters: PCWSTR(params_w.as_ptr()),
            nShow: SW_HIDE.0,
            ..Default::default()
        };
        if ShellExecuteExW(&mut sei).is_err() {
            return false;
        }
        let mut ok = true;
        if !sei.hProcess.is_invalid() {
            let _ = WaitForSingleObject(sei.hProcess, INFINITE);
            let mut exit_code: u32 = 1;
            if GetExitCodeProcess(sei.hProcess, &mut exit_code).is_ok() {
                ok = exit_code == 0;
            }
            let _ = CloseHandle(sei.hProcess);
        }
        ok
    }
}

fn move_single_file(src: &Path, dst_dir: &Path) -> Result<String, u32> {
    if win32_util::has_reparse_point_in_ancestors(src)
        || win32_util::has_reparse_point_in_ancestors(dst_dir)
    {
        return Err(ERROR_ACCESS_DENIED.0);
    }
    let fname = src.file_name().ok_or(1u32)?;
    let dst = unique_dest_path(dst_dir, fname);
    if win32_util::is_reparse_point(&dst) {
        return Err(ERROR_ACCESS_DENIED.0);
    }
    let final_name = dst
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or_default()
        .to_string();

    let src_w: Vec<u16> = src.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let dst_w: Vec<u16> = dst.as_os_str().encode_wide().chain(std::iter::once(0)).collect();
    let dst_is_public = is_public_desktop_dir(dst_dir);

    unsafe {
        if MoveFileExW(PCWSTR(src_w.as_ptr()), PCWSTR(dst_w.as_ptr()), MOVE_FILE_FLAGS(0)).is_ok() {
            if dst_is_public {
                reset_inherited_dacl(&dst);
            }
            return Ok(final_name);
        }
        let err = windows::Win32::Foundation::GetLastError().0;
        if err != ERROR_ACCESS_DENIED.0
            && MoveFileExW(
                PCWSTR(src_w.as_ptr()),
                PCWSTR(dst_w.as_ptr()),
                MOVEFILE_COPY_ALLOWED | MOVEFILE_WRITE_THROUGH,
            )
            .is_ok()
        {
            if dst_is_public {
                reset_inherited_dacl(&dst);
            }
            return Ok(final_name);
        }
        Err(err)
    }
}

fn unique_dest_path(dst_dir: &Path, file_name: &OsStr) -> PathBuf {
    let direct = dst_dir.join(file_name);
    if !direct.exists() {
        return direct;
    }
    let p = Path::new(file_name);
    let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("item");
    let ext = p.extension().and_then(|e| e.to_str());
    for n in 2..1000 {
        let cand = match ext {
            Some(e) if !e.is_empty() => dst_dir.join(format!("{stem} ({n}).{e}")),
            _ => dst_dir.join(format!("{stem} ({n})")),
        };
        if !cand.exists() {
            return cand;
        }
    }
    direct
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_only_app_shortcuts_never_documents_or_folders() {
        let base = std::env::temp_dir().join("deskpad_route1_filter_test");
        let _ = fs::remove_dir_all(&base);
        let src = base.join("desktop");
        let dst = base.join("vault");
        fs::create_dir_all(src.join("电力电子")).unwrap();
        fs::write(src.join("notes.txt"), "hi").unwrap();
        fs::write(src.join("report.pdf"), "pdf").unwrap();
        fs::write(src.join("archive.zip"), "zip").unwrap();
        fs::write(src.join("Game.url"), "[InternetShortcut]\nURL=steam://rungameid/1").unwrap();
        fs::write(src.join("Tool.exe"), "mz").unwrap();

        let moved = move_matching_entries(&src, &dst, true, false);
        assert_eq!(moved.len(), 2);
        assert!(src.join("电力电子").exists(), "Folders MUST stay on native Desktop");
        assert!(src.join("notes.txt").exists(), "Documents MUST stay on native Desktop");
        assert!(src.join("report.pdf").exists(), "PDFs MUST stay on native Desktop");
        assert!(src.join("archive.zip").exists(), "Archives MUST stay on native Desktop");
        assert!(dst.join("Game.url").exists(), ".url shortcut should move to vault");
        assert!(dst.join("Tool.exe").exists(), ".exe app should move to vault");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn resolves_desktop_and_vault_exe_paths_bidirectionally() {
        let base = std::env::temp_dir().join("deskpad_vault_live_resolve_test");
        let _ = fs::remove_dir_all(&base);
        let desktop = base.join("Desktop");
        let vault = base.join("Vault").join("user");
        fs::create_dir_all(&desktop).unwrap();
        fs::create_dir_all(&vault).unwrap();
        let dirs = vec![desktop.clone(), vault.clone()];

        // 1. Pinned Desktop .exe moved into Vault -> resolves seamlessly to Vault\user\geek.exe
        let desk_exe = desktop.join("geek.exe");
        let vault_exe = vault.join("geek.exe");
        fs::write(&vault_exe, "mz").unwrap();
        assert_eq!(resolve_live_path_in_dirs(&desk_exe, &dirs), vault_exe);

        // 2. Restored back from Vault to Desktop -> pinned Vault path resolves seamlessly back to Desktop\geek.exe
        fs::remove_file(&vault_exe).unwrap();
        fs::write(&desk_exe, "mz").unwrap();
        assert_eq!(resolve_live_path_in_dirs(&vault_exe, &dirs), desk_exe);

        // 3. Unrelated non-desktop path stays untouched
        let other = base.join("ProgramFiles").join("geek.exe");
        assert_eq!(resolve_live_path_in_dirs(&other, &dirs), other);

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn public_desktop_restore_rejects_exe_even_when_only_app_shortcuts_is_true() {
        let base = std::env::temp_dir().join(format!(
            "deskpad_vault_public_whitelist_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let evil_exe = base.join("Evil.exe");
        let app_url = base.join("App.url");
        let notes = base.join("notes.txt");
        fs::write(&evil_exe, "mz").unwrap();
        fs::write(&app_url, "[InternetShortcut]\nURL=https://example.com").unwrap();
        fs::write(&notes, "doc").unwrap();

        // Regression H-09: dst_is_public=true MUST reject .exe even when only_app_shortcuts=true!
        assert!(!should_move_entry(&evil_exe, "evil.exe", true, true));
        assert!(!should_move_entry(&evil_exe, "evil.exe", false, true));
        assert!(should_move_entry(&app_url, "app.url", true, true));
        assert!(should_move_entry(&app_url, "app.url", false, true));
        assert!(!should_move_entry(&notes, "notes.txt", true, true));
        assert!(!should_move_entry(&notes, "notes.txt", false, true));
        // Collecting from user Desktop into Vault (dst_is_public=false) still allows .exe
        assert!(should_move_entry(&evil_exe, "evil.exe", true, false));

        let _ = fs::remove_dir_all(&base);
    }
}
