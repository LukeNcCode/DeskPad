use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use serde_json::Value;
use windows::core::{Interface, PWSTR};
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows::Storage::Streams::DataReader;
use windows::Win32::Foundation::{BOOL, CloseHandle, FILETIME, HWND, LPARAM, MAX_PATH, WPARAM};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeHighQualityCubic,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::Media::Audio::Endpoints::IAudioMeterInformation;
use windows::Win32::Media::Audio::{
    AudioSessionStateActive, IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator,
    MMDeviceEnumerator, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::SystemInformation::{GetSystemTimeAsFileTime, GetTickCount64};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowTextW, GetWindowThreadProcessId, PostMessageW, WM_APP,
    WM_APPCOMMAND,
};

use crate::graphics::icon_loader::IconPixels;
use crate::platform::lyrics::{self, MusicProvider};

/// Posted to `dock_hwnd` whenever NetEase / QQ Music playback or live lyric line updates.
pub const WM_MEDIA_UPDATED: u32 = WM_APP + 46;

const APPCOMMAND_MEDIA_NEXTTRACK: usize = 11;
const APPCOMMAND_MEDIA_PREVIOUSTRACK: usize = 12;
const APPCOMMAND_MEDIA_PLAY_PAUSE: usize = 14;

/// NetEase Cloud Music 3.x `cloudmusic.elog` 1-byte substitution decode table.
const fn build_elog_decode_table() -> [u8; 256] {
    let mut table = [0u8; 256];
    let mut b = 0usize;
    while b < 256 {
        let hi = (b >> 4) ^ (((b & 15) + 8) & 15);
        let lo = ((b >> 6) << 2) | ((!(b >> 4)) & 3);
        table[b] = ((hi << 4) | lo) as u8;
        b += 1;
    }
    table
}

const fn find_encoded_newline(table: &[u8; 256]) -> u8 {
    let mut b = 0usize;
    while b < 256 {
        if table[b] == b'\n' {
            return b as u8;
        }
        b += 1;
    }
    b'\n'
}

const ELOG_DECODE_TABLE: [u8; 256] = build_elog_decode_table();
const ELOG_ENCODED_NL: u8 = find_encoded_newline(&ELOG_DECODE_TABLE);

#[derive(Debug, Clone, Default)]
pub struct MediaSnapshot {
    pub active: bool,
    pub playing: bool,
    pub provider: Option<MusicProvider>,
    /// Exact numeric song ID when available (e.g. from NetEase `cloudmusic.elog`).
    pub song_id: Option<u64>,
    /// Live host PID for incremental NetEase `.elog` polling.
    pub player_pid: u32,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub source_app: String,
    /// Current synced LRC lyric line (empty while loading or for instrumental tracks).
    pub current_lyric: String,
    pub can_play_pause: bool,
    pub can_next: bool,
    pub can_prev: bool,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub thumbnail: Option<IconPixels>,
    pub thumb_version: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaCommand {
    TogglePlayPause,
    Next,
    Previous,
}

/// Incremental, zero-injection NetEase Cloud Music 3.x `cloudmusic.elog` state machine.
/// Reads exact `songId`, `songDuration`, `setPlayingPosition` seeks, `appRestore`, `PlayerBuffering`,
/// track end, and `native播放state` play/pause transitions with 1ms `GetTickCount64()` precision!
#[derive(Debug, Default)]
struct NeteaseElogTracker {
    active_pid: u32,
    offset: Option<u64>,
    carry: Vec<u8>,
    song_id: Option<u64>,
    duration_secs: f64,
    pos_secs: f64,
    at_tick_secs: f64,
    playing: bool,
    buffering: bool,
    has_events: bool,
}

impl NeteaseElogTracker {
    fn reset_state(&mut self) {
        self.song_id = None;
        self.duration_secs = 0.0;
        self.pos_secs = 0.0;
        self.at_tick_secs = 0.0;
        self.playing = false;
        self.buffering = false;
        self.has_events = false;
    }

    fn elog_path() -> Option<PathBuf> {
        let local = std::env::var_os("LOCALAPPDATA")?;
        Some(
            PathBuf::from(local)
                .join("NetEase")
                .join("CloudMusic")
                .join("cloudmusic.elog"),
        )
    }

    fn pos_at(&self, tick_secs: f64) -> f64 {
        let raw = if self.playing && !self.buffering {
            self.pos_secs + (tick_secs - self.at_tick_secs).max(0.0)
        } else {
            self.pos_secs
        };
        if self.duration_secs > 1.0 {
            raw.clamp(0.0, self.duration_secs)
        } else {
            raw.max(0.0)
        }
    }

    fn current_pos_secs(&self) -> f64 {
        let now_t = unsafe { GetTickCount64() } as f64 / 1000.0;
        self.pos_at(now_t)
    }

    fn mark(&mut self, t: f64, pos: Option<f64>, playing: Option<bool>, buffering: Option<bool>) {
        let p = match pos {
            Some(explicit) => explicit.max(0.0),
            None => self.pos_at(t),
        };
        self.pos_secs = p;
        self.at_tick_secs = t;
        if let Some(pl) = playing {
            self.playing = pl;
        }
        if let Some(buf) = buffering {
            self.buffering = buf;
        }
        self.has_events = true;
    }

    fn poll(&mut self, live_pid: u32) -> bool {
        if live_pid == 0 {
            return false;
        }
        let Some(path) = Self::elog_path() else {
            return false;
        };
        if crate::core::win32_util::has_reparse_point_in_ancestors(&path) {
            return false;
        }
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            self.offset = None;
            self.reset_state();
            return false;
        };
        if !meta.is_file() {
            return false;
        }
        let size = meta.len();

        if self.active_pid != live_pid {
            self.active_pid = live_pid;
            self.offset = None;
            self.carry.clear();
            self.reset_state();
        }

        let start_off = match self.offset {
            None => {
                // Initial replay of the last 4 MB for the currently live NetEase PID
                self.carry.clear();
                self.reset_state();
                size.saturating_sub(4 * 1024 * 1024)
            }
            Some(off) if size < off => {
                // Log file rotated/truncated
                self.carry.clear();
                self.reset_state();
                0
            }
            Some(off) if size == off => {
                return false;
            }
            Some(off) => off,
        };

        let Ok(mut f) = File::open(&path) else {
            return false;
        };
        if f.seek(SeekFrom::Start(start_off)).is_err() {
            return false;
        }
        let to_read = (size - start_off).min(4 * 1024 * 1024) as usize;
        let mut raw = vec![0u8; to_read];
        let Ok(read_n) = f.read(&mut raw) else {
            return false;
        };
        raw.truncate(read_n);
        self.offset = Some(start_off + read_n as u64);

        if raw.is_empty() {
            return false;
        }

        let mut combined = std::mem::take(&mut self.carry);
        combined.extend_from_slice(&raw);

        let mut start = 0usize;
        let mut decoded = Vec::with_capacity(512);
        let mut updated = false;
        for (i, &b) in combined.iter().enumerate() {
            if b == ELOG_ENCODED_NL {
                let line_raw = &combined[start..i];
                start = i + 1;
                if line_raw.is_empty() {
                    continue;
                }
                decoded.clear();
                decoded.extend(line_raw.iter().map(|&x| ELOG_DECODE_TABLE[x as usize]));
                let line = String::from_utf8_lossy(&decoded);
                if self.feed_line(&line, Some(live_pid)) {
                    updated = true;
                }
            }
        }
        if start < combined.len() {
            let rem = &combined[start..];
            let keep = rem.len().min(65536);
            self.carry.extend_from_slice(&rem[rem.len() - keep..]);
        }
        updated
    }

    fn feed_line(&mut self, line: &str, filter_pid: Option<u32>) -> bool {
        let Some((pid, tick_secs)) = parse_elog_header(line) else {
            return false;
        };
        if let Some(want_pid) = filter_pid {
            if pid != want_pid {
                return false;
            }
        }

        if line.contains("exitApp") {
            self.reset_state();
            return true;
        }
        if let Some(after) = line.split("Process ").nth(1) {
            if let Some(pid_s) = after.split(" exited").next() {
                if pid_s.trim().parse::<u32>().ok() == Some(pid) {
                    self.reset_state();
                    return true;
                }
            }
        }

        // Fast filter: only parse lines that actually carry playback state
        if !line.contains("【playing】") {
            return false;
        }

        if line.contains("\"appRestore") {
            if let Some(obj) = extract_trailing_json(line) {
                if let Some(sid) = json_u64_or_str(obj.get("id").or_else(|| obj.get("trackId"))) {
                    self.song_id = Some(sid);
                }
                let cur = obj.get("current").and_then(|v| v.as_f64()).unwrap_or(0.0);
                let paused = obj.get("pause").and_then(|v| v.as_bool()).unwrap_or(true);
                self.mark(tick_secs, Some(cur), Some(!paused), Some(false));
                return true;
            }
        } else if line.contains("\"playOneTrackInPlayingList\"") || line.contains("\"nativePlay\"") {
            if let Some(obj) = extract_trailing_json(line) {
                let tr = obj.get("track").unwrap_or(&obj);
                if let Some(sid) = json_u64_or_str(tr.get("id").or_else(|| obj.get("id"))) {
                    if self.song_id != Some(sid) {
                        self.song_id = Some(sid);
                        self.duration_secs = 0.0;
                    }
                }
                if let Some(dur_ms) = json_f64_or_str(tr.get("duration")) {
                    if dur_ms > 1000.0 {
                        self.duration_secs = dur_ms / 1000.0;
                    }
                }
                self.mark(tick_secs, Some(0.0), Some(false), Some(false));
                return true;
            }
        } else if line.contains("\"native播放资源") {
            if let Some(obj) = extract_trailing_json(line) {
                if let Some(sid) = json_u64_or_str(obj.get("songId")) {
                    if self.song_id != Some(sid) {
                        self.song_id = Some(sid);
                        self.duration_secs = 0.0;
                    }
                }
                if let Some(dur_ms) = json_f64_or_str(obj.get("songDuration")) {
                    if dur_ms > 1000.0 {
                        self.duration_secs = dur_ms / 1000.0;
                    }
                }
                // Wait for `native播放state, 1` (after any `loadingSeek`/`setPlayingPosition`) to start ticking!
                self.mark(tick_secs, Some(0.0), Some(false), Some(false));
                return true;
            }
        } else if let Some(after) = line.split("\"setPlayingPosition\"").nth(1) {
            if let Some(pos) = parse_first_f64_after_comma(after) {
                self.mark(tick_secs, Some(pos), None, None);
                return true;
            }
        } else if line.contains("\"PlayerBufferingEnd\"") {
            if self.buffering {
                self.mark(tick_secs, None, None, Some(false));
                return true;
            }
        } else if line.contains("\"PlayerBuffering\"") {
            self.mark(tick_secs, None, None, Some(true));
            return true;
        } else if line.contains("native播放结束---") || line.contains("\"stop playId=\"") {
            self.mark(tick_secs, None, Some(false), Some(false));
            return true;
        } else if let Some(after) = line.split("\"native播放state\"").nth(1) {
            if let Some(state_val) = parse_first_f64_after_comma(after) {
                let st = state_val.round() as i32;
                if let Some(sid) = parse_song_id_in_state_line(after) {
                    if self.song_id != Some(sid) {
                        self.song_id = Some(sid);
                        self.duration_secs = 0.0;
                    }
                }
                let next_buf = if st == 1 { None } else { Some(false) };
                self.mark(tick_secs, None, Some(st == 1), next_buf);
                return true;
            }
        }

        false
    }
}

fn parse_elog_header(line: &str) -> Option<(u32, f64)> {
    let rest = line.strip_prefix('[')?;
    let mut parts = rest.split(':');
    let pid: u32 = parts.next()?.parse().ok()?;
    let _tid = parts.next()?;
    let _date = parts.next()?;
    let tick_ms: u64 = parts.next()?.parse().ok()?;
    Some((pid, tick_ms as f64 / 1000.0))
}

fn extract_trailing_json(line: &str) -> Option<Value> {
    let start = line.find('{')?;
    let end = line.rfind('}')?;
    if end <= start {
        return None;
    }
    serde_json::from_str::<Value>(&line[start..=end]).ok()
}

fn json_u64_or_str(v: Option<&Value>) -> Option<u64> {
    let v = v?;
    if let Some(n) = v.as_u64() {
        return Some(n);
    }
    if let Some(s) = v.as_str() {
        let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
        return digits.parse::<u64>().ok();
    }
    None
}

fn json_f64_or_str(v: Option<&Value>) -> Option<f64> {
    let v = v?;
    if let Some(n) = v.as_f64() {
        return Some(n);
    }
    if let Some(s) = v.as_str() {
        return s.trim().parse::<f64>().ok();
    }
    None
}

fn parse_first_f64_after_comma(s: &str) -> Option<f64> {
    let after_comma = s.split_once(',')?.1.trim_start();
    let num: String = after_comma
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    num.parse::<f64>().ok()
}

fn parse_song_id_in_state_line(after_state: &str) -> Option<u64> {
    // e.g. `,1,"3409686959_BPOWSG"`
    let q = after_state.find('"')?;
    let rest = &after_state[q + 1..];
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.len() >= 4 {
        digits.parse::<u64>().ok()
    } else {
        None
    }
}

#[derive(Debug, Clone)]
struct PlaybackClock {
    track_key: String,
    base_pos_secs: f64,
    anchor: Instant,
    playing: bool,
    last_audio_at: Option<Instant>,
}

impl Default for PlaybackClock {
    fn default() -> Self {
        Self {
            track_key: String::new(),
            base_pos_secs: 0.0,
            anchor: Instant::now(),
            playing: false,
            last_audio_at: None,
        }
    }
}

impl PlaybackClock {
    fn current_pos(&self, duration_secs: f64) -> f64 {
        let raw = if self.playing {
            self.base_pos_secs + self.anchor.elapsed().as_secs_f64()
        } else {
            self.base_pos_secs
        };
        if duration_secs > 1.0 {
            raw.clamp(0.0, duration_secs)
        } else {
            raw.max(0.0)
        }
    }

    fn sync_track(
        &mut self,
        track_key: &str,
        playing: bool,
        authoritative_pos_secs: Option<f64>,
        duration_secs: f64,
    ) -> f64 {
        let now = Instant::now();
        if self.track_key != track_key {
            self.track_key = track_key.to_string();
            self.base_pos_secs = authoritative_pos_secs.unwrap_or(0.0).max(0.0);
            self.anchor = now;
            self.playing = playing;
        } else if let Some(ext_pos) = authoritative_pos_secs {
            let est = self.current_pos(duration_secs);
            if (ext_pos - est).abs() > 0.25 || self.playing != playing {
                self.base_pos_secs = ext_pos.max(0.0);
                self.anchor = now;
            }
            self.playing = playing;
        } else if self.playing != playing {
            self.base_pos_secs = self.current_pos(duration_secs);
            self.anchor = now;
            self.playing = playing;
        }
        self.current_pos(duration_secs)
    }

    fn clear(&mut self) {
        self.track_key.clear();
        self.base_pos_secs = 0.0;
        self.playing = false;
        self.last_audio_at = None;
    }
}

static SNAPSHOT_CACHE: OnceLock<Mutex<MediaSnapshot>> = OnceLock::new();
static REFRESH_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static THUMB_VERSION_SEQ: AtomicU64 = AtomicU64::new(1);
static LAST_TRACK_KEY: OnceLock<Mutex<String>> = OnceLock::new();
static PLAYBACK_CLOCK: OnceLock<Mutex<PlaybackClock>> = OnceLock::new();
static NETEASE_ELOG: OnceLock<Mutex<NeteaseElogTracker>> = OnceLock::new();

fn cache() -> &'static Mutex<MediaSnapshot> {
    SNAPSHOT_CACHE.get_or_init(|| Mutex::new(MediaSnapshot::default()))
}

fn track_key_cache() -> &'static Mutex<String> {
    LAST_TRACK_KEY.get_or_init(|| Mutex::new(String::new()))
}

fn playback_clock() -> &'static Mutex<PlaybackClock> {
    PLAYBACK_CLOCK.get_or_init(|| Mutex::new(PlaybackClock::default()))
}

fn netease_elog() -> &'static Mutex<NeteaseElogTracker> {
    NETEASE_ELOG.get_or_init(|| Mutex::new(NeteaseElogTracker::default()))
}

/// Strictly allows ONLY NetEase Cloud Music (`cloudmusic`) and QQ Music (`qqmusic`),
/// completely filtering out Chrome/Edge/Firefox web media (Douyin, Bilibili, YouTube, etc.)
/// and all video players!
pub fn classify_music_provider(raw: &str) -> Option<MusicProvider> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.contains("cloudmusic") || lower.contains("netease") {
        Some(MusicProvider::NetEase)
    } else if lower.contains("qqmusic") {
        Some(MusicProvider::QQMusic)
    } else {
        None
    }
}

/// Parses NetEase Cloud Music (`OrpheusBrowserHost`) or QQ Music (`TXGuiFoundation`) window titles
/// such as `"松花 - 浮萍草/东北宣传队"` or `"晴天 - 周杰伦 - QQ音乐"` into `(title, artist)`.
/// Returns `None` for idle/home window titles like `"网易云音乐"` or `"QQ音乐"`.
pub fn parse_music_window_title(raw: &str) -> Option<(String, String)> {
    let mut s = raw.trim();
    if s.is_empty() {
        return None;
    }
    for suf in [" - 网易云音乐", " - QQ音乐", " - QQ 音乐"] {
        if let Some(stripped) = s.strip_suffix(suf) {
            s = stripped.trim();
        }
    }
    let lower = s.to_ascii_lowercase();
    if matches!(
        s,
        "网易云音乐"
            | "QQ音乐"
            | "QQ 音乐"
            | "桌面歌词"
            | "迷你播放器"
            | "歌词"
            | "我的音乐"
            | "发现音乐"
    ) || lower == "cloudmusic"
        || lower == "qqmusic"
    {
        return None;
    }
    if let Some((title, artist)) = s.rsplit_once(" - ") {
        let t = title.trim();
        let a = artist.trim();
        if !t.is_empty() {
            return Some((t.to_string(), a.to_string()));
        }
    }
    None
}

pub fn get_cached_snapshot() -> MediaSnapshot {
    cache().lock().map(|g| g.clone()).unwrap_or_default()
}

static ELOG_POLL_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

fn trigger_async_elog_poll(pid: u32, notify_hwnd: HWND) {
    if pid == 0
        || ELOG_POLL_IN_FLIGHT
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
    {
        return;
    }
    let raw_hwnd = notify_hwnd.0 as isize;
    std::thread::spawn(move || {
        struct Guard;
        impl Drop for Guard {
            fn drop(&mut self) {
                ELOG_POLL_IN_FLIGHT.store(false, Ordering::Release);
            }
        }
        let _g = Guard;
        let updated = netease_elog()
            .lock()
            .map(|mut elog| elog.poll(pid))
            .unwrap_or(false);
        if updated && raw_hwnd != 0 {
            unsafe {
                let _ = PostMessageW(
                    HWND(raw_hwnd as *mut _),
                    WM_MEDIA_UPDATED,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    });
}

/// Fast, 100% non-blocking live lyric tick (called every ~300ms on the main UI thread):
/// - Reads cached NetEase `.elog` state in memory via `try_lock()` (0 disk I/O on the UI thread!)
///   and dispatches actual `.elog` file reads asynchronously on a coalesced worker thread.
/// - Returns `Some(updated_snapshot)` ONLY when the displayed lyric, play state, or progress changed!
pub fn tick_live_lyric(notify_hwnd: HWND) -> Option<MediaSnapshot> {
    let mut snap = cache().lock().ok()?.clone();
    if !snap.active {
        return None;
    }
    let provider = snap.provider?;
    let mut changed = false;

    // 1. Read in-memory NetEase `.elog` clock via non-blocking `try_lock()` and poll disk off-thread!
    let mut elog_pos: Option<f64> = None;
    if provider == MusicProvider::NetEase && snap.player_pid != 0 {
        if let Ok(elog) = netease_elog().try_lock() {
            if elog.has_events && elog.active_pid == snap.player_pid {
                if elog.playing != snap.playing {
                    snap.playing = elog.playing;
                    changed = true;
                }
                if elog.song_id.is_some() && elog.song_id != snap.song_id {
                    snap.song_id = elog.song_id;
                    changed = true;
                }
                if elog.duration_secs > 1.0 && snap.duration_secs <= 1.0 {
                    snap.duration_secs = elog.duration_secs;
                    changed = true;
                }
                elog_pos = Some(elog.current_pos_secs());
            }
        }
        trigger_async_elog_poll(snap.player_pid, notify_hwnd);
    }

    let parsed = lyrics::get_or_fetch_lyrics_async(
        provider,
        snap.song_id,
        &snap.title,
        &snap.artist,
        notify_hwnd,
    )
    .or_else(|| lyrics::get_cached_lyrics(provider, snap.song_id, &snap.title, &snap.artist));

    if let Some(ref pl) = parsed {
        if snap.duration_secs <= 1.0 {
            if let Some(d) = pl.duration_secs {
                snap.duration_secs = d;
                changed = true;
            }
        }
    }

    let pos = if let Some(ep) = elog_pos {
        let clamped = if snap.duration_secs > 1.0 {
            ep.clamp(0.0, snap.duration_secs)
        } else {
            ep.max(0.0)
        };
        if let Ok(mut clk) = playback_clock().lock() {
            let key = lyrics::make_lyric_cache_key(provider, snap.song_id, &snap.title, &snap.artist);
            clk.sync_track(&key, snap.playing, Some(clamped), snap.duration_secs);
        }
        clamped
    } else {
        playback_clock()
            .lock()
            .ok()
            .map(|c| c.current_pos(snap.duration_secs))
            .unwrap_or(snap.position_secs)
    };

    if (pos - snap.position_secs).abs() >= 0.35 {
        snap.position_secs = pos;
        changed = true;
    }

    let next_lyric = parsed
        .as_ref()
        .and_then(|pl| lyrics::lookup_lyric_line(&pl.lines, pos))
        .unwrap_or_default();
    if next_lyric != snap.current_lyric {
        snap.current_lyric = next_lyric;
        changed = true;
    }

    if changed {
        if let Ok(mut g) = cache().lock() {
            // Only write back live progress/lyric fields if the active track & artwork have NOT
            // changed concurrently (prevents clobbering a newly switched song from `request_async_refresh`).
            if g.active
                && g.provider == snap.provider
                && g.title == snap.title
                && g.artist == snap.artist
                && g.thumb_version == snap.thumb_version
                && g.player_pid == snap.player_pid
            {
                g.playing = snap.playing;
                g.song_id = snap.song_id;
                g.duration_secs = snap.duration_secs;
                g.position_secs = snap.position_secs;
                g.current_lyric = snap.current_lyric;
                return Some(g.clone());
            }
        }
        None
    } else {
        None
    }
}

pub fn request_async_refresh(notify_hwnd: HWND) {
    if REFRESH_IN_FLIGHT
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return;
    }
    let raw_hwnd = notify_hwnd.0 as isize;
    std::thread::spawn(move || {
        let prev = get_cached_snapshot();
        let next = query_media_sync(&prev, HWND(raw_hwnd as *mut _));
        let changed = next.active != prev.active
            || next.playing != prev.playing
            || next.provider != prev.provider
            || next.song_id != prev.song_id
            || next.title != prev.title
            || next.artist != prev.artist
            || next.current_lyric != prev.current_lyric
            || next.thumb_version != prev.thumb_version
            || (next.position_secs - prev.position_secs).abs() >= 0.8
            || (next.duration_secs - prev.duration_secs).abs() >= 0.8;

        if let Ok(mut g) = cache().lock() {
            *g = next;
        }
        REFRESH_IN_FLIGHT.store(false, Ordering::Release);
        if changed && raw_hwnd != 0 {
            unsafe {
                let _ = PostMessageW(
                    HWND(raw_hwnd as *mut _),
                    WM_MEDIA_UPDATED,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    });
}

pub fn send_command_async(cmd: MediaCommand, notify_hwnd: HWND) {
    let raw_hwnd = notify_hwnd.0 as isize;
    std::thread::spawn(move || {
        let _ = execute_command_mta(cmd);
        std::thread::sleep(std::time::Duration::from_millis(180));
        let prev = get_cached_snapshot();
        let next = query_media_sync(&prev, HWND(raw_hwnd as *mut _));
        if let Ok(mut g) = cache().lock() {
            *g = next;
        }
        if raw_hwnd != 0 {
            unsafe {
                let _ = PostMessageW(
                    HWND(raw_hwnd as *mut _),
                    WM_MEDIA_UPDATED,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    });
}

fn pick_whitelisted_smtc_session(
    mgr: &GlobalSystemMediaTransportControlsSessionManager,
) -> Option<(GlobalSystemMediaTransportControlsSession, MusicProvider)> {
    let mut best_paused: Option<(GlobalSystemMediaTransportControlsSession, MusicProvider)> = None;
    if let Ok(list) = mgr.GetSessions() {
        let len = list.Size().unwrap_or(0);
        for i in 0..len {
            let Ok(sess) = list.GetAt(i) else {
                continue;
            };
            let Ok(aumid) = sess.SourceAppUserModelId() else {
                continue;
            };
            let Some(provider) = classify_music_provider(&aumid.to_string()) else {
                continue;
            };
            let status = sess.GetPlaybackInfo().ok().and_then(|p| p.PlaybackStatus().ok());
            if status == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing) {
                return Some((sess, provider));
            }
            if status == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused)
                && best_paused.is_none()
            {
                best_paused = Some((sess, provider));
            }
        }
    }
    best_paused
}

fn execute_command_mta(cmd: MediaCommand) -> bool {
    let mut ok = false;
    unsafe {
        let ro = RoInitialize(RO_INIT_MULTITHREADED);
        let should_uninit = ro.is_ok();
        if let Ok(op) = GlobalSystemMediaTransportControlsSessionManager::RequestAsync() {
            if let Ok(mgr) = op.get() {
                if let Some((sess, _)) = pick_whitelisted_smtc_session(&mgr) {
                    ok = match cmd {
                        MediaCommand::TogglePlayPause => sess
                            .TryTogglePlayPauseAsync()
                            .and_then(|a| a.get())
                            .unwrap_or(false),
                        MediaCommand::Next => sess
                            .TrySkipNextAsync()
                            .and_then(|a| a.get())
                            .unwrap_or(false),
                        MediaCommand::Previous => sess
                            .TrySkipPreviousAsync()
                            .and_then(|a| a.get())
                            .unwrap_or(false),
                    };
                }
            }
        }
        if !ok {
            let preferred = get_cached_snapshot().provider;
            if let Some(win) = find_desktop_music_window(preferred) {
                let app_cmd = match cmd {
                    MediaCommand::TogglePlayPause => APPCOMMAND_MEDIA_PLAY_PAUSE,
                    MediaCommand::Next => APPCOMMAND_MEDIA_NEXTTRACK,
                    MediaCommand::Previous => APPCOMMAND_MEDIA_PREVIOUSTRACK,
                };
                let _ = PostMessageW(
                    win.hwnd,
                    WM_APPCOMMAND,
                    WPARAM(win.hwnd.0 as usize),
                    LPARAM((app_cmd << 16) as isize),
                );
                ok = true;
            }
        }
        if should_uninit {
            RoUninitialize();
        }
    }
    ok
}

fn now_filetime_100ns() -> i64 {
    unsafe {
        let ft: FILETIME = GetSystemTimeAsFileTime();
        ((ft.dwHighDateTime as i64) << 32) | (ft.dwLowDateTime as u32 as i64)
    }
}

struct DesktopMusicWindow {
    hwnd: HWND,
    pid: u32,
    provider: MusicProvider,
    title: String,
    artist: String,
}

fn process_exe_name_lower(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = vec![0u16; MAX_PATH as usize * 2];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .is_ok();
        let _ = CloseHandle(handle);
        if !ok || len == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        std::path::Path::new(&full)
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.to_ascii_lowercase())
    }
}

fn find_desktop_music_window(preferred: Option<MusicProvider>) -> Option<DesktopMusicWindow> {
    struct Ctx {
        found: Vec<DesktopMusicWindow>,
    }
    let mut ctx = Ctx { found: Vec::new() };

    unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let ctx = &mut *(lparam.0 as *mut Ctx);
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        let Some(exe) = process_exe_name_lower(pid) else {
            return BOOL(1);
        };
        let provider = if exe == "cloudmusic.exe" {
            MusicProvider::NetEase
        } else if exe == "qqmusic.exe" {
            MusicProvider::QQMusic
        } else {
            return BOOL(1);
        };

        let mut cls_buf = [0u16; 64];
        let cls_len = GetClassNameW(hwnd, &mut cls_buf) as usize;
        let cls = String::from_utf16_lossy(&cls_buf[..cls_len]);
        let valid_cls = match provider {
            MusicProvider::NetEase => cls == "OrpheusBrowserHost" || cls == "icon",
            MusicProvider::QQMusic => cls == "TXGuiFoundation" || cls.contains("QQMusic"),
        };
        if !valid_cls {
            return BOOL(1);
        }

        let mut t_buf = [0u16; 256];
        let t_len = GetWindowTextW(hwnd, &mut t_buf) as usize;
        if t_len == 0 {
            return BOOL(1);
        }
        let raw_title = String::from_utf16_lossy(&t_buf[..t_len]);
        if let Some((title, artist)) = parse_music_window_title(&raw_title) {
            let is_primary = cls == "OrpheusBrowserHost" || cls == "TXGuiFoundation";
            if let Some(existing) = ctx.found.iter_mut().find(|w| w.provider == provider) {
                if is_primary {
                    existing.hwnd = hwnd;
                    existing.pid = pid;
                    existing.title = title;
                    existing.artist = artist;
                }
            } else {
                ctx.found.push(DesktopMusicWindow {
                    hwnd,
                    pid,
                    provider,
                    title,
                    artist,
                });
            }
        }
        BOOL(1)
    }

    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(&mut ctx as *mut Ctx as isize));
    }

    if ctx.found.is_empty() {
        return None;
    }
    if ctx.found.len() == 1 {
        return ctx.found.into_iter().next();
    }
    if is_provider_audio_active(MusicProvider::NetEase) {
        if let Some(pos) = ctx.found.iter().position(|w| w.provider == MusicProvider::NetEase) {
            return Some(ctx.found.remove(pos));
        }
    }
    if is_provider_audio_active(MusicProvider::QQMusic) {
        if let Some(pos) = ctx.found.iter().position(|w| w.provider == MusicProvider::QQMusic) {
            return Some(ctx.found.remove(pos));
        }
    }
    if let Some(pref) = preferred {
        if let Some(pos) = ctx.found.iter().position(|w| w.provider == pref) {
            return Some(ctx.found.remove(pos));
        }
    }
    ctx.found.into_iter().next()
}

fn is_provider_audio_active(provider: MusicProvider) -> bool {
    let want_exe = match provider {
        MusicProvider::NetEase => "cloudmusic.exe",
        MusicProvider::QQMusic => "qqmusic.exe",
    };
    unsafe {
        let Ok(enumerator): windows::core::Result<IMMDeviceEnumerator> =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)
        else {
            return false;
        };
        let Ok(device) = enumerator.GetDefaultAudioEndpoint(eRender, eConsole) else {
            return false;
        };
        let Ok(mgr): windows::core::Result<IAudioSessionManager2> =
            device.Activate(CLSCTX_ALL, None)
        else {
            return false;
        };
        let Ok(list) = mgr.GetSessionEnumerator() else {
            return false;
        };
        let count = list.GetCount().unwrap_or(0);
        for i in 0..count {
            let Ok(ctrl) = list.GetSession(i) else {
                continue;
            };
            if ctrl.GetState().ok() != Some(AudioSessionStateActive) {
                continue;
            }
            let Ok(ctrl2) = ctrl.cast::<IAudioSessionControl2>() else {
                continue;
            };
            let pid = ctrl2.GetProcessId().unwrap_or(0);
            if process_exe_name_lower(pid).as_deref() != Some(want_exe) {
                continue;
            }
            if let Ok(meter) = ctrl.cast::<IAudioMeterInformation>() {
                if let Ok(peak) = meter.GetPeakValue() {
                    if peak > 0.0004 {
                        return true;
                    }
                }
            }
        }
        false
    }
}

pub fn query_media_sync(prev: &MediaSnapshot, notify_hwnd: HWND) -> MediaSnapshot {
    let mut snap = MediaSnapshot::default();
    let mut authoritative_pos: Option<f64> = None;

    unsafe {
        let ro = RoInitialize(RO_INIT_MULTITHREADED);
        let should_uninit = ro.is_ok();

        // 1. Primary source: Whitelisted Windows 11 SMTC (STRICTLY NetEase Cloud Music & QQ Music!)
        if let Ok(op) = GlobalSystemMediaTransportControlsSessionManager::RequestAsync() {
            if let Ok(mgr) = op.get() {
                if let Some((sess, provider)) = pick_whitelisted_smtc_session(&mgr) {
                    let playback = sess.GetPlaybackInfo().ok();
                    let status = playback
                        .as_ref()
                        .and_then(|p| p.PlaybackStatus().ok());
                    let is_playing = status
                        == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing);
                    let is_paused = status
                        == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused);

                    if is_playing || is_paused {
                        if let Ok(props_op) = sess.TryGetMediaPropertiesAsync() {
                            if let Ok(props) = props_op.get() {
                                let title = props
                                    .Title()
                                    .map(|s| s.to_string())
                                    .unwrap_or_default()
                                    .trim()
                                    .to_string();
                                let artist = props
                                    .Artist()
                                    .map(|s| s.to_string())
                                    .unwrap_or_default()
                                    .trim()
                                    .to_string();
                                let album = props
                                    .AlbumTitle()
                                    .map(|s| s.to_string())
                                    .unwrap_or_default()
                                    .trim()
                                    .to_string();

                                if !title.is_empty() {
                                    snap.active = true;
                                    snap.playing = is_playing;
                                    snap.provider = Some(provider);
                                    snap.title = title;
                                    snap.artist = artist;
                                    snap.album = album;
                                    snap.source_app = provider.display_name().to_string();

                                    if let Some(ctrls) =
                                        playback.as_ref().and_then(|p| p.Controls().ok())
                                    {
                                        snap.can_play_pause = ctrls
                                            .IsPlayPauseToggleEnabled()
                                            .unwrap_or(true)
                                            || ctrls.IsPauseEnabled().unwrap_or(false)
                                            || ctrls.IsPlayEnabled().unwrap_or(false);
                                        snap.can_next = ctrls.IsNextEnabled().unwrap_or(true);
                                        snap.can_prev = ctrls.IsPreviousEnabled().unwrap_or(true);
                                    } else {
                                        snap.can_play_pause = true;
                                        snap.can_next = true;
                                        snap.can_prev = true;
                                    }

                                    if let Ok(tl) = sess.GetTimelineProperties() {
                                        let end_s = tl
                                            .EndTime()
                                            .map(|d| (d.Duration as f64 / 10_000_000.0).max(0.0))
                                            .unwrap_or(0.0);
                                        let raw_pos = tl
                                            .Position()
                                            .map(|d| (d.Duration as f64 / 10_000_000.0).max(0.0))
                                            .unwrap_or(0.0);
                                        let last_upd_ut = tl
                                            .LastUpdatedTime()
                                            .ok()
                                            .map(|dt| dt.UniversalTime)
                                            .unwrap_or(0);
                                        snap.duration_secs = end_s;
                                        if end_s > 1.0 && (raw_pos > 0.0 || last_upd_ut > 0) {
                                            let elapsed = if is_playing && last_upd_ut > 0 {
                                                let diff = now_filetime_100ns() - last_upd_ut;
                                                (diff as f64 / 10_000_000.0).clamp(0.0, end_s)
                                            } else {
                                                0.0
                                            };
                                            authoritative_pos =
                                                Some((raw_pos + elapsed).clamp(0.0, end_s));
                                        }
                                    }

                                    let track_key =
                                        format!("{}|{}|{}", snap.title, snap.artist, snap.album);
                                    let same_track = track_key_cache()
                                        .lock()
                                        .map(|k| *k == track_key)
                                        .unwrap_or(false);
                                    if same_track && prev.thumbnail.is_some() {
                                        snap.thumbnail = prev.thumbnail.clone();
                                        snap.thumb_version = prev.thumb_version;
                                    } else {
                                        if let Ok(mut k) = track_key_cache().lock() {
                                            *k = track_key;
                                        }
                                        if let Ok(thumb_ref) = props.Thumbnail() {
                                            if let Some(px) = decode_winrt_thumbnail(&thumb_ref) {
                                                snap.thumbnail = Some(px);
                                                snap.thumb_version = THUMB_VERSION_SEQ
                                                    .fetch_add(1, Ordering::Relaxed);
                                            }
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }

        // 2. Desktop window lookup (used BOTH as fallback when SMTC is off AND to obtain live
        //    `cloudmusic.exe` PID for millisecond-exact `cloudmusic.elog` timeline & seek sync!)
        let desktop_win = find_desktop_music_window(snap.provider.or(prev.provider));
        if !snap.active {
            if let Some(ref win) = desktop_win {
                let audio_now = is_provider_audio_active(win.provider);
                let now = Instant::now();
                let is_playing = if let Ok(mut clk) = playback_clock().lock() {
                    if audio_now {
                        clk.last_audio_at = Some(now);
                        true
                    } else {
                        clk.last_audio_at
                            .map(|t| t.elapsed().as_secs_f64() < 2.5)
                            .unwrap_or(false)
                    }
                } else {
                    audio_now
                };

                snap.active = true;
                snap.playing = is_playing;
                snap.provider = Some(win.provider);
                snap.player_pid = win.pid;
                snap.title = win.title.clone();
                snap.artist = win.artist.clone();
                snap.source_app = win.provider.display_name().to_string();
                snap.can_play_pause = true;
                snap.can_next = true;
                snap.can_prev = true;
            }
        } else if snap.provider == Some(MusicProvider::NetEase) {
            if let Some(ref win) = desktop_win {
                if win.provider == MusicProvider::NetEase {
                    snap.player_pid = win.pid;
                }
            }
        }

        // 3. Authoritative NetEase Cloud Music 3.x `cloudmusic.elog` millisecond timeline & songId!
        //    Solves both missing SMTC timeline AND progress-bar seeking / buffering stalls / mid-song startup!
        if snap.active && snap.provider == Some(MusicProvider::NetEase) && snap.player_pid != 0 {
            if let Ok(mut elog) = netease_elog().lock() {
                let _ = elog.poll(snap.player_pid);
                if elog.has_events {
                    snap.song_id = elog.song_id;
                    if elog.duration_secs > 1.0 {
                        snap.duration_secs = elog.duration_secs;
                    }
                    snap.playing = elog.playing;
                    authoritative_pos = Some(elog.current_pos_secs());
                }
            }
        }

        if should_uninit {
            RoUninitialize();
        }
    }

    // 4. Synchronize playback timeline clock & fetch/resolve real-time LRC lyrics!
    if snap.active {
        if let Some(provider) = snap.provider {
            let parsed = lyrics::get_or_fetch_lyrics_async(
                provider,
                snap.song_id,
                &snap.title,
                &snap.artist,
                notify_hwnd,
            );
            if snap.duration_secs <= 1.0 {
                if let Some(d) = parsed.as_ref().and_then(|p| p.duration_secs) {
                    snap.duration_secs = d;
                }
            }
            let key = lyrics::make_lyric_cache_key(provider, snap.song_id, &snap.title, &snap.artist);
            let live_pos = playback_clock()
                .lock()
                .map(|mut clk| {
                    clk.sync_track(&key, snap.playing, authoritative_pos, snap.duration_secs)
                })
                .unwrap_or(0.0);
            snap.position_secs = live_pos;
            if let Some(ref pl) = parsed {
                if let Some(line) = lyrics::lookup_lyric_line(&pl.lines, live_pos) {
                    snap.current_lyric = line;
                }
            }
        }
    } else if let Ok(mut clk) = playback_clock().lock() {
        clk.clear();
    }

    snap
}

fn decode_winrt_thumbnail(
    thumb_ref: &windows::Storage::Streams::IRandomAccessStreamReference,
) -> Option<IconPixels> {
    let stream = thumb_ref.OpenReadAsync().ok()?.get().ok()?;
    let size = stream.Size().ok()?;
    if size == 0 || size > 4 * 1024 * 1024 {
        return None;
    }
    let reader = DataReader::CreateDataReader(&stream).ok()?;
    let loaded = reader.LoadAsync(size as u32).ok()?.get().ok()?;
    if loaded == 0 {
        return None;
    }
    let mut bytes = vec![0u8; loaded as usize];
    reader.ReadBytes(&mut bytes).ok()?;
    decode_image_bytes_to_pbgra(&bytes, 96)
}

fn decode_image_bytes_to_pbgra(bytes: &[u8], target_size: u32) -> Option<IconPixels> {
    unsafe {
        let factory: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).ok()?;
        let wic_stream = factory.CreateStream().ok()?;
        wic_stream.InitializeFromMemory(bytes).ok()?;
        let decoder = factory
            .CreateDecoderFromStream(&wic_stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .ok()?;
        let frame = decoder.GetFrame(0).ok()?;
        let mut src_w = 0u32;
        let mut src_h = 0u32;
        frame.GetSize(&mut src_w, &mut src_h).ok()?;
        if src_w == 0 || src_h == 0 || src_w > 8192 || src_h > 8192 {
            return None;
        }

        let scaler = factory.CreateBitmapScaler().ok()?;
        scaler
            .Initialize(
                &frame,
                target_size,
                target_size,
                WICBitmapInterpolationModeHighQualityCubic,
            )
            .ok()?;

        let converter = factory.CreateFormatConverter().ok()?;
        converter
            .Initialize(
                &scaler,
                &GUID_WICPixelFormat32bppPBGRA,
                WICBitmapDitherTypeNone,
                None,
                0.0,
                WICBitmapPaletteTypeCustom,
            )
            .ok()?;

        let stride = target_size * 4;
        let mut bgra = vec![0u8; (stride * target_size) as usize];
        converter
            .CopyPixels(std::ptr::null(), stride, &mut bgra)
            .ok()?;

        Some(IconPixels {
            width: target_size,
            height: target_size,
            bgra,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_only_netease_and_qqmusic_and_parses_window_titles() {
        assert_eq!(classify_music_provider("cloudmusic.exe"), Some(MusicProvider::NetEase));
        assert_eq!(classify_music_provider("NetEase.CloudMusic"), Some(MusicProvider::NetEase));
        assert_eq!(classify_music_provider("QQMusic.exe"), Some(MusicProvider::QQMusic));

        assert_eq!(classify_music_provider("Chrome"), None);
        assert_eq!(classify_music_provider("msedge.exe"), None);
        assert_eq!(classify_music_provider("firefox.exe"), None);
        assert_eq!(classify_music_provider("douyin.exe"), None);
        assert_eq!(classify_music_provider("bilibili.exe"), None);
        assert_eq!(classify_music_provider("PotPlayerMini64.exe"), None);

        assert_eq!(
            parse_music_window_title("松花 - 浮萍草/东北宣传队"),
            Some(("松花".to_string(), "浮萍草/东北宣传队".to_string()))
        );
        assert_eq!(
            parse_music_window_title("晴天 - 周杰伦 - QQ音乐"),
            Some(("晴天".to_string(), "周杰伦".to_string()))
        );
        assert_eq!(parse_music_window_title("网易云音乐"), None);
        assert_eq!(parse_music_window_title("QQ音乐"), None);
    }

    #[test]
    fn replays_netease_elog_seeks_and_pause_resume_with_millisecond_accuracy() {
        let mut tr = NeteaseElogTracker::default();
        // Old PID lines must be ignored cleanly
        tr.feed_line(
            r#"[14092:28076:1226/010210:61049625:INFO:app.cpp(1231)] [2026-12-26 01:02:10] 【playing】,"native播放资源load完成，开始播放",{"songId":"999999"}"#,
            Some(22028),
        );
        assert!(!tr.has_events);

        // Live PID 22028: restore at 43s paused -> load (with duration) -> seek 32.86s -> buffer stall -> play -> pause -> resume -> end
        tr.feed_line(
            r#"[22028:11872:1226/130451:15841421:INFO:app.cpp(1231)] [2026-12-26 13:04:51] 【playing】,"appRestore，播放信息恢复",{"id":"3409686959","current":43,"pause":true}"#,
            Some(22028),
        );
        assert_eq!(tr.song_id, Some(3409686959));
        assert!(!tr.playing);
        assert!((tr.pos_at(15841.421) - 43.0).abs() < 0.01);

        tr.feed_line(
            r#"[22028:11872:1226/130452:15842609:INFO:app.cpp(1231)] [2026-12-26 13:04:52] 【playing】,"native播放资源load完成，开始播放",{"songId":"3409686959","songDuration":"212210"}"#,
            Some(22028),
        );
        assert!((tr.duration_secs - 212.21).abs() < 0.01);
        assert!(!tr.playing);

        tr.feed_line(
            r#"[22028:11872:1226/132028:16777671:INFO:app.cpp(1231)] [2026-12-26 13:20:28] 【playing】,"native播放state",1,"3409686959_BPOWSG""#,
            Some(22028),
        );
        tr.feed_line(
            r#"[22028:11872:1226/132028:16777671:INFO:app.cpp(1231)] [2026-12-26 13:20:28] 【playing】,"setPlayingPosition",32.86"#,
            Some(22028),
        );
        // Simulate a 2.000s network buffer stall that must NOT advance the lyric clock!
        tr.feed_line(
            r#"[22028:11872:1226/132030:16779671:INFO:app.cpp(1231)] [2026-12-26 13:20:30] 【playing】,"PlayerBuffering","3409686959_BPOWSG",1"#,
            Some(22028),
        );
        tr.feed_line(
            r#"[22028:11872:1226/132032:16781671:INFO:app.cpp(1231)] [2026-12-26 13:20:32] 【playing】,"PlayerBufferingEnd","3409686959_BPOWSG",0"#,
            Some(22028),
        );
        tr.feed_line(
            r#"[22028:11872:1226/132041:16790828:INFO:app.cpp(1231)] [2026-12-26 13:20:41] 【playing】,"native播放state",2,"3409686959_BPOWSG""#,
            Some(22028),
        );
        // 32.86 + 2.000 (before buffer) + 0.0 (during 2s stall) + (16790.828 - 16781.671) = 44.017s
        assert!(!tr.playing);
        assert!((tr.pos_at(16800.0) - 44.017).abs() < 0.02);

        tr.feed_line(
            r#"[22028:11872:1226/132045:16795437:INFO:app.cpp(1231)] [2026-12-26 13:20:45] 【playing】,"native播放state",1,"3409686959_BPOWSG""#,
            Some(22028),
        );
        tr.feed_line(
            r#"[22028:11872:1226/132056:16806515:INFO:app.cpp(1231)] [2026-12-26 13:20:56] 【playing】,"3409686959_BPOWSGnative播放结束---",{"reason":"end","code":0}"#,
            Some(22028),
        );
        // 44.017 + (16806.515 - 16795.437) = 55.095s and stopped cleanly at end!
        assert!(!tr.playing);
        assert!((tr.pos_at(17000.0) - 55.095).abs() < 0.02);
    }

    #[test]
    fn queries_smtc_media_session_gracefully() {
        let snap = query_media_sync(&MediaSnapshot::default(), HWND::default());
        println!(
            "Music probe (NetEase/QQ + elog): active={} playing={} app='{}' song_id={:?} title='{}' artist='{}' pos={:.2}s lyric='{}'",
            snap.active, snap.playing, snap.source_app, snap.song_id, snap.title, snap.artist, snap.position_secs, snap.current_lyric
        );
        assert!(
            !snap.active || snap.provider.is_some(),
            "Active media must strictly come from NetEase or QQ Music!"
        );
    }
}
