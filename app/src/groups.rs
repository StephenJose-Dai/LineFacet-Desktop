//! Group messages between SIP extensions, managed by the server (server doc 群组短信, V26.12.311200; client
//! notes in docs/群组短信-客户端实现.md).
//!
//! - REGISTER carries `X-LineFacet-Groups: 1`; the 200 answers `X-LineFacet-Groups: v=1;text=5000;recall=2;create=all`.
//!   No such header: every group button is hidden. `create=admin`: no "新建群组".
//! - Every action is a MESSAGE to `sip:groups@server` with a JSON body `{"op":…}`; the 200 carries
//!   `{"ok":true,…}`, a failure `{"error":…}`.
//! - Messages arrive from `sip:group-<id>@server`; duplicates are dropped by group + seq. The device that sent a
//!   message does not get it back (the answer to `send` carries its seq, id and time).
//! - After signing in: `list`, then `history after` the last seq we have, while `more`; a gap in the seqs not
//!   filled within 3 s is fetched the same way.

use serde_json::{json, Value};

pub const PREFIX: &str = "group:";

/// What the server allows, from `X-LineFacet-Groups` in the REGISTER 200.
#[derive(Clone, Debug, PartialEq)]
pub struct Caps {
    pub text: usize,
    /// minutes in which a member may recall their own message
    pub recall: i64,
    /// `create=all`: every extension may create groups (`admin`: only the server's administrators)
    pub create_all: bool,
}

pub fn caps(h: Option<&str>) -> Option<Caps> {
    let h = h?.trim();
    if h.is_empty() {
        return None;
    }
    let mut c = Caps {
        text: 5000,
        recall: 2,
        create_all: true,
    };
    for part in h.split(';') {
        let Some((k, v)) = part.split_once('=') else {
            continue;
        };
        let (k, v) = (k.trim().to_ascii_lowercase(), v.trim());
        match k.as_str() {
            "text" => c.text = v.parse().unwrap_or(c.text).max(1),
            "recall" => c.recall = v.parse().unwrap_or(c.recall),
            "create" => c.create_all = !v.eq_ignore_ascii_case("admin"),
            _ => {}
        }
    }
    Some(c)
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Member {
    pub number: String,
    /// the group nickname this member chose
    pub name: String,
    /// unix time; -1 = until lifted; 0 = may speak
    pub muted_until: i64,
}

/// One group as the server described it, plus how far we have its messages.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Group {
    pub id: String,
    pub name: String,
    pub owner: String,
    pub admins: Vec<String>,
    pub dissolved: bool,
    pub rev: i64,
    pub seq: u64,
    pub notice: String,
    pub mute_all: bool,
    /// `invite=admins`: only owner and administrators may add members
    pub invite_admins: bool,
    /// new members see the messages from before they joined
    pub history: bool,
    pub members: Vec<Member>,
    /// `me` was in the information: we are a member
    pub member: bool,
    pub quiet: bool,
    pub first: u64,
    /// read up to this seq (on any of our devices)
    pub read: u64,
    /// the last seq we have here
    pub last_seq: u64,
}

fn s(v: &Value, k: &str) -> String {
    match v.get(k) {
        Some(Value::String(x)) => x.clone(),
        Some(Value::Number(n)) => n.to_string(),
        _ => String::new(),
    }
}

fn u(v: &Value, k: &str) -> u64 {
    v.get(k).and_then(|x| x.as_u64()).unwrap_or(0)
}

pub fn valid_id(id: &str) -> bool {
    id.len() > 6
        && id.len() <= 64
        && id.starts_with("group-")
        && id[6..]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

impl Group {
    /// From the server's group object (`create`, `info`, `list` and most changes return one).
    pub fn from_info(v: &Value) -> Option<Group> {
        let id = s(v, "id");
        if !valid_id(&id) {
            return None;
        }
        let me = v.get("me").filter(|m| m.is_object());
        let members = v
            .get("members")
            .and_then(|m| m.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|m| {
                        let number = s(m, "number");
                        (!number.is_empty()).then(|| Member {
                            number,
                            name: s(m, "name"),
                            muted_until: m.get("muted_until").and_then(|x| x.as_i64()).unwrap_or(0),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(Group {
            id,
            name: s(v, "name"),
            owner: s(v, "owner"),
            admins: v
                .get("admins")
                .and_then(|a| a.as_array())
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default(),
            dissolved: s(v, "state") == "dissolved",
            rev: v.get("rev").and_then(|x| x.as_i64()).unwrap_or(0),
            seq: u(v, "seq"),
            notice: v
                .get("notice")
                .map(|n| {
                    if n.is_string() {
                        n.as_str().unwrap_or("").to_string()
                    } else {
                        s(n, "text")
                    }
                })
                .unwrap_or_default(),
            mute_all: v.get("mute_all").and_then(|x| x.as_bool()).unwrap_or(false),
            invite_admins: s(v, "invite") == "admins",
            history: v.get("history").and_then(|x| x.as_bool()).unwrap_or(false),
            members,
            member: me.is_some() && s(v, "state") != "dissolved",
            quiet: me
                .and_then(|m| m.get("quiet"))
                .and_then(|x| x.as_bool())
                .unwrap_or(false),
            first: me.map(|m| u(m, "first")).unwrap_or(0),
            read: me.map(|m| u(m, "read")).unwrap_or(0),
            last_seq: 0,
        })
    }

    /// Newer information replaces older (a smaller rev is older); how far we read stays.
    pub fn merge(&mut self, new: Group) -> bool {
        if new.rev < self.rev {
            return false;
        }
        let last = self.last_seq;
        *self = new;
        self.last_seq = last;
        true
    }

    pub fn active(&self) -> bool {
        self.member && !self.dissolved
    }

    pub fn title(&self) -> String {
        if self.name.trim().is_empty() {
            crate::i18n::tr("群聊")
        } else {
            self.name.clone()
        }
    }

    pub fn is_owner(&self, n: &str) -> bool {
        self.owner == n
    }

    pub fn is_admin(&self, n: &str) -> bool {
        self.owner == n || self.admins.iter().any(|a| a == n)
    }

    pub fn nick(&self, n: &str) -> String {
        self.members
            .iter()
            .find(|m| m.number == n)
            .map(|m| m.name.clone())
            .unwrap_or_default()
    }

    pub fn muted_until(&self, n: &str) -> i64 {
        self.members
            .iter()
            .find(|m| m.number == n)
            .map(|m| m.muted_until)
            .unwrap_or(0)
    }

    pub fn is_muted(&self, n: &str, now: u64) -> bool {
        let t = self.muted_until(n);
        t == -1 || t > now as i64
    }

    /// Why `n` cannot write now ("" = may write).
    pub fn silenced(&self, n: &str, now: u64) -> String {
        use crate::i18n::tr;
        if self.is_admin(n) {
            return String::new();
        }
        if self.mute_all {
            return tr("全员禁言中，只有群主和管理员可以发言");
        }
        match self.muted_until(n) {
            -1 => tr("你已被禁言"),
            t if t > now as i64 => format!(
                "{}{}",
                tr("你已被禁言，解除时间："),
                crate::records::when(t as u64, now, &tr("昨天"))
            ),
            _ => String::new(),
        }
    }

    pub fn may_invite(&self, n: &str) -> bool {
        self.active() && (!self.invite_admins || self.is_admin(n))
    }
}

// ---------------------------------------------------------------- actions

/// The body of an action: `{"op":…, params…}`.
pub fn request(op: &str, params: Value) -> String {
    let mut v = match params {
        Value::Object(m) => Value::Object(m),
        _ => json!({}),
    };
    v["op"] = json!(op);
    v.to_string()
}

/// Sent with every `send`: the server keeps one message per client_id, so sending again after no answer
/// does not make a second copy.
pub fn client_id() -> String {
    let mut b = [0u8; 16];
    let _ = getrandom::getrandom(&mut b);
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// The answer to an action: the JSON, or a readable reason.
pub fn answer(code: u16, body: &str) -> Result<Value, String> {
    let v: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    let ok = v.get("ok").and_then(|x| x.as_bool()).unwrap_or(true);
    if (200..300).contains(&code) && ok && v.get("error").is_none() {
        return Ok(if v.is_object() { v } else { json!({}) });
    }
    let e = s(&v, "error");
    Err(if e.is_empty() {
        match code {
            408 => crate::i18n::tr("服务器没有应答，请稍后再试"),
            415 => error_text("Groups Disabled"),
            _ => format!("{}{code}", crate::i18n::tr("群组操作失败：SIP ")),
        }
    } else {
        error_text(&e)
    })
}

pub fn error_text(e: &str) -> String {
    use crate::i18n::tr;
    if let Some(rest) = e.strip_prefix("Extensions Only") {
        let rest = rest.trim_start_matches([':', ' ']);
        return if rest.is_empty() {
            tr("只有分机能加入群组")
        } else {
            format!("{}{rest}", tr("这些号码不是分机，不能加入群组："))
        };
    }
    let t = match e {
        "Not A Member" => "你已不在这个群组中",
        "Administrators Only" => "只有群主和管理员可以这样做",
        "Owner Only" => "只有群主可以这样做",
        "Muted" => "你已被禁言",
        "Too Late" => "已超过可以撤回的时间",
        "Group Not Found" => "没有这个群组",
        "File Not Found" => "文件不存在",
        "Message Not Found" => "消息不存在",
        "Group Dissolved" => "群组已解散，只能查看",
        "Text Too Long" => "消息太长",
        "Group Full" => "群组人数已满",
        "Groups Disabled" => "服务端没有开启群组功能",
        other => return other.to_string(),
    };
    tr(t)
}

// ---------------------------------------------------------------- messages

/// One group message: received, or from `history`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Incoming {
    pub group: String,
    pub group_name: String,
    pub seq: u64,
    pub id: String,
    pub from: String,
    pub name: String,
    pub time: u64,
    /// text, file or event
    pub kind: String,
    pub text: String,
    pub mentions: Vec<String>,
    pub all: bool,
    /// quoted message: (seq, from, name, text)
    pub reply: Option<(u64, String, String, String)>,
    /// (id, name, kind, size)
    pub file: Option<(String, String, String, u64)>,
    pub voice: bool,
    pub quiet: bool,
    pub recalled: bool,
    pub event: String,
    pub event_members: Vec<String>,
    pub event_seq: u64,
    pub info: Option<Value>,
}

pub fn parse_value(v: &Value) -> Option<Incoming> {
    let group = s(v, "group");
    let kind = s(v, "kind");
    if !valid_id(&group) || !["text", "file", "event"].contains(&kind.as_str()) {
        return None;
    }
    let ev = v.get("event").filter(|e| e.is_object());
    if kind == "event" && ev.is_none() {
        return None;
    }
    let list = |x: Option<&Value>| -> Vec<String> {
        x.and_then(|a| a.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|m| match m {
                        Value::String(t) => Some(t.clone()),
                        Value::Number(n) => Some(n.to_string()),
                        _ => None,
                    })
                    .take(500)
                    .collect()
            })
            .unwrap_or_default()
    };
    let f = v.get("file").filter(|f| f.is_object());
    Some(Incoming {
        group,
        group_name: s(v, "group_name"),
        seq: u(v, "seq"),
        id: s(v, "id"),
        from: s(v, "from"),
        name: s(v, "name"),
        time: u(v, "time"),
        kind,
        text: s(v, "text"),
        mentions: list(v.get("mentions")),
        all: v.get("all").and_then(|x| x.as_bool()).unwrap_or(false),
        reply: v
            .get("reply")
            .filter(|r| r.is_object())
            .map(|r| (u(r, "seq"), s(r, "from"), s(r, "name"), s(r, "text"))),
        file: f.map(|f| (s(f, "id"), s(f, "name"), s(f, "kind"), u(f, "size"))),
        voice: f
            .and_then(|f| f.get("voice"))
            .and_then(|x| x.as_bool())
            .unwrap_or(false),
        quiet: v.get("quiet").and_then(|x| x.as_bool()).unwrap_or(false),
        recalled: v.get("recalled").and_then(|x| x.as_bool()).unwrap_or(false),
        event: ev.map(|e| s(e, "type")).unwrap_or_default(),
        event_members: list(ev.and_then(|e| e.get("members"))),
        event_seq: ev.map(|e| u(e, "seq")).unwrap_or(0),
        info: v.get("info").filter(|i| i.is_object()).cloned(),
    })
}

pub fn parse(body: &str) -> Option<Incoming> {
    parse_value(&serde_json::from_str(body).ok()?)
}

impl Incoming {
    pub fn mentions(&self, me: &str) -> bool {
        self.all || self.mentions.iter().any(|m| m == me)
    }
}

/// The grey line for a change; "" for a type this version does not know (only the information is used).
pub fn event_text(m: &Incoming, label: impl Fn(&str) -> String) -> String {
    use crate::i18n::tr;
    let by = label(&m.from);
    let by = if by.is_empty() { tr("群主") } else { by };
    let who = if m.event_members.is_empty() {
        by.clone()
    } else {
        m.event_members
            .iter()
            .map(|n| label(n))
            .collect::<Vec<_>>()
            .join("、")
    };
    let name = m
        .info
        .as_ref()
        .map(|i| s(i, "name"))
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| m.group_name.clone());
    match m.event.as_str() {
        "created" => format!("{by}{}", tr(" 创建了群组")),
        "renamed" => format!("{by}{}{name}”", tr(" 把群名改为“")),
        "notice" => format!("{by}{}", tr(" 更新了群公告")),
        "added" => format!("{by}{}{who}{}", tr(" 邀请 "), tr(" 加入了群组")),
        "removed" => format!("{by}{}{who}{}", tr(" 把 "), tr(" 移出了群组")),
        "left" => format!("{who}{}", tr(" 退出了群组")),
        "owner" => format!("{who}{}", tr(" 成为群主")),
        "admin" => format!("{who}{}", tr(" 成为管理员")),
        "admin_ended" => format!("{who}{}", tr(" 不再是管理员")),
        "muted" => format!("{who}{}", tr(" 被禁言")),
        "mute_ended" => format!("{who}{}", tr(" 被解除禁言")),
        "mute_all" => format!("{by}{}", tr(" 开启了全员禁言")),
        "mute_all_ended" => format!("{by}{}", tr(" 解除了全员禁言")),
        "settings" => format!("{by}{}", tr(" 修改了群设置")),
        "nick" => format!("{who}{}", tr(" 修改了群昵称")),
        "recalled" => format!("{by}{}", tr(" 撤回了一条消息")),
        "dissolved" => format!("{by}{}", tr(" 解散了群组")),
        _ => String::new(),
    }
}

/// Extensions only: outside numbers cannot be in a group (the server refuses them too).
pub fn extension(n: &str) -> bool {
    !n.is_empty() && n.len() <= 7 && n.chars().all(|c| c.is_ascii_digit())
}

/// Typed numbers (commas, spaces…), each once.
pub fn split_numbers(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for n in text.split([',', '，', '、', ';', '；', ' ', '\n']) {
        let n = n.trim().to_string();
        if !n.is_empty() && !out.contains(&n) {
            out.push(n);
        }
    }
    out
}

// ---------------------------------------------------------------- storage

fn path() -> std::path::PathBuf {
    // groups.json held the groups of the old client-side protocol; the server's groups live apart
    crate::paths::data_dir().join("server-groups.json")
}

pub fn load() -> Vec<Group> {
    let v: Value = std::fs::read_to_string(path())
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null);
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    let mut g = Group::from_info(x.get("info")?)?;
                    g.last_seq = u(x, "last_seq");
                    g.member = x
                        .get("member")
                        .and_then(|b| b.as_bool())
                        .unwrap_or(g.member);
                    g.dissolved |= x
                        .get("dissolved")
                        .and_then(|b| b.as_bool())
                        .unwrap_or(false);
                    Some(g)
                })
                .collect()
        })
        .unwrap_or_default()
}

pub fn to_info(g: &Group) -> Value {
    json!({
        "id": g.id, "name": g.name, "owner": g.owner, "admins": g.admins,
        "state": if g.dissolved { "dissolved" } else { "active" }, "rev": g.rev, "seq": g.seq,
        "notice": {"text": g.notice}, "mute_all": g.mute_all,
        "invite": if g.invite_admins { "admins" } else { "all" }, "history": g.history,
        "members": g.members.iter().map(|m| json!({"number": m.number, "name": m.name, "muted_until": m.muted_until})).collect::<Vec<_>>(),
        "me": if g.member { json!({"first": g.first, "read": g.read, "quiet": g.quiet}) } else { Value::Null },
    })
}

pub fn save(all: &[Group]) {
    let arr: Vec<Value> = all
        .iter()
        .map(|g| json!({"info": to_info(g), "last_seq": g.last_seq, "member": g.member, "dissolved": g.dissolved}))
        .collect();
    let p = path();
    let tmp = p.with_extension("tmp");
    if std::fs::write(&tmp, Value::Array(arr).to_string()).is_ok() {
        let _ = std::fs::rename(&tmp, &p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_protocol() {
        assert_eq!(caps(None), None);
        let c = caps(Some("v=1;text=200;recall=5;create=admin")).unwrap();
        assert_eq!((c.text, c.recall, c.create_all), (200, 5, false));
        assert!(caps(Some("v=1")).unwrap().create_all);
        let info = json!({"id":"group-1a2b3c4d5e6f","name":"项目组","owner":"1201","admins":["1202"],"state":"active","rev":8,"seq":35,
            "notice":{"text":"周五开会","by":"1201","time":1798779000},"mute_all":false,"invite":"admins","history":false,
            "members":[{"number":"1201","name":""},{"number":"1203","name":"小王","muted_until":-1}],
            "me":{"first":1,"read":30,"quiet":true}});
        let mut g = Group::from_info(&info).unwrap();
        assert!(g.active() && g.quiet && g.invite_admins);
        assert!(g.is_admin("1202") && !g.is_admin("1203"));
        assert_eq!(g.nick("1203"), "小王");
        assert!(g.is_muted("1203", 0) && !g.silenced("1203", 0).is_empty());
        assert!(!g.may_invite("1203") && g.may_invite("1202"));
        g.last_seq = 30;
        let mut older = Group::from_info(&info).unwrap();
        older.rev = 7;
        older.name = "旧名".into();
        assert!(!g.merge(older));
        let mut gone = info.clone();
        gone["rev"] = json!(9);
        gone.as_object_mut().unwrap().remove("me");
        assert!(g.merge(Group::from_info(&gone).unwrap()));
        assert!(!g.active());
        assert_eq!(g.last_seq, 30);
        // the stored copy reads back the same
        let back = Group::from_info(&to_info(&g)).unwrap();
        assert_eq!(
            (back.name, back.rev, back.member),
            (g.name.clone(), 9, false)
        );

        let body = request("send", json!({"group": "group-1a2b3c4d5e6f", "text": "hi"}));
        let v: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(v["op"], "send");
        assert!(answer(200, r#"{"ok":true,"seq":3}"#).is_ok());
        assert_eq!(
            answer(403, r#"{"error":"Muted"}"#).unwrap_err(),
            "你已被禁言"
        );
        assert!(answer(404, r#"{"error":"Extensions Only: 13800138000"}"#)
            .unwrap_err()
            .contains("13800138000"));
        assert_eq!(client_id().len(), 32);
    }

    #[test]
    fn incoming_messages() {
        let m = parse(r#"{"v":1,"group":"group-1a2b3c4d5e6f","group_name":"项目组","seq":34,"id":"m1","from":"1202","name":"小李","time":1798779100,
            "kind":"file","text":"看这个","mentions":["1201"],"reply":{"seq":33,"from":"1201","name":"","text":"周五"},
            "file":{"id":"0123456789abcdef0123456789abcdef","name":"a.ogg","kind":"audio","size":10,"voice":true,"duration":3}}"#).unwrap();
        assert!(m.voice && m.mentions("1201") && !m.mentions("1203"));
        assert_eq!(m.reply, Some((33, "1201".into(), "".into(), "周五".into())));
        let e = parse(r#"{"group":"group-1a2b3c4d5e6f","seq":35,"from":"1201","kind":"event","event":{"type":"added","members":["1203","1204"]}}"#).unwrap();
        assert_eq!(
            event_text(&e, |n| n.to_string()),
            "1201 邀请 1203、1204 加入了群组"
        );
        let unknown = parse(
            r#"{"group":"group-1a2b3c4d5e6f","seq":36,"kind":"event","event":{"type":"future"}}"#,
        )
        .unwrap();
        assert_eq!(event_text(&unknown, |n| n.to_string()), "");
        assert!(parse(r#"{"group":"1234","seq":1,"kind":"text"}"#).is_none());
        assert_eq!(split_numbers("1202, 1203，1202"), vec!["1202", "1203"]);
    }
}
