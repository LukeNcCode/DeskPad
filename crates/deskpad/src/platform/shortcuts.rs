use std::collections::HashSet;
use std::ffi::OsStr;
use std::fs;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use windows::core::{w, BSTR, Interface, PCWSTR, VARIANT};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, MAX_PATH};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_LIST_DIRECTORY, FILE_NOTIFY_CHANGE_CREATION,
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, ReadDirectoryChangesW,
};
use windows::Win32::System::Com::{
    CLSCTX_ALL, CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, CoCreateInstance, CoTaskMemFree,
    IDispatch, IPersistFile, IServiceProvider, STGM_READ, STGM_SHARE_DENY_NONE,
};
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    CSIDL_DESKTOP, FOLDERID_CommonPrograms, FOLDERID_Desktop, FOLDERID_Programs,
    FOLDERID_PublicDesktop, IShellBrowser, IShellDispatch2, IShellFolderViewDual, IShellItem,
    IShellLinkW, IShellView, IShellWindows, KF_FLAG_DEFAULT, SHCreateItemFromParsingName,
    SHGetKnownFolderPath, SID_STopLevelBrowser, SIGDN_NORMALDISPLAY, SVGIO_BACKGROUND,
    SWC_DESKTOP, SWFO_NEEDDISPATCH, ShellExecuteW, ShellLink, ShellWindows,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, SW_SHOWNORMAL,
};

use crate::platform::app_catalog::{self, AffinityRank, ClassifySignals};
use crate::platform::app_vault;
use crate::core::ipc;
use crate::features::launchpad::search::SearchIndex;

#[derive(Debug, Clone)]
pub enum IconSource {
    /// Explicit icon file and icon index (from .lnk IconLocation or .url IconFile)
    FileIndex(PathBuf, i32),
    /// Resolved executable target of a .lnk (avoids shortcut arrow overlay!)
    TargetPath(PathBuf),
    /// Direct file path (.exe / .url / fallback .lnk)
    ShortcutFile(PathBuf),
    /// Windows `shell:AppsFolder` item identified by AUMID / parsing name
    AppsFolder(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchTarget {
    /// Standard desktop/vault shortcut or executable file.
    File(PathBuf),
    /// Windows `shell:AppsFolder` app (UWP/MSIX Store app or Start Menu Win32 app).
    AppsFolder {
        aumid: String,
        target_path: Option<PathBuf>,
    },
}

#[derive(Debug, Clone)]
pub struct AppShortcut {
    /// Normalized lowercase ID (filename for desktop items, `"appx:<aumid>"` for AppsFolder items).
    pub id: String,
    pub name: String,
    pub target: LaunchTarget,
    pub icon_source: IconSource,
    pub affinity: AffinityRank,
    /// `true` = shown on Launchpad main grid; `false` = indexed system/store app shown when searching.
    pub in_main_grid: bool,
    pub search: SearchIndex,
}

impl AppShortcut {
    pub fn file_path(&self) -> Option<&Path> {
        match &self.target {
            LaunchTarget::File(p) => Some(p.as_path()),
            LaunchTarget::AppsFolder { target_path, .. } => target_path.as_deref(),
        }
    }

    pub fn is_apps_folder(&self) -> bool {
        matches!(self.target, LaunchTarget::AppsFolder { .. })
    }

    pub fn can_run_as_admin(&self) -> bool {
        match &self.target {
            LaunchTarget::File(_) => true,
            LaunchTarget::AppsFolder { target_path, .. } => {
                target_path.as_ref().map(|p| p.exists()).unwrap_or(false)
            }
        }
    }
}

fn to_wide(s: &OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn get_known_folder(folder_id: &windows::core::GUID) -> Option<PathBuf> {
    unsafe {
        let pwstr = SHGetKnownFolderPath(folder_id, KF_FLAG_DEFAULT, None).ok()?;
        let res = pwstr.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(pwstr.0 as *const _));
        res
    }
}

pub fn get_public_desktop_path() -> Option<PathBuf> {
    get_known_folder(&FOLDERID_PublicDesktop)
}

pub fn desktop_directories() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    if let Some(user) = get_known_folder(&FOLDERID_Desktop) {
        dirs.push(user);
    }
    if let Some(pub_dir) = get_public_desktop_path() {
        if !dirs
            .iter()
            .any(|d| d.to_string_lossy().eq_ignore_ascii_case(&pub_dir.to_string_lossy()))
        {
            dirs.push(pub_dir);
        }
    }
    dirs
}

/// Scans live User + Public Desktop AND DeskPad's App Shortcut Vault, returning ONLY
/// application shortcuts (.lnk excluding directory shortcuts, .url, .exe, .appref-ms).
/// Deduplicates across all 4 locations by filename, display name, AND canonical target identity
/// (preferring live, clean-named, newer shortcuts so Launchpad NEVER displays duplicate icons).
pub fn scan_desktop_shortcuts() -> Vec<AppShortcut> {
    let mut dirs = desktop_directories();
    dirs.push(app_vault::vault_user_dir());
    dirs.push(app_vault::vault_public_dir());
    scan_shortcuts_in_dirs(&dirs)
}

fn scan_shortcuts_in_dirs(dirs: &[PathBuf]) -> Vec<AppShortcut> {

    struct RawEntry {
        path: PathBuf,
        ext: String,
        mtime: Option<std::time::SystemTime>,
        has_copy_suffix: bool,
    }

    let mut raw_entries = Vec::new();
    for dir in dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                continue;
            }
            let attrs = meta.file_attributes();
            if (attrs & FILE_ATTRIBUTE_HIDDEN.0) != 0 || (attrs & FILE_ATTRIBUTE_SYSTEM.0) != 0 {
                continue;
            }
            let ext = path
                .extension()
                .and_then(|e| e.to_str())
                .map(|s| s.to_ascii_lowercase())
                .unwrap_or_default();
            if !matches!(ext.as_str(), "lnk" | "url" | "exe" | "appref-ms") {
                continue;
            }
            raw_entries.push(RawEntry {
                has_copy_suffix: app_vault::has_copy_suffix(&path),
                mtime: meta.modified().ok(),
                path,
                ext,
            });
        }
    }

    // Prefer clean canonical filenames (without ` (2)` / `- 副本` suffix) and newer mtime first,
    // so if a read-only Public Desktop duplicate exists, the clean newer copy wins in Launchpad.
    raw_entries.sort_by(|a, b| {
        a.has_copy_suffix
            .cmp(&b.has_copy_suffix)
            .then_with(|| b.mtime.cmp(&a.mtime))
            .then_with(|| a.path.cmp(&b.path))
    });

    let mut results = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut seen_names = HashSet::new();
    let mut seen_identities = HashSet::new();

    for raw in raw_entries {
        let path = raw.path;
        let (icon_source, resolved_target, url_target) = match raw.ext.as_str() {
            "lnk" => match inspect_lnk(&path) {
                LnkDecision::Include(src, tp) => (src, tp, None),
                LnkDecision::SkipFolder => continue,
            },
            "url" => {
                let (src, url) = inspect_url(&path);
                (src, None, url)
            }
            "exe" | "appref-ms" => (
                IconSource::ShortcutFile(path.clone()),
                Some(path.clone()),
                None,
            ),
            _ => continue,
        };

        let base_id = path
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_lowercase())
            .unwrap_or_else(|| path.to_string_lossy().to_lowercase());
        let name = resolve_display_name(&path);
        let name_key = name.to_lowercase();
        let ident_key = read_shortcut_identity(&path).and_then(|i| i.canonical_dedup_key());

        let id = if let Some(ref ik) = ident_key {
            if !seen_identities.insert(ik.clone()) {
                continue;
            }
            if seen_ids.insert(base_id.clone()) {
                seen_names.insert(name_key);
                base_id
            } else {
                // QA-07: Same filename/display name in another folder pointing to a DIFFERENT target
                // (e.g. `TwoDifferentSites.url` in Vault\user vs Vault\public) -> keep BOTH with
                // a deterministic distinct ID!
                let hash = crate::features::updater::sha256_hex(ik.as_bytes());
                let unique_id = format!("{}#{}", base_id, &hash[..8]);
                if !seen_ids.insert(unique_id.clone()) {
                    continue;
                }
                unique_id
            }
        } else {
            if !seen_ids.insert(base_id.clone()) {
                continue;
            }
            if !seen_names.insert(name_key) {
                continue;
            }
            base_id
        };

        let stem_str = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or_default();

        // Collect English/filename aliases (shortcut stem + target exe stem) so users can
        // search "wechat" for "微信" or "chrome" for "谷歌浏览器"
        let mut aliases = Vec::new();
        if !stem_str.is_empty() {
            aliases.push(stem_str.to_string());
        }
        if let Some(ref tp) = resolved_target {
            if let Some(stem) = tp.file_stem().and_then(|s| s.to_str()) {
                aliases.push(stem.to_string());
            }
        } else {
            match &icon_source {
                IconSource::TargetPath(tp) | IconSource::FileIndex(tp, _) => {
                    if let Some(stem) = tp.file_stem().and_then(|s| s.to_str()) {
                        aliases.push(stem.to_string());
                    }
                }
                IconSource::ShortcutFile(_) | IconSource::AppsFolder(_) => {}
            }
        }

        let affinity = app_catalog::classify_app(&ClassifySignals {
            name: &name,
            stem: stem_str,
            target_path: resolved_target.as_deref(),
            url_target: url_target.as_deref(),
            aumid: None,
        });

        let search = SearchIndex::build_with_aliases(&name, &aliases);
        results.push(AppShortcut {
            id,
            name,
            target: LaunchTarget::File(path),
            icon_source,
            affinity,
            in_main_grid: true,
            search,
        });
    }

    results
}

/// Scans Plan A full Launchpad catalog synchronously (Desktop/Vault + live `shell:AppsFolder`).
#[cfg(test)]
pub fn scan_launchpad_catalog(
    pinned_system_apps: &[String],
    hidden_items: &[String],
) -> Vec<AppShortcut> {
    let desktop = scan_desktop_shortcuts();
    let apps_folder = app_catalog::enumerate_apps_folder();
    merge_launchpad_catalog(desktop, &apps_folder, pinned_system_apps, hidden_items)
}

/// Merges fast Desktop/Vault shortcuts with cached `shell:AppsFolder` entries for Plan A:
/// - Desktop + Vault shortcuts (`in_main_grid = true` unless explicitly hidden by user)
/// - Deduplicated Windows `shell:AppsFolder` installed Win32 + Microsoft Store apps
///   (`in_main_grid = true` only when pinned by user, otherwise indexed for instant full-system search!)
pub fn merge_launchpad_catalog(
    mut results: Vec<AppShortcut>,
    apps_folder: &[app_catalog::AppsFolderEntry],
    pinned_system_apps: &[String],
    hidden_items: &[String],
) -> Vec<AppShortcut> {
    let pinned_set: HashSet<String> = pinned_system_apps.iter().map(|s| s.to_lowercase()).collect();
    let hidden_set: HashSet<String> = hidden_items.iter().map(|s| s.to_lowercase()).collect();

    let mut seen_norm_names: HashSet<String> = HashSet::with_capacity(results.len() * 2);
    let mut seen_target_paths: HashSet<String> = HashSet::with_capacity(results.len());

    for item in &mut results {
        item.in_main_grid = !hidden_set.contains(&item.id);
        seen_norm_names.insert(app_catalog::normalize_dedup_name(&item.name));
        if let IconSource::TargetPath(ref tp) = item.icon_source {
            seen_target_paths.insert(tp.to_string_lossy().to_lowercase());
        } else if let LaunchTarget::File(ref fp) = item.target {
            if fp
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("exe"))
                .unwrap_or(false)
            {
                seen_target_paths.insert(fp.to_string_lossy().to_lowercase());
            }
        }
    }

    // Index shell:AppsFolder apps (deduplicated against desktop apps; pinned apps join main grid)
    let mut seen_af_names = HashSet::new();
    for entry in apps_folder {
        let is_pinned = pinned_set.contains(&entry.id);
        let norm_name = app_catalog::normalize_dedup_name(&entry.name);
        if !is_pinned {
            if seen_norm_names.contains(&norm_name) {
                continue;
            }
            if let Some(ref tp) = entry.target_path {
                if seen_target_paths.contains(&tp.to_string_lossy().to_lowercase()) {
                    continue;
                }
            }
        }
        if !seen_af_names.insert(norm_name.clone()) {
            continue;
        }

        let mut aliases = extract_aumid_aliases(&entry.aumid);
        for extra in extra_system_aliases(&entry.name, &entry.aumid) {
            aliases.push((*extra).to_string());
        }
        if let Some(ref tp) = entry.target_path {
            if let Some(stem) = tp.file_stem().and_then(|s| s.to_str()) {
                aliases.push(stem.to_string());
            }
        }
        let affinity = app_catalog::classify_app(&ClassifySignals {
            name: &entry.name,
            stem: &entry.name,
            target_path: entry.target_path.as_deref(),
            url_target: None,
            aumid: Some(&entry.aumid),
        });
        let search = SearchIndex::build_with_aliases(&entry.name, &aliases);
        results.push(AppShortcut {
            id: entry.id.clone(),
            name: entry.name.clone(),
            icon_source: IconSource::AppsFolder(entry.aumid.clone()),
            target: LaunchTarget::AppsFolder {
                aumid: entry.aumid.clone(),
                target_path: entry.target_path.clone(),
            },
            affinity,
            in_main_grid: is_pinned,
            search,
        });
    }

    results
}

/// Extracts readable English search tokens from a Windows AUMID (e.g.
/// `"Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"` -> `["WindowsCalculator", "Calculator"]`)
/// so users can search `"calc"` for `"计算器"` or `"terminal"` for `"终端"`.
fn extract_aumid_aliases(aumid: &str) -> Vec<String> {
    let mut out = Vec::new();
    let main_part = aumid.split('!').next().unwrap_or(aumid);
    let pkg_part = main_part.split('_').next().unwrap_or(main_part);
    for seg in pkg_part.split(['.', '\\', '/']) {
        let s = seg.trim();
        if s.len() < 3 || s.starts_with('{') || s.eq_ignore_ascii_case("microsoft") || s.eq_ignore_ascii_case("windows") {
            continue;
        }
        let cleaned = s.trim_end_matches(".exe").trim_end_matches(".EXE");
        if cleaned.len() >= 3 {
            out.push(cleaned.to_string());
            // Strip "Windows" prefix if present (e.g. "WindowsCalculator" -> "Calculator")
            if let Some(stripped) = cleaned
                .strip_prefix("Windows")
                .or_else(|| cleaned.strip_prefix("windows"))
            {
                if stripped.len() >= 3 {
                    out.push(stripped.to_string());
                }
            }
        }
    }
    out
}

fn extra_system_aliases(name: &str, aumid: &str) -> &'static [&'static str] {
    let a = aumid.to_lowercase();
    if a == "::{20d04fe0-3aea-1069-a2d8-08002b30309d}" || name == "此电脑" {
        &["我的电脑", "wddn", "this pc", "my computer", "computer", "pc"]
    } else if a == "::{645ff040-5081-101b-9f08-00aa002f954e}" || name == "回收站" {
        &["recycle bin", "trash"]
    } else if a == "deskpad.sys:devmgmt.msc" || name == "设备管理器" {
        &["device manager", "devmgmt"]
    } else if a == "deskpad.sys:diskmgmt.msc" || name == "磁盘管理" {
        &["disk management", "diskmgmt"]
    } else if a == "deskpad.sys:services.msc" || name == "服务" {
        &["services"]
    } else if a == "microsoft.windows.controlpanel" || name == "控制面板" {
        &["control panel", "control"]
    } else if name == "任务管理器" {
        &["task manager", "taskmgr"]
    } else if name == "文件资源管理器" {
        &["file explorer", "explorer"]
    } else if name == "设置" {
        &["settings"]
    } else {
        &[]
    }
}

/// Returns `true` when `path` points to a headless browser PWA launcher proxy (`chrome_proxy.exe` /
/// `msedge_proxy.exe`) whose executable carries no brand icon (only a generic Windows app box).
pub fn is_browser_proxy_exe(path: Option<&Path>) -> bool {
    path.and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .map(|n| {
            let l = n.to_ascii_lowercase();
            l == "chrome_proxy.exe" || l == "msedge_proxy.exe"
        })
        .unwrap_or(false)
}

fn is_unc_or_network_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    let b = s.as_bytes();
    b.len() >= 2 && matches!(b[0], b'\\' | b'/') && matches!(b[1], b'\\' | b'/')
}

fn is_safe_single_folder_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 128 || name == "." || name == ".." {
        return false;
    }
    if name.contains(['\\', '/', ':', '*', '?', '"', '<', '>', '|'])
        || name.chars().any(|c| c.is_control())
    {
        return false;
    }
    let mut comps = Path::new(name).components();
    matches!(comps.next(), Some(std::path::Component::Normal(_))) && comps.next().is_none()
}

fn parse_cli_flag_value(args: &str, flag: &str) -> Option<String> {
    let lower = args.to_ascii_lowercase();
    let flag_lower = flag.to_ascii_lowercase();
    let mut search_from = 0usize;
    let pos = loop {
        let rel = lower[search_from..].find(&flag_lower)?;
        let abs = search_from + rel;
        let boundary_ok = abs == 0
            || args.as_bytes()[abs - 1].is_ascii_whitespace()
            || args.as_bytes()[abs - 1] == b'"';
        if boundary_ok {
            break abs;
        }
        search_from = abs + 1;
        if search_from >= args.len() {
            return None;
        }
    };
    let rest = &args[pos + flag.len()..];
    if let Some(after_quote) = rest.strip_prefix('"') {
        let end = after_quote.find('"').unwrap_or(after_quote.len());
        let val = after_quote[..end].trim();
        if val.is_empty() { None } else { Some(val.to_string()) }
    } else {
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let val = rest[..end].trim().trim_matches('"');
        if val.is_empty() { None } else { Some(val.to_string()) }
    }
}

fn extract_chromium_pwa_hint(
    args: Option<&str>,
    aumid: Option<&str>,
) -> Option<(String, String)> {
    let raw_app_id = args
        .and_then(|a| parse_cli_flag_value(a, "--app-id="))
        .or_else(|| {
            aumid.and_then(|a| {
                let lower = a.to_ascii_lowercase();
                let pos = lower.find("_crx_")?;
                let id = &a[pos + 5..];
                let end = id
                    .find(|c: char| !c.is_ascii_alphanumeric())
                    .unwrap_or(id.len());
                Some(id[..end].to_string())
            })
        })?;
    if !(16..=64).contains(&raw_app_id.len())
        || !raw_app_id.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return None;
    }
    let profile = args
        .and_then(|a| parse_cli_flag_value(a, "--profile-directory="))
        .filter(|p| is_safe_single_folder_name(p))
        .unwrap_or_else(|| "Default".to_string());
    Some((profile, raw_app_id))
}

fn find_chromium_pwa_icon_file(
    live_target: Option<&Path>,
    args: Option<&str>,
    aumid: Option<&str>,
) -> Option<PathBuf> {
    let (profile, app_id) = extract_chromium_pwa_hint(args, aumid)?;
    let local_app_data = std::env::var_os("LOCALAPPDATA").map(PathBuf::from)?;
    let target_l = live_target
        .map(|p| p.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default();
    let aumid_l = aumid.map(|a| a.to_ascii_lowercase()).unwrap_or_default();

    let mut user_data_dirs: Vec<PathBuf> = Vec::new();
    if target_l.contains("msedge") || aumid_l.contains("msedge") {
        user_data_dirs.push(local_app_data.join(r"Microsoft\Edge\User Data"));
    }
    if target_l.contains("chrome") || aumid_l.contains("chrome") {
        user_data_dirs.push(local_app_data.join(r"Google\Chrome\User Data"));
    }
    if target_l.contains("brave") || aumid_l.contains("brave") {
        user_data_dirs.push(local_app_data.join(r"BraveSoftware\Brave-Browser\User Data"));
    }
    if user_data_dirs.is_empty() {
        user_data_dirs.push(local_app_data.join(r"Google\Chrome\User Data"));
        user_data_dirs.push(local_app_data.join(r"Microsoft\Edge\User Data"));
    }

    for ud in user_data_dirs {
        if crate::core::win32_util::has_reparse_point_in_ancestors(&ud) {
            continue;
        }
        let web_apps = ud.join(&profile).join("Web Applications");
        if crate::core::win32_util::has_reparse_point_under(&ud, &web_apps) {
            continue;
        }
        // 1. Primary `.ico` generated by Chrome/Edge for taskbar/desktop PWA shortcuts
        let crx_dir = web_apps.join(format!("_crx_{}", app_id));
        if !crate::core::win32_util::has_reparse_point_under(&ud, &crx_dir) {
            if let Ok(rd) = fs::read_dir(&crx_dir) {
                if let Some(ico) = rd.flatten().map(|e| e.path()).find(|p| {
                    p.extension()
                        .and_then(|e| e.to_str())
                        .map(|e| e.eq_ignore_ascii_case("ico"))
                        .unwrap_or(false)
                        && !crate::core::win32_util::has_reparse_point_under(&ud, p)
                }) {
                    return Some(ico);
                }
            }
        }
        // 2. High-DPI PNG icon under `Web Applications\Manifest Resources\<app_id>\`
        let res_base = web_apps.join("Manifest Resources").join(&app_id);
        for sub in ["Icons", "Trusted Icons", "Icons Maskable"] {
            for sz in ["128.png", "256.png", "192.png", "96.png", "64.png", "48.png"] {
                let cand = res_base.join(sub).join(sz);
                if !crate::core::win32_util::has_reparse_point_under(&ud, &cand) && cand.exists() {
                    return Some(cand);
                }
            }
        }
    }
    None
}

fn read_lnk_icon_and_args(path: &Path) -> (Option<(PathBuf, i32)>, Option<String>) {
    unsafe {
        let Ok(link): windows::core::Result<IShellLinkW> =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
        else {
            return (None, None);
        };
        let Ok(persist): windows::core::Result<IPersistFile> = link.cast() else {
            return (None, None);
        };
        let wide_path = to_wide(path.as_os_str());
        if persist
            .Load(PCWSTR(wide_path.as_ptr()), STGM_READ | STGM_SHARE_DENY_NONE)
            .is_err()
        {
            return (None, None);
        }

        let mut args_buf = vec![0u16; 1024];
        let args = if link.GetArguments(&mut args_buf).is_ok() {
            let len = args_buf
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(args_buf.len());
            if len > 0 {
                let s = String::from_utf16_lossy(&args_buf[..len]).trim().to_string();
                if s.is_empty() { None } else { Some(s) }
            } else {
                None
            }
        } else {
            None
        };

        let mut icon_buf = vec![0u16; MAX_PATH as usize * 2];
        let mut icon_idx: i32 = 0;
        let mut icon_loc = None;
        if link.GetIconLocation(&mut icon_buf, &mut icon_idx).is_ok() {
            let len = icon_buf
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(icon_buf.len());
            if len > 0 {
                let raw = String::from_utf16_lossy(&icon_buf[..len]);
                let cleaned = raw.trim().trim_matches('"');
                let expanded = expand_env_vars(cleaned);
                let mut cand = PathBuf::from(&expanded);
                if !is_unc_or_network_path(&cand) {
                    if !cand.exists() && cand.is_relative() {
                        if let Some(parent) = path.parent() {
                            let rel = parent.join(&cand);
                            if !is_unc_or_network_path(&rel) && rel.exists() {
                                cand = rel;
                            }
                        }
                        if !cand.exists() {
                            let mut wd_buf = vec![0u16; MAX_PATH as usize * 2];
                            if link.GetWorkingDirectory(&mut wd_buf).is_ok() {
                                let wlen = wd_buf
                                    .iter()
                                    .position(|&c| c == 0)
                                    .unwrap_or(wd_buf.len());
                                if wlen > 0 {
                                    let wd = expand_env_vars(&String::from_utf16_lossy(&wd_buf[..wlen]));
                                    let rel = PathBuf::from(wd).join(&cand);
                                    if !is_unc_or_network_path(&rel) && rel.exists() {
                                        cand = rel;
                                    }
                                }
                            }
                        }
                    }
                    if !is_unc_or_network_path(&cand)
                        && !crate::core::win32_util::has_reparse_point_in_ancestors(&cand)
                        && cand.exists()
                    {
                        icon_loc = Some((cand, icon_idx));
                    }
                }
            }
        }
        (icon_loc, args)
    }
}

/// Resolves the best `IconSource` for a Dock-pinned shortcut/executable (`launch_path`), strictly
/// preserving explicit `.lnk` `IconLocation` (Chrome/Edge saved web app `.ico`, sub-feature resource
/// IDs like `quark.exe,-10026`) and `.url` `IconFile=` instead of replacing them with the target
/// `.exe`'s default icon (e.g. `chrome_proxy.exe`'s blank generic window box).
pub fn resolve_pinned_icon_source(
    launch_path: &Path,
    live_target: Option<&Path>,
    aumid: Option<&str>,
) -> IconSource {
    if let Some(raw_aumid) = crate::features::dock::config::extract_apps_folder_aumid(launch_path) {
        return IconSource::AppsFolder(raw_aumid);
    }

    let ext = launch_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "lnk" && launch_path.exists() {
        let (icon_loc, args) = read_lnk_icon_and_args(launch_path);
        if let Some((icon_path, icon_idx)) = icon_loc {
            // Skip icon-less `chrome_proxy.exe,0` / `msedge_proxy.exe,0` so PWA fallback can recover the site icon
            if !(is_browser_proxy_exe(Some(&icon_path)) && icon_idx == 0) {
                return IconSource::FileIndex(icon_path, icon_idx);
            }
        }

        // Fallback for Chromium/Edge saved web apps whose `.ico` moved or whose `.lnk` omitted IconLocation
        if let Some(pwa_icon) =
            find_chromium_pwa_icon_file(live_target, args.as_deref(), aumid)
        {
            return IconSource::FileIndex(pwa_icon, 0);
        }

        if is_browser_proxy_exe(live_target) {
            if let Some(a) = aumid.filter(|s| !s.trim().is_empty()) {
                return IconSource::AppsFolder(a.to_string());
            }
            return IconSource::ShortcutFile(launch_path.to_path_buf());
        }
    } else if ext == "url" && launch_path.exists() {
        let (src, _) = inspect_url(launch_path);
        return src;
    }

    live_target
        .filter(|p| p.exists() && !is_browser_proxy_exe(Some(p)))
        .map(|e| IconSource::TargetPath(e.to_path_buf()))
        .unwrap_or_else(|| IconSource::ShortcutFile(launch_path.to_path_buf()))
}

enum LnkDecision {
    Include(IconSource, Option<PathBuf>),
    SkipFolder,
}

/// Canonical identity of a shortcut file used by `app_vault` and Launchpad to distinguish
/// "same app upgraded and recreated its Desktop shortcut" from "two genuinely different apps
/// or browser profiles sharing an executable".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShortcutIdentity {
    Lnk {
        target_lower: String,
        target_exists: bool,
        args_lower: String,
        /// Normalized working directory ONLY when it differs from the target executable's own
        /// parent directory (so empty vs default install folder match seamlessly, while distinct
        /// custom Start-In folders for e.g. `cmd.exe` stay safely separate).
        custom_workdir_lower: String,
        aumid_lower: String,
    },
    Url(String),
    AppRef(String),
}

impl ShortcutIdentity {
    pub fn canonical_dedup_key(&self) -> Option<String> {
        match self {
            ShortcutIdentity::Lnk {
                target_lower,
                args_lower,
                custom_workdir_lower,
                aumid_lower,
                ..
            } => {
                if !target_lower.is_empty() {
                    Some(format!(
                        "lnk:{target_lower}|{args_lower}|{custom_workdir_lower}|{aumid_lower}"
                    ))
                } else if !aumid_lower.is_empty() {
                    Some(format!("aumid:{aumid_lower}|{args_lower}"))
                } else {
                    None
                }
            }
            ShortcutIdentity::Url(u) if !u.is_empty() => Some(format!("url:{u}")),
            ShortcutIdentity::AppRef(h) if !h.is_empty() => Some(format!("appref:{h}")),
            _ => None,
        }
    }
}

/// Reads the canonical launch identity of a `.lnk`, `.url`, or `.appref-ms` shortcut.
/// Initializes STA COM automatically via `ComGuard` so callers on any thread/subprocess succeed.
pub fn read_shortcut_identity(path: &Path) -> Option<ShortcutIdentity> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "lnk" => {
            let _com = crate::core::win32_util::ComGuard::init_sta();
            read_lnk_identity_com(path)
        }
        "url" => {
            let (_, url) = inspect_url(path);
            let cleaned = url?.trim().to_ascii_lowercase();
            if cleaned.is_empty() {
                None
            } else {
                Some(ShortcutIdentity::Url(cleaned))
            }
        }
        "appref-ms" => {
            let meta = fs::metadata(path).ok()?;
            if meta.len() == 0 || meta.len() > 32 * 1024 {
                return None;
            }
            let bytes = fs::read(path).ok()?;
            Some(ShortcutIdentity::AppRef(crate::features::updater::sha256_hex(&bytes)))
        }
        _ => None,
    }
}

fn read_lnk_identity_com(path: &Path) -> Option<ShortcutIdentity> {
    const SLGP_RAWPATH: u32 = 4;
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        let wide_path = to_wide(path.as_os_str());
        persist
            .Load(PCWSTR(wide_path.as_ptr()), STGM_READ | STGM_SHARE_DENY_NONE)
            .ok()?;

        let read_path_with_flags = |flags: u32| -> String {
            let mut buf = vec![0u16; MAX_PATH as usize * 2];
            if link.GetPath(&mut buf, std::ptr::null_mut(), flags).is_ok() {
                let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                if len > 0 {
                    return String::from_utf16_lossy(&buf[..len]).trim().to_string();
                }
            }
            String::new()
        };

        let raw_target = {
            let p = read_path_with_flags(0);
            if p.is_empty() {
                read_path_with_flags(SLGP_RAWPATH)
            } else {
                p
            }
        };
        let expanded_target = if raw_target.is_empty() {
            String::new()
        } else {
            expand_env_vars(raw_target.trim_matches('"'))
        };
        let target_exists = !expanded_target.is_empty()
            && !is_unc_or_network_path(Path::new(&expanded_target))
            && Path::new(&expanded_target).exists();
        let target_lower = expanded_target.replace('/', "\\").to_lowercase();

        let mut args_buf = vec![0u16; 1024];
        let args_lower = if link.GetArguments(&mut args_buf).is_ok() {
            let len = args_buf
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(args_buf.len());
            String::from_utf16_lossy(&args_buf[..len])
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase()
        } else {
            String::new()
        };

        let mut wd_buf = vec![0u16; MAX_PATH as usize * 2];
        let custom_workdir_lower = if link.GetWorkingDirectory(&mut wd_buf).is_ok() {
            let len = wd_buf.iter().position(|&c| c == 0).unwrap_or(wd_buf.len());
            let raw_wd = String::from_utf16_lossy(&wd_buf[..len]).trim().to_string();
            if raw_wd.is_empty() {
                String::new()
            } else {
                let norm_wd = expand_env_vars(raw_wd.trim_matches('"'))
                    .replace('/', "\\")
                    .trim_end_matches('\\')
                    .to_lowercase();
                let target_parent = Path::new(&expanded_target)
                    .parent()
                    .map(|p| {
                        p.to_string_lossy()
                            .replace('/', "\\")
                            .trim_end_matches('\\')
                            .to_lowercase()
                    })
                    .unwrap_or_default();
                if !target_parent.is_empty() && norm_wd == target_parent {
                    String::new()
                } else {
                    norm_wd
                }
            }
        } else {
            String::new()
        };

        let aumid_lower = crate::features::dock::config::resolve_lnk_aumid(path)
            .unwrap_or_default()
            .to_lowercase();

        if target_lower.is_empty() && aumid_lower.is_empty() {
            return None;
        }
        Some(ShortcutIdentity::Lnk {
            target_lower,
            target_exists,
            args_lower,
            custom_workdir_lower,
            aumid_lower,
        })
    }
}

/// Returns true if a `.lnk` file's resolved target is a filesystem folder/directory.
pub fn is_folder_lnk(path: &Path) -> bool {
    matches!(inspect_lnk(path), LnkDecision::SkipFolder)
}

fn inspect_lnk(path: &Path) -> LnkDecision {
    unsafe {
        let Ok(link): windows::core::Result<IShellLinkW> =
            CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
        else {
            return LnkDecision::Include(IconSource::ShortcutFile(path.to_path_buf()), None);
        };

        let Ok(persist): windows::core::Result<IPersistFile> = link.cast() else {
            return LnkDecision::Include(IconSource::ShortcutFile(path.to_path_buf()), None);
        };

        let wide_path = to_wide(path.as_os_str());
        if persist
            .Load(PCWSTR(wide_path.as_ptr()), STGM_READ | STGM_SHARE_DENY_NONE)
            .is_err()
        {
            return LnkDecision::Include(IconSource::ShortcutFile(path.to_path_buf()), None);
        }

        // Check target path first so we can exclude folder shortcuts and avoid shortcut arrow icons
        let mut target_buf = vec![0u16; MAX_PATH as usize * 2];
        let mut target_path = PathBuf::new();
        if link
            .GetPath(&mut target_buf, std::ptr::null_mut(), 0)
            .is_ok()
        {
            let len = target_buf
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(target_buf.len());
            if len > 0 {
                let s = std::ffi::OsString::from_wide(&target_buf[..len]);
                target_path = PathBuf::from(s);
            }
        }

        // Exclude shortcuts pointing directly to a filesystem folder (per requirement: app shortcuts only).
        // Never touch UNC/network target paths during background scans (prevents zero-click SMB/NTLM coercion!).
        let target_is_local = !target_path.as_os_str().is_empty()
            && !is_unc_or_network_path(&target_path);
        if target_is_local {
            if let Ok(meta) = fs::metadata(&target_path) {
                if meta.is_dir() || (meta.file_attributes() & FILE_ATTRIBUTE_DIRECTORY.0) != 0 {
                    return LnkDecision::SkipFolder;
                }
            }
        }

        let resolved_opt = if target_is_local && target_path.exists() {
            Some(target_path.clone())
        } else {
            None
        };

        // Check if .lnk defines an explicit IconLocation
        let mut icon_buf = vec![0u16; MAX_PATH as usize * 2];
        let mut icon_idx: i32 = 0;
        if link.GetIconLocation(&mut icon_buf, &mut icon_idx).is_ok() {
            let len = icon_buf
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(icon_buf.len());
            if len > 0 {
                let raw = String::from_utf16_lossy(&icon_buf[..len]);
                let expanded = expand_env_vars(raw.trim().trim_matches('"'));
                let icon_path = PathBuf::from(&expanded);
                if !is_unc_or_network_path(&icon_path)
                    && !crate::core::win32_util::has_reparse_point_in_ancestors(&icon_path)
                    && icon_path.exists()
                    && !(is_browser_proxy_exe(Some(&icon_path)) && icon_idx == 0)
                {
                    return LnkDecision::Include(
                        IconSource::FileIndex(icon_path, icon_idx),
                        resolved_opt,
                    );
                }
            }
        }

        // Recover Chromium/Edge PWA icons in Launchpad too when `.lnk` omits IconLocation
        let mut args_buf = vec![0u16; 1024];
        let args = if link.GetArguments(&mut args_buf).is_ok() {
            let len = args_buf.iter().position(|&c| c == 0).unwrap_or(args_buf.len());
            if len > 0 {
                Some(String::from_utf16_lossy(&args_buf[..len]))
            } else {
                None
            }
        } else {
            None
        };
        let aumid = crate::features::dock::config::resolve_lnk_aumid(path);
        if let Some(pwa_icon) =
            find_chromium_pwa_icon_file(resolved_opt.as_deref(), args.as_deref(), aumid.as_deref())
        {
            return LnkDecision::Include(IconSource::FileIndex(pwa_icon, 0), resolved_opt);
        }

        // Prefer target executable path (gives crisp icon without shortcut arrow overlay!)
        if let Some(tp) = resolved_opt {
            if !is_browser_proxy_exe(Some(&tp)) {
                return LnkDecision::Include(IconSource::TargetPath(tp.clone()), Some(tp));
            }
            if let Some(a) = aumid {
                return LnkDecision::Include(IconSource::AppsFolder(a), Some(tp));
            }
            return LnkDecision::Include(IconSource::ShortcutFile(path.to_path_buf()), Some(tp));
        }

        // Fallback for UWP / MSIX virtual PIDL shortcuts (will resolve PIDL in icon_loader)
        LnkDecision::Include(IconSource::ShortcutFile(path.to_path_buf()), None)
    }
}

/// Resolves the target PIDL of a `.lnk` file if available (for UWP apps like Store / Terminal).
pub fn read_lnk_pidl(path: &Path) -> Option<*mut ITEMIDLIST> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        let wide_path = to_wide(path.as_os_str());
        persist
            .Load(PCWSTR(wide_path.as_ptr()), STGM_READ | STGM_SHARE_DENY_NONE)
            .ok()?;
        let pidl = link.GetIDList().ok()?;
        if pidl.is_null() {
            None
        } else {
            Some(pidl)
        }
    }
}

/// Reads a small `.url` shortcut text file supporting UTF-8, UTF-8 BOM, UTF-16LE BOM, UTF-16BE BOM,
/// and Windows ANSI fallback while rejecting oversized (>256 KiB) or truncated UTF-16 payloads cleanly.
fn read_url_text_with_bom(path: &Path) -> Option<String> {
    const MAX_URL_BYTES: u64 = 256 * 1024;
    let meta = fs::metadata(path).ok()?;
    if meta.len() == 0 || meta.len() > MAX_URL_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let rest = &bytes[2..];
        if rest.len() % 2 != 0 {
            return None;
        }
        let u16s: Vec<u16> = rest
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16(&u16s).ok();
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let rest = &bytes[2..];
        if rest.len() % 2 != 0 {
            return None;
        }
        let u16s: Vec<u16> = rest
            .chunks_exact(2)
            .map(|c| u16::from_be_bytes([c[0], c[1]]))
            .collect();
        return String::from_utf16(&u16s).ok();
    }
    let slice = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    Some(crate::core::win32_util::decode_windows_output(slice))
}

fn inspect_url(path: &Path) -> (IconSource, Option<String>) {
    let mut url_target: Option<String> = None;
    if let Some(content) = read_url_text_with_bom(path) {
        let mut icon_file: Option<String> = None;
        let mut icon_index: i32 = 0;
        for line in content.lines() {
            let trimmed = line.trim().trim_start_matches('\u{FEFF}');
            if let Some(rest) = strip_prefix_ignore_case(trimmed, "url=") {
                let u = rest.trim();
                if !u.is_empty() {
                    url_target = Some(u.to_string());
                }
            } else if let Some(rest) = strip_prefix_ignore_case(trimmed, "iconfile=") {
                let expanded = expand_env_vars(rest.trim());
                if !expanded.is_empty() {
                    icon_file = Some(expanded);
                }
            } else if let Some(rest) = strip_prefix_ignore_case(trimmed, "iconindex=") {
                if let Ok(idx) = rest.trim().parse::<i32>() {
                    icon_index = idx;
                }
            }
        }
        if let Some(file) = icon_file {
            let p = PathBuf::from(file);
            if !is_unc_or_network_path(&p)
                && !crate::core::win32_util::has_reparse_point_in_ancestors(&p)
                && p.exists()
            {
                return (IconSource::FileIndex(p, icon_index), url_target);
            }
        }
    }
    (IconSource::ShortcutFile(path.to_path_buf()), url_target)
}

fn strip_prefix_ignore_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn expand_env_vars(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let bytes = input.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if let Some(end) = input[i + 1..].find('%') {
                let var = &input[i + 1..i + 1 + end];
                if let Ok(val) = std::env::var(var) {
                    out.push_str(&val);
                    i += end + 2;
                    continue;
                }
            }
        }
        if let Some(ch) = input[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

fn resolve_display_name(path: &Path) -> String {
    unsafe {
        let wide = to_wide(path.as_os_str());
        if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(PCWSTR(wide.as_ptr()), None)
        {
            if let Ok(pwstr) = item.GetDisplayName(SIGDN_NORMALDISPLAY) {
                let name = pwstr.to_string().ok();
                CoTaskMemFree(Some(pwstr.0 as *const _));
                if let Some(n) = name {
                    let trimmed = n.trim();
                    if !trimmed.is_empty() {
                        // Strip .exe/.lnk/.url suffix if Explorer shows extensions
                        let lower = trimmed.to_ascii_lowercase();
                        for suffix in [".lnk", ".url", ".exe", ".appref-ms"] {
                            if lower.ends_with(suffix) && trimmed.len() > suffix.len() {
                                return trimmed[..trimmed.len() - suffix.len()].to_string();
                            }
                        }
                        return trimmed.to_string();
                    }
                }
            }
        }
    }
    path.file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("App")
        .to_string()
}

/// Returns true when the current DeskPad process holds an elevated (High-integrity) token.
/// Cached once per process lifetime.
pub fn is_current_process_elevated() -> bool {
    static ELEVATED: OnceLock<bool> = OnceLock::new();
    *ELEVATED.get_or_init(|| unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elev as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elev.TokenIsElevated != 0
    })
}

/// Resolves Explorer's desktop `IShellDispatch2` interface (official Microsoft mechanism for
/// launching unelevated Medium-integrity apps from an elevated shell host).
fn resolve_explorer_shell_dispatch() -> windows::core::Result<IShellDispatch2> {
    unsafe {
        let windows_coll: IShellWindows =
            CoCreateInstance(&ShellWindows, None, CLSCTX_LOCAL_SERVER | CLSCTX_ALL)?;
        let mut hwnd_out: i32 = 0;
        let loc = VARIANT::from(CSIDL_DESKTOP as i32);
        let empty = VARIANT::default();
        let disp: IDispatch = windows_coll.FindWindowSW(
            &loc,
            &empty,
            SWC_DESKTOP,
            &mut hwnd_out,
            SWFO_NEEDDISPATCH,
        )?;
        let sp: IServiceProvider = disp.cast()?;
        let browser: IShellBrowser = sp.QueryService(&SID_STopLevelBrowser)?;
        let view: IShellView = browser.QueryActiveShellView()?;
        let bg_disp: IDispatch = view.GetItemObject(SVGIO_BACKGROUND)?;
        let folder_view: IShellFolderViewDual = bg_disp.cast()?;
        let app_disp: IDispatch = folder_view.Application()?;
        app_disp.cast::<IShellDispatch2>()
    }
}

/// Launches a file, executable, or URI cleanly WITHOUT blocking the caller UI thread:
/// - Grants foreground permission immediately on the UI thread (`AllowSetForegroundWindow`).
/// - Executes `IShellDispatch2::ShellExecute` / `ShellExecuteW` on a detached STA worker thread so
///   slow-starting apps, DDE stalls, AV scans, or busy Explorer never freeze DeskPad's Dock!
pub fn shell_execute_smart(
    file: &str,
    params: Option<&str>,
    dir: Option<&str>,
    as_admin: bool,
) {
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    let file_owned = file.to_string();
    let params_owned = params.map(str::to_string);
    let dir_owned = dir.map(str::to_string);
    thread::spawn(move || {
        let _com = crate::core::win32_util::ComGuard::init_sta();
        shell_execute_smart_blocking(
            &file_owned,
            params_owned.as_deref(),
            dir_owned.as_deref(),
            as_admin,
        );
    });
}

/// Secondary Medium-IL de-elevation fallback via Explorer's primary token (`DuplicateTokenEx` +
/// `CreateProcessWithTokenW`) when `IShellDispatch2` COM is momentarily unavailable.
fn de_elevate_via_explorer_token(file: &str, params: Option<&str>, dir: Option<&str>) -> bool {
    use windows::Win32::Security::{
        DuplicateTokenEx, SecurityImpersonation, TokenPrimary, TOKEN_ADJUST_DEFAULT,
        TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_QUERY,
    };
    use windows::Win32::System::Threading::{
        CreateProcessWithTokenW, LOGON_WITH_PROFILE, OpenProcess, OpenProcessToken,
        PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, PROCESS_QUERY_LIMITED_INFORMATION,
        STARTUPINFOW,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};

    let is_direct_exe = file.to_ascii_lowercase().ends_with(".exe");
    let (app_cmd, cmd_line) = if is_direct_exe {
        // Resolve bare `explorer.exe` to absolute `%SystemRoot%\explorer.exe` so
        // `CreateProcessWithTokenW` never searches CWD or fails!
        let resolved_exe = if file.eq_ignore_ascii_case("explorer.exe") {
            crate::core::win32_util::windows_exe("explorer.exe")
                .to_string_lossy()
                .into_owned()
        } else {
            file.to_string()
        };
        let quoted = quote_windows_arg(&resolved_exe);
        let full = match params {
            Some(p) if !p.is_empty() => format!("{} {}", quoted, p),
            _ => quoted,
        };
        (Some(resolved_exe), full)
    } else {
        // Delegate `.lnk`, `.url`, folders, and documents to Medium-IL `explorer.exe`
        let explorer = crate::core::win32_util::windows_exe("explorer.exe");
        let explorer_str = explorer.to_string_lossy().into_owned();
        let full = format!("{} {}", quote_windows_arg(&explorer_str), quote_windows_arg(file));
        (Some(explorer_str), full)
    };

    unsafe {
        let shell_hwnd = GetShellWindow();
        if shell_hwnd.is_invalid() {
            return false;
        }
        let mut shell_pid: u32 = 0;
        GetWindowThreadProcessId(shell_hwnd, Some(&mut shell_pid));
        if shell_pid == 0 {
            return false;
        }
        let Ok(hproc) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, shell_pid) else {
            return false;
        };
        let mut shell_tok = HANDLE::default();
        let opened = OpenProcessToken(hproc, TOKEN_DUPLICATE | TOKEN_QUERY, &mut shell_tok).is_ok();
        let _ = CloseHandle(hproc);
        if !opened || shell_tok.is_invalid() {
            return false;
        }
        let mut prim_tok = HANDLE::default();
        let dup_ok = DuplicateTokenEx(
            shell_tok,
            TOKEN_ASSIGN_PRIMARY
                | TOKEN_DUPLICATE
                | TOKEN_QUERY
                | TOKEN_ADJUST_DEFAULT
                | TOKEN_ADJUST_SESSIONID,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut prim_tok,
        )
        .is_ok();
        let _ = CloseHandle(shell_tok);
        if !dup_ok || prim_tok.is_invalid() {
            return false;
        }

        let app_w: Option<Vec<u16>> = app_cmd.as_deref().map(crate::core::win32_util::to_wide);
        let mut cmd_w: Vec<u16> = crate::core::win32_util::to_wide(&cmd_line);
        let dir_w: Option<Vec<u16>> = dir
            .filter(|d| !d.is_empty())
            .map(crate::core::win32_util::to_wide);
        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        let ok = CreateProcessWithTokenW(
            prim_tok,
            LOGON_WITH_PROFILE,
            app_w
                .as_ref()
                .map(|v| PCWSTR(v.as_ptr()))
                .unwrap_or(PCWSTR::null()),
            windows::core::PWSTR(cmd_w.as_mut_ptr()),
            PROCESS_CREATION_FLAGS(0),
            None,
            dir_w
                .as_ref()
                .map(|v| PCWSTR(v.as_ptr()))
                .unwrap_or(PCWSTR::null()),
            &si,
            &mut pi,
        )
        .is_ok();
        let _ = CloseHandle(prim_tok);
        if ok {
            let _ = CloseHandle(pi.hThread);
            let _ = CloseHandle(pi.hProcess);
        }
        ok
    }
}

/// Quotes a single argument according to Windows `CommandLineToArgvW` backslash-escaping rules
/// (properly doubling backslashes preceding `"` and trailing backslashes before the closing `"`).
pub(crate) fn quote_windows_arg(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        if ch == '\\' {
            backslashes += 1;
        } else if ch == '"' {
            for _ in 0..(backslashes * 2 + 1) {
                out.push('\\');
            }
            out.push('"');
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push('\\');
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

/// Synchronous inner implementation of [`shell_execute_smart`] (must be called off the UI thread).
pub(crate) fn shell_execute_smart_blocking(
    file: &str,
    params: Option<&str>,
    dir: Option<&str>,
    as_admin: bool,
) {
    if !as_admin && is_current_process_elevated() {
        for attempt in 0..2 {
            if let Ok(dispatch) = resolve_explorer_shell_dispatch() {
                let file_bstr = BSTR::from(file);
                let v_args = match params {
                    Some(p) if !p.is_empty() => VARIANT::from(BSTR::from(p)),
                    _ => VARIANT::default(),
                };
                let v_dir = match dir {
                    Some(d) if !d.is_empty() => VARIANT::from(BSTR::from(d)),
                    _ => VARIANT::default(),
                };
                let v_verb = VARIANT::from(BSTR::from("open"));
                let v_show = VARIANT::from(SW_SHOWNORMAL.0);
                if unsafe {
                    dispatch
                        .ShellExecute(&file_bstr, &v_args, &v_dir, &v_verb, &v_show)
                        .is_ok()
                } {
                    return;
                }
            }
            if attempt == 0 {
                thread::sleep(Duration::from_millis(45));
            }
        }
        // Secondary Medium-IL de-elevation fallback via Explorer's token — NEVER silently fall
        // through to elevated `ShellExecuteW` when `as_admin == false`!
        let _ = de_elevate_via_explorer_token(file, params, dir);
        return;
    }

    let verb = if as_admin { w!("runas") } else { w!("open") };
    let file_w: Vec<u16> = file.encode_utf16().chain(std::iter::once(0)).collect();
    let params_w: Option<Vec<u16>> = params
        .filter(|p| !p.is_empty())
        .map(|p| p.encode_utf16().chain(std::iter::once(0)).collect());
    let dir_w: Option<Vec<u16>> = dir
        .filter(|d| !d.is_empty())
        .map(|d| d.encode_utf16().chain(std::iter::once(0)).collect());

    unsafe {
        ShellExecuteW(
            None,
            verb,
            PCWSTR(file_w.as_ptr()),
            params_w
                .as_ref()
                .map(|v| PCWSTR(v.as_ptr()))
                .unwrap_or(PCWSTR::null()),
            dir_w
                .as_ref()
                .map(|v| PCWSTR(v.as_ptr()))
                .unwrap_or(PCWSTR::null()),
            SW_SHOWNORMAL,
        );
    }
}

pub fn launch_item(target: &LaunchTarget, as_admin: bool) {
    match target {
        LaunchTarget::File(path) => launch_shortcut(path, as_admin),
        LaunchTarget::AppsFolder { aumid, target_path } => {
            app_catalog::launch_apps_folder_app(aumid, target_path.as_deref(), as_admin);
        }
    }
}

pub fn launch_shortcut(path: &Path, as_admin: bool) {
    let file = path.to_string_lossy();
    shell_execute_smart(&file, None, None, as_admin);
}

pub fn reveal_in_explorer(path: &Path) {
    let explorer = crate::core::win32_util::windows_exe("explorer.exe");
    let explorer_str = explorer.to_string_lossy();
    let arg = format!("/select,{}", quote_windows_arg(&path.to_string_lossy()));
    shell_execute_smart(&explorer_str, Some(&arg), None, false);
}

/// Starts lightweight background directory watchers for User + Public Desktop, Vault,
/// and Start Menu Programs folders.
/// Posts `WM_DESKPAD_REFRESH` to `notify_hwnd` whenever shortcuts or installed apps change.
pub fn spawn_desktop_watchers(notify_hwnd: HWND, stop_flag: Arc<AtomicBool>) {
    app_vault::ensure_vault_dirs();
    let hwnd_raw = notify_hwnd.0 as isize;
    let mut dirs: Vec<(PathBuf, bool)> = desktop_directories()
        .into_iter()
        .map(|d| (d, false))
        .collect();
    dirs.push((app_vault::vault_user_dir(), false));
    dirs.push((app_vault::vault_public_dir(), false));
    if let Some(p) = get_known_folder(&FOLDERID_Programs) {
        dirs.push((p, true));
    }
    if let Some(p) = get_known_folder(&FOLDERID_CommonPrograms) {
        dirs.push((p, true));
    }
    for (dir, subtree) in dirs {
        let stop = Arc::clone(&stop_flag);
        thread::spawn(move || {
            watch_directory_loop(&dir, subtree, HWND(hwnd_raw as *mut _), stop);
        });
    }
}

fn watch_directory_loop(dir: &Path, watch_subtree: bool, notify_hwnd: HWND, stop: Arc<AtomicBool>) {
    use windows::Win32::Foundation::{WAIT_OBJECT_0, WAIT_TIMEOUT};
    use windows::Win32::Storage::FileSystem::FILE_FLAG_OVERLAPPED;
    use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
    use windows::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};

    let wide = to_wide(dir.as_os_str());
    let handle: HANDLE = unsafe {
        match CreateFileW(
            PCWSTR(wide.as_ptr()),
            FILE_LIST_DIRECTORY.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED,
            None,
        ) {
            Ok(h) => h,
            Err(_) => return,
        }
    };
    let event = unsafe {
        match CreateEventW(None, true, false, PCWSTR::null()) {
            Ok(e) => e,
            Err(_) => {
                let _ = CloseHandle(handle);
                return;
            }
        }
    };

    let mut buf = vec![0u8; 4096];
    let mut last_notify = Instant::now() - Duration::from_secs(10);

    while !stop.load(Ordering::Relaxed) {
        let mut overlapped = OVERLAPPED {
            hEvent: event,
            ..Default::default()
        };
        let issued = unsafe {
            let _ = ResetEvent(event);
            ReadDirectoryChangesW(
                handle,
                buf.as_mut_ptr() as *mut _,
                buf.len() as u32,
                watch_subtree,
                FILE_NOTIFY_CHANGE_FILE_NAME
                    | FILE_NOTIFY_CHANGE_LAST_WRITE
                    | FILE_NOTIFY_CHANGE_CREATION,
                None,
                Some(&mut overlapped),
                None,
            )
            .is_ok()
        };
        if !issued {
            break;
        }
        let mut completed = false;
        loop {
            if stop.load(Ordering::Relaxed) {
                unsafe {
                    let _ = CancelIoEx(handle, Some(&overlapped));
                    let mut ignored = 0u32;
                    let _ = GetOverlappedResult(handle, &overlapped, &mut ignored, true);
                }
                break;
            }
            let wait = unsafe { WaitForSingleObject(event, 250) };
            if wait == WAIT_OBJECT_0 {
                let mut bytes_returned = 0u32;
                completed = unsafe {
                    GetOverlappedResult(handle, &overlapped, &mut bytes_returned, false).is_ok()
                };
                break;
            } else if wait != WAIT_TIMEOUT {
                unsafe {
                    let _ = CancelIoEx(handle, Some(&overlapped));
                    let mut ignored = 0u32;
                    let _ = GetOverlappedResult(handle, &overlapped, &mut ignored, true);
                }
                break;
            }
        }
        if !completed || stop.load(Ordering::Relaxed) {
            break;
        }
        // Debounce rapid installer bursts
        let now = Instant::now();
        if now.duration_since(last_notify) >= Duration::from_millis(350) {
            last_notify = now;
            thread::sleep(Duration::from_millis(250));
            if !stop.load(Ordering::Relaxed) {
                ipc::post_refresh(notify_hwnd);
            }
        }
    }

    unsafe {
        let _ = CloseHandle(event);
        let _ = CloseHandle(handle);
    }
}

/// Launches an application (`.exe` or `.lnk` target) passing one or more dropped file paths
/// as quoted command-line arguments (macOS Dock drag-file-onto-app behavior).
pub fn launch_app_with_files(app_path: &Path, files: &[PathBuf]) {
    if files.is_empty() {
        launch_shortcut(app_path, false);
        return;
    }
    let resolved = if app_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("lnk"))
        .unwrap_or(false)
    {
        crate::features::dock::config::resolve_lnk_target(app_path).unwrap_or_else(|| app_path.to_path_buf())
    } else {
        app_path.to_path_buf()
    };

    let mut args = String::new();
    for (i, f) in files.iter().enumerate() {
        if i > 0 {
            args.push(' ');
        }
        args.push_str(&quote_windows_arg(&f.to_string_lossy()));
    }

    let file = resolved.to_string_lossy();
    let dir = resolved.parent().map(|p| p.to_string_lossy().into_owned());
    shell_execute_smart(&file, Some(&args), dir.as_deref(), false);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::win32_util::ComGuard;

    #[test]
    fn resolves_explorer_shell_dispatch_for_unelevated_app_launch() {
        let _com = ComGuard::init_sta();
        let disp = resolve_explorer_shell_dispatch();
        assert!(
            disp.is_ok(),
            "Expected IShellDispatch2 via Explorer desktop view to resolve cleanly: {:?}",
            disp.err()
        );
    }

    #[test]
    fn quotes_windows_command_line_arguments_correctly() {
        assert_eq!(quote_windows_arg(r"C:\My Docs\test.txt"), r#""C:\My Docs\test.txt""#);
        // Trailing backslash inside quotes must be doubled so it does not escape closing quote!
        assert_eq!(quote_windows_arg(r"C:\My Dir\"), r#""C:\My Dir\\""#);
        // Embedded quote preceded by backslashes must double backslashes + escape the quote!
        assert_eq!(quote_windows_arg(r#"a\"b"#), r#""a\\\"b""#);
        assert_eq!(quote_windows_arg(r#"hello "world""#), r#""hello \"world\"""#);
    }

    #[test]
    fn resolves_pinned_webapp_lnk_and_url_custom_icons_instead_of_proxy_exe() {
        let _com = ComGuard::init_sta();
        assert!(is_browser_proxy_exe(Some(Path::new(
            r"C:\Program Files\Google\Chrome\Application\chrome_proxy.exe"
        ))));
        assert!(is_browser_proxy_exe(Some(Path::new(
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge_proxy.exe"
        ))));
        assert!(!is_browser_proxy_exe(Some(Path::new(
            r"C:\Program Files\Google\Chrome\Application\chrome.exe"
        ))));

        assert_eq!(
            extract_chromium_pwa_hint(
                Some(r#"--profile-directory="Profile 1" --app-id=aghbiahbpaijignceidepookljebhfak"#),
                None
            ),
            Some((
                "Profile 1".to_string(),
                "aghbiahbpaijignceidepookljebhfak".to_string()
            ))
        );
        assert_eq!(
            extract_chromium_pwa_hint(None, Some("chrome._crx_aghbiahbpaijignceidepookljebhfak")),
            Some((
                "Default".to_string(),
                "aghbiahbpaijignceidepookljebhfak".to_string()
            ))
        );
        // Reject path traversal & UNC coercion in PWA profile/app-id arguments!
        assert_eq!(
            extract_chromium_pwa_hint(
                Some(r#"--profile-directory=\\evil\share --app-id=aghbiahbpaijignceidepookljebhfak"#),
                None
            ),
            Some((
                "Default".to_string(),
                "aghbiahbpaijignceidepookljebhfak".to_string()
            ))
        );
        assert_eq!(
            extract_chromium_pwa_hint(Some(r#"--app-id=..\..\Windows\System32"#), None),
            None
        );

        let tmp_dir = std::env::temp_dir().join(format!(
            "deskpad_pwa_icon_test_{}",
            std::process::id()
        ));
        let _ = fs::create_dir_all(&tmp_dir);
        let custom_ico = tmp_dir.join("site_favicon.ico");
        let _ = fs::write(&custom_ico, b"\0\0\x01\0");
        let lnk_path = tmp_dir.join("SavedWebApp.lnk");
        let target_exe = PathBuf::from(r"C:\Windows\System32\notepad.exe");

        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                .expect("IShellLinkW create");
            let tgt_w = to_wide(target_exe.as_os_str());
            let ico_w = to_wide(custom_ico.as_os_str());
            link.SetPath(PCWSTR(tgt_w.as_ptr())).expect("SetPath");
            link.SetIconLocation(PCWSTR(ico_w.as_ptr()), 0)
                .expect("SetIconLocation");
            let persist: IPersistFile = link.cast().expect("IPersistFile");
            let lnk_w = to_wide(lnk_path.as_os_str());
            persist.Save(PCWSTR(lnk_w.as_ptr()), true).expect("Save lnk");
        }

        // 1. `.lnk` with custom `.ico` MUST preserve `FileIndex(custom_ico, 0)` instead of `TargetPath`!
        let resolved_lnk = resolve_pinned_icon_source(&lnk_path, Some(&target_exe), None);
        assert!(
            matches!(
                resolved_lnk,
                IconSource::FileIndex(ref p, 0)
                    if p.to_string_lossy().eq_ignore_ascii_case(&custom_ico.to_string_lossy())
            ),
            "Expected custom .lnk IconLocation to be preserved, got: {:?}",
            resolved_lnk
        );

        // 2. `.url` with `IconFile=` MUST preserve `FileIndex(custom_ico, 0)`!
        let url_path = tmp_dir.join("Bookmark.url");
        let _ = fs::write(
            &url_path,
            format!(
                "[InternetShortcut]\r\nURL=https://example.com/\r\nIconFile={}\r\nIconIndex=0\r\n",
                custom_ico.to_string_lossy()
            ),
        );
        let resolved_url = resolve_pinned_icon_source(&url_path, None, None);
        assert!(
            matches!(
                resolved_url,
                IconSource::FileIndex(ref p, 0)
                    if p.to_string_lossy().eq_ignore_ascii_case(&custom_ico.to_string_lossy())
            ),
            "Expected custom .url IconFile to be preserved, got: {:?}",
            resolved_url
        );

        // 3. Browser proxy target (`chrome_proxy.exe`) without custom icon MUST NOT fall back to `TargetPath(chrome_proxy.exe)`!
        let bare_lnk = tmp_dir.join("BareProxy.lnk");
        let fake_proxy = tmp_dir.join("chrome_proxy.exe");
        let _ = fs::write(&fake_proxy, b"MZ");
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                .expect("IShellLinkW create");
            let tgt_w = to_wide(fake_proxy.as_os_str());
            link.SetPath(PCWSTR(tgt_w.as_ptr())).expect("SetPath");
            let persist: IPersistFile = link.cast().expect("IPersistFile");
            let lnk_w = to_wide(bare_lnk.as_os_str());
            persist.Save(PCWSTR(lnk_w.as_ptr()), true).expect("Save bare lnk");
        }
        let resolved_proxy = resolve_pinned_icon_source(
            &bare_lnk,
            Some(&fake_proxy),
            Some("chrome._crx_nonexistenttestid1234567890"),
        );
        assert!(
            !matches!(resolved_proxy, IconSource::TargetPath(_)),
            "Must never fall back to icon-less chrome_proxy.exe TargetPath, got: {:?}",
            resolved_proxy
        );

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn issue1_9_utf16le_and_utf8_bom_url_shortcuts_parse_url_and_icon() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "deskpad_url_bom_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_dir);
        fs::create_dir_all(&tmp_dir).unwrap();

        let ico = tmp_dir.join("图标.ico");
        fs::write(&ico, b"\0\0\x01\0").unwrap();
        let body = format!(
            "[InternetShortcut]\r\nURL=https://example.com/\r\nIconFile={}\r\nIconIndex=0\r\n",
            ico.to_string_lossy()
        );

        let p_utf8 = tmp_dir.join("site_utf8.url");
        fs::write(&p_utf8, body.as_bytes()).unwrap();

        let p_utf8_bom = tmp_dir.join("site_utf8_bom.url");
        let mut b8 = vec![0xEF, 0xBB, 0xBF];
        b8.extend_from_slice(body.as_bytes());
        fs::write(&p_utf8_bom, &b8).unwrap();

        let p_utf16le = tmp_dir.join("site_utf16le.url");
        let mut b16 = vec![0xFF, 0xFE];
        for u in body.encode_utf16() {
            b16.extend_from_slice(&u.to_le_bytes());
        }
        fs::write(&p_utf16le, &b16).unwrap();

        let p_trunc = tmp_dir.join("site_trunc.url");
        fs::write(&p_trunc, [0xFFu8, 0xFE, 0x5B]).unwrap();

        for (label, p) in [
            ("utf8", &p_utf8),
            ("utf8_bom", &p_utf8_bom),
            ("utf16le_bom", &p_utf16le),
        ] {
            let (src, url) = inspect_url(p);
            assert_eq!(
                url.as_deref(),
                Some("https://example.com/"),
                "{label}: expected URL to parse"
            );
            assert!(
                matches!(
                    src,
                    IconSource::FileIndex(ref ip, 0)
                        if ip.to_string_lossy().eq_ignore_ascii_case(&ico.to_string_lossy())
                ),
                "{label}: expected custom icon FileIndex, got {:?}",
                src
            );
            let pinned_src = resolve_pinned_icon_source(p, None, None);
            assert!(
                matches!(pinned_src, IconSource::FileIndex(_, 0)),
                "{label}: resolve_pinned_icon_source failed: {:?}",
                pinned_src
            );
        }
        // Truncated UTF-16LE must not panic and must fall back cleanly
        let (_src, trunc_url) = inspect_url(&p_trunc);
        assert!(trunc_url.is_none());

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn qa07_same_name_different_target_url_shortcuts_both_kept() {
        let tmp_dir = std::env::temp_dir().join(format!(
            "deskpad_qa07_url_collision_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&tmp_dir);
        let d_user = tmp_dir.join("user");
        let d_pub = tmp_dir.join("public");
        let d_dup = tmp_dir.join("dup");
        fs::create_dir_all(&d_user).unwrap();
        fs::create_dir_all(&d_pub).unwrap();
        fs::create_dir_all(&d_dup).unwrap();

        fs::write(
            d_user.join("TwoDifferentSites.url"),
            "[InternetShortcut]\r\nURL=https://alpha.example.com/\r\n",
        )
        .unwrap();
        fs::write(
            d_pub.join("TwoDifferentSites.url"),
            "[InternetShortcut]\r\nURL=https://beta.example.com/\r\n",
        )
        .unwrap();
        // True duplicate pointing to the exact same URL as `d_user` MUST still deduplicate!
        fs::write(
            d_dup.join("TwoDifferentSites.url"),
            "[InternetShortcut]\r\nURL=https://alpha.example.com/\r\n",
        )
        .unwrap();

        let scanned = scan_shortcuts_in_dirs(&[d_user, d_pub, d_dup]);
        assert_eq!(
            scanned.len(),
            2,
            "same-named .url shortcuts pointing to different URLs must BOTH be scanned (got {:?})",
            scanned.iter().map(|s| (&s.id, &s.name)).collect::<Vec<_>>()
        );
        assert_ne!(
            scanned[0].id, scanned[1].id,
            "distinct-target shortcuts with the same filename must receive distinct IDs"
        );

        let _ = fs::remove_dir_all(&tmp_dir);
    }

    #[test]
    fn unc_detector_blocks_standard_and_mixed_slash_network_prefixes() {
        assert!(is_unc_or_network_path(Path::new(r"\\attacker\share\app.exe")));
        assert!(is_unc_or_network_path(Path::new("//attacker/share/app.exe")));
        assert!(is_unc_or_network_path(Path::new(r"\/attacker\share\app.exe")));
        assert!(is_unc_or_network_path(Path::new(r"/\attacker/share/app.exe")));
        assert!(!is_unc_or_network_path(Path::new(r"C:\Program Files\App\app.exe")));
        assert!(!is_unc_or_network_path(Path::new(r"\Windows\notepad.exe")));
    }
}
