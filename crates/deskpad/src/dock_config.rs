use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows::core::{GUID, Interface, PCWSTR};
use windows::Win32::Foundation::MAX_PATH;
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ,
};
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, PROPERTYKEY};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

/// `System.AppUserModel.ID` (`{9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}`, pid 5) —
/// the native Windows 11 Taskbar identity binding `.lnk` shortcuts, PWAs, UWP/MSIX apps,
/// and launcher-spawned runtime windows (e.g. Douyin / Discord / Electron / Chrome apps).
pub const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3),
    pid: 5,
};

static SEP_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PinnedDockApp {
    /// Lowercase resolved executable path (used for matching running windows), shortcut path,
    /// or `"sep:<id>"` for a user-added vertical category divider.
    pub match_key: String,
    pub name: String,
    /// Path to launch (.lnk, .exe, or folder), or empty for a custom divider.
    pub launch_path: PathBuf,
    /// Optional resolved executable path for crisp icon matching.
    #[serde(default)]
    pub target_exe: Option<PathBuf>,
    /// Optional lowercase Windows `AppUserModelID` read from `.lnk` `IPropertyStore` for
    /// authentic Win11 Taskbar deduplication (PWAs, MSIX, Squirrel/Electron, launcher apps).
    #[serde(default)]
    pub aumid: Option<String>,
    /// True when this pinned slot is a user-added vertical category divider (`|`).
    #[serde(default)]
    pub is_separator: bool,
}

impl PinnedDockApp {
    pub fn is_divider(&self) -> bool {
        self.is_separator || self.match_key.starts_with("sep:")
    }

    pub fn new_divider() -> Self {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let seq = SEP_SEQ.fetch_add(1, Ordering::Relaxed);
        Self {
            match_key: format!("sep:{}-{}", ts, seq),
            name: "分类竖条".to_string(),
            launch_path: PathBuf::new(),
            target_exe: None,
            aumid: None,
            is_separator: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HotCornerAction {
    Off,
    Launchpad,
    Spotlight,
    ShowDesktop,
    TaskView,
    LockScreen,
}

impl Default for HotCornerAction {
    fn default() -> Self {
        HotCornerAction::Off
    }
}

impl HotCornerAction {
    pub fn label(self) -> &'static str {
        match self {
            HotCornerAction::Off => "关闭",
            HotCornerAction::Launchpad => "启动台",
            HotCornerAction::Spotlight => "Spotlight",
            HotCornerAction::ShowDesktop => "显示桌面",
            HotCornerAction::TaskView => "任务视图",
            HotCornerAction::LockScreen => "锁定屏幕",
        }
    }

    pub fn next(self) -> Self {
        match self {
            HotCornerAction::Off => HotCornerAction::Launchpad,
            HotCornerAction::Launchpad => HotCornerAction::Spotlight,
            HotCornerAction::Spotlight => HotCornerAction::ShowDesktop,
            HotCornerAction::ShowDesktop => HotCornerAction::TaskView,
            HotCornerAction::TaskView => HotCornerAction::LockScreen,
            HotCornerAction::LockScreen => HotCornerAction::Off,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct HotCornersConfig {
    #[serde(default)]
    pub top_left: HotCornerAction,
    #[serde(default)]
    pub top_right: HotCornerAction,
    #[serde(default)]
    pub bottom_left: HotCornerAction,
    #[serde(default)]
    pub bottom_right: HotCornerAction,
}

impl HotCornersConfig {
    pub fn any_enabled(&self) -> bool {
        self.top_left != HotCornerAction::Off
            || self.top_right != HotCornerAction::Off
            || self.bottom_left != HotCornerAction::Off
            || self.bottom_right != HotCornerAction::Off
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    /// Adapts TopBar ink/glass to top-edge wallpaper/window brightness and panels to Windows theme.
    Auto,
    Dark,
    Light,
}

impl Default for ThemeMode {
    fn default() -> Self {
        ThemeMode::Auto
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DockConfig {
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub hide_native_taskbar: bool,
    #[serde(default = "default_true")]
    pub auto_hide: bool,
    /// Keep the Liquid Glass Dock permanently visible whenever the user is on the Desktop.
    #[serde(default = "default_true")]
    pub dock_always_on_desktop: bool,
    /// Bind standalone Windows key to open DeskPad Launchpad and suppress Windows Start Menu.
    #[serde(default = "default_true")]
    pub win_key_launchpad: bool,
    /// Enable macOS-style real-time transparent Top Menu Bar (moves status/tray/power/clock to top,
    /// keeping the bottom Liquid Glass Dock as a pure app dock).
    #[serde(default = "default_true")]
    pub top_bar_enabled: bool,
    /// Authentic macOS behavior: auto-hide Top Menu Bar during fullscreen videos & browser F11,
    /// sliding smoothly down on top-edge hover (while staying 100% silent in games).
    #[serde(default = "default_true")]
    pub top_bar_auto_hide_in_fullscreen: bool,
    /// Visual appearance mode for Top Menu Bar, Status Flyouts, and Acrylic Context Menus.
    #[serde(default)]
    pub theme_mode: ThemeMode,
    /// User-configurable Dock app icon size in DIPs (`30.0..=50.0`, default `36.0`).
    #[serde(default = "default_dock_icon_size")]
    pub dock_icon_size_dip: f32,
    /// Dynamically throttle idle Liquid Glass refraction cadence on battery & static desktop
    /// (instantly returns to 165Hz on cursor hover or animations).
    #[serde(default = "default_true")]
    pub battery_saver_dock_fps: bool,
    /// Lowercase executable filenames (e.g. `"mygame.exe"`) manually marked as fullscreen games
    /// so Top Menu Bar & Dock stay 100% hidden/silent during gameplay.
    #[serde(default)]
    pub game_fullscreen_blacklist: Vec<String>,
    /// Show macOS-style Recycle Bin on the right end of the Dock (empty/full icon, drop to delete, right-click empty).
    #[serde(default = "default_true")]
    pub show_dock_trash: bool,
    /// Show the built-in vertical divider right after the leftmost Launchpad icon (removable/movable).
    #[serde(default = "default_true")]
    pub show_launchpad_divider: bool,
    /// Show the built-in vertical divider right before the rightmost Recycle Bin icon (removable/movable).
    #[serde(default = "default_true")]
    pub show_trash_divider: bool,
    /// Enable `Alt + Space` floating Spotlight search bar (apps, math/units, commands, Everything files).
    #[serde(default = "default_true")]
    pub spotlight_hotkey_enabled: bool,
    /// Enable automatic background update checks via built-in China GitHub acceleration mirrors.
    #[serde(default = "default_true")]
    pub auto_update_enabled: bool,
    /// macOS-style Hot Corners actions (piggybacks on existing edge poll, 0 extra hooks, silent in fullscreen games).
    #[serde(default)]
    pub hot_corners: HotCornersConfig,
    /// Saved snapshot of the user's original Windows taskbar autohide state before DeskPad touched it.
    #[serde(default)]
    pub original_taskbar_autohide: Option<bool>,
    #[serde(default)]
    pub pinned: Vec<PinnedDockApp>,
    /// Persistent keys of system tray icons pinned directly onto the Dock status bar.
    #[serde(default)]
    pub pinned_tray_keys: Vec<String>,
}

fn default_true() -> bool {
    true
}

fn default_dock_icon_size() -> f32 {
    36.0
}

impl Default for DockConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            hide_native_taskbar: true,
            auto_hide: true,
            dock_always_on_desktop: true,
            win_key_launchpad: true,
            top_bar_enabled: true,
            top_bar_auto_hide_in_fullscreen: true,
            theme_mode: ThemeMode::Auto,
            dock_icon_size_dip: 36.0,
            battery_saver_dock_fps: true,
            game_fullscreen_blacklist: Vec::new(),
            show_dock_trash: true,
            show_launchpad_divider: true,
            show_trash_divider: true,
            spotlight_hotkey_enabled: true,
            auto_update_enabled: true,
            hot_corners: HotCornersConfig::default(),
            original_taskbar_autohide: None,
            pinned: Vec::new(),
            pinned_tray_keys: Vec::new(),
        }
    }
}

impl DockConfig {
    pub fn config_path() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("DeskPad").join("dock_config.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        if let Ok(text) = fs::read_to_string(&path) {
            if let Ok(cfg) = serde_json::from_str::<DockConfig>(&text) {
                return cfg;
            }
        }
        // First-run smart seeding: import user's existing Windows Taskbar pinned shortcuts!
        let mut cfg = Self::default();
        cfg.pinned = seed_from_windows_pinned_taskbar();
        cfg.save();
        cfg
    }

    pub fn save(&self) {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(json) = serde_json::to_string_pretty(self) {
            let tmp = path.with_extension("json.tmp");
            if fs::write(&tmp, &json).is_ok() {
                let _ = fs::rename(&tmp, &path);
            } else {
                let _ = fs::write(&path, &json);
            }
        }
    }

    pub fn insert_divider_at(&mut self, idx: usize) -> String {
        let div = PinnedDockApp::new_divider();
        let key = div.match_key.clone();
        let pos = idx.min(self.pinned.len());
        self.pinned.insert(pos, div);
        self.save();
        key
    }

    pub fn insert_pinned_app_at(&mut self, idx: usize, app: PinnedDockApp) -> usize {
        if let Some(existing) = self
            .pinned
            .iter()
            .position(|p| p.match_key == app.match_key)
        {
            return existing;
        }
        let pos = idx.min(self.pinned.len());
        self.pinned.insert(pos, app);
        self.save();
        pos
    }

    /// Creates a `PinnedDockApp` from any shortcut (`.lnk`/`.url`), executable (`.exe`), or folder
    /// dropped onto the Dock. Copies `.lnk`/`.url` files into `%LocalAppData%\DeskPad\DockPins\`
    /// so deleting or vaulting the Desktop copy later never breaks the pinned Dock icon!
    pub fn pin_from_dropped_path(&mut self, dropped: &Path, insert_idx: usize) -> Option<String> {
        self.pin_from_path_with_name(dropped, None, insert_idx)
    }

    /// Finds an already-pinned Dock item matching `path` (by exact path, resolved `.lnk` target,
    /// live Desktop<->Vault path, or non-generic `.exe` basename such as Firefox's Desktop stub).
    pub fn find_matching_pinned_key(&self, path: &Path) -> Option<String> {
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();
        let target_exe = if ext == "lnk" {
            resolve_lnk_target(path)
        } else if ext == "exe" {
            Some(path.to_path_buf())
        } else {
            None
        };
        let drop_aumid = if ext == "lnk" {
            resolve_lnk_aumid(path)
        } else {
            None
        };
        let eff = target_exe.as_deref().unwrap_or(path);
        let key_exact = eff.to_string_lossy().to_lowercase();
        let key_live = crate::app_vault::resolve_live_path(eff)
            .to_string_lossy()
            .to_lowercase();

        for p in &self.pinned {
            if p.is_divider() {
                continue;
            }
            let p_eff = p.target_exe.as_deref().unwrap_or(&p.launch_path);
            let p_live = crate::app_vault::resolve_live_path(p_eff)
                .to_string_lossy()
                .to_lowercase();
            let p_aumid = p.aumid.as_deref();
            // Never treat two shortcuts with explicitly different AUMIDs (e.g. two Chrome PWAs) as identical!
            if let (Some(da), Some(pa)) = (drop_aumid.as_deref(), p_aumid) {
                if da != pa {
                    continue;
                }
                return Some(p.match_key.clone());
            }
            if p.match_key == key_exact || p_live == key_live {
                return Some(p.match_key.clone());
            }
            if are_same_app_exes(eff, drop_aumid.as_deref(), p_eff, p_aumid) {
                return Some(p.match_key.clone());
            }
        }
        None
    }

    pub fn pin_from_path_with_name(
        &mut self,
        dropped: &Path,
        custom_name: Option<&str>,
        insert_idx: usize,
    ) -> Option<String> {
        if !dropped.exists() {
            return None;
        }
        let ext = dropped
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.to_ascii_lowercase())
            .unwrap_or_default();

        let is_dir = dropped.is_dir();
        if !is_dir && !matches!(ext.as_str(), "lnk" | "exe" | "url" | "appref-ms" | "bat" | "cmd") {
            return None;
        }

        if let Some(existing_key) = self.find_matching_pinned_key(dropped) {
            return Some(existing_key);
        }

        let name = custom_name
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
            .unwrap_or_else(|| {
                if is_dir {
                    dropped
                        .file_name()
                        .and_then(|s| s.to_str())
                        .filter(|s| !s.is_empty())
                        .map(String::from)
                        .unwrap_or_else(|| {
                            let s = dropped.to_string_lossy();
                            let trimmed = s.trim_end_matches(['\\', '/']);
                            if trimmed.len() == 2 && trimmed.ends_with(':') {
                                format!("本地磁盘 ({})", trimmed)
                            } else if !trimmed.is_empty() {
                                trimmed.to_string()
                            } else {
                                "文件夹".to_string()
                            }
                        })
                } else {
                    dropped
                        .file_stem()
                        .or_else(|| dropped.file_name())
                        .and_then(|s| s.to_str())
                        .unwrap_or("应用")
                        .to_string()
                }
            });

        let target_exe = if ext == "lnk" {
            resolve_lnk_target(dropped)
        } else if ext == "exe" {
            Some(dropped.to_path_buf())
        } else {
            None
        };
        let aumid = if ext == "lnk" {
            resolve_lnk_aumid(dropped)
        } else {
            None
        };

        // Safely mirror `.lnk` / `.url` / `.appref-ms` into DockPins so moving/vaulting the Desktop file never breaks the pin!
        let launch_path = if matches!(ext.as_str(), "lnk" | "url" | "appref-ms") {
            let pins_dir = Self::config_path()
                .parent()
                .unwrap_or_else(|| Path::new("."))
                .join("DockPins");
            let _ = fs::create_dir_all(&pins_dir);
            let file_name = dropped
                .file_name()
                .map(|n| n.to_os_string())
                .unwrap_or_else(|| format!("{}.{}", name, ext).into());
            let dest = pins_dir.join(file_name);
            if fs::copy(dropped, &dest).is_ok() {
                dest
            } else {
                dropped.to_path_buf()
            }
        } else {
            dropped.to_path_buf()
        };

        let match_key = if let Some(ref a) = aumid {
            // For browser PWAs (chrome_proxy.exe / msedge_proxy.exe), key by AUMID so multiple PWAs never collide!
            let is_proxy = target_exe
                .as_deref()
                .and_then(|p| p.file_name())
                .and_then(|n| n.to_str())
                .map(|n| {
                    let l = n.to_ascii_lowercase();
                    l == "chrome_proxy.exe" || l == "msedge_proxy.exe"
                })
                .unwrap_or(false);
            if is_proxy {
                format!("aumid:{}", a)
            } else {
                target_exe
                    .as_ref()
                    .map(|p| p.to_string_lossy().to_lowercase())
                    .unwrap_or_else(|| launch_path.to_string_lossy().to_lowercase())
            }
        } else {
            target_exe
                .as_ref()
                .map(|p| p.to_string_lossy().to_lowercase())
                .unwrap_or_else(|| launch_path.to_string_lossy().to_lowercase())
        };

        let app = PinnedDockApp {
            match_key: match_key.clone(),
            name,
            launch_path,
            target_exe,
            aumid,
            is_separator: false,
        };
        self.insert_pinned_app_at(insert_idx, app);
        Some(match_key)
    }

    pub fn unpin_app(&mut self, match_key: &str) {
        let key = match_key.to_lowercase();
        self.pinned.retain(|p| p.match_key != key);
        self.save();
    }

    pub fn toggle_tray_pin(&mut self, pin_key: &str) -> bool {
        if let Some(pos) = self.pinned_tray_keys.iter().position(|k| k == pin_key) {
            self.pinned_tray_keys.remove(pos);
            self.save();
            false
        } else {
            self.pinned_tray_keys.push(pin_key.to_string());
            self.save();
            true
        }
    }

    pub fn toggle_game_blacklist(&mut self, exe_name_lower: &str) -> bool {
        let key = exe_name_lower.trim().to_lowercase();
        if key.is_empty() {
            return false;
        }
        if let Some(pos) = self.game_fullscreen_blacklist.iter().position(|k| k == &key) {
            self.game_fullscreen_blacklist.remove(pos);
            self.save();
            false
        } else {
            self.game_fullscreen_blacklist.push(key);
            self.save();
            true
        }
    }

    pub fn is_game_blacklisted(&self, exe_name_lower: &str) -> bool {
        let key = exe_name_lower.trim().to_lowercase();
        self.game_fullscreen_blacklist.iter().any(|k| k == &key)
    }
}

/// Extracts a lowercase `.exe` basename (e.g. `"firefox.exe"`) for deduplicating stub/portable
/// launcher executables (like Firefox's Desktop `Firefox.exe` stub -> `C:\Program Files\Mozilla Firefox\firefox.exe`)
/// against their spawned runtime processes. Excludes generic host/runtime executables to avoid false merges.
pub fn non_generic_exe_basename(path: &Path) -> Option<String> {
    let fname = path.file_name()?.to_str()?.to_ascii_lowercase();
    if !fname.ends_with(".exe") {
        return None;
    }
    const GENERIC_HOSTS: &[&str] = &[
        "explorer.exe",
        "cmd.exe",
        "powershell.exe",
        "pwsh.exe",
        "conhost.exe",
        "rundll32.exe",
        "svchost.exe",
        "msiexec.exe",
        "applicationframehost.exe",
        "wwahost.exe",
        "java.exe",
        "javaw.exe",
        "python.exe",
        "pythonw.exe",
        "node.exe",
        "electron.exe",
        "update.exe",
        "launcher.exe",
        "bootstrap.exe",
        "wscript.exe",
        "cscript.exe",
        "msedgewebview2.exe",
    ];
    if GENERIC_HOSTS.contains(&fname.as_str()) {
        return None;
    }
    Some(fname)
}

pub fn non_generic_exe_basename_from_key(key: &str) -> Option<String> {
    non_generic_exe_basename(Path::new(key))
}

/// Returns true if an `.exe` filename is a known launcher / updater / helper / stub wrapper
/// (e.g. `douyin_launcher.exe`, `Update.exe`, `steamwebhelper.exe`, `chrome_proxy.exe`,
/// `JianyingProLauncher.exe`) that spawns or partners with the main app process.
pub fn is_launcher_or_helper_exe(path: &Path) -> bool {
    let Some(stem) = path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
    else {
        return false;
    };
    const EXACT_WRAPPERS: &[&str] = &[
        "update",
        "updater",
        "launcher",
        "bootstrap",
        "starter",
        "loader",
        "proxy",
        "helper",
        "runner",
        "stub",
    ];
    if EXACT_WRAPPERS.contains(&stem.as_str()) {
        return true;
    }
    const SUFFIX_WRAPPERS: &[&str] = &[
        "_launcher",
        "-launcher",
        "launcher",
        "_updater",
        "-updater",
        "updater",
        "_webhelper",
        "webhelper",
        "_helper",
        "-helper",
        "helper",
        "_proxy",
        "-proxy",
        "proxy",
        "_stub",
        "-stub",
        "_bootstrap",
        "-bootstrap",
        "_loader",
        "-loader",
        "_tray",
        "tray",
    ];
    SUFFIX_WRAPPERS
        .iter()
        .any(|suf| stem.len() > suf.len() && stem.ends_with(suf))
}

/// Strips common launcher / wrapper / architecture suffixes from an `.exe` stem so sibling
/// launcher & runtime processes normalize to the same base product name
/// (e.g. `douyin_launcher` -> `douyin`, `steamwebhelper` -> `steam`, `JianyingProLauncher` -> `jianyingpro`).
pub fn strip_launcher_suffixes(stem: &str) -> String {
    let mut s = stem.trim().to_ascii_lowercase();
    const SUFFIXES: &[&str] = &[
        "_webhelper",
        "-webhelper",
        "webhelper",
        "_launcher",
        "-launcher",
        "launcher",
        "_updater",
        "-updater",
        "updater",
        "_helper",
        "-helper",
        "helper",
        "_proxy",
        "-proxy",
        "proxy",
        "_desktop",
        "-desktop",
        "desktop",
        "_client",
        "-client",
        "client",
        "_bootstrap",
        "-bootstrap",
        "bootstrap",
        "_loader",
        "-loader",
        "loader",
        "_stub",
        "-stub",
        "stub",
        "_tray",
        "-tray",
        "tray",
        "_x64",
        "-x64",
        "x64",
        "_x86",
        "-x86",
        "x86",
        "_64",
        "-64",
        "64",
        "_32",
        "-32",
        "32",
    ];
    loop {
        let trimmed = s.trim_end_matches(['_', '-', '.', ' ']).to_string();
        let mut stripped = None;
        for suf in SUFFIXES {
            if trimmed.ends_with(suf) && trimmed.len() > suf.len() {
                let candidate = trimmed[..trimmed.len() - suf.len()]
                    .trim_end_matches(['_', '-', '.', ' ']);
                if candidate.len() >= 2 {
                    stripped = Some(candidate.to_string());
                    break;
                }
            }
        }
        if let Some(next) = stripped {
            s = next;
        } else {
            s = trimmed;
            break;
        }
    }
    s
}

fn is_version_or_runtime_subdir(name_lower: &str) -> bool {
    if name_lower.is_empty() {
        return false;
    }
    // Pure version directories: "4.8.0", "12.0.0.15020", "9.9.37-54395"
    if name_lower.as_bytes()[0].is_ascii_digit() {
        return true;
    }
    // Prefixed version directories: "v1.2.3", "app-1.0.9275", "ver1.2"
    for prefix in ["v", "app-", "app_", "ver", "rel-", "release-"] {
        if let Some(rest) = name_lower.strip_prefix(prefix) {
            if rest.as_bytes().first().map(|b| b.is_ascii_digit()).unwrap_or(false) {
                return true;
            }
        }
    }
    matches!(
        name_lower,
        "versions"
            | "version"
            | "current"
            | "release"
            | "latest"
            | "updates"
            | "bin"
            | "bin64"
            | "bin32"
            | "x64"
            | "x86"
            | "win64"
            | "win32"
            | "amd64"
            | "cef"
            | "cef.win64"
            | "cef.win32"
            | "app"
            | "application"
            | "resources"
            | "runtime"
            | "client"
            | "launcher"
            | "program"
            | "exe"
            | "core"
            | "engine"
            | "helper"
            | "helpers"
            | "sub"
    )
}

fn is_shared_container_dir(dir: &Path) -> bool {
    // Reject drive roots (C:\, D:\) and UNC roots
    if dir.parent().is_none() {
        return true;
    }
    let Some(leaf) = dir
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
    else {
        return true;
    };
    const SHARED_LEAVES: &[&str] = &[
        "windows",
        "system32",
        "syswow64",
        "program files",
        "program files (x86)",
        "programs",
        "common files",
        "windowsapps",
        "desktop",
        "downloads",
        "documents",
        "public",
        "appdata",
        "local",
        "roaming",
        "locallow",
        "temp",
        "tmp",
        "users",
        "user",
        "vault",
        "dockpins",
        "common",
        "steamapps",
        "microsoft office",
        "office16",
        "office15",
        "office14",
        // Multi-product vendor roots (never merge two sibling apps directly under a vendor root)
        "microsoft",
        "tencent",
        "bytedance",
        "google",
        "adobe",
        "jetbrains",
        "lenovo",
        "netease",
        "nvidia corporation",
    ];
    if SHARED_LEAVES.contains(&leaf.as_str()) {
        return true;
    }
    // Reject user profile home folder (`C:\Users\<username>`)
    if let Some(parent_leaf) = dir
        .parent()
        .and_then(|p| p.file_name())
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())
    {
        if parent_leaf == "users" {
            return true;
        }
    }
    false
}

/// Resolves the canonical app-specific installation root directory for an executable by stripping
/// versioned and runtime subdirectories (e.g. `...\ByteDance\douyin\4.8.0\douyin.exe` ->
/// `...\bytedance\douyin`, `...\Steam\bin\cef\cef.win64\steamwebhelper.exe` -> `...\steam`).
/// Returns `None` for executables living directly in shared containers (`System32`, `Desktop`,
/// `Downloads`, `Office16`, `Vault\user`, etc.) so unrelated apps NEVER falsely merge.
pub fn canonical_app_root_dir(exe_path: &Path) -> Option<String> {
    let mut cur = exe_path.parent()?;
    while let Some(name) = cur.file_name().and_then(|s| s.to_str()) {
        let lower = name.to_ascii_lowercase();
        if is_version_or_runtime_subdir(&lower) {
            if let Some(parent) = cur.parent() {
                cur = parent;
                continue;
            }
        }
        break;
    }
    if is_shared_container_dir(cur) {
        return None;
    }
    Some(cur.to_string_lossy().to_lowercase())
}

fn normalize_aumid(aumid: Option<&str>) -> Option<String> {
    let s = aumid?.trim().to_ascii_lowercase();
    if s.is_empty() { None } else { Some(s) }
}

/// Universal, zero-hack Windows application identity comparator used to deduplicate:
/// 1) Pinned shortcuts vs running windows (e.g. `douyin_launcher.exe` -> `4.8.0\douyin.exe`,
///    `Steam.exe` -> `steamwebhelper.exe`, `Update.exe` -> `Discord.exe`, Desktop `Firefox.exe`,
///    Chrome/Edge PWAs, Microsoft Store MSIX apps).
/// 2) Simultaneous startup / helper processes belonging to the same app (e.g. Douyin launcher
///    window + main window alive at the same time!).
pub fn are_same_app_exes(
    a_path: &Path,
    a_aumid: Option<&str>,
    b_path: &Path,
    b_aumid: Option<&str>,
) -> bool {
    let na = normalize_aumid(a_aumid);
    let nb = normalize_aumid(b_aumid);

    // 1. Native Windows 11 AppUserModelID (Gold Standard):
    //    Equal -> definitely same app; Explicitly different -> definitely DIFFERENT apps
    //    (protects Word vs Excel, Chrome vs Chrome PWAs, Calculator vs Settings!).
    if let (Some(aa), Some(bb)) = (na.as_deref(), nb.as_deref()) {
        return aa == bb;
    }
    // Protect browser PWAs (`Chrome._crx_...` / `MSEdge._crx_...`) from merging into a plain
    // browser pin whose `aumid` is `None` (or vice versa)!
    let is_pwa = |opt: Option<&str>| opt.map(|s| s.contains("_crx_")).unwrap_or(false);
    if is_pwa(na.as_deref()) != is_pwa(nb.as_deref()) {
        return false;
    }

    // 2. Same non-generic `.exe` basename (e.g. Desktop stub `Firefox.exe` <-> `Mozilla Firefox\firefox.exe`,
    //    or version-upgraded `...\4.7.0\douyin.exe` <-> `...\4.8.0\douyin.exe`).
    if let (Some(ba), Some(bb)) = (
        non_generic_exe_basename(a_path),
        non_generic_exe_basename(b_path),
    ) {
        if ba == bb {
            return true;
        }
    }

    let stem_a = a_path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(strip_launcher_suffixes)
        .unwrap_or_default();
    let stem_b = b_path
        .file_stem()
        .and_then(|s| s.to_str())
        .map(strip_launcher_suffixes)
        .unwrap_or_default();
    let launcher_a = is_launcher_or_helper_exe(a_path);
    let launcher_b = is_launcher_or_helper_exe(b_path);

    // 3. Same app-specific install root directory (e.g. `ByteDance\douyin`, `Steam`, `Discord`, `QQNT`):
    //    Match if either exe is a launcher/updater/helper OR their normalized stems match/contain each other!
    if let (Some(ra), Some(rb)) = (
        canonical_app_root_dir(a_path),
        canonical_app_root_dir(b_path),
    ) {
        if ra == rb {
            if launcher_a || launcher_b {
                return true;
            }
            if !stem_a.is_empty() && !stem_b.is_empty() {
                if stem_a == stem_b {
                    return true;
                }
                let shorter = stem_a.len().min(stem_b.len());
                if shorter >= 2 && (stem_a.contains(&stem_b) || stem_b.contains(&stem_a)) {
                    return true;
                }
            }
        }
    }

    // 4. Cross-directory launcher/helper stub match (e.g. Desktop `douyin_launcher.exe` spawning
    //    `C:\Program Files\ByteDance\douyin\douyin.exe`): require a specific stripped stem (len >= 4).
    if (launcher_a || launcher_b) && stem_a.len() >= 4 && stem_a == stem_b {
        const GENERIC_STEMS: &[&str] = &[
            "chrome",
            "msedge",
            "edge",
            "python",
            "java",
            "node",
            "electron",
            "windows",
            "system",
            "host",
            "main",
            "start",
            "game",
        ];
        if !GENERIC_STEMS.contains(&stem_a.as_str()) {
            return true;
        }
    }

    false
}

fn seed_from_windows_pinned_taskbar() -> Vec<PinnedDockApp> {
    let mut items = Vec::new();
    let Some(appdata) = std::env::var_os("APPDATA") else {
        return items;
    };
    let pin_dir = PathBuf::from(appdata)
        .join("Microsoft")
        .join("Internet Explorer")
        .join("Quick Launch")
        .join("User Pinned")
        .join("TaskBar");

    let Ok(rd) = fs::read_dir(&pin_dir) else {
        return items;
    };

    let mut entries: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.extension()
                .and_then(|e| e.to_str())
                .map(|e| e.eq_ignore_ascii_case("lnk"))
                .unwrap_or(false)
        })
        .collect();
    entries.sort();

    for path in entries {
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("App")
            .to_string();
        // Skip DeskPad itself since Launchpad is permanently anchored as the leftmost Dock icon
        if stem.to_lowercase().contains("deskpad") {
            continue;
        }
        let target_exe = resolve_lnk_target(&path);
        if let Some(ref exe) = target_exe {
            if exe
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.eq_ignore_ascii_case("deskpad.exe"))
                .unwrap_or(false)
            {
                continue;
            }
        }
        let aumid = resolve_lnk_aumid(&path);
        let match_key = target_exe
            .as_ref()
            .map(|p| p.to_string_lossy().to_lowercase())
            .unwrap_or_else(|| path.to_string_lossy().to_lowercase());
        if items.iter().any(|it: &PinnedDockApp| it.match_key == match_key) {
            continue;
        }
        items.push(PinnedDockApp {
            match_key,
            name: stem,
            launch_path: path,
            target_exe,
            aumid,
            is_separator: false,
        });
    }

    // Ensure File Explorer is always handy if user had no pinned apps
    if items.is_empty() {
        let explorer = PathBuf::from(r"C:\Windows\explorer.exe");
        if explorer.exists() {
            items.push(PinnedDockApp {
                match_key: explorer.to_string_lossy().to_lowercase(),
                name: "文件资源管理器".to_string(),
                launch_path: explorer.clone(),
                target_exe: Some(explorer),
                aumid: None,
                is_separator: false,
            });
        }
    }

    items
}

pub fn resolve_lnk_target(path: &Path) -> Option<PathBuf> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        persist.Load(PCWSTR(wide.as_ptr()), STGM_READ).ok()?;
        let mut buf = vec![0u16; MAX_PATH as usize * 2];
        link.GetPath(&mut buf, std::ptr::null_mut(), 0).ok()?;
        let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        if len == 0 {
            return None;
        }
        let p = PathBuf::from(String::from_utf16_lossy(&buf[..len]));
        if p.exists() { Some(p) } else { None }
    }
}

/// Reads `System.AppUserModel.ID` (`PKEY_APP_USER_MODEL_ID`) from a `.lnk` shortcut's `IPropertyStore`.
/// Returns a trimmed lowercase AUMID if present (used by Douyin, Discord, Electron, Chrome/Edge PWAs, MSIX).
pub fn resolve_lnk_aumid(path: &Path) -> Option<String> {
    if !path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("lnk"))
        .unwrap_or(false)
    {
        return None;
    }
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let persist: IPersistFile = link.cast().ok()?;
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        persist.Load(PCWSTR(wide.as_ptr()), STGM_READ).ok()?;
        let store: IPropertyStore = link.cast().ok()?;
        let pv = store.GetValue(&PKEY_APP_USER_MODEL_ID).ok()?;
        let s = pv.to_string().trim().to_ascii_lowercase();
        if s.is_empty() { None } else { Some(s) }
    }
}
