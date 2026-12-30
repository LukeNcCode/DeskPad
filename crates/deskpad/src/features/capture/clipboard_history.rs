//! Persistent Liquid Glass Clipboard History Manager & Floating Overlay (`Alt + V` customizable):
//! - Zero-polling kernel `WM_CLIPBOARDUPDATE` recording (0% idle CPU, 0% idle GPU).
//! - Persists text, lossless PNG images, and file paths under `%LOCALAPPDATA%\DeskPad\Clipboard\`.
//! - Automatically skips Windows privacy exclusion formats and password managers.
//! - Supports Chinese Pinyin + substring search, category filters, favorite pinning, instant
//!   auto-paste into the previous foreground app, plain-text paste (`Shift+Enter`), and one-click
//!   floating screen Pin (`贴图`) directly from any historical image!

use std::cell::RefCell;
use std::collections::HashSet;
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{FILETIME, HWND, LPARAM, LRESULT, POINT, RECT, SYSTEMTIME, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Dwm::{
    DWMWA_BORDER_COLOR, DWMWA_USE_IMMERSIVE_DARK_MODE, DWMWA_WINDOW_CORNER_PREFERENCE,
    DWMWCP_ROUND, DwmExtendFrameIntoClientArea, DwmSetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MONITORINFO, MONITOR_DEFAULTTONEAREST, MonitorFromPoint, ValidateRect,
};
use windows::Win32::Storage::FileSystem::FileTimeToLocalFileTime;
use windows::Win32::System::Time::FileTimeToSystemTime;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::Ime::{
    CFS_POINT, COMPOSITIONFORM, GCS_COMPSTR, GCS_RESULTSTR, ImmGetCompositionStringW,
    ImmGetContext, ImmReleaseContext, ImmSetCompositionWindow,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyState, SetFocus, VIRTUAL_KEY, VK_BACK, VK_C, VK_CONTROL, VK_DELETE,
    VK_DOWN, VK_END, VK_ESCAPE, VK_HOME, VK_LBUTTON, VK_LEFT, VK_MBUTTON, VK_NEXT, VK_P, VK_PRIOR,
    VK_RBUTTON, VK_RETURN, VK_RIGHT, VK_SHIFT, VK_TAB, VK_UP, VK_V,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, BringWindowToTop, CreateWindowExW, DefWindowProcW,
    DestroyWindow, GetCursorPos, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId,
    HWND_TOPMOST, IDC_ARROW, IDC_HAND, IDC_IBEAM, IsHungAppWindow, KillTimer, LoadCursorW,
    PostMessageW, RegisterClassW, SWP_SHOWWINDOW, SW_HIDE, SW_SHOW, SetCursor,
    SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, WA_INACTIVE, WM_ACTIVATE, WM_CHAR,
    WM_CLOSE, WM_DESTROY, WM_DWMCOMPOSITIONCHANGED, WM_IME_COMPOSITION, WM_IME_ENDCOMPOSITION,
    WM_IME_STARTCOMPOSITION, WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL,
    WM_PAINT, WM_SETCURSOR, WM_TIMER, WNDCLASSW, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_POPUP,
};

use crate::graphics::icon_loader::IconPixels;
use crate::graphics::image_codec::{self, ClipboardPayload};
use crate::core::ipc::WM_DESKPAD_PIN_IMAGE;
use crate::graphics::liquid_glass::{LiquidGlassRenderer, SharedGpuContext};
use crate::core::persistence::{self, LoadOutcome};
use crate::graphics::renderer::{point_in_rect, rect, rgba};
use crate::features::launchpad::search;
use crate::core::theme::PanelPalette;
use crate::core::win32_util::{self, OwnedHwnd};

const CLIPBOARD_CLASS: PCWSTR = w!("DeskPad_Clipboard_Panel_v1");
const CLIP_CARET_TIMER: usize = 601;
const CLIP_TOAST_TIMER: usize = 602;
const CLIP_OUTSIDE_TIMER: usize = 603;

const MAX_UNPINNED_ITEMS: usize = 120;
const MAX_PINNED_ITEMS: usize = 200;
const MAX_TEXT_BYTES: usize = 256 * 1024;
const INLINE_TEXT_THRESHOLD_BYTES: usize = 4 * 1024;
const MAX_RESIDENT_TEXT_BYTES: usize = 2 * 1024 * 1024;
const PANEL_W_DIP: f32 = 448.0;
const PANEL_H_DIP: f32 = 556.0;
const HEADER_H_DIP: f32 = 52.0;
const TABS_H_DIP: f32 = 36.0;
const FOOTER_H_DIP: f32 = 28.0;

static ENTRY_SEQ: AtomicU64 = AtomicU64::new(1);

const DPAPI_IMAGE_MAGIC: &[u8; 5] = b"DPCE1";
const DPAPI_TEXT_MAGIC: &[u8; 5] = b"DPCT1";
const MAX_CLIPBOARD_TEXT_FILE_BYTES: u64 = (MAX_TEXT_BYTES as u64) + 64 * 1024;

/// Strictly validates an archived text payload filename to prevent path traversal (`..`, absolute
/// paths, alternate data streams `:`, or subdirectories).
pub fn is_safe_text_filename(name: &str) -> bool {
    if name.is_empty() || name.len() > 128 || name.contains("..") {
        return false;
    }
    if !name.to_ascii_lowercase().ends_with(".bin") {
        return false;
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return false;
    }
    let mut comps = Path::new(name).components();
    matches!(comps.next(), Some(Component::Normal(_))) && comps.next().is_none()
}

/// Strictly validates an archival image filename to prevent path traversal (`..`, absolute paths,
/// alternate data streams `:`, or subdirectories) when elevated `deskpad.exe` reads/deletes images.
pub fn is_safe_image_filename(name: &str) -> bool {
    if name.is_empty() || name.len() > 128 || name.contains("..") {
        return false;
    }
    if !name.to_ascii_lowercase().ends_with(".png") {
        return false;
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return false;
    }
    let mut comps = Path::new(name).components();
    matches!(comps.next(), Some(Component::Normal(_))) && comps.next().is_none()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClipboardKind {
    Text,
    Image,
    Files,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClipboardFilter {
    All,
    Text,
    Image,
    Files,
    Pinned,
}

impl ClipboardFilter {
    const ALL: [Self; 5] = [Self::All, Self::Text, Self::Image, Self::Files, Self::Pinned];

    fn label(self) -> &'static str {
        match self {
            Self::All => "全部",
            Self::Text => "文本",
            Self::Image => "图片",
            Self::Files => "文件",
            Self::Pinned => "收藏",
        }
    }

    fn next(self) -> Self {
        match self {
            Self::All => Self::Text,
            Self::Text => Self::Image,
            Self::Image => Self::Files,
            Self::Files => Self::Pinned,
            Self::Pinned => Self::All,
        }
    }

    fn matches(self, entry: &ClipboardEntry) -> bool {
        match self {
            Self::All => true,
            Self::Text => entry.kind == ClipboardKind::Text,
            Self::Image => entry.kind == ClipboardKind::Image,
            Self::Files => entry.kind == ClipboardKind::Files,
            Self::Pinned => entry.pinned,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipboardEntry {
    pub id: u64,
    pub kind: ClipboardKind,
    pub created_unix: u64,
    #[serde(default)]
    pub pinned: bool,
    pub content_hash: u64,
    #[serde(default)]
    pub source_app: String,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub text_file: Option<String>,
    #[serde(default)]
    pub text_preview: Option<String>,
    #[serde(default)]
    pub text_char_count: Option<usize>,
    #[serde(default)]
    pub text_byte_len: usize,
    #[serde(default)]
    pub files: Vec<PathBuf>,
    #[serde(default)]
    pub image_file: Option<String>,
    #[serde(default)]
    pub img_w: u32,
    #[serde(default)]
    pub img_h: u32,
}

impl ClipboardEntry {
    pub fn display_char_count(&self) -> usize {
        self.text_char_count
            .unwrap_or_else(|| self.text.as_deref().map(|t| t.chars().count()).unwrap_or(0))
    }

    pub fn plain_text_representation(&self) -> Option<String> {
        match self.kind {
            ClipboardKind::Text => self.text.clone(),
            ClipboardKind::Files => {
                if self.files.is_empty() {
                    None
                } else {
                    Some(
                        self.files
                            .iter()
                            .map(|p| p.to_string_lossy().into_owned())
                            .collect::<Vec<_>>()
                            .join("\r\n"),
                    )
                }
            }
            ClipboardKind::Image => None,
        }
    }

    fn preview_lines(&self) -> (String, String) {
        match self.kind {
            ClipboardKind::Text => {
                let raw = self
                    .text_preview
                    .as_deref()
                    .or(self.text.as_deref())
                    .unwrap_or("");
                let mut lines: Vec<String> = Vec::new();
                for l in raw.lines() {
                    let t = l.trim();
                    if !t.is_empty() {
                        lines.push(truncate_chars(t, 56));
                        if lines.len() >= 2 {
                            break;
                        }
                    }
                }
                let l1 = lines.first().cloned().unwrap_or_else(|| truncate_chars(raw.trim(), 56));
                let l2 = lines.get(1).cloned().unwrap_or_default();
                (l1, l2)
            }
            ClipboardKind::Image => (
                format!("图片 · {} × {} px", self.img_w, self.img_h),
                "回车粘贴 · 点击右侧「贴图」悬浮置顶".to_string(),
            ),
            ClipboardKind::Files => {
                let first = self
                    .files
                    .first()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    .unwrap_or("文件");
                let l1 = if self.files.len() > 1 {
                    format!("{}  等 {} 个项目", truncate_chars(first, 34), self.files.len())
                } else {
                    truncate_chars(first, 48)
                };
                let parent = self
                    .files
                    .first()
                    .and_then(|p| p.parent())
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                (l1, truncate_chars(&parent, 52))
            }
        }
    }

    fn searchable_text(&self) -> String {
        match self.kind {
            ClipboardKind::Text => {
                let snippet = self
                    .text_preview
                    .as_deref()
                    .or(self.text.as_deref())
                    .map(|s| truncate_chars(s, 320))
                    .unwrap_or_default();
                format!("{} {}", snippet, self.source_app)
            }
            ClipboardKind::Image => {
                format!("图片 截图 image png {}x{} {}", self.img_w, self.img_h, self.source_app)
            }
            ClipboardKind::Files => {
                let names = self
                    .files
                    .iter()
                    .take(8)
                    .map(|p| p.to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join(" ");
                format!("{} {}", names, self.source_app)
            }
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ClipboardDiskFormat {
    #[serde(default)]
    entries: Vec<ClipboardEntry>,
}

#[derive(Serialize)]
struct ClipboardDiskFormatRef<'a> {
    entries: &'a [ClipboardEntry],
}

#[derive(Serialize)]
struct EncryptedClipboardEnvelope {
    dpapi_hex: String,
}

/// DPAPI-encrypted wrapper for `history.json` (also supports transparent one-way migration from
/// legacy plaintext `ClipboardDiskFormat`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
enum ClipboardDiskEnvelope {
    Encrypted { dpapi_hex: String },
    PlainLegacy(ClipboardDiskFormat),
}

/// Persistent local store backing DeskPad's Clipboard History (`%LOCALAPPDATA%\DeskPad\Clipboard`).
pub struct ClipboardStore {
    root_dir: PathBuf,
    pub entries: Vec<ClipboardEntry>,
    retention_days: u32,
    ignore_until: Option<Instant>,
    load_failed_io: bool,
}

const MAX_CLIPBOARD_IMAGE_FILE_BYTES: u64 = 64 * 1024 * 1024;

impl ClipboardStore {
    pub fn default_root() -> PathBuf {
        let base = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("."));
        base.join("DeskPad").join("Clipboard")
    }

    pub fn load_default(retention_days: u32) -> Self {
        Self::load_from(Self::default_root(), retention_days)
    }

    pub fn load_from(root_dir: PathBuf, retention_days: u32) -> Self {
        let _ = win32_util::safe_create_dir_all(&root_dir.join("images"));
        let _ = win32_util::safe_create_dir_all(&root_dir.join("texts"));
        let path = root_dir.join("history.json");
        let mut migrated_from_legacy = false;
        let mut load_failed_io = false;
        let mut entries: Vec<ClipboardEntry> =
            match persistence::load_json_with_backup::<ClipboardDiskEnvelope>(&path) {
                LoadOutcome::Loaded(ClipboardDiskEnvelope::Encrypted { dpapi_hex }) => {
                    let decrypted = win32_util::decode_hex(&dpapi_hex)
                        .and_then(|ct| win32_util::dpapi_unprotect(&ct))
                        .and_then(|mut pt| {
                            let parsed = serde_json::from_slice::<ClipboardDiskFormat>(&pt).ok();
                            win32_util::zeroize_bytes(&mut pt);
                            parsed
                        });
                    match decrypted {
                        Some(d) => d.entries,
                        None => {
                            crate::core::logger::log_warn(
                                "clipboard",
                                "DPAPI decrypt failed for history.json; inhibiting overwrite to preserve disk file",
                            );
                            load_failed_io = true;
                            Vec::new()
                        }
                    }
                }
                LoadOutcome::Loaded(ClipboardDiskEnvelope::PlainLegacy(d)) => {
                    migrated_from_legacy = true;
                    d.entries
                }
                LoadOutcome::NotFound | LoadOutcome::Corrupt { .. } => Vec::new(),
                LoadOutcome::IoError => {
                    load_failed_io = true;
                    Vec::new()
                }
            };
        let images_dir = root_dir.join("images");
        let texts_dir = root_dir.join("texts");
        // Drop any orphaned or unsafe/traversal image or text archive entries before touching files!
        entries.retain(|e| {
            let img_ok = if e.kind == ClipboardKind::Image {
                e.image_file
                    .as_deref()
                    .filter(|f| is_safe_image_filename(f))
                    .map(|f| {
                        let p = images_dir.join(f);
                        !win32_util::has_reparse_point_under(&images_dir, &p) && p.is_file()
                    })
                    .unwrap_or(false)
            } else {
                // Scrub any malicious `image_file` field attached to non-image entries!
                e.image_file
                    .as_deref()
                    .map(is_safe_image_filename)
                    .unwrap_or(true)
            };
            let txt_ok = if e.kind == ClipboardKind::Text {
                if e.text.is_some() {
                    e.text_file
                        .as_deref()
                        .map(is_safe_text_filename)
                        .unwrap_or(true)
                } else {
                    e.text_file
                        .as_deref()
                        .filter(|f| is_safe_text_filename(f))
                        .map(|f| {
                            let p = texts_dir.join(f);
                            !win32_util::has_reparse_point_under(&texts_dir, &p) && p.is_file()
                        })
                        .unwrap_or(false)
                }
            } else {
                e.text_file
                    .as_deref()
                    .map(is_safe_text_filename)
                    .unwrap_or(true)
            };
            img_ok && txt_ok
        });
        entries.sort_by(|a, b| b.created_unix.cmp(&a.created_unix).then_with(|| b.id.cmp(&a.id)));
        let mut store = Self {
            root_dir,
            entries,
            retention_days,
            ignore_until: None,
            load_failed_io,
        };
        if !store.load_failed_io {
            store.gc_orphan_images();
            store.gc_orphan_texts();
            let pruned = store.prune();
            let offloaded = store.enforce_resident_text_budget();
            if pruned || offloaded || migrated_from_legacy {
                store.save();
            }
        }
        store
    }

    fn gc_orphan_images(&self) {
        let dir = self.images_dir();
        if win32_util::has_reparse_point_in_ancestors(&dir) {
            return;
        }
        let referenced: std::collections::HashSet<String> = self
            .entries
            .iter()
            .filter_map(|e| e.image_file.as_deref().map(|s| s.to_ascii_lowercase()))
            .collect();
        let Ok(rd) = fs::read_dir(&dir) else {
            return;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if win32_util::has_reparse_point_under(&dir, &p) || p.is_dir() {
                continue;
            }
            let fname = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if is_safe_image_filename(&fname) && !referenced.contains(&fname) {
                let _ = fs::remove_file(&p);
            }
        }
    }

    fn gc_orphan_texts(&self) {
        let dir = self.texts_dir();
        if win32_util::has_reparse_point_in_ancestors(&dir) {
            return;
        }
        let referenced: HashSet<String> = self
            .entries
            .iter()
            .filter_map(|e| e.text_file.as_deref().map(|s| s.to_ascii_lowercase()))
            .collect();
        let Ok(rd) = fs::read_dir(&dir) else {
            return;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            if win32_util::has_reparse_point_under(&dir, &p) || p.is_dir() {
                continue;
            }
            let fname = entry.file_name().to_string_lossy().to_ascii_lowercase();
            if is_safe_text_filename(&fname) && !referenced.contains(&fname) {
                let _ = fs::remove_file(&p);
            }
        }
    }

    pub fn texts_dir(&self) -> PathBuf {
        self.root_dir.join("texts")
    }

    pub fn text_path(&self, entry: &ClipboardEntry) -> Option<PathBuf> {
        let f = entry.text_file.as_deref()?;
        if !is_safe_text_filename(f) {
            return None;
        }
        let dir = self.texts_dir();
        let full = dir.join(f);
        if win32_util::has_reparse_point_under(&dir, &full) {
            return None;
        }
        Some(full)
    }

    pub fn resident_text_bytes(&self) -> usize {
        self.entries
            .iter()
            .map(|e| e.text.as_ref().map(String::len).unwrap_or(0))
            .sum()
    }

    fn write_text_archive(&self, id: u64, text: &str) -> Option<String> {
        let texts_dir = self.texts_dir();
        if win32_util::safe_create_dir_all(&texts_dir).is_err() {
            return None;
        }
        let fname = format!("{}.bin", id);
        let dest = texts_dir.join(&fname);
        let Some(enc) = win32_util::dpapi_protect(text.as_bytes()) else {
            crate::core::logger::log_warn(
                "clipboard",
                "dpapi_protect failed; refusing plaintext text archive write",
            );
            return None;
        };
        let mut disk_bytes = Vec::with_capacity(DPAPI_TEXT_MAGIC.len() + enc.len());
        disk_bytes.extend_from_slice(DPAPI_TEXT_MAGIC);
        disk_bytes.extend_from_slice(&enc);
        if persistence::atomic_write_bytes(&dest, &disk_bytes).is_err() {
            return None;
        }
        Some(fname)
    }

    pub fn load_entry_text(&self, entry: &ClipboardEntry) -> Option<String> {
        if let Some(ref inline) = entry.text {
            return Some(inline.clone());
        }
        let path = self.text_path(entry)?;
        let meta = fs::metadata(&path).ok()?;
        if meta.len() > MAX_CLIPBOARD_TEXT_FILE_BYTES {
            return None;
        }
        let raw = fs::read(&path).ok()?;
        if !raw.starts_with(DPAPI_TEXT_MAGIC) {
            return None;
        }
        let mut pt = win32_util::dpapi_unprotect(&raw[DPAPI_TEXT_MAGIC.len()..])?;
        let out = String::from_utf8(std::mem::take(&mut pt)).ok();
        win32_util::zeroize_bytes(&mut pt);
        out
    }

    fn offload_entry_text(&mut self, idx: usize) -> bool {
        if self.load_failed_io {
            return false;
        }
        let (entry_id, text, existing_file) = {
            let Some(entry) = self.entries.get(idx) else {
                return false;
            };
            if entry.kind != ClipboardKind::Text {
                return false;
            }
            let Some(text) = entry.text.clone() else {
                return false;
            };
            (entry.id, text, entry.text_file.clone())
        };
        let preview = build_compact_text_preview(&text);
        let char_count = text.chars().count();
        let byte_len = text.len();
        let dir = self.texts_dir();
        let existing_ok = existing_file
            .as_deref()
            .filter(|f| is_safe_text_filename(f))
            .map(|f| {
                let p = dir.join(f);
                !win32_util::has_reparse_point_under(&dir, &p) && p.is_file()
            })
            .unwrap_or(false);
        let fname = if existing_ok {
            existing_file
        } else {
            self.write_text_archive(entry_id, &text)
        };
        if let (Some(fname), Some(entry)) = (fname, self.entries.get_mut(idx)) {
            entry.text_preview = Some(preview);
            entry.text_char_count = Some(char_count);
            entry.text_byte_len = byte_len;
            entry.text_file = Some(fname);
            entry.text = None;
            return true;
        }
        false
    }

    /// Ensures resident full-text RAM stays bounded:
    /// 1) Any entry larger than `INLINE_TEXT_THRESHOLD_BYTES` is offloaded to its DPAPI archive file.
    /// 2) If total inline text still exceeds `MAX_RESIDENT_TEXT_BYTES`, oldest inline entries are
    ///    offloaded until resident bytes drop within budget (without losing disk archive data!).
    fn enforce_resident_text_budget(&mut self) -> bool {
        if self.load_failed_io {
            return false;
        }
        let mut changed = false;
        for idx in 0..self.entries.len() {
            let over_single = self.entries[idx]
                .text
                .as_ref()
                .map(|s| s.len() > INLINE_TEXT_THRESHOLD_BYTES)
                .unwrap_or(false);
            if over_single && self.offload_entry_text(idx) {
                changed = true;
            }
        }
        let mut resident = self.resident_text_bytes();
        if resident > MAX_RESIDENT_TEXT_BYTES {
            for idx in (0..self.entries.len()).rev() {
                if resident <= MAX_RESIDENT_TEXT_BYTES {
                    break;
                }
                let len = self.entries[idx]
                    .text
                    .as_ref()
                    .map(String::len)
                    .unwrap_or(0);
                if len > 0 && self.offload_entry_text(idx) {
                    resident = resident.saturating_sub(len);
                    changed = true;
                }
            }
        }
        changed
    }

    pub fn retention_days(&self) -> u32 {
        self.retention_days
    }

    pub fn set_retention_days(&mut self, days: u32) -> bool {
        self.retention_days = days;
        let pruned = self.prune();
        if pruned {
            self.save();
        }
        pruned
    }

    pub fn prune_expired(&mut self) -> bool {
        if self.prune() {
            self.save();
            true
        } else {
            false
        }
    }

    pub fn images_dir(&self) -> PathBuf {
        self.root_dir.join("images")
    }

    pub fn image_path(&self, entry: &ClipboardEntry) -> Option<PathBuf> {
        let f = entry.image_file.as_deref()?;
        if !is_safe_image_filename(f) {
            return None;
        }
        let dir = self.images_dir();
        let full = dir.join(f);
        if win32_util::has_reparse_point_under(&dir, &full) {
            return None;
        }
        Some(full)
    }

    pub fn mark_self_write(&mut self) {
        self.ignore_until = Some(Instant::now() + Duration::from_millis(650));
    }

    pub fn should_ignore_update(&self) -> bool {
        self.ignore_until
            .map(|t| Instant::now() < t)
            .unwrap_or(false)
    }

    pub fn save(&self) {
        if self.load_failed_io {
            return;
        }
        if win32_util::safe_create_dir_all(&self.root_dir).is_err() {
            return;
        }
        let path = self.root_dir.join("history.json");
        let payload = ClipboardDiskFormatRef {
            entries: &self.entries,
        };
        if let Ok(mut json_bytes) = serde_json::to_vec(&payload) {
            // Fail closed: NEVER silently downgrade clipboard secrets to plaintext on DPAPI failure!
            let encrypted = win32_util::dpapi_protect(&json_bytes);
            win32_util::zeroize_bytes(&mut json_bytes);
            if let Some(ct) = encrypted {
                let env = EncryptedClipboardEnvelope {
                    dpapi_hex: win32_util::encode_hex(&ct),
                };
                let _ = persistence::atomic_write_json(&path, &env, false);
            } else {
                crate::core::logger::log_warn(
                    "clipboard",
                    "dpapi_protect failed; refusing plaintext fallback for history.json",
                );
            }
        }
    }

    /// Records a newly copied payload with content-hash deduplication & lossless PNG/DPAPI archival.
    /// Returns `true` if history changed.
    pub fn record_payload(&mut self, payload: ClipboardPayload, source_app: String) -> bool {
        let now = now_unix();
        match payload {
            ClipboardPayload::Text(mut text) => {
                if text.trim().is_empty() {
                    return false;
                }
                if text.len() > MAX_TEXT_BYTES {
                    let mut end = MAX_TEXT_BYTES;
                    while end > 0 && !text.is_char_boundary(end) {
                        end -= 1;
                    }
                    text.truncate(end);
                }
                let byte_len = text.len();
                let char_count = text.chars().count();
                let preview = build_compact_text_preview(&text);
                let hash = image_codec::fnv1a_64(text.as_bytes());
                if let Some(pos) = self.entries.iter().position(|e| {
                    e.kind == ClipboardKind::Text
                        && e.content_hash == hash
                        && (e.text_byte_len == 0 || e.text_byte_len == byte_len)
                        && self.load_entry_text(e).as_deref() == Some(text.as_str())
                }) {
                    let mut item = self.entries.remove(pos);
                    item.created_unix = now;
                    if !source_app.is_empty() {
                        item.source_app = source_app;
                    }
                    item.text_preview = Some(preview);
                    item.text_char_count = Some(char_count);
                    item.text_byte_len = byte_len;
                    self.entries.insert(0, item);
                } else {
                    let id = next_entry_id(now);
                    let (inline_text, text_file) = if byte_len > INLINE_TEXT_THRESHOLD_BYTES {
                        match self.write_text_archive(id, &text) {
                            Some(fname) => (None, Some(fname)),
                            None => (Some(text), None),
                        }
                    } else {
                        (Some(text), None)
                    };
                    self.entries.insert(
                        0,
                        ClipboardEntry {
                            id,
                            kind: ClipboardKind::Text,
                            created_unix: now,
                            pinned: false,
                            content_hash: hash,
                            source_app,
                            text: inline_text,
                            text_file,
                            text_preview: Some(preview),
                            text_char_count: Some(char_count),
                            text_byte_len: byte_len,
                            files: Vec::new(),
                            image_file: None,
                            img_w: 0,
                            img_h: 0,
                        },
                    );
                }
            }
            ClipboardPayload::Files(files) => {
                if files.is_empty() {
                    return false;
                }
                let joined = files
                    .iter()
                    .map(|p| p.to_string_lossy().to_lowercase())
                    .collect::<Vec<_>>()
                    .join("\n");
                let hash = image_codec::fnv1a_64(joined.as_bytes());
                if let Some(pos) = self.entries.iter().position(|e| {
                    e.kind == ClipboardKind::Files
                        && e.content_hash == hash
                        && e.files == files
                }) {
                    let mut item = self.entries.remove(pos);
                    item.created_unix = now;
                    if !source_app.is_empty() {
                        item.source_app = source_app;
                    }
                    self.entries.insert(0, item);
                } else {
                    self.entries.insert(
                        0,
                        ClipboardEntry {
                            id: next_entry_id(now),
                            kind: ClipboardKind::Files,
                            created_unix: now,
                            pinned: false,
                            content_hash: hash,
                            source_app,
                            text: None,
                            text_file: None,
                            text_preview: None,
                            text_char_count: None,
                            text_byte_len: 0,
                            files,
                            image_file: None,
                            img_w: 0,
                            img_h: 0,
                        },
                    );
                }
            }
            ClipboardPayload::Image {
                width,
                height,
                bgra,
            } => {
                let Some(expected_bytes) = (width as usize)
                    .checked_mul(height as usize)
                    .and_then(|n| n.checked_mul(4))
                else {
                    return false;
                };
                if width == 0 || height == 0 || bgra.len() < expected_bytes {
                    return false;
                }
                // Streaming FIPS 180-4 SHA-256 over dimensions + every pixel avoids cloning up to
                // 256 MiB of BGRA pixels while preventing stride-sampling hash collisions!
                let w_le = width.to_le_bytes();
                let h_le = height.to_le_bytes();
                let sha_hex = crate::features::updater::sha256_hex_slices(&[
                    &w_le,
                    &h_le,
                    &bgra[..expected_bytes],
                ]);
                let hash = u64::from_str_radix(&sha_hex[..16], 16).unwrap_or(0);
                if let Some(pos) = self.entries.iter().position(|e| {
                    e.kind == ClipboardKind::Image
                        && e.content_hash == hash
                        && e.img_w == width
                        && e.img_h == height
                }) {
                    let mut item = self.entries.remove(pos);
                    item.created_unix = now;
                    if !source_app.is_empty() {
                        item.source_app = source_app;
                    }
                    self.entries.insert(0, item);
                } else {
                    let Some(mut png) = image_codec::encode_bgra_to_png(width, height, &bgra) else {
                        return false;
                    };
                    let id = next_entry_id(now);
                    let fname = format!("{}.png", id);
                    let img_dir = self.images_dir();
                    if win32_util::safe_create_dir_all(&img_dir).is_err() {
                        return false;
                    }
                    let dest = img_dir.join(&fname);
                    let Some(enc) = win32_util::dpapi_protect(&png) else {
                        win32_util::zeroize_bytes(&mut png);
                        crate::core::logger::log_warn(
                            "clipboard",
                            "dpapi_protect failed; refusing plaintext screenshot write",
                        );
                        return false;
                    };
                    win32_util::zeroize_bytes(&mut png);
                    let mut disk_bytes = Vec::with_capacity(DPAPI_IMAGE_MAGIC.len() + enc.len());
                    disk_bytes.extend_from_slice(DPAPI_IMAGE_MAGIC);
                    disk_bytes.extend_from_slice(&enc);
                    if (disk_bytes.len() as u64) > MAX_CLIPBOARD_IMAGE_FILE_BYTES {
                        crate::core::logger::log_warn(
                            "clipboard",
                            "encrypted screenshot exceeds MAX_CLIPBOARD_IMAGE_FILE_BYTES; skipping archive",
                        );
                        return false;
                    }
                    if persistence::atomic_write_bytes(&dest, &disk_bytes).is_err() {
                        return false;
                    }
                    self.entries.insert(
                        0,
                        ClipboardEntry {
                            id,
                            kind: ClipboardKind::Image,
                            created_unix: now,
                            pinned: false,
                            content_hash: hash,
                            source_app,
                            text: None,
                            text_file: None,
                            text_preview: None,
                            text_char_count: None,
                            text_byte_len: 0,
                            files: Vec::new(),
                            image_file: Some(fname),
                            img_w: width,
                            img_h: height,
                        },
                    );
                }
            }
        }
        self.prune();
        self.enforce_resident_text_budget();
        self.save();
        true
    }

    pub fn toggle_pin(&mut self, id: u64) -> bool {
        let pinned_count = self.entries.iter().filter(|e| e.pinned).count();
        if let Some(e) = self.entries.iter_mut().find(|e| e.id == id) {
            if !e.pinned && pinned_count >= MAX_PINNED_ITEMS {
                return false;
            }
            e.pinned = !e.pinned;
            let pinned = e.pinned;
            self.save();
            return pinned;
        }
        false
    }

    pub fn delete_entry(&mut self, id: u64) -> bool {
        if let Some(pos) = self.entries.iter().position(|e| e.id == id) {
            let removed = self.entries.remove(pos);
            self.remove_entry_files(&removed);
            self.entries.shrink_to_fit();
            self.save();
            return true;
        }
        false
    }

    pub fn clear_unpinned(&mut self) -> usize {
        let mut removed = 0usize;
        let old = std::mem::take(&mut self.entries);
        let mut kept = Vec::with_capacity(old.len());
        for e in old {
            if e.pinned {
                kept.push(e);
            } else {
                self.remove_entry_files(&e);
                removed += 1;
            }
        }
        kept.shrink_to_fit();
        self.entries = kept;
        if removed > 0 {
            self.save();
        }
        removed
    }

    pub fn load_entry_bgra(&self, entry: &ClipboardEntry) -> Option<(u32, u32, Vec<u8>)> {
        let path = self.image_path(entry)?;
        let meta = fs::metadata(&path).ok()?;
        if meta.len() > MAX_CLIPBOARD_IMAGE_FILE_BYTES {
            return None;
        }
        let raw = fs::read(&path).ok()?;
        let png_bytes = if raw.starts_with(DPAPI_IMAGE_MAGIC) {
            win32_util::dpapi_unprotect(&raw[DPAPI_IMAGE_MAGIC.len()..])?
        } else {
            // Transparently migrate legacy plaintext `.png` archive to DPAPI-encrypted at rest
            if let Some(enc) = win32_util::dpapi_protect(&raw) {
                let mut disk_bytes = Vec::with_capacity(DPAPI_IMAGE_MAGIC.len() + enc.len());
                disk_bytes.extend_from_slice(DPAPI_IMAGE_MAGIC);
                disk_bytes.extend_from_slice(&enc);
                let _ = persistence::atomic_write_bytes(&path, &disk_bytes);
            }
            raw
        };
        image_codec::decode_png_to_bgra(&png_bytes)
    }

    fn remove_entry_files(&self, entry: &ClipboardEntry) {
        if let Some(p) = self.image_path(entry) {
            let _ = fs::remove_file(p);
        }
        if let Some(p) = self.text_path(entry) {
            let _ = fs::remove_file(p);
        }
    }

    fn prune(&mut self) -> bool {
        let now = now_unix();
        let cutoff = if self.retention_days > 0 {
            Some(now.saturating_sub(self.retention_days as u64 * 86_400))
        } else {
            None
        };
        let mut pinned_seen = 0usize;
        let mut unpinned_seen = 0usize;
        let mut changed = false;
        let mut to_remove: Vec<usize> = Vec::new();
        for (i, e) in self.entries.iter_mut().enumerate() {
            if e.pinned {
                pinned_seen += 1;
                if pinned_seen > MAX_PINNED_ITEMS {
                    e.pinned = false;
                    changed = true;
                }
            }
            if !e.pinned {
                let expired = cutoff.map(|c| e.created_unix < c).unwrap_or(false);
                if expired {
                    to_remove.push(i);
                } else {
                    unpinned_seen += 1;
                    if unpinned_seen > MAX_UNPINNED_ITEMS {
                        to_remove.push(i);
                    }
                }
            }
        }
        if !to_remove.is_empty() {
            changed = true;
            for i in to_remove.into_iter().rev() {
                let removed = self.entries.remove(i);
                self.remove_entry_files(&removed);
            }
            self.entries.shrink_to_fit();
        }
        changed
    }
}

/// Request handed to `LaunchpadApp` when the user clicks "贴图" on an image inside Clipboard History.
#[derive(Debug, Clone)]
pub struct PendingPinImage {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClipHit {
    InputBox,
    Tab(ClipboardFilter),
    ClearUnpinned,
    Card(usize),
    PinBtn(usize),
    PinToScreenBtn(usize),
    DeleteBtn(usize),
}

/// Lazy-created macOS/Raycast-style floating Liquid Glass Clipboard History panel.
pub struct ClipboardPanel {
    pub hwnd: HWND,
    inner: Rc<RefCell<ClipboardPanelInner>>,
}

struct ClipboardPanelInner {
    hwnd: HWND,
    owner_hwnd: HWND,
    renderer: LiquidGlassRenderer,

    dpi: f32,
    mon_rect: RECT,
    win_left_px: i32,
    win_top_px: i32,
    is_light: bool,
    open: bool,
    prev_foreground_hwnd: HWND,
    opened_at: Instant,
    prev_mouse_down: bool,

    store: Arc<Mutex<ClipboardStore>>,
    pending_pin_slot: Arc<Mutex<Option<PendingPinImage>>>,
    filter: ClipboardFilter,
    query: String,
    cursor_char: usize,
    query_selected_all: bool,
    ime_comp: String,
    caret_on: bool,

    filtered_ids: Vec<u64>,
    selected: usize,
    scroll_px: f32,
    hovered: Option<ClipHit>,
    clear_confirm_until: Option<Instant>,
    toast: Option<(String, Instant)>,
    loaded_thumbs: HashSet<u64>,
}

impl ClipboardPanel {
    pub fn create(
        shared_gpu: &SharedGpuContext,
        owner_hwnd: HWND,
        store: Arc<Mutex<ClipboardStore>>,
        pending_pin_slot: Arc<Mutex<Option<PendingPinImage>>>,
    ) -> windows::core::Result<Box<Self>> {
        unsafe {
            let hinst = GetModuleHandleW(None)?;
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(clipboard_wnd_proc),
                hInstance: hinst.into(),
                lpszClassName: CLIPBOARD_CLASS,
                hCursor: LoadCursorW(None, IDC_ARROW)?,
                ..Default::default()
            });

            let (mon_rect, dpi) = cursor_monitor_info();
            let scale = dpi / 96.0;
            let w_px = (PANEL_W_DIP * scale).round() as i32;
            let h_px = (PANEL_H_DIP * scale).round() as i32;

            let owned_hwnd = OwnedHwnd::new(CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                CLIPBOARD_CLASS,
                w!("DeskPad 剪贴板历史"),
                WS_POPUP,
                mon_rect.left + 120,
                mon_rect.top + 120,
                w_px,
                h_px,
                None,
                None,
                hinst,
                None,
            )?);
            let hwnd = owned_hwnd.raw();

            let corner = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(
                hwnd,
                DWMWA_WINDOW_CORNER_PREFERENCE,
                &corner as *const _ as *const _,
                std::mem::size_of_val(&corner) as u32,
            );
            let margins = MARGINS {
                cxLeftWidth: -1,
                cxRightWidth: -1,
                cyTopHeight: -1,
                cyBottomHeight: -1,
            };
            let _ = DwmExtendFrameIntoClientArea(hwnd, &margins);
            apply_acrylic(hwnd, false);

            let renderer = LiquidGlassRenderer::new_with_shared(
                shared_gpu,
                hwnd,
                w_px as u32,
                h_px as u32,
                dpi,
                false,
            )?;

            let inner = Rc::new(RefCell::new(ClipboardPanelInner {
                hwnd,
                owner_hwnd,
                renderer,
                dpi,
                mon_rect,
                win_left_px: mon_rect.left + 120,
                win_top_px: mon_rect.top + 120,
                is_light: false,
                open: false,
                prev_foreground_hwnd: HWND::default(),
                opened_at: Instant::now(),
                prev_mouse_down: false,
                store,
                pending_pin_slot,
                filter: ClipboardFilter::All,
                query: String::new(),
                cursor_char: 0,
                query_selected_all: false,
                ime_comp: String::new(),
                caret_on: true,
                filtered_ids: Vec::new(),
                selected: 0,
                scroll_px: 0.0,
                hovered: None,
                clear_confirm_until: None,
                toast: None,
                loaded_thumbs: HashSet::new(),
            }));

            let hwnd = owned_hwnd.disarm();
            win32_util::bind_wnd_rc(hwnd, &inner);
            Ok(Box::new(Self { hwnd, inner }))
        }
    }

    pub fn notify_store_changed(&mut self) {
        if let Ok(mut p) = self.inner.try_borrow_mut() {
            p.notify_store_changed();
        }
    }

    pub fn toggle(&mut self, is_light: bool) {
        if let Ok(mut p) = self.inner.try_borrow_mut() {
            p.toggle(is_light);
        }
    }

    pub fn hide(&mut self) {
        if let Ok(mut p) = self.inner.try_borrow_mut() {
            p.hide();
        }
    }
}

impl Drop for ClipboardPanel {
    fn drop(&mut self) {
        unsafe {
            // Unbind GWLP_USERDATA FIRST so ShowWindow/DestroyWindow can never re-enter WndProc!
            win32_util::unbind_wnd_rc::<ClipboardPanelInner>(self.hwnd);
        }
        if let Ok(mut p) = self.inner.try_borrow_mut() {
            p.hide();
        }
        // Drop renderer (inside inner) before destroying HWND when we hold the sole remaining ref
        if let Some(inner_cell) = Rc::get_mut(&mut self.inner) {
            let _ = inner_cell;
        }
        unsafe {
            if !self.hwnd.is_invalid() {
                let _ = DestroyWindow(self.hwnd);
                self.hwnd = HWND::default();
            }
        }
    }
}

impl ClipboardPanelInner {
    fn notify_store_changed(&mut self) {
        if self.open {
            self.rebuild_filtered();
            self.render_frame();
        }
    }

    pub fn toggle(&mut self, is_light: bool) {
        if self.open {
            self.hide();
        } else {
            self.show(is_light);
        }
    }

    pub fn show(&mut self, is_light: bool) {
        unsafe {
            let fg = GetForegroundWindow();
            if !fg.is_invalid() && fg != self.hwnd {
                self.prev_foreground_hwnd = fg;
            }
        }
        self.is_light = is_light;
        apply_acrylic(self.hwnd, is_light);

        let (mon_rect, dpi) = cursor_monitor_info();
        self.mon_rect = mon_rect;
        self.dpi = dpi;
        let scale = dpi / 96.0;
        let w_px = (PANEL_W_DIP * scale).round() as i32;
        let h_px = (PANEL_H_DIP * scale).round() as i32;

        // Place near cursor (just like Win+V / Raycast), clamped cleanly inside active monitor work area!
        let mut pt = POINT::default();
        let _ = unsafe { GetCursorPos(&mut pt) };
        let mon_w = mon_rect.right - mon_rect.left;
        let mon_h = mon_rect.bottom - mon_rect.top;
        let top_margin = (44.0 * scale).round() as i32;
        let side_margin = (16.0 * scale).round() as i32;
        let desired_x = if pt.x >= mon_rect.left && pt.x <= mon_rect.right {
            pt.x - w_px / 2
        } else {
            mon_rect.left + (mon_w - w_px) / 2
        };
        let desired_y = if pt.y >= mon_rect.top && pt.y <= mon_rect.bottom {
            pt.y - (h_px / 3)
        } else {
            mon_rect.top + (mon_h - h_px) / 2
        };
        self.win_left_px = desired_x.clamp(
            mon_rect.left + side_margin,
            (mon_rect.right - w_px - side_margin).max(mon_rect.left + side_margin),
        );
        self.win_top_px = desired_y.clamp(
            mon_rect.top + top_margin,
            (mon_rect.bottom - h_px - side_margin).max(mon_rect.top + top_margin),
        );

        let _ = self.renderer.resize(w_px as u32, h_px as u32, dpi);
        self.query.clear();
        self.cursor_char = 0;
        self.query_selected_all = false;
        self.ime_comp.clear();
        self.filter = ClipboardFilter::All;
        self.selected = 0;
        self.scroll_px = 0.0;
        self.hovered = None;
        self.clear_confirm_until = None;
        self.toast = None;
        self.caret_on = true;
        self.open = true;
        self.opened_at = Instant::now();
        self.prev_mouse_down = Self::any_mouse_button_down();
        if let Ok(mut st) = self.store.lock() {
            st.prune_expired();
        }
        self.rebuild_filtered();
        self.render_frame();

        unsafe {
            let _ = SetWindowPos(
                self.hwnd,
                HWND_TOPMOST,
                self.win_left_px,
                self.win_top_px,
                w_px,
                h_px,
                SWP_SHOWWINDOW,
            );
            let _ = ShowWindow(self.hwnd, SW_SHOW);
            let _ = AllowSetForegroundWindow(ASFW_ANY);
            let fg = GetForegroundWindow();
            let fg_tid = if !fg.is_invalid() && !IsHungAppWindow(fg).as_bool() {
                GetWindowThreadProcessId(fg, None)
            } else {
                0
            };
            let cur_tid = GetCurrentThreadId();
            let attached = fg_tid != 0
                && fg_tid != cur_tid
                && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
            let _ = BringWindowToTop(self.hwnd);
            let _ = SetForegroundWindow(self.hwnd);
            let _ = SetFocus(self.hwnd);
            if attached {
                let _ = AttachThreadInput(cur_tid, fg_tid, false);
            }
            let _ = SetTimer(self.hwnd, CLIP_CARET_TIMER, 520, None);
            let _ = SetTimer(self.hwnd, CLIP_OUTSIDE_TIMER, 50, None);
        }
    }

    pub fn hide(&mut self) {
        if !self.open {
            return;
        }
        self.open = false;
        self.hovered = None;
        self.clear_confirm_until = None;
        self.loaded_thumbs.clear();
        // Free 100% of thumbnail GPU bitmaps on hide -> 0 idle VRAM!
        self.renderer.retain_icons(|_| false);
        unsafe {
            let _ = KillTimer(self.hwnd, CLIP_CARET_TIMER);
            let _ = KillTimer(self.hwnd, CLIP_TOAST_TIMER);
            let _ = KillTimer(self.hwnd, CLIP_OUTSIDE_TIMER);
            let _ = ShowWindow(self.hwnd, SW_HIDE);
        }
    }

    fn any_mouse_button_down() -> bool {
        unsafe {
            (GetAsyncKeyState(VK_LBUTTON.0 as i32) as u16 & 0x8000) != 0
                || (GetAsyncKeyState(VK_RBUTTON.0 as i32) as u16 & 0x8000) != 0
                || (GetAsyncKeyState(VK_MBUTTON.0 as i32) as u16 & 0x8000) != 0
        }
    }

    fn check_outside_click(&mut self) {
        if !self.open {
            return;
        }
        let down = Self::any_mouse_button_down();
        let just_pressed = down && !self.prev_mouse_down;
        self.prev_mouse_down = down;
        if !just_pressed || self.opened_at.elapsed() < Duration::from_millis(140) {
            return;
        }
        let mut pt = POINT::default();
        let mut rc = RECT::default();
        unsafe {
            if GetCursorPos(&mut pt).is_ok() && GetWindowRect(self.hwnd, &mut rc).is_ok() {
                if pt.x < rc.left || pt.x > rc.right || pt.y < rc.top || pt.y > rc.bottom {
                    self.hide();
                }
            }
        }
    }

    fn rebuild_filtered(&mut self) {
        let q = format!("{}{}", self.query, self.ime_comp);
        let q_trimmed = q.trim();
        let mut ids: Vec<(i32, usize, u64)> = Vec::new();
        {
            let Ok(st) = self.store.lock() else {
                self.filtered_ids.clear();
                return;
            };
            for (idx, e) in st.entries.iter().enumerate() {
                if !self.filter.matches(e) {
                    continue;
                }
                if q_trimmed.is_empty() {
                    ids.push((0, idx, e.id));
                } else {
                    let hay = e.searchable_text();
                    let sidx = search::SearchIndex::build_with_aliases(&hay, &[]);
                    if let Some(sc) = sidx.match_score(q_trimmed) {
                        ids.push((sc, idx, e.id));
                    }
                }
            }
        }
        if !q_trimmed.is_empty() {
            ids.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        }
        self.filtered_ids = ids.into_iter().map(|(_, _, id)| id).collect();
        if self.filtered_ids.is_empty() {
            self.selected = 0;
            self.scroll_px = 0.0;
        } else {
            self.selected = self.selected.min(self.filtered_ids.len() - 1);
            self.clamp_scroll();
        }
    }

    fn snapshot_filtered_entries(&self) -> Vec<ClipboardEntry> {
        let Ok(st) = self.store.lock() else {
            return Vec::new();
        };
        self.filtered_ids
            .iter()
            .filter_map(|id| st.entries.iter().find(|e| e.id == *id).cloned())
            .collect()
    }

    fn card_height_dip(entry: &ClipboardEntry) -> f32 {
        match entry.kind {
            ClipboardKind::Image => 88.0,
            _ => 72.0,
        }
    }

    fn list_viewport_rect() -> D2D_RECT_F {
        rect(
            12.0,
            HEADER_H_DIP + TABS_H_DIP + 4.0,
            PANEL_W_DIP - 12.0,
            PANEL_H_DIP - FOOTER_H_DIP - 4.0,
        )
    }

    fn total_content_height(&self, entries: &[ClipboardEntry]) -> f32 {
        entries
            .iter()
            .map(|e| Self::card_height_dip(e) + 8.0)
            .sum::<f32>()
    }

    fn clamp_scroll(&mut self) {
        let entries = self.snapshot_filtered_entries();
        let vp = Self::list_viewport_rect();
        let vp_h = (vp.bottom - vp.top).max(1.0);
        let max_scroll = (self.total_content_height(&entries) - vp_h).max(0.0);
        self.scroll_px = self.scroll_px.clamp(0.0, max_scroll);
    }

    fn ensure_selected_visible(&mut self) {
        let entries = self.snapshot_filtered_entries();
        let vp = Self::list_viewport_rect();
        let vp_h = (vp.bottom - vp.top).max(1.0);
        let mut y = 0.0f32;
        for (i, e) in entries.iter().enumerate() {
            let h = Self::card_height_dip(e);
            if i == self.selected {
                if y < self.scroll_px {
                    self.scroll_px = y;
                } else if y + h > self.scroll_px + vp_h {
                    self.scroll_px = (y + h - vp_h).max(0.0);
                }
                break;
            }
            y += h + 8.0;
        }
        self.clamp_scroll();
    }

    fn ensure_thumb_loaded(&mut self, entry: &ClipboardEntry) {
        if entry.kind != ClipboardKind::Image || self.loaded_thumbs.contains(&entry.id) {
            return;
        }
        self.loaded_thumbs.insert(entry.id);
        let bgra_opt = self
            .store
            .lock()
            .ok()
            .and_then(|st| st.load_entry_bgra(entry));
        if let Some((w, h, bgra)) = bgra_opt {
            let (tw, th, pbgra) = image_codec::make_thumbnail_pbgra(w, h, &bgra, 224, 132);
            let px = IconPixels {
                width: tw,
                height: th,
                bgra: pbgra,
            };
            self.renderer.set_icon(&format!("clip:{}", entry.id), &px);
        }
    }

    fn tab_rects() -> ([(ClipboardFilter, D2D_RECT_F); 5], D2D_RECT_F) {
        let y0 = HEADER_H_DIP + 4.0;
        let y1 = HEADER_H_DIP + TABS_H_DIP - 4.0;
        let mut x = 14.0;
        let w = 48.0;
        let mut tabs = [(ClipboardFilter::All, rect(0.0, 0.0, 0.0, 0.0)); 5];
        for (i, f) in ClipboardFilter::ALL.iter().copied().enumerate() {
            tabs[i] = (f, rect(x, y0, x + w, y1));
            x += w + 5.0;
        }
        let clear_r = rect(PANEL_W_DIP - 84.0, y0, PANEL_W_DIP - 14.0, y1);
        (tabs, clear_r)
    }

    fn card_action_rects(card_r: D2D_RECT_F, is_image: bool) -> (D2D_RECT_F, Option<D2D_RECT_F>, D2D_RECT_F) {
        let del_r = rect(card_r.right - 26.0, card_r.top + 6.0, card_r.right - 6.0, card_r.top + 26.0);
        let pin_r = rect(del_r.left - 24.0, card_r.top + 6.0, del_r.left - 4.0, card_r.top + 26.0);
        let pin_screen_r = if is_image {
            Some(rect(pin_r.left - 44.0, card_r.top + 6.0, pin_r.left - 4.0, card_r.top + 26.0))
        } else {
            None
        };
        (pin_r, pin_screen_r, del_r)
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<ClipHit> {
        let input_r = rect(14.0, 10.0, PANEL_W_DIP - 14.0, HEADER_H_DIP - 4.0);
        if point_in_rect(x, y, input_r) {
            return Some(ClipHit::InputBox);
        }
        let (tabs, clear_r) = Self::tab_rects();
        for (f, r) in tabs {
            if point_in_rect(x, y, r) {
                return Some(ClipHit::Tab(f));
            }
        }
        if point_in_rect(x, y, clear_r) {
            return Some(ClipHit::ClearUnpinned);
        }

        let vp = Self::list_viewport_rect();
        if !point_in_rect(x, y, vp) {
            return None;
        }
        let entries = self.snapshot_filtered_entries();
        let mut cy = vp.top - self.scroll_px;
        for (i, e) in entries.iter().enumerate() {
            let h = Self::card_height_dip(e);
            let card_r = rect(vp.left, cy, vp.right - 6.0, cy + h);
            cy += h + 8.0;
            if card_r.bottom < vp.top || card_r.top > vp.bottom {
                continue;
            }
            if point_in_rect(x, y, card_r) {
                let (pin_r, pin_screen_r, del_r) =
                    Self::card_action_rects(card_r, e.kind == ClipboardKind::Image);
                if point_in_rect(x, y, del_r) {
                    return Some(ClipHit::DeleteBtn(i));
                }
                if point_in_rect(x, y, pin_r) {
                    return Some(ClipHit::PinBtn(i));
                }
                if let Some(psr) = pin_screen_r {
                    if point_in_rect(x, y, psr) {
                        return Some(ClipHit::PinToScreenBtn(i));
                    }
                }
                return Some(ClipHit::Card(i));
            }
        }
        None
    }

    fn activate_entry(&mut self, idx: usize, plain_text_only: bool, auto_paste: bool) {
        let entries = self.snapshot_filtered_entries();
        let Some(entry) = entries.get(idx).cloned() else {
            return;
        };
        let wrote = {
            if let Ok(mut st) = self.store.lock() {
                st.mark_self_write();
            }
            if plain_text_only {
                let txt = if entry.kind == ClipboardKind::Text {
                    self.store
                        .lock()
                        .ok()
                        .and_then(|st| st.load_entry_text(&entry))
                } else {
                    entry.plain_text_representation()
                };
                if let Some(txt) = txt {
                    image_codec::write_text_to_clipboard(&txt)
                } else {
                    false
                }
            } else {
                match entry.kind {
                    ClipboardKind::Text => self
                        .store
                        .lock()
                        .ok()
                        .and_then(|st| st.load_entry_text(&entry))
                        .as_deref()
                        .map(image_codec::write_text_to_clipboard)
                        .unwrap_or(false),
                    ClipboardKind::Files => image_codec::write_files_to_clipboard(&entry.files),
                    ClipboardKind::Image => {
                        let bgra = self
                            .store
                            .lock()
                            .ok()
                            .and_then(|st| st.load_entry_bgra(&entry));
                        bgra.map(|(w, h, px)| image_codec::write_bgra_image_to_clipboard(w, h, &px))
                            .unwrap_or(false)
                    }
                }
            }
        };

        if !wrote {
            self.set_toast("写入剪贴板失败");
            return;
        }
        if auto_paste {
            let target = self.prev_foreground_hwnd;
            self.hide();
            image_codec::paste_into_window_async(target);
        } else {
            self.set_toast("已复制到剪贴板");
        }
    }

    fn pin_entry_image_to_screen(&mut self, idx: usize) {
        let entries = self.snapshot_filtered_entries();
        let Some(entry) = entries.get(idx) else {
            return;
        };
        if entry.kind != ClipboardKind::Image {
            return;
        }
        let bgra_opt = self
            .store
            .lock()
            .ok()
            .and_then(|st| st.load_entry_bgra(entry));
        if let Some((width, height, bgra)) = bgra_opt {
            if let Ok(mut slot) = self.pending_pin_slot.lock() {
                *slot = Some(PendingPinImage {
                    width,
                    height,
                    bgra,
                });
            }
            self.hide();
            unsafe {
                let _ = PostMessageW(self.owner_hwnd, WM_DESKPAD_PIN_IMAGE, WPARAM(0), LPARAM(0));
            }
        }
    }

    fn set_toast(&mut self, msg: &str) {
        self.toast = Some((msg.to_string(), Instant::now()));
        unsafe {
            let _ = SetTimer(self.hwnd, CLIP_TOAST_TIMER, 1300, None);
        }
        self.render_frame();
    }

    fn on_click(&mut self, x: f32, y: f32) {
        let Some(hit) = self.hit_test(x, y) else {
            return;
        };
        match hit {
            ClipHit::InputBox => {
                self.query_selected_all = false;
                self.cursor_char = self.query.chars().count();
                self.caret_on = true;
                self.render_frame();
            }
            ClipHit::Tab(f) => {
                self.filter = f;
                self.selected = 0;
                self.scroll_px = 0.0;
                self.clear_confirm_until = None;
                self.rebuild_filtered();
                self.render_frame();
            }
            ClipHit::ClearUnpinned => {
                let armed = self
                    .clear_confirm_until
                    .map(|t| Instant::now() < t)
                    .unwrap_or(false);
                if armed {
                    self.clear_confirm_until = None;
                    let removed = self
                        .store
                        .lock()
                        .map(|mut st| st.clear_unpinned())
                        .unwrap_or(0);
                    self.rebuild_filtered();
                    self.set_toast(&format!("已清空 {} 条未收藏记录", removed));
                } else {
                    self.clear_confirm_until = Some(Instant::now() + Duration::from_secs(3));
                    self.render_frame();
                }
            }
            ClipHit::PinBtn(idx) => {
                if let Some(&id) = self.filtered_ids.get(idx) {
                    if let Ok(mut st) = self.store.lock() {
                        st.toggle_pin(id);
                    }
                    self.rebuild_filtered();
                    self.render_frame();
                }
            }
            ClipHit::PinToScreenBtn(idx) => {
                self.pin_entry_image_to_screen(idx);
            }
            ClipHit::DeleteBtn(idx) => {
                if let Some(&id) = self.filtered_ids.get(idx) {
                    if let Ok(mut st) = self.store.lock() {
                        st.delete_entry(id);
                    }
                    self.rebuild_filtered();
                    self.render_frame();
                }
            }
            ClipHit::Card(idx) => {
                let shift = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
                self.selected = idx;
                self.activate_entry(idx, shift, true);
            }
        }
    }

    fn on_keydown(&mut self, vk: u32) {
        let ctrl = unsafe { (GetKeyState(VK_CONTROL.0 as i32) as u16 & 0x8000) != 0 };
        let shift = unsafe { (GetKeyState(VK_SHIFT.0 as i32) as u16 & 0x8000) != 0 };
        match VIRTUAL_KEY(vk as u16) {
            VK_ESCAPE => {
                if !self.query.is_empty() {
                    self.query.clear();
                    self.cursor_char = 0;
                    self.rebuild_filtered();
                    self.render_frame();
                } else {
                    self.hide();
                }
            }
            VK_RETURN => {
                if !self.filtered_ids.is_empty() {
                    self.activate_entry(self.selected, shift, true);
                }
            }
            VK_TAB => {
                self.filter = self.filter.next();
                self.selected = 0;
                self.scroll_px = 0.0;
                self.rebuild_filtered();
                self.render_frame();
            }
            VK_DOWN => {
                if !self.filtered_ids.is_empty() {
                    self.selected = (self.selected + 1).min(self.filtered_ids.len() - 1);
                    self.ensure_selected_visible();
                    self.render_frame();
                }
            }
            VK_UP => {
                if self.selected > 0 {
                    self.selected -= 1;
                    self.ensure_selected_visible();
                    self.render_frame();
                }
            }
            VK_NEXT => {
                if !self.filtered_ids.is_empty() {
                    self.selected = (self.selected + 4).min(self.filtered_ids.len() - 1);
                    self.ensure_selected_visible();
                    self.render_frame();
                }
            }
            VK_PRIOR => {
                self.selected = self.selected.saturating_sub(4);
                self.ensure_selected_visible();
                self.render_frame();
            }
            VK_DELETE if self.query.is_empty() => {
                if let Some(&id) = self.filtered_ids.get(self.selected) {
                    if let Ok(mut st) = self.store.lock() {
                        st.delete_entry(id);
                    }
                    self.rebuild_filtered();
                    self.render_frame();
                }
            }
            VK_P if ctrl => {
                if let Some(&id) = self.filtered_ids.get(self.selected) {
                    if let Ok(mut st) = self.store.lock() {
                        st.toggle_pin(id);
                    }
                    self.rebuild_filtered();
                    self.render_frame();
                }
            }
            VK_C if ctrl && !self.query_selected_all => {
                if !self.filtered_ids.is_empty() {
                    self.activate_entry(self.selected, shift, false);
                }
            }
            VK_BACK => {
                if self.query_selected_all {
                    self.query.clear();
                    self.cursor_char = 0;
                    self.query_selected_all = false;
                } else if self.cursor_char > 0 {
                    let b_end = char_to_byte(&self.query, self.cursor_char);
                    let b_start = char_to_byte(&self.query, self.cursor_char - 1);
                    self.query.replace_range(b_start..b_end, "");
                    self.cursor_char -= 1;
                }
                self.caret_on = true;
                self.rebuild_filtered();
                self.render_frame();
            }
            VK_LEFT => {
                self.query_selected_all = false;
                self.cursor_char = self.cursor_char.saturating_sub(1);
                self.caret_on = true;
                self.render_frame();
            }
            VK_RIGHT => {
                self.query_selected_all = false;
                self.cursor_char = (self.cursor_char + 1).min(self.query.chars().count());
                self.caret_on = true;
                self.render_frame();
            }
            VK_HOME => {
                self.query_selected_all = false;
                self.cursor_char = 0;
                self.caret_on = true;
                self.render_frame();
            }
            VK_END => {
                self.query_selected_all = false;
                self.cursor_char = self.query.chars().count();
                self.caret_on = true;
                self.render_frame();
            }
            VK_V if ctrl => {
                if let Some(ClipboardPayload::Text(t)) = image_codec::read_clipboard_payload(None) {
                    let clean: String = t.chars().filter(|c| !c.is_control()).take(80).collect();
                    self.insert_text(&clean);
                }
            }
            _ => {
                if ctrl && vk == b'A' as u32 && !self.query.is_empty() {
                    self.query_selected_all = true;
                    self.render_frame();
                }
            }
        }
    }

    fn insert_text(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        if self.query_selected_all {
            self.query.clear();
            self.cursor_char = 0;
            self.query_selected_all = false;
        }
        let b = char_to_byte(&self.query, self.cursor_char);
        self.query.insert_str(b, s);
        self.cursor_char += s.chars().count();
        self.caret_on = true;
        self.rebuild_filtered();
        self.render_frame();
    }

    fn on_char(&mut self, ch: char) {
        if ch.is_control() {
            return;
        }
        let mut buf = [0u8; 4];
        let s = ch.encode_utf8(&mut buf);
        self.insert_text(s);
    }

    fn update_ime_position(&self) {
        unsafe {
            let himc = ImmGetContext(self.hwnd);
            if !himc.is_invalid() {
                let s = self.dpi / 96.0;
                let cf = COMPOSITIONFORM {
                    dwStyle: CFS_POINT,
                    ptCurrentPos: POINT {
                        x: (52.0 * s) as i32,
                        y: (42.0 * s) as i32,
                    },
                    ..Default::default()
                };
                let _ = ImmSetCompositionWindow(himc, &cf);
                let _ = ImmReleaseContext(self.hwnd, himc);
            }
        }
    }

    fn render_frame(&mut self) {
        if !self.open {
            return;
        }
        let entries = self.snapshot_filtered_entries();
        let vp = Self::list_viewport_rect();
        // Lazy-load thumbnails ONLY for visible image cards!
        let mut cy_pre = vp.top - self.scroll_px;
        for e in &entries {
            let h = Self::card_height_dip(e);
            if cy_pre + h >= vp.top - 80.0 && cy_pre <= vp.bottom + 80.0 {
                self.ensure_thumb_loaded(e);
            }
            cy_pre += h + 8.0;
        }

        let pal = PanelPalette::for_light(self.is_light);
        let ink = |a: f32| rgba(pal.text_primary.r, pal.text_primary.g, pal.text_primary.b, a);
        let surf = |da: f32, la: f32| {
            let a = if self.is_light { la } else { da };
            rgba(pal.text_primary.r, pal.text_primary.g, pal.text_primary.b, a)
        };
        let accent = |a: f32| rgba(pal.accent.r, pal.accent.g, pal.accent.b, a);

        self.renderer.begin_transparent_overlay_frame();

        // 1. Search header box
        let input_r = rect(14.0, 10.0, PANEL_W_DIP - 14.0, HEADER_H_DIP - 4.0);
        self.renderer.fill_rr(input_r, 11.0, surf(0.09, 0.06));
        self.renderer.stroke_rr(input_r, 11.0, 1.0, surf(0.15, 0.14));

        // Magnifier glyph
        let mg_cx = input_r.left + 18.0;
        let mg_cy = (input_r.top + input_r.bottom) * 0.5 - 1.0;
        self.renderer
            .stroke_rr(rect(mg_cx - 5.5, mg_cy - 5.5, mg_cx + 5.5, mg_cy + 5.5), 5.5, 1.4, ink(0.65));
        self.renderer
            .draw_line(mg_cx + 4.0, mg_cy + 4.0, mg_cx + 7.5, mg_cy + 7.5, 1.5, ink(0.65));

        let count_txt = format!("{} 条", entries.len());
        let count_r = rect(input_r.right - 56.0, input_r.top, input_r.right - 8.0, input_r.bottom);
        self.renderer
            .draw_text(&count_txt, &self.renderer.fmt_small, count_r, ink(0.48));

        let text_r = rect(input_r.left + 34.0, input_r.top, count_r.left - 4.0, input_r.bottom);
        let display_q = format!("{}{}", self.query, self.ime_comp);
        if display_q.is_empty() {
            self.renderer.draw_text(
                "搜索剪贴板（支持中文拼音）...",
                &self.renderer.fmt_body,
                text_r,
                ink(0.42),
            );
        } else {
            if self.query_selected_all {
                self.renderer.fill_rr(
                    rect(text_r.left - 2.0, text_r.top + 7.0, text_r.right, text_r.bottom - 7.0),
                    4.0,
                    accent(0.28),
                );
            }
            self.renderer
                .draw_text(&display_q, &self.renderer.fmt_body, text_r, ink(0.96));
        }
        if self.caret_on {
            let prefix_chars = self.cursor_char + self.ime_comp.chars().count();
            let prefix_w: f32 = display_q
                .chars()
                .take(prefix_chars)
                .map(|c| if c.is_ascii() { 7.2 } else { 13.0 })
                .sum();
            let cx = (text_r.left + prefix_w).min(text_r.right - 2.0);
            self.renderer
                .draw_line(cx, text_r.top + 9.0, cx, text_r.bottom - 9.0, 1.5, accent(0.95));
        }

        // 2. Category tabs + Clear unpinned button
        let (tabs, clear_r) = Self::tab_rects();
        for (f, r) in tabs {
            let active = self.filter == f;
            let hov = self.hovered == Some(ClipHit::Tab(f));
            if active {
                self.renderer.fill_rr(r, 8.0, accent(0.24));
                self.renderer.stroke_rr(r, 8.0, 1.0, accent(0.55));
            } else if hov {
                self.renderer.fill_rr(r, 8.0, surf(0.11, 0.08));
            }
            self.renderer.draw_text(
                f.label(),
                &self.renderer.fmt_small_center,
                r,
                if active { accent(0.98) } else { ink(0.76) },
            );
        }
        let clear_armed = self
            .clear_confirm_until
            .map(|t| Instant::now() < t)
            .unwrap_or(false);
        let clear_hov = self.hovered == Some(ClipHit::ClearUnpinned);
        let (c_bg, c_txt) = if clear_armed {
            (rgba(0.90, 0.24, 0.28, 0.86), rgba(1.0, 1.0, 1.0, 0.98))
        } else if clear_hov {
            (surf(0.14, 0.10), rgba(pal.danger.r, pal.danger.g, pal.danger.b, 0.95))
        } else {
            (surf(0.06, 0.04), ink(0.62))
        };
        self.renderer.fill_rr(clear_r, 8.0, c_bg);
        self.renderer.draw_text(
            if clear_armed { "确认清空?" } else { "清空" },
            &self.renderer.fmt_small_center,
            clear_r,
            c_txt,
        );

        // 3. Scrollable Cards List
        self.renderer.push_clip(vp);
        if entries.is_empty() {
            let msg = if self.query.is_empty() {
                "暂无剪贴板记录\n复制文字、截图或文件后将自动出现在这里"
            } else {
                "未找到匹配的剪贴板记录"
            };
            self.renderer.draw_text(
                msg,
                &self.renderer.fmt_small_center,
                rect(vp.left + 20.0, vp.top + 110.0, vp.right - 20.0, vp.top + 190.0),
                ink(0.50),
            );
        } else {
            let now = now_unix();
            let mut cy = vp.top - self.scroll_px;
            for (i, e) in entries.iter().enumerate() {
                let h = Self::card_height_dip(e);
                let card_r = rect(vp.left, cy, vp.right - 6.0, cy + h);
                cy += h + 8.0;
                if card_r.bottom < vp.top || card_r.top > vp.bottom {
                    continue;
                }
                let is_sel = i == self.selected;
                let is_hov = matches!(
                    self.hovered,
                    Some(
                        ClipHit::Card(k)
                            | ClipHit::PinBtn(k)
                            | ClipHit::PinToScreenBtn(k)
                            | ClipHit::DeleteBtn(k)
                    ) if k == i
                );

                let bg = if is_sel {
                    accent(if self.is_light { 0.15 } else { 0.20 })
                } else if is_hov {
                    surf(0.13, 0.09)
                } else {
                    surf(0.06, 0.045)
                };
                let bd = if is_sel {
                    accent(0.55)
                } else {
                    surf(0.12, 0.10)
                };
                self.renderer.fill_rr(card_r, 11.0, bg);
                self.renderer.stroke_rr(card_r, 11.0, 1.0, bd);

                // Left type accent pill
                let bar_col = match e.kind {
                    ClipboardKind::Text => accent(0.82),
                    ClipboardKind::Image => rgba(0.28, 0.80, 0.56, 0.88),
                    ClipboardKind::Files => rgba(0.95, 0.66, 0.24, 0.90),
                };
                self.renderer.fill_rr(
                    rect(card_r.left + 4.0, card_r.top + 12.0, card_r.left + 7.0, card_r.bottom - 12.0),
                    1.5,
                    bar_col,
                );

                let (pin_r, pin_screen_r, del_r) =
                    Self::card_action_rects(card_r, e.kind == ClipboardKind::Image);
                let right_limit = if is_hov || is_sel {
                    pin_screen_r.map(|r| r.left - 6.0).unwrap_or(pin_r.left - 6.0)
                } else if e.pinned {
                    pin_r.left - 6.0
                } else {
                    card_r.right - 12.0
                };

                let (l1, l2) = e.preview_lines();
                let mut meta_parts = Vec::new();
                if !e.source_app.is_empty() {
                    meta_parts.push(e.source_app.clone());
                }
                if e.kind == ClipboardKind::Text {
                    let chars = e.display_char_count();
                    if chars > 0 {
                        meta_parts.push(format!("{} 字", chars));
                    }
                }
                meta_parts.push(format_saved_timestamp(now, e.created_unix));
                let meta = meta_parts.join(" · ");

                if e.kind == ClipboardKind::Image {
                    let thumb_box = rect(
                        card_r.left + 14.0,
                        card_r.top + 10.0,
                        card_r.left + 126.0,
                        card_r.bottom - 10.0,
                    );
                    self.renderer.fill_rr(thumb_box, 7.0, surf(0.14, 0.08));
                    if let Some(bmp) = self.renderer.get_icon(&format!("clip:{}", e.id)) {
                        let fit = fit_aspect_f32(thumb_box, e.img_w.max(1) as f32, e.img_h.max(1) as f32);
                        self.renderer.draw_bitmap(bmp, fit, 1.0);
                    }
                    let tx = thumb_box.right + 10.0;
                    self.renderer.draw_text(
                        &l1,
                        &self.renderer.fmt_body,
                        rect(tx, card_r.top + 12.0, right_limit, card_r.top + 34.0),
                        ink(0.95),
                    );
                    self.renderer.draw_text(
                        &l2,
                        &self.renderer.fmt_small,
                        rect(tx, card_r.top + 36.0, card_r.right - 12.0, card_r.top + 56.0),
                        ink(0.62),
                    );
                    self.renderer.draw_text(
                        &meta,
                        &self.renderer.fmt_small,
                        rect(tx, card_r.bottom - 24.0, card_r.right - 12.0, card_r.bottom - 6.0),
                        ink(0.48),
                    );
                } else {
                    let tx = card_r.left + 15.0;
                    self.renderer.draw_text(
                        &l1,
                        &self.renderer.fmt_body,
                        rect(tx, card_r.top + 7.0, right_limit, card_r.top + 29.0),
                        ink(0.95),
                    );
                    if !l2.is_empty() {
                        self.renderer.draw_text(
                            &l2,
                            &self.renderer.fmt_small,
                            rect(tx, card_r.top + 29.0, card_r.right - 14.0, card_r.top + 48.0),
                            ink(0.66),
                        );
                    }
                    self.renderer.draw_text(
                        &meta,
                        &self.renderer.fmt_small,
                        rect(tx, card_r.bottom - 22.0, card_r.right - 14.0, card_r.bottom - 5.0),
                        ink(0.48),
                    );
                }

                // Action buttons (Pin star always visible if pinned; full set on hover/selected)
                if e.pinned || is_hov || is_sel {
                    let pin_hov = self.hovered == Some(ClipHit::PinBtn(i));
                    if pin_hov {
                        self.renderer.fill_rr(pin_r, 6.0, surf(0.18, 0.12));
                    }
                    let star_col = if e.pinned {
                        rgba(0.98, 0.76, 0.22, 0.98)
                    } else {
                        ink(0.55)
                    };
                    self.renderer.draw_text(
                        if e.pinned { "★" } else { "☆" },
                        &self.renderer.fmt_small_center,
                        pin_r,
                        star_col,
                    );
                }
                if is_hov || is_sel {
                    if let Some(psr) = pin_screen_r {
                        let ps_hov = self.hovered == Some(ClipHit::PinToScreenBtn(i));
                        self.renderer.fill_rr(
                            psr,
                            6.0,
                            if ps_hov { accent(0.32) } else { surf(0.14, 0.09) },
                        );
                        self.renderer.draw_text(
                            "贴图",
                            &self.renderer.fmt_small_center,
                            psr,
                            if ps_hov { accent(0.98) } else { ink(0.86) },
                        );
                    }
                    let del_hov = self.hovered == Some(ClipHit::DeleteBtn(i));
                    if del_hov {
                        self.renderer.fill_rr(del_r, 6.0, rgba(0.90, 0.24, 0.28, 0.85));
                    }
                    self.renderer.draw_text(
                        "×",
                        &self.renderer.fmt_small_center,
                        del_r,
                        if del_hov { rgba(1.0, 1.0, 1.0, 0.98) } else { ink(0.62) },
                    );
                }
            }
        }
        self.renderer.pop_clip();

        // Thin scrollbar when content overflows
        let total_h = self.total_content_height(&entries);
        let vp_h = (vp.bottom - vp.top).max(1.0);
        if total_h > vp_h + 2.0 {
            let max_s = (total_h - vp_h).max(1.0);
            let frac = (vp_h / total_h).clamp(0.10, 0.90);
            let bar_h = vp_h * frac;
            let bar_y = vp.top + (self.scroll_px / max_s) * (vp_h - bar_h);
            self.renderer.fill_rr(
                rect(PANEL_W_DIP - 8.5, bar_y, PANEL_W_DIP - 5.0, bar_y + bar_h),
                1.75,
                surf(0.28, 0.24),
            );
        }

        // 4. Footer legend / toast
        let foot_y = PANEL_H_DIP - FOOTER_H_DIP;
        self.renderer
            .draw_line(14.0, foot_y, PANEL_W_DIP - 14.0, foot_y, 1.0, surf(0.10, 0.10));
        let toast_txt = self
            .toast
            .as_ref()
            .filter(|(_, t)| t.elapsed() < Duration::from_millis(1300))
            .map(|(s, _)| s.as_str());
        let foot_r = rect(14.0, foot_y, PANEL_W_DIP - 14.0, PANEL_H_DIP);
        if let Some(msg) = toast_txt {
            self.renderer
                .draw_text(msg, &self.renderer.fmt_small_center, foot_r, accent(0.96));
        } else {
            let ret_days = self.store.lock().map(|st| st.retention_days()).unwrap_or(7);
            let ret_label = crate::features::dock::config::clipboard_retention_label(ret_days);
            let hint = if ret_days == 0 {
                format!("Enter 粘贴 · Shift+Enter 纯文本 · Ctrl+P 收藏 · {}保存", ret_label)
            } else {
                format!("Enter 粘贴 · Shift+Enter 纯文本 · Ctrl+P 收藏 · 保留{}", ret_label)
            };
            self.renderer.draw_text(
                &hint,
                &self.renderer.fmt_small_center,
                foot_r,
                ink(0.50),
            );
        }

        let _ = self.renderer.end_frame();
    }
}

unsafe extern "system" fn clipboard_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_PAINT
        | WM_DWMCOMPOSITIONCHANGED
        | WM_ACTIVATE
        | WM_TIMER
        | WM_MOUSEMOVE
        | WM_LBUTTONDOWN
        | WM_LBUTTONUP
        | WM_MOUSEWHEEL
        | WM_KEYDOWN
        | WM_CHAR
        | WM_IME_STARTCOMPOSITION
        | WM_IME_COMPOSITION
        | WM_IME_ENDCOMPOSITION
        | WM_SETCURSOR
        | WM_CLOSE
        | WM_DESTROY => {}
        _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
    }

    if let Some(rc) = win32_util::clone_wnd_rc::<ClipboardPanelInner>(hwnd) {
        let Ok(mut p) = rc.try_borrow_mut() else {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        };
        match msg {
            WM_PAINT => {
                let _ = ValidateRect(hwnd, None);
                p.render_frame();
                return LRESULT(0);
            }
            WM_DWMCOMPOSITIONCHANGED => {
                let light = p.is_light;
                drop(p);
                apply_acrylic(hwnd, light);
                return LRESULT(0);
            }
            WM_ACTIVATE => {
                if (wparam.0 & 0xFFFF) as u32 == WA_INACTIVE
                    && p.open
                    && p.opened_at.elapsed() >= Duration::from_millis(160)
                {
                    p.hide();
                }
                return LRESULT(0);
            }
            WM_TIMER => {
                if wparam.0 == CLIP_CARET_TIMER {
                    p.caret_on = !p.caret_on;
                    p.render_frame();
                } else if wparam.0 == CLIP_TOAST_TIMER {
                    let _ = KillTimer(hwnd, CLIP_TOAST_TIMER);
                    p.toast = None;
                    p.render_frame();
                } else if wparam.0 == CLIP_OUTSIDE_TIMER {
                    p.check_outside_click();
                }
                return LRESULT(0);
            }
            WM_MOUSEMOVE => {
                let s = 96.0 / p.dpi;
                let x = ((lparam.0 & 0xFFFF) as i16 as f32) * s;
                let y = (((lparam.0 >> 16) & 0xFFFF) as i16 as f32) * s;
                let nh = p.hit_test(x, y);
                if nh != p.hovered {
                    p.hovered = nh;
                    if let Some(ClipHit::Card(idx)) = nh {
                        p.selected = idx;
                    }
                    p.render_frame();
                }
                return LRESULT(0);
            }
            WM_LBUTTONDOWN => {
                return LRESULT(0);
            }
            WM_LBUTTONUP => {
                let s = 96.0 / p.dpi;
                let x = ((lparam.0 & 0xFFFF) as i16 as f32) * s;
                let y = (((lparam.0 >> 16) & 0xFFFF) as i16 as f32) * s;
                p.on_click(x, y);
                return LRESULT(0);
            }
            WM_MOUSEWHEEL => {
                let delta = ((wparam.0 >> 16) & 0xFFFF) as i16;
                p.scroll_px -= (delta as f32 / 120.0) * 58.0;
                p.clamp_scroll();
                p.render_frame();
                return LRESULT(0);
            }
            WM_KEYDOWN => {
                p.on_keydown(wparam.0 as u32);
                return LRESULT(0);
            }
            WM_CHAR => {
                if let Some(ch) = char::from_u32(wparam.0 as u32) {
                    p.on_char(ch);
                }
                return LRESULT(0);
            }
            WM_IME_STARTCOMPOSITION => {
                p.update_ime_position();
            }
            WM_IME_COMPOSITION => {
                let himc = ImmGetContext(hwnd);
                if !himc.is_invalid() {
                    if (lparam.0 as u32 & GCS_COMPSTR.0) != 0 {
                        let bytes = ImmGetCompositionStringW(himc, GCS_COMPSTR, None, 0);
                        if bytes >= 0 {
                            let u16_len = (bytes as usize) / 2;
                            let byte_cap = (u16_len * 2) as u32;
                            let mut buf = vec![0u16; u16_len];
                            if byte_cap > 0 {
                                ImmGetCompositionStringW(
                                    himc,
                                    GCS_COMPSTR,
                                    Some(buf.as_mut_ptr() as *mut _),
                                    byte_cap,
                                );
                            }
                            p.ime_comp = String::from_utf16_lossy(&buf);
                            p.rebuild_filtered();
                            p.render_frame();
                        }
                    }
                    if (lparam.0 as u32 & GCS_RESULTSTR.0) != 0 {
                        let bytes = ImmGetCompositionStringW(himc, GCS_RESULTSTR, None, 0);
                        if bytes > 0 {
                            let u16_len = (bytes as usize) / 2;
                            let byte_cap = (u16_len * 2) as u32;
                            if byte_cap > 0 {
                                let mut buf = vec![0u16; u16_len];
                                ImmGetCompositionStringW(
                                    himc,
                                    GCS_RESULTSTR,
                                    Some(buf.as_mut_ptr() as *mut _),
                                    byte_cap,
                                );
                                let committed = String::from_utf16_lossy(&buf);
                                p.ime_comp.clear();
                                p.insert_text(&committed);
                            }
                        }
                    }
                    let _ = ImmReleaseContext(hwnd, himc);
                }
                return LRESULT(0);
            }
            WM_IME_ENDCOMPOSITION => {
                if !p.ime_comp.is_empty() {
                    p.ime_comp.clear();
                    p.rebuild_filtered();
                    p.render_frame();
                }
                return LRESULT(0);
            }
            WM_SETCURSOR => {
                let cur = match p.hovered {
                    Some(ClipHit::InputBox) => IDC_IBEAM,
                    Some(_) => IDC_HAND,
                    None => IDC_ARROW,
                };
                if let Ok(h) = LoadCursorW(None, cur) {
                    SetCursor(h);
                }
                return LRESULT(1);
            }
            WM_CLOSE | WM_DESTROY => return LRESULT(0),
            _ => {}
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn apply_acrylic(hwnd: HWND, is_light: bool) {
    unsafe {
        let dark: i32 = if is_light { 0 } else { 1 };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &dark as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        let border_col: u32 = if is_light { 0x00D6_DCE4 } else { 0x0046_4D5B };
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_BORDER_COLOR,
            &border_col as *const u32 as *const _,
            std::mem::size_of::<u32>() as u32,
        );
    }
    let _ = win32_util::set_window_accent_policy(
        hwnd,
        4,
        2,
        if is_light { 0xD2FA_F8F5 } else { 0xC616_1A24 },
    );
}

fn cursor_monitor_info() -> (RECT, f32) {
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let rc = if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            mi.rcMonitor
        } else {
            RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            }
        };
        let mut dx = 96u32;
        let mut dy = 96u32;
        let _ = GetDpiForMonitor(hmon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy);
        (rc, dx.max(96) as f32)
    }
}

fn fit_aspect_f32(bounds: D2D_RECT_F, src_w: f32, src_h: f32) -> D2D_RECT_F {
    let bw = (bounds.right - bounds.left).max(1.0);
    let bh = (bounds.bottom - bounds.top).max(1.0);
    let scale = (bw / src_w).min(bh / src_h);
    let dw = src_w * scale;
    let dh = src_h * scale;
    let l = bounds.left + (bw - dw) * 0.5;
    let t = bounds.top + (bh - dh) * 0.5;
    rect(l, t, l + dw, t + dh)
}

fn char_to_byte(s: &str, char_idx: usize) -> usize {
    s.char_indices()
        .nth(char_idx)
        .map(|(b, _)| b)
        .unwrap_or(s.len())
}

fn build_compact_text_preview(raw: &str) -> String {
    truncate_chars(raw.trim(), 320)
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (i, ch) in s.chars().enumerate() {
        if i >= max_chars {
            out.push('…');
            break;
        }
        out.push(ch);
    }
    out
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn next_entry_id(now: u64) -> u64 {
    let seq = ENTRY_SEQ.fetch_add(1, Ordering::Relaxed) & 0xFFFF;
    (now << 16) | seq
}

fn unix_to_local_systemtime(unix_secs: u64) -> Option<SYSTEMTIME> {
    // Windows FILETIME epoch is 1601-01-01 (11,644,473,600 seconds before 1970-01-01), in 100ns ticks
    let ticks = unix_secs.checked_add(11_644_473_600)?.checked_mul(10_000_000)?;
    let ft_utc = FILETIME {
        dwLowDateTime: (ticks & 0xFFFF_FFFF) as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let mut ft_local = FILETIME::default();
    let mut st = SYSTEMTIME::default();
    unsafe {
        FileTimeToLocalFileTime(&ft_utc, &mut ft_local).ok()?;
        FileTimeToSystemTime(&ft_local, &mut st).ok()?;
    }
    Some(st)
}

fn format_saved_timestamp(now: u64, ts: u64) -> String {
    let diff = now.saturating_sub(ts);
    if let (Some(now_st), Some(ts_st)) =
        (unix_to_local_systemtime(now), unix_to_local_systemtime(ts))
    {
        let hhmm = format!("{:02}:{:02}", ts_st.wHour, ts_st.wMinute);
        if diff < 60 {
            return format!("刚刚 · {}", hhmm);
        }
        if now_st.wYear == ts_st.wYear
            && now_st.wMonth == ts_st.wMonth
            && now_st.wDay == ts_st.wDay
        {
            return format!("今天 {}", hhmm);
        }
        if let Some(yest_st) = unix_to_local_systemtime(now.saturating_sub(86_400)) {
            if yest_st.wYear == ts_st.wYear
                && yest_st.wMonth == ts_st.wMonth
                && yest_st.wDay == ts_st.wDay
            {
                return format!("昨天 {}", hhmm);
            }
        }
        return format!("{:02}-{:02} {}", ts_st.wMonth, ts_st.wDay, hhmm);
    }
    if diff < 45 {
        "刚刚".to_string()
    } else if diff < 3600 {
        format!("{} 分钟前", (diff / 60).max(1))
    } else if diff < 86400 {
        format!("{} 小时前", diff / 3600)
    } else {
        format!("{} 天前", diff / 86400)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clipboard_store_deduplicates_persists_pins_and_prunes_cleanly() {
        let _com = crate::core::win32_util::ComGuard::init_sta();
        let root = std::env::temp_dir().join(format!(
            "deskpad_clip_store_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);

        let mut store = ClipboardStore::load_from(root.clone(), 7);
        assert!(store.record_payload(ClipboardPayload::Text("Hello DeskPad".into()), "VS Code".into()));
        assert!(store.record_payload(ClipboardPayload::Text("第二条中文内容".into()), "微信".into()));
        assert_eq!(store.entries.len(), 2);
        assert_eq!(store.entries[0].text.as_deref(), Some("第二条中文内容"));

        // Re-copying identical text deduplicates & promotes to top without growing count!
        let first_id = store.entries[1].id;
        assert!(store.toggle_pin(first_id));
        assert!(store.record_payload(ClipboardPayload::Text("Hello DeskPad".into()), "Chrome".into()));
        assert_eq!(store.entries.len(), 2);
        assert_eq!(store.entries[0].id, first_id);
        assert!(store.entries[0].pinned, "pin state preserved on dedup");

        // Retention expiry drops old unpinned entries while ALWAYS keeping pinned favorites!
        let old_ts = now_unix().saturating_sub(3 * 86_400);
        store.entries[0].created_unix = old_ts; // pinned favorite (3 days old) -> MUST SURVIVE
        store.entries[1].created_unix = old_ts; // unpinned item (3 days old) -> MUST EXPIRE under 1-day retention
        assert!(store.set_retention_days(1));
        assert_eq!(store.entries.len(), 1);
        assert_eq!(store.entries[0].id, first_id);

        // Reload from disk verifies JSON persistence
        let reloaded = ClipboardStore::load_from(root.clone(), 1);
        assert_eq!(reloaded.entries.len(), 1);
        assert_eq!(reloaded.entries[0].text.as_deref(), Some("Hello DeskPad"));

        // Timestamp formatting includes exact HH:MM
        let now = now_unix();
        assert!(format_saved_timestamp(now, now).contains(':'));

        // Verify path traversal filenames are strictly rejected
        assert!(is_safe_image_filename("123456.png"));
        assert!(!is_safe_image_filename("..\\..\\Windows\\win.ini"));
        assert!(!is_safe_image_filename("C:\\Windows\\win.ini"));
        assert!(!is_safe_image_filename("sub/123.png"));
        assert!(!is_safe_image_filename("evil.exe"));

        // Verify on-disk history.json is encrypted with DPAPI (plaintext secret not visible!)
        let disk_raw = fs::read_to_string(root.join("history.json")).unwrap();
        assert!(!disk_raw.contains("Hello DeskPad"), "clipboard history must be DPAPI-encrypted at rest");

        // Regression M-04: Full SHA-256 distinguishes same-size images differing by a single pixel,
        // and orphan PNGs inside `images/` are garbage-collected cleanly!
        let img_a = vec![0x40u8; 64 * 64 * 4];
        let mut img_b = img_a.clone();
        // Flip a single pixel right in the middle (missed by coarse stride hashing!)
        img_b[(32 * 64 + 31) * 4] = 0xFE;
        assert!(store.record_payload(
            ClipboardPayload::Image {
                width: 64,
                height: 64,
                bgra: img_a.clone(),
            },
            "Snip".into()
        ));
        assert!(store.record_payload(
            ClipboardPayload::Image {
                width: 64,
                height: 64,
                bgra: img_b,
            },
            "Snip".into()
        ));
        let img_count = store
            .entries
            .iter()
            .filter(|e| e.kind == ClipboardKind::Image)
            .count();
        assert_eq!(img_count, 2, "distinct same-dimension screenshots must not collide");

        let orphan = root.join("images").join("orphan_999.png");
        fs::write(&orphan, b"stale").unwrap();
        let _reloaded_gc = ClipboardStore::load_from(root.clone(), 7);
        assert!(!orphan.exists(), "orphan image file must be garbage-collected on load");

        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn fs1_clipboard_store_offloads_large_text_and_bounds_pinned_and_resident_bytes() {
        let _com = crate::core::win32_util::ComGuard::init_sta();
        let root = std::env::temp_dir().join(format!(
            "deskpad_clip_fs1_test_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);

        let mut store = ClipboardStore::load_from(root.clone(), 30);
        let secret_marker = "DESKPAD_SECRET_LARGE_PAYLOAD";
        let mut expected_texts = Vec::new();
        for i in 0..10usize {
            let body = format!("{secret_marker}_{i:02}_") + &"X".repeat(128 * 1024);
            expected_texts.push(body.clone());
            assert!(store.record_payload(ClipboardPayload::Text(body), "VS Code".into()));
        }
        assert_eq!(store.entries.len(), 10);
        assert!(
            store.resident_text_bytes() <= MAX_RESIDENT_TEXT_BYTES,
            "resident text bytes {} must stay within budget {}",
            store.resident_text_bytes(),
            MAX_RESIDENT_TEXT_BYTES
        );
        for (i, expected) in expected_texts.iter().enumerate() {
            let entry = &store.entries[9 - i];
            assert!(
                entry.text.is_none(),
                "oversized entry {i} must offload full text out of resident RAM"
            );
            assert!(entry.text_file.is_some(), "oversized entry {i} must keep DPAPI archive file");
            assert_eq!(entry.display_char_count(), expected.chars().count());
            assert_eq!(
                store.load_entry_text(entry).as_deref(),
                Some(expected.as_str()),
                "offloaded entry {i} must restore exact full text losslessly"
            );
        }

        // Deduplicating an identical large text must not grow count and promotes it to index 0
        assert!(store.record_payload(ClipboardPayload::Text(expected_texts[0].clone()), "Chrome".into()));
        assert_eq!(store.entries.len(), 10);
        let promoted_id = store.entries[0].id;
        assert_eq!(
            store.load_entry_text(&store.entries[0]).as_deref(),
            Some(expected_texts[0].as_str())
        );

        // Neither history.json nor archived text files may leak plaintext secrets
        let disk_raw = fs::read_to_string(root.join("history.json")).unwrap();
        assert!(!disk_raw.contains(secret_marker));
        let texts_dir = root.join("texts");
        for item in fs::read_dir(&texts_dir).unwrap().flatten() {
            let raw = fs::read(item.path()).unwrap();
            assert!(raw.starts_with(DPAPI_TEXT_MAGIC), "archived text must use DPCT1 DPAPI magic");
            assert!(!String::from_utf8_lossy(&raw).contains(secret_marker));
        }

        // Validate text filename safety helper
        assert!(is_safe_text_filename("123456.bin"));
        assert!(!is_safe_text_filename("..\\..\\Windows\\win.ini"));
        assert!(!is_safe_text_filename("sub/123.bin"));
        assert!(!is_safe_text_filename("123.png"));

        // Orphan archived text files must be garbage-collected on reload
        let orphan_txt = texts_dir.join("orphan_999.bin");
        fs::write(&orphan_txt, b"stale").unwrap();
        let mut reloaded = ClipboardStore::load_from(root.clone(), 30);
        assert!(!orphan_txt.exists(), "orphan text archive must be GC'd on load");
        assert!(reloaded.resident_text_bytes() <= MAX_RESIDENT_TEXT_BYTES);
        let promoted_entry = reloaded
            .entries
            .iter()
            .find(|e| e.id == promoted_id)
            .expect("promoted offloaded entry must survive reload");
        assert_eq!(
            reloaded.load_entry_text(promoted_entry).as_deref(),
            Some(expected_texts[0].as_str())
        );

        // Deleting an offloaded entry must delete its archive file too
        let del_entry = reloaded.entries[0].clone();
        let del_path = reloaded.text_path(&del_entry).unwrap();
        assert!(del_path.exists());
        assert!(reloaded.delete_entry(del_entry.id));
        assert!(!del_path.exists(), "deleting offloaded entry must remove archive file");

        // Cap pinned favorites strictly at MAX_PINNED_ITEMS while keeping resident RAM bounded
        for i in 0..(MAX_PINNED_ITEMS + 25) {
            let txt = if i < 15 {
                format!("pinned_big_{i:03}_") + &"Z".repeat(64 * 1024)
            } else {
                format!("pinned_small_{i:03}")
            };
            assert!(reloaded.record_payload(ClipboardPayload::Text(txt), "Note".into()));
            let top_id = reloaded.entries[0].id;
            let _ = reloaded.toggle_pin(top_id);
        }
        let pinned_cnt = reloaded.entries.iter().filter(|e| e.pinned).count();
        assert_eq!(
            pinned_cnt, MAX_PINNED_ITEMS,
            "pinned favorites must be capped at MAX_PINNED_ITEMS ({MAX_PINNED_ITEMS})"
        );
        assert!(
            reloaded.entries.len() <= MAX_PINNED_ITEMS + MAX_UNPINNED_ITEMS,
            "total entries {} must stay bounded",
            reloaded.entries.len()
        );
        assert!(
            reloaded.resident_text_bytes() <= MAX_RESIDENT_TEXT_BYTES,
            "resident bytes {} must remain bounded even with max pinned favorites",
            reloaded.resident_text_bytes()
        );

        // Legacy plaintext history.json containing a large inline text migrates to offloaded archive
        let legacy_dir = root.join("legacy");
        fs::create_dir_all(&legacy_dir).unwrap();
        let huge_legacy = "LEGACY_HUGE_".to_string() + &"L".repeat(96 * 1024);
        let legacy_payload = ClipboardDiskFormat {
            entries: vec![ClipboardEntry {
                id: 42,
                kind: ClipboardKind::Text,
                created_unix: now_unix(),
                pinned: true,
                content_hash: image_codec::fnv1a_64(huge_legacy.as_bytes()),
                source_app: "Old".into(),
                text: Some(huge_legacy.clone()),
                text_file: None,
                text_preview: None,
                text_char_count: None,
                text_byte_len: 0,
                files: Vec::new(),
                image_file: None,
                img_w: 0,
                img_h: 0,
            }],
        };
        persistence::atomic_write_json(&legacy_dir.join("history.json"), &legacy_payload, false)
            .unwrap();
        let migrated = ClipboardStore::load_from(legacy_dir.clone(), 7);
        assert_eq!(migrated.entries.len(), 1);
        assert!(migrated.entries[0].text.is_none());
        assert!(migrated.entries[0].text_file.is_some());
        assert_eq!(
            migrated.load_entry_text(&migrated.entries[0]).as_deref(),
            Some(huge_legacy.as_str())
        );

        let _ = fs::remove_dir_all(&root);
    }
}
