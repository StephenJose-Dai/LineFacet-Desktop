//! Settings, contacts, call log and message sync between the devices of one extension — the same as the phone's
//! app/datasync.py. Server documents: docs/server/设置同步.md (V26.12.301500) and 联系人通话记录短信同步.md
//! (V27.01.011500). Settings go to sip:settings@server (results come back as MESSAGE), data to sip:sync@server
//! (results in the 200's body). Each extension has its own state file: signing in with another extension neither
//! shows nor uploads the first one's data.
//!
//! The work runs in a thread of its own (a download can take many requests); it talks to the SIP worker with
//! `Command::Json` and hands the app what came from the server ([`Out`]). The app owns contacts, settings, calls and
//! messages: it hands its contacts and settings over, and adds the calls and messages it does not have yet.

use crate::udp::Command;
use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const SETTINGS_TYPE: &str = "application/vnd.linefacet.settings+json";
pub const SYNC_TYPE: &str = "application/vnd.linefacet.sync+json";
pub const KINDS: [&str; 3] = ["contacts", "calls", "messages"];
const UDP_BYTES: usize = 900;
const MESSAGES_AFTER: Duration = Duration::from_secs(60);

/// What came from the server, for the app.
#[derive(Debug, Clone, PartialEq)]
pub enum Out {
    /// name → value (null = removed)
    Settings(Map<String, Value>),
    /// [{"id", "value"} | {"id", "deleted": true}]
    Contacts(Vec<Value>),
    /// the server's items (the app skips the ones it has)
    Calls(Vec<Value>),
    Messages(Vec<Value>),
    /// hand over this extension's settings and contacts
    Resend,
}

pub fn parse_heads(h: &str) -> Option<HashMap<String, u64>> {
    if h.trim().is_empty() {
        return None;
    }
    Some(
        h.split(';')
            .filter_map(|p| {
                let (k, v) = p.trim().split_once('=')?;
                KINDS
                    .contains(&k.trim())
                    .then(|| Some((k.trim().to_string(), v.trim().parse().ok()?)))?
            })
            .collect(),
    )
}

/// Contact ids: no spaces, brackets or dashes; a leading 00 becomes +; a SIP address becomes its user part.
pub fn norm_number(n: &str) -> String {
    let mut s: String = n
        .chars()
        .filter(|c| !c.is_whitespace() && !"()-".contains(*c))
        .collect();
    if let Some(rest) = s.strip_prefix("sip:") {
        s = rest.split('@').next().unwrap_or("").to_string();
    }
    match s.strip_prefix("00") {
        Some(rest) => format!("+{rest}"),
        None => s,
    }
}

fn text(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Null) | None => String::new(),
        Some(x) => x.to_string(),
    }
}

/// The fields the app keeps are equal (fields of other clients do not count).
pub fn same_contact(local: &Value, remote: &Value) -> bool {
    local
        .as_object()
        .map(|o| o.keys().all(|k| text(local.get(k)) == text(remote.get(k))))
        .unwrap_or(false)
}

/// Requests of about 1 KB (a bigger item goes alone), at most 500 items each.
pub fn chunks(items: Vec<Value>) -> Vec<Vec<Value>> {
    let (mut out, mut part, mut size) = (Vec::new(), Vec::new(), 0);
    for it in items {
        let n = it.to_string().len();
        if !part.is_empty() && (size + n > UDP_BYTES || part.len() >= 500) {
            out.push(std::mem::take(&mut part));
            size = 0;
        }
        part.push(it);
        size += n;
    }
    if !part.is_empty() {
        out.push(part);
    }
    out
}

fn unix() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// What this device knows of one extension's shared data, in a file of its own.
#[derive(Debug, Clone)]
pub struct State {
    path: std::path::PathBuf,
    pub d: Value,
}

impl State {
    pub fn load(root: &std::path::Path, account: &str) -> State {
        let safe: String = account
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || "@._-".contains(c) {
                    c
                } else {
                    '_'
                }
            })
            .take(120)
            .collect();
        let path = root.join("sync").join(format!(
            "{}.json",
            if safe.is_empty() { "none" } else { &safe }
        ));
        let mut d = json!({"settings_rev": 0, "settings_pending": {}, "settings_local": {},
            "next": {"contacts": 0, "calls": 0, "messages": 0}, "contacts_done": false, "contacts": {},
            "contacts_pending": {}, "offset": 0.0});
        if let Some(Value::Object(saved)) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        {
            for (k, v) in saved {
                d[k] = v;
            }
        }
        State { path, d }
    }
    pub fn save(&self) {
        if let Some(dir) = self.path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = self.path.with_extension("tmp");
        if std::fs::write(&tmp, self.d.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, &self.path);
        }
    }
    fn next(&self, kind: &str) -> u64 {
        self.d["next"][kind].as_u64().unwrap_or(0)
    }
    fn set_next(&mut self, kind: &str, v: u64) {
        self.d["next"][kind] = json!(v);
    }
    fn map(&mut self, k: &str) -> &mut Map<String, Value> {
        if !self.d[k].is_object() {
            self.d[k] = json!({});
        }
        self.d[k].as_object_mut().unwrap()
    }
}

#[derive(Default)]
pub struct Inner {
    pub tx: Option<Sender<Command>>,
    account: String,
    root: std::path::PathBuf,
    pub state: Option<State>,
    out: Vec<Out>,
    local_contacts: Option<Map<String, Value>>,
    busy: bool,
    settings_off: bool,
    data_off: bool,
    settings_due: bool,
    settings_send_due: bool,
    contacts_send_due: bool,
    want: HashSet<String>,
    signed_in_at: Option<Instant>,
    parts: HashMap<u64, HashMap<u64, Value>>,
    server_rev: Option<u64>,
    heads: HashMap<String, u64>,
    pause_until: Option<Instant>,
}

/// One per app; cheap to clone.
#[derive(Clone)]
pub struct Sync(pub Arc<Mutex<Inner>>);

impl Sync {
    pub fn new(root: std::path::PathBuf) -> Sync {
        let s = Sync(Arc::new(Mutex::new(Inner {
            root,
            ..Default::default()
        })));
        let t = s.clone();
        std::thread::Builder::new()
            .name("linefacet-sync".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_millis(500));
                t.tick();
            })
            .ok();
        s
    }

    /// The extension signed in now ("user@server"); another one: another state, nothing carried over.
    pub fn set_account(&self, account: &str) {
        let mut g = self.0.lock().unwrap();
        let a = account.trim().to_lowercase();
        if a == g.account && g.state.is_some() {
            return;
        }
        g.state = if a.is_empty() {
            None
        } else {
            Some(State::load(&g.root, &a))
        };
        g.account = a;
        g.out.clear();
        g.parts.clear();
        g.want.clear();
        g.local_contacts = None;
        g.settings_due = true;
        g.out.push(Out::Resend);
    }

    pub fn set_worker(&self, tx: Option<Sender<Command>>) {
        let mut g = self.0.lock().unwrap();
        if tx.is_none() {
            g.signed_in_at = None;
        }
        g.tx = tx;
    }

    /// What came from the server since the last call.
    pub fn take(&self) -> Vec<Out> {
        std::mem::take(&mut self.0.lock().unwrap().out)
    }

    /// Every REGISTER 200 (renewals too).
    pub fn on_register(&self, settings_rev: Option<u64>, heads: Option<&str>) {
        let mut g = self.0.lock().unwrap();
        let Some(st) = g.state.as_ref().map(|s| s.d.clone()) else {
            return;
        };
        let first = g.signed_in_at.is_none();
        if first {
            g.signed_in_at = Some(Instant::now());
        }
        g.server_rev = settings_rev;
        match settings_rev {
            None => g.settings_off = true,
            Some(r) => {
                if g.settings_off || first || Some(r) != st["settings_rev"].as_u64() {
                    g.settings_due = true;
                }
                g.settings_off = false;
            }
        }
        let Some(heads) = heads.and_then(parse_heads) else {
            g.data_off = true;
            return;
        };
        g.data_off = false;
        for k in KINDS {
            let next = st["next"][k].as_u64().unwrap_or(0);
            let head = heads.get(k).copied().unwrap_or(0);
            if (k == "contacts" && !st["contacts_done"].as_bool().unwrap_or(false)) || head != next
            {
                g.want.insert(k.into());
            }
        }
        g.heads = heads;
        if st["contacts_pending"]
            .as_object()
            .map(|m| !m.is_empty())
            .unwrap_or(false)
        {
            g.contacts_send_due = true;
        }
    }

    /// {"v":1,"event":"changed","heads":{…}} from sip:sync@.
    pub fn sync_notice(&self, body: &str) {
        let v: Value = serde_json::from_str(body).unwrap_or_default();
        let mut g = self.0.lock().unwrap();
        let Some(st) = g.state.as_ref().map(|s| s.d.clone()) else {
            return;
        };
        if let Some(h) = v["heads"].as_object() {
            for (k, n) in h {
                if KINDS.contains(&k.as_str())
                    && n.as_u64().unwrap_or(0) > st["next"][k].as_u64().unwrap_or(0)
                {
                    g.want.insert(k.clone());
                }
            }
        }
    }

    /// A result from sip:settings@: {"v":1,"rev","base","part","parts","items":{…},"full"}.
    pub fn settings_notice(&self, body: &str) {
        let data: Value = serde_json::from_str(body).unwrap_or_default();
        let Some(rev) = data["rev"].as_u64() else {
            return;
        };
        let mut g = self.0.lock().unwrap();
        if g.state.is_none() {
            return;
        }
        g.server_rev = Some(g.server_rev.unwrap_or(0).max(rev));
        let parts = data["parts"].as_u64().unwrap_or(1).max(1);
        let got = g.parts.entry(rev).or_default();
        got.insert(data["part"].as_u64().unwrap_or(1), data);
        if (got.len() as u64) < parts {
            return;
        }
        let got = g.parts.remove(&rev).unwrap_or_default();
        let mut keys: Vec<_> = got.keys().copied().collect();
        keys.sort();
        let mut items = Map::new();
        let (mut full, mut base) = (false, u64::MAX);
        for k in keys {
            let p = &got[&k];
            if let Some(m) = p["items"].as_object() {
                items.extend(m.clone());
            }
            full |= p["full"].as_bool().unwrap_or(false);
            base = base.min(p["base"].as_u64().unwrap_or(0));
        }
        let inner = &mut *g;
        let st = inner.state.as_mut().unwrap();
        let mine = st.d["settings_rev"].as_u64().unwrap_or(0);
        if !full && base > mine {
            inner.settings_due = true; // something was missed: get again from our version
            return;
        }
        let mut changes = Map::new();
        for (name, it) in &items {
            let value = it.get("value").cloned().unwrap_or(Value::Null);
            let at = it["time"].as_f64().unwrap_or(0.0);
            if let Some(p) = st.d["settings_pending"].get(name).cloned() {
                if p["value"] == value || at >= p["time"].as_f64().unwrap_or(0.0) {
                    st.map("settings_pending").remove(name);
                } else {
                    continue; // ours is newer and still on its way
                }
            }
            if st.d["settings_local"]
                .get(name)
                .map(|h| h["value"] != value)
                .unwrap_or(true)
            {
                changes.insert(name.clone(), value.clone());
            }
            if value.is_null() {
                st.map("settings_local").remove(name);
            } else {
                st.map("settings_local")
                    .insert(name.clone(), json!({"value": value, "time": at}));
            }
        }
        st.d["settings_rev"] = json!(rev);
        if full {
            let local = st.d["settings_local"]
                .as_object()
                .cloned()
                .unwrap_or_default();
            for (name, it) in local {
                if !items.contains_key(&name)
                    && st.d["settings_pending"].get(&name).is_none()
                    && !it["value"].is_null()
                {
                    st.map("settings_pending").insert(name, it);
                }
            }
        }
        if st.d["settings_pending"]
            .as_object()
            .map(|m| !m.is_empty())
            .unwrap_or(false)
        {
            inner.settings_send_due = true;
        }
        st.save();
        if !changes.is_empty() {
            inner.out.push(Out::Settings(changes));
        }
    }

    /// The app's synced settings now: {name: {"value", "time"}} (time 0: never changed here).
    pub fn settings_local(&self, items: &Map<String, Value>) {
        let mut g = self.0.lock().unwrap();
        let inner = &mut *g;
        let Some(st) = inner.state.as_mut() else {
            return;
        };
        let mut due = false;
        for (name, it) in items {
            let value = it.get("value").cloned().unwrap_or(Value::Null);
            if st.d["settings_local"]
                .get(name)
                .map(|h| h["value"] != value)
                .unwrap_or(true)
            {
                let entry = json!({"value": value, "time": it["time"].as_u64().unwrap_or(0)});
                st.map("settings_pending")
                    .insert(name.clone(), entry.clone());
                st.map("settings_local").insert(name.clone(), entry);
                due = true;
            }
        }
        if due {
            inner.settings_send_due = true;
            st.save();
        }
    }

    fn now(st: &State) -> u64 {
        (unix() + st.d["offset"].as_f64().unwrap_or(0.0)) as u64
    }

    /// The app's contacts now: [{"id": number, "value": {all fields}}].
    pub fn contacts_local(&self, records: &[Value]) {
        let mut g = self.0.lock().unwrap();
        let inner = &mut *g;
        let Some(st) = inner.state.as_mut() else {
            return;
        };
        let mut local = Map::new();
        for r in records {
            if let (Some(id), Some(v)) = (r["id"].as_str(), r.get("value")) {
                if v.is_object() && !id.is_empty() {
                    local.insert(norm_number(id), v.clone());
                }
            }
        }
        inner.local_contacts = Some(local.clone());
        if !st.d["contacts_done"].as_bool().unwrap_or(false) {
            inner.want.insert("contacts".into());
            return;
        }
        let t = Sync::now(st);
        let mut due = false;
        for (id, value) in &local {
            let have = st.d["contacts"].get(id).cloned();
            if have
                .as_ref()
                .map(|h| !same_contact(value, &h["value"]))
                .unwrap_or(true)
            {
                let mut merged = have
                    .and_then(|h| h["value"].as_object().cloned())
                    .unwrap_or_default();
                merged.extend(value.as_object().cloned().unwrap_or_default()); // fields of other clients stay
                st.map("contacts_pending")
                    .insert(id.clone(), json!({"id": id, "time": t, "value": merged}));
                st.map("contacts")
                    .insert(id.clone(), json!({"value": merged, "time": t}));
                due = true;
            }
        }
        let gone: Vec<String> = st.d["contacts"]
            .as_object()
            .map(|m| {
                m.keys()
                    .filter(|k| !local.contains_key(*k))
                    .cloned()
                    .collect()
            })
            .unwrap_or_default();
        for id in gone {
            st.map("contacts_pending")
                .insert(id.clone(), json!({"id": id, "time": t, "deleted": true}));
            st.map("contacts").remove(&id);
            due = true;
        }
        if due {
            inner.contacts_send_due = true;
            st.save();
        }
    }

    // ------------------------------------------------------------ the work
    fn tick(&self) {
        {
            let mut g = self.0.lock().unwrap();
            if g.busy || g.tx.is_none() || g.state.is_none() {
                return;
            }
            if g.pause_until.map(|t| Instant::now() < t).unwrap_or(false) {
                return;
            }
            let ready = g
                .signed_in_at
                .map(|t| t.elapsed() >= MESSAGES_AFTER)
                .unwrap_or(false);
            let want = g.want.iter().any(|k| k != "messages" || ready);
            let due = ((g.settings_due || g.settings_send_due) && !g.settings_off)
                || (!g.data_off && (g.contacts_send_due || want));
            if !due || g.signed_in_at.is_none() {
                return;
            }
            g.busy = true;
        }
        self.run();
        self.0.lock().unwrap().busy = false;
    }

    /// One JSON request through the SIP worker; (0, null) when there is no answer.
    fn call(&self, user: &str, ctype: &str, body: Value) -> (u16, Value) {
        let Some(tx) = self.0.lock().unwrap().tx.clone() else {
            return (0, Value::Null);
        };
        let (rtx, rrx) = std::sync::mpsc::channel();
        if tx
            .send(Command::Json {
                user: user.into(),
                ctype: ctype.into(),
                body: body.to_string(),
                reply: rtx,
            })
            .is_err()
        {
            return (0, Value::Null);
        }
        match rrx.recv_timeout(Duration::from_secs(40)) {
            Ok((code, text)) => (code, serde_json::from_str(&text).unwrap_or(Value::Null)),
            Err(_) => (0, Value::Null),
        }
    }

    fn pause(&self) {
        self.0.lock().unwrap().pause_until = Some(Instant::now() + Duration::from_secs(30));
    }

    fn run(&self) {
        let (settings, data) = {
            let g = self.0.lock().unwrap();
            (!g.settings_off, !g.data_off)
        };
        if settings {
            let (get, send) = {
                let mut g = self.0.lock().unwrap();
                let r = (g.settings_due, g.settings_send_due);
                g.settings_due = false;
                g.settings_send_due = false;
                r
            };
            if get {
                self.settings_get();
            }
            if send {
                self.settings_send();
            }
        }
        if data {
            let take = |k: &str| self.0.lock().unwrap().want.remove(k);
            if take("contacts") {
                self.contacts_download();
            }
            let send = std::mem::take(&mut self.0.lock().unwrap().contacts_send_due);
            if send {
                self.contacts_upload();
            }
            if take("calls") {
                self.download("calls");
            }
            let ready = self
                .0
                .lock()
                .unwrap()
                .signed_in_at
                .map(|t| t.elapsed() >= MESSAGES_AFTER)
                .unwrap_or(false);
            if ready && take("messages") {
                self.download("messages");
            }
        }
    }

    fn settings_get(&self) {
        let since = {
            let mut g = self.0.lock().unwrap();
            let server = g.server_rev;
            let st = g.state.as_mut().unwrap();
            let mut since = st.d["settings_rev"].as_u64().unwrap_or(0);
            if since == 0 || server.map(|s| s < since).unwrap_or(false) {
                since = 0; // never synced, or the server was reinstalled
                st.d["settings_rev"] = json!(0);
            }
            since
        };
        let (code, _) = self.call(
            "settings",
            SETTINGS_TYPE,
            json!({"action": "get", "since": since}),
        );
        if code == 415 {
            self.0.lock().unwrap().settings_off = true;
        } else if !(200..300).contains(&code) {
            super::extras::log_line(&format!("设置同步：读取失败（SIP {code}）"));
            self.0.lock().unwrap().settings_due = matches!(code, 0 | 403 | 408 | 500 | 503);
            self.pause();
        }
    }

    fn settings_send(&self) {
        let items: Vec<Value> = {
            let g = self.0.lock().unwrap();
            g.state.as_ref().unwrap().d["settings_pending"]
                .as_object()
                .map(|m| {
                    m.iter()
                        .map(|(k, v)| json!({ k.clone(): v.clone() }))
                        .collect()
                })
                .unwrap_or_default()
        };
        for part in chunks(items) {
            let mut body = Map::new();
            for p in part {
                if let Some(o) = p.as_object() {
                    body.extend(o.clone());
                }
            }
            let (code, _) = self.call(
                "settings",
                SETTINGS_TYPE,
                json!({"action": "set", "items": body}),
            );
            if code == 415 {
                self.0.lock().unwrap().settings_off = true;
                return;
            }
            if code == 400 {
                // refused (a secret, too large…): not sent again and again
                let mut g = self.0.lock().unwrap();
                let st = g.state.as_mut().unwrap();
                for k in body.keys() {
                    st.map("settings_pending").remove(k);
                }
                st.save();
                super::extras::log_line(&format!(
                    "设置同步：服务端不接受 {}",
                    body.keys().cloned().collect::<Vec<_>>().join(", ")
                ));
            } else if !(200..300).contains(&code) {
                self.0.lock().unwrap().settings_send_due = true;
                self.pause();
                return;
            }
        }
    }

    /// One page; None after a failure (tried again later).
    fn get(&self, kind: &str, since: u64) -> Option<Value> {
        let (code, a) = self.call(
            "sync",
            SYNC_TYPE,
            json!({"op": "get", "kind": kind, "since": since}),
        );
        if code == 415 {
            self.0.lock().unwrap().data_off = true;
            return None;
        }
        if code != 200 || a["ok"].as_bool() != Some(true) {
            super::extras::log_line(&format!("同步 {kind} 失败（SIP {code}）"));
            self.0.lock().unwrap().want.insert(kind.into());
            self.pause();
            return None;
        }
        self.clock(&a);
        Some(a)
    }

    fn clock(&self, a: &Value) {
        if let Some(n) = a["now"].as_f64() {
            if let Some(st) = self.0.lock().unwrap().state.as_mut() {
                st.d["offset"] = json!(n - unix());
            }
        }
    }

    /// Every page from `since` (Err(()) = the server was reinstalled: start over).
    fn pages(&self, kind: &str, mut since: u64, mut each: impl FnMut(&Value)) -> Result<bool, ()> {
        loop {
            let Some(a) = self.get(kind, since) else {
                return Ok(false);
            };
            if a["reset"].as_bool() == Some(true) {
                let mut g = self.0.lock().unwrap();
                let st = g.state.as_mut().unwrap();
                st.set_next(kind, 0);
                if kind == "contacts" {
                    st.d["contacts_done"] = json!(false);
                    st.d["contacts"] = json!({});
                }
                st.save();
                return Err(());
            }
            each(&a);
            since = a["next"].as_u64().unwrap_or(since);
            if a["more"].as_bool() != Some(true) {
                return Ok(true);
            }
            std::thread::sleep(Duration::from_millis(150)); // calls and other messages first
        }
    }

    fn contacts_download(&self) {
        let (done, next) = {
            let g = self.0.lock().unwrap();
            let st = g.state.as_ref().unwrap();
            (
                st.d["contacts_done"].as_bool().unwrap_or(false),
                st.next("contacts"),
            )
        };
        if !done {
            return self.contacts_first();
        }
        let r = self.pages("contacts", next, |a| {
            let mut g = self.0.lock().unwrap();
            let items = a["items"].as_array().cloned().unwrap_or_default();
            Sync::take_contacts(&mut g, &items);
            let st = g.state.as_mut().unwrap();
            st.set_next("contacts", a["next"].as_u64().unwrap_or(next));
            st.save();
        });
        if r.is_err() {
            self.contacts_first();
        }
    }

    /// Server items into the snapshot and to the app (ours newer and still pending: kept).
    fn take_contacts(g: &mut Inner, items: &[Value]) {
        let local = g.local_contacts.clone().unwrap_or_default();
        let st = g.state.as_mut().unwrap();
        let mut changes = Vec::new();
        for it in items {
            let Some(id) = it["id"].as_str().map(norm_number) else {
                continue;
            };
            let at = it["time"].as_u64().unwrap_or(0);
            if let Some(p) = st.d["contacts_pending"].get(&id) {
                if p["time"].as_u64().unwrap_or(0) > at {
                    continue;
                }
            }
            st.map("contacts_pending").remove(&id);
            if it["deleted"].as_bool() == Some(true) {
                if st.map("contacts").remove(&id).is_some() {
                    changes.push(json!({"id": id, "deleted": true}));
                }
            } else if it["value"].is_object() {
                st.map("contacts")
                    .insert(id.clone(), json!({"value": it["value"], "time": at}));
                if local
                    .get(&id)
                    .map(|l| !same_contact(l, &it["value"]))
                    .unwrap_or(true)
                {
                    changes.push(json!({"id": id, "value": it["value"]}));
                }
            }
        }
        if !changes.is_empty() {
            g.out.push(Out::Contacts(changes));
        }
    }

    /// First sync: download first; both have a number → the server's, its empty fields filled from ours, sent back;
    /// only ours → sent with time 0. Waits for the app's list.
    fn contacts_first(&self) {
        if self.0.lock().unwrap().local_contacts.is_none() {
            return;
        }
        let mut server: Map<String, Value> = Map::new();
        let mut nxt = 0;
        match self.pages("contacts", 0, |a| {
            for it in a["items"].as_array().cloned().unwrap_or_default() {
                if let Some(id) = it["id"].as_str() {
                    server.insert(norm_number(id), it);
                }
            }
            nxt = a["next"].as_u64().unwrap_or(nxt);
        }) {
            Err(()) => return self.contacts_first(),
            Ok(false) => return,
            Ok(true) => {}
        }
        {
            let mut g = self.0.lock().unwrap();
            let inner = &mut *g;
            let local = inner.local_contacts.clone().unwrap_or_default();
            let st = inner.state.as_mut().unwrap();
            let t = Sync::now(st);
            let (mut snap, mut pending, mut changes) = (Map::new(), Map::new(), Vec::new());
            for (id, it) in &server {
                if it["deleted"].as_bool() == Some(true) || !it["value"].is_object() {
                    continue;
                }
                let mut value = it["value"].as_object().cloned().unwrap_or_default();
                if let Some(mine) = local.get(id).and_then(|m| m.as_object()) {
                    let mut filled = false;
                    for (k, v) in mine {
                        if !text(Some(v)).is_empty() && text(value.get(k)).is_empty() {
                            value.insert(k.clone(), v.clone());
                            filled = true;
                        }
                    }
                    if filled {
                        pending.insert(id.clone(), json!({"id": id, "time": t, "value": value}));
                    }
                    if !same_contact(&local[id], &Value::Object(value.clone())) {
                        changes.push(json!({"id": id, "value": value}));
                    }
                } else {
                    changes.push(json!({"id": id, "value": value}));
                }
                snap.insert(id.clone(), json!({"value": value, "time": it["time"]}));
            }
            for (id, value) in &local {
                if !snap.contains_key(id) {
                    pending.insert(id.clone(), json!({"id": id, "time": 0, "value": value}));
                    snap.insert(id.clone(), json!({"value": value, "time": 0}));
                }
            }
            st.d["contacts"] = Value::Object(snap);
            st.d["contacts_pending"] = Value::Object(pending);
            st.d["contacts_done"] = json!(true);
            st.set_next("contacts", nxt);
            st.save();
            if !changes.is_empty() {
                inner.out.push(Out::Contacts(changes));
            }
        }
        self.contacts_upload();
    }

    fn contacts_upload(&self) {
        let items: Vec<Value> = {
            let g = self.0.lock().unwrap();
            g.state.as_ref().unwrap().d["contacts_pending"]
                .as_object()
                .map(|m| m.values().cloned().collect())
                .unwrap_or_default()
        };
        for part in chunks(items) {
            let (code, a) = self.call(
                "sync",
                SYNC_TYPE,
                json!({"op": "set", "kind": "contacts", "items": part}),
            );
            if code == 415 {
                self.0.lock().unwrap().data_off = true;
                return;
            }
            let mut g = self.0.lock().unwrap();
            if code == 400 {
                let st = g.state.as_mut().unwrap();
                for it in &part {
                    if let Some(id) = it["id"].as_str() {
                        st.map("contacts_pending").remove(id);
                    }
                }
                st.save();
                super::extras::log_line("联系人同步：服务端不接受部分联系人");
                continue;
            }
            if code != 200 || a["ok"].as_bool() != Some(true) {
                g.contacts_send_due = true;
                g.pause_until = Some(Instant::now() + Duration::from_secs(30));
                return;
            }
            if let (Some(n), Some(st)) = (a["now"].as_f64(), g.state.as_mut()) {
                st.d["offset"] = json!(n - unix());
            }
            {
                let st = g.state.as_mut().unwrap();
                for it in &part {
                    let id = it["id"].as_str().unwrap_or("").to_string();
                    if st.d["contacts_pending"]
                        .get(&id)
                        .map(|p| p["time"] == it["time"])
                        .unwrap_or(false)
                    {
                        st.map("contacts_pending").remove(&id);
                    }
                }
            }
            let kept = a["kept"].as_array().cloned().unwrap_or_default();
            if !kept.is_empty() {
                Sync::take_contacts(&mut g, &kept);
            }
            let inner = &mut *g;
            let st = inner.state.as_mut().unwrap();
            if a["base"].as_u64() == Some(st.next("contacts")) && a["rev"].is_u64() {
                st.set_next("contacts", a["rev"].as_u64().unwrap());
            } else {
                inner.want.insert("contacts".into());
            }
            st.save();
        }
    }

    fn download(&self, kind: &str) {
        let since = {
            let g = self.0.lock().unwrap();
            let n = g.state.as_ref().unwrap().next(kind);
            if n == 0 {
                g.heads.get(kind).copied().unwrap_or(0).saturating_sub(2000) // a long history: the newest 2000
            } else {
                n
            }
        };
        let r = self.pages(kind, since, |a| {
            let items = a["items"].as_array().cloned().unwrap_or_default();
            let mut g = self.0.lock().unwrap();
            if !items.is_empty() {
                g.out.push(if kind == "calls" {
                    Out::Calls(items)
                } else {
                    Out::Messages(items)
                });
            }
            let st = g.state.as_mut().unwrap();
            st.set_next(kind, a["next"].as_u64().unwrap_or(since));
            st.save();
        });
        if r.is_err() {
            self.0.lock().unwrap().want.insert(kind.into());
        }
    }
}

// ---------------------------------------------------------------- the app's side

const CALL_STATE: [(&str, &str); 8] = [
    ("answered", "通话结束"),
    ("missed", "未接来电"),
    ("declined", "已拒接"),
    ("noanswer", "对方未接听"),
    ("busy", "对方忙"),
    ("cancelled", "已取消"),
    ("voicemail", "已转到语音留言"),
    ("failed", "呼叫失败"),
];
const UNREAD: [&str; 3] = ["sent", "waiting", "delivered"];

/// One number of a contact as the server's record: every field, empty ones too (website = the blog field).
pub fn contact_records(c: &crate::records::Contact) -> Vec<Value> {
    c.numbers
        .iter()
        .map(|n| norm_number(n))
        .filter(|n| !n.is_empty())
        .map(|id| {
            json!({"id": id, "value": {"name": c.name, "number": id, "group": c.group, "note": c.note,
                "avatar": c.avatar_b64, "company": c.company, "title": c.title, "email": c.email,
                "address": c.address, "website": c.blog, "birthday": c.birthday}})
        })
        .collect()
}

/// The picture as a small JPEG in Base64 (under 9000 characters).
fn small_avatar(file: &std::path::Path) -> String {
    use base64::Engine;
    let Ok(img) = image::open(file) else {
        return String::new();
    };
    for size in [96u32, 72, 56] {
        let small = img.thumbnail(size, size).to_rgb8();
        let mut bytes = std::io::Cursor::new(Vec::new());
        let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes, 70);
        if enc.encode_image(&small).is_err() {
            return String::new();
        }
        let s = base64::engine::general_purpose::STANDARD.encode(bytes.into_inner());
        if s.len() <= 9000 {
            return s;
        }
    }
    String::new()
}

impl super::App {
    /// The records of the extension being signed in (another one: the current ones are saved, its own loaded).
    pub(super) fn use_extension(&mut self) {
        let account = format!(
            "{}@{}",
            self.user.trim(),
            self.server.trim().trim_start_matches("sip:")
        );
        if crate::records::profile_key(&account) != crate::records::current_profile() {
            crate::records::save_calls(&mut self.calls);
            crate::records::save_messages(&mut self.messages);
            crate::records::save_contacts(&self.contacts);
            if crate::records::use_profile(&account) {
                self.calls = crate::records::load_calls();
                self.messages = crate::records::load_messages();
                self.contacts = crate::records::load_contacts();
                self.contact_sel = None;
                self.chat_peer.clear();
            }
        }
        self.sync.set_account(&account);
    }

    /// The settings as the other devices name them, with the time each was changed here.
    pub(super) fn push_settings(&mut self) {
        let items = self.x.prefs.stamped_items();
        self.x.prefs.save();
        self.sync.settings_local(&items);
    }

    pub(super) fn save_contacts_synced(&mut self) {
        crate::records::save_contacts(&self.contacts);
        self.push_contacts();
    }

    /// The contacts to the sync (pictures made small once per picture).
    pub(super) fn push_contacts(&mut self) {
        let mut changed = false;
        for c in self.contacts.iter_mut() {
            if c.photo.is_empty() {
                if !c.avatar_of.is_empty() || !c.avatar_b64.is_empty() {
                    c.avatar_b64.clear();
                    c.avatar_of.clear();
                    changed = true;
                }
            } else if c.photo != c.avatar_of {
                c.avatar_b64 = small_avatar(&super::extras::avatars_dir().join(&c.photo));
                c.avatar_of = c.photo.clone();
                changed = true;
            }
        }
        if changed {
            crate::records::save_contacts(&self.contacts);
        }
        let records: Vec<Value> = self.contacts.iter().flat_map(contact_records).collect();
        self.sync.contacts_local(&records);
    }

    /// Every frame: what came from the other devices.
    pub(super) fn sync_frame(&mut self) {
        if self.worker.is_none() {
            self.sync.set_worker(None);
        }
        for out in self.sync.take() {
            match out {
                Out::Resend => {
                    self.push_settings();
                    self.push_contacts();
                }
                Out::Settings(m) => {
                    self.x.prefs.apply_items(&m);
                    self.x.prefs.save();
                    self.apply_prefs_here();
                    self.x.sync_note = crate::i18n::tr("已同步其他设备的设置");
                }
                Out::Contacts(changes) => {
                    self.apply_contacts(&changes);
                    crate::records::save_contacts(&self.contacts);
                    self.push_contacts();
                }
                Out::Calls(items) => self.take_calls(&items),
                Out::Messages(items) => self.take_messages(&items),
            }
        }
    }

    fn apply_contacts(&mut self, changes: &[Value]) {
        use crate::records::Contact;
        for ch in changes {
            let Some(id) = ch["id"].as_str().map(norm_number) else {
                continue;
            };
            let holder = self
                .contacts
                .iter()
                .position(|c| c.numbers.iter().any(|n| norm_number(n) == id));
            let remove = |list: &mut Vec<Contact>, at: usize| {
                list[at].numbers.retain(|n| norm_number(n) != id);
                if list[at].numbers.is_empty() {
                    list.remove(at);
                }
            };
            if ch["deleted"].as_bool() == Some(true) {
                if let Some(at) = holder {
                    remove(&mut self.contacts, at);
                }
                continue;
            }
            let v = &ch["value"];
            let name = v["name"].as_str().unwrap_or("").trim().to_string();
            let mut holder = holder;
            if let Some(at) = holder {
                if self.contacts[at].name.trim() != name && self.contacts[at].numbers.len() > 1 {
                    remove(&mut self.contacts, at); // renamed elsewhere: the number goes to that name
                    holder = None;
                }
            }
            let at = match holder {
                Some(at) => at,
                None => {
                    let at = self
                        .contacts
                        .iter()
                        .position(|c| !name.is_empty() && c.name.trim() == name)
                        .unwrap_or_else(|| {
                            self.contacts.push(Contact::default());
                            self.contacts.len() - 1
                        });
                    let n = v["number"]
                        .as_str()
                        .filter(|n| !n.is_empty())
                        .unwrap_or(&id)
                        .to_string();
                    self.contacts[at].numbers.push(n);
                    at
                }
            };
            let c = &mut self.contacts[at];
            let f = |k: &str| v[k].as_str().unwrap_or("").to_string();
            c.name = if name.is_empty() { id.clone() } else { name };
            c.group = f("group");
            c.note = f("note");
            c.company = f("company");
            c.title = f("title");
            c.email = f("email");
            c.address = f("address");
            c.blog = f("website");
            c.birthday = f("birthday");
            let pic = f("avatar");
            if pic.is_empty() {
                if !c.avatar_b64.is_empty() {
                    c.photo.clear();
                    c.avatar_b64.clear();
                    c.avatar_of.clear();
                }
            } else if pic != c.avatar_b64 {
                use base64::Engine;
                if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(pic.as_bytes())
                {
                    let file = format!("{}.jpg", crate::groups::client_id());
                    if std::fs::write(super::extras::avatars_dir().join(&file), bytes).is_ok() {
                        c.photo = file.clone();
                        c.avatar_b64 = pic;
                        c.avatar_of = file;
                    }
                }
            }
        }
        self.contacts.sort_by(|a, b| a.name.cmp(&b.name));
        self.contact_sel = None;
        super::extras::log_line("已同步其他设备的联系人");
    }

    /// Calls made anywhere by this extension; one already here (the same number and direction within 8 seconds)
    /// is not added again.
    fn take_calls(&mut self, items: &[Value]) {
        let mut added = false;
        for it in items {
            let v = &it["value"];
            if !v.is_object() {
                continue;
            }
            let incoming = v["direction"].as_str() == Some("in");
            let number = v["number"].as_str().unwrap_or("").to_string();
            let at = v["time"].as_u64().or(it["time"].as_u64()).unwrap_or(0);
            let key = norm_number(&number);
            if self.calls.iter().any(|c| {
                c.incoming == incoming && norm_number(&c.peer) == key && c.at.abs_diff(at) <= 8
            }) {
                continue;
            }
            let result = v["result"].as_str().unwrap_or("failed");
            let secs = v["seconds"].as_u64().unwrap_or(0);
            self.calls.push(crate::records::CallRec {
                peer: number,
                incoming,
                video: false,
                at,
                secs,
                outcome: CALL_STATE
                    .iter()
                    .find(|(k, _)| *k == result)
                    .map(|(_, t)| crate::i18n::tr(t))
                    .unwrap_or_else(|| crate::i18n::tr("呼叫失败")),
                conference: String::new(),
                // declined, voicemail… on some device: not a missed call here
                elsewhere: incoming && result != "missed" && secs == 0,
            });
            added = true;
        }
        if added {
            self.calls.sort_by_key(|c| c.at);
            crate::records::save_calls(&mut self.calls);
        }
    }

    /// Earlier messages: no alert, no sound; the message id says which are here already.
    fn take_messages(&mut self, items: &[Value]) {
        let mut known: HashSet<String> = self
            .messages
            .iter()
            .filter(|m| !m.mid.is_empty())
            .map(|m| m.mid.clone())
            .collect();
        let mut added = false;
        for it in items {
            let v = &it["value"];
            let mid = it["id"].as_str().unwrap_or("").to_lowercase();
            if !v.is_object() || mid.is_empty() || known.contains(&mid) {
                continue;
            }
            let me = v["direction"].as_str() == Some("out");
            let state = v["state"].as_str().unwrap_or("").to_string();
            let f = &v["file"];
            let file = f["id"].as_str().map(|id| {
                (
                    id.to_string(),
                    f["name"].as_str().unwrap_or("文件").to_string(),
                    f["kind"].as_str().unwrap_or("file").to_string(),
                    f["size"].as_u64().unwrap_or(0),
                )
            });
            self.messages.push(crate::records::Msg {
                peer: v["number"].as_str().unwrap_or("").to_string(),
                me,
                at: v["time"].as_u64().or(it["time"].as_u64()).unwrap_or(0),
                text: v["text"].as_str().unwrap_or("").to_string(),
                voice: f["voice"].as_bool().unwrap_or(false),
                file,
                read: me || !UNREAD.contains(&state.as_str()),
                // theirs: the server already knows whether it was read
                receipt: !me,
                mid: mid.clone(),
                seen: me && state == "read",
                sstate: if me { state } else { String::new() },
                srv_receipt: me,
                ..Default::default()
            });
            known.insert(mid);
            added = true;
        }
        if added {
            self.messages.sort_by_key(|m| m.at);
            self.messages_dirty = true;
        }
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    #[test]
    fn helpers() {
        let h = parse_heads("contacts=12;calls=340;messages=1288").unwrap();
        assert_eq!((h["contacts"], h["calls"], h["messages"]), (12, 340, 1288));
        assert!(parse_heads("").is_none());
        assert_eq!(norm_number("00 86 (138) 0013-8000"), "+8613800138000");
        assert_eq!(norm_number("sip:1202@pbx"), "1202");
        let parts = chunks(
            (0..30)
                .map(|i| json!({"id": i.to_string(), "value": {"name": "x".repeat(100)}}))
                .collect(),
        );
        assert_eq!(parts.iter().map(|p| p.len()).sum::<usize>(), 30);
        assert!(parts
            .iter()
            .all(|p| Value::Array(p.clone()).to_string().len() < 1400));
        assert!(same_contact(
            &json!({"name": "a", "note": ""}),
            &json!({"name": "a", "x": 1})
        ));
        assert!(!same_contact(&json!({"name": "a"}), &json!({"name": "b"})));
    }

    /// A fake server behind a fake worker.
    fn with_server(
        f: impl Fn(&str, Value) -> (u16, Value) + Send + 'static,
    ) -> (Sync, std::thread::JoinHandle<()>) {
        let dir = std::env::temp_dir().join(format!("lf-sync-{}", crate::groups::client_id()));
        let s = Sync(Arc::new(Mutex::new(Inner {
            root: dir,
            ..Default::default()
        })));
        let (tx, rx) = std::sync::mpsc::channel::<Command>();
        let h = std::thread::spawn(move || {
            while let Ok(c) = rx.recv() {
                if let Command::Json {
                    user, body, reply, ..
                } = c
                {
                    let (code, a) = f(&user, serde_json::from_str(&body).unwrap());
                    let _ = reply.send((code, a.to_string()));
                }
            }
        });
        s.set_account("1201@pbx");
        s.set_worker(Some(tx));
        (s, h)
    }

    #[test]
    fn contacts_first_sync_and_changes() {
        let store = Arc::new(Mutex::new((
            0u64,
            vec![
                json!({"id":"13800138000","time":100,"value":{"name":"王小明","number":"13800138000","note":""}, "rev":1}),
            ],
        )));
        store.lock().unwrap().0 = 1;
        let st2 = store.clone();
        let (s, _h) = with_server(move |user, op| {
            assert_eq!(user, "sync");
            let mut g = st2.lock().unwrap();
            if op["op"] == "get" {
                let since = op["since"].as_u64().unwrap();
                let items: Vec<Value> =
                    g.1.iter()
                        .filter(|i| i["rev"].as_u64().unwrap() > since)
                        .cloned()
                        .collect();
                let next = items
                    .last()
                    .map(|i| i["rev"].as_u64().unwrap())
                    .unwrap_or(since);
                return (
                    200,
                    json!({"ok": true, "now": unix(), "rev": g.0, "next": next, "more": false, "items": items}),
                );
            }
            let base = g.0;
            for it in op["items"].as_array().unwrap() {
                g.0 += 1;
                let mut it = it.clone();
                it["rev"] = json!(g.0);
                g.1.push(it);
            }
            (
                200,
                json!({"ok": true, "now": unix(), "base": base, "rev": g.0, "kept": []}),
            )
        });
        let v = |name: &str, n: &str, note: &str| json!({"name": name, "number": n, "note": note, "group": ""});
        s.contacts_local(&[
            json!({"id": "13800138000", "value": v("小明", "13800138000", "同学")}),
            json!({"id": "1202", "value": v("张三", "1202", "")}),
        ]);
        s.on_register(None, Some("contacts=1;calls=0;messages=0"));
        s.run();
        s.run();
        let out = s.take();
        let got: Vec<&Value> = out
            .iter()
            .filter_map(|o| {
                if let Out::Contacts(c) = o {
                    Some(c)
                } else {
                    None
                }
            })
            .flatten()
            .collect();
        assert!(
            got.iter()
                .any(|c| c["value"]["name"] == "王小明" && c["value"]["note"] == "同学"),
            "{got:?}"
        );
        let g = store.lock().unwrap();
        assert!(g.1.iter().any(|i| i["id"] == "1202" && i["time"] == 0));
        assert!(g
            .1
            .iter()
            .any(|i| i["id"] == "13800138000" && i["value"]["note"] == "同学"));
        drop(g);
        // a change here goes up; the same list again sends nothing
        s.contacts_local(&[
            json!({"id": "13800138000", "value": v("王小明", "13800138000", "同学")}),
            json!({"id": "1202", "value": v("张三丰", "1202", "")}),
        ]);
        s.run();
        let n = store.lock().unwrap().1.len();
        assert!(store
            .lock()
            .unwrap()
            .1
            .iter()
            .any(|i| i["value"]["name"] == "张三丰"));
        s.contacts_local(&[
            json!({"id": "13800138000", "value": v("王小明", "13800138000", "同学")}),
            json!({"id": "1202", "value": v("张三丰", "1202", "")}),
        ]);
        s.run();
        assert_eq!(store.lock().unwrap().1.len(), n);
        // another extension: nothing of this one
        s.set_account("1301@pbx");
        assert_eq!(s.take(), vec![Out::Resend]);
    }

    #[test]
    fn settings_names_both_ways() {
        let mut a = crate::prefs::Prefs::default();
        a.lang = "trad".into();
        a.sms_tone = "silent".into();
        a.wait_tone = "builtin:3".into();
        a.rules.numbers = vec!["400*".into()];
        let items = a.items();
        assert_eq!(items["language"], json!("zh-TW"));
        assert_eq!(items["message_tone"], json!(false));
        assert!(items.get("linefacet.message_ringtone").is_none());
        assert_eq!(items["linefacet.wait_tone"], json!("builtin:3"));
        let mut b = crate::prefs::Prefs::default();
        b.apply_items(&items);
        assert_eq!(b.items(), items);
        // a change here gets a time; applied ones do not
        let mut c = crate::prefs::Prefs::default();
        let first = c.stamped_items();
        assert_eq!(first["key_tone"]["time"], json!(0));
        c.key_tones = false;
        assert!(c.stamped_items()["key_tone"]["time"].as_u64().unwrap() > 0);
        c.apply_items(&items);
        assert_eq!(c.stamped_items()["language"]["time"], json!(0));
    }

    #[test]
    fn contact_numbers_become_records() {
        let c = crate::records::Contact {
            name: "王小明".into(),
            numbers: vec!["138 0013-8000".into(), "sip:1202@pbx".into()],
            blog: "https://x".into(),
            ..Default::default()
        };
        let r = contact_records(&c);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0]["id"], json!("13800138000"));
        assert_eq!(r[1]["id"], json!("1202"));
        assert_eq!(r[0]["value"]["website"], json!("https://x"));
        assert_eq!(r[0]["value"]["note"], json!(""));
    }

    #[test]
    fn settings_results() {
        let (s, _h) = with_server(|user, _| {
            assert_eq!(user, "settings");
            (202, Value::Null)
        });
        let mut items = Map::new();
        items.insert("key_tone".into(), json!({"value": true, "time": 0}));
        items.insert(
            "linefacet.ringtone".into(),
            json!({"value": "builtin:2", "time": 50}),
        );
        s.settings_local(&items);
        s.on_register(Some(5), None);
        s.run();
        s.settings_notice(r#"{"v":1,"rev":5,"base":0,"part":1,"parts":1,"full":true,"items":{"key_tone":{"value":false,"time":99},"language":{"value":"en-US","time":1}}}"#);
        let out = s.take();
        let Some(Out::Settings(m)) = out.iter().rev().find(|o| matches!(o, Out::Settings(_)))
        else {
            panic!("{out:?}")
        };
        assert_eq!(m["key_tone"], json!(false));
        assert_eq!(m["language"], json!("en-US"));
        let pending = s.0.lock().unwrap().state.as_ref().unwrap().d["settings_pending"].clone();
        assert!(pending.get("linefacet.ringtone").is_some());
        s.settings_notice(r#"{"v":1,"rev":6,"base":5,"items":{"linefacet.ringtone":{"value":"builtin:2","time":50}}}"#);
        assert_eq!(
            s.0.lock().unwrap().state.as_ref().unwrap().d["settings_pending"],
            json!({})
        );
        // two parts: only when both are here
        s.settings_notice(
            r#"{"v":1,"rev":7,"base":6,"part":1,"parts":2,"items":{"a.b":{"value":1,"time":1}}}"#,
        );
        assert_eq!(
            s.0.lock().unwrap().state.as_ref().unwrap().d["settings_rev"],
            json!(6)
        );
        s.settings_notice(
            r#"{"v":1,"rev":7,"base":6,"part":2,"parts":2,"items":{"c.d":{"value":2,"time":1}}}"#,
        );
        assert_eq!(
            s.0.lock().unwrap().state.as_ref().unwrap().d["settings_rev"],
            json!(7)
        );
        // something missed
        s.settings_notice(r#"{"v":1,"rev":10,"base":9,"items":{}}"#);
        assert!(s.0.lock().unwrap().settings_due);
    }
}
