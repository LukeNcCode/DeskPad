use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::Value;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
    WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetTimeouts,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::platform::media_control::WM_MEDIA_UPDATED;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MusicProvider {
    NetEase,
    QQMusic,
}

impl MusicProvider {
    pub fn display_name(self) -> &'static str {
        match self {
            MusicProvider::NetEase => "网易云音乐",
            MusicProvider::QQMusic => "QQ 音乐",
        }
    }

    pub fn cache_tag(self) -> &'static str {
        match self {
            MusicProvider::NetEase => "163",
            MusicProvider::QQMusic => "qq",
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct LyricLine {
    pub time_secs: f64,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct ParsedLyrics {
    pub lines: Vec<LyricLine>,
    pub duration_secs: Option<f64>,
}

struct LyricCacheEntry {
    lyrics: Option<ParsedLyrics>,
    stored_at: Instant,
    last_used: Instant,
}

struct LyricFetchJob {
    key: String,
    provider: MusicProvider,
    song_id: Option<u64>,
    title: String,
    artist: String,
    raw_hwnd: isize,
}

const NEGATIVE_CACHE_TTL: Duration = Duration::from_secs(60);
const MIN_CANDIDATE_SCORE: i32 = 50;

static LYRIC_CACHE: OnceLock<Mutex<HashMap<String, LyricCacheEntry>>> = OnceLock::new();
static LYRIC_IN_FLIGHT: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static LYRIC_WORKER: OnceLock<Arc<(Mutex<Option<LyricFetchJob>>, Condvar)>> = OnceLock::new();

fn cache_map() -> &'static Mutex<HashMap<String, LyricCacheEntry>> {
    LYRIC_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn in_flight_set() -> &'static Mutex<HashSet<String>> {
    LYRIC_IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()))
}

fn ensure_lyric_worker() -> &'static (Mutex<Option<LyricFetchJob>>, Condvar) {
    LYRIC_WORKER
        .get_or_init(|| {
            let worker_state = Arc::new((Mutex::new(None::<LyricFetchJob>), Condvar::new()));
            let thread_state = Arc::clone(&worker_state);
            let _ = std::thread::Builder::new()
                .name("deskpad-lyrics-worker".to_string())
                .spawn(move || {
                    let (ref lock, ref cv) = *thread_state;
                    loop {
                        let job = {
                            let Ok(mut slot) = lock.lock() else {
                                return;
                            };
                            while slot.is_none() {
                                match cv.wait(slot) {
                                    Ok(next) => slot = next,
                                    Err(_) => return,
                                }
                            }
                            slot.take()
                        };
                        let Some(job) = job else {
                            continue;
                        };

                        struct InFlightGuard(String);
                        impl Drop for InFlightGuard {
                            fn drop(&mut self) {
                                if let Ok(mut s) = in_flight_set().lock() {
                                    s.remove(&self.0);
                                }
                            }
                        }
                        let _guard = InFlightGuard(job.key.clone());

                        let fetched = fetch_lyrics_sync(
                            job.provider,
                            job.song_id,
                            &job.title,
                            &job.artist,
                        );
                        let now = Instant::now();
                        if let Ok(mut g) = cache_map().lock() {
                            if g.len() >= 120 {
                                let mut by_age: Vec<(String, Instant)> = g
                                    .iter()
                                    .map(|(k, v)| (k.clone(), v.last_used))
                                    .collect();
                                by_age.sort_by_key(|(_, ts)| *ts);
                                let remove_n = by_age.len().saturating_sub(96);
                                for (old_k, _) in by_age.into_iter().take(remove_n) {
                                    g.remove(&old_k);
                                }
                            }
                            g.insert(
                                job.key.clone(),
                                LyricCacheEntry {
                                    lyrics: fetched,
                                    stored_at: now,
                                    last_used: now,
                                },
                            );
                        }
                        drop(_guard);
                        if job.raw_hwnd != 0 {
                            unsafe {
                                let _ = PostMessageW(
                                    HWND(job.raw_hwnd as *mut _),
                                    WM_MEDIA_UPDATED,
                                    WPARAM(0),
                                    LPARAM(0),
                                );
                            }
                        }
                    }
                });
            worker_state
        })
        .as_ref()
}

pub fn make_lyric_cache_key(
    provider: MusicProvider,
    song_id: Option<u64>,
    title: &str,
    artist: &str,
) -> String {
    if provider == MusicProvider::NetEase {
        if let Some(id) = song_id {
            return format!("163:id:{}", id);
        }
    }
    format!(
        "{}|{}|{}",
        provider.cache_tag(),
        title.trim().to_lowercase(),
        artist.trim().to_lowercase()
    )
}

/// Returns cached lyrics immediately if already fetched, or spawns a single background WinHTTP
/// fetch (NetEase exact `song_id` / search + QQ Music cross-fallback) and posts `WM_MEDIA_UPDATED`.
pub fn get_or_fetch_lyrics_async(
    provider: MusicProvider,
    song_id: Option<u64>,
    title: &str,
    artist: &str,
    notify_hwnd: HWND,
) -> Option<ParsedLyrics> {
    let clean_title = title.trim();
    if clean_title.is_empty() && song_id.is_none() {
        return None;
    }
    let key = make_lyric_cache_key(provider, song_id, clean_title, artist);
    if let Ok(mut g) = cache_map().lock() {
        if let Some(entry) = g.get_mut(&key) {
            let expired_negative =
                entry.lyrics.is_none() && entry.stored_at.elapsed() >= NEGATIVE_CACHE_TTL;
            if !expired_negative {
                entry.last_used = Instant::now();
                return entry.lyrics.clone();
            }
        }
    }

    let should_enqueue = in_flight_set()
        .lock()
        .map(|mut s| s.insert(key.clone()))
        .unwrap_or(false);
    if !should_enqueue {
        return None;
    }

    let (lock, cv) = ensure_lyric_worker();
    if let Ok(mut slot) = lock.lock() {
        // If a previous queued (not yet started) job gets superseded by a track skip, release its in-flight key.
        if let Some(replaced) = slot.replace(LyricFetchJob {
            key: key.clone(),
            provider,
            song_id,
            title: clean_title.to_string(),
            artist: artist.trim().to_string(),
            raw_hwnd: notify_hwnd.0 as isize,
        }) {
            if let Ok(mut s) = in_flight_set().lock() {
                s.remove(&replaced.key);
            }
        }
        cv.notify_one();
    } else if let Ok(mut s) = in_flight_set().lock() {
        s.remove(&key);
    }
    None
}

/// Pure cache-only lookup (0ms, no network) used by the 300ms live lyric timer.
pub fn get_cached_lyrics(
    provider: MusicProvider,
    song_id: Option<u64>,
    title: &str,
    artist: &str,
) -> Option<ParsedLyrics> {
    let key = make_lyric_cache_key(provider, song_id, title, artist);
    cache_map()
        .lock()
        .ok()
        .and_then(|g| g.get(&key).and_then(|e| e.lyrics.clone()))
}

/// Returns the active lyric line at `pos_secs` (with 150ms human perception / render lookahead so
/// lyrics land crisply on the beat). Returns `None` before the first timestamped lyric line.
pub fn lookup_lyric_line(lines: &[LyricLine], pos_secs: f64) -> Option<String> {
    if lines.is_empty() || pos_secs < 0.0 {
        return None;
    }
    let target = pos_secs + 0.15;
    let idx = lines.partition_point(|l| l.time_secs <= target);
    if idx == 0 {
        return None;
    }
    let text = lines[idx - 1].text.trim();
    if text.is_empty() {
        None
    } else {
        Some(text.to_string())
    }
}

fn fetch_lyrics_sync(
    provider: MusicProvider,
    song_id: Option<u64>,
    title: &str,
    artist: &str,
) -> Option<ParsedLyrics> {
    match provider {
        MusicProvider::NetEase => {
            if let Some(id) = song_id {
                if let Some(exact) = fetch_netease_lyrics_by_id(id, None) {
                    return Some(exact);
                }
            }
            fetch_netease_lyrics(title, artist).or_else(|| fetch_qq_lyrics(title, artist))
        }
        MusicProvider::QQMusic => {
            fetch_qq_lyrics(title, artist).or_else(|| fetch_netease_lyrics(title, artist))
        }
    }
}

fn normalize_match_str(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '-' | '_' | '/' | '·' | '(' | ')' | '（' | '）'))
        .flat_map(|c| c.to_lowercase())
        .collect()
}

fn score_candidate(
    want_title: &str,
    want_artist: &str,
    cand_title: &str,
    cand_artists: &[String],
) -> i32 {
    let wt = normalize_match_str(want_title);
    let ct = normalize_match_str(cand_title);
    let mut score = 0;
    if !wt.is_empty() && !ct.is_empty() {
        if wt == ct {
            score += 100;
        } else if ct.contains(&wt) || wt.contains(&ct) {
            score += 50;
        }
    }
    if !want_artist.is_empty() {
        let wa = normalize_match_str(want_artist);
        let first_artist = want_artist
            .split(['/', '、', ',', '&'])
            .next()
            .map(normalize_match_str)
            .unwrap_or_default();
        for ca_raw in cand_artists {
            let ca = normalize_match_str(ca_raw);
            if ca.is_empty() {
                continue;
            }
            if wa == ca || (!first_artist.is_empty() && first_artist == ca) {
                score += 60;
                break;
            } else if wa.contains(&ca) || ca.contains(&wa) {
                score += 35;
                break;
            }
        }
    }
    score
}

fn build_search_query(title: &str, artist: &str) -> String {
    let primary_artist = artist
        .split(['/', '、', ','])
        .next()
        .map(str::trim)
        .unwrap_or("");
    if primary_artist.is_empty() {
        title.trim().to_string()
    } else {
        format!("{} {}", title.trim(), primary_artist)
    }
}

fn fetch_netease_lyrics(title: &str, artist: &str) -> Option<ParsedLyrics> {
    let query = url_encode(&build_search_query(title, artist));
    let search_path = format!(
        "/api/search/get/web?csrf_token=&s={}&type=1&offset=0&limit=5",
        query
    );
    let body = winhttp_get_text("music.163.com", &search_path, "https://music.163.com/")?;
    let json: Value = serde_json::from_str(&body).ok()?;
    let songs = json.get("result")?.get("songs")?.as_array()?;
    if songs.is_empty() {
        return None;
    }

    let mut best: Option<(i32, u64, Option<f64>)> = None;
    for song in songs {
        let Some(id) = song.get("id").and_then(|v| v.as_u64()) else {
            continue;
        };
        let cname = song.get("name").and_then(|v| v.as_str()).unwrap_or("");
        let cartists: Vec<String> = song
            .get("artists")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|a| a.get("name").and_then(|n| n.as_str()).map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let dur_secs = song
            .get("duration")
            .and_then(|v| v.as_f64())
            .filter(|&ms| ms > 1000.0)
            .map(|ms| ms / 1000.0);
        let sc = score_candidate(title, artist, cname, &cartists);
        if best.map(|(bs, _, _)| sc > bs).unwrap_or(true) {
            best = Some((sc, id, dur_secs));
        }
    }

    let (best_score, song_id, duration_secs) = best?;
    if best_score < MIN_CANDIDATE_SCORE {
        return None;
    }
    fetch_netease_lyrics_by_id(song_id, duration_secs)
}

fn fetch_netease_lyrics_by_id(song_id: u64, duration_secs: Option<f64>) -> Option<ParsedLyrics> {
    let lyric_path = format!("/api/song/lyric?id={}&lv=-1&kv=-1&tv=-1", song_id);
    let lbody = winhttp_get_text("music.163.com", &lyric_path, "https://music.163.com/")?;
    let ljson: Value = serde_json::from_str(&lbody).ok()?;
    let raw_lrc = ljson
        .get("lrc")
        .and_then(|v| v.get("lyric"))
        .and_then(|v| v.as_str())?;
    let lines = parse_lrc(raw_lrc);
    if lines.is_empty() {
        return None;
    }
    Some(ParsedLyrics {
        lines,
        duration_secs,
    })
}

fn fetch_qq_lyrics(title: &str, artist: &str) -> Option<ParsedLyrics> {
    let query = url_encode(&build_search_query(title, artist));
    let search_path = format!("/soso/fcgi-bin/client_search_cp?w={}&format=json&n=5", query);
    let body = winhttp_get_text("c.y.qq.com", &search_path, "https://y.qq.com/")?;
    let json: Value = serde_json::from_str(&body).ok()?;
    let songs = json.get("data")?.get("song")?.get("list")?.as_array()?;
    if songs.is_empty() {
        return None;
    }

    let mut best: Option<(i32, String, Option<f64>)> = None;
    for song in songs {
        let Some(mid) = song.get("songmid").and_then(|v| v.as_str()) else {
            continue;
        };
        if mid.is_empty() {
            continue;
        }
        let cname = song.get("songname").and_then(|v| v.as_str()).unwrap_or("");
        let cartists: Vec<String> = song
            .get("singer")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|a| a.get("name").and_then(|n| n.as_str()).map(String::from))
                    .collect()
            })
            .unwrap_or_default();
        let dur_secs = song
            .get("interval")
            .and_then(|v| v.as_f64())
            .filter(|&s| s > 1.0);
        let sc = score_candidate(title, artist, cname, &cartists);
        if best.as_ref().map(|(bs, _, _)| sc > *bs).unwrap_or(true) {
            best = Some((sc, mid.to_string(), dur_secs));
        }
    }

    let (best_score, songmid, duration_secs) = best?;
    if best_score < MIN_CANDIDATE_SCORE {
        return None;
    }
    let lyric_path = format!(
        "/lyric/fcgi-bin/fcg_query_lyric_new.fcg?songmid={}&format=json&nobase64=1",
        url_encode(&songmid)
    );
    let lbody = winhttp_get_text("c.y.qq.com", &lyric_path, "https://y.qq.com/")?;
    let ljson: Value = serde_json::from_str(&lbody).ok()?;
    let raw_lrc = ljson.get("lyric").and_then(|v| v.as_str())?;
    let lines = parse_lrc(raw_lrc);
    if lines.is_empty() {
        return None;
    }
    Some(ParsedLyrics {
        lines,
        duration_secs,
    })
}

fn decode_html_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    // Decode `&amp;` LAST so `&amp;lt;` becomes `&lt;` instead of double-decoding into `<`.
    s.replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
        .replace("&amp;", "&")
}

fn parse_ascii_u32(s: &str) -> Option<u32> {
    if s.is_empty() || s.len() > 6 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u32>().ok()
}

fn parse_lrc_timestamp(tag: &str) -> Option<f64> {
    // Supports `mm:ss.xx`, `mm:ss.xxx`, `mm:ss:xx`, `mm:ss` (strict ASCII digits, rejects NaN/inf/signs).
    let mut parts = tag.split(':');
    let mins = parse_ascii_u32(parts.next()?.trim())? as f64;
    let sec_part = parts.next()?.trim();
    let (secs, frac) = if let Some((s, f)) = sec_part.split_once('.') {
        if parts.next().is_some() {
            return None;
        }
        let s_val = parse_ascii_u32(s.trim())? as f64;
        let f_digits = f.trim();
        let f_val = if f_digits.is_empty() {
            0.0
        } else {
            let num = parse_ascii_u32(f_digits)? as f64;
            num / 10f64.powi(f_digits.len() as i32)
        };
        (s_val, f_val)
    } else if let Some(third) = parts.next() {
        if parts.next().is_some() {
            return None;
        }
        let s_val = parse_ascii_u32(sec_part)? as f64;
        let f_digits = third.trim();
        let f_val = if f_digits.is_empty() {
            0.0
        } else {
            let num = parse_ascii_u32(f_digits)? as f64;
            num / 10f64.powi(f_digits.len() as i32)
        };
        (s_val, f_val)
    } else {
        let s_val = parse_ascii_u32(sec_part)? as f64;
        (s_val, 0.0)
    };
    if secs >= 60.0 || mins > 9999.0 {
        return None;
    }
    let total = mins * 60.0 + secs + frac;
    total.is_finite().then_some(total)
}

/// Parses standard LRC lyric text (NetEase 163 / QQ Music) into sorted `(time_secs, text)` lines.
/// Supports multi-timestamp chorus lines (`[00:12.34][01:23.45]text`), `[offset:ms]`, and HTML entities.
pub fn parse_lrc(raw: &str) -> Vec<LyricLine> {
    let mut offset_secs = 0.0f64;
    let mut entries: Vec<LyricLine> = Vec::new();

    for raw_line in raw.lines() {
        let mut rest = raw_line.trim();
        if rest.is_empty() {
            continue;
        }
        let mut times = Vec::new();
        while let Some(after_open) = rest.strip_prefix('[') {
            let Some(close_idx) = after_open.find(']') else {
                break;
            };
            let tag = &after_open[..close_idx];
            rest = &after_open[close_idx + 1..];

            if let Some(off_str) = tag
                .strip_prefix("offset:")
                .or_else(|| tag.strip_prefix("OFFSET:"))
            {
                if let Ok(ms) = off_str.trim().parse::<f64>() {
                    if ms.is_finite() && ms.abs() <= 600_000.0 {
                        offset_secs = ms / 1000.0;
                    }
                }
            } else if let Some(t) = parse_lrc_timestamp(tag) {
                times.push(t);
            }
        }

        if times.is_empty() {
            continue;
        }
        let text = decode_html_entities(rest.trim());
        let cleaned = text.trim();
        if cleaned.is_empty() {
            continue;
        }
        for t in times {
            entries.push(LyricLine {
                time_secs: (t - offset_secs).max(0.0),
                text: cleaned.to_string(),
            });
        }
    }

    entries.sort_by(|a, b| {
        a.time_secs
            .partial_cmp(&b.time_secs)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    entries
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for &b in s.as_bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push_str("%20"),
            _ => {
                use std::fmt::Write;
                let _ = write!(&mut out, "%{:02X}", b);
            }
        }
    }
    out
}

fn to_wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

enum HttpFetchOutcome {
    Ok(String),
    HttpStatus,
    TransportError,
}

fn winhttp_get_text(host: &str, path: &str, referer: &str) -> Option<String> {
    // Strictly honor Windows system proxy policy (never silently bypass corporate/privacy proxies
    // with `WINHTTP_ACCESS_TYPE_NO_PROXY` when the proxy rejects or blocks a host).
    match winhttp_get_text_with_access(host, path, referer, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY) {
        HttpFetchOutcome::Ok(s) => Some(s),
        HttpFetchOutcome::HttpStatus | HttpFetchOutcome::TransportError => None,
    }
}

fn winhttp_get_text_with_access(
    host: &str,
    path: &str,
    referer: &str,
    access_type: WINHTTP_ACCESS_TYPE,
) -> HttpFetchOutcome {
    unsafe {
        let ua = to_wide("Mozilla/5.0 (Windows NT 10.0; Win64; x64) DeskPad/4.7");
        let h_session = WinHttpOpen(
            PCWSTR(ua.as_ptr()),
            access_type,
            PCWSTR::null(),
            PCWSTR::null(),
            0,
        );
        if h_session.is_null() {
            return HttpFetchOutcome::TransportError;
        }
        let _ = WinHttpSetTimeouts(h_session, 4000, 4000, 4000, 6000);

        let host_w = to_wide(host);
        let h_connect = WinHttpConnect(h_session, PCWSTR(host_w.as_ptr()), 443, 0);
        if h_connect.is_null() {
            let _ = WinHttpCloseHandle(h_session);
            return HttpFetchOutcome::TransportError;
        }

        let verb_w = to_wide("GET");
        let path_w = to_wide(path);
        let h_req = WinHttpOpenRequest(
            h_connect,
            PCWSTR(verb_w.as_ptr()),
            PCWSTR(path_w.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        );
        if h_req.is_null() {
            let _ = WinHttpCloseHandle(h_connect);
            let _ = WinHttpCloseHandle(h_session);
            return HttpFetchOutcome::TransportError;
        }

        // Disable cross-host HTTP redirects so `Referer` and requests never leave the target host.
        let no_redir: u32 = windows::Win32::Networking::WinHttp::WINHTTP_OPTION_REDIRECT_POLICY_NEVER;
        let _ = windows::Win32::Networking::WinHttp::WinHttpSetOption(
            Some(h_req),
            windows::Win32::Networking::WinHttp::WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&no_redir.to_ne_bytes()),
        );

        let headers = to_wide(&format!(
            "Referer: {}\r\nAccept: application/json, text/plain, */*\r\n",
            referer
        ));
        let _ = WinHttpAddRequestHeaders(h_req, &headers[..headers.len() - 1], 0x2000_0000);

        let mut outcome = HttpFetchOutcome::TransportError;
        if WinHttpSendRequest(h_req, None, None, 0, 0, 0).is_ok()
            && WinHttpReceiveResponse(h_req, std::ptr::null_mut()).is_ok()
        {
            let mut status: u32 = 0;
            let mut st_len = std::mem::size_of::<u32>() as u32;
            let st_ok = WinHttpQueryHeaders(
                h_req,
                WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
                PCWSTR::null(),
                Some(&mut status as *mut u32 as *mut c_void),
                &mut st_len,
                std::ptr::null_mut(),
            )
            .is_ok();

            if st_ok && (200..300).contains(&status) {
                let mut body = Vec::with_capacity(8192);
                let mut exceeded = false;
                loop {
                    let mut avail: u32 = 0;
                    if WinHttpQueryDataAvailable(h_req, &mut avail).is_err() || avail == 0 {
                        break;
                    }
                    if body.len().saturating_add(avail as usize) > 1024 * 1024 {
                        exceeded = true;
                        break;
                    }
                    let start = body.len();
                    body.resize(start + avail as usize, 0);
                    let mut read_n: u32 = 0;
                    if WinHttpReadData(
                        h_req,
                        body[start..].as_mut_ptr() as *mut c_void,
                        avail,
                        &mut read_n,
                    )
                    .is_err()
                    {
                        body.truncate(start);
                        exceeded = true;
                        break;
                    }
                    body.truncate(start + read_n as usize);
                    if read_n == 0 {
                        break;
                    }
                }
                if exceeded {
                    outcome = HttpFetchOutcome::HttpStatus;
                } else if let Ok(text) = String::from_utf8(body) {
                    outcome = HttpFetchOutcome::Ok(text);
                } else {
                    outcome = HttpFetchOutcome::HttpStatus;
                }
            } else if st_ok {
                outcome = HttpFetchOutcome::HttpStatus;
            }
        }

        let _ = WinHttpCloseHandle(h_req);
        let _ = WinHttpCloseHandle(h_connect);
        let _ = WinHttpCloseHandle(h_session);
        outcome
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lrc_timestamps_multi_tags_offset_and_html_entities() {
        let raw = "\
[ti:晴天]
[ar:周杰伦]
[offset:0]
[00:00.00]晴天 - 周杰伦
[00:12.50][01:02.25]故事的小黄花 &amp; 从出生那年就飘着
[00:18.125]It&apos;s a sunny day
[00:20.00]
";
        let lines = parse_lrc(raw);
        assert_eq!(lines.len(), 4);
        assert!((lines[0].time_secs - 0.0).abs() < 1e-6);
        assert!((lines[1].time_secs - 12.5).abs() < 1e-6);
        assert_eq!(lines[1].text, "故事的小黄花 & 从出生那年就飘着");
        assert!((lines[2].time_secs - 18.125).abs() < 1e-6);
        assert_eq!(lines[2].text, "It's a sunny day");
        assert!((lines[3].time_secs - 62.25).abs() < 1e-6);

        assert_eq!(lookup_lyric_line(&lines, 12.4).as_deref(), Some("故事的小黄花 & 从出生那年就飘着"));
        assert_eq!(lookup_lyric_line(&lines, 18.0).as_deref(), Some("It's a sunny day"));
        assert_eq!(lookup_lyric_line(&lines, 70.0).as_deref(), Some("故事的小黄花 & 从出生那年就飘着"));
    }

    #[test]
    fn rejects_non_finite_timestamps_low_scores_and_double_entity_decode() {
        // Non-finite, negative, signed, and scientific-notation timestamps must be ignored safely
        let malformed = "\
[offset:NaN]
[offset:inf]
[NaN:00.00]bad nan
[inf:01.00]bad inf
[-1:10.00]bad negative
[00:1e2]bad sci
[00:65.00]bad sec
[00:10.50]valid &amp;lt;tag&amp;gt;
";
        let lines = parse_lrc(malformed);
        assert_eq!(lines.len(), 1);
        assert!((lines[0].time_secs - 10.5).abs() < 1e-6);
        assert_eq!(lines[0].text, "valid &lt;tag&gt;");

        // Unrelated candidate must score below MIN_CANDIDATE_SCORE so cross-provider fallback works
        let unrelated = score_candidate("晴天", "周杰伦", "Never Gonna Give You Up", &["Rick Astley".into()]);
        assert!(unrelated < MIN_CANDIDATE_SCORE);
        let matched = score_candidate("晴天", "周杰伦", "晴天", &["周杰伦".into()]);
        assert!(matched >= MIN_CANDIDATE_SCORE);
    }
}
