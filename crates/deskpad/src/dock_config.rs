use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows::core::{Interface, PCWSTR};
use windows::Win32::Foundation::MAX_PATH;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, IPersistFile, STGM_READ};
use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};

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

    pub fn is_pinned(&self, match_key: &str) -> bool {
        let key = match_key.to_lowercase();
        self.pinned.iter().any(|p| p.match_key == key)
    }

    pub fn pin_app(&mut self, app: PinnedDockApp) {
        if !self.is_pinned(&app.match_key) {
            self.pinned.push(app);
            self.save();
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
        let eff = target_exe.as_deref().unwrap_or(path);
        let key_exact = eff.to_string_lossy().to_lowercase();
        let key_live = crate::app_vault::resolve_live_path(eff)
            .to_string_lossy()
            .to_lowercase();
        let base_exe = non_generic_exe_basename(eff);

        for p in &self.pinned {
            if p.is_divider() {
                continue;
            }
            let p_eff = p.target_exe.as_deref().unwrap_or(&p.launch_path);
            let p_live = crate::app_vault::resolve_live_path(p_eff)
                .to_string_lossy()
                .to_lowercase();
            if p.match_key == key_exact || p_live == key_live {
                return Some(p.match_key.clone());
            }
            if let Some(ref b) = base_exe {
                if non_generic_exe_basename(p_eff).as_deref() == Some(b.as_str()) {
                    return Some(p.match_key.clone());
                }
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

        let match_key = target_exe
            .as_ref()
            .map(|p| p.to_string_lossy().to_lowercase())
            .unwrap_or_else(|| launch_path.to_string_lossy().to_lowercase());

        let app = PinnedDockApp {
            match_key: match_key.clone(),
            name,
            launch_path,
            target_exe,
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
