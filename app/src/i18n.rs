//! Three-language UI text for the desktop client: Simplified Chinese (the source), Traditional and
//! English. The source Simplified literal passed to [`tr`] is the key. Simplified returns it unchanged;
//! Traditional looks it up in a phrase table, falling back to a per-character Simplified→Traditional
//! table so even dynamic text converts; English looks it up in a dictionary, falling back to the
//! Chinese until a string is translated. Tables live in src/i18n/*.tsv and are embedded at build time.
//!
//! The active language is a process-wide setting. "auto" resolves against the system locale (via the
//! LC_*/LANG environment variables, which cover Linux and macOS; Windows without those defaults to
//! Simplified and can be set manually). The choice is persisted to settings/lang.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::OnceLock;

pub const SIMP: u8 = 0;
pub const TRAD: u8 = 1;
pub const EN: u8 = 2;

static MODE: AtomicU8 = AtomicU8::new(SIMP);
static TW: OnceLock<HashMap<String, String>> = OnceLock::new();
static TWC: OnceLock<HashMap<char, char>> = OnceLock::new();
static EN_MAP: OnceLock<HashMap<String, String>> = OnceLock::new();

fn unescape(s: &str) -> String {
    if !s.contains('\\') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some(o) => out.push(o),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn parse_pairs(data: &str, skip_empty: bool) -> HashMap<String, String> {
    let mut m = HashMap::new();
    for line in data.lines() {
        if let Some(t) = line.find('\t') {
            let k = unescape(&line[..t]);
            let v = unescape(&line[t + 1..]);
            if k.is_empty() || (skip_empty && v.is_empty()) {
                continue;
            }
            m.insert(k, v);
        }
    }
    m
}

fn parse_chars(data: &str) -> HashMap<char, char> {
    let mut m = HashMap::new();
    for line in data.lines() {
        let mut it = line.chars();
        if let (Some(s), Some('\t'), Some(t)) = (it.next(), it.next(), it.next()) {
            m.insert(s, t);
        }
    }
    m
}

fn tw() -> &'static HashMap<String, String> {
    TW.get_or_init(|| parse_pairs(include_str!("i18n/tw.tsv"), false))
}
fn twc() -> &'static HashMap<char, char> {
    TWC.get_or_init(|| parse_chars(include_str!("i18n/tw_chars.tsv")))
}
fn en() -> &'static HashMap<String, String> {
    EN_MAP.get_or_init(|| parse_pairs(include_str!("i18n/en.tsv"), true))
}

fn to_trad(zh: &str) -> String {
    let map = twc();
    zh.chars().map(|c| *map.get(&c).unwrap_or(&c)).collect()
}

/// Translate a source (Simplified) UI string to the active language.
pub fn tr(zh: &str) -> String {
    match MODE.load(Ordering::Relaxed) {
        TRAD => tw().get(zh).cloned().unwrap_or_else(|| to_trad(zh)),
        EN => en().get(zh).cloned().unwrap_or_else(|| zh.to_string()),
        _ => zh.to_string(),
    }
}

/// Translate dynamic system text (engine end reasons, server error details). Tries an exact match, then
/// the longest known phrase at the start ("呼叫失败 486" → "Call failed 486"); otherwise Traditional
/// converts character by character and English keeps the text. Never use this on user content (SMS text).
pub fn tr_dyn(s: &str) -> String {
    let m = mode();
    if m == SIMP || s.is_empty() {
        return s.to_string();
    }
    let table = if m == TRAD { tw() } else { en() };
    if let Some(v) = table.get(s) {
        return v.clone();
    }
    if let Some(parts) = TEMPLATES
        .iter()
        .find_map(|(zh, en)| fill(zh, s).map(|p| (en, p)))
    {
        let (en, vals) = parts;
        return if m == TRAD {
            to_trad(s)
        } else {
            let mut out = en.to_string();
            for v in vals {
                out = out.replacen("{}", &v, 1);
            }
            out
        };
    }
    let mut best: Option<(&String, &String)> = None;
    for (k, v) in table.iter() {
        if k.chars().count() >= 2
            && s.starts_with(k.as_str())
            && best.is_none_or(|(b, _)| k.len() > b.len())
        {
            best = Some((k, v));
        }
    }
    let rest_of = |r: &str| if m == TRAD { to_trad(r) } else { r.to_string() };
    match best {
        Some((k, v)) => format!("{}{}", v, rest_of(&s[k.len()..])),
        None => rest_of(s),
    }
}

/// Engine texts with names or numbers inside (`{}`), and their English.
const TEMPLATES: &[(&str, &str)] = &[
    ("{} 创建了群组", "{} created the group"),
    (
        "{} 把群名改为“{}”",
        "{} renamed the group to \u{201c}{}\u{201d}",
    ),
    ("{} 更新了群公告", "{} updated the group notice"),
    ("{} 邀请 {} 加入了群组", "{} invited {} to the group"),
    ("{} 把 {} 移出了群组", "{} removed {} from the group"),
    ("{} 退出了群组", "{} left the group"),
    ("{} 成为群主", "{} is now the group owner"),
    ("{} 成为管理员", "{} is now an administrator"),
    ("{} 不再是管理员", "{} is no longer an administrator"),
    ("{} 被解除禁言", "{} may speak again"),
    ("{} 被禁言", "{} was muted"),
    ("{} 开启了全员禁言", "{} muted everyone"),
    ("{} 解除了全员禁言", "{} unmuted everyone"),
    ("{} 修改了群设置", "{} changed the group settings"),
    ("{} 修改了群昵称", "{} changed their group nickname"),
    ("{} 撤回了一条消息", "{} recalled a message"),
    ("{} 解散了群组", "{} dissolved the group"),
    ("已在 {} 接听", "Answered on {}"),
    ("已在 {} 拒接", "Declined on {}"),
    (
        "此分机已在 {} 登录，本机已退出",
        "This extension signed in on {}; signed out here",
    ),
    (
        "此分机正在 {} 上通话，本机暂时不能拨打",
        "This extension is in a call on {}; you can't dial from here for now",
    ),
    (
        "这个分机最多同时在 {} 台 {} 设备上登录，请先在其他设备上退出",
        "This extension can be signed in on at most {} {} devices; sign out on another one first",
    ),
    (
        "这个分机最多同时登录 {} 台设备，请先在其他设备上退出",
        "This extension can be signed in on at most {} devices; sign out on another one first",
    ),
    (
        "这个分机不允许在 {} 上登录，请联系管理员",
        "This extension may not sign in on {}; contact the administrator",
    ),
];

/// The values in `s` if it has the shape of `template` (each `{}` at least one character).
fn fill(template: &str, s: &str) -> Option<Vec<String>> {
    let pieces: Vec<&str> = template.split("{}").collect();
    let mut rest = s.strip_prefix(pieces[0])?;
    let mut vals = Vec::new();
    for (i, p) in pieces.iter().enumerate().skip(1) {
        let at = if i == pieces.len() - 1 {
            if !rest.ends_with(p) {
                return None;
            }
            rest.len() - p.len()
        } else {
            rest.get(1..)?.find(p)? + 1
        };
        if at == 0 {
            return None;
        }
        vals.push(rest[..at].to_string());
        rest = &rest[at + p.len()..];
    }
    Some(vals)
}

#[test]
fn templates() {
    assert_eq!(
        fill("已在 {} 接听", "已在 HUAWEI Mate 60 接听"),
        Some(vec!["HUAWEI Mate 60".to_string()])
    );
    assert_eq!(
        fill(
            "这个分机最多同时在 {} 台 {} 设备上登录，请先在其他设备上退出",
            "这个分机最多同时在 2 台 Android 设备上登录，请先在其他设备上退出"
        ),
        Some(vec!["2".into(), "Android".into()])
    );
    assert_eq!(fill("已在 {} 接听", "对方挂断"), None);
}

/// Engine-originated phrases that reach the UI only as dynamic text. Listed here so the generator
/// collects them as keys; looked up through [`tr_dyn`].
#[allow(dead_code)]
const ENGINE_TEXT: &[&str] = &["呼叫失败", "对方挂断", "对方取消", "本端挂断", "已拒接"];

pub fn mode() -> u8 {
    MODE.load(Ordering::Relaxed)
}
pub fn set_mode(m: u8) {
    MODE.store(m, Ordering::Relaxed);
}

/// Resolve a stored preference ("auto"/"simp"/"trad"/"en") to a concrete language and apply it.
pub fn apply_pref(pref: &str) {
    set_mode(match pref {
        "simp" => SIMP,
        "trad" => TRAD,
        "en" => EN,
        _ => from_system(),
    });
}

fn from_system() -> u8 {
    let loc = std::env::var("LC_ALL")
        .or_else(|_| std::env::var("LC_MESSAGES"))
        .or_else(|_| std::env::var("LANG"))
        .unwrap_or_default()
        .to_lowercase();
    if loc.starts_with("en") {
        return EN;
    }
    if loc.starts_with("zh") {
        if loc.contains("hant") || loc.contains("tw") || loc.contains("hk") || loc.contains("mo") {
            return TRAD;
        }
        return SIMP;
    }
    SIMP
}

// ---- persisted preference ----
fn pref_path() -> std::path::PathBuf {
    crate::paths::sub("settings").join("lang")
}

/// The stored preference code, or "auto" if none saved yet.
pub fn load_pref() -> String {
    std::fs::read_to_string(pref_path())
        .map(|s| s.trim().to_string())
        .ok()
        .filter(|s| matches!(s.as_str(), "auto" | "simp" | "trad" | "en"))
        .unwrap_or_else(|| "auto".to_string())
}

pub fn save_pref(pref: &str) {
    let _ = std::fs::write(pref_path(), pref);
}

/// Load the saved preference and apply it. Call once at startup.
pub fn init() {
    let p = load_pref();
    apply_pref(&p);
}

/// The four selectable options as (code, native label) pairs for a settings picker.
pub fn options() -> [(&'static str, &'static str); 4] {
    [
        ("auto", "跟随系统"),
        ("simp", "简体中文"),
        ("trad", "繁體中文"),
        ("en", "English"),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn three_languages_and_dynamic_text() {
        set_mode(SIMP);
        assert_eq!(tr("挂断"), "挂断");
        assert_eq!(tr_dyn("呼叫失败 486"), "呼叫失败 486");

        set_mode(TRAD);
        assert_eq!(tr("挂断"), "掛斷");
        assert_eq!(tr_dyn("对方挂断"), "對方掛斷");
        assert_eq!(tr_dyn("呼叫失败 486"), "呼叫失敗 486");
        assert_eq!(tr_dyn("服务器存储已满"), "服務器存儲已滿"); // unknown server text: char conversion

        set_mode(EN);
        assert_eq!(tr("挂断"), "Hang up");
        assert_eq!(tr_dyn("呼叫失败 486"), "Call failed 486");
        assert_eq!(tr_dyn("对方取消"), "Caller canceled");
        assert_eq!(tr_dyn("HTTP 413"), "HTTP 413");
        set_mode(SIMP);
    }
}
