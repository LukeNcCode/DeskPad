use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Deserialize;
use windows::core::{PCWSTR, w};
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_NO_PROXY, WINHTTP_ADDREQ_FLAG_ADD,
    WINHTTP_ADDREQ_FLAG_REPLACE, WINHTTP_FLAG_SECURE, WINHTTP_OPEN_REQUEST_FLAGS,
    WINHTTP_OPTION_REDIRECT_POLICY, WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP,
    WINHTTP_QUERY_CONTENT_LENGTH, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetOption, WinHttpSetTimeouts,
};
use windows::Win32::Storage::FileSystem::{
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, SW_SHOWNORMAL, WM_APP};

use crate::win32_util;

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
    /// Timestamp of the last completed release metadata fetch (used to avoid installing stale
    /// intermediate versions when the user clicks "立即更新" hours after an earlier check!).
    pub checked_at: Option<Instant>,
}

impl Default for UpdateSnapshot {
    fn default() -> Self {
        Self {
            phase: UpdatePhase::Idle,
            preferred_prefix: None,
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
    update_phase_with_time(notify_hwnd, phase, preferred_prefix, false);
}

fn update_phase_with_time(
    notify_hwnd: HWND,
    phase: UpdatePhase,
    preferred_prefix: Option<String>,
    mark_checked_now: bool,
) {
    if let Ok(mut g) = state_cell().lock() {
        g.phase = phase;
        if let Some(pref) = preferred_prefix {
            g.preferred_prefix = Some(pref);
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

/// Removes leftover `.part` or old downloaded installers from `%LOCALAPPDATA%\DeskPad\Updates\`.
pub fn cleanup_old_installers() {
    let dir = updates_dir();
    if win32_util::is_reparse_point(&dir) {
        return;
    }
    let Ok(rd) = fs::read_dir(&dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        if win32_util::is_reparse_point(&p) || p.is_dir() {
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

fn updates_dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("DeskPad")
        .join("Updates")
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
        let hwnd = HWND(raw_hwnd as *mut _);
        match fetch_latest_release() {
            Ok((rel, node_name, prefix)) => {
                if is_newer_version(CURRENT_VERSION, &rel.version) {
                    crate::logger::log_info(
                        "updater",
                        &format!(
                            "update available: v{} -> v{} via {} ({} bytes)",
                            CURRENT_VERSION, rel.version, node_name, rel.size_bytes
                        ),
                    );
                    update_phase_with_time(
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
                        true,
                    );
                } else if !silent {
                    update_phase_with_time(hwnd, UpdatePhase::UpToDate, Some(prefix), true);
                } else {
                    // Silent check found we are up-to-date: leave UI clean or confirm up-to-date
                    if let Ok(mut g) = state_cell().lock() {
                        if matches!(g.phase, UpdatePhase::Idle | UpdatePhase::Checking) {
                            g.phase = UpdatePhase::UpToDate;
                        }
                        g.preferred_prefix = Some(prefix);
                        g.checked_at = Some(Instant::now());
                    }
                    notify(hwnd);
                }
            }
            Err(err) => {
                crate::logger::log_warn(
                    "updater",
                    &format!("update check failed (silent={}): {}", silent, err),
                );
                if !silent {
                    update_phase(hwnd, UpdatePhase::Error(err), None);
                }
            }
        }
        IN_FLIGHT.store(false, Ordering::SeqCst);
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
            update_phase(
                notify_hwnd,
                UpdatePhase::Installing {
                    version: version.clone(),
                },
                None,
            );
            if !launch_installer(&installer_path, &sha256) {
                update_phase(
                    notify_hwnd,
                    UpdatePhase::Error("安装包完整性校验或启动失败，请重试".to_string()),
                    None,
                );
            }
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
                let hwnd = HWND(raw_hwnd as *mut _);
                // Re-check live releases before launching a cached older `.exe` so we jump straight to latest!
                if let Ok((fresh, _node, fresh_pref)) = fetch_latest_release() {
                    if is_newer_version(&version, &fresh.version) {
                        run_download_and_launch(
                            hwnd,
                            &fresh.version,
                            &fresh.download_url,
                            &fresh.asset_name,
                            fresh.size_bytes,
                            fresh.sha256.as_deref(),
                            Some(fresh_pref.as_str()),
                        );
                        IN_FLIGHT.store(false, Ordering::SeqCst);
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
                    if !launch_installer(&installer_path, &sha256) {
                        update_phase(
                            hwnd,
                            UpdatePhase::Error("安装包完整性校验或启动失败，请重试".to_string()),
                            None,
                        );
                    }
                } else if let Ok((fresh, _node, fresh_pref)) = fetch_latest_release() {
                    run_download_and_launch(
                        hwnd,
                        &fresh.version,
                        &fresh.download_url,
                        &fresh.asset_name,
                        fresh.size_bytes,
                        fresh.sha256.as_deref(),
                        Some(fresh_pref.as_str()).or(preferred.as_deref()),
                    );
                } else {
                    update_phase(
                        hwnd,
                        UpdatePhase::Error("安装包已失效，请重新检查更新".to_string()),
                        None,
                    );
                }
                IN_FLIGHT.store(false, Ordering::SeqCst);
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
            let raw_hwnd = notify_hwnd.0 as isize;
            std::thread::spawn(move || {
                let hwnd = HWND(raw_hwnd as *mut _);
                if check_is_stale {
                    update_phase(hwnd, UpdatePhase::Checking, None);
                    if let Ok((fresh, _node, fresh_pref)) = fetch_latest_release() {
                        if is_newer_version(&version, &fresh.version) {
                            version = fresh.version;
                            download_url = fresh.download_url;
                            asset_name = fresh.asset_name;
                            size_bytes = fresh.size_bytes;
                            sha256 = fresh.sha256;
                            preferred = Some(fresh_pref);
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
                );
                IN_FLIGHT.store(false, Ordering::SeqCst);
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
) {
    match download_installer_with_mirrors(
        hwnd,
        version,
        download_url,
        asset_name,
        size_bytes,
        expected_sha256,
        preferred,
    ) {
        Ok((installer_path, verified_sha256)) => {
            crate::logger::log_info(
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
            if !launch_installer(&installer_path, &verified_sha256) {
                crate::logger::log_warn(
                    "updater",
                    &format!("installer launch cancelled or failed for v{}", version),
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
        }
        Err(err) => {
            crate::logger::log_error(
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

/// Strictly validates that a download URL points over HTTPS to the official DeskPad GitHub
/// Releases path (defeating mirror URL injection & `http://` downgrade attacks).
fn is_trusted_release_download_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    let expected_prefix = format!(
        "https://github.com/{}/releases/download/",
        GITHUB_REPO.to_ascii_lowercase()
    );
    lower.starts_with(&expected_prefix)
        && !lower.contains("..")
        && !lower.contains('@')
        && !lower.contains('\\')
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
    for line in body.lines() {
        let lower = line.to_ascii_lowercase();
        if lower.contains("sha256") || lower.contains(&asset_lower) {
            for token in line.split(|c: char| c.is_whitespace() || matches!(c, '`' | '|' | ',' | ';')) {
                if let Some(h) = parse_sha256_token(token) {
                    return Some(h);
                }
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

fn extract_release_info(parsed: &GhReleaseJson) -> Result<ReleaseInfo, String> {
    if parsed.draft || parsed.prerelease {
        return Err("暂无正式版发布".to_string());
    }
    let version = parsed
        .tag_name
        .trim()
        .trim_start_matches(['v', 'V'])
        .to_string();
    if parse_semver(&version).is_none() {
        return Err("无法解析最新版本号".to_string());
    }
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

/// Anti-hijack release selection across GitHub Direct + China mirrors:
/// 1. When **GitHub Direct** (`prefix == ""`) responds, it is the single source of truth — an
///    untrusted mirror can NEVER override GitHub Direct by returning a fake higher version!
///    A China mirror is still selected as the preferred download node if it agrees on the exact
///    `(version, download_url, size_bytes)`.
/// 2. When GitHub Direct is unreachable (e.g. mainland China without VPN) and 2+ mirrors respond,
///    require independent mirror quorum (`>= 2` mirrors agreeing on exact `(version, download_url,
///    size_bytes)`) so a single compromised mirror cannot hijack updates with a fake semver.
fn select_highest_release(
    candidates: Vec<(ReleaseInfo, String, String, usize)>,
) -> Option<(ReleaseInfo, String, String)> {
    let valid: Vec<(ReleaseInfo, String, String, usize)> = candidates
        .into_iter()
        .filter(|(info, _, _, _)| {
            parse_semver(&info.version).is_some()
                && is_trusted_release_download_url(&info.download_url)
        })
        .collect();
    if valid.is_empty() {
        return None;
    }

    // 1. Authoritative GitHub Direct path (immune to mirror version spoofing!)
    if let Some((direct_info, direct_node, direct_pref, _)) =
        valid.iter().find(|(_, _, pref, _)| pref.is_empty())
    {
        // Prefer the fastest China acceleration mirror that agrees exactly with GitHub Direct
        let matching_mirror = valid
            .iter()
            .filter(|(info, _, pref, _)| {
                !pref.is_empty()
                    && info.version == direct_info.version
                    && info.download_url == direct_info.download_url
                    && info.size_bytes == direct_info.size_bytes
            })
            .min_by_key(|(_, _, _, idx)| *idx);
        if let Some((_, m_node, m_pref, _)) = matching_mirror {
            return Some((direct_info.clone(), m_node.clone(), m_pref.clone()));
        }
        return Some((direct_info.clone(), direct_node.clone(), direct_pref.clone()));
    }

    // 2. GitHub Direct unreachable: require quorum (>= 2 mirrors agree) when multiple mirrors answered
    let mut best_quorum: Option<((u32, u32, u32), usize, ReleaseInfo, String, String)> = None;
    for (info, node, pref, idx) in &valid {
        let agree_count = valid
            .iter()
            .filter(|(other, _, _, _)| {
                other.version == info.version
                    && other.download_url == info.download_url
                    && other.size_bytes == info.size_bytes
            })
            .count();
        if agree_count >= 2 {
            if let Some(sv) = parse_semver(&info.version) {
                let take = best_quorum
                    .as_ref()
                    .map(|(bsv, bidx, _, _, _)| sv > *bsv || (sv == *bsv && *idx < *bidx))
                    .unwrap_or(true);
                if take {
                    best_quorum = Some((sv, *idx, info.clone(), node.clone(), pref.clone()));
                }
            }
        }
    }
    if let Some((_, _, info, node, pref)) = best_quorum {
        return Some((info, node, pref));
    }

    // Only allow a lone single-mirror response if literally only 1 mirror answered (no disagreement)
    if valid.len() == 1 {
        let (info, node, pref, _) = valid.into_iter().next().unwrap();
        return Some((info, node, pref));
    }
    None
}

enum NodeProbeOutcome {
    Found(ReleaseInfo, String, String, usize),
    HttpError(u32),
    NetworkError,
}

fn fetch_latest_release() -> Result<(ReleaseInfo, String, String), String> {
    // Unique cache-busting timestamp defeats Cloudflare / EdgeOne / gh-proxy stale edge caches!
    let ts = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let list_api_url = format!(
        "https://api.github.com/repos/{}/releases?per_page=10&_t={}",
        GITHUB_REPO, ts
    );
    let latest_api_url = format!(
        "https://api.github.com/repos/{}/releases/latest?_t={}",
        GITHUB_REPO, ts
    );

    // Query ALL acceleration nodes + GitHub Direct IN PARALLEL and pick the strictly highest semver
    // across all responses (typically finishes in 0.5-2.0s and guarantees 1-hop jump to latest!).
    let (tx, rx) = mpsc::channel::<NodeProbeOutcome>();
    let total_nodes = API_MIRROR_NODES.len();
    for (idx, &(node_name, prefix)) in API_MIRROR_NODES.iter().enumerate() {
        let tx = tx.clone();
        let list_url = build_mirrored_url(prefix, &list_api_url);
        let latest_url = build_mirrored_url(prefix, &latest_api_url);
        std::thread::spawn(move || {
            let outcome = match winhttp_get_text(&list_url, 4500) {
                Ok((200, body)) => match parse_release_json(&body) {
                    Ok(info) => {
                        NodeProbeOutcome::Found(info, node_name.to_string(), prefix.to_string(), idx)
                    }
                    Err(_) => match winhttp_get_text(&latest_url, 3500) {
                        Ok((200, body2)) => match parse_release_json(&body2) {
                            Ok(info) => NodeProbeOutcome::Found(
                                info,
                                node_name.to_string(),
                                prefix.to_string(),
                                idx,
                            ),
                            Err(_) => NodeProbeOutcome::NetworkError,
                        },
                        Ok((code, _)) => NodeProbeOutcome::HttpError(code),
                        Err(()) => NodeProbeOutcome::NetworkError,
                    },
                },
                Ok((code, _)) => match winhttp_get_text(&latest_url, 3500) {
                    Ok((200, body2)) => match parse_release_json(&body2) {
                        Ok(info) => NodeProbeOutcome::Found(
                            info,
                            node_name.to_string(),
                            prefix.to_string(),
                            idx,
                        ),
                        Err(_) => NodeProbeOutcome::HttpError(code),
                    },
                    Ok((code2, _)) => NodeProbeOutcome::HttpError(code2),
                    Err(()) => NodeProbeOutcome::HttpError(code),
                },
                Err(()) => NodeProbeOutcome::NetworkError,
            };
            let _ = tx.send(outcome);
        });
    }
    drop(tx);

    let deadline = Instant::now() + Duration::from_millis(5500);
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

fn build_download_node_order(preferred_prefix: Option<&str>) -> Vec<(&'static str, &'static str)> {
    let mut nodes: Vec<(&'static str, &'static str)> = DOWNLOAD_MIRROR_NODES.to_vec();
    if let Some(pref) = preferred_prefix {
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
    asset_name: &str,
    expected_size: u64,
    expected_sha256: Option<&str>,
    preferred_prefix: Option<&str>,
) -> Result<(PathBuf, String), String> {
    if !is_trusted_release_download_url(raw_download_url) {
        return Err("更新下载地址未通过安全校验".to_string());
    }
    let dir = updates_dir();
    let _ = fs::create_dir_all(&dir);
    if win32_util::is_reparse_point(&dir) {
        return Err("更新缓存目录异常（符号链接）".to_string());
    }
    let safe_name: String = asset_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    let final_name = if safe_name.to_ascii_lowercase().starts_with("deskpad-setup-")
        && safe_name.to_ascii_lowercase().ends_with(".exe")
        && !safe_name.contains("..")
    {
        safe_name
    } else {
        format!("DeskPad-Setup-{}.exe", version)
    };
    let final_path = dir.join(&final_name);
    let part_path = dir.join(format!("{}.{}.part", final_name, std::process::id()));

    let nodes = build_download_node_order(preferred_prefix);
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
            expected_sha256,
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
            if win32_util::is_reparse_point(&final_path) {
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

fn verify_pe_and_sha256_file(path: &Path, expected_sha256: &str) -> bool {
    if win32_util::is_reparse_point(path) {
        return false;
    }
    if let Some(parent) = path.parent() {
        if win32_util::is_reparse_point(parent) {
            return false;
        }
    }
    let Ok(mut f) = File::open(path) else {
        return false;
    };
    let Ok(meta) = f.metadata() else {
        return false;
    };
    let len = meta.len();
    if !(MIN_INSTALLER_SIZE..=MAX_INSTALLER_SIZE).contains(&len) {
        return false;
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
            Err(_) => return false,
        }
    }
    if !is_valid_pe_header(&header) {
        return false;
    }
    hasher.finalize_hex().eq_ignore_ascii_case(expected_sha256)
}

fn is_valid_pe_header(head: &[u8]) -> bool {
    if head.len() < 64 || &head[0..2] != b"MZ" {
        return false;
    }
    let pe_off = u32::from_le_bytes([head[60], head[61], head[62], head[63]]) as usize;
    pe_off >= 64 && pe_off + 4 <= head.len() && &head[pe_off..pe_off + 4] == b"PE\0\0"
}

fn launch_installer(installer_path: &Path, expected_sha256: &str) -> bool {
    // Re-verify PE structure and SHA-256 right before execution to defeat local TOCTOU tampering!
    if !verify_pe_and_sha256_file(installer_path, expected_sha256) {
        return false;
    }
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
    unsafe {
        let hinst = ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(file_w.as_ptr()),
            PCWSTR(params_w.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        hinst.0 as usize > 32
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
            timeout_ms.max(15_000),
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

fn winhttp_get_text(url: &str, timeout_ms: i32) -> Result<(u32, String), ()> {
    // Try Windows automatic system proxy first (honors Clash / VPN), falling back to direct if needed
    let (_s, _c, req, status, _) =
        open_winhttp_request(url, timeout_ms, "application/vnd.github+json", true)
            .or_else(|_| open_winhttp_request(url, timeout_ms, "application/vnd.github+json", false))?;

    let mut body = Vec::with_capacity(8192);
    let mut chunk = [0u8; 8192];
    unsafe {
        loop {
            let mut avail: u32 = 0;
            if WinHttpQueryDataAvailable(req.0, &mut avail).is_err() || avail == 0 {
                break;
            }
            let want = (avail as usize).min(chunk.len()) as u32;
            let mut got: u32 = 0;
            if WinHttpReadData(req.0, chunk.as_mut_ptr() as *mut _, want, &mut got).is_err()
                || got == 0
            {
                break;
            }
            body.extend_from_slice(&chunk[..got as usize]);
            if body.len() > 2 * 1024 * 1024 {
                break;
            }
        }
    }
    Ok((status, String::from_utf8_lossy(&body).into_owned()))
}

fn winhttp_download_pe_file<F: FnMut(u64, u64)>(
    url: &str,
    dest_path: &Path,
    expected_size: u64,
    expected_sha256: Option<&str>,
    mut on_progress: F,
) -> Result<String, ()> {
    let (_s, _c, req, status, resp_len) =
        open_winhttp_request(url, 8000, "application/octet-stream", true)
            .or_else(|_| open_winhttp_request(url, 8000, "application/octet-stream", false))?;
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
    if expected_size > 0 && written != expected_size {
        return Err(());
    }
    let actual_sha = hasher.finalize_hex();
    if let Some(exp) = expected_sha256 {
        if !actual_sha.eq_ignore_ascii_case(exp) {
            return Err(());
        }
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

        let order = build_download_node_order(Some("https://gh-proxy.org/"));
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

        let mk = |ver: &str| ReleaseInfo {
            version: ver.to_string(),
            asset_name: format!("DeskPad-Setup-{ver}.exe"),
            download_url: format!("https://github.com/LukeNcCode/DeskPad/releases/download/v{ver}/DeskPad-Setup-{ver}.exe"),
            size_bytes: 3_190_000,
            sha256: None,
        };
        // Rogue mirror 0 returns fake v9.9.9, direct (idx 4) returns real v4.9.3, mirror 2 agrees on v4.9.3
        // -> MUST trust GitHub Direct (v4.9.3), reject rogue v9.9.9, and prefer agreeing China mirror 2!
        let picked = select_highest_release(vec![
            (mk("9.9.9"), "GH-Proxy 加速".into(), "https://gh-proxy.com/".into(), 0),
            (mk("4.9.1"), "GH-Proxy 备用".into(), "https://gh-proxy.org/".into(), 1),
            (mk("4.9.3"), "GitHub 直连".into(), "".into(), 4),
            (mk("4.9.3"), "GH-Proxy 香港".into(), "https://hk.gh-proxy.com/".into(), 2),
        ])
        .expect("must select authoritative release");
        assert_eq!(picked.0.version, "4.9.3");
        assert_eq!(picked.1, "GH-Proxy 香港");

        // Without GitHub Direct: rogue lone mirror v9.9.9 MUST lose to quorum of 2 mirrors agreeing on v4.9.3!
        let quorum = select_highest_release(vec![
            (mk("9.9.9"), "GH-Proxy 加速".into(), "https://gh-proxy.com/".into(), 0),
            (mk("4.9.3"), "GH-Proxy 备用".into(), "https://gh-proxy.org/".into(), 1),
            (mk("4.9.3"), "GH-Proxy 香港".into(), "https://hk.gh-proxy.com/".into(), 2),
        ])
        .expect("must pick quorum release");
        assert_eq!(quorum.0.version, "4.9.3");
    }
}
