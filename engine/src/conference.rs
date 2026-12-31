//! Server-mixed conferences (Linefacet V26.12.300600+) and the minimum client version (V26.12.292000+).
//!
//! The server mixes the voice and composes the video grid, so a client keeps one ordinary call. Only the
//! server's own extensions can take part, never outside numbers. This module holds the header parsing
//! and texts; it stays dependency-free (the member-list JSON is parsed by the app, which has serde_json).

/// Content type of the member-list MESSAGE (server → client) and of control MESSAGEs (client → server).
pub const CONTENT_TYPE: &str = "application/vnd.linefacet.conference+json";

/// What the server offers (REGISTER 200 `X-LineFacet-Conference: video=1[;max=20]`).
#[derive(Debug, Clone, PartialEq)]
pub struct Caps {
    pub video: bool,
    /// Admin limit including the organiser; None = unlimited (the client must not invent one).
    pub max: Option<u32>,
}

/// The conference of the current or ringing call (`id=…;owner=…;members=a,b`).
#[derive(Debug, Clone, PartialEq)]
pub struct Info {
    pub id: String,
    pub owner: String,
    pub members: Vec<String>,
}

/// REGISTER refused because this client is below the server's minimum version.
#[derive(Debug, Clone, PartialEq)]
pub struct Upgrade {
    pub message: String,
    pub minimum: String,
    pub current: String,
    /// Only http/https; empty when the admin set no download address.
    pub url: String,
}

fn fields(header: &str) -> Vec<(String, String)> {
    header
        .split(';')
        .filter_map(|p| {
            let p = p.trim();
            if p.is_empty() {
                return None;
            }
            Some(match p.split_once('=') {
                Some((k, v)) => (k.trim().to_ascii_lowercase(), v.trim().to_string()),
                None => (p.to_ascii_lowercase(), String::new()),
            })
        })
        .collect()
}

fn get<'a>(f: &'a [(String, String)], k: &str) -> Option<&'a str> {
    f.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str())
}

/// A conference id / room: letters, digits, `.`, `_`, `-`.
pub fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// An extension: 2–8 digits. Mobile/landline numbers are refused (the server would answer 403 Extensions Only).
pub fn is_extension(s: &str) -> bool {
    (2..=8).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit())
}

pub fn parse_caps(header: Option<&str>) -> Option<Caps> {
    let h = header?.trim();
    if h.is_empty() {
        return None;
    }
    let f = fields(h);
    Some(Caps {
        video: get(&f, "video") != Some("0"),
        max: get(&f, "max")
            .and_then(|v| v.parse::<u32>().ok())
            .filter(|&n| n >= 2),
    })
}

pub fn parse_info(header: Option<&str>) -> Option<Info> {
    let f = fields(header?);
    let id = get(&f, "id")?.to_string();
    if !valid_id(&id) {
        return None;
    }
    Some(Info {
        id,
        owner: get(&f, "owner").unwrap_or("").to_string(),
        members: get(&f, "members")
            .unwrap_or("")
            .split(',')
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty())
            .collect(),
    })
}

/// Clean extension list (dedup, order kept, own number dropped). Err = user-facing reason.
pub fn extensions(numbers: &[String], own: &str) -> Result<Vec<String>, &'static str> {
    let mut out: Vec<String> = Vec::new();
    for n in numbers {
        let n: String = n
            .chars()
            .filter(|c| !c.is_whitespace() && *c != '-')
            .collect();
        if n.is_empty() {
            continue;
        }
        if !is_extension(&n) {
            return Err("只能邀请分机");
        }
        if n != own && !out.contains(&n) {
            out.push(n);
        }
    }
    if out.is_empty() {
        return Err("请至少选择一个其他分机");
    }
    Ok(out)
}

/// Control MESSAGE body. Numbers are validated extensions (digits), so they embed safely in JSON.
pub fn invite_body(numbers: &[String]) -> String {
    format!(
        "{{\"action\":\"invite\",\"numbers\":{}}}",
        json_list(numbers)
    )
}
pub fn mute_body(number: &str, on: bool) -> String {
    format!(
        "{{\"action\":\"mute\",\"numbers\":{},\"on\":{on}}}",
        json_list(&[number.to_string()])
    )
}
pub fn remove_body(number: &str) -> String {
    format!(
        "{{\"action\":\"remove\",\"numbers\":{}}}",
        json_list(&[number.to_string()])
    )
}
pub fn end_body() -> String {
    "{\"action\":\"end\"}".to_string()
}
fn json_list(numbers: &[String]) -> String {
    let items: Vec<String> = numbers
        .iter()
        .filter(|n| is_extension(n))
        .map(|n| format!("\"{n}\""))
        .collect();
    format!("[{}]", items.join(","))
}

/// User-facing text for a conference INVITE/MESSAGE failure (status code + reason phrase), or None.
pub fn failure(code: u16, reason: &str, warning: &str) -> Option<String> {
    let r = reason.trim().to_ascii_lowercase();
    let t = match (code, r.as_str()) {
        (403, x) if x.contains("extensions only") => "只能邀请分机",
        (403, x) if x.contains("not invited") => "您没有加入这场会议的权限",
        (403, x) if x.contains("owner only") => "只有主持人可以操作",
        (403, x) if x.contains("not in conference") => "您不在会议中",
        (404, x) if x.contains("conference ended") => "会议已结束",
        (486, x) if x.contains("conference full") => "会议人数已满",
        (486, x) if x.contains("busy here") => "请先结束当前通话",
        (400, _) => "会议操作格式不正确",
        (488, _) => {
            let w = warning.trim();
            // Warning: 399 host "text" -> text
            let text = w
                .split_once('"')
                .map(|(_, rest)| rest.trim_end_matches('"').to_string())
                .unwrap_or_default();
            return Some(if text.is_empty() {
                "媒体设置不能加入会议".to_string()
            } else {
                format!("媒体设置不能加入会议：{text}")
            });
        }
        _ => return None,
    };
    Some(t.to_string())
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// %XX → byte, then UTF-8 (invalid sequences become U+FFFD). Works on bytes, so it never splits a char.
/// Percent-decoded UTF-8 (for server texts in headers).
pub fn decode(s: &str) -> String {
    percent_decode(s)
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            if let (Some(h), Some(l)) = (
                b.get(i + 1).copied().and_then(hex),
                b.get(i + 2).copied().and_then(hex),
            ) {
                out.push(h << 4 | l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 403 `X-LineFacet-Upgrade: required;platform=desktop;minimum=…;current=…;url=…;message=…`.
/// Values are UTF-8 percent-encoded. None = the 403 is not about the version.
pub fn parse_upgrade(header: Option<&str>) -> Option<Upgrade> {
    let h = header?;
    let mut parts = h.split(';').map(str::trim);
    if !parts.next()?.eq_ignore_ascii_case("required") {
        return None;
    }
    let mut f: Vec<(String, String)> = Vec::new();
    for p in parts {
        if let Some((k, v)) = p.split_once('=') {
            f.push((k.trim().to_ascii_lowercase(), percent_decode(v.trim())));
        }
    }
    let url = get(&f, "url").unwrap_or("").to_string();
    let lower = url.to_ascii_lowercase();
    Some(Upgrade {
        message: get(&f, "message")
            .filter(|m| !m.is_empty())
            .unwrap_or("版本太低，请更新后再试")
            .to_string(),
        minimum: get(&f, "minimum").unwrap_or("").to_string(),
        current: get(&f, "current").unwrap_or("").to_string(),
        url: if lower.starts_with("https://") || lower.starts_with("http://") {
            url
        } else {
            String::new()
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn caps_and_info() {
        assert_eq!(parse_caps(None), None);
        assert_eq!(
            parse_caps(Some("video=1")),
            Some(Caps {
                video: true,
                max: None
            })
        );
        assert_eq!(
            parse_caps(Some("video=0;max=20")),
            Some(Caps {
                video: false,
                max: Some(20)
            })
        );
        let i = parse_info(Some("id=meet-1a2b3c4d;owner=1201;members=1201,1202,1203")).unwrap();
        assert_eq!(i.id, "meet-1a2b3c4d");
        assert_eq!(i.members, ["1201", "1202", "1203"]);
        assert_eq!(parse_info(Some("owner=1")), None);
        assert_eq!(parse_info(Some("id=bad id")), None);
    }

    #[test]
    fn extensions_only() {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            extensions(&v(&["1202", "1203", "1202", "1201"]), "1201").unwrap(),
            ["1202", "1203"]
        );
        assert_eq!(
            extensions(&v(&["13800138000"]), "1201"),
            Err("只能邀请分机")
        );
        assert!(extensions(&v(&["1201"]), "1201").is_err());
        assert_eq!(
            invite_body(&v(&["1205", "1206"])),
            r#"{"action":"invite","numbers":["1205","1206"]}"#
        );
        assert_eq!(
            mute_body("1202", false),
            r#"{"action":"mute","numbers":["1202"],"on":false}"#
        );
        assert_eq!(end_body(), r#"{"action":"end"}"#);
    }

    #[test]
    fn failures() {
        assert_eq!(failure(403, "Extensions Only", "").unwrap(), "只能邀请分机");
        assert_eq!(failure(404, "Conference Ended", "").unwrap(), "会议已结束");
        assert_eq!(failure(486, "Conference Full", "").unwrap(), "会议人数已满");
        assert_eq!(failure(486, "Busy Here", "").unwrap(), "请先结束当前通话");
        assert!(failure(488, "Not Acceptable", r#"399 srv "only Opus""#)
            .unwrap()
            .contains("only Opus"));
        assert_eq!(failure(403, "Forbidden", ""), None);
    }

    #[test]
    fn upgrade_header() {
        // "版本太低，请更新后再试" percent-encoded as UTF-8
        let msg = "%E7%89%88%E6%9C%AC%E5%A4%AA%E4%BD%8E%EF%BC%8C%E8%AF%B7%E6%9B%B4%E6%96%B0%E5%90%8E%E5%86%8D%E8%AF%95";
        let u = parse_upgrade(Some(&format!(
            "required;platform=desktop;minimum=0.7.0;current=0.6.0;url=https%3A%2F%2Fexample.com%2Fapp;message={msg}"
        )))
        .unwrap();
        assert_eq!(u.message, "版本太低，请更新后再试");
        assert_eq!(
            (u.minimum.as_str(), u.current.as_str(), u.url.as_str()),
            ("0.7.0", "0.6.0", "https://example.com/app")
        );
        assert_eq!(
            parse_upgrade(Some("required;url=javascript%3Ax"))
                .unwrap()
                .url,
            ""
        );
        assert_eq!(
            parse_upgrade(Some("required")).unwrap().message,
            "版本太低，请更新后再试"
        );
        assert_eq!(parse_upgrade(Some("optional")), None);
        assert_eq!(parse_upgrade(None), None);
    }
}
