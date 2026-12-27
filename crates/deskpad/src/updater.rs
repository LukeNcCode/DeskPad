use std::fs::{self, File};
use std::io::Write;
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
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, SW_SHOWNORMAL, WM_APP};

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
    let Ok(rd) = fs::read_dir(&dir) else {
        return;
    };
    for entry in rd.flatten() {
        let p = entry.path();
        let name = p
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if name.ends_with(".part") || (name.starts_with("deskpad-setup-") && name.ends_with(".exe")) {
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
                    update_phase_with_time(
                        hwnd,
                        UpdatePhase::Available {
                            version: rel.version,
                            download_url: rel.download_url,
                            asset_name: rel.asset_name,
                            size_bytes: rel.size_bytes,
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
        } if installer_path.exists() && !check_is_stale => {
            update_phase(
                notify_hwnd,
                UpdatePhase::Installing {
                    version: version.clone(),
                },
                None,
            );
            if !launch_installer(&installer_path) {
                update_phase(
                    notify_hwnd,
                    UpdatePhase::Error("启动安装程序失败，请重试".to_string()),
                    None,
                );
            }
            return;
        }
        UpdatePhase::ReadyToInstall {
            version,
            installer_path,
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
                    if !launch_installer(&installer_path) {
                        update_phase(
                            hwnd,
                            UpdatePhase::Error("启动安装程序失败，请重试".to_string()),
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
                // If cached Available metadata is >15s old, do a fast parallel refresh so clicking
                // "立即更新" jumps straight to the newest published version in a single install!
                if check_is_stale {
                    update_phase(hwnd, UpdatePhase::Checking, None);
                    if let Ok((fresh, _node, fresh_pref)) = fetch_latest_release() {
                        if is_newer_version(&version, &fresh.version) {
                            version = fresh.version;
                            download_url = fresh.download_url;
                            asset_name = fresh.asset_name;
                            size_bytes = fresh.size_bytes;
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
    preferred: Option<&str>,
) {
    match download_installer_with_mirrors(
        hwnd,
        version,
        download_url,
        asset_name,
        size_bytes,
        preferred,
    ) {
        Ok(installer_path) => {
            update_phase_with_time(
                hwnd,
                UpdatePhase::Installing {
                    version: version.to_string(),
                },
                None,
                true,
            );
            if !launch_installer(&installer_path) {
                update_phase(
                    hwnd,
                    UpdatePhase::ReadyToInstall {
                        version: version.to_string(),
                        installer_path,
                    },
                    None,
                );
            }
        }
        Err(err) => {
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
    if asset.browser_download_url.is_empty() {
        return Err("最新发布缺少下载地址".to_string());
    }
    Ok(ReleaseInfo {
        version,
        asset_name: asset.name.clone(),
        download_url: asset.browser_download_url.clone(),
        size_bytes: asset.size,
    })
}

/// Parses either a single GitHub Release JSON object (`/releases/latest`) OR an array of releases
/// (`/releases?per_page=10`), always returning the strictly highest non-draft, non-prerelease
/// semver release that carries an `.exe` setup installer.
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

/// Picks the strictly highest semver release across all responding mirror/direct nodes, so a stale
/// CDN edge cache (e.g. returning `v4.9.0` while `v4.9.2` is live) can NEVER force step-by-step
/// upgrades! Ties break by preferring earlier `node_idx` (China acceleration nodes first).
fn select_highest_release(
    candidates: Vec<(ReleaseInfo, String, String, usize)>,
) -> Option<(ReleaseInfo, String, String)> {
    candidates
        .into_iter()
        .filter_map(|(info, node, pref, idx)| {
            let sv = parse_semver(&info.version)?;
            Some((sv, idx, info, node, pref))
        })
        .max_by(|a, b| a.0.cmp(&b.0).then_with(|| b.1.cmp(&a.1)))
        .map(|(_, _, info, node, pref)| (info, node, pref))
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
    preferred_prefix: Option<&str>,
) -> Result<PathBuf, String> {
    let dir = updates_dir();
    let _ = fs::create_dir_all(&dir);
    let safe_name: String = asset_name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    let final_name = if safe_name.to_ascii_lowercase().ends_with(".exe") {
        safe_name
    } else {
        format!("DeskPad-Setup-{}.exe", version)
    };
    let final_path = dir.join(&final_name);
    let part_path = dir.join(format!("{}.part", final_name));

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
        if winhttp_download_pe_file(
            &url,
            &part_path,
            expected_size,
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
        )
        .is_ok()
        {
            let _ = fs::remove_file(&final_path);
            if fs::rename(&part_path, &final_path).is_ok() {
                return Ok(final_path);
            }
        }
        let _ = fs::remove_file(&part_path);
    }

    Err("所有加速节点下载失败，请稍后重试".to_string())
}

fn launch_installer(installer_path: &Path) -> bool {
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
    Some((major, minor, patch))
}

pub fn is_newer_version(current: &str, remote: &str) -> bool {
    match (parse_semver(current), parse_semver(remote)) {
        (Some(c), Some(r)) => r > c,
        _ => false,
    }
}

fn parse_http_url(url: &str) -> Option<(bool, String, u16, String)> {
    let (secure, rest) = if let Some(r) = url.strip_prefix("https://") {
        (true, r)
    } else if let Some(r) = url.strip_prefix("http://") {
        (false, r)
    } else {
        return None;
    };
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], rest[idx..].to_string()),
        None => (rest, "/".to_string()),
    };
    if authority.is_empty() {
        return None;
    }
    let default_port = if secure { 443 } else { 80 };
    let (host, port) = match authority.rfind(':') {
        Some(idx) if !authority[idx + 1..].is_empty() => {
            if let Ok(p) = authority[idx + 1..].parse::<u16>() {
                (authority[..idx].to_string(), p)
            } else {
                (authority.to_string(), default_port)
            }
        }
        _ => (authority.to_string(), default_port),
    };
    if host.is_empty() {
        return None;
    }
    Some((secure, host, port, path))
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
    mut on_progress: F,
) -> Result<(), ()> {
    let (_s, _c, req, status, resp_len) =
        open_winhttp_request(url, 8000, "application/octet-stream", true)
            .or_else(|_| open_winhttp_request(url, 8000, "application/octet-stream", false))?;
    if status != 200 {
        return Err(());
    }

    let total = if resp_len > 0 { resp_len } else { expected_size };
    let mut file = File::create(dest_path).map_err(|_| ())?;
    let mut buf = [0u8; 32 * 1024];
    let mut written: u64 = 0;
    let mut header_checked = false;
    let mut header_buf = [0u8; 2];
    let mut header_fill = 0usize;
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

            // Verify genuine Windows PE executable magic (`MZ`) immediately so broken mirror HTML
            // error pages fail over instantaneously to the next China acceleration node!
            if !header_checked {
                let need = 2 - header_fill;
                let take = need.min(slice.len());
                header_buf[header_fill..header_fill + take].copy_from_slice(&slice[..take]);
                header_fill += take;
                if header_fill >= 2 {
                    header_checked = true;
                    if &header_buf != b"MZ" {
                        return Err(());
                    }
                }
            }

            file.write_all(slice).map_err(|_| ())?;
            written += got as u64;
            if last_cb.elapsed() >= Duration::from_millis(120) {
                last_cb = Instant::now();
                on_progress(written, total);
            }
        }
    }

    file.flush().map_err(|_| ())?;
    on_progress(written, total);

    // Sanity check: valid DeskPad Inno Setup installer is always >= 512 KB, and matches expected size if known
    if !header_checked || written < 512 * 1024 {
        return Err(());
    }
    if expected_size > 0 && written != expected_size {
        return Err(());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_compares_semver_tags_accurately() {
        assert_eq!(parse_semver("4.7.6"), Some((4, 7, 6)));
        assert_eq!(parse_semver("v4.8.0"), Some((4, 8, 0)));
        assert_eq!(parse_semver("V5.0.1-rc.1"), Some((5, 0, 1)));
        assert_eq!(parse_semver("not-a-version"), None);

        assert!(is_newer_version("4.7.6", "v4.7.7"));
        assert!(is_newer_version("4.7.6", "4.8.0"));
        assert!(is_newer_version("4.7.6", "5.0.0"));
        assert!(!is_newer_version("4.7.6", "v4.7.6"));
        assert!(!is_newer_version("4.7.6", "v4.7.5"));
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
                    "size": 2450000
                }
            ]
        }"#;
        let info = parse_release_json(json).expect("valid release JSON must parse");
        assert_eq!(info.version, "4.8.0");
        assert_eq!(info.asset_name, "DeskPad-Setup-4.8.0.exe");
        assert_eq!(info.size_bytes, 2_450_000);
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
    fn parses_http_urls_cleanly() {
        assert_eq!(
            parse_http_url("https://gh-proxy.com/https://api.github.com/repos/a/b/releases/latest"),
            Some((
                true,
                "gh-proxy.com".to_string(),
                443,
                "/https://api.github.com/repos/a/b/releases/latest".to_string()
            ))
        );
        assert_eq!(
            parse_http_url("http://127.0.0.1:7897/test"),
            Some((false, "127.0.0.1".to_string(), 7897, "/test".to_string()))
        );
    }

    #[test]
    fn parses_releases_array_and_picks_strictly_highest_release_over_stale_mirrors() {
        let list_json = r#"[
            {
                "tag_name": "v5.0.0",
                "draft": true,
                "prerelease": false,
                "assets": [{"name": "DeskPad-Setup-5.0.0.exe", "browser_download_url": "https://example.com/5.0.0.exe", "size": 3000000}]
            },
            {
                "tag_name": "v4.9.5-beta.1",
                "draft": false,
                "prerelease": true,
                "assets": [{"name": "DeskPad-Setup-4.9.5.exe", "browser_download_url": "https://example.com/4.9.5.exe", "size": 3000000}]
            },
            {
                "tag_name": "v4.9.1",
                "draft": false,
                "prerelease": false,
                "assets": [{"name": "DeskPad-Setup-4.9.1.exe", "browser_download_url": "https://example.com/4.9.1.exe", "size": 3189783}]
            },
            {
                "tag_name": "v4.9.3",
                "draft": false,
                "prerelease": false,
                "assets": [{"name": "DeskPad-Setup-4.9.3.exe", "browser_download_url": "https://example.com/4.9.3.exe", "size": 3192000}]
            },
            {
                "tag_name": "v4.9.2",
                "draft": false,
                "prerelease": false,
                "assets": [{"name": "DeskPad-Setup-4.9.2.exe", "browser_download_url": "https://example.com/4.9.2.exe", "size": 3190944}]
            }
        ]"#;
        let highest = parse_release_json(list_json).expect("releases array must pick highest stable release");
        assert_eq!(highest.version, "4.9.3");

        let mk = |ver: &str| ReleaseInfo {
            version: ver.to_string(),
            asset_name: format!("DeskPad-Setup-{ver}.exe"),
            download_url: format!("https://github.com/LukeNcCode/DeskPad/releases/download/v{ver}/DeskPad-Setup-{ver}.exe"),
            size_bytes: 3_190_000,
        };
        // Stale mirror 0 returns 4.9.0, stale mirror 1 returns 4.9.1, fresh mirror 2 & direct return 4.9.3
        // -> must jump straight to 4.9.3 AND prefer fast China mirror 2 over direct on tie!
        let picked = select_highest_release(vec![
            (mk("4.9.0"), "GH-Proxy 加速".into(), "https://gh-proxy.com/".into(), 0),
            (mk("4.9.1"), "GH-Proxy 备用".into(), "https://gh-proxy.org/".into(), 1),
            (mk("4.9.3"), "GitHub 直连".into(), "".into(), 4),
            (mk("4.9.3"), "GH-Proxy 香港".into(), "https://hk.gh-proxy.com/".into(), 2),
        ])
        .expect("must select a release");
        assert_eq!(picked.0.version, "4.9.3");
        assert_eq!(picked.1, "GH-Proxy 香港");
    }
}
