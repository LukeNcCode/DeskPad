//! Pure-Rust, microsecond-latency evaluator for DeskPad Spotlight:
//! - Safe recursive-descent math expression parser (`+ - * / % ^`, parentheses, implicit multiply,
//!   percentages, `sqrt/abs/sin/cos/tan/log/ln/round/floor/ceil`, `pi`, `e`)
//! - Base conversions (`0xff`, `0b101010`, `255 to hex`, `42 to bin`)
//! - Unit conversions (length, mass, data size, temperature, time)
//! - Built-in system command matching (CN / Pinyin initials / EN)

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalcResult {
    /// Human-formatted headline displayed in Spotlight (e.g. `"1,853.2"` or `"98.6 °F"`).
    pub display: String,
    /// Exact raw value copied to clipboard on Enter (e.g. `"1853.2"` or `"98.6"`).
    pub copy_value: String,
    /// Descriptive subtitle (e.g. `"计算结果 · 按回车复制"` or `"0xFF = 255 · 0b11111111"`).
    pub subtitle: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpotlightCommandId {
    LockScreen,
    Sleep,
    Restart,
    Shutdown,
    EmptyRecycleBin,
    ToggleKeepAwake,
    ToggleDoNotDisturb,
    CollectDesktopApps,
    RestoreDesktopApps,
    OpenSettings,
    OpenWindowsSettings,
    StartScreenshot,
    OpenClipboardHistory,
}

impl SpotlightCommandId {
    /// Destructive power commands that must NEVER be triggered by short fuzzy prefixes
    /// and always require explicit two-step Enter confirmation inside Spotlight.
    pub fn requires_confirmation(self) -> bool {
        matches!(self, Self::Shutdown | Self::Restart)
    }
}

#[derive(Debug, Clone)]
pub struct SpotlightCommandMatch {
    pub id: SpotlightCommandId,
    pub title: String,
    pub subtitle: String,
    pub score: i32,
    pub exact: bool,
}

struct CmdSpec {
    id: SpotlightCommandId,
    title: &'static str,
    subtitle: &'static str,
    keywords: &'static [&'static str],
}

const SYSTEM_COMMANDS: &[CmdSpec] = &[
    CmdSpec {
        id: SpotlightCommandId::ToggleKeepAwake,
        title: "切换防息屏（咖啡因）",
        subtitle: "系统指令 · 阻止屏幕自动熄灭与休眠",
        keywords: &["防息屏", "咖啡因", "不息屏", "fxf", "kfy", "awake", "caffeine", "keep awake"],
    },
    CmdSpec {
        id: SpotlightCommandId::ToggleDoNotDisturb,
        title: "切换免打扰模式",
        subtitle: "系统指令 · 联动 Windows 11 勿扰模式并静音顶栏消息提醒",
        keywords: &["免打扰", "勿扰", "mdr", "wr", "dnd", "do not disturb", "focus", "quiet"],
    },
    CmdSpec {
        id: SpotlightCommandId::EmptyRecycleBin,
        title: "清空废纸篓",
        subtitle: "系统指令 · 清空 Windows 回收站",
        keywords: &["清空回收站", "清空废纸篓", "qkhsz", "qkfzl", "empty trash", "empty recycle", "trash"],
    },
    CmdSpec {
        id: SpotlightCommandId::LockScreen,
        title: "锁定屏幕",
        subtitle: "电源指令 · 立即锁定 Windows 会话",
        keywords: &["锁屏", "锁定屏幕", "sp", "sdpm", "lock", "lock screen"],
    },
    CmdSpec {
        id: SpotlightCommandId::Sleep,
        title: "进入睡眠",
        subtitle: "电源指令 · 使电脑进入低功耗睡眠",
        keywords: &["睡眠", "休眠", "sm", "xm", "sleep", "suspend"],
    },
    CmdSpec {
        id: SpotlightCommandId::Restart,
        title: "重新启动电脑",
        subtitle: "电源指令 · 安全重启 Windows",
        keywords: &["重启", "重新启动", "cq", "cxqd", "restart", "reboot"],
    },
    CmdSpec {
        id: SpotlightCommandId::Shutdown,
        title: "关闭电脑",
        subtitle: "电源指令 · 安全关闭 Windows",
        keywords: &["关机", "关闭电脑", "gj", "gbdn", "shutdown", "power off"],
    },
    CmdSpec {
        id: SpotlightCommandId::CollectDesktopApps,
        title: "收纳桌面应用到启动台",
        subtitle: "DeskPad · 隐藏桌面应用快捷方式并保留文档文件夹",
        keywords: &["整理桌面", "收纳桌面", "zlzm", "snzm", "collect", "clean desktop"],
    },
    CmdSpec {
        id: SpotlightCommandId::RestoreDesktopApps,
        title: "还原桌面应用图标",
        subtitle: "DeskPad · 将应用快捷方式按原坐标放回桌面",
        keywords: &["还原桌面", "恢复桌面", "hyzm", "hfzm", "restore desktop", "restore"],
    },
    CmdSpec {
        id: SpotlightCommandId::StartScreenshot,
        title: "区域截图 / 贴图 / 取色",
        subtitle: "DeskPad · 框选窗口吸附、标注马赛克与屏幕贴图",
        keywords: &["截图", "截屏", "贴图", "取色", "jt", "jp", "screenshot", "snip", "capture"],
    },
    CmdSpec {
        id: SpotlightCommandId::OpenClipboardHistory,
        title: "打开剪贴板历史",
        subtitle: "DeskPad · 搜索粘贴历史文本、截图与文件",
        keywords: &["剪贴板", "剪切板", "粘贴板", "jtb", "jqb", "clipboard", "paste", "history"],
    },
    CmdSpec {
        id: SpotlightCommandId::OpenSettings,
        title: "打开 DeskPad 偏好设置",
        subtitle: "DeskPad · 外观、触发角、软件坞与快捷键配置",
        keywords: &["偏好设置", "deskpad设置", "phsz", "preferences", "deskpad settings"],
    },
    CmdSpec {
        id: SpotlightCommandId::OpenWindowsSettings,
        title: "打开 Windows 系统设置",
        subtitle: "系统指令 · 打开 Windows 11 设置应用",
        keywords: &["系统设置", "xtsz", "settings", "ms-settings"],
    },
];

pub fn match_system_commands(query: &str) -> Vec<SpotlightCommandMatch> {
    let q = query.trim().to_lowercase();
    if q.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    for spec in SYSTEM_COMMANDS {
        let strict_exact = spec.id.requires_confirmation();
        let mut best: Option<(i32, bool)> = None;
        for kw in spec.keywords {
            let score = if *kw == q {
                Some((260, true))
            } else if strict_exact {
                // Destructive power commands (Shutdown / Restart) ONLY accept explicit full commands
                // so typing "g" (Git), "re" (Reader), or "power" (PowerPoint) NEVER selects them!
                None
            } else if kw.starts_with(&q) {
                Some((200 - (kw.len() - q.len()).min(50) as i32, false))
            } else if q.len() >= 2 && kw.contains(&q) {
                Some((130, false))
            } else {
                None
            };
            if let Some((s, exact)) = score {
                best = Some(match best {
                    Some((cur_s, cur_e)) if cur_s > s || (cur_s == s && cur_e) => (cur_s, cur_e),
                    _ => (s, exact),
                });
            }
        }
        if let Some((score, exact)) = best {
            hits.push(SpotlightCommandMatch {
                id: spec.id,
                title: spec.title.to_string(),
                subtitle: spec.subtitle.to_string(),
                score,
                exact,
            });
        }
    }
    hits.sort_by(|a, b| b.exact.cmp(&a.exact).then_with(|| b.score.cmp(&a.score)));
    hits
}

/// Evaluates math expressions, radix/base conversions, or unit conversions.
/// Returns `None` for ordinary app/file queries (such as bare numbers or plain words).
pub fn evaluate_query(raw: &str) -> Option<CalcResult> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 160 {
        return None;
    }

    // 1. Base conversion (e.g. `0xff`, `0b10110`, `255 to hex`, `42 to bin`)
    if let Some(res) = try_base_conversion(trimmed) {
        return Some(res);
    }

    // 2. Unit conversion (e.g. `37c to f`, `16gb to mb`, `180cm in ft`)
    if let Some(res) = try_unit_conversion(trimmed) {
        return Some(res);
    }

    // 3. Arithmetic / scientific expression (require at least one operator, paren, or math fn so bare "2026" doesn't hijack app/file search)
    try_math_expression(trimmed)
}

fn try_base_conversion(input: &str) -> Option<CalcResult> {
    let s = input.trim().to_ascii_lowercase();

    // Direct radix literal: `0xff`, `0b101010`, `0o755`
    if let Some(hex) = s.strip_prefix("0x") {
        if !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit() || c == '_') {
            let clean: String = hex.chars().filter(|&c| c != '_').collect();
            let val = u128::from_str_radix(&clean, 16).ok()?;
            return Some(CalcResult {
                display: format_int_grouped(val),
                copy_value: val.to_string(),
                subtitle: format!("十六进制 0x{} · 二进制 0b{:b} · 回车复制", clean.to_uppercase(), val),
            });
        }
    }
    if let Some(bin) = s.strip_prefix("0b") {
        if !bin.is_empty() && bin.chars().all(|c| c == '0' || c == '1' || c == '_') {
            let clean: String = bin.chars().filter(|&c| c != '_').collect();
            let val = u128::from_str_radix(&clean, 2).ok()?;
            return Some(CalcResult {
                display: format_int_grouped(val),
                copy_value: val.to_string(),
                subtitle: format!("二进制 0b{} · 十六进制 0x{:X} · 回车复制", clean, val),
            });
        }
    }
    if let Some(oct) = s.strip_prefix("0o") {
        if !oct.is_empty() && oct.chars().all(|c| ('0'..='7').contains(&c) || c == '_') {
            let clean: String = oct.chars().filter(|&c| c != '_').collect();
            let val = u128::from_str_radix(&clean, 8).ok()?;
            return Some(CalcResult {
                display: format_int_grouped(val),
                copy_value: val.to_string(),
                subtitle: format!("八进制 0o{} · 十六进制 0x{:X} · 回车复制", clean, val),
            });
        }
    }

    // Explicit target conversion: `<num> to hex|bin|oct|dec` or `<num> hex|bin`
    let parts: Vec<&str> = s.split_whitespace().collect();
    let (lhs, target) = match parts.as_slice() {
        [a, "to" | "in" | "->", b] => (*a, *b),
        [a, b] => (*a, *b),
        _ => return None,
    };
    if !matches!(target, "hex" | "bin" | "oct" | "dec") {
        return None;
    }
    let val = parse_radix_u128(lhs)?;
    let (disp, copy, label) = match target {
        "hex" => {
            let h = format!("0x{:X}", val);
            (h.clone(), h, "转换为十六进制 · 回车复制")
        }
        "bin" => {
            let b = format!("0b{:b}", val);
            (b.clone(), b, "转换为二进制 · 回车复制")
        }
        "oct" => {
            let o = format!("0o{:o}", val);
            (o.clone(), o, "转换为八进制 · 回车复制")
        }
        "dec" => (format_int_grouped(val), val.to_string(), "转换为十进制 · 回车复制"),
        _ => return None,
    };
    Some(CalcResult {
        display: disp,
        copy_value: copy,
        subtitle: format!("{} → {} ({})", lhs, val, label),
    })
}

fn parse_radix_u128(s: &str) -> Option<u128> {
    let clean: String = s.chars().filter(|&c| c != '_').collect();
    if let Some(h) = clean.strip_prefix("0x") {
        u128::from_str_radix(h, 16).ok()
    } else if let Some(b) = clean.strip_prefix("0b") {
        u128::from_str_radix(b, 2).ok()
    } else if let Some(o) = clean.strip_prefix("0o") {
        u128::from_str_radix(o, 8).ok()
    } else {
        clean.parse::<u128>().ok()
    }
}

fn try_unit_conversion(input: &str) -> Option<CalcResult> {
    let lower = input.trim().to_ascii_lowercase().replace('°', "");
    // Split on ` to `, ` in `, ` -> `, `=`
    let (left_part, right_unit) = if let Some(pos) = lower.find(" to ") {
        (&lower[..pos], lower[pos + 4..].trim())
    } else if let Some(pos) = lower.find(" in ") {
        (&lower[..pos], lower[pos + 4..].trim())
    } else if let Some(pos) = lower.find("->") {
        (&lower[..pos], lower[pos + 2..].trim())
    } else {
        return None;
    };
    if right_unit.is_empty() || right_unit.contains(' ') {
        return None;
    }

    let left_trim = left_part.trim();
    // Parse leading float + trailing unit (e.g. "37c", "16 gb", "-40 f")
    let num_end = left_trim
        .char_indices()
        .find(|&(idx, c)| {
            !(c.is_ascii_digit()
                || c == '.'
                || (idx == 0 && (c == '-' || c == '+')))
        })
        .map(|(i, _)| i)?;
    let num_str = left_trim[..num_end].trim();
    let from_unit = left_trim[num_end..].trim();
    if num_str.is_empty() || from_unit.is_empty() {
        return None;
    }
    let val: f64 = num_str.parse().ok()?;
    if !val.is_finite() {
        return None;
    }

    // Temperature
    if let (Some(tf), Some(tt)) = (parse_temp_unit(from_unit), parse_temp_unit(right_unit)) {
        let celsius = match tf {
            'c' => val,
            'f' => (val - 32.0) * 5.0 / 9.0,
            'k' => val - 273.15,
            _ => return None,
        };
        let out = match tt {
            'c' => celsius,
            'f' => celsius * 9.0 / 5.0 + 32.0,
            'k' => celsius + 273.15,
            _ => return None,
        };
        if !out.is_finite() {
            return None;
        }
        let suffix = match tt {
            'c' => "°C",
            'f' => "°F",
            'k' => "K",
            _ => "",
        };
        let raw_num = format_float_copy(out);
        return Some(CalcResult {
            display: format!("{} {}", format_float_grouped(out), suffix),
            copy_value: raw_num,
            subtitle: format!("温度换算 ({} {} → {}) · 回车复制", num_str, from_unit.to_uppercase(), suffix),
        });
    }

    // Linear unit tables: (category_label, base_unit_multiplier)
    let tables: &[(&str, fn(&str) -> Option<(f64, &'static str)>)] = &[
        ("长度换算", length_factor),
        ("质量换算", mass_factor),
        ("存储换算", data_factor),
        ("时间换算", time_factor),
    ];

    for &(cat, lookup) in tables {
        if let (Some((f_mul, f_lbl)), Some((t_mul, t_lbl))) = (lookup(from_unit), lookup(right_unit)) {
            let out = val * f_mul / t_mul;
            if !out.is_finite() {
                return None;
            }
            let raw_num = format_float_copy(out);
            return Some(CalcResult {
                display: format!("{} {}", format_float_grouped(out), t_lbl),
                copy_value: raw_num,
                subtitle: format!("{} ({} {} → {}) · 回车复制", cat, num_str, f_lbl, t_lbl),
            });
        }
    }
    None
}

fn parse_temp_unit(u: &str) -> Option<char> {
    match u {
        "c" | "celsius" => Some('c'),
        "f" | "fahrenheit" => Some('f'),
        "k" | "kelvin" => Some('k'),
        _ => None,
    }
}

fn length_factor(u: &str) -> Option<(f64, &'static str)> {
    match u {
        "mm" => Some((0.001, "mm")),
        "cm" => Some((0.01, "cm")),
        "m" | "meter" | "meters" => Some((1.0, "m")),
        "km" => Some((1000.0, "km")),
        "in" | "inch" | "inches" => Some((0.0254, "in")),
        "ft" | "foot" | "feet" => Some((0.3048, "ft")),
        "yd" | "yard" => Some((0.9144, "yd")),
        "mi" | "mile" | "miles" => Some((1609.344, "mi")),
        _ => None,
    }
}

fn mass_factor(u: &str) -> Option<(f64, &'static str)> {
    match u {
        "mg" => Some((0.001, "mg")),
        "g" | "gram" => Some((1.0, "g")),
        "kg" => Some((1000.0, "kg")),
        "t" | "ton" => Some((1_000_000.0, "t")),
        "oz" => Some((28.349523125, "oz")),
        "lb" | "lbs" => Some((453.59237, "lb")),
        _ => None,
    }
}

fn data_factor(u: &str) -> Option<(f64, &'static str)> {
    match u {
        "b" | "byte" | "bytes" => Some((1.0, "B")),
        "kb" => Some((1000.0, "KB")),
        "mb" => Some((1_000_000.0, "MB")),
        "gb" => Some((1_000_000_000.0, "GB")),
        "tb" => Some((1_000_000_000_000.0, "TB")),
        "kib" => Some((1024.0, "KiB")),
        "mib" => Some((1024.0 * 1024.0, "MiB")),
        "gib" => Some((1024.0 * 1024.0 * 1024.0, "GiB")),
        "tib" => Some((1024.0 * 1024.0 * 1024.0 * 1024.0, "TiB")),
        _ => None,
    }
}

fn time_factor(u: &str) -> Option<(f64, &'static str)> {
    match u {
        "ms" => Some((0.001, "ms")),
        "s" | "sec" | "secs" => Some((1.0, "s")),
        "min" | "mins" => Some((60.0, "min")),
        "h" | "hr" | "hrs" | "hour" | "hours" => Some((3600.0, "h")),
        "d" | "day" | "days" => Some((86400.0, "d")),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Recursive-Descent Math Expression Parser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Num(f64),
    Ident(String),
    Plus,
    Minus,
    Star,
    Slash,
    Percent,
    Caret,
    LParen,
    RParen,
}

fn try_math_expression(input: &str) -> Option<CalcResult> {
    // Normalize common Chinese/full-width math symbols (`×`, `÷`, `（`, `）`, `＝`)
    let norm: String = input
        .trim()
        .trim_start_matches('=')
        .trim_end_matches('=')
        .chars()
        .map(|c| match c {
            '×' | '·' => '*',
            '÷' => '/',
            '（' => '(',
            '）' => ')',
            '＋' => '+',
            '－' => '-',
            '％' => '%',
            _ => c,
        })
        .collect();

    let (tokens, has_sci_literal) = tokenize_math(&norm)?;
    if tokens.is_empty() {
        return None;
    }

    // Require at least one operator, parenthesis, scientific literal (`1e-3`), or math fn/const
    // so plain numbers like "360" or "2026" don't hijack app/file search
    let has_op_or_fn = has_sci_literal
        || tokens.iter().any(|t| {
            matches!(
                t,
                Tok::Plus
                    | Tok::Minus
                    | Tok::Star
                    | Tok::Slash
                    | Tok::Percent
                    | Tok::Caret
                    | Tok::LParen
                    | Tok::Ident(_)
            )
        });
    if !has_op_or_fn {
        return None;
    }
    // Reject standalone identifier like "e" or "sin" without parens/operators
    if tokens.len() == 1 && matches!(tokens[0], Tok::Ident(_)) {
        return None;
    }

    let mut parser = MathParser {
        tokens: &tokens,
        pos: 0,
    };
    let val = parser.parse_expr()?;
    if parser.pos != tokens.len() || !val.is_finite() {
        return None;
    }

    let raw_copy = format_float_copy(val);
    let disp = format_float_grouped(val);
    Some(CalcResult {
        display: disp,
        copy_value: raw_copy,
        subtitle: format!("{} = · 按回车复制结果", norm.trim()),
    })
}

fn tokenize_math(s: &str) -> Option<(Vec<Tok>, bool)> {
    let bytes = s.as_bytes();
    let mut i = 0usize;
    let mut out = Vec::new();
    let mut has_sci_literal = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() || b == b',' {
            i += 1;
            continue;
        }
        if b.is_ascii_digit() || b == b'.' {
            let start = i;
            let mut dots = 0;
            let mut digits = 0;
            while i < bytes.len() && (bytes[i].is_ascii_digit() || bytes[i] == b'.') {
                if bytes[i] == b'.' {
                    dots += 1;
                    if dots > 1 {
                        return None;
                    }
                } else {
                    digits += 1;
                }
                i += 1;
            }
            if digits == 0 {
                return None;
            }
            // Scientific notation immediately attached to a number (`1e-3`, `1e3`, `1E+3`):
            // reject incomplete exponents (`1e`, `1e-`, `1e+`) cleanly instead of multiplying by Euler's `e`!
            if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
                // Only treat `e`/`E` as exponent when NOT followed by another letter (e.g. unit/ident)
                let after_e = i + 1;
                if after_e < bytes.len() && bytes[after_e].is_ascii_alphabetic() {
                    return None;
                }
                let mut exp_i = after_e;
                if exp_i < bytes.len() && (bytes[exp_i] == b'+' || bytes[exp_i] == b'-') {
                    exp_i += 1;
                }
                let exp_digits_start = exp_i;
                while exp_i < bytes.len() && bytes[exp_i].is_ascii_digit() {
                    exp_i += 1;
                }
                if exp_i == exp_digits_start {
                    // Incomplete exponent like `1e`, `1e-`, `1e+`
                    return None;
                }
                i = exp_i;
                has_sci_literal = true;
            }
            let num: f64 = s[start..i].parse().ok()?;
            if !num.is_finite() {
                return None;
            }
            out.push(Tok::Num(num));
            continue;
        }
        if b.is_ascii_alphabetic() {
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
                i += 1;
            }
            let ident = s[start..i].to_ascii_lowercase();
            if !matches!(
                ident.as_str(),
                "pi" | "e" | "sqrt" | "abs" | "sin" | "cos" | "tan" | "log" | "ln" | "round" | "floor" | "ceil"
            ) {
                return None;
            }
            out.push(Tok::Ident(ident));
            continue;
        }
        match b {
            b'+' => out.push(Tok::Plus),
            b'-' => out.push(Tok::Minus),
            b'*' => out.push(Tok::Star),
            b'/' => out.push(Tok::Slash),
            b'%' => out.push(Tok::Percent),
            b'^' => out.push(Tok::Caret),
            b'(' => out.push(Tok::LParen),
            b')' => out.push(Tok::RParen),
            _ => return None,
        }
        i += 1;
    }
    Some((out, has_sci_literal))
}

struct MathParser<'a> {
    tokens: &'a [Tok],
    pos: usize,
}

impl<'a> MathParser<'a> {
    fn peek(&self) -> Option<&Tok> {
        self.tokens.get(self.pos)
    }

    fn parse_expr(&mut self) -> Option<f64> {
        let mut lhs = self.parse_term()?;
        while let Some(tok) = self.peek() {
            match tok {
                Tok::Plus | Tok::Minus => {
                    let is_add = matches!(tok, Tok::Plus);
                    self.pos += 1;
                    let (rhs, was_pct) = self.parse_term_with_pct_flag()?;
                    // macOS Spotlight convention: `1200 + 13%` means `1200 * (1 + 0.13)`!
                    let delta = if was_pct { lhs * rhs } else { rhs };
                    lhs = if is_add { lhs + delta } else { lhs - delta };
                }
                _ => break,
            }
        }
        Some(lhs)
    }

    fn parse_term(&mut self) -> Option<f64> {
        self.parse_term_with_pct_flag().map(|(v, _)| v)
    }

    fn parse_term_with_pct_flag(&mut self) -> Option<(f64, bool)> {
        let (mut lhs, mut was_pct) = self.parse_power_with_pct()?;
        while let Some(tok) = self.peek() {
            match tok {
                Tok::Star => {
                    self.pos += 1;
                    let rhs = self.parse_power()?;
                    lhs *= rhs;
                    was_pct = false;
                }
                Tok::Slash => {
                    self.pos += 1;
                    let rhs = self.parse_power()?;
                    if rhs == 0.0 {
                        return None;
                    }
                    lhs /= rhs;
                    was_pct = false;
                }
                // Binary modulo shares multiplicative precedence left-to-right (`2*5%3 == (2*5)%3 == 1`)
                Tok::Percent
                    if matches!(
                        self.tokens.get(self.pos + 1),
                        Some(Tok::Num(_) | Tok::LParen | Tok::Ident(_))
                    ) =>
                {
                    self.pos += 1;
                    let rhs = self.parse_power()?;
                    if rhs == 0.0 {
                        return None;
                    }
                    lhs %= rhs;
                    was_pct = false;
                }
                // Implicit multiplication: `2(3+4)`, `2pi`, `(2+3)(4+5)`
                Tok::LParen | Tok::Ident(_) => {
                    let rhs = self.parse_power()?;
                    lhs *= rhs;
                    was_pct = false;
                }
                _ => break,
            }
        }
        Some((lhs, was_pct))
    }

    fn parse_power(&mut self) -> Option<f64> {
        self.parse_power_with_pct().map(|(v, _)| v)
    }

    fn parse_power_with_pct(&mut self) -> Option<(f64, bool)> {
        let (base, was_pct) = self.parse_unary()?;
        if matches!(self.peek(), Some(Tok::Caret)) {
            self.pos += 1;
            let exp = self.parse_power()?;
            return Some((base.powf(exp), false));
        }
        Some((base, was_pct))
    }

    fn parse_unary(&mut self) -> Option<(f64, bool)> {
        match self.peek() {
            Some(Tok::Plus) => {
                self.pos += 1;
                self.parse_unary()
            }
            Some(Tok::Minus) => {
                self.pos += 1;
                let (v, p) = self.parse_unary()?;
                Some((-v, p))
            }
            _ => self.parse_postfix(),
        }
    }

    fn parse_postfix(&mut self) -> Option<(f64, bool)> {
        let mut val = self.parse_primary()?;
        let mut pct = false;
        while matches!(self.peek(), Some(Tok::Percent)) {
            // Only consume postfix percent here (`15%`, `200*15%`, `1200+13%`);
            // binary modulo (`10 % 3`, `2*5%3`) is handled at multiplicative precedence in `parse_term`.
            let next_starts_operand = matches!(
                self.tokens.get(self.pos + 1),
                Some(Tok::Num(_) | Tok::LParen | Tok::Ident(_))
            );
            if next_starts_operand {
                break;
            }
            self.pos += 1;
            val /= 100.0;
            pct = true;
        }
        Some((val, pct))
    }

    fn parse_primary(&mut self) -> Option<f64> {
        match self.peek()?.clone() {
            Tok::Num(n) => {
                self.pos += 1;
                Some(n)
            }
            Tok::LParen => {
                self.pos += 1;
                let v = self.parse_expr()?;
                if matches!(self.peek(), Some(Tok::RParen)) {
                    self.pos += 1;
                    Some(v)
                } else {
                    None
                }
            }
            Tok::Ident(name) => {
                self.pos += 1;
                match name.as_str() {
                    "pi" => Some(std::f64::consts::PI),
                    "e" => Some(std::f64::consts::E),
                    fn_name => {
                        let arg = if matches!(self.peek(), Some(Tok::LParen)) {
                            self.pos += 1;
                            let v = self.parse_expr()?;
                            if !matches!(self.peek(), Some(Tok::RParen)) {
                                return None;
                            }
                            self.pos += 1;
                            v
                        } else {
                            self.parse_unary()?.0
                        };
                        match fn_name {
                            "sqrt" => {
                                if arg < 0.0 { None } else { Some(arg.sqrt()) }
                            }
                            "abs" => Some(arg.abs()),
                            "sin" => Some(arg.sin()),
                            "cos" => Some(arg.cos()),
                            "tan" => Some(arg.tan()),
                            "log" => {
                                if arg <= 0.0 { None } else { Some(arg.log10()) }
                            }
                            "ln" => {
                                if arg <= 0.0 { None } else { Some(arg.ln()) }
                            }
                            "round" => Some(arg.round()),
                            "floor" => Some(arg.floor()),
                            "ceil" => Some(arg.ceil()),
                            _ => None,
                        }
                    }
                }
            }
            _ => None,
        }
    }
}

fn format_float_sci(v: f64) -> String {
    let raw = format!("{:.10e}", v);
    if let Some((mant, exp)) = raw.split_once('e') {
        let trimmed = mant.trim_end_matches('0').trim_end_matches('.');
        format!("{}e{}", trimmed, exp)
    } else {
        raw
    }
}

/// Shortest accurate numeric string for clipboard copy: never rounds tiny non-zero numbers to `"0"`,
/// while still stripping IEEE-754 decimal noise like `0.1 + 0.2 = 0.30000000000000004`.
fn format_float_copy(v: f64) -> String {
    if v == 0.0 {
        return "0".to_string();
    }
    let abs = v.abs();
    if abs >= 1.0 && abs < 1e15 && (v - v.round()).abs() <= 1e-11 * abs {
        return format!("{}", v.round() as i64);
    }
    if abs >= 1e-8 && abs < 1e15 {
        let s = format!("{:.10}", v);
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        if !trimmed.is_empty() && trimmed != "0" && trimmed != "-0" {
            return trimmed.to_string();
        }
    }
    format_float_sci(v)
}

fn format_float_display(v: f64) -> String {
    if v == 0.0 {
        return "0".to_string();
    }
    let abs = v.abs();
    if abs >= 1.0 && abs < 1e15 && (v - v.round()).abs() <= 1e-11 * abs {
        return format!("{}", v.round() as i64);
    }
    if abs >= 1e-6 && abs < 1e15 {
        let s = format!("{:.8}", v);
        let trimmed = s.trim_end_matches('0').trim_end_matches('.');
        if !trimmed.is_empty() && trimmed != "0" && trimmed != "-0" {
            return trimmed.to_string();
        }
    }
    format_float_sci(v)
}

fn format_float_grouped(v: f64) -> String {
    let clean = format_float_display(v);
    if clean.contains('e') || clean.contains('E') {
        return clean;
    }
    let (neg, body) = if let Some(rest) = clean.strip_prefix('-') {
        ("-", rest)
    } else {
        ("", clean.as_str())
    };
    let (int_part, frac_part) = match body.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (body, None),
    };
    let grouped = insert_thousands_commas(int_part);
    match frac_part {
        Some(f) => format!("{}{}.{}", neg, grouped, f),
        None => format!("{}{}", neg, grouped),
    }
}

fn format_int_grouped(v: u128) -> String {
    insert_thousands_commas(&v.to_string())
}

fn insert_thousands_commas(digits: &str) -> String {
    let len = digits.len();
    if len <= 3 {
        return digits.to_string();
    }
    let mut out = String::with_capacity(len + len / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn evaluates_math_and_percentages() {
        assert_eq!(evaluate_query("(1280+360)*1.13").unwrap().copy_value, "1853.2");
        assert_eq!(evaluate_query("1200 + 13%").unwrap().copy_value, "1356");
        assert_eq!(evaluate_query("2^10").unwrap().copy_value, "1024");
        assert_eq!(evaluate_query("sqrt(144) + 2(3+4)").unwrap().copy_value, "26");
        assert_eq!(evaluate_query("10 % 3").unwrap().copy_value, "1");
        assert!(evaluate_query("2026").is_none());
        assert!(evaluate_query("firefox").is_none());
    }

    #[test]
    fn evaluates_radix_and_units() {
        assert_eq!(evaluate_query("0xff").unwrap().copy_value, "255");
        assert_eq!(evaluate_query("0b101010").unwrap().copy_value, "42");
        assert_eq!(evaluate_query("255 to hex").unwrap().copy_value, "0xFF");
        assert_eq!(evaluate_query("37c to f").unwrap().copy_value, "98.6");
        assert_eq!(evaluate_query("16gb to mb").unwrap().copy_value, "16000");
        assert_eq!(evaluate_query("2.5h to min").unwrap().copy_value, "150");
    }

    #[test]
    fn matches_system_commands_cn_pinyin_and_en() {
        assert_eq!(match_system_commands("fxf")[0].id, SpotlightCommandId::ToggleKeepAwake);
        assert_eq!(match_system_commands("dnd")[0].id, SpotlightCommandId::ToggleDoNotDisturb);
        assert_eq!(match_system_commands("锁屏")[0].id, SpotlightCommandId::LockScreen);
    }

    #[test]
    fn issue1_1_power_commands_reject_short_app_prefixes_and_accept_exact_commands() {
        // Short app prefixes ("g" for Git, "re" for Reader, "power" for PowerPoint) MUST NOT match Shutdown/Restart!
        for q in ["g", "re", "power", "s", "c", "p"] {
            let hits = match_system_commands(q);
            assert!(
                !hits.iter().any(|h| matches!(
                    h.id,
                    SpotlightCommandId::Shutdown | SpotlightCommandId::Restart
                )),
                "short query {:?} must NOT match Shutdown/Restart, got: {:?}",
                q,
                hits.iter().map(|h| h.id).collect::<Vec<_>>()
            );
        }
        // Explicit full commands MUST still be found!
        assert_eq!(match_system_commands("关机")[0].id, SpotlightCommandId::Shutdown);
        assert_eq!(match_system_commands("shutdown")[0].id, SpotlightCommandId::Shutdown);
        assert_eq!(match_system_commands("power off")[0].id, SpotlightCommandId::Shutdown);
        assert_eq!(match_system_commands("重启")[0].id, SpotlightCommandId::Restart);
        assert_eq!(match_system_commands("restart")[0].id, SpotlightCommandId::Restart);
        assert_eq!(match_system_commands("reboot")[0].id, SpotlightCommandId::Restart);
    }

    #[test]
    fn issue1_4_scientific_notation_and_constants() {
        assert_eq!(evaluate_query("1e-3").expect("1e-3").copy_value, "0.001");
        assert_eq!(evaluate_query("1e3").expect("1e3").copy_value, "1000");
        assert_eq!(evaluate_query("1E+3").expect("1E+3").copy_value, "1000");
        assert_eq!(evaluate_query("2.5e-2 * 4").expect("2.5e-2 * 4").copy_value, "0.1");
        // Incomplete exponents must fail cleanly instead of evaluating `1 * e - ...`
        assert!(evaluate_query("1e-").is_none());
        assert!(evaluate_query("1e+").is_none());
        assert!(evaluate_query("1e").is_none());
        // Constants `pi` and `e` must still work accurately
        let two_pi: f64 = evaluate_query("2pi").expect("2pi").copy_value.parse().unwrap();
        assert!((two_pi - std::f64::consts::TAU).abs() < 1e-6);
        let two_e: f64 = evaluate_query("2*e").expect("2*e").copy_value.parse().unwrap();
        assert!((two_e - 2.0 * std::f64::consts::E).abs() < 1e-6);
    }

    #[test]
    fn issue1_7_tiny_nonzero_formatting_never_rounds_to_zero() {
        let b_to_gb = evaluate_query("1b to gb").expect("1b to gb");
        assert_ne!(b_to_gb.copy_value, "0", "1b to gb must never copy as 0");
        let v1: f64 = b_to_gb.copy_value.parse().expect("parseable copy_value");
        assert!((v1 - 1e-9).abs() < 1e-15);
        assert!(!b_to_gb.display.starts_with("0 "), "display must not round to 0: {}", b_to_gb.display);

        let inv_bil = evaluate_query("1/1000000000").expect("1/1e9");
        assert_ne!(inv_bil.copy_value, "0");
        let v2: f64 = inv_bil.copy_value.parse().unwrap();
        assert!((v2 - 1e-9).abs() < 1e-15);

        let neg_tiny = evaluate_query("-1/1000000000").expect("-1/1e9");
        assert_ne!(neg_tiny.copy_value, "0");
        let v3: f64 = neg_tiny.copy_value.parse().unwrap();
        assert!((v3 + 1e-9).abs() < 1e-15);

        assert_eq!(evaluate_query("1gb to b").expect("1gb to b").copy_value, "1000000000");
        assert_eq!(evaluate_query("0*5").expect("0*5").copy_value, "0");
        assert_eq!(evaluate_query("0*5").expect("0*5").display, "0");
    }

    #[test]
    fn issue1_8_modulo_shares_multiplicative_precedence_left_to_right() {
        assert_eq!(evaluate_query("2*5%3").expect("2*5%3").copy_value, "1");
        assert_eq!(evaluate_query("2 * 5 % 3").expect("2 * 5 % 3").copy_value, "1");
        assert_eq!(evaluate_query("(2*5)%3").expect("(2*5)%3").copy_value, "1");
        assert_eq!(evaluate_query("10 % 3").expect("10 % 3").copy_value, "1");
        assert_eq!(evaluate_query("200*15%").expect("200*15%").copy_value, "30");
        assert_eq!(evaluate_query("1200+13%").expect("1200+13%").copy_value, "1356");
        assert!(evaluate_query("10 % 0").is_none());
    }
}
