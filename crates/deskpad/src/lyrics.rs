use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};

use serde_json::Value;
use windows::core::PCWSTR;
use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::Networking::WinHttp::{
    WINHTTP_ACCESS_TYPE, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, WINHTTP_ACCESS_TYPE_NO_PROXY,
    WINHTTP_FLAG_SECURE, WINHTTP_QUERY_FLAG_NUMBER, WINHTTP_QUERY_STATUS_CODE,
    WinHttpAddRequestHeaders, WinHttpCloseHandle, WinHttpConnect, WinHttpOpen, WinHttpOpenRequest,
    WinHttpQueryDataAvailable, WinHttpQueryHeaders, WinHttpReadData, WinHttpReceiveResponse,
    WinHttpSendRequest, WinHttpSetTimeouts,
};
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::media_control::WM_MEDIA_UPDATED;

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

static LYRIC_CACHE: OnceLock<Mutex<HashMap<String, Option<ParsedLyrics>>>> = OnceLock::new();
static LYRIC_IN_FLIGHT: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn cache_map() -> &'static Mutex<HashMap<String, Option<ParsedLyrics>>> {
    LYRIC_CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

fn in_flight_set() -> &'static Mutex<HashSet<String>> {
    LYRIC_IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()))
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
    if let Ok(g) = cache_map().lock() {
        if let Some(cached) = g.get(&key) {
            return cached.clone();
        }
    }

    let should_spawn = in_flight_set()
        .lock()
        .map(|mut s| s.insert(key.clone()))
        .unwrap_or(false);
    if !should_spawn {
        return None;
    }

    let t = clean_title.to_string();
    let a = artist.trim().to_string();
    let raw_hwnd = notify_hwnd.0 as isize;
    std::thread::spawn(move || {
        let fetched = fetch_lyrics_sync(provider, song_id, &t, &a);
        if let Ok(mut g) = cache_map().lock() {
            if g.len() > 120 {
                g.clear();
            }
            g.insert(key.clone(), fetched);
        }
        if let Ok(mut s) = in_flight_set().lock() {
            s.remove(&key);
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
        .and_then(|g| g.get(&key).cloned().flatten())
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

    let (_, song_id, duration_secs) = best?;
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

    let (_, songmid, duration_secs) = best?;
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
    s.replace("&apos;", "'")
        .replace("&#39;", "'")
        .replace("&#x27;", "'")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
}

fn parse_lrc_timestamp(tag: &str) -> Option<f64> {
    // Supports `mm:ss.xx`, `mm:ss.xxx`, `mm:ss:xx`, `mm:ss`
    let mut parts = tag.split(':');
    let mins: f64 = parts.next()?.trim().parse().ok()?;
    let sec_part = parts.next()?.trim();
    let (secs, frac) = if let Some((s, f)) = sec_part.split_once('.') {
        let s_val: f64 = s.parse().ok()?;
        let f_digits = f.trim();
        let f_val = if f_digits.is_empty() {
            0.0
        } else {
            let num: f64 = f_digits.parse().ok()?;
            num / 10f64.powi(f_digits.len() as i32)
        };
        (s_val, f_val)
    } else if let Some(third) = parts.next() {
        let s_val: f64 = sec_part.parse().ok()?;
        let f_digits = third.trim();
        let f_val = if f_digits.is_empty() {
            0.0
        } else {
            let num: f64 = f_digits.parse().ok()?;
            num / 10f64.powi(f_digits.len() as i32)
        };
        (s_val, f_val)
    } else {
        let s_val: f64 = sec_part.parse().ok()?;
        (s_val, 0.0)
    };
    if mins < 0.0 || secs < 0.0 || secs >= 60.0 {
        return None;
    }
    Some(mins * 60.0 + secs + frac)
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
                    offset_secs = ms / 1000.0;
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

fn winhttp_get_text(host: &str, path: &str, referer: &str) -> Option<String> {
    winhttp_get_text_with_access(host, path, referer, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY)
        .or_else(|| winhttp_get_text_with_access(host, path, referer, WINHTTP_ACCESS_TYPE_NO_PROXY))
}

fn winhttp_get_text_with_access(
    host: &str,
    path: &str,
    referer: &str,
    access_type: WINHTTP_ACCESS_TYPE,
) -> Option<String> {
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
            return None;
        }
        let _ = WinHttpSetTimeouts(h_session, 4000, 4000, 4000, 6000);

        let host_w = to_wide(host);
        let h_connect = WinHttpConnect(h_session, PCWSTR(host_w.as_ptr()), 443, 0);
        if h_connect.is_null() {
            let _ = WinHttpCloseHandle(h_session);
            return None;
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
            return None;
        }

        let headers = to_wide(&format!(
            "Referer: {}\r\nAccept: application/json, text/plain, */*\r\n",
            referer
        ));
        let _ = WinHttpAddRequestHeaders(h_req, &headers[..headers.len() - 1], 0x2000_0000);

        let mut result: Option<String> = None;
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
                loop {
                    let mut avail: u32 = 0;
                    if WinHttpQueryDataAvailable(h_req, &mut avail).is_err() || avail == 0 {
                        break;
                    }
                    if body.len() + avail as usize > 1024 * 1024 {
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
                        break;
                    }
                    body.truncate(start + read_n as usize);
                    if read_n == 0 {
                        break;
                    }
                }
                result = String::from_utf8(body).ok();
            }
        }

        let _ = WinHttpCloseHandle(h_req);
        let _ = WinHttpCloseHandle(h_connect);
        let _ = WinHttpCloseHandle(h_session);
        result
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
}
