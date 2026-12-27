use std::collections::HashSet;

use pinyin::ToPinyinMulti;

const MAX_PINYIN_VARIANTS: usize = 24;

#[derive(Debug, Clone)]
struct PinyinVariant {
    full: String,
    initials: String,
}

#[derive(Debug, Clone)]
pub struct SearchIndex {
    pub name_lower: String,
    pub name_compact: String,
    variants: Vec<PinyinVariant>,
    aliases_lower: Vec<String>,
    aliases_compact: Vec<String>,
}

impl SearchIndex {
    #[cfg(test)]
    pub fn build(name: &str) -> Self {
        Self::build_with_aliases(name, &[])
    }

    /// Builds a search index supporting:
    /// - Exact / prefix / substring / subsequence matching on display name
    /// - Polyphonic Chinese pinyin & initials (`乐` -> `le`/`yue`, `行` -> `xing`/`hang`, etc.)
    /// - IME composition separators (`'`, spaces, full-width ASCII, punctuation)
    /// - Shortcut filename / target executable aliases (e.g., searching `"wechat"` finds `"微信"`)
    pub fn build_with_aliases(name: &str, aliases: &[String]) -> Self {
        let name_lower = normalize_text(name);
        let name_compact = strip_separators(&name_lower);
        let variants = build_pinyin_variants(name);

        let mut aliases_lower = Vec::new();
        let mut aliases_compact = Vec::new();
        let mut seen = HashSet::new();
        seen.insert(name_compact.clone());

        for raw in aliases {
            let norm = normalize_text(raw);
            let comp = strip_separators(&norm);
            if !comp.is_empty() && seen.insert(comp.clone()) {
                aliases_lower.push(norm);
                aliases_compact.push(comp);
            }
        }

        Self {
            name_lower,
            name_compact,
            variants,
            aliases_lower,
            aliases_compact,
        }
    }

    /// Returns a higher score for better matches, or `None` if no match.
    pub fn match_score(&self, query_raw: &str) -> Option<i32> {
        let query = normalize_text(query_raw);
        let compact = strip_separators(&query);
        if query.is_empty() {
            return Some(0);
        }
        if compact.is_empty() {
            return if self.name_lower.contains(&query) {
                Some(800)
            } else {
                None
            };
        }

        // 1. Direct match on display name (raw or separator-normalized, char-based clamped penalties)
        if self.name_lower == query || self.name_compact == compact {
            return Some(1000);
        }
        if self.name_lower.starts_with(&query) {
            return Some(920 - self.name_lower.chars().count().min(40) as i32);
        }
        if self.name_compact.starts_with(&compact) {
            return Some(900 - self.name_compact.chars().count().min(40) as i32);
        }
        if let Some(pos) = self.name_lower.find(&query) {
            let char_pos = self.name_lower[..pos].chars().count().min(40) as i32;
            return Some(830 - char_pos);
        }
        if let Some(pos) = self.name_compact.find(&compact) {
            let char_pos = self.name_compact[..pos].chars().count().min(40) as i32;
            return Some(810 - char_pos);
        }

        // 2. Match against polyphonic pinyin initials & full pinyin (using compact query so IME `wei'xin` / `w'x` works!)
        let mut best: Option<i32> = None;
        for (vi, v) in self.variants.iter().enumerate() {
            let poly_penalty = if vi == 0 { 0 } else { 4 };
            let candidate = if v.initials.starts_with(&compact) {
                Some(760 - v.initials.chars().count().min(30) as i32 - poly_penalty)
            } else if let Some(pos) = v.initials.find(&compact) {
                let char_pos = v.initials[..pos].chars().count().min(30) as i32;
                Some(710 - char_pos - poly_penalty)
            } else if v.full.starts_with(&compact) {
                Some(660 - v.full.chars().count().min(30) as i32 - poly_penalty)
            } else if let Some(pos) = v.full.find(&compact) {
                let char_pos = v.full[..pos].chars().count().min(30) as i32;
                Some(610 - char_pos - poly_penalty)
            } else {
                None
            };
            if let Some(sc) = candidate {
                best = Some(best.map_or(sc, |b| b.max(sc)));
            }
        }

        // 3. Match against shortcut filename / target exe aliases (e.g. "wechat" -> "微信", "chrome" -> "谷歌浏览器")
        for (al, ac) in self.aliases_lower.iter().zip(self.aliases_compact.iter()) {
            let candidate = if al == &query || ac == &compact {
                Some(780)
            } else if ac.starts_with(&compact) {
                Some(680 - ac.chars().count().min(30) as i32)
            } else if let Some(pos) = ac.find(&compact) {
                let char_pos = ac[..pos].chars().count().min(30) as i32;
                Some(590 - char_pos)
            } else {
                None
            };
            if let Some(sc) = candidate {
                best = Some(best.map_or(sc, |b| b.max(sc)));
            }
        }
        if best.is_some() {
            return best;
        }

        // 4. Multi-token query matching (e.g. "chrome naichuan", "epic launcher")
        let tokens: Vec<String> = query
            .split_whitespace()
            .map(strip_separators)
            .filter(|t| !t.is_empty())
            .collect();
        if tokens.len() >= 2 && tokens.iter().all(|tok| self.matches_single_token(tok)) {
            return Some(540);
        }

        // 5. Ordered subsequence fuzzy match on display name, pinyin variants, or aliases
        if is_subsequence(&compact, &self.name_compact) {
            return Some(460);
        }
        for v in &self.variants {
            if is_subsequence(&compact, &v.initials) {
                return Some(410);
            }
        }
        for v in &self.variants {
            if is_subsequence(&compact, &v.full) {
                return Some(360);
            }
        }
        for ac in &self.aliases_compact {
            if is_subsequence(&compact, ac) {
                return Some(320);
            }
        }

        None
    }

    fn matches_single_token(&self, token: &str) -> bool {
        if self.name_compact.contains(token) {
            return true;
        }
        if self
            .variants
            .iter()
            .any(|v| v.initials.contains(token) || v.full.contains(token))
        {
            return true;
        }
        self.aliases_compact.iter().any(|ac| ac.contains(token))
    }
}

/// Strips NUL/control characters and converts full-width ASCII (`Ａ-Ｚ`, `ａ-ｚ`, `０-９`, `\u{3000}`)
/// into standard lowercase half-width text.
pub fn sanitize_input_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch == '\0' || ch == '\u{FEFF}' || ch.is_control() {
            continue;
        }
        out.push(ch);
    }
    out
}

fn normalize_text(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch == '\0' || ch == '\u{FEFF}' || ch.is_control() {
            continue;
        }
        let mapped = match ch {
            '\u{3000}' => ' ',
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(ch as u32 - 0xFEE0).unwrap_or(ch),
            _ => ch,
        };
        for lc in mapped.to_lowercase() {
            out.push(lc);
        }
    }
    out.trim().to_string()
}

/// Removes whitespace, IME composition apostrophes (`'`, `’`, `` ` ``), and punctuation separators
/// so `"wei'xin"`, `"vs code"`, and `"cs-2"` match cleanly.
fn strip_separators(s: &str) -> String {
    s.chars()
        .filter(|&ch| {
            !ch.is_whitespace()
                && !matches!(
                    ch,
                    '\'' | '’'
                        | '‘'
                        | '`'
                        | '-'
                        | '_'
                        | '.'
                        | ','
                        | '·'
                        | '/'
                        | '\\'
                        | '('
                        | ')'
                        | '（'
                        | '）'
                        | '['
                        | ']'
                        | '【'
                        | '】'
                        | ':'
                        | '：'
                )
        })
        .collect()
}

fn build_pinyin_variants(name: &str) -> Vec<PinyinVariant> {
    let mut variants = vec![PinyinVariant {
        full: String::with_capacity(name.len() * 2),
        initials: String::with_capacity(name.len()),
    }];

    let mut prev_sep = true;
    let mut prev_digit = false;
    for ch in name.chars() {
        if ch == '\0' || ch.is_control() {
            continue;
        }
        let mapped = match ch {
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(ch as u32 - 0xFEE0).unwrap_or(ch),
            _ => ch,
        };

        if let Some(multi) = mapped.to_pinyin_multi() {
            let mut readings: Vec<&'static str> = Vec::new();
            for py in multi {
                let p = py.plain();
                if !readings.contains(&p) {
                    readings.push(p);
                }
            }
            if readings.is_empty() {
                prev_sep = true;
                prev_digit = false;
                continue;
            }
            if readings.len() == 1 || variants.len() >= MAX_PINYIN_VARIANTS {
                let p = readings[0];
                let first = p.chars().next();
                for v in &mut variants {
                    v.full.push_str(p);
                    if let Some(f) = first {
                        v.initials.push(f);
                    }
                }
            } else {
                let mut next = Vec::with_capacity((variants.len() * readings.len()).min(MAX_PINYIN_VARIANTS));
                'outer: for r in &readings {
                    let first = r.chars().next();
                    for base in &variants {
                        let mut v = base.clone();
                        v.full.push_str(r);
                        if let Some(f) = first {
                            v.initials.push(f);
                        }
                        next.push(v);
                        if next.len() >= MAX_PINYIN_VARIANTS {
                            break 'outer;
                        }
                    }
                }
                variants = next;
            }
            prev_sep = true;
            prev_digit = false;
        } else if mapped.is_ascii_alphanumeric() {
            let low = mapped.to_ascii_lowercase();
            let is_digit = mapped.is_ascii_digit();
            // Treat letter->digit or digit->letter transitions and camelCase as word boundaries for initials
            // (so "5E对战平台" -> initials "5edzpt", "Counter-Strike 2" -> "cs2", "ScreenToGif" -> "stg")
            let take_initial =
                prev_sep || mapped.is_ascii_uppercase() || (is_digit != prev_digit && !prev_sep);
            for v in &mut variants {
                v.full.push(low);
                if take_initial {
                    v.initials.push(low);
                }
            }
            prev_sep = false;
            prev_digit = is_digit;
        } else {
            prev_sep = true;
            prev_digit = false;
        }
    }

    // Deduplicate identical variants while preserving primary reading order
    let mut seen = HashSet::new();
    variants.retain(|v| seen.insert((v.full.clone(), v.initials.clone())));
    variants
}

fn is_subsequence(needle: &str, haystack: &str) -> bool {
    let mut hay_chars = haystack.chars();
    for nc in needle.chars() {
        let mut found = false;
        for hc in hay_chars.by_ref() {
            if hc == nc {
                found = true;
                break;
            }
        }
        if !found {
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_chinese_pinyin_and_english_initials() {
        let wx = SearchIndex::build_with_aliases("微信", &["WeChat".to_string()]);
        assert!(wx.match_score("wx").is_some());
        assert!(wx.match_score("weixin").is_some());
        assert!(wx.match_score("微").is_some());
        assert!(wx.match_score("wechat").is_some());
        assert!(wx.match_score("qq").is_none());

        let vsc = SearchIndex::build("Visual Studio Code");
        assert!(vsc.match_score("vsc").is_some());
        assert!(vsc.match_score("vs code").is_some());
        assert!(vsc.match_score("code").is_some());
        assert!(vsc.match_score("vis").unwrap() > vsc.match_score("code").unwrap());
    }

    #[test]
    fn matches_ime_apostrophes_nuls_fullwidth_and_polyphones() {
        let wx = SearchIndex::build("微信");
        // Microsoft Pinyin / Sogou IME GCS_COMPSTR inserts syllable apostrophes and sometimes trailing NULs
        assert!(wx.match_score("wei'xin").is_some(), "IME apostrophe should match");
        assert!(wx.match_score("w'x").is_some(), "IME initial apostrophe should match");
        assert!(wx.match_score("微\0信\0").is_some(), "Embedded NULs must be stripped");
        assert!(wx.match_score("ｗｅｉｘｉｎ").is_some(), "Full-width IME letters should match");

        // Polyphonic Chinese characters: 乐 (le / yue), 行 (xing / hang), 重 (chong / zhong)
        let music = SearchIndex::build_with_aliases("网易云音乐", &["cloudmusic".to_string()]);
        assert!(music.match_score("wyyyy").is_some(), "Polyphonic yue initial should match");
        assert!(music.match_score("yinyue").is_some(), "Polyphonic yue full pinyin should match");
        assert!(music.match_score("cloudmusic").is_some(), "Exe alias should match");

        let happy = SearchIndex::build("快乐消消乐");
        assert!(happy.match_score("kuaile").is_some(), "Primary le reading should still match");

        let cs2 = SearchIndex::build("Counter-Strike 2");
        assert!(cs2.match_score("cs2").is_some());
        assert!(cs2.match_score("cs 2").is_some());
        assert!(cs2.match_score("counter strike").is_some());

        let five_e = SearchIndex::build("5E对战平台");
        assert!(five_e.match_score("5edz").is_some());
        assert!(five_e.match_score("5e'dui'zhan").is_some());
    }

    #[test]
    fn punctuation_only_queries_do_not_match_every_app() {
        let wx = SearchIndex::build("微信");
        assert_eq!(wx.match_score(""), Some(0));
        assert_eq!(wx.match_score("   "), Some(0));
        assert!(wx.match_score(".").is_none());
        assert!(wx.match_score("-").is_none());
        assert!(wx.match_score("---").is_none());
        assert!(wx.match_score("'").is_none());

        // Literal punctuation present in display name still matches
        let dot_app = SearchIndex::build("Paint.NET");
        assert!(dot_app.match_score(".").is_some());
    }
}
