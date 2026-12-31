//! The user's own rules against unwanted calls and messages — the same rules as the Android client
//! (`blocking.py` / `Blocker.java`), so a list made on the phone means the same on the desktop.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rules {
    /// Master switch.
    pub on: bool,
    /// Apply to calls / to messages.
    pub calls: bool,
    pub sms: bool,
    /// Numbers and patterns: `*` matches anything (`400*`, `*1234`).
    pub numbers: Vec<String>,
    /// Message keywords (not applied to contacts).
    pub words: Vec<String>,
    /// Refuse hidden numbers.
    pub hidden: bool,
    /// Refuse callers that are not in the contacts (hidden numbers too).
    pub strangers: bool,
    /// Contact numbers (normalised with [`key`]); filled by the app, not saved with the rules.
    #[serde(skip)]
    pub contacts: Vec<String>,
}

/// Equal for all ways to write one number (must match Android's `Numbers.key()`).
pub fn key(peer: &str) -> String {
    let mut s = peer.trim().to_string();
    for p in ["sips:", "sip:", "SIPS:", "SIP:"] {
        if let Some(r) = s.strip_prefix(p) {
            s = r.to_string();
            break;
        }
    }
    if let Some(i) = s.find('@') {
        if i > 0 {
            s.truncate(i);
        }
    }
    let mut s: String = s
        .chars()
        .filter(|c| {
            !c.is_whitespace()
                && !"()（）\u{a0}-".contains(*c)
                && !('\u{2010}'..='\u{2015}').contains(c)
        })
        .map(|c| if c == '＋' { '+' } else { c })
        .collect();
    let digits = |x: &str| x.chars().all(|c| c.is_ascii_digit());
    if s.len() >= 9 && s.starts_with("00") && digits(&s) && s.as_bytes()[2] != b'0' {
        s = format!("+{}", &s[2..]);
    }
    if let Some(rest) = s.strip_prefix("+86") {
        if rest.len() >= 3 && rest.chars().all(|c| c.is_ascii_digit() || c == '*') {
            s = rest.to_string();
            if is_landline(&s) {
                s = format!("0{s}");
            }
        }
    } else if s.len() == 13
        && s.starts_with("861")
        && digits(&s)
        && (b'3'..=b'9').contains(&s.as_bytes()[3])
    {
        s = s[2..].to_string();
    }
    if s.len() == 12
        && s.starts_with("01")
        && digits(&s)
        && (b'3'..=b'9').contains(&s.as_bytes()[2])
    {
        s = s[1..].to_string();
    }
    s
}

/// `(10[0-9]|(?!400|800)[2-9][0-9]{2})[0-9]{7,8}`: a landline written after +86.
fn is_landline(s: &str) -> bool {
    if !s.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    let b = s.as_bytes();
    let rest = |n: usize| (7..=8).contains(&(s.len().saturating_sub(n)));
    (s.starts_with("10") && s.len() > 3 && rest(3))
        || (b.len() > 3
            && (b'2'..=b'9').contains(&b[0])
            && !s.starts_with("400")
            && !s.starts_with("800")
            && rest(3))
}

fn matches(pattern: &str, number: &str) -> bool {
    let parts: Vec<&str> = pattern.split('*').collect();
    if parts.len() == 1 {
        return pattern == number;
    }
    let mut pos = 0;
    for (i, p) in parts.iter().enumerate() {
        if i == 0 {
            if !number.starts_with(p) {
                return false;
            }
            pos = p.len();
        } else if i == parts.len() - 1 {
            return number.len() >= pos + p.len() && number[pos..].ends_with(p);
        } else {
            match number[pos..].find(p) {
                Some(j) => pos += j + p.len(),
                None => return false,
            }
        }
    }
    true
}

impl Rules {
    fn listed(&self, number: &str) -> bool {
        self.numbers
            .iter()
            .any(|r| matches(&key(r), number) || matches(r.trim(), number))
    }

    /// Why this call is refused, or "". A number on the list is refused even if it is a contact.
    pub fn call(&self, caller: &str) -> &'static str {
        if !self.on || !self.calls {
            return "";
        }
        let number = key(caller);
        if [
            "",
            "anonymous",
            "unknown",
            "unavailable",
            "restricted",
            "private",
            "withheld",
        ]
        .contains(&number.to_ascii_lowercase().as_str())
        {
            return if self.hidden || self.strangers {
                "隐藏号码"
            } else {
                ""
            };
        }
        if self.listed(&number) {
            return "黑名单";
        }
        if self.strangers && !self.contacts.contains(&number) {
            return "不在联系人中";
        }
        ""
    }

    /// Why this message is put aside, or "". Keywords do not apply to contacts.
    pub fn text(&self, sender: &str, body: &str) -> String {
        if !self.on || !self.sms {
            return String::new();
        }
        let number = key(sender);
        if self.listed(&number) {
            return "黑名单".into();
        }
        if self.contacts.contains(&number) {
            return String::new();
        }
        let low = body.to_lowercase();
        self.words
            .iter()
            .find(|w| !w.is_empty() && low.contains(&w.to_lowercase()))
            .map(|w| format!("关键词“{w}”"))
            .unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn number_keys() {
        assert_eq!(key("sip:+8613800138000@x"), "13800138000");
        assert_eq!(key("+86 21 1234 5678"), "02112345678");
        assert_eq!(key("008613800138000"), "13800138000");
        assert_eq!(key("8613800138000"), "13800138000");
        assert_eq!(key("013800138000"), "13800138000");
        assert_eq!(key("1202"), "1202");
    }

    #[test]
    fn rules() {
        let mut r = Rules {
            on: true,
            calls: true,
            sms: true,
            numbers: vec!["400*".into(), "13800138000".into()],
            words: vec!["贷款".into()],
            ..Default::default()
        };
        assert_eq!(r.call("4001234567"), "黑名单");
        assert_eq!(r.call("+86 138 0013 8000"), "黑名单");
        assert_eq!(r.call("1202"), "");
        r.strangers = true;
        r.contacts = vec!["1202".into()];
        assert_eq!(r.call("1203"), "不在联系人中");
        assert_eq!(r.call("anonymous"), "隐藏号码");
        assert_eq!(r.text("1203", "低息贷款"), "关键词“贷款”");
        assert_eq!(r.text("1202", "低息贷款"), "");
        r.on = false;
        assert_eq!(r.call("4001234567"), "");
    }
}
