use std::ffi::c_void;
use std::fs;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows::core::{GUID, HRESULT, IUnknown, Interface, PCWSTR};
use windows::Win32::Foundation::MAX_PATH;
use windows::Win32::System::Com::{
    CLSCTX_ALL, CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree, IPersistFile, STGM_READ,
    STGM_SHARE_DENY_NONE,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_BINARY, RegGetValueW};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, PROPERTYKEY};
use windows::Win32::UI::Shell::{
    IEnumFullIDList, IShellItem, IShellItem2, IShellLinkW, SHCreateItemFromIDList,
    SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH, SIGDN_NORMALDISPLAY, ShellLink,
};

/// `System.AppUserModel.ID` (`{9F4C2855-9F79-4B39-A8D0-E1D42DE1D5F3}`, pid 5) —
/// the native Windows 11 Taskbar identity binding `.lnk` shortcuts, PWAs, UWP/MSIX apps,
/// and launcher-spawned runtime windows (e.g. Douyin / Discord / Electron / Chrome apps).
pub const PKEY_APP_USER_MODEL_ID: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3),
    pid: 5,
};

/// Windows Shell Taskband pinned list COM coclass (`CLSID_TaskbandPin`).
const CLSID_TASKBAND_PIN: GUID = GUID::from_u128(0x90AA3A4E_1CBA_4233_B8BB_535773D48449);
/// Windows 10 1809+ / Windows 11 `IPinnedList3` IID (slot 3 = `EnumObjects(IEnumFullIDList**)`).
const IID_IPINNED_LIST3: GUID = GUID::from_u128(0x0DD79AE2_D156_45D4_9EEB_3B549769E940);
/// Windows 7 / early Windows 10 `IPinnedList2` fallback IID (slot 3 = `EnumObjects`).
const IID_IPINNED_LIST2: GUID = GUID::from_u128(0xBBD20037_BC0E_42F1_913F_E2936BB0EA0C);

/// Extracts the raw AUMID if `path` uses DeskPad's `shell:AppsFolder\<AUMID>` notation
/// (used for cloned Windows 11 Store/UWP/MSIX taskbar pins so they launch & show crisp icons
/// with zero filesystem dependency on the native Windows taskbar).
pub fn extract_apps_folder_aumid(path: &Path) -> Option<String> {
    let s = path.to_string_lossy();
    let lower = s.to_ascii_lowercase();
    let rest = lower.strip_prefix("shell:appsfolder\\")?;
    let raw = s[s.len() - rest.len()..].trim();
    if raw.is_empty() {
        None
    } else {
        Some(raw.to_string())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DockPinSnapshot {
    pub saved_at_unix: u64,
    pub source: String,
    pub pinned: Vec<PinnedDockApp>,
}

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
    Launchpad,
    Spotlight,
    Screenshot,
    Clipboard,
    ShowDesktop,
    TaskView,
    LockScreen,
    #[serde(other)]
    Off,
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
            HotCornerAction::Screenshot => "截图",
            HotCornerAction::Clipboard => "剪贴板",
            HotCornerAction::ShowDesktop => "显示桌面",
            HotCornerAction::TaskView => "任务视图",
            HotCornerAction::LockScreen => "锁定屏幕",
        }
    }

    pub fn next(self) -> Self {
        match self {
            HotCornerAction::Off => HotCornerAction::Launchpad,
            HotCornerAction::Launchpad => HotCornerAction::Spotlight,
            HotCornerAction::Spotlight => HotCornerAction::Screenshot,
            HotCornerAction::Screenshot => HotCornerAction::Clipboard,
            HotCornerAction::Clipboard => HotCornerAction::ShowDesktop,
            HotCornerAction::ShowDesktop => HotCornerAction::TaskView,
            HotCornerAction::TaskView => HotCornerAction::LockScreen,
            HotCornerAction::LockScreen => HotCornerAction::Off,
        }
    }
}

/// User-customizable Win32 global hotkey (`RegisterHotKey` modifiers + virtual key).
/// `modifiers` uses Win32 bitmask: `1 = Alt`, `2 = Ctrl`, `4 = Shift`, `8 = Win`.
/// `vk == 0` disables the hotkey cleanly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeySpec {
    #[serde(default)]
    pub modifiers: u32,
    #[serde(default)]
    pub vk: u32,
}

impl HotkeySpec {
    pub const MOD_ALT_BIT: u32 = 0x0001;
    pub const MOD_CTRL_BIT: u32 = 0x0002;
    pub const MOD_SHIFT_BIT: u32 = 0x0004;
    pub const MOD_WIN_BIT: u32 = 0x0008;

    pub const fn disabled() -> Self {
        Self { modifiers: 0, vk: 0 }
    }

    pub const fn default_screenshot() -> Self {
        Self {
            modifiers: Self::MOD_ALT_BIT,
            vk: 0x41, // 'A' -> Alt + A
        }
    }

    pub const fn default_clipboard() -> Self {
        Self {
            modifiers: Self::MOD_ALT_BIT,
            vk: 0x56, // 'V' -> Alt + V
        }
    }

    /// Returns true if this hotkey can be safely registered without hijacking normal typing:
    /// - Single unmodified keys allowed ONLY for F1–F12 or PrintScreen (`VK_SNAPSHOT`).
    /// - All other keys require at least one modifier (`Ctrl`, `Alt`, `Shift`, or `Win`).
    pub fn is_valid(&self) -> bool {
        if self.vk == 0 || Self::is_modifier_vk(self.vk) {
            return false;
        }
        let mods = self.modifiers & 0x0F;
        if mods != 0 {
            return true;
        }
        // F1..=F12 (0x70..=0x7B) or PrintScreen (0x2C)
        (0x70..=0x7B).contains(&self.vk) || self.vk == 0x2C
    }

    pub fn is_modifier_vk(vk: u32) -> bool {
        matches!(
            vk,
            0x10 | 0x11 | 0x12 | 0xA0 | 0xA1 | 0xA2 | 0xA3 | 0xA4 | 0xA5 | 0x5B | 0x5C
        )
    }

    /// Builds a validated `HotkeySpec` from a recorded key press during Preferences hotkey capture.
    pub fn from_recorded_key(vk: u32, ctrl: bool, alt: bool, shift: bool, win: bool) -> Option<Self> {
        if vk == 0 || Self::is_modifier_vk(vk) || vk == 0x1B /* Esc */ {
            return None;
        }
        let mut mods = 0u32;
        if ctrl {
            mods |= Self::MOD_CTRL_BIT;
        }
        if alt {
            mods |= Self::MOD_ALT_BIT;
        }
        if shift {
            mods |= Self::MOD_SHIFT_BIT;
        }
        if win {
            mods |= Self::MOD_WIN_BIT;
        }
        let spec = Self { modifiers: mods, vk };
        if spec.is_valid() {
            Some(spec)
        } else {
            None
        }
    }

    pub fn display_label(&self) -> String {
        if !self.is_valid() {
            return "未设置".to_string();
        }
        let mut parts: Vec<String> = Vec::with_capacity(5);
        if (self.modifiers & Self::MOD_CTRL_BIT) != 0 {
            parts.push("Ctrl".to_string());
        }
        if (self.modifiers & Self::MOD_ALT_BIT) != 0 {
            parts.push("Alt".to_string());
        }
        if (self.modifiers & Self::MOD_SHIFT_BIT) != 0 {
            parts.push("Shift".to_string());
        }
        if (self.modifiers & Self::MOD_WIN_BIT) != 0 {
            parts.push("Win".to_string());
        }
        parts.push(vk_display_name(self.vk));
        parts.join(" + ")
    }
}

fn vk_display_name(vk: u32) -> String {
    match vk {
        0x30..=0x39 | 0x41..=0x5A => (vk as u8 as char).to_string(),
        0x70..=0x7B => format!("F{}", vk - 0x6F),
        0x20 => "Space".to_string(),
        0x2C => "PrtSc".to_string(),
        0x09 => "Tab".to_string(),
        0x0D => "Enter".to_string(),
        0x2D => "Ins".to_string(),
        0x2E => "Del".to_string(),
        0x24 => "Home".to_string(),
        0x23 => "End".to_string(),
        0x21 => "PgUp".to_string(),
        0x22 => "PgDn".to_string(),
        0xC0 => "`".to_string(),
        0xBD => "-".to_string(),
        0xBB => "=".to_string(),
        0xDB => "[".to_string(),
        0xDD => "]".to_string(),
        0xBA => ";".to_string(),
        0xDE => "'".to_string(),
        0xBC => ",".to_string(),
        0xBE => ".".to_string(),
        0xBF => "/".to_string(),
        0xDC => "\\".to_string(),
        0x60..=0x69 => format!("Num{}", vk - 0x60),
        _ => format!("Key({:#X})", vk),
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
    Dark,
    Light,
    /// Adapts TopBar ink/glass to top-edge wallpaper/window brightness and panels to Windows theme.
    #[serde(other)]
    Auto,
}

impl Default for ThemeMode {
    fn default() -> Self {
        ThemeMode::Auto
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DockThemeMode {
    /// Always renders the bottom Dock in obsidian smoked Dark Liquid Glass.
    Dark,
    /// Always renders the bottom Dock in crystal-clear Liquid Glass.
    Light,
    /// Follows global `ThemeMode` (and Windows dark/light setting when `ThemeMode::Auto`).
    #[serde(other)]
    Auto,
}

impl Default for DockThemeMode {
    fn default() -> Self {
        DockThemeMode::Auto
    }
}

impl DockThemeMode {
    pub fn label(self) -> &'static str {
        match self {
            DockThemeMode::Auto => "跟随外观",
            DockThemeMode::Light => "晶透原色",
            DockThemeMode::Dark => "暗色玻璃",
        }
    }

    pub fn next(self) -> Self {
        match self {
            DockThemeMode::Auto => DockThemeMode::Dark,
            DockThemeMode::Dark => DockThemeMode::Light,
            DockThemeMode::Light => DockThemeMode::Auto,
        }
    }

    /// Cycles from the Dock right-click menu so the very first click ALWAYS produces an immediate
    /// visual flip even when `Auto` is already resolved to dark (or light).
    pub fn next_flipping(self, currently_dark: bool) -> Self {
        match self {
            DockThemeMode::Auto => {
                if currently_dark {
                    DockThemeMode::Light
                } else {
                    DockThemeMode::Dark
                }
            }
            DockThemeMode::Dark => DockThemeMode::Light,
            DockThemeMode::Light => DockThemeMode::Dark,
        }
    }

    pub fn menu_trailing_label(self, currently_dark: bool) -> &'static str {
        match self {
            DockThemeMode::Auto => {
                if currently_dark {
                    "跟随外观 · 暗色"
                } else {
                    "跟随外观 · 晶透"
                }
            }
            DockThemeMode::Light => "晶透原色",
            DockThemeMode::Dark => "暗色玻璃",
        }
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
    /// Show Top Menu Bar across all connected secondary monitors (with independent adaptive theme
    /// and per-monitor fullscreen isolation).
    #[serde(default = "default_true")]
    pub multi_monitor_top_bar: bool,
    /// Follow cursor to whichever connected monitor triggers the bottom edge on multi-monitor setups.
    #[serde(default = "default_true")]
    pub dock_follow_cursor_monitor: bool,
    /// Authentic macOS behavior: auto-hide Top Menu Bar during fullscreen videos & browser F11,
    /// sliding smoothly down on top-edge hover (while staying 100% silent in games).
    #[serde(default = "default_true")]
    pub top_bar_auto_hide_in_fullscreen: bool,
    /// Display live CPU / Memory / GPU utilization capsule on the Top Menu Bar (click opens Task Manager).
    #[serde(default = "default_true")]
    pub top_bar_show_perf_monitor: bool,
    /// Visual appearance mode for Top Menu Bar, Status Flyouts, and Acrylic Context Menus.
    #[serde(default)]
    pub theme_mode: ThemeMode,
    /// Visual appearance mode for the bottom Liquid Glass Dock (`Auto` follows global `theme_mode` /
    /// Windows theme, `Light` locks crystal-clear glass, `Dark` locks obsidian smoked dark glass).
    #[serde(default)]
    pub dock_theme_mode: DockThemeMode,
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
    /// Show built-in macOS-style Finder (文件资源管理器) fixed directly to the left of Trash on the Dock.
    #[serde(default = "default_true")]
    pub show_dock_finder: bool,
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
    /// User-customizable global hotkey for DeskPad Screenshot & Pin suite (default `Alt + A`).
    #[serde(default = "default_screenshot_hotkey")]
    pub screenshot_hotkey: HotkeySpec,
    /// User-customizable global hotkey for DeskPad Liquid Glass Clipboard History (default `Alt + V`).
    #[serde(default = "default_clipboard_hotkey")]
    pub clipboard_hotkey: HotkeySpec,
    /// Enable zero-polling background Clipboard History recording (`AddClipboardFormatListener`).
    #[serde(default = "default_true")]
    pub clipboard_enabled: bool,
    /// Unpinned clipboard history retention duration in days (`1`, `3`, `7`, `30`, or `0` = forever).
    /// Pinned favorites (`★`) are always preserved indefinitely.
    #[serde(default = "default_clipboard_retention_days")]
    pub clipboard_retention_days: u32,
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
    #[serde(skip)]
    pub load_failed_io: bool,
}

fn default_true() -> bool {
    true
}

fn default_dock_icon_size() -> f32 {
    36.0
}

fn default_screenshot_hotkey() -> HotkeySpec {
    HotkeySpec::default_screenshot()
}

fn default_clipboard_hotkey() -> HotkeySpec {
    HotkeySpec::default_clipboard()
}

fn default_clipboard_retention_days() -> u32 {
    7
}

pub fn clipboard_retention_label(days: u32) -> &'static str {
    match days {
        0 => "永久保留",
        1 => "1 天",
        3 => "3 天",
        7 => "7 天",
        30 => "30 天",
        _ => "7 天",
    }
}

pub fn next_clipboard_retention_days(days: u32) -> u32 {
    match days {
        1 => 3,
        3 => 7,
        7 => 30,
        30 => 0,
        _ => 1,
    }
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
            multi_monitor_top_bar: true,
            dock_follow_cursor_monitor: true,
            top_bar_auto_hide_in_fullscreen: true,
            top_bar_show_perf_monitor: true,
            theme_mode: ThemeMode::Auto,
            dock_theme_mode: DockThemeMode::Auto,
            dock_icon_size_dip: 36.0,
            battery_saver_dock_fps: true,
            game_fullscreen_blacklist: Vec::new(),
            show_dock_finder: true,
            show_dock_trash: true,
            show_launchpad_divider: true,
            show_trash_divider: true,
            spotlight_hotkey_enabled: true,
            screenshot_hotkey: HotkeySpec::default_screenshot(),
            clipboard_hotkey: HotkeySpec::default_clipboard(),
            clipboard_enabled: true,
            clipboard_retention_days: 7,
            auto_update_enabled: true,
            hot_corners: HotCornersConfig::default(),
            original_taskbar_autohide: None,
            pinned: Vec::new(),
            pinned_tray_keys: Vec::new(),
            load_failed_io: false,
        }
    }
}

/// Result summary returned by [`DockConfig::clone_from_windows_taskbar`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskbarMergeStats {
    pub added: usize,
    pub skipped: usize,
    pub total_scanned: usize,
}

/// Maximum number of pinned tray icons shown simultaneously on the TopBar / Dock bar.
/// Shared between `DockConfig`, `DockBarInner`, and `StatusFlyout` so pin badges always match 1:1.
pub const MAX_PINNED_TRAY_ICONS: usize = 6;

impl DockConfig {
    pub fn config_path() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("DeskPad").join("dock_config.json")
    }

    /// Isolated DeskPad-owned directory storing cloned `.lnk`/`.url`/`.appref-ms` files for pinned
    /// Dock items so edits or unpins on the native Windows taskbar NEVER break DeskPad (and vice versa).
    pub fn dock_pins_dir() -> PathBuf {
        Self::config_path()
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("DockPins")
    }

    /// Clean untouched snapshot of the Windows native taskbar pinned apps cloned by DeskPad.
    pub fn taskbar_clone_backup_path() -> PathBuf {
        Self::config_path()
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("dock_taskbar_clone.json")
    }

    /// Automatic backup of DeskPad's customized pinned list taken before a manual taskbar re-clone.
    pub fn pre_clone_backup_path() -> PathBuf {
        Self::config_path()
            .parent()
            .unwrap_or_else(|| Path::new("."))
            .join("dock_pins_backup.json")
    }

    pub fn has_pre_clone_backup() -> bool {
        Self::pre_clone_backup_path().exists()
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        match crate::core::persistence::load_json_with_backup::<DockConfig>(&path) {
            crate::core::persistence::LoadOutcome::Loaded(mut cfg) => {
                // Upgrade safety: migrate any legacy pins whose `launch_path` still points inside
                // `%APPDATA%\...\User Pinned\TaskBar` into DeskPad's own isolated `DockPins\` folder,
                // and strip legacy Explorer pins when built-in Finder is fixed to the left of Trash.
                let mut dirty = cfg.isolate_external_taskbar_pins();
                if cfg.show_dock_finder && cfg.remove_explorer_pins() {
                    dirty = true;
                }
                if cfg.pinned_tray_keys.len() > MAX_PINNED_TRAY_ICONS {
                    cfg.pinned_tray_keys.truncate(MAX_PINNED_TRAY_ICONS);
                    dirty = true;
                }
                if dirty {
                    cfg.save();
                }
                crate::platform::taskbar_guard::cache_original_taskbar_autohide(
                    cfg.original_taskbar_autohide,
                );
                return cfg;
            }
            crate::core::persistence::LoadOutcome::Corrupt { .. } => {
                // Never overwrite an existing corrupt user config with a first-run taskbar clone!
                return Self::default();
            }
            crate::core::persistence::LoadOutcome::IoError => {
                // Inhibit saves when disk read hit a transient I/O/lock error so we never clobber!
                return Self {
                    load_failed_io: true,
                    ..Self::default()
                };
            }
            crate::core::persistence::LoadOutcome::NotFound => {}
        }
        // First-run smart clone: clone user's existing Windows native Taskbar pinned apps
        // (in exact Win11 order, Win32 + UWP/Store) into DeskPad's own isolated backup directory!
        let mut cfg = Self::default();
        let mut cloned = clone_windows_pinned_taskbar_into(&Self::dock_pins_dir());
        if !cloned.is_empty() {
            Self::save_snapshot(
                &Self::taskbar_clone_backup_path(),
                "windows_taskbar_clone",
                &cloned,
            );
        } else if !cfg.show_dock_finder {
            // Ensure File Explorer is handy when built-in Finder is off and native taskbar has zero pinned items
            let explorer = PathBuf::from(r"C:\Windows\explorer.exe");
            if explorer.exists() {
                cloned.push(PinnedDockApp {
                    match_key: explorer.to_string_lossy().to_lowercase(),
                    name: "文件资源管理器".to_string(),
                    launch_path: explorer.clone(),
                    target_exe: Some(explorer),
                    aumid: Some("microsoft.windows.explorer".to_string()),
                    is_separator: false,
                });
            }
        }
        cfg.pinned = cloned;
        if cfg.show_dock_finder {
            let _ = cfg.remove_explorer_pins();
        }
        cfg.save();
        cfg
    }

    /// Removes any legacy pinned File Explorer (`explorer.exe` / `Microsoft.Windows.Explorer`)
    /// entries from `self.pinned` so the built-in Finder slot to the left of Trash never duplicates,
    /// while strictly preserving all user-pinned folders (e.g. `Downloads`) and custom dividers.
    pub fn remove_explorer_pins(&mut self) -> bool {
        let before = self.pinned.len();
        self.pinned.retain(|p| !is_explorer_pinned_item(p));
        self.pinned.len() != before
    }

    /// Copies any pinned `.lnk`/`.url` still referencing Windows's `User Pinned\TaskBar` directory
    /// into DeskPad's isolated `DockPins\` folder so DeskPad and Windows Taskbar never interfere.
    pub fn isolate_external_taskbar_pins(&mut self) -> bool {
        let pins_dir = Self::dock_pins_dir();
        let mut changed = false;
        for p in &mut self.pinned {
            if p.is_divider() || extract_apps_folder_aumid(&p.launch_path).is_some() {
                continue;
            }
            if is_under_windows_taskbar_pins_dir(&p.launch_path) && p.launch_path.exists() {
                let mirrored = mirror_shortcut_into_dir(
                    &p.launch_path,
                    &pins_dir,
                    &p.name,
                    &p.match_key,
                );
                if mirrored != p.launch_path {
                    p.launch_path = mirrored;
                    changed = true;
                }
            }
        }
        changed
    }

    /// Computes the index in `self.pinned` where the Right Pinned Zone starts (at the rightmost
    /// user divider, excluding a leading Launchpad divider at index 0 when `show_launchpad_divider`
    /// is false). Newly imported taskbar apps are inserted right before this split so right-zone
    /// folders (e.g. `Downloads`) remain anchored on the right side of the Dock!
    pub fn right_pinned_split_index(&self) -> usize {
        let min_sep_idx = if self.show_launchpad_divider { 0 } else { 1 };
        self.pinned
            .iter()
            .enumerate()
            .rev()
            .find(|&(i, p)| i >= min_sep_idx && p.is_divider())
            .map(|(i, _)| i)
            .unwrap_or(self.pinned.len())
    }

    /// Merges `incoming` pinned apps into `self.pinned` non-destructively:
    /// - NEVER removes or reorders apps, folders, or dividers already present in `self.pinned`.
    /// - Deduplicates against existing pins by exact `match_key`, AUMID, live path, or same-app
    ///   executable identity (while still keeping distinct browser PWAs / UWP apps separate).
    /// - Inserts only genuinely new items in their original order at the end of the Left Pinned
    ///   Zone (immediately before any trailing right-zone divider & pinned folders).
    pub fn merge_pinned_apps_in_memory(&mut self, incoming: Vec<PinnedDockApp>) -> TaskbarMergeStats {
        let mut insert_pos = self.right_pinned_split_index().min(self.pinned.len());
        let mut added = 0usize;
        let mut skipped = 0usize;
        let mut total_scanned = 0usize;

        for item in incoming {
            if item.is_divider() {
                continue;
            }
            total_scanned += 1;
            if (self.show_dock_finder && is_explorer_pinned_item(&item))
                || self.has_equivalent_pinned_app(&item)
            {
                skipped += 1;
                continue;
            }
            self.pinned.insert(insert_pos, item);
            insert_pos += 1;
            added += 1;
        }

        TaskbarMergeStats {
            added,
            skipped,
            total_scanned,
        }
    }

    /// Returns `true` if `self.pinned` already contains an entry representing the same app as `cand`.
    fn has_equivalent_pinned_app(&self, cand: &PinnedDockApp) -> bool {
        let cand_eff = cand.target_exe.as_deref().unwrap_or(&cand.launch_path);
        let cand_live = crate::platform::app_vault::resolve_live_path(cand_eff)
            .to_string_lossy()
            .to_lowercase();
        let cand_aumid = normalize_aumid(cand.aumid.as_deref());

        let cand_is_uwp = extract_apps_folder_aumid(&cand.launch_path).is_some();

        for p in &self.pinned {
            if p.is_divider() {
                continue;
            }
            if p.match_key == cand.match_key {
                return true;
            }
            let p_eff = p.target_exe.as_deref().unwrap_or(&p.launch_path);
            let p_aumid = normalize_aumid(p.aumid.as_deref());
            let p_is_uwp = extract_apps_folder_aumid(&p.launch_path).is_some();

            // 1. Exact AUMID match -> definitely the same app (handles UWP/Store/PWAs cleanly)
            if let (Some(pa), Some(ca)) = (p_aumid.as_deref(), cand_aumid.as_deref()) {
                if pa == ca {
                    return true;
                }
                if p_is_uwp
                    || cand_is_uwp
                    || aumids_are_strictly_separate(p_eff, Some(pa), cand_eff, Some(ca))
                {
                    continue;
                }
            } else if p_is_uwp
                || cand_is_uwp
                || aumids_are_strictly_separate(
                    p_eff,
                    p_aumid.as_deref(),
                    cand_eff,
                    cand_aumid.as_deref(),
                )
            {
                // Protect Store/UWP apps (`shell:AppsFolder\`), browser PWAs (`_crx_`), and
                // UWP hosts (`ApplicationFrameHost`) from falsely matching unrelated pins.
                continue;
            }

            // 2. Identical live target path (skip for browser proxy exes so two AUMID-less web apps
            //    both targeting `chrome_proxy.exe` never collapse onto each other!)
            if !crate::platform::shortcuts::is_browser_proxy_exe(Some(p_eff))
                && !crate::platform::shortcuts::is_browser_proxy_exe(Some(cand_eff))
            {
                let p_live = crate::platform::app_vault::resolve_live_path(p_eff)
                    .to_string_lossy()
                    .to_lowercase();
                if p_live == cand_live {
                    return true;
                }
            }

            // 3. Same-app executable match (versioned subdirs, launcher/stub exes like Firefox/Douyin/Quark)
            if are_same_app_exes(p_eff, p_aumid.as_deref(), cand_eff, cand_aumid.as_deref()) {
                return true;
            }
            // Also handle apps like Quark where pinned `.lnk` and taskbar `.lnk` carry differing
            // non-PWA/non-profile AUMIDs while targeting the exact same Win32 executable.
            if p_aumid.is_some()
                && cand_aumid.is_some()
                && !aumids_are_strictly_separate(
                    p_eff,
                    p_aumid.as_deref(),
                    cand_eff,
                    cand_aumid.as_deref(),
                )
                && are_same_app_exes(p_eff, None, cand_eff, None)
            {
                return true;
            }
        }
        false
    }

    /// Reads the current Windows native Taskbar pinned apps (strictly READ-ONLY on Windows) into
    /// DeskPad's isolated `DockPins\` backup and **merges** any missing apps into DeskPad's Dock
    /// WITHOUT removing existing Dock pins, folders, or dividers.
    /// Automatically backs up DeskPad's previous pinned list to `dock_pins_backup.json` when new
    /// items are added so the user can still revert with one click.
    pub fn clone_from_windows_taskbar(&mut self) -> Result<TaskbarMergeStats, String> {
        let pins_dir = Self::dock_pins_dir();
        let cloned = clone_windows_pinned_taskbar_into(&pins_dir);
        if cloned.is_empty() {
            return Err("系统任务栏暂无固定应用，已保留当前列表".to_string());
        }
        Self::save_snapshot(
            &Self::taskbar_clone_backup_path(),
            "windows_taskbar_clone",
            &cloned,
        );
        let prev_pinned = self.pinned.clone();
        let stats = self.merge_pinned_apps_in_memory(cloned);
        if stats.added > 0 {
            if !prev_pinned.is_empty() {
                Self::save_snapshot(
                    &Self::pre_clone_backup_path(),
                    "pre_clone_backup",
                    &prev_pinned,
                );
            }
            self.save();
        }
        Ok(stats)
    }

    /// Restores DeskPad's independent pinned backup saved prior to the last taskbar re-clone.
    pub fn restore_pre_clone_backup(&mut self) -> Result<usize, String> {
        let snap = Self::load_snapshot(&Self::pre_clone_backup_path())
            .ok_or_else(|| "未找到可还原的软件坞备份".to_string())?;
        if snap.pinned.is_empty() {
            return Err("备份列表为空".to_string());
        }
        self.pinned = snap.pinned;
        let _ = self.isolate_external_taskbar_pins();
        if self.show_dock_finder {
            let _ = self.remove_explorer_pins();
        }
        let count = self.pinned.len();
        self.save();
        Ok(count)
    }

    pub fn save_snapshot(path: &Path, source: &str, pinned: &[PinnedDockApp]) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let snap = DockPinSnapshot {
            saved_at_unix: now,
            source: source.to_string(),
            pinned: pinned.to_vec(),
        };
        let _ = crate::core::persistence::atomic_write_json(path, &snap, true);
    }

    pub fn load_snapshot(path: &Path) -> Option<DockPinSnapshot> {
        match crate::core::persistence::load_json_with_backup::<DockPinSnapshot>(path) {
            crate::core::persistence::LoadOutcome::Loaded(snap) => Some(snap),
            _ => None,
        }
    }

    pub fn save(&self) {
        if self.load_failed_io {
            return;
        }
        let path = Self::config_path();
        let _ = crate::core::persistence::atomic_write_json(&path, self, true);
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
        if let Some(raw_aumid) = extract_apps_folder_aumid(path) {
            let aumid_lower = raw_aumid.to_ascii_lowercase();
            let key = if aumid_lower == "microsoft.windows.explorer" {
                r"c:\windows\explorer.exe".to_string()
            } else {
                format!("aumid:{}", aumid_lower)
            };
            return self
                .pinned
                .iter()
                .find(|p| {
                    !p.is_divider()
                        && (p.match_key == key || p.aumid.as_deref() == Some(aumid_lower.as_str()))
                })
                .map(|p| p.match_key.clone());
        }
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
        let key_live = crate::platform::app_vault::resolve_live_path(eff)
            .to_string_lossy()
            .to_lowercase();

        for p in &self.pinned {
            if p.is_divider() {
                continue;
            }
            let p_eff = p.target_exe.as_deref().unwrap_or(&p.launch_path);
            let p_live = crate::platform::app_vault::resolve_live_path(p_eff)
                .to_string_lossy()
                .to_lowercase();
            let p_aumid = p.aumid.as_deref();
            // Never treat two shortcuts with explicitly different AUMIDs or distinct PWAs as identical!
            if let (Some(da), Some(pa)) = (drop_aumid.as_deref(), p_aumid) {
                if da != pa {
                    continue;
                }
                return Some(p.match_key.clone());
            }
            if aumids_are_strictly_separate(eff, drop_aumid.as_deref(), p_eff, p_aumid) {
                continue;
            }
            if crate::platform::shortcuts::is_browser_proxy_exe(Some(eff))
                && crate::platform::shortcuts::is_browser_proxy_exe(Some(p_eff))
                && !path.to_string_lossy().eq_ignore_ascii_case(&p.launch_path.to_string_lossy())
            {
                continue;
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
        // Support `shell:AppsFolder\<AUMID>` paths directly (for UWP / Store / MSIX apps)
        if let Some(raw_aumid) = extract_apps_folder_aumid(dropped) {
            let aumid_lower = raw_aumid.to_ascii_lowercase();
            if self.show_dock_finder && aumid_lower == "microsoft.windows.explorer" {
                return None;
            }
            let match_key = if aumid_lower == "microsoft.windows.explorer" {
                r"c:\windows\explorer.exe".to_string()
            } else {
                format!("aumid:{}", aumid_lower)
            };
            if let Some(existing) = self.pinned.iter().find(|p| {
                p.match_key == match_key || p.aumid.as_deref() == Some(aumid_lower.as_str())
            }) {
                return Some(existing.match_key.clone());
            }
            let name = custom_name
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| raw_aumid.clone());
            let (launch_path, target_exe) = if aumid_lower == "microsoft.windows.explorer" {
                let ex = PathBuf::from(r"C:\Windows\explorer.exe");
                (ex.clone(), Some(ex))
            } else {
                (PathBuf::from(format!("shell:AppsFolder\\{}", raw_aumid)), None)
            };
            self.insert_pinned_app_at(
                insert_idx,
                PinnedDockApp {
                    match_key: match_key.clone(),
                    name,
                    launch_path,
                    target_exe,
                    aumid: Some(aumid_lower),
                    is_separator: false,
                },
            );
            return Some(match_key);
        }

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

        let preliminary_key = compute_pin_match_key(dropped, target_exe.as_deref(), aumid.as_deref());

        // Safely mirror `.lnk` / `.url` / `.appref-ms` into DeskPad's isolated `DockPins\` folder
        // with collision-safe naming so deleting/modifying the Desktop or Windows Taskbar copy
        // NEVER breaks the pinned Dock icon!
        let launch_path = if matches!(ext.as_str(), "lnk" | "url" | "appref-ms") {
            mirror_shortcut_into_dir(dropped, &Self::dock_pins_dir(), &name, &preliminary_key)
        } else {
            dropped.to_path_buf()
        };

        let match_key = compute_pin_match_key(&launch_path, target_exe.as_deref(), aumid.as_deref());

        let app = PinnedDockApp {
            match_key: match_key.clone(),
            name,
            launch_path,
            target_exe,
            aumid,
            is_separator: false,
        };
        if self.show_dock_finder && is_explorer_pinned_item(&app) {
            return None;
        }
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
        } else if self.pinned_tray_keys.len() >= MAX_PINNED_TRAY_ICONS {
            // Enforce consistent 6-slot tray pin cap so pinned state always matches the bar 1:1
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

/// Returns `true` if a pinned Dock entry represents Windows File Explorer (`explorer.exe` /
/// `Microsoft.Windows.Explorer`), strictly excluding custom dividers and user-pinned folders.
pub fn is_explorer_pinned_item(p: &PinnedDockApp) -> bool {
    if p.is_divider() || p.launch_path.is_dir() {
        return false;
    }
    if normalize_aumid(p.aumid.as_deref()).as_deref() == Some("microsoft.windows.explorer") {
        return true;
    }
    if let Some(raw_aumid) = extract_apps_folder_aumid(&p.launch_path) {
        if raw_aumid.eq_ignore_ascii_case("microsoft.windows.explorer") {
            return true;
        }
    }
    let key_l = p.match_key.trim().to_ascii_lowercase();
    if key_l == "explorer.exe"
        || key_l.ends_with("\\explorer.exe")
        || key_l == "aumid:microsoft.windows.explorer"
    {
        return true;
    }
    if p.launch_path
        .file_name()
        .and_then(|s| s.to_str())
        .map(|s| s.eq_ignore_ascii_case("explorer.exe"))
        .unwrap_or(false)
    {
        return true;
    }
    if let Some(ref te) = p.target_exe {
        if te
            .file_name()
            .and_then(|s| s.to_str())
            .map(|s| s.eq_ignore_ascii_case("explorer.exe"))
            .unwrap_or(false)
            && is_file_explorer_shortcut(&p.name, Some(&p.launch_path), p.aumid.as_deref())
        {
            return true;
        }
    }
    false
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
        "chrome_proxy.exe",
        "msedge_proxy.exe",
        "brave_proxy.exe",
        "vivaldi_proxy.exe",
        "opera_proxy.exe",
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
/// (e.g. `douyin_launcher.exe`, `Update.exe`, `steamwebhelper.exe`,
/// `JianyingProLauncher.exe`) that spawns or partners with the main app process.
/// Explicitly excludes browser PWA proxies (`chrome_proxy.exe` / `msedge_proxy.exe`) so saved
/// web apps NEVER collapse into the main browser pin or each other!
pub fn is_launcher_or_helper_exe(path: &Path) -> bool {
    if crate::platform::shortcuts::is_browser_proxy_exe(Some(path)) {
        return false;
    }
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

/// Returns true when two apps share a generic multi-app host or explicit browser profile / PWA
/// identity (`ApplicationFrameHost.exe`, `WWAHost.exe`, `_crx_` PWAs, `.UserData.` profiles)
/// and must NEVER be merged across differing AUMIDs even as an unclaimed same-exe fallback.
pub fn aumids_are_strictly_separate(
    a_path: &Path,
    a_aumid: Option<&str>,
    b_path: &Path,
    b_aumid: Option<&str>,
) -> bool {
    let is_multi_host = |p: &Path| {
        if crate::platform::shortcuts::is_browser_proxy_exe(Some(p)) {
            return true;
        }
        p.file_name()
            .and_then(|n| n.to_str())
            .map(|n| {
                let l = n.to_ascii_lowercase();
                l == "applicationframehost.exe" || l == "wwahost.exe"
            })
            .unwrap_or(false)
    };
    if is_multi_host(a_path) || is_multi_host(b_path) {
        return true;
    }
    let na = normalize_aumid(a_aumid);
    let nb = normalize_aumid(b_aumid);
    let is_pwa_or_profile = |opt: Option<&str>| {
        opt.map(|s| s.contains("_crx_") || s.contains(".userdata."))
            .unwrap_or(false)
    };
    is_pwa_or_profile(na.as_deref()) || is_pwa_or_profile(nb.as_deref())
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
    // Browser PWA proxy stubs (`chrome_proxy.exe`, `msedge_proxy.exe`) without matching AUMIDs
    // must NEVER merge into the main browser or into another saved web app!
    if crate::platform::shortcuts::is_browser_proxy_exe(Some(a_path))
        || crate::platform::shortcuts::is_browser_proxy_exe(Some(b_path))
    {
        return false;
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

fn fnv1a_hash32(s: &str) -> u32 {
    let mut h: u32 = 0x811c9dc5;
    for b in s.as_bytes() {
        h ^= *b as u32;
        h = h.wrapping_mul(0x01000193);
    }
    h
}

pub(crate) fn is_under_windows_taskbar_pins_dir(path: &Path) -> bool {
    let norm = path.to_string_lossy().replace('/', "\\").to_ascii_lowercase();
    norm.contains("\\microsoft\\internet explorer\\quick launch\\user pinned\\")
}

fn compute_pin_match_key(
    launch_path: &Path,
    target_exe: Option<&Path>,
    aumid: Option<&str>,
) -> String {
    let is_proxy = crate::platform::shortcuts::is_browser_proxy_exe(target_exe);
    if let Some(a) = aumid {
        let a_lower = a.trim().to_ascii_lowercase();
        if a_lower == "microsoft.windows.explorer" {
            return r"c:\windows\explorer.exe".to_string();
        }
        let is_pwa_or_profile = a_lower.contains("_crx_") || a_lower.contains(".userdata.");
        if is_proxy
            || is_pwa_or_profile
            || (target_exe.is_none() && extract_apps_folder_aumid(launch_path).is_some())
        {
            return format!("aumid:{}", a_lower);
        }
    }
    // Proxy web-app shortcuts without an AUMID must key by their own `.lnk` path so multiple
    // saved webpages never collapse onto `chrome_proxy.exe`!
    if is_proxy {
        return launch_path.to_string_lossy().to_lowercase();
    }
    target_exe
        .map(|p| p.to_string_lossy().to_lowercase())
        .unwrap_or_else(|| launch_path.to_string_lossy().to_lowercase())
}

fn sanitize_filename_component(s: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| {
            if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = cleaned.trim().trim_end_matches('.');
    if trimmed.is_empty() {
        "Pin".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Copies a shortcut (`.lnk` / `.url` / `.appref-ms`) into DeskPad's own isolated `pins_dir`
/// with collision-safe naming so deleting or modifying the original shortcut on the Windows
/// Taskbar or Desktop NEVER breaks the cloned Dock pin (and vice versa).
pub(crate) fn mirror_shortcut_into_dir(
    source: &Path,
    pins_dir: &Path,
    fallback_name: &str,
    match_key: &str,
) -> PathBuf {
    if let Some(parent) = source.parent() {
        if parent
            .to_string_lossy()
            .eq_ignore_ascii_case(&pins_dir.to_string_lossy())
        {
            return source.to_path_buf();
        }
    }
    let _ = fs::create_dir_all(pins_dir);
    let ext = source
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty())
        .unwrap_or("lnk");
    let stem = source
        .file_stem()
        .and_then(|s| s.to_str())
        .map(sanitize_filename_component)
        .unwrap_or_else(|| sanitize_filename_component(fallback_name));

    let primary = pins_dir.join(format!("{}.{}", stem, ext));
    let dest = if primary.exists() {
        // Reuse `primary` only if it is already the same shortcut/app; otherwise use a deterministic hashed name
        let same_bytes = match (fs::read(source), fs::read(&primary)) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        };
        let same_app = if same_bytes {
            true
        } else if ext.eq_ignore_ascii_case("lnk") {
            let src_t = resolve_lnk_target(source);
            let dst_t = resolve_lnk_target(&primary);
            let src_a = resolve_lnk_aumid(source);
            let dst_a = resolve_lnk_aumid(&primary);
            match (src_a.as_deref(), dst_a.as_deref()) {
                (Some(sa), Some(da)) => sa == da,
                (Some(_), None) | (None, Some(_)) => false,
                (None, None) => {
                    if crate::platform::shortcuts::is_browser_proxy_exe(src_t.as_deref())
                        || crate::platform::shortcuts::is_browser_proxy_exe(dst_t.as_deref())
                    {
                        false
                    } else {
                        match (src_t.as_deref(), dst_t.as_deref()) {
                            (Some(st), Some(dt)) => st
                                .to_string_lossy()
                                .eq_ignore_ascii_case(&dt.to_string_lossy()),
                            _ => false,
                        }
                    }
                }
            }
        } else {
            false
        };
        if same_app {
            primary
        } else {
            pins_dir.join(format!("{}_{:08x}.{}", stem, fnv1a_hash32(match_key), ext))
        }
    } else {
        primary
    };

    if fs::copy(source, &dest).is_ok() {
        dest
    } else {
        source.to_path_buf()
    }
}

fn is_valid_pidl_bytes(bytes: &[u8]) -> bool {
    let mut off = 0usize;
    while let Some(hdr_end) = off.checked_add(2) {
        if hdr_end > bytes.len() {
            break;
        }
        let cb = u16::from_le_bytes([bytes[off], bytes[off + 1]]) as usize;
        if cb == 0 {
            return off > 0;
        }
        let Some(next) = off.checked_add(cb) else {
            return false;
        };
        if cb < 2 || next > bytes.len() {
            return false;
        }
        off = next;
    }
    false
}

/// Parses the Windows 7/10/11 `HKCU\Software\Microsoft\Windows\CurrentVersion\Explorer\Taskband`
/// `Favorites` `REG_BINARY` stream (`[0x00][u32 LE len][ITEMIDLIST bytes]... [0xFF]`) into
/// validated PIDL byte slices in exact left-to-right taskbar order.
pub(crate) fn parse_taskband_favorites_pidls(blob: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < blob.len() {
        let tag = blob[pos];
        if tag == 0xFF {
            break;
        }
        let Some(hdr_end) = pos.checked_add(5) else {
            break;
        };
        if tag != 0x00 || hdr_end > blob.len() {
            break;
        }
        let len = u32::from_le_bytes([
            blob[pos + 1],
            blob[pos + 2],
            blob[pos + 3],
            blob[pos + 4],
        ]) as usize;
        pos = hdr_end;
        let Some(end) = pos.checked_add(len) else {
            break;
        };
        if len < 2 || end > blob.len() {
            break;
        }
        let slice = &blob[pos..end];
        if is_valid_pidl_bytes(slice) {
            out.push(slice);
        }
        pos = end;
    }
    out
}

fn read_taskband_favorites_reg() -> Option<Vec<u8>> {
    unsafe {
        let subkey: Vec<u16> = r"Software\Microsoft\Windows\CurrentVersion\Explorer\Taskband"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let val_name: Vec<u16> = "Favorites"
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let mut size: u32 = 0;
        let rc = RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(val_name.as_ptr()),
            RRF_RT_REG_BINARY,
            None,
            None,
            Some(&mut size),
        );
        if rc.is_err() || size == 0 || size > 2 * 1024 * 1024 {
            return None;
        }
        let mut buf = vec![0u8; size as usize];
        let rc = RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            PCWSTR(val_name.as_ptr()),
            RRF_RT_REG_BINARY,
            None,
            Some(buf.as_mut_ptr() as *mut c_void),
            Some(&mut size),
        );
        if rc.is_err() {
            return None;
        }
        buf.truncate(size as usize);
        Some(buf)
    }
}

fn strip_shortcut_suffix(name: &str) -> String {
    let trimmed = name.trim();
    let lower = trimmed.to_ascii_lowercase();
    for suf in [".lnk", ".url", ".exe", ".appref-ms"] {
        if lower.ends_with(suf) && trimmed.len() > suf.len() {
            return trimmed[..trimmed.len() - suf.len()].trim().to_string();
        }
    }
    trimmed.to_string()
}

fn is_deskpad_item(name: &str, target_exe: Option<&Path>, aumid: Option<&str>) -> bool {
    if name.to_ascii_lowercase().contains("deskpad") {
        return true;
    }
    if let Some(exe) = target_exe {
        if exe
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.eq_ignore_ascii_case("deskpad.exe"))
            .unwrap_or(false)
        {
            return true;
        }
    }
    if let Some(a) = aumid {
        if a.to_ascii_lowercase().contains("deskpad") {
            return true;
        }
    }
    false
}

fn is_file_explorer_shortcut(name: &str, src_path: Option<&Path>, aumid: Option<&str>) -> bool {
    if let Some(a) = aumid {
        if a.eq_ignore_ascii_case("microsoft.windows.explorer") {
            return true;
        }
    }
    let name_l = name.trim().to_ascii_lowercase();
    if name_l == "file explorer" || name_l == "windows explorer" || name.trim() == "文件资源管理器" {
        return true;
    }
    if let Some(p) = src_path {
        if let Some(stem) = p.file_stem().and_then(|s| s.to_str()) {
            let sl = stem.trim().to_ascii_lowercase();
            if sl == "file explorer" || sl == "windows explorer" || stem.trim() == "文件资源管理器" {
                return true;
            }
        }
    }
    false
}

fn clone_shortcut_file_to_pinned(
    src_path: &Path,
    display_name: Option<String>,
    shell_aumid: Option<String>,
    pins_dir: &Path,
) -> Option<PinnedDockApp> {
    if !src_path.exists() {
        return None;
    }
    let ext = src_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    let stem = src_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("App")
        .to_string();
    let name = display_name
        .map(|s| strip_shortcut_suffix(&s))
        .filter(|s| !s.is_empty())
        .unwrap_or(stem);

    let mut target_exe = if ext == "lnk" {
        resolve_lnk_target(src_path)
    } else if ext == "exe" {
        Some(src_path.to_path_buf())
    } else {
        None
    };
    let mut aumid = if ext == "lnk" {
        resolve_lnk_aumid(src_path).or(shell_aumid)
    } else {
        shell_aumid
    };

    if is_deskpad_item(&name, target_exe.as_deref(), aumid.as_deref()) {
        return None;
    }

    if target_exe.is_none() && is_file_explorer_shortcut(&name, Some(src_path), aumid.as_deref()) {
        let explorer = PathBuf::from(r"C:\Windows\explorer.exe");
        if explorer.exists() {
            target_exe = Some(explorer);
            if aumid.is_none() {
                aumid = Some("microsoft.windows.explorer".to_string());
            }
        }
    }

    let prelim_key = compute_pin_match_key(src_path, target_exe.as_deref(), aumid.as_deref());
    let launch_path = if matches!(ext.as_str(), "lnk" | "url" | "appref-ms") {
        mirror_shortcut_into_dir(src_path, pins_dir, &name, &prelim_key)
    } else {
        src_path.to_path_buf()
    };
    let match_key = compute_pin_match_key(&launch_path, target_exe.as_deref(), aumid.as_deref());

    Some(PinnedDockApp {
        match_key,
        name,
        launch_path,
        target_exe,
        aumid,
        is_separator: false,
    })
}

fn parse_aumid_from_parsing_name(parsing: &str) -> Option<String> {
    let trimmed = parsing.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    // Standard AppsFolder parsing forms:
    //   `::{4234D49B-0245-4DF3-B780-3893943456E1}\Microsoft.WindowsStore_8wekyb3d8bbwe!App`
    //   `shell:AppsFolder\Microsoft.WindowsTerminal_8wekyb3d8bbwe!App`
    if let Some(pos) = lower.find("4234d49b-0245-4df3-b780-3893943456e1}\\") {
        let rest = trimmed[pos + "4234d49b-0245-4df3-b780-3893943456e1}\\".len()..].trim();
        if !rest.is_empty() {
            return Some(rest.to_string());
        }
    }
    if let Some(rest) = lower.strip_prefix("shell:appsfolder\\") {
        let raw = trimmed[trimmed.len() - rest.len()..].trim();
        if !raw.is_empty() {
            return Some(raw.to_string());
        }
    }
    // Packaged AppUserModelID directly (e.g. `Vendor.App_hash!App`)
    if trimmed.contains('!') && !trimmed.contains('\\') && !trimmed.contains('/') {
        return Some(trimmed.to_string());
    }
    None
}

unsafe fn shell_item_display_name(
    item: &IShellItem,
    sigdn: windows::Win32::UI::Shell::SIGDN,
) -> Option<String> {
    let pwstr = item.GetDisplayName(sigdn).ok()?;
    let s = pwstr.to_string().ok();
    CoTaskMemFree(Some(pwstr.0 as *const c_void));
    s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
}

unsafe fn pinned_item_from_pidl(
    pidl: *const ITEMIDLIST,
    pins_dir: &Path,
) -> Option<PinnedDockApp> {
    if pidl.is_null() {
        return None;
    }
    let item: IShellItem = SHCreateItemFromIDList(pidl).ok()?;
    let display_name = shell_item_display_name(&item, SIGDN_NORMALDISPLAY);
    let raw_shell_aumid = item.cast::<IShellItem2>().ok().and_then(|item2| {
        let pwstr = item2.GetString(&PKEY_APP_USER_MODEL_ID).ok()?;
        let s = pwstr.to_string().ok();
        CoTaskMemFree(Some(pwstr.0 as *const c_void));
        s.map(|v| v.trim().to_string()).filter(|v| !v.is_empty())
    });
    let shell_aumid_lower = raw_shell_aumid.as_deref().map(|s| s.to_ascii_lowercase());

    // 1. Filesystem shortcut / executable (Win32 apps pinned under User Pinned\TaskBar)
    if let Some(fs_path) = shell_item_display_name(&item, SIGDN_FILESYSPATH) {
        let p = PathBuf::from(&fs_path);
        if p.exists() {
            return clone_shortcut_file_to_pinned(&p, display_name, shell_aumid_lower, pins_dir);
        }
    }

    // 2. Packaged UWP / MSIX / Store / AppsFolder app (no `.lnk` file on disk!)
    let raw_aumid = raw_shell_aumid.or_else(|| {
        shell_item_display_name(&item, SIGDN_DESKTOPABSOLUTEPARSING)
            .and_then(|p| parse_aumid_from_parsing_name(&p))
    })?;
    let aumid_lower = raw_aumid.to_ascii_lowercase();
    let name = display_name
        .map(|s| strip_shortcut_suffix(&s))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| raw_aumid.clone());

    if is_deskpad_item(&name, None, Some(&aumid_lower)) {
        return None;
    }

    if aumid_lower == "microsoft.windows.explorer"
        || is_file_explorer_shortcut(&name, None, Some(&aumid_lower))
    {
        let explorer = PathBuf::from(r"C:\Windows\explorer.exe");
        if explorer.exists() {
            return Some(PinnedDockApp {
                match_key: explorer.to_string_lossy().to_lowercase(),
                name,
                launch_path: explorer.clone(),
                target_exe: Some(explorer),
                aumid: Some("microsoft.windows.explorer".to_string()),
                is_separator: false,
            });
        }
    }

    Some(PinnedDockApp {
        match_key: format!("aumid:{}", aumid_lower),
        name,
        launch_path: PathBuf::from(format!("shell:AppsFolder\\{}", raw_aumid)),
        target_exe: None,
        aumid: Some(aumid_lower),
        is_separator: false,
    })
}

/// Tier 1 (Gold Standard): Enumerates Windows 10/11 native Taskbar pinned items in exact
/// left-to-right order via Shell COM `CLSID_TaskbandPin` -> `IPinnedList3::EnumObjects`.
/// Strictly READ-ONLY: never modifies the native Windows taskbar.
fn enumerate_via_ipinned_list3(pins_dir: &Path) -> Option<Vec<PinnedDockApp>> {
    unsafe {
        let unk: IUnknown = CoCreateInstance(&CLSID_TASKBAND_PIN, None, CLSCTX_ALL).ok()?;
        let mut raw_pinned: *mut c_void = std::ptr::null_mut();
        let qi = unk.vtable().QueryInterface;
        let mut hr = qi(unk.as_raw(), &IID_IPINNED_LIST3, &mut raw_pinned);
        if hr.is_err() || raw_pinned.is_null() {
            raw_pinned = std::ptr::null_mut();
            hr = qi(unk.as_raw(), &IID_IPINNED_LIST2, &mut raw_pinned);
        }
        if hr.is_err() || raw_pinned.is_null() {
            return None;
        }

        let vtbl = *(raw_pinned as *const *const *const c_void);
        let enum_objects: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT =
            std::mem::transmute(*vtbl.add(3));
        let release: unsafe extern "system" fn(*mut c_void) -> u32 =
            std::mem::transmute(*vtbl.add(2));

        let mut raw_enum: *mut c_void = std::ptr::null_mut();
        let hr_enum = enum_objects(raw_pinned, &mut raw_enum);
        release(raw_pinned);
        if hr_enum.is_err() || raw_enum.is_null() {
            return None;
        }

        let enum_list = IEnumFullIDList::from_raw(raw_enum);
        let mut items = Vec::new();
        loop {
            let mut slot: [*mut ITEMIDLIST; 1] = [std::ptr::null_mut()];
            let mut fetched: u32 = 0;
            let res = enum_list.Next(&mut slot, Some(&mut fetched));
            if res.is_err() || fetched == 0 || slot[0].is_null() {
                break;
            }
            let pidl = slot[0];
            if let Some(item) = pinned_item_from_pidl(pidl as *const ITEMIDLIST, pins_dir) {
                items.push(item);
            }
            CoTaskMemFree(Some(pidl as *const c_void));
            if res.0 != 0 {
                // S_FALSE (1) means end of enumeration
                break;
            }
        }
        Some(items)
    }
}

fn push_unique_cloned_item(items: &mut Vec<PinnedDockApp>, cand: PinnedDockApp) {
    let dup = items.iter().any(|existing| {
        if existing.match_key == cand.match_key {
            return true;
        }
        if let (Some(ea), Some(ca)) = (existing.aumid.as_deref(), cand.aumid.as_deref()) {
            return ea == ca;
        }
        let ep = existing.target_exe.as_deref().unwrap_or(&existing.launch_path);
        let cp = cand.target_exe.as_deref().unwrap_or(&cand.launch_path);
        are_same_app_exes(ep, existing.aumid.as_deref(), cp, cand.aumid.as_deref())
    });
    if !dup {
        items.push(cand);
    }
}

/// Clones all applications currently pinned to the native Windows 11 Taskbar into DeskPad's
/// isolated `pins_dir` backup directory in exact left-to-right order (Win32 `.lnk` + UWP/Store).
/// Strictly read-only on Windows Taskbar — subsequent edits in either taskbar never affect the other!
pub fn clone_windows_pinned_taskbar_into(pins_dir: &Path) -> Vec<PinnedDockApp> {
    let mut items = Vec::new();

    // Tier 1: Windows Shell COM `IPinnedList3::EnumObjects` (authoritative order + UWP + Win32)
    if let Some(com_items) = enumerate_via_ipinned_list3(pins_dir) {
        for it in com_items {
            push_unique_cloned_item(&mut items, it);
        }
    }

    // Tier 2: Registry `Taskband\Favorites` PIDL stream fallback
    if items.is_empty() {
        if let Some(blob) = read_taskband_favorites_reg() {
            for pidl_bytes in parse_taskband_favorites_pidls(&blob) {
                if let Some(it) = unsafe {
                    pinned_item_from_pidl(pidl_bytes.as_ptr() as *const ITEMIDLIST, pins_dir)
                } {
                    push_unique_cloned_item(&mut items, it);
                }
            }
        }
    }

    // Tier 3: Filesystem `%APPDATA%\...\User Pinned\TaskBar\*.lnk` fallback & completeness merge
    if let Some(appdata) = std::env::var_os("APPDATA") {
        let pin_dir = PathBuf::from(appdata)
            .join("Microsoft")
            .join("Internet Explorer")
            .join("Quick Launch")
            .join("User Pinned")
            .join("TaskBar");
        if let Ok(rd) = fs::read_dir(&pin_dir) {
            let mut entries: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.extension()
                        .and_then(|e| e.to_str())
                        .map(|e| e.eq_ignore_ascii_case("lnk") || e.eq_ignore_ascii_case("url"))
                        .unwrap_or(false)
                })
                .collect();
            entries.sort();
            for path in entries {
                if let Some(it) = clone_shortcut_file_to_pinned(&path, None, None, pins_dir) {
                    push_unique_cloned_item(&mut items, it);
                }
            }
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
        persist
            .Load(PCWSTR(wide.as_ptr()), STGM_READ | STGM_SHARE_DENY_NONE)
            .ok()?;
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
        persist
            .Load(PCWSTR(wide.as_ptr()), STGM_READ | STGM_SHARE_DENY_NONE)
            .ok()?;
        let store: IPropertyStore = link.cast().ok()?;
        let pv = store.GetValue(&PKEY_APP_USER_MODEL_ID).ok()?;
        let s = pv.to_string().trim().to_ascii_lowercase();
        if s.is_empty() { None } else { Some(s) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_proxy_web_apps_without_aumid_never_merge_with_browser_or_each_other() {
        let proxy = Path::new(r"c:\program files\google\chrome\application\chrome_proxy.exe");
        let chrome = Path::new(r"c:\program files\google\chrome\application\chrome.exe");
        let edge_proxy =
            Path::new(r"c:\program files (x86)\microsoft\edge\application\msedge_proxy.exe");
        let edge = Path::new(r"c:\program files (x86)\microsoft\edge\application\msedge.exe");

        assert!(!are_same_app_exes(proxy, None, chrome, None));
        assert!(!are_same_app_exes(chrome, None, proxy, None));
        assert!(!are_same_app_exes(proxy, None, proxy, None));
        assert!(!are_same_app_exes(edge_proxy, None, edge, None));
        assert!(!are_same_app_exes(edge_proxy, None, edge_proxy, None));
        // Only matching AUMIDs may unify two proxy windows of the SAME PWA
        assert!(are_same_app_exes(
            proxy,
            Some("chrome._crx_abcdefghijklmno"),
            proxy,
            Some("chrome._crx_abcdefghijklmno")
        ));
        assert!(!are_same_app_exes(
            proxy,
            Some("chrome._crx_abcdefghijklmno"),
            proxy,
            Some("chrome._crx_zzzzzzzzzzzzzzz")
        ));
    }

    #[test]
    fn hotkey_spec_validates_formats_and_roundtrips_json() {
        let def_ss = HotkeySpec::default_screenshot();
        assert!(def_ss.is_valid());
        assert_eq!(def_ss.display_label(), "Alt + A");

        let def_cb = HotkeySpec::default_clipboard();
        assert!(def_cb.is_valid());
        assert_eq!(def_cb.display_label(), "Alt + V");

        // Single F1 or PrintScreen allowed cleanly (Snipaste / PixPin habit!)
        let f1 = HotkeySpec::from_recorded_key(0x70, false, false, false, false).expect("F1 valid");
        assert_eq!(f1.display_label(), "F1");
        let prtsc =
            HotkeySpec::from_recorded_key(0x2C, false, false, false, false).expect("PrtSc valid");
        assert_eq!(prtsc.display_label(), "PrtSc");

        // Bare letter 'A' without modifiers or bare modifier key must be rejected!
        assert!(HotkeySpec::from_recorded_key(0x41, false, false, false, false).is_none());
        assert!(HotkeySpec::from_recorded_key(0x11, true, false, false, false).is_none());
        assert!(HotkeySpec::from_recorded_key(0x1B, false, false, false, false).is_none());

        // Combo formatting + disabled label
        let combo =
            HotkeySpec::from_recorded_key(0x41, true, false, true, false).expect("Ctrl+Shift+A");
        assert_eq!(combo.display_label(), "Ctrl + Shift + A");
        assert_eq!(HotkeySpec::disabled().display_label(), "未设置");
        assert!(!HotkeySpec::disabled().is_valid());

        // JSON roundtrip
        let json = serde_json::to_string(&combo).unwrap();
        let back: HotkeySpec = serde_json::from_str(&json).unwrap();
        assert_eq!(back, combo);
    }

    #[test]
    fn pidl_parser_handles_u32_max_overflow_and_unknown_enum_variants_gracefully() {
        // Malformed Favorites blob claiming u32::MAX length must NEVER wrap/panic!
        let bad_blob = [0x00u8, 0xFF, 0xFF, 0xFF, 0xFF, 0x04, 0x00, 0x00, 0x00];
        assert!(parse_taskband_favorites_pidls(&bad_blob).is_empty());
        assert!(!is_valid_pidl_bytes(&[0xFF, 0xFF]));

        // Future/unknown enum variants in dock_config.json must fall back cleanly instead of failing load!
        let json = r#"{
            "theme_mode": "future_neon_theme",
            "dock_theme_mode": "future_dock_theme",
            "hot_corners": {
                "top_left": "future_ai_agent",
                "top_right": "launchpad",
                "bottom_left": "off",
                "bottom_right": "unknown_action"
            }
        }"#;
        let cfg: DockConfig = serde_json::from_str(json).expect("unknown variants should fall back cleanly");
        assert_eq!(cfg.theme_mode, ThemeMode::Auto);
        assert_eq!(cfg.dock_theme_mode, DockThemeMode::Auto);
        assert_eq!(cfg.hot_corners.top_left, HotCornerAction::Off);
        assert_eq!(cfg.hot_corners.top_right, HotCornerAction::Launchpad);
        assert_eq!(cfg.hot_corners.bottom_right, HotCornerAction::Off);
    }

    #[test]
    fn dock_theme_mode_roundtrips_json_and_cycles_labels() {
        assert_eq!(DockThemeMode::default(), DockThemeMode::Auto);
        assert_eq!(DockThemeMode::Auto.label(), "跟随外观");
        assert_eq!(DockThemeMode::Light.label(), "晶透原色");
        assert_eq!(DockThemeMode::Dark.label(), "暗色玻璃");

        // Cycle order: Auto -> Dark -> Light -> Auto
        assert_eq!(DockThemeMode::Auto.next(), DockThemeMode::Dark);
        assert_eq!(DockThemeMode::Dark.next(), DockThemeMode::Light);
        assert_eq!(DockThemeMode::Light.next(), DockThemeMode::Auto);

        // Quick-flip from right-click menu always flips immediately away from current visual state
        assert_eq!(DockThemeMode::Auto.next_flipping(true), DockThemeMode::Light);
        assert_eq!(DockThemeMode::Auto.next_flipping(false), DockThemeMode::Dark);
        assert_eq!(DockThemeMode::Dark.next_flipping(true), DockThemeMode::Light);
        assert_eq!(DockThemeMode::Light.next_flipping(false), DockThemeMode::Dark);
        assert_eq!(DockThemeMode::Auto.menu_trailing_label(true), "跟随外观 · 暗色");
        assert_eq!(DockThemeMode::Auto.menu_trailing_label(false), "跟随外观 · 晶透");

        for (mode, expected_json) in [
            (DockThemeMode::Auto, "\"auto\""),
            (DockThemeMode::Light, "\"light\""),
            (DockThemeMode::Dark, "\"dark\""),
        ] {
            let serialized = serde_json::to_string(&mode).expect("serialize DockThemeMode");
            assert_eq!(serialized, expected_json);
            let parsed: DockThemeMode = serde_json::from_str(&serialized).expect("deserialize DockThemeMode");
            assert_eq!(parsed, mode);
        }

        // Legacy configs missing `dock_theme_mode` default cleanly to `Auto`
        let legacy: DockConfig = serde_json::from_str("{}").expect("legacy DockConfig");
        assert_eq!(legacy.dock_theme_mode, DockThemeMode::Auto);
    }

    #[test]
    fn taskbar_clone_merges_without_removing_existing_dock_pins_or_right_folders() {
        let mk_app = |key: &str, name: &str, path: &str, exe: Option<&str>, aumid: Option<&str>| {
            PinnedDockApp {
                match_key: key.to_string(),
                name: name.to_string(),
                launch_path: PathBuf::from(path),
                target_exe: exe.map(PathBuf::from),
                aumid: aumid.map(String::from),
                is_separator: false,
            }
        };
        let mk_sep = |id: &str| PinnedDockApp {
            match_key: format!("sep:{}", id),
            name: "分类竖条".to_string(),
            launch_path: PathBuf::new(),
            target_exe: None,
            aumid: None,
            is_separator: true,
        };

        let mut cfg = DockConfig::default();
        cfg.show_launchpad_divider = false;
        cfg.pinned = vec![
            mk_sep("leading"),
            mk_app(
                r"c:\program files\google\chrome\application\chrome.exe",
                "Google Chrome",
                r"C:\DockPins\Chrome.lnk",
                Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
                None,
            ),
            // Dock-only app NOT present on Windows taskbar -> MUST stay intact!
            mk_app(
                r"d:\users\test\appdata\local\programs\quark\quark.exe",
                "夸克网盘",
                r"C:\DockPins\夸克网盘.lnk",
                Some(r"D:\Users\test\AppData\Local\Programs\Quark\quark.exe"),
                Some("quarkclouddrive_12345"),
            ),
            mk_app(
                "aumid:microsoft.windowscalculator_8wekyb3d8bbwe!app",
                "计算器",
                r"shell:AppsFolder\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App",
                None,
                Some("microsoft.windowscalculator_8wekyb3d8bbwe!app"),
            ),
            mk_sep("right"),
            mk_app(
                r"c:\users\test\downloads",
                "Downloads",
                r"C:\Users\test\Downloads",
                None,
                None,
            ),
        ];

        // Incoming Windows taskbar pins:
        // - Chrome (already in Dock -> skip)
        // - Quark versioned exe with different non-PWA AUMID (already in Dock -> skip)
        // - Edge (new -> insert BEFORE right divider!)
        // - Chrome PWA `_crx_` (distinct from plain Chrome -> insert BEFORE right divider!)
        // - Notepad UWP (distinct from Calculator UWP -> insert BEFORE right divider!)
        let incoming = vec![
            mk_app(
                r"c:\program files\google\chrome\application\chrome.exe",
                "Chrome",
                r"C:\DockPins\Chrome_tb.lnk",
                Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
                None,
            ),
            mk_app(
                r"d:\users\test\appdata\local\programs\quark\7.7.0.1113\quark.exe",
                "夸克",
                r"C:\DockPins\Quark_tb.lnk",
                Some(r"D:\Users\test\AppData\Local\Programs\Quark\7.7.0.1113\quark.exe"),
                Some("quark"),
            ),
            mk_app(
                r"c:\program files (x86)\microsoft\edge\application\msedge.exe",
                "Microsoft Edge",
                r"C:\DockPins\Edge.lnk",
                Some(r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe"),
                None,
            ),
            mk_app(
                "aumid:chrome._crx_abcdef123456",
                "YouTube PWA",
                r"C:\DockPins\YouTube.lnk",
                Some(r"C:\Program Files\Google\Chrome\Application\chrome.exe"),
                Some("chrome._crx_abcdef123456"),
            ),
            mk_app(
                "aumid:microsoft.windowsnotepad_8wekyb3d8bbwe!app",
                "记事本",
                r"shell:AppsFolder\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App",
                None,
                Some("microsoft.windowsnotepad_8wekyb3d8bbwe!app"),
            ),
        ];

        let stats = cfg.merge_pinned_apps_in_memory(incoming.clone());
        assert_eq!(stats.added, 3);
        assert_eq!(stats.skipped, 2);
        assert_eq!(stats.total_scanned, 5);

        let names: Vec<&str> = cfg.pinned.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "分类竖条",
                "Google Chrome",
                "夸克网盘",
                "计算器",
                "Microsoft Edge",
                "YouTube PWA",
                "记事本",
                "分类竖条",
                "Downloads",
            ]
        );

        // Second merge with same incoming list must be 100% idempotent (0 added, 5 skipped)
        let stats2 = cfg.merge_pinned_apps_in_memory(incoming);
        assert_eq!(stats2.added, 0);
        assert_eq!(stats2.skipped, 5);
        assert_eq!(cfg.pinned.len(), 9);
    }

    #[test]
    fn builtin_finder_deduplicates_explorer_pins_without_touching_pinned_folders() {
        let mk = |key: &str, name: &str, path: &str, exe: Option<&str>, aumid: Option<&str>| {
            PinnedDockApp {
                match_key: key.to_string(),
                name: name.to_string(),
                launch_path: PathBuf::from(path),
                target_exe: exe.map(PathBuf::from),
                aumid: aumid.map(String::from),
                is_separator: false,
            }
        };

        let explorer_exe = mk(
            r"c:\windows\explorer.exe",
            "文件资源管理器",
            r"C:\Windows\explorer.exe",
            Some(r"C:\Windows\explorer.exe"),
            Some("microsoft.windows.explorer"),
        );
        let explorer_uwp = mk(
            "aumid:microsoft.windows.explorer",
            "File Explorer",
            r"shell:AppsFolder\Microsoft.Windows.Explorer",
            None,
            Some("microsoft.windows.explorer"),
        );
        // Real existing directory (e.g. C:\Windows) MUST NEVER be treated as File Explorer pin
        let pinned_dir = mk(
            r"c:\windows",
            "Windows",
            r"C:\Windows",
            None,
            None,
        );
        let sep = PinnedDockApp::new_divider();

        assert!(is_explorer_pinned_item(&explorer_exe));
        assert!(is_explorer_pinned_item(&explorer_uwp));
        assert!(!is_explorer_pinned_item(&pinned_dir));
        assert!(!is_explorer_pinned_item(&sep));

        // When built-in Finder is enabled (default), taskbar merge skips Explorer while keeping other apps
        let mut cfg = DockConfig::default();
        assert!(cfg.show_dock_finder);
        cfg.pinned = vec![pinned_dir.clone(), sep.clone()];
        let stats = cfg.merge_pinned_apps_in_memory(vec![explorer_exe.clone(), explorer_uwp.clone()]);
        assert_eq!(stats.added, 0);
        assert_eq!(stats.skipped, 2);
        assert_eq!(cfg.pinned.len(), 2);

        // Removing legacy Explorer pins preserves folders & dividers
        cfg.pinned.push(explorer_exe.clone());
        assert!(cfg.remove_explorer_pins());
        assert_eq!(cfg.pinned.len(), 2);
        assert!(!cfg.remove_explorer_pins());

        // When built-in Finder is disabled, taskbar merge allows pinning Explorer again
        cfg.show_dock_finder = false;
        let stats_off = cfg.merge_pinned_apps_in_memory(vec![explorer_exe]);
        assert_eq!(stats_off.added, 1);
        assert_eq!(stats_off.skipped, 0);
        assert_eq!(cfg.pinned.len(), 3);
    }

    #[test]
    fn qa15_tray_pin_limit_stays_consistent_between_config_and_bar() {
        let mut cfg = DockConfig {
            load_failed_io: true, // never write to live user config
            ..DockConfig::default()
        };
        for i in 1..=6 {
            assert!(
                cfg.toggle_tray_pin(&format!("tray_app_{}", i)),
                "pinning tray #{} should succeed",
                i
            );
        }
        assert_eq!(cfg.pinned_tray_keys.len(), 6);
        // 7th tray icon MUST NOT silently mark as pinned when the bar caps display at 6!
        assert!(
            !cfg.toggle_tray_pin("tray_app_7"),
            "7th tray pin must be rejected when max 6 tray slots are occupied"
        );
        assert_eq!(cfg.pinned_tray_keys.len(), 6);
        assert!(!cfg.pinned_tray_keys.iter().any(|k| k == "tray_app_7"));
        // Unpinning one frees a slot for tray_app_7 cleanly
        assert!(!cfg.toggle_tray_pin("tray_app_1"));
        assert!(cfg.toggle_tray_pin("tray_app_7"));
        assert_eq!(cfg.pinned_tray_keys.len(), 6);
    }
}
