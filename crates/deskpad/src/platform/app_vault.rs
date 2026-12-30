use std::collections::HashSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, RECT,
};
use windows::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM, MOVEFILE_COPY_ALLOWED, MOVEFILE_REPLACE_EXISTING,
    MOVEFILE_WRITE_THROUGH, MOVE_FILE_FLAGS, MoveFileExW,
};
use windows::Win32::System::Threading::{GetExitCodeProcess, INFINITE, WaitForSingleObject};
use windows::Win32::UI::Shell::{SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

use crate::platform::desktop_icons;
use crate::core::layout_store::{self, DesktopLayout};
use crate::core::persistence::{self, LoadOutcome};
use crate::platform::shortcuts;
use crate::core::win32_util;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultState {
    #[serde(default)]
    pub collected: bool,
    /// When `collected == true`, automatically tuck newly installed User Desktop app shortcuts
    /// into DeskPad's Launchpad vault so Desktop stays clean like macOS.
    #[serde(default = "default_true")]
    pub auto_collect_new: bool,
    /// True when a restore operation completed only partially (e.g. a locked file remained in Vault).
    /// Suppresses `auto_collect_new_user_shortcuts()` even across restarts so already-restored icons
    /// are NEVER re-collected back into the Vault while waiting for a retry.
    #[serde(default)]
    pub restore_pending: bool,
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
            restore_pending: false,
            load_failed_io: false,
        }
    }
}

struct VaultOpController {
    mutex: Mutex<()>,
    active: AtomicBool,
    suppress_until_ms: AtomicU64,
}

impl VaultOpController {
    const fn new() -> Self {
        Self {
            mutex: Mutex::new(()),
            active: AtomicBool::new(false),
            suppress_until_ms: AtomicU64::new(0),
        }
    }

    fn extend_suppression(&self, duration_ms: u64) {
        let target = monotonic_ms().saturating_add(duration_ms);
        let _ = self.suppress_until_ms.fetch_max(target, Ordering::SeqCst);
    }

    fn is_suppressed(&self) -> bool {
        self.active.load(Ordering::Acquire)
            || monotonic_ms() < self.suppress_until_ms.load(Ordering::Acquire)
    }

    fn enter(&self, suppress_after_ms: u64) -> VaultOpGuard<'_> {
        let lock = self
            .mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.active.store(true, Ordering::SeqCst);
        VaultOpGuard {
            _lock: lock,
            controller: self,
            suppress_after_ms,
        }
    }

    fn try_lock(&self) -> Option<MutexGuard<'_, ()>> {
        self.mutex.try_lock().ok()
    }
}

/// Process-wide serializer & suppression state preventing directory-watcher `auto_collect_new`
/// from racing with in-flight `restore_desktop_apps()` / `collect_desktop_apps()` operations.
static GLOBAL_VAULT_OP: VaultOpController = VaultOpController::new();
static MONO_EPOCH: OnceLock<Instant> = OnceLock::new();

fn monotonic_ms() -> u64 {
    MONO_EPOCH
        .get_or_init(Instant::now)
        .elapsed()
        .as_millis()
        .min(u64::MAX as u128) as u64
}

/// Returns `true` while an explicit collect/restore is executing or during the post-operation
/// directory-watcher cooldown window, preventing `WM_DESKPAD_REFRESH` from re-collecting icons
/// that were just restored to the Desktop.
pub fn is_auto_collect_suppressed() -> bool {
    GLOBAL_VAULT_OP.is_suppressed()
}

struct VaultOpGuard<'a> {
    _lock: MutexGuard<'a, ()>,
    controller: &'a VaultOpController,
    suppress_after_ms: u64,
}

impl<'a> VaultOpGuard<'a> {
    fn enter(suppress_after_ms: u64) -> VaultOpGuard<'static> {
        GLOBAL_VAULT_OP.enter(suppress_after_ms)
    }
}

impl Drop for VaultOpGuard<'_> {
    fn drop(&mut self) {
        if self.suppress_after_ms > 0 {
            self.controller.extend_suppression(self.suppress_after_ms);
        }
        self.controller.active.store(false, Ordering::SeqCst);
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

/// Pure layout-persistence logic when transitioning from Original Desktop -> Clean Desktop,
/// or when collecting newly added shortcuts while already in Clean Desktop.
/// Returns `Some(clean_layout_to_apply)` when DeskPad should reposition icons into this display's
/// saved Clean Desktop layout, or `None` when icons should stay in place (either because we were
/// already in Clean mode or because this display profile has no saved Clean layout yet).
fn apply_collect_layout_transition(
    prev_state: &VaultState,
    profile_key: &str,
    work_rects: &[RECT],
    live_before: Option<&DesktopLayout>,
    moved_keys: &[String],
    orig: &mut DesktopLayout,
    clean: &mut DesktopLayout,
) -> Option<DesktopLayout> {
    if !prev_state.collected {
        // Switching Original Desktop -> Clean Desktop:
        // Save full Original Desktop positions strictly under THIS display profile.
        if let Some(live) = live_before {
            orig.merge_profile_from(profile_key, live, work_rects);
        }
        let resolved_clean = clean.resolve_for_profile(profile_key, work_rects);
        if let Some(ref resolved) = resolved_clean {
            if !clean.has_profile(profile_key) {
                clean.replace_profile(profile_key, resolved.items.clone());
            }
        }
        resolved_clean
    } else if !prev_state.restore_pending {
        // Already in Clean Desktop ("收纳新增应用到启动台"):
        // 1. Record ONLY the newly collected shortcuts into Original Desktop (preserving Original's
        //    existing folder/system icon positions!).
        // 2. Refresh Clean Desktop's saved positions from `live_before` minus `moved_keys` so any
        //    folders rearranged in Clean mode are preserved instead of snapping back to stale coords!
        if let Some(live) = live_before {
            if !moved_keys.is_empty() {
                orig.merge_profile_only_keys(profile_key, live, moved_keys, work_rects);
            }
            let moved_set: HashSet<String> =
                moved_keys.iter().map(|s| s.to_lowercase()).collect();
            let remaining_clean = live
                .items
                .iter()
                .filter(|(k, _)| !moved_set.contains(k.as_str()))
                .map(|(k, v)| (k.clone(), *v))
                .collect();
            clean.replace_profile(profile_key, remaining_clean);
        }
        None
    } else {
        // Retrying collect after a partial restore: NEVER overwrite Clean Desktop snapshot with
        // half-restored icons; restore the clean snapshot for this display profile if available.
        clean.resolve_for_profile(profile_key, work_rects)
    }
}

/// Switches to Clean/Organized Desktop:
/// 1. Saves current Original Desktop full coordinates into Snapshot #1 (`original_layout.json`)
///    isolated by the active display topology (`profile_key`).
/// 2. Collects ONLY app shortcuts into Vault (leaving all real documents/folders untouched in place!).
/// 3. Restores Snapshot #2 (`clean_layout.json`) for THIS display profile so folders/documents/system
///    icons glide into their independent Clean Desktop arrangement!
pub fn collect_desktop_apps() -> VaultState {
    let _vault_guard = VaultOpGuard::enter(800);
    ensure_vault_dirs();
    desktop_icons::set_desktop_icons_visible(true);

    let prev_state = VaultState::load();
    let profile_key = layout_store::current_display_profile_key();
    let work_rects = layout_store::active_monitor_work_rects();

    // 1. Capture live coordinates BEFORE moving any files
    let live_before = layout_store::capture_desktop_layout();

    // 2. Move ONLY app shortcuts from User Desktop -> Vault\user\
    let mut moved_keys = Vec::new();
    if let Some(user_desktop) = desktop_icons::get_user_desktop_path() {
        moved_keys.extend(move_matching_entries(
            &user_desktop,
            &vault_user_dir(),
            true,
            false,
        ));
    }

    // 3. Move ONLY app shortcuts from Public Desktop -> Vault\public\ (elevated helper if needed)
    if let Some(public_desktop) = shortcuts::get_public_desktop_path() {
        moved_keys.extend(move_public_shortcuts_with_elevation(
            &public_desktop,
            &vault_public_dir(),
        ));
    }

    let orig_path = original_layout_path();
    let clean_path = clean_layout_path();
    let mut orig = load_original_layout();
    let mut clean = DesktopLayout::load(&clean_path);
    let clean_to_apply = apply_collect_layout_transition(
        &prev_state,
        &profile_key,
        &work_rects,
        live_before.as_ref(),
        &moved_keys,
        &mut orig,
        &mut clean,
    );
    orig.save(&orig_path);
    clean.save(&clean_path);

    let mut state = VaultState::load();
    state.collected = true;
    state.restore_pending = false;
    state.save();

    // 4. Switch desktop icons to Snapshot #2 (`clean_layout.json`) for THIS display profile,
    //    or initialize this display profile's Clean snapshot on first switch!
    if let Some(clean_for_display) = clean_to_apply {
        layout_store::restore_full_layout_after_collect(&clean_for_display, &moved_keys);
    } else if !prev_state.collected {
        layout_store::wait_for_collect_removal(&moved_keys);
        if let Some(initial_clean) = layout_store::capture_desktop_layout() {
            clean.replace_profile(&profile_key, initial_clean.items);
            clean.save(&clean_path);
        }
    } else {
        layout_store::refresh_desktop_view();
    }

    state
}

/// Silently collects any newly created app shortcuts on Desktop when `collected && auto_collect_new`.
/// Collects User Desktop into `Vault\user\` and, when DeskPad has permission (e.g. elevated via
/// `DeskPadAutoStart`), ALSO silently collects new `Public\Desktop` shortcuts into `Vault\public\`
/// with ZERO UAC prompts so upgrading installers never leave duplicate icons behind!
pub fn auto_collect_new_user_shortcuts() -> bool {
    // Never race with an active collect/restore operation or its trailing watcher notifications!
    if is_auto_collect_suppressed() {
        return false;
    }
    let Some(_lock) = GLOBAL_VAULT_OP.try_lock() else {
        return false;
    };
    if is_auto_collect_suppressed() {
        return false;
    }
    let state = VaultState::load();
    if !state.collected || !state.auto_collect_new || state.restore_pending {
        return false;
    }
    let user_desktop = desktop_icons::get_user_desktop_path();
    let public_desktop = shortcuts::get_public_desktop_path();

    let has_user = user_desktop
        .as_deref()
        .map(has_collectable_shortcuts)
        .unwrap_or(false);
    let has_public = public_desktop
        .as_deref()
        .map(has_collectable_shortcuts)
        .unwrap_or(false);
    if !has_user && !has_public {
        return false;
    }

    let profile_key = layout_store::current_display_profile_key();
    let work_rects = layout_store::active_monitor_work_rects();
    let live_before = layout_store::capture_desktop_layout();
    let mut moved = Vec::new();
    if has_user {
        if let Some(ref ud) = user_desktop {
            moved.extend(move_matching_entries(ud, &vault_user_dir(), true, false));
        }
    }
    if has_public {
        if let Some(ref pd) = public_desktop {
            // `stop_on_access_denied = true`: silently skips Public Desktop if running unelevated (never pops UAC!)
            moved.extend(move_matching_entries(pd, &vault_public_dir(), true, true));
        }
    }
    if !moved.is_empty() {
        if let Some(live) = live_before {
            let mut orig = load_original_layout();
            orig.merge_profile_only_keys(&profile_key, &live, &moved, &work_rects);
            orig.save(&original_layout_path());
        }
        layout_store::refresh_desktop_view();
        return true;
    }
    false
}

/// Switches back to Original Desktop:
/// 1. Saves current Clean Desktop arrangement (folders/documents/system icons) into Snapshot #2
///    (`clean_layout.json`) strictly under the active display profile (never wiping other screens!).
/// 2. Restores all collected app shortcuts from Vault back onto User + Public Desktop.
/// 3. Restores FULL Snapshot #1 (`original_layout.json`) for THIS display profile — repositioning
///    BOTH restored app shortcuts AND all real folders/documents/system icons back to their exact
///    Original Desktop coordinates without smashing layouts across different screen resolutions!
pub fn restore_desktop_apps() -> VaultState {
    // Hold process-wide vault lock & suppress directory-watcher auto-collect for 2.5s after completion
    // so restored shortcuts are NEVER sucked right back into the Vault mid-restore!
    let _vault_guard = VaultOpGuard::enter(2500);
    ensure_vault_dirs();
    desktop_icons::set_desktop_icons_visible(true);

    let prev_state = VaultState::load();
    let profile_key = layout_store::current_display_profile_key();
    let work_rects = layout_store::active_monitor_work_rects();

    // 1. Save Clean Desktop snapshot for THIS display profile BEFORE switching back to Original Desktop!
    if prev_state.collected && !prev_state.restore_pending {
        if let Some(live_clean) = layout_store::capture_desktop_layout() {
            let clean_path = clean_layout_path();
            let mut clean = DesktopLayout::load(&clean_path);
            clean.replace_profile(&profile_key, live_clean.items);
            clean.save(&clean_path);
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

    let remaining_user = has_any_entries_or_unreadable(&vault_user_dir());
    let remaining_pub = has_any_entries_or_unreadable(&vault_public_dir());
    let mut state = VaultState::load();
    if !remaining_user && !remaining_pub {
        state.collected = false;
        state.restore_pending = false;
    } else {
        state.collected = true;
        state.restore_pending = true;
        crate::core::logger::log_warn(
            "vault",
            &format!(
                "partial restore: remaining items still in vault (user={}, public={}); keeping collected=true & restore_pending=true for retry",
                remaining_user, remaining_pub
            ),
        );
    }
    state.save();

    // 3. Apply FULL Original Desktop snapshot for THIS display profile (restored shortcuts + folders + documents + system icons!)
    let orig_path = original_layout_path();
    let mut original_layout = load_original_layout();
    if let Some(orig_for_display) = original_layout.resolve_for_profile(&profile_key, &work_rects) {
        if !original_layout.has_profile(&profile_key) {
            original_layout.replace_profile(&profile_key, orig_for_display.items.clone());
            original_layout.save(&orig_path);
        }
        layout_store::restore_full_layout(&orig_for_display, &restored_keys);
    } else {
        // Brand-new display topology (e.g. first restore on 1920x1080 external monitor while legacy
        // original_layout was captured on 2560x1600 laptop): let Explorer arrange natively instead
        // of smashing incompatible coordinates; next collect will save this display's own profile!
        layout_store::refresh_desktop_view();
    }
    state
}

#[cfg(test)]
fn restore_vault_dirs_for_test(
    vault_user: &Path,
    vault_public: &Path,
    user_desktop: &Path,
    public_desktop: &Path,
    state_file: &Path,
) -> VaultState {
    let controller = VaultOpController::new();
    let _vault_guard = controller.enter(2500);
    let _ = move_matching_entries(vault_user, user_desktop, false, false);
    let _ = move_matching_entries(vault_public, public_desktop, false, false);
    let mut state: VaultState = match persistence::load_json_with_backup(state_file) {
        LoadOutcome::Loaded(s) => s,
        _ => VaultState::default(),
    };
    let still_has_items =
        has_any_entries_or_unreadable(vault_user) || has_any_entries_or_unreadable(vault_public);
    state.collected = still_has_items;
    state.restore_pending = still_has_items;
    let _ = persistence::atomic_write_json(state_file, &state, true);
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
    // If a previously pinned `Name (2).lnk` was canonically deduplicated back to `Name.lnk`,
    // resolve transparently to the clean canonical shortcut so Dock pins never break.
    if let Some(clean_name) = strip_copy_suffix(fname) {
        for dir in sibling_dirs {
            let cand = dir.join(&clean_name);
            if cand.exists() {
                return cand;
            }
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
    if is_public_desktop_dir(dst_dir)
        && (!is_vault_dir(src_parent) || !is_safe_public_restore_entry(src_file))
    {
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

/// Fail-closed check used before marking `collected = false`: returns `true` if `dir` still holds
/// any restorable item OR if reading `dir` failed (so pending restore entries are never lost).
fn has_any_entries_or_unreadable(dir: &Path) -> bool {
    if !dir.exists() {
        return false;
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return true;
    };
    for ent in rd {
        let Ok(e) = ent else {
            return true;
        };
        let name = e.file_name().to_string_lossy().to_ascii_lowercase();
        if name != "desktop.ini" && name != "thumbs.db" && !e.path().is_dir() {
            return true;
        }
    }
    false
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
            Err(code) => {
                crate::core::logger::log_warn(
                    "vault",
                    &format!(
                        "move_single_file failed (err={}) for {} -> {}",
                        code,
                        path.display(),
                        dst_dir.display()
                    ),
                );
            }
        }
    }
    moved
}

fn list_collectable_filenames(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .ok()
        .map(|rd| {
            rd.flatten()
                .filter(|e| is_collectable_app_shortcut(&e.path()))
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default()
}

fn list_restorable_filenames(dir: &Path) -> Vec<String> {
    fs::read_dir(dir)
        .ok()
        .map(|rd| {
            rd.flatten()
                .filter(|e| {
                    let name = e.file_name().to_string_lossy().to_ascii_lowercase();
                    name != "desktop.ini" && name != "thumbs.db" && !e.path().is_dir()
                })
                .filter_map(|e| e.file_name().into_string().ok())
                .collect()
        })
        .unwrap_or_default()
}

fn list_all_filenames_lower(dir: &Path) -> HashSet<String> {
    fs::read_dir(dir)
        .ok()
        .map(|rd| {
            rd.flatten()
                .filter_map(|e| e.file_name().into_string().ok())
                .map(|s| s.to_ascii_lowercase())
                .collect()
        })
        .unwrap_or_default()
}

/// Reconciles which source filenames actually left `src_dir` after an elevated collect helper
/// exited 0, preventing locked/unmoved shortcuts from being stripped out of `clean_layout` or
/// erroneously recorded into `orig`.
fn reconcile_removed_source_names(
    already_moved: Vec<String>,
    src_before_elevation: &[String],
    src_dir: &Path,
) -> Vec<String> {
    let mut result = already_moved;
    for name in src_before_elevation {
        if !src_dir.join(name).exists()
            && !result.iter().any(|existing| existing.eq_ignore_ascii_case(name))
        {
            result.push(name.clone());
        }
    }
    result
}

/// Reconciles which destination filenames actually landed in `dst_dir` after an elevated restore
/// helper exited 0 (accounting for locked items remaining in `src_dir` and conflict renames such
/// as `Foo (2).lnk`).
fn reconcile_restored_dest_names(
    mut already_moved: Vec<String>,
    src_before_elevation: &[String],
    dst_before_elevation: &HashSet<String>,
    src_dir: &Path,
    dst_dir: &Path,
) -> Vec<String> {
    already_moved.retain(|n| dst_dir.join(n).exists());
    if let Ok(rd) = fs::read_dir(dst_dir) {
        for e in rd.flatten() {
            if let Ok(name) = e.file_name().into_string() {
                let lower = name.to_ascii_lowercase();
                if !dst_before_elevation.contains(&lower)
                    && !already_moved
                        .iter()
                        .any(|existing| existing.eq_ignore_ascii_case(&name))
                {
                    already_moved.push(name);
                }
            }
        }
    }
    for name in src_before_elevation {
        if !src_dir.join(name).exists()
            && dst_dir.join(name).exists()
            && !already_moved
                .iter()
                .any(|existing| existing.eq_ignore_ascii_case(name))
        {
            already_moved.push(name.clone());
        }
    }
    already_moved
}

fn move_public_shortcuts_with_elevation(src_dir: &Path, dst_dir: &Path) -> Vec<String> {
    if !has_collectable_shortcuts(src_dir) {
        return Vec::new();
    }
    let mut moved = move_matching_entries(src_dir, dst_dir, true, true);
    if !has_collectable_shortcuts(src_dir) {
        return moved;
    }
    let remaining_before = list_collectable_filenames(src_dir);
    if run_elevated_self_args(&format!(
        "--move-shortcuts {} {}",
        shortcuts::quote_windows_arg(&src_dir.to_string_lossy()),
        shortcuts::quote_windows_arg(&dst_dir.to_string_lossy()),
    )) {
        moved.retain(|n| dst_dir.join(n).exists());
        return reconcile_removed_source_names(moved, &remaining_before, src_dir);
    }
    moved.retain(|n| dst_dir.join(n).exists());
    moved
}

fn restore_public_with_elevation(src_dir: &Path, dst_dir: &Path) -> Vec<String> {
    if !has_any_entries(src_dir) {
        return Vec::new();
    }
    let mut moved = move_matching_entries(src_dir, dst_dir, false, true);
    if !has_any_entries(src_dir) {
        return moved;
    }
    let remaining_before = list_restorable_filenames(src_dir);
    let dst_before = list_all_filenames_lower(dst_dir);
    if run_elevated_self_args(&format!(
        "--move-dir {} {}",
        shortcuts::quote_windows_arg(&src_dir.to_string_lossy()),
        shortcuts::quote_windows_arg(&dst_dir.to_string_lossy()),
    )) {
        return reconcile_restored_dest_names(
            moved,
            &remaining_before,
            &dst_before,
            src_dir,
            dst_dir,
        );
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

/// Strips Windows / DeskPad collision copy suffixes from a filename, e.g.:
/// - `Mizar (2).lnk` -> `Some("Mizar.lnk")`
/// - `Mizar - 副本.lnk` / `Mizar - 副本 (2).lnk` -> `Some("Mizar.lnk")`
/// - `Mizar - Copy.lnk` / `Mizar - Copy (2).lnk` -> `Some("Mizar.lnk")`
/// Returns `None` if the filename does not end with a recognized copy suffix.
pub fn strip_copy_suffix(file_name: &OsStr) -> Option<OsString> {
    let p = Path::new(file_name);
    let stem = p.file_stem()?.to_str()?;
    let ext = p.extension().and_then(|e| e.to_str());

    let mut cur = stem.trim_end();
    let mut stripped = false;
    loop {
        let before = cur;
        // Strip trailing ` (N)` where N >= 2 is all ASCII digits
        if let Some(open) = cur.rfind(" (") {
            if cur.ends_with(')') {
                let digits = &cur[open + 2..cur.len() - 1];
                if !digits.is_empty()
                    && digits.bytes().all(|b| b.is_ascii_digit())
                    && digits.parse::<u32>().map(|n| n >= 2).unwrap_or(false)
                {
                    let head = cur[..open].trim_end();
                    if !head.is_empty() {
                        cur = head;
                        stripped = true;
                        continue;
                    }
                }
            }
        }
        // Strip trailing ` - 副本` or ` - Copy` (case-insensitive)
        if let Some(head) = cur.strip_suffix(" - 副本") {
            let head = head.trim_end();
            if !head.is_empty() {
                cur = head;
                stripped = true;
                continue;
            }
        }
        if cur.len() > 7 && cur.as_bytes()[cur.len() - 7..].eq_ignore_ascii_case(b" - copy") {
            let head = cur[..cur.len() - 7].trim_end();
            if !head.is_empty() {
                cur = head;
                stripped = true;
                continue;
            }
        }
        if cur == before {
            break;
        }
    }

    if !stripped || cur.is_empty() {
        return None;
    }
    let clean = match ext {
        Some(e) if !e.is_empty() => format!("{cur}.{e}"),
        _ => cur.to_string(),
    };
    Some(OsString::from(clean))
}

/// Returns `true` if `path`'s filename carries a collision copy suffix such as ` (2)` or ` - 副本`.
pub fn has_copy_suffix(path: &Path) -> bool {
    path.file_name()
        .and_then(strip_copy_suffix)
        .is_some()
}

fn is_deduplicatable_shortcut(path: &Path) -> bool {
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
        "url" | "appref-ms" => true,
        _ => false,
    }
}

fn identities_are_same_app(
    id_a: &shortcuts::ShortcutIdentity,
    id_b: &shortcuts::ShortcutIdentity,
) -> bool {
    match (id_a, id_b) {
        (
            shortcuts::ShortcutIdentity::Lnk {
                target_lower: ta,
                target_exists: ea,
                args_lower: aa,
                custom_workdir_lower: wa,
                aumid_lower: ua,
            },
            shortcuts::ShortcutIdentity::Lnk {
                target_lower: tb,
                target_exists: eb,
                args_lower: ab,
                custom_workdir_lower: wb,
                aumid_lower: ub,
            },
        ) => {
            if wa != wb {
                return false;
            }
            // 1. Exact same target path + args + custom workdir (+ matching AUMID when both specify one)
            if !ta.is_empty() && ta == tb && aa == ab {
                if ua.is_empty() || ub.is_empty() || ua == ub {
                    return true;
                }
            }
            // 2. Store/UWP shortcut with matching non-empty AUMID and no distinct file targets
            if ta.is_empty() && tb.is_empty() && !ua.is_empty() && ua == ub && aa == ab {
                return true;
            }
            // 3. Versioned-folder upgrade (e.g. `app-1.0\Mizar.exe` -> `app-1.1\Mizar.exe`):
            //    one target is gone after upgrade while the other exists, same non-generic exe basename & args.
            if !ta.is_empty() && !tb.is_empty() && aa == ab && (ea != eb) {
                if let (Some(base_a), Some(base_b)) = (
                    crate::features::dock::config::non_generic_exe_basename(Path::new(ta)),
                    crate::features::dock::config::non_generic_exe_basename(Path::new(tb)),
                ) {
                    if base_a == base_b {
                        return true;
                    }
                }
            }
            false
        }
        (shortcuts::ShortcutIdentity::Url(ua), shortcuts::ShortcutIdentity::Url(ub)) => {
            !ua.is_empty() && ua == ub
        }
        (shortcuts::ShortcutIdentity::AppRef(ha), shortcuts::ShortcutIdentity::AppRef(hb)) => {
            !ha.is_empty() && ha == hb
        }
        _ => false,
    }
}

/// Returns `true` when two files represent the same application shortcut (e.g. a software updater
/// recreated `App.lnk` or renamed `App Old.lnk` -> `App.lnk` while another copy existed locally),
/// so we replace/deduplicate cleanly instead of leaving duplicate shortcuts on Desktop or in Vault!
fn shortcuts_are_same_app(a: &Path, b: &Path) -> bool {
    let ext_a = a
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let ext_b = b
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if ext_a != ext_b {
        return false;
    }

    // Fast path: identical small files (including identical .lnk / .url / .appref-ms)
    if let (Ok(ma), Ok(mb)) = (fs::metadata(a), fs::metadata(b)) {
        if ma.len() == mb.len() && ma.len() > 0 && ma.len() <= 256 * 1024 {
            if let (Ok(ba), Ok(bb)) = (fs::read(a), fs::read(b)) {
                if ba == bb {
                    return true;
                }
            }
        }
        if ext_a == "exe" {
            // For raw `.exe` binaries, ONLY treat as duplicate if exact size + SHA-256 match!
            if ma.len() != mb.len() || ma.len() > 64 * 1024 * 1024 {
                return false;
            }
            return match (fs::read(a), fs::read(b)) {
                (Ok(ba), Ok(bb)) => {
                    crate::features::updater::sha256_hex(&ba) == crate::features::updater::sha256_hex(&bb)
                }
                _ => false,
            };
        }
    }

    let (Some(id_a), Some(id_b)) = (
        shortcuts::read_shortcut_identity(a),
        shortcuts::read_shortcut_identity(b),
    ) else {
        return false;
    };

    identities_are_same_app(&id_a, &id_b)
}

fn identity_is_dangling(id: &shortcuts::ShortcutIdentity) -> bool {
    matches!(
        id,
        shortcuts::ShortcutIdentity::Lnk {
            target_lower,
            target_exists: false,
            ..
        } if !target_lower.is_empty()
    )
}

fn is_dangling_shortcut(path: &Path) -> bool {
    shortcuts::read_shortcut_identity(path)
        .as_ref()
        .map(identity_is_dangling)
        .unwrap_or(false)
}

fn file_mtime(path: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(path).ok().and_then(|m| m.modified().ok())
}

/// Removes any other same-app shortcut (including historical `Name (2).lnk` or renamed old shortcuts)
/// inside `dir` that points to the exact same application as `keeper`.
fn remove_same_app_duplicates_in_dir(keeper: &Path, dir: &Path) {
    if win32_util::has_reparse_point_in_ancestors(dir) {
        return;
    }
    let keeper_norm = norm_dir_key(keeper);
    let Some(keeper_id) = shortcuts::read_shortcut_identity(keeper) else {
        return;
    };
    let Ok(rd) = fs::read_dir(dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if norm_dir_key(&p) == keeper_norm {
            continue;
        }
        if !is_deduplicatable_shortcut(&p) {
            continue;
        }
        if let Some(other_id) = shortcuts::read_shortcut_identity(&p) {
            if identities_are_same_app(&keeper_id, &other_id) {
                let _ = fs::remove_file(&p);
            }
        }
    }
}

/// Removes obsolete same-app duplicates in `dst_dir` AND the sibling vault folder
/// (`Vault\public` <-> `Vault\user`) when an app upgraded, renamed its shortcut, or switched
/// between per-machine and per-user shortcut locations.
fn remove_vault_same_app_duplicates(moved_dst: &Path, dst_dir: &Path) {
    remove_same_app_duplicates_in_dir(moved_dst, dst_dir);
    let sibling_dir = if norm_dir_key(dst_dir) == norm_dir_key(&vault_user_dir()) {
        vault_public_dir()
    } else if norm_dir_key(dst_dir) == norm_dir_key(&vault_public_dir()) {
        vault_user_dir()
    } else {
        return;
    };
    remove_same_app_duplicates_in_dir(moved_dst, &sibling_dir);
}

/// Finds an existing same-app shortcut inside `dir` (matching either exact filename or a different
/// filename such as `App (2).lnk` / old renamed `App (旧名).lnk`).
fn find_same_app_shortcut_in_dir(src: &Path, dir: &Path) -> Option<PathBuf> {
    if win32_util::has_reparse_point_in_ancestors(dir) {
        return None;
    }
    let src_id = shortcuts::read_shortcut_identity(src)?;
    let Ok(rd) = fs::read_dir(dir) else {
        return None;
    };
    let mut best: Option<(bool, Option<std::time::SystemTime>, PathBuf)> = None;
    for entry in rd.flatten() {
        let p = entry.path();
        if !is_deduplicatable_shortcut(&p) {
            continue;
        }
        let Some(other_id) = shortcuts::read_shortcut_identity(&p) else {
            continue;
        };
        if !identities_are_same_app(&src_id, &other_id) {
            continue;
        }
        let live = !identity_is_dangling(&other_id);
        let mt = file_mtime(&p);
        let replace = match &best {
            None => true,
            Some((b_live, b_mt, _)) => (live, mt) > (*b_live, *b_mt),
        };
        if replace {
            best = Some((live, mt, p));
        }
    }
    best.map(|(_, _, p)| p)
}

fn sibling_desktop_dir(dst_dir: &Path) -> Option<PathBuf> {
    let target = norm_dir_key(dst_dir);
    let user = desktop_icons::get_user_desktop_path();
    let public = shortcuts::get_public_desktop_path();
    if user
        .as_ref()
        .map(|u| norm_dir_key(u) == target)
        .unwrap_or(false)
    {
        return public;
    }
    if public
        .as_ref()
        .map(|p| norm_dir_key(p) == target)
        .unwrap_or(false)
    {
        return user;
    }
    None
}

fn move_single_file(src: &Path, dst_dir: &Path) -> Result<String, u32> {
    move_single_file_with_mode(src, dst_dir, is_vault_dir(dst_dir))
}

fn move_single_file_with_mode(
    src: &Path,
    dst_dir: &Path,
    prefer_src_on_duplicate: bool,
) -> Result<String, u32> {
    if win32_util::has_reparse_point_in_ancestors(src)
        || win32_util::has_reparse_point_in_ancestors(dst_dir)
    {
        return Err(ERROR_ACCESS_DENIED.0);
    }
    let raw_fname = src.file_name().ok_or(1u32)?;
    // If `src` itself is a copy-suffixed shortcut (e.g. historical `Mizar (2).lnk`), prefer its
    // canonical base name `Mizar.lnk` when `dst_dir\Mizar.lnk` doesn't exist or is the same app!
    let preferred_fname: OsString = match strip_copy_suffix(raw_fname) {
        Some(clean) => {
            let clean_dst = dst_dir.join(&clean);
            if !clean_dst.exists()
                || (!win32_util::is_reparse_point(&clean_dst)
                    && shortcuts_are_same_app(src, &clean_dst))
            {
                clean
            } else {
                raw_fname.to_os_string()
            }
        }
        None => raw_fname.to_os_string(),
    };
    let direct = dst_dir.join(&preferred_fname);
    let mut replace_existing = false;
    let dst = if direct.exists() {
        if !win32_util::is_reparse_point(&direct) && shortcuts_are_same_app(src, &direct) {
            if prefer_src_on_duplicate {
                // Desktop -> Vault: the newly installed/upgraded shortcut replaces the older vaulted copy!
                replace_existing = true;
                direct
            } else {
                // Vault -> Desktop: if Desktop already holds an equal-or-newer live copy (e.g. app
                // upgraded while vaulted), keep Desktop's copy untouched and delete the stale Vault copy!
                let dst_dangling = is_dangling_shortcut(&direct);
                let src_newer = match (file_mtime(src), file_mtime(&direct)) {
                    (Some(ts), Some(td)) => ts > td,
                    _ => false,
                };
                if !dst_dangling && !src_newer {
                    let _ = fs::remove_file(src);
                    let kept_name = direct
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or_default()
                        .to_string();
                    return Ok(kept_name);
                }
                replace_existing = true;
                direct
            }
        } else {
            // Genuinely distinct files/apps sharing a name -> preserve both safely via `Name (2).ext`
            unique_dest_path(dst_dir, &preferred_fname)
        }
    } else {
        // Check for a different-named same-app shortcut on Desktop (e.g. `Mizar (开阳星).lnk` vs
        // `Mizar.lnk`, or cross-scope `User\Desktop` vs `Public\Desktop`) when restoring Vault -> Desktop!
        if !prefer_src_on_duplicate {
            let existing_on_desktop = find_same_app_shortcut_in_dir(src, dst_dir).or_else(|| {
                sibling_desktop_dir(dst_dir)
                    .and_then(|sib| find_same_app_shortcut_in_dir(src, &sib))
            });
            if let Some(existing) = existing_on_desktop {
                let existing_dangling = is_dangling_shortcut(&existing);
                let src_newer = match (file_mtime(src), file_mtime(&existing)) {
                    (Some(ts), Some(td)) => ts > td,
                    _ => false,
                };
                if !existing_dangling && !src_newer && !has_copy_suffix(&existing) {
                    let _ = fs::remove_file(src);
                    let kept_name = existing
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or_default()
                        .to_string();
                    return Ok(kept_name);
                }
            }
        }
        direct
    };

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
    let primary_flags = if replace_existing {
        MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH
    } else {
        MOVE_FILE_FLAGS(0)
    };
    let fallback_flags = if replace_existing {
        MOVEFILE_REPLACE_EXISTING | MOVEFILE_COPY_ALLOWED | MOVEFILE_WRITE_THROUGH
    } else {
        MOVEFILE_COPY_ALLOWED | MOVEFILE_WRITE_THROUGH
    };

    // Bounded backoff retries for transient Explorer/AV/monitor-refresh sharing locks (err 32/33),
    // while failing immediately on ERROR_ACCESS_DENIED (5) so Public Desktop UAC fallback stays instant.
    const TRANSIENT_RETRY_MS: [u64; 4] = [25, 60, 120, 220];

    let finish_moved = || {
        if dst_is_public {
            reset_inherited_dacl(&dst);
        }
        if prefer_src_on_duplicate {
            remove_vault_same_app_duplicates(&dst, dst_dir);
        } else {
            remove_same_app_duplicates_in_dir(&dst, dst_dir);
        }
        Ok(final_name.clone())
    };

    unsafe {
        let mut last_err = 0u32;
        for attempt in 0..=TRANSIENT_RETRY_MS.len() {
            if attempt > 0 {
                std::thread::sleep(Duration::from_millis(TRANSIENT_RETRY_MS[attempt - 1]));
                if !src.exists() && dst.exists() && !win32_util::is_reparse_point(&dst) {
                    return finish_moved();
                }
            }
            if MoveFileExW(PCWSTR(src_w.as_ptr()), PCWSTR(dst_w.as_ptr()), primary_flags).is_ok() {
                return finish_moved();
            }
            let err = windows::Win32::Foundation::GetLastError().0;
            last_err = err;
            if err == ERROR_ACCESS_DENIED.0 {
                return Err(err);
            }
            if err == ERROR_SHARING_VIOLATION.0 || err == ERROR_LOCK_VIOLATION.0 {
                continue;
            }
            if MoveFileExW(PCWSTR(src_w.as_ptr()), PCWSTR(dst_w.as_ptr()), fallback_flags).is_ok() {
                return finish_moved();
            }
            let fb_err = windows::Win32::Foundation::GetLastError().0;
            last_err = fb_err;
            if fb_err != ERROR_SHARING_VIOLATION.0 && fb_err != ERROR_LOCK_VIOLATION.0 {
                return Err(fb_err);
            }
        }
        Err(last_err)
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

    #[test]
    fn deduplicates_upgraded_same_app_shortcuts_without_creating_copy_2_while_preserving_distinct_apps() {
        use windows::core::Interface;
        use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile};
        use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

        let _com = win32_util::ComGuard::init_sta();
        let make_lnk = |lnk_path: &Path, target: &Path, args: &str, desc: &str| {
            unsafe {
                let link: IShellLinkW =
                    CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).unwrap();
                let t_w = win32_util::path_to_wide(target);
                link.SetPath(PCWSTR(t_w.as_ptr())).unwrap();
                if !args.is_empty() {
                    let a_w: Vec<u16> = args.encode_utf16().chain(std::iter::once(0)).collect();
                    link.SetArguments(PCWSTR(a_w.as_ptr())).unwrap();
                }
                let d_w: Vec<u16> = desc.encode_utf16().chain(std::iter::once(0)).collect();
                link.SetDescription(PCWSTR(d_w.as_ptr())).unwrap();
                let persist: IPersistFile = link.cast().unwrap();
                let p_w = win32_util::path_to_wide(lnk_path);
                persist.Save(PCWSTR(p_w.as_ptr()), true).unwrap();
            }
        };

        let base = std::env::temp_dir().join(format!(
            "deskpad_vault_upgrade_dedup_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let desktop = base.join("desktop");
        let vault = base.join("vault");
        let apps = base.join("apps");
        fs::create_dir_all(&desktop).unwrap();
        fs::create_dir_all(&vault).unwrap();
        fs::create_dir_all(&apps).unwrap();

        let mizar_exe = apps.join("mizar-gui.exe");
        let other_exe = apps.join("other-tool.exe");
        fs::write(&mizar_exe, "mz").unwrap();
        fs::write(&other_exe, "mz").unwrap();

        // 1. Collect (Desktop -> Vault): upgraded `Mizar.lnk` pointing to the same exe replaces
        //    older `Vault\Mizar.lnk` in-place -> ZERO `Mizar (2).lnk`!
        let old_vault_lnk = vault.join("Mizar.lnk");
        let new_desk_lnk = desktop.join("Mizar.lnk");
        make_lnk(&old_vault_lnk, &mizar_exe, "", "Old Mizar");
        make_lnk(&new_desk_lnk, &mizar_exe, "", "Upgraded Mizar v2");
        let moved_name = move_single_file_with_mode(&new_desk_lnk, &vault, true).unwrap();
        assert_eq!(moved_name, "Mizar.lnk");
        assert!(!new_desk_lnk.exists());
        assert!(vault.join("Mizar.lnk").exists());
        assert!(
            !vault.join("Mizar (2).lnk").exists(),
            "upgraded same-target shortcut MUST NOT spawn Mizar (2).lnk"
        );

        // 2. Restore (Vault -> Desktop): Desktop already has a newer upgraded `Mizar.lnk` ->
        //    keep Desktop's copy and delete Vault's older duplicate, ZERO `Mizar (2).lnk`!
        std::thread::sleep(std::time::Duration::from_millis(30));
        make_lnk(&new_desk_lnk, &mizar_exe, "", "Newest Desktop Mizar v3");
        let restored_name = move_single_file_with_mode(&old_vault_lnk, &desktop, false).unwrap();
        assert_eq!(restored_name, "Mizar.lnk");
        assert!(!old_vault_lnk.exists(), "stale vaulted duplicate must be cleaned up");
        assert!(desktop.join("Mizar.lnk").exists());
        assert!(!desktop.join("Mizar (2).lnk").exists());

        // 3. Genuinely DIFFERENT targets with same filename MUST NOT clobber each other!
        let desk_other = desktop.join("Tool.lnk");
        let vault_other = vault.join("Tool.lnk");
        make_lnk(&vault_other, &mizar_exe, "", "App A");
        make_lnk(&desk_other, &other_exe, "", "App B");
        let distinct_name = move_single_file_with_mode(&desk_other, &vault, true).unwrap();
        assert_eq!(distinct_name, "Tool (2).lnk");
        assert!(vault.join("Tool.lnk").exists());
        assert!(vault.join("Tool (2).lnk").exists());

        // 4. Same-URL `.url` replaces cleanly; distinct `.url` preserves both!
        let url_v = vault.join("Site.url");
        let url_d = desktop.join("Site.url");
        fs::write(&url_v, "[InternetShortcut]\r\nURL=https://example.com/\r\n").unwrap();
        fs::write(&url_d, "[InternetShortcut]\r\nURL=https://example.com/\r\nIconIndex=0\r\n").unwrap();
        assert_eq!(
            move_single_file_with_mode(&url_d, &vault, true).unwrap(),
            "Site.url"
        );
        assert!(!vault.join("Site (2).url").exists());

        // 5. Renamed upgrade on collect (Vault holds old `Mizar (开阳星).lnk`, Desktop gets new
        //    `Mizar.lnk`) replaces cleanly without leaving two copies, while distinct args
        //    (`夸克` vs `夸克网盘`) stay untouched; and COM inspection NEVER holds any file lock!
        let user_desk = base.join("user_desk");
        let v_user = base.join("v_user");
        fs::create_dir_all(&user_desk).unwrap();
        fs::create_dir_all(&v_user).unwrap();

        let quark_exe = apps.join("quark.exe");
        fs::write(&quark_exe, "mz").unwrap();

        make_lnk(&v_user.join("Mizar (开阳星).lnk"), &mizar_exe, "", "Old Name");
        let new_mizar = user_desk.join("Mizar.lnk");
        make_lnk(&new_mizar, &mizar_exe, "", "New Name");

        // Verify DeskPad's COM shortcut readers (`STGM_READ | STGM_SHARE_DENY_NONE`) leave ZERO lock:
        assert!(shortcuts::read_shortcut_identity(&new_mizar).is_some());
        assert!(crate::features::dock::config::resolve_lnk_target(&new_mizar).is_some());
        {
            use std::os::windows::fs::OpenOptionsExt;
            let exclusive = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .share_mode(0)
                .open(&new_mizar);
            assert!(
                exclusive.is_ok(),
                "DeskPad MUST NOT hold any open file handle on Desktop .lnk after inspection"
            );
        }

        // Collect into Vault: `Mizar.lnk` moves in and replaces old renamed `Mizar (开阳星).lnk`
        assert_eq!(
            move_single_file_with_mode(&new_mizar, &v_user, true).unwrap(),
            "Mizar.lnk"
        );
        assert!(v_user.join("Mizar.lnk").exists());
        assert!(!v_user.join("Mizar (开阳星).lnk").exists());
        assert!(!v_user.join("Mizar (2).lnk").exists());

        // Distinct args (`夸克` vs `夸克网盘`) MUST remain separate when both are collected
        let q1 = user_desk.join("夸克.lnk");
        let q2 = user_desk.join("夸克网盘.lnk");
        make_lnk(&q1, &quark_exe, "--brand-quark", "Quark Browser");
        make_lnk(&q2, &quark_exe, "--to-clouddrive", "Quark Drive");
        assert_eq!(move_single_file_with_mode(&q1, &v_user, true).unwrap(), "夸克.lnk");
        assert_eq!(move_single_file_with_mode(&q2, &v_user, true).unwrap(), "夸克网盘.lnk");
        assert!(v_user.join("夸克.lnk").exists());
        assert!(v_user.join("夸克网盘.lnk").exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn issue1_2_partial_restore_keeps_collected_true_until_all_files_restored() {
        use std::os::windows::fs::OpenOptionsExt;

        let base = std::env::temp_dir().join(format!(
            "deskpad_vault_issue1_2_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let v_user = base.join("vault_user");
        let v_pub = base.join("vault_pub");
        let d_user = base.join("desk_user");
        let d_pub = base.join("desk_pub");
        let state_file = base.join("vault_state.json");
        fs::create_dir_all(&v_user).unwrap();
        fs::create_dir_all(&v_pub).unwrap();
        fs::create_dir_all(&d_user).unwrap();
        fs::create_dir_all(&d_pub).unwrap();

        let initial = VaultState {
            collected: true,
            auto_collect_new: false,
            restore_pending: false,
            load_failed_io: false,
        };
        persistence::atomic_write_json(&state_file, &initial, true).unwrap();

        let url_a = v_user.join("site_a.url");
        let url_b = v_user.join("site_b.url");
        fs::write(&url_a, "[InternetShortcut]\r\nURL=https://a.example/\r\n").unwrap();
        fs::write(&url_b, "[InternetShortcut]\r\nURL=https://b.example/\r\n").unwrap();

        // Hold `site_b.url` exclusively locked (FileShare::None) during restore
        let lock = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&url_b)
            .unwrap();

        let after_partial = restore_vault_dirs_for_test(&v_user, &v_pub, &d_user, &d_pub, &state_file);
        assert!(d_user.join("site_a.url").exists(), "unlocked file should be restored");
        assert!(url_b.exists(), "locked file stays in vault");
        assert!(
            after_partial.collected && after_partial.restore_pending,
            "collected & restore_pending MUST stay true when files remain in vault after partial restore!"
        );

        drop(lock);
        let after_retry = restore_vault_dirs_for_test(&v_user, &v_pub, &d_user, &d_pub, &state_file);
        assert!(d_user.join("site_b.url").exists(), "remaining file restored on retry");
        assert!(!url_b.exists());
        assert!(!after_retry.collected && !after_retry.restore_pending, "collected & restore_pending clear once vault is empty");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn auto_collect_is_suppressed_during_active_restore_and_transient_sharing_lock_recovers() {
        use std::os::windows::fs::OpenOptionsExt;

        let base = std::env::temp_dir().join(format!(
            "deskpad_vault_race_retry_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let src_dir = base.join("vault");
        let dst_dir = base.join("desktop");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();

        // 1. Holding VaultOpGuard MUST suppress `is_suppressed()` AND keep suppressing during cooldown
        //    (uses an isolated VaultOpController so parallel tests never interfere via global state)
        let controller = VaultOpController::new();
        assert!(!controller.is_suppressed());
        {
            let _guard = controller.enter(300);
            assert!(
                controller.is_suppressed(),
                "auto_collect MUST be suppressed while VaultOpGuard is active"
            );
            assert!(
                controller.try_lock().is_none(),
                "auto_collect non-blocking try_lock MUST yield while restore/collect holds vault mutex"
            );
        }
        assert!(
            controller.is_suppressed(),
            "post-restore cooldown MUST keep suppressing delayed WM_DESKPAD_REFRESH watcher bursts"
        );

        // 2. Transient ERROR_SHARING_VIOLATION (32) held for 65ms MUST succeed cleanly via backoff retry!
        let locked_file = src_dir.join("ExternalApp.url");
        fs::write(&locked_file, "[InternetShortcut]\r\nURL=https://deskpad.example/\r\n").unwrap();
        let holder = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(&locked_file)
            .unwrap();
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(65));
            drop(holder);
        });

        let moved = move_single_file_with_mode(&locked_file, &dst_dir, false);
        releaser.join().unwrap();
        assert_eq!(
            moved,
            Ok("ExternalApp.url".to_string()),
            "transient sharing violation (err=32) must recover automatically on retry"
        );
        assert!(dst_dir.join("ExternalApp.url").exists());
        assert!(!locked_file.exists());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn dual_desktop_and_multi_display_layouts_stay_strictly_isolated() {
        use crate::core::layout_store::IconPos;

        let laptop_work = [RECT { left: 0, top: 45, right: 2560, bottom: 1555 }];
        let ext_work = [RECT { left: 0, top: 30, right: 1920, bottom: 1050 }];
        let laptop_key = "0,0,2560x1600@144";
        let ext_key = "0,0,1920x1080@96";

        let mut orig = DesktopLayout::default();
        let mut clean = DesktopLayout::default();

        // 1. On Laptop (2560x1600): user arranges Original Desktop, then switches Original -> Clean
        let mut laptop_orig_live = DesktopLayout::default();
        laptop_orig_live.items.insert("微机原理".into(), IconPos { x: 1528, y: 803 });
        laptop_orig_live.items.insert("git bash.lnk".into(), IconPos { x: 33, y: 1433 });
        let prev_orig = VaultState {
            collected: false,
            auto_collect_new: true,
            restore_pending: false,
            load_failed_io: false,
        };
        let to_apply = apply_collect_layout_transition(
            &prev_orig,
            laptop_key,
            &laptop_work,
            Some(&laptop_orig_live),
            &["git bash.lnk".into()],
            &mut orig,
            &mut clean,
        );
        assert!(to_apply.is_none(), "no prior clean snapshot exists yet for laptop");
        // Simulate initial Clean Desktop arrangement on Laptop (folder moved to top-right!)
        let mut laptop_clean_items = std::collections::HashMap::new();
        laptop_clean_items.insert("微机原理".into(), IconPos { x: 2400, y: 100 });
        clean.replace_profile(laptop_key, laptop_clean_items);

        // 2. While in Clean mode on Laptop, user rearranges `微机原理` to (2200, 200) and installs `NewApp.lnk`,
        //    then clicks "收纳新增应用到启动台" (`collected == true && !restore_pending`):
        let mut laptop_clean_with_new = DesktopLayout::default();
        laptop_clean_with_new.items.insert("微机原理".into(), IconPos { x: 2200, y: 200 });
        laptop_clean_with_new.items.insert("newapp.lnk".into(), IconPos { x: 33, y: 47 });
        let prev_clean = VaultState {
            collected: true,
            auto_collect_new: true,
            restore_pending: false,
            load_failed_io: false,
        };
        let snap_back = apply_collect_layout_transition(
            &prev_clean,
            laptop_key,
            &laptop_work,
            Some(&laptop_clean_with_new),
            &["NewApp.lnk".into()],
            &mut orig,
            &mut clean,
        );
        assert!(
            snap_back.is_none(),
            "collecting new shortcuts while in Clean mode must NOT snap folders back to stale clean layout"
        );
        // Original Desktop gets ONLY `newapp.lnk`, while its `微机原理` stays isolated at (1528, 803)!
        let laptop_orig_after = orig.resolve_for_profile(laptop_key, &laptop_work).unwrap();
        assert_eq!(laptop_orig_after.items.get("微机原理"), Some(&IconPos { x: 1528, y: 803 }));
        assert_eq!(laptop_orig_after.items.get("newapp.lnk"), Some(&IconPos { x: 33, y: 47 }));
        // Clean Desktop keeps updated `微机原理` at (2200, 200) and does NOT contain `newapp.lnk`!
        let laptop_clean_after = clean.resolve_for_profile(laptop_key, &laptop_work).unwrap();
        assert_eq!(laptop_clean_after.items.get("微机原理"), Some(&IconPos { x: 2200, y: 200 }));
        assert!(!laptop_clean_after.items.contains_key("newapp.lnk"));

        // 3. Now user switches to External 1080p Monitor (`1920x1080@96`):
        //    External monitor MUST NOT inherit Laptop's 2560x1600 Original or Clean layouts!
        assert!(orig.resolve_for_profile(ext_key, &ext_work).is_none());
        assert!(clean.resolve_for_profile(ext_key, &ext_work).is_none());

        //    Saving External monitor's Original and Clean layouts keeps Laptop's layouts 100% untouched!
        let mut ext_orig_live = DesktopLayout::default();
        ext_orig_live.items.insert("微机原理".into(), IconPos { x: 400, y: 300 });
        ext_orig_live.items.insert("git bash.lnk".into(), IconPos { x: 22, y: 882 });
        let _ = apply_collect_layout_transition(
            &prev_orig,
            ext_key,
            &ext_work,
            Some(&ext_orig_live),
            &["git bash.lnk".into()],
            &mut orig,
            &mut clean,
        );
        let mut ext_clean_items = std::collections::HashMap::new();
        ext_clean_items.insert("微机原理".into(), IconPos { x: 1542, y: 797 });
        clean.replace_profile(ext_key, ext_clean_items);

        // Verify ALL FOUR quadrants (Laptop Original, Laptop Clean, External Original, External Clean) are 100% independent!
        assert_eq!(
            orig.resolve_for_profile(laptop_key, &laptop_work).unwrap().items.get("微机原理"),
            Some(&IconPos { x: 1528, y: 803 })
        );
        assert_eq!(
            clean.resolve_for_profile(laptop_key, &laptop_work).unwrap().items.get("微机原理"),
            Some(&IconPos { x: 2200, y: 200 })
        );
        assert_eq!(
            orig.resolve_for_profile(ext_key, &ext_work).unwrap().items.get("微机原理"),
            Some(&IconPos { x: 400, y: 300 })
        );
        assert_eq!(
            clean.resolve_for_profile(ext_key, &ext_work).unwrap().items.get("微机原理"),
            Some(&IconPos { x: 1542, y: 797 })
        );

        // 4. Retrying collect while `restore_pending == true` MUST NOT overwrite Clean Desktop with half-restored icons!
        let prev_partial = VaultState {
            collected: true,
            auto_collect_new: true,
            restore_pending: true,
            load_failed_io: false,
        };
        let mut half_restored_live = DesktopLayout::default();
        half_restored_live.items.insert("微机原理".into(), IconPos { x: 228, y: 460 });
        let restored_clean = apply_collect_layout_transition(
            &prev_partial,
            ext_key,
            &ext_work,
            Some(&half_restored_live),
            &[],
            &mut orig,
            &mut clean,
        );
        assert_eq!(
            restored_clean.unwrap().items.get("微机原理"),
            Some(&IconPos { x: 1542, y: 797 }),
            "partial-restore collect must restore saved Clean Desktop instead of overwriting it"
        );
        assert_eq!(
            clean.resolve_for_profile(ext_key, &ext_work).unwrap().items.get("微机原理"),
            Some(&IconPos { x: 1542, y: 797 })
        );
    }

    #[test]
    fn reconcile_after_elevation_excludes_locked_files_and_tracks_renames() {
        let base = std::env::temp_dir().join(format!(
            "deskpad_vault_reconcile_elevated_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        let src_dir = base.join("public_desktop");
        let dst_dir = base.join("vault_public");
        fs::create_dir_all(&src_dir).unwrap();
        fs::create_dir_all(&dst_dir).unwrap();

        // Collect reconciliation: `Locked.lnk` stayed in src_dir; `Moved.lnk` & `Foo.lnk` left
        // (with `Foo.lnk` conflict-renamed to `Foo (2).lnk` in dst_dir).
        fs::write(src_dir.join("Locked.lnk"), "locked").unwrap();
        fs::write(dst_dir.join("Moved.lnk"), "moved").unwrap();
        fs::write(dst_dir.join("Foo (2).lnk"), "renamed").unwrap();
        let src_before = vec![
            "Locked.lnk".to_string(),
            "Moved.lnk".to_string(),
            "Foo.lnk".to_string(),
        ];
        let collected = reconcile_removed_source_names(Vec::new(), &src_before, &src_dir);
        assert_eq!(collected, vec!["Moved.lnk".to_string(), "Foo.lnk".to_string()]);

        // Restore reconciliation: `dst_before` already had `Existing.lnk` and `Foo.lnk`;
        // elevated restore moved `Existing.lnk` (in-place) and `Foo.lnk` -> `Foo (2).lnk`, while
        // `StillLocked.lnk` remained in `vault_src`.
        let vault_src = base.join("vault_src");
        let desk_dst = base.join("desk_dst");
        fs::create_dir_all(&vault_src).unwrap();
        fs::create_dir_all(&desk_dst).unwrap();
        fs::write(vault_src.join("StillLocked.lnk"), "locked").unwrap();
        fs::write(desk_dst.join("Existing.lnk"), "replaced").unwrap();
        fs::write(desk_dst.join("Foo.lnk"), "other").unwrap();
        fs::write(desk_dst.join("Foo (2).lnk"), "restored").unwrap();
        let restore_src_before = vec![
            "StillLocked.lnk".to_string(),
            "Existing.lnk".to_string(),
            "Foo.lnk".to_string(),
        ];
        let mut dst_before = HashSet::new();
        dst_before.insert("existing.lnk".to_string());
        dst_before.insert("foo.lnk".to_string());
        let restored = reconcile_restored_dest_names(
            Vec::new(),
            &restore_src_before,
            &dst_before,
            &vault_src,
            &desk_dst,
        );
        assert!(restored.iter().any(|n| n == "Foo (2).lnk"));
        assert!(restored.iter().any(|n| n == "Existing.lnk"));
        assert!(!restored.iter().any(|n| n == "StillLocked.lnk"));

        let _ = fs::remove_dir_all(&base);
    }
}
