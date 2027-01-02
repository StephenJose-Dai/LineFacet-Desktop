//! The user's settings that are the same on every device (synced through the server, see
//! docs/server/设置同步.md), plus device-only ones. Stored in `settings/prefs.json`.
//!
//! Synced: ringtone, message tone, waiting tone, key tones, auto-record, recording format, SRTP, language, Enter key,
//! blocking rules and the voicemail connection (not its token — each device gets its own from the admin).

use linefacet_engine::block::Rules;
use serde_json::{json, Value};

#[derive(Clone, Debug, PartialEq)]
pub struct Prefs {
    pub ring: String,
    pub sms_tone: String,
    pub wait_tone: String,
    pub key_tones: bool,
    pub auto_record: bool,
    pub record_format: String,
    pub secure: bool,
    pub lang: String,
    /// Enter sends a message (otherwise it makes a new line and Ctrl+Enter sends).
    pub enter_sends: bool,
    pub rules: Rules,
    pub vm_scheme: String,
    pub vm_host: String,
    pub vm_port: String,
    pub vm_realtime: String,
    pub vm_rt_port: String,
    /// When these settings last changed (unix ms) and the server version they are based on.
    pub changed_at: u64,
    pub version: u64,
    // ---- this device only
    pub guide_version: String,
    pub instance: String,
    /// Closing the window keeps LineFacet online (minimised); the picture behind calls ("bing" / "none").
    pub keep_online: bool,
    pub backdrop: String,
    /// The window's ✕: "ask" each time, "tray" (close the window, stay in the tray), "quit".
    pub close_action: String,
    /// Settings sync (docs/server/设置同步.md): the last values sent, and when the user changed each name.
    pub sync_values: Value,
    pub sync_times: Value,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            ring: "builtin:0".into(),
            sms_tone: "builtin:0".into(),
            wait_tone: "builtin:0".into(),
            key_tones: true,
            auto_record: false,
            record_format: "wav".into(),
            secure: false,
            lang: "auto".into(),
            enter_sends: false,
            rules: Rules {
                calls: true,
                sms: true,
                ..Default::default()
            },
            vm_scheme: "http".into(),
            vm_host: String::new(),
            vm_port: "8766".into(),
            vm_realtime: "ws".into(),
            vm_rt_port: String::new(),
            changed_at: 0,
            version: 0,
            guide_version: String::new(),
            instance: String::new(),
            keep_online: true,
            backdrop: "bing".into(),
            close_action: "ask".into(),
            sync_values: json!({}),
            sync_times: json!({}),
        }
    }
}

fn path() -> std::path::PathBuf {
    crate::paths::sub("settings").join("prefs.json")
}

fn st(v: &Value, k: &str, d: &str) -> String {
    v.get(k)
        .and_then(|x| x.as_str())
        .map(|s| s.to_string())
        .unwrap_or_else(|| d.to_string())
}
fn bo(v: &Value, k: &str, d: bool) -> bool {
    v.get(k).and_then(|x| x.as_bool()).unwrap_or(d)
}

impl Prefs {
    pub fn load() -> Prefs {
        let v: Value = std::fs::read(path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Value::Null);
        let mut p = Prefs::default();
        if let Some(s) = v.get("synced") {
            p.apply_synced(s);
        }
        p.changed_at = v.get("changed_at").and_then(|x| x.as_u64()).unwrap_or(0);
        p.version = v.get("version").and_then(|x| x.as_u64()).unwrap_or(0);
        p.guide_version = st(&v, "guide_version", "");
        p.instance = st(&v, "instance", "");
        p.keep_online = bo(&v, "keep_online", true);
        p.sync_values = v
            .get("sync_values")
            .cloned()
            .filter(|x| x.is_object())
            .unwrap_or(json!({}));
        p.sync_times = v
            .get("sync_times")
            .cloned()
            .filter(|x| x.is_object())
            .unwrap_or(json!({}));
        p.close_action = match st(&v, "close_action", "ask").as_str() {
            "tray" => "tray".into(),
            "quit" => "quit".into(),
            _ => "ask".into(),
        };
        p.backdrop = if st(&v, "backdrop", "bing") == "none" {
            "none".into()
        } else {
            "bing".into()
        };
        if p.instance.len() != 36 {
            p.instance = new_uuid();
            p.save();
        }
        p
    }

    pub fn save(&self) {
        let v = json!({
            "synced": self.synced(),
            "changed_at": self.changed_at,
            "version": self.version,
            "guide_version": self.guide_version,
            "instance": self.instance,
            "keep_online": self.keep_online,
            "backdrop": self.backdrop,
            "close_action": self.close_action,
            "sync_values": self.sync_values,
            "sync_times": self.sync_times,
        });
        let p = path();
        let tmp = p.with_extension("tmp");
        if std::fs::write(&tmp, v.to_string()).is_ok() {
            let _ = std::fs::rename(&tmp, &p);
        }
    }

    /// A setting the user changed here: saved, and marked to be sent to the other devices.
    pub fn touch(&mut self) {
        self.changed_at = crate::records::unix_now() * 1000;
        self.save();
    }

    /// The synced settings under the server's names, the same as the phone: the common ones (language, key_tone,
    /// message_tone, hold_music) and "linefacet.*" for what only LineFacet has. Servers, passwords, devices and the
    /// voicemail connection are never synced.
    pub fn items(&self) -> serde_json::Map<String, Value> {
        let builtin = |v: &str| {
            v == "silent"
                || v.strip_prefix("builtin:").map(|n| n.parse::<u32>().is_ok()) == Some(true)
        };
        let mut o = serde_json::Map::new();
        o.insert(
            "language".into(),
            match self.lang.as_str() {
                "simp" => json!("zh-CN"),
                "trad" => json!("zh-TW"),
                "en" => json!("en-US"),
                _ => Value::Null,
            },
        );
        o.insert("key_tone".into(), json!(self.key_tones));
        o.insert("message_tone".into(), json!(self.sms_tone != "silent"));
        o.insert("hold_music".into(), json!(self.wait_tone != "silent"));
        // a sound imported on this computer exists only here: not sent
        if builtin(&self.ring) {
            o.insert("linefacet.ringtone".into(), json!(self.ring));
        }
        if builtin(&self.sms_tone) && self.sms_tone != "silent" {
            o.insert("linefacet.message_ringtone".into(), json!(self.sms_tone));
        }
        if builtin(&self.wait_tone) && self.wait_tone != "silent" {
            o.insert("linefacet.wait_tone".into(), json!(self.wait_tone));
        }
        o.insert("linefacet.auto_record".into(), json!(self.auto_record));
        o.insert("linefacet.enter_sends".into(), json!(self.enter_sends));
        o.insert("linefacet.srtp".into(), json!(self.secure));
        let r = &self.rules;
        o.insert(
            "linefacet.blocking".into(),
            json!({"on": r.on, "calls": r.calls, "sms": r.sms, "hidden": r.hidden, "strangers": r.strangers,
                   "numbers": r.numbers, "words": r.words}),
        );
        o
    }

    /// Every synced setting with the time the user last changed it (0: never here); changes since the last call
    /// get the current time.
    pub fn stamped_items(&mut self) -> serde_json::Map<String, Value> {
        let now = self.items();
        let t = crate::records::unix_now();
        let mut out = serde_json::Map::new();
        for (k, v) in &now {
            if let Some(last) = self.sync_values.get(k) {
                if last != v {
                    self.sync_times[k] = json!(t);
                }
            }
            out.insert(
                k.clone(),
                json!({"value": v, "time": self.sync_times.get(k).and_then(|x| x.as_u64()).unwrap_or(0)}),
            );
        }
        self.sync_values = Value::Object(now);
        out
    }

    /// Settings another device changed (name → value; null = removed). Values out of range are ignored.
    pub fn apply_items(&mut self, items: &serde_json::Map<String, Value>) {
        let builtin = |v: &str| {
            v == "silent"
                || v.strip_prefix("builtin:").map(|n| n.parse::<u32>().is_ok()) == Some(true)
        };
        if let Some(l) = items.get("language").and_then(|v| v.as_str()) {
            match l {
                "zh-CN" => self.lang = "simp".into(),
                "zh-TW" => self.lang = "trad".into(),
                "en-US" => self.lang = "en".into(),
                _ => {}
            }
        }
        if let Some(b) = items.get("key_tone").and_then(|v| v.as_bool()) {
            self.key_tones = b;
        }
        if let Some(r) = items.get("linefacet.ringtone").and_then(|v| v.as_str()) {
            if builtin(r) {
                self.ring = r.into();
            }
        }
        let tone = |cur: &mut String, on: Option<&Value>, sound: Option<&Value>| {
            if on == Some(&json!(false)) {
                *cur = "silent".into();
            } else if let Some(s) = sound
                .and_then(|v| v.as_str())
                .filter(|s| builtin(s) && *s != "silent")
            {
                *cur = s.into();
            } else if on == Some(&json!(true)) && cur == "silent" {
                *cur = "builtin:0".into();
            }
        };
        tone(
            &mut self.sms_tone,
            items.get("message_tone"),
            items.get("linefacet.message_ringtone"),
        );
        tone(
            &mut self.wait_tone,
            items.get("hold_music"),
            items.get("linefacet.wait_tone"),
        );
        if let Some(b) = items.get("linefacet.auto_record").and_then(|v| v.as_bool()) {
            self.auto_record = b;
        }
        if let Some(b) = items.get("linefacet.enter_sends").and_then(|v| v.as_bool()) {
            self.enter_sends = b;
        }
        if let Some(b) = items.get("linefacet.srtp").and_then(|v| v.as_bool()) {
            self.secure = b;
        }
        if let Some(b) = items.get("linefacet.blocking").and_then(|v| v.as_object()) {
            let r = &mut self.rules;
            let flag = |k: &str, d: bool| b.get(k).and_then(|v| v.as_bool()).unwrap_or(d);
            r.on = flag("on", r.on);
            r.calls = flag("calls", r.calls);
            r.sms = flag("sms", r.sms);
            r.hidden = flag("hidden", r.hidden);
            r.strangers = flag("strangers", r.strangers);
            let list = |k: &str| {
                b.get(k).and_then(|v| v.as_array()).map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(str::to_string))
                        .collect::<Vec<_>>()
                })
            };
            if let Some(n) = list("numbers") {
                r.numbers = n;
            }
            if let Some(w) = list("words") {
                r.words = w;
            }
        }
        // applied, not changed here: nothing to send back
        self.sync_values = Value::Object(self.items());
    }

    /// The part every device shares, as the server stores it (`settings` object of the sync document).
    pub fn synced(&self) -> Value {
        json!({
            "ringtone": self.ring, "sms_tone": self.sms_tone, "wait_tone": self.wait_tone,
            "key_tones": self.key_tones, "auto_record": self.auto_record, "record_format": self.record_format,
            "srtp": self.secure, "language": self.lang, "enter_sends": self.enter_sends,
            "blocking": serde_json::to_value(&self.rules).unwrap_or(Value::Null),
            "voicemail": {"scheme": self.vm_scheme, "host": self.vm_host, "port": self.vm_port,
                          "realtime": self.vm_realtime, "realtime_port": self.vm_rt_port},
        })
    }

    /// Take settings from another device. Unknown keys are ignored, missing ones keep their value.
    pub fn apply_synced(&mut self, s: &Value) {
        let tone = |v: String, d: &str| {
            let own = v
                .strip_prefix("file:")
                .map(|f| !f.contains(['/', '\\']) && crate::tones::imported_dir().join(f).is_file())
                .unwrap_or(false);
            if own
                || v == "silent"
                || v.strip_prefix("builtin:").map(|n| n.parse::<u32>().is_ok()) == Some(true)
            {
                v
            } else {
                d.to_string() // e.g. a sound imported on the phone: not on this device
            }
        };
        self.ring = tone(st(s, "ringtone", &self.ring), &self.ring.clone());
        self.sms_tone = tone(st(s, "sms_tone", &self.sms_tone), &self.sms_tone.clone());
        self.wait_tone = tone(st(s, "wait_tone", &self.wait_tone), &self.wait_tone.clone());
        self.key_tones = bo(s, "key_tones", self.key_tones);
        self.auto_record = bo(s, "auto_record", self.auto_record);
        self.record_format = st(s, "record_format", &self.record_format);
        self.secure = bo(s, "srtp", self.secure);
        self.enter_sends = bo(s, "enter_sends", self.enter_sends);
        let lang = st(s, "language", &self.lang);
        if ["auto", "simp", "trad", "en"].contains(&lang.as_str()) {
            self.lang = lang;
        }
        if let Some(b) = s.get("blocking") {
            if let Ok(r) = serde_json::from_value::<Rules>(b.clone()) {
                self.rules = r;
            }
        }
        if let Some(vm) = s.get("voicemail") {
            self.vm_scheme = if st(vm, "scheme", &self.vm_scheme) == "https" {
                "https".into()
            } else {
                "http".into()
            };
            self.vm_host = st(vm, "host", &self.vm_host);
            self.vm_port = st(vm, "port", &self.vm_port);
            self.vm_realtime = if st(vm, "realtime", &self.vm_realtime) == "sse" {
                "sse".into()
            } else {
                "ws".into()
            };
            self.vm_rt_port = st(vm, "realtime_port", &self.vm_rt_port);
        }
    }
}

fn new_uuid() -> String {
    let mut b = [0u8; 16];
    let _ = getrandom::getrandom(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synced_round_trip_and_unknown_tones() {
        let mut a = Prefs::default();
        a.ring = "builtin:12".into();
        a.rules.numbers = vec!["400*".into()];
        a.vm_host = "192.168.1.10".into();
        let mut b = Prefs::default();
        b.apply_synced(&a.synced());
        assert_eq!(b.synced(), a.synced());
        b.apply_synced(&json!({"ringtone": "file:6f1c2a9e-0000-4000-8000-0123456789ab", "language": "klingon"}));
        assert_eq!(b.ring, "builtin:12", "a sound only the phone has");
        assert_eq!(b.lang, "auto");
        assert_eq!(new_uuid().len(), 36);
    }
}
