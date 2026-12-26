use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus,
};
use windows::Storage::Streams::DataReader;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICImagingFactory,
    WICBitmapDitherTypeNone, WICBitmapInterpolationModeHighQualityCubic,
    WICBitmapPaletteTypeCustom, WICDecodeMetadataCacheOnDemand,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_APP};

use crate::icon_loader::IconPixels;

/// Posted to `dock_hwnd` whenever SMTC media session state changes.
pub const WM_MEDIA_UPDATED: u32 = WM_APP + 46;

#[derive(Debug, Clone, Default)]
pub struct MediaSnapshot {
    pub active: bool,
    pub playing: bool,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub source_app: String,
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

static SNAPSHOT_CACHE: OnceLock<Mutex<MediaSnapshot>> = OnceLock::new();
static REFRESH_IN_FLIGHT: AtomicBool = AtomicBool::new(false);
static THUMB_VERSION_SEQ: AtomicU64 = AtomicU64::new(1);
static LAST_TRACK_KEY: OnceLock<Mutex<String>> = OnceLock::new();

fn cache() -> &'static Mutex<MediaSnapshot> {
    SNAPSHOT_CACHE.get_or_init(|| Mutex::new(MediaSnapshot::default()))
}

fn track_key_cache() -> &'static Mutex<String> {
    LAST_TRACK_KEY.get_or_init(|| Mutex::new(String::new()))
}

pub fn get_cached_snapshot() -> MediaSnapshot {
    cache().lock().map(|g| g.clone()).unwrap_or_default()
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
        let next = query_media_sync(&prev);
        let changed = next.active != prev.active
            || next.playing != prev.playing
            || next.title != prev.title
            || next.artist != prev.artist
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
        std::thread::sleep(std::time::Duration::from_millis(160));
        let prev = get_cached_snapshot();
        let next = query_media_sync(&prev);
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

fn pick_best_session(
    mgr: &GlobalSystemMediaTransportControlsSessionManager,
) -> Option<GlobalSystemMediaTransportControlsSession> {
    if let Ok(cur) = mgr.GetCurrentSession() {
        if let Ok(info) = cur.GetPlaybackInfo() {
            if info.PlaybackStatus().ok()
                == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing)
            {
                return Some(cur);
            }
        }
    }
    if let Ok(list) = mgr.GetSessions() {
        let len = list.Size().unwrap_or(0);
        for i in 0..len {
            if let Ok(sess) = list.GetAt(i) {
                if let Ok(info) = sess.GetPlaybackInfo() {
                    if info.PlaybackStatus().ok()
                        == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing)
                    {
                        return Some(sess);
                    }
                }
            }
        }
    }
    mgr.GetCurrentSession().ok()
}

fn execute_command_mta(cmd: MediaCommand) -> bool {
    let mut ok = false;
    unsafe {
        let ro = RoInitialize(RO_INIT_MULTITHREADED);
        let should_uninit = ro.is_ok();
        if let Ok(op) = GlobalSystemMediaTransportControlsSessionManager::RequestAsync() {
            if let Ok(mgr) = op.get() {
                if let Some(sess) = pick_best_session(&mgr) {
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
        if should_uninit {
            RoUninitialize();
        }
    }
    ok
}

pub fn query_media_sync(prev: &MediaSnapshot) -> MediaSnapshot {
    let mut snap = MediaSnapshot::default();
    unsafe {
        let ro = RoInitialize(RO_INIT_MULTITHREADED);
        let should_uninit = ro.is_ok();

        if let Ok(op) = GlobalSystemMediaTransportControlsSessionManager::RequestAsync() {
            if let Ok(mgr) = op.get() {
                if let Some(sess) = pick_best_session(&mgr) {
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
                                    snap.title = title;
                                    snap.artist = artist;
                                    snap.album = album;
                                    snap.source_app = sess
                                        .SourceAppUserModelId()
                                        .map(|s| clean_source_app_label(&s.to_string()))
                                        .unwrap_or_default();

                                    if let Some(ctrls) =
                                        playback.as_ref().and_then(|p| p.Controls().ok())
                                    {
                                        snap.can_play_pause = ctrls
                                            .IsPlayPauseToggleEnabled()
                                            .unwrap_or(true)
                                            || ctrls.IsPauseEnabled().unwrap_or(false)
                                            || ctrls.IsPlayEnabled().unwrap_or(false);
                                        snap.can_next = ctrls.IsNextEnabled().unwrap_or(false);
                                        snap.can_prev = ctrls.IsPreviousEnabled().unwrap_or(false);
                                    } else {
                                        snap.can_play_pause = true;
                                    }

                                    if let Ok(tl) = sess.GetTimelineProperties() {
                                        if let Ok(pos) = tl.Position() {
                                            snap.position_secs =
                                                (pos.Duration as f64 / 10_000_000.0).max(0.0);
                                        }
                                        if let Ok(end) = tl.EndTime() {
                                            snap.duration_secs =
                                                (end.Duration as f64 / 10_000_000.0).max(0.0);
                                        }
                                    }

                                    // Reuse cached thumbnail unless the track changed!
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

        if should_uninit {
            RoUninitialize();
        }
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

fn clean_source_app_label(raw: &str) -> String {
    let lower = raw.to_lowercase();
    if lower.contains("chrome") {
        "Chrome".into()
    } else if lower.contains("msedge") || lower.contains("edge") {
        "Edge".into()
    } else if lower.contains("firefox") {
        "Firefox".into()
    } else if lower.contains("cloudmusic") || lower.contains("netease") {
        "网易云音乐".into()
    } else if lower.contains("qqmusic") {
        "QQ 音乐".into()
    } else if lower.contains("spotify") {
        "Spotify".into()
    } else if lower.contains("potplayer") {
        "PotPlayer".into()
    } else if lower.contains("vlc") {
        "VLC".into()
    } else if lower.contains("bilibili") {
        "哔哩哔哩".into()
    } else if lower.contains("applemusic") || lower.contains("itunes") {
        "Apple Music".into()
    } else {
        let tail = raw.rsplit(['\\', '/', '!']).next().unwrap_or(raw);
        let stem = tail.trim_end_matches(".exe").trim_end_matches(".EXE");
        if stem.len() > 18 {
            stem.chars().take(18).collect()
        } else {
            stem.to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queries_smtc_media_session_gracefully() {
        let snap = query_media_sync(&MediaSnapshot::default());
        println!(
            "SMTC probe: active={} playing={} title='{}' artist='{}' app='{}'",
            snap.active, snap.playing, snap.title, snap.artist, snap.source_app
        );
        assert_eq!(clean_source_app_label("chrome.exe"), "Chrome");
        assert_eq!(clean_source_app_label("cloudmusic.exe"), "网易云音乐");
    }
}
