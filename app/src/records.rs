//! What the desktop client remembers between runs, like the phone does: the sign-in fields (never the
//! password), the call log, text conversations and contacts. JSON files in the per-user data directory
//! (see paths.rs); lists are capped so the files stay small.

use serde_json::{json, Value};
use std::path::PathBuf;

const MAX_CALLS: usize = 500;
const MAX_MESSAGES: usize = 3000;

/// Calls, messages and contacts belong to one extension: each has a folder of its own (profiles/<user@server>),
/// so signing in with another extension shows none of the first one's records (and uploads none of its contacts).
const PER_EXTENSION: [&str; 3] = ["calls.json", "messages.json", "contacts.json"];
static PROFILE: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

fn path(name: &str) -> PathBuf {
    let p = PROFILE.lock().unwrap();
    if !p.is_empty() && PER_EXTENSION.contains(&name) {
        return crate::paths::data_dir()
            .join("profiles")
            .join(&*p)
            .join(name);
    }
    crate::paths::data_dir().join(name)
}

/// The extension whose records are in use now ("" before the first sign-in).
pub fn current_profile() -> String {
    PROFILE.lock().unwrap().clone()
}

/// The folder name for an extension ("1201@pbx.example.com").
pub fn profile_key(account: &str) -> String {
    account
        .trim()
        .to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "@._-".contains(c) {
                c
            } else {
                '_'
            }
        })
        .take(120)
        .collect()
}

/// Switches to this extension's records; true when it is another one than before (reload them then). The records
/// from before versions with profiles belong to the first extension that signs in here.
pub fn use_profile(account: &str) -> bool {
    let key = profile_key(account);
    if key.is_empty() || key.starts_with('@') || *PROFILE.lock().unwrap() == key {
        return false;
    }
    let root = crate::paths::data_dir();
    let dir = root.join("profiles").join(&key);
    let _ = std::fs::create_dir_all(&dir);
    let owner = root.join("profiles").join("legacy_owner.txt");
    if !owner.exists() {
        let _ = std::fs::write(&owner, &key);
        for f in PER_EXTENSION {
            if root.join(f).is_file() && !dir.join(f).exists() {
                let _ = std::fs::rename(root.join(f), dir.join(f));
            }
        }
    }
    *PROFILE.lock().unwrap() = key;
    true
}

fn read(name: &str) -> Value {
    std::fs::read_to_string(path(name))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null)
}

/// Write via a temporary file and rename, so a crash never leaves half a file.
fn write(name: &str, v: &Value) {
    let p = path(name);
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let tmp = p.with_extension("tmp");
    if std::fs::write(&tmp, v.to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
}
fn b(v: &Value, k: &str) -> bool {
    v.get(k).and_then(|x| x.as_bool()).unwrap_or(false)
}
fn n(v: &Value, k: &str) -> u64 {
    v.get(k).and_then(|x| x.as_u64()).unwrap_or(0)
}

pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

// ---------------------------------------------------------------- account (no password)

#[derive(Clone, Default, PartialEq, Debug)]
pub struct Account {
    pub user: String,
    pub domain: String,
    /// Server address (IP or domain) and SIP port, kept apart like on the phone.
    pub host: String,
    pub port: String,
    pub secure: bool,
    pub record: bool,
    /// "记住密码": the password, encrypted with vault.rs (never in plain text).
    pub remember: bool,
    pub pass_sealed: String,
}

pub fn load_account() -> Option<Account> {
    let v = read("account.json");
    if !v.is_object() {
        return None;
    }
    let (mut host, mut port) = (s(&v, "host"), s(&v, "port"));
    if host.is_empty() {
        // 0.8 and older: one "server" field with host:port
        let old = s(&v, "server");
        match old.rsplit_once(':') {
            Some((h, p)) if p.chars().all(|c| c.is_ascii_digit()) && !h.contains(':') => {
                host = h.to_string();
                port = p.to_string();
            }
            _ => host = old,
        }
    }
    Some(Account {
        user: s(&v, "user"),
        domain: s(&v, "domain"),
        host,
        port,
        secure: b(&v, "secure"),
        record: b(&v, "record"),
        remember: b(&v, "remember"),
        pass_sealed: s(&v, "pass"),
    })
}

pub fn save_account(a: &Account) {
    write(
        "account.json",
        &json!({"user": a.user, "domain": a.domain, "host": a.host, "port": a.port,
                "secure": a.secure, "record": a.record, "remember": a.remember,
                "pass": if a.remember { a.pass_sealed.as_str() } else { "" }}),
    );
}

// ---------------------------------------------------------------- call log

#[derive(Clone, Debug, PartialEq)]
pub struct CallRec {
    pub peer: String,
    pub incoming: bool,
    pub video: bool,
    pub at: u64,   // unix seconds when it started ringing / was dialled
    pub secs: u64, // talk time; 0 = not answered
    pub outcome: String,
    pub conference: String, // conference id, for "回到会议"
    /// Answered or declined on another device of this extension: not a missed call.
    pub elsewhere: bool,
}

impl CallRec {
    pub fn missed(&self) -> bool {
        self.incoming && self.secs == 0 && !self.elsewhere
    }
}

pub fn load_calls() -> Vec<CallRec> {
    read("calls.json")
        .as_array()
        .map(|a| {
            a.iter()
                .map(|v| CallRec {
                    peer: s(v, "peer"),
                    incoming: b(v, "incoming"),
                    video: b(v, "video"),
                    at: n(v, "at"),
                    secs: n(v, "secs"),
                    outcome: s(v, "outcome"),
                    conference: s(v, "conference"),
                    elsewhere: b(v, "elsewhere"),
                })
                .filter(|c| !c.peer.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

pub fn save_calls(c: &mut Vec<CallRec>) {
    if c.len() > MAX_CALLS {
        let drop = c.len() - MAX_CALLS;
        c.drain(..drop);
    }
    let arr: Vec<Value> = c
        .iter()
        .map(|r| json!({"peer": r.peer, "incoming": r.incoming, "video": r.video, "at": r.at, "secs": r.secs,
                        "outcome": r.outcome, "conference": r.conference, "elsewhere": r.elsewhere}))
        .collect();
    write("calls.json", &Value::Array(arr));
}

// ---------------------------------------------------------------- messages

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Msg {
    pub peer: String,
    pub me: bool,
    pub at: u64,
    pub text: String,
    /// A file message: (id, name, kind, size). The id is the server's file id.
    pub file: Option<(String, String, String, u64)>,
    pub read: bool,
    /// Our own message: the app's id while it is on its way, "" once settled.
    pub tag: String,
    /// 0 = delivered (or received), 1 = sending, 2 = not delivered (red, can be resent),
    /// 3 = no answer from the server: kept and sent again by itself (same Call-ID).
    pub state: u8,
    /// In a group (`peer` is "group:<id>"): who wrote it, whether it mentions us, whether it is a change
    /// (member added, renamed…) shown as a grey line, the message id shared by all members, and why it did
    /// not reach everybody.
    pub from: String,
    pub mention: bool,
    pub event: bool,
    pub mid: String,
    pub note: String,
    /// In a group: the server's sequence number (0 = not accepted yet), the quoted message ("name：text"),
    /// recalled (the content is gone, "已撤回" shows).
    pub seq: u64,
    pub reply: String,
    pub recalled: bool,
    /// The attachment is a voice message (`"voice": true`).
    pub voice: bool,
    /// Ours, to an extension: the other side has read it (its read receipt named our `mid`).
    pub seen: bool,
    /// Theirs: the server has been told that we read it (op read).
    pub receipt: bool,
    /// Ours: the Call-ID it went out with (sent again with the same one), the server's state
    /// (sent / waiting / delivered / read, "" = not reported) and whether the other side reports reads.
    pub cid: String,
    pub sstate: String,
    pub srv_receipt: bool,
}

pub fn load_messages() -> Vec<Msg> {
    read("messages.json")
        .as_array()
        .map(|a| {
            a.iter()
                .map(|v| Msg {
                    peer: s(v, "peer"),
                    me: b(v, "me"),
                    at: n(v, "at"),
                    text: s(v, "text"),
                    file: v
                        .get("file")
                        .filter(|f| f.is_object())
                        .map(|f| (s(f, "id"), s(f, "name"), s(f, "kind"), n(f, "size"))),
                    read: v.get("read").and_then(|x| x.as_bool()).unwrap_or(true),
                    from: s(v, "from"),
                    mention: b(v, "mention"),
                    event: b(v, "event"),
                    mid: s(v, "mid"),
                    note: s(v, "note"),
                    seq: n(v, "seq"),
                    reply: s(v, "reply"),
                    recalled: b(v, "recalled"),
                    voice: b(v, "voice"),
                    tag: s(v, "tag"),
                    seen: b(v, "seen"),
                    receipt: b(v, "receipt"),
                    cid: s(v, "cid"),
                    sstate: s(v, "sstate"),
                    srv_receipt: b(v, "srv_receipt"),
                    // 3 = the server never answered: sent again with its Call-ID; one still "sending" when the app
                    // closed never got its answer either and goes again too
                    state: match (n(v, "state"), s(v, "cid").is_empty()) {
                        (0, _) => 0,
                        (1 | 3, false) => 3,
                        _ => 2,
                    },
                })
                .filter(|m| !m.peer.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

pub fn save_messages(m: &mut Vec<Msg>) {
    if m.len() > MAX_MESSAGES {
        let drop = m.len() - MAX_MESSAGES;
        m.drain(..drop);
    }
    let arr: Vec<Value> = m
        .iter()
        .map(|x| {
            let file = x
                .file
                .as_ref()
                .map(|(id, name, kind, size)| json!({"id": id, "name": name, "kind": kind, "size": size}))
                .unwrap_or(Value::Null);
            json!({"peer": x.peer, "me": x.me, "at": x.at, "text": x.text, "file": file, "read": x.read, "state": x.state,
                   "from": x.from, "mention": x.mention, "event": x.event, "mid": x.mid, "note": x.note,
                   "seq": x.seq, "reply": x.reply, "recalled": x.recalled, "voice": x.voice,
                   "seen": x.seen, "receipt": x.receipt, "tag": String::new(),
                   "cid": x.cid, "sstate": x.sstate, "srv_receipt": x.srv_receipt})
        })
        .collect();
    write("messages.json", &Value::Array(arr));
}

// ---------------------------------------------------------------- contacts

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Contact {
    pub name: String,
    pub numbers: Vec<String>,
    pub company: String,
    pub note: String,
    /// The rest of the phone's contact details.
    pub title: String,
    pub email: String,
    pub address: String,
    pub blog: String,
    pub birthday: String,
    /// Own ringtone and waiting tone ("" = the general setting), like on the phone.
    pub ring: String,
    pub wait: String,
    /// Picture file in data/avatars ("" = the first letter of the name).
    pub photo: String,
    /// 分组, as on the other devices (contacts sync).
    pub group: String,
    /// The picture as the small JPEG in Base64 the devices share, and the file it was made from.
    pub avatar_b64: String,
    pub avatar_of: String,
}

pub fn load_contacts() -> Vec<Contact> {
    read("contacts.json")
        .as_array()
        .map(|a| {
            a.iter()
                .map(|v| Contact {
                    name: s(v, "name"),
                    numbers: v
                        .get("numbers")
                        .and_then(|x| x.as_array())
                        .map(|a| {
                            a.iter()
                                .filter_map(|n| n.as_str().map(str::to_string))
                                .collect()
                        })
                        .unwrap_or_default(),
                    company: s(v, "company"),
                    note: s(v, "note"),
                    title: s(v, "title"),
                    email: s(v, "email"),
                    address: s(v, "address"),
                    blog: s(v, "blog"),
                    birthday: s(v, "birthday"),
                    ring: s(v, "ring"),
                    wait: s(v, "wait"),
                    photo: s(v, "photo"),
                    group: s(v, "group"),
                    avatar_b64: s(v, "avatar_b64"),
                    avatar_of: s(v, "avatar_of"),
                })
                .filter(|c| !c.name.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

pub fn save_contacts(c: &[Contact]) {
    let arr: Vec<Value> = c
        .iter()
        .map(|x| {
            json!({"name": x.name, "numbers": x.numbers, "company": x.company, "note": x.note,
                       "title": x.title, "email": x.email, "address": x.address, "blog": x.blog,
                       "birthday": x.birthday, "ring": x.ring, "wait": x.wait, "photo": x.photo,
                       "group": x.group, "avatar_b64": x.avatar_b64, "avatar_of": x.avatar_of})
        })
        .collect();
    write("contacts.json", &Value::Array(arr));
}

/// "20261230153000" in local time, for recording file names.
pub fn stamp(at: u64) -> String {
    let off = local_offset();
    let t = at as i64 + off;
    let (y, m, d) = civil(t.div_euclid(86_400));
    let s = t.rem_euclid(86_400);
    format!(
        "{y:04}{m:02}{d:02}{:02}{:02}{:02}",
        s / 3600,
        s % 3600 / 60,
        s % 60
    )
}

/// "12:05" today, "昨天 12:05", "12/28 12:05" this year, "2025/12/28" otherwise (local time).
pub fn when(at: u64, now: u64, yesterday: &str) -> String {
    let off = local_offset();
    let day = |t: u64| (t as i64 + off).div_euclid(86_400);
    let (d, today) = (day(at), day(now));
    let secs = (at as i64 + off).rem_euclid(86_400);
    let hm = format!("{:02}:{:02}", secs / 3600, secs % 3600 / 60);
    let (y, m, dd) = civil(d);
    let (ty, _, _) = civil(today);
    if d == today {
        hm
    } else if d == today - 1 {
        format!("{yesterday} {hm}")
    } else if y == ty {
        format!("{m}/{dd} {hm}")
    } else {
        format!("{y}/{m}/{dd}")
    }
}

/// Days since 1970-01-01 → (year, month, day), proleptic Gregorian.
fn civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Local UTC offset in seconds. Windows/Linux without a time crate: LINEFACET_TZ_OFFSET or the TZ-derived
/// offset from `date +%z` on Unix; China Standard Time (+8) as the fallback the users mostly live in.
fn local_offset() -> i64 {
    static OFF: std::sync::OnceLock<i64> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| {
        if let Some(v) = std::env::var("LINEFACET_TZ_OFFSET")
            .ok()
            .and_then(|v| v.parse::<i64>().ok())
        {
            return v;
        }
        #[cfg(unix)]
        if let Ok(o) = std::process::Command::new("date").arg("+%z").output() {
            let t = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if t.len() == 5 {
                let sign = if t.starts_with('-') { -1 } else { 1 };
                if let (Ok(h), Ok(m)) = (t[1..3].parse::<i64>(), t[3..5].parse::<i64>()) {
                    return sign * (h * 3600 + m * 60);
                }
            }
        }
        #[cfg(windows)]
        if let Some(o) = windows_offset() {
            return o;
        }
        8 * 3600
    })
}

/// Windows: `tzutil /g` names the zone but not the bias; PowerShell gives the current offset in minutes.
#[cfg(windows)]
fn windows_offset() -> Option<i64> {
    use std::os::windows::process::CommandExt;
    const NO_WINDOW: u32 = 0x0800_0000; // CREATE_NO_WINDOW: no console flash from the GUI app
    let o = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-Command",
            "[int][TimeZoneInfo]::Local.GetUtcOffset([DateTime]::Now).TotalMinutes",
        ])
        .creation_flags(NO_WINDOW)
        .output()
        .ok()?;
    String::from_utf8_lossy(&o.stdout)
        .trim()
        .parse::<i64>()
        .ok()
        .map(|m| m * 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates() {
        assert_eq!(civil(0), (1970, 1, 1));
        assert_eq!(civil(20_819), (2027, 1, 1));
        std::env::set_var("LINEFACET_TZ_OFFSET", "28800");
        let now = 1_798_646_400; // 2026-12-31 00:00 +08:00
        assert_eq!(
            when(now + 3600 * 9 + 60 * 5, now + 3600 * 10, "昨天"),
            "09:05"
        );
        assert_eq!(when(now - 3600, now + 3600 * 10, "昨天"), "昨天 23:00");
        assert_eq!(when(now - 86_400 * 3, now, "昨天"), "12/28 00:00");
        assert_eq!(when(now - 86_400 * 400, now, "昨天"), "2025/11/26");
    }

    #[test]
    fn round_trip() {
        let t = std::env::temp_dir().join(format!("lf-rec-{}", std::process::id()));
        std::env::set_var("XDG_DATA_HOME", &t);
        std::env::set_var("APPDATA", &t);
        let mut calls = vec![CallRec {
            peer: "1202".into(),
            incoming: true,
            video: false,
            at: 5,
            secs: 0,
            outcome: "x".into(),
            conference: String::new(),
            elsewhere: true,
        }];
        save_calls(&mut calls);
        assert_eq!(load_calls(), calls);
        assert!(
            !calls[0].missed(),
            "answered on another device is not missed"
        );
        calls[0].elsewhere = false;
        assert!(calls[0].missed());
        let mut msgs = vec![Msg {
            peer: "1202".into(),
            me: false,
            at: 1,
            text: "hi".into(),
            file: Some(("f1".into(), "a.jpg".into(), "image".into(), 9)),
            read: false,
            ..Default::default()
        }];
        save_messages(&mut msgs);
        assert_eq!(load_messages(), msgs);
        let c = vec![Contact {
            name: "张三".into(),
            numbers: vec!["1202".into()],
            ..Default::default()
        }];
        save_contacts(&c);
        assert_eq!(load_contacts(), c);
        let a = Account {
            user: "1201".into(),
            host: "h".into(),
            port: "5060".into(),
            ..Default::default()
        };
        save_account(&a);
        assert_eq!(load_account(), Some(a));
        let _ = std::fs::remove_dir_all(&t);
    }
}
