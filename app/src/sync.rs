//! Settings sync between the devices of one extension (phone, desktop…), through the Linefacet server.
//! Protocol: docs/server/设置同步.md.
//!
//!   GET  {file service}/v1/settings → 200 {"schema":1,"version":N,"updated_at":ms,"device":…,"settings":{…}}
//!                                      404 = nothing stored yet
//!   PUT  {file service}/v1/settings   {"schema":1,"base_version":N,"updated_at":ms,"device":…,
//!                                      "platform":"desktop","settings":{…}}
//!                                    → 200 {"version":N+1} | 409 {"version":M} (someone was faster)
//!   REGISTER 200: `X-LineFacet-Settings: version=N`; on a change the server sends the extension's other
//!   devices a MESSAGE `application/vnd.linefacet.settings+json` {"version":N}.
//!
//! Rule: the newer `updated_at` wins as a whole document (a setting changed here and not yet sent is
//! not overwritten by an older server copy). Credentials are the SIP account's (HTTP Digest).

use serde_json::{json, Value};

use crate::files::FileClient;
use crate::prefs::Prefs;

pub enum Outcome {
    /// Nothing to do (same version, or the server has no settings service).
    Same,
    /// The server had newer settings: apply them.
    Take {
        version: u64,
        updated_at: u64,
        settings: Value,
    },
    /// Ours were newer and are now stored as this version.
    Sent(u64),
    Failed(String),
}

/// One round: fetch, compare, push if ours are newer. Blocking: run off the UI thread.
pub fn round(base: &str, user: &str, pass: &str, prefs: &Prefs) -> Outcome {
    let mut c = FileClient::new(base.to_string(), user.to_string(), pass.to_string());
    let (code, body) = match c.request("GET", "/v1/settings", None) {
        Ok(x) => x,
        Err(e) => return Outcome::Failed(e),
    };
    let (server_version, server_at, server_settings) = match code {
        200 => {
            let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            (
                v.get("version").and_then(|x| x.as_u64()).unwrap_or(0),
                v.get("updated_at").and_then(|x| x.as_u64()).unwrap_or(0),
                v.get("settings").cloned().unwrap_or(Value::Null),
            )
        }
        404 => (0, 0, Value::Null),
        // the server has no settings service (older version): stay local
        405 | 501 => return Outcome::Same,
        other => return Outcome::Failed(format!("HTTP {other}")),
    };
    if server_version > 0 && server_at > prefs.changed_at && server_version != prefs.version {
        return Outcome::Take {
            version: server_version,
            updated_at: server_at,
            settings: server_settings,
        };
    }
    if server_version == prefs.version && server_at >= prefs.changed_at {
        return Outcome::Same;
    }
    if prefs.changed_at == 0 {
        return Outcome::Same; // never changed here: nothing worth sending
    }
    let doc = json!({
        "schema": 1, "base_version": server_version, "updated_at": prefs.changed_at,
        "device": prefs.instance, "platform": "desktop", "settings": prefs.synced(),
    });
    match c.request("PUT", "/v1/settings", Some(doc.to_string().as_bytes())) {
        Ok((200, b)) | Ok((201, b)) => {
            let v: Value = serde_json::from_slice(&b).unwrap_or(Value::Null);
            Outcome::Sent(
                v.get("version")
                    .and_then(|x| x.as_u64())
                    .unwrap_or(server_version + 1),
            )
        }
        Ok((409, _)) => round_after_conflict(&mut c, prefs),
        Ok((405 | 501, _)) => Outcome::Same,
        Ok((code, _)) => Outcome::Failed(format!("HTTP {code}")),
        Err(e) => Outcome::Failed(e),
    }
}

fn round_after_conflict(c: &mut FileClient, prefs: &Prefs) -> Outcome {
    match c.request("GET", "/v1/settings", None) {
        Ok((200, body)) => {
            let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let version = v.get("version").and_then(|x| x.as_u64()).unwrap_or(0);
            let at = v.get("updated_at").and_then(|x| x.as_u64()).unwrap_or(0);
            if at >= prefs.changed_at {
                Outcome::Take {
                    version,
                    updated_at: at,
                    settings: v.get("settings").cloned().unwrap_or(Value::Null),
                }
            } else {
                Outcome::Failed("设置同步冲突，稍后重试".into())
            }
        }
        _ => Outcome::Failed("设置同步冲突，稍后重试".into()),
    }
}
