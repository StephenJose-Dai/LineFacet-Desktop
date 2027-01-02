//! 授权检查 (same as the phone): after the terms, before the login page. Microphone, camera, location and
//! notifications must all be allowed; the login page opens only then.
//!
//! Windows keeps these in the registry (设置 › 隐私和安全性):
//! `…\CapabilityAccessManager\ConsentStore\<microphone|webcam|location>` `Value` = Allow / Deny, for the whole
//! computer (HKLM, needs an administrator), for this user (HKCU) and for desktop apps (HKCU `…\NonPackaged`);
//! notifications are `HKCU\…\PushNotifications` `ToastEnabled`. 同意 switches the user's ones on (what the
//! user may change without an administrator) and then everything is checked again, so a switch that stayed off
//! is shown with a button to its settings page. Read and written with `reg.exe`, without a console window.
//! Other systems have no such switches: only location (its service may be off) is checked there.

use std::process::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Mic,
    Camera,
    Location,
    Notify,
}

pub const ALL: [Kind; 4] = [Kind::Mic, Kind::Camera, Kind::Location, Kind::Notify];

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Mic => "麦克风",
            Kind::Camera => "摄像头",
            Kind::Location => "位置",
            Kind::Notify => "通知",
        }
    }
    pub fn why(self) -> &'static str {
        match self {
            Kind::Mic => "通话时让对方听到你的声音、录制语音消息",
            Kind::Camera => "视频通话",
            Kind::Location => "发送位置、共享实时位置，紧急呼叫时告诉接警员你在哪里",
            Kind::Notify => "来电、新短信和未接来电提醒",
        }
    }
    fn cap(self) -> Option<&'static str> {
        match self {
            Kind::Mic => Some("microphone"),
            Kind::Camera => Some("webcam"),
            Kind::Location => Some("location"),
            Kind::Notify => None,
        }
    }
    fn settings_uri(self) -> &'static str {
        match self {
            Kind::Mic => "ms-settings:privacy-microphone",
            Kind::Camera => "ms-settings:privacy-webcam",
            Kind::Location => "ms-settings:privacy-location",
            Kind::Notify => "ms-settings:notifications",
        }
    }
}

/// What is allowed; `machine_off`: switched off for the whole computer (only an administrator can switch it on).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct State {
    pub allowed: Vec<Kind>,
    pub machine_off: Vec<Kind>,
}

impl State {
    pub fn ok(&self, k: Kind) -> bool {
        self.allowed.contains(&k)
    }
    pub fn all(&self) -> bool {
        ALL.iter().all(|k| self.ok(*k))
    }
    pub fn missing(&self) -> Vec<Kind> {
        ALL.iter().copied().filter(|k| !self.ok(*k)).collect()
    }
}

const STORE: &str =
    r"SOFTWARE\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore";
const PUSH: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\PushNotifications";

/// The data of `reg query <key> /v <name>`: "    Value    REG_SZ    Allow" → "Allow".
pub fn reg_data(out: &str, name: &str) -> Option<String> {
    out.lines().find_map(|l| {
        let mut w = l.split_whitespace();
        (w.next()?.eq_ignore_ascii_case(name)).then_some(())?;
        let _ty = w.next()?;
        Some(w.collect::<Vec<_>>().join(" "))
    })
}

fn quiet(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

fn query(key: &str, name: &str) -> Option<String> {
    let o = quiet(Command::new("reg").args(["query", key, "/v", name]))
        .output()
        .ok()?;
    reg_data(&String::from_utf8_lossy(&o.stdout), name)
}

fn add(key: &str, name: &str, ty: &str, data: &str) {
    let _ = quiet(Command::new("reg").args(["add", key, "/v", name, "/t", ty, "/d", data, "/f"]))
        .output();
}

/// A consent switch, missing = Windows' default (allowed).
fn denied(v: Option<String>) -> bool {
    v.map(|s| s.trim().eq_ignore_ascii_case("Deny"))
        .unwrap_or(false)
}

/// Checks every switch (a few `reg.exe` runs: call it off the UI thread). `location_usable`: the location
/// service itself is on (device.rs).
pub fn check(location_usable: bool) -> State {
    let mut s = State::default();
    for k in ALL {
        let ok = if cfg!(windows) {
            match k.cap() {
                Some(cap) => {
                    let machine = denied(query(&format!(r"HKLM\{STORE}\{cap}"), "Value"));
                    if machine {
                        s.machine_off.push(k);
                    }
                    !machine
                        && !denied(query(&format!(r"HKCU\{STORE}\{cap}"), "Value"))
                        && !denied(query(&format!(r"HKCU\{STORE}\{cap}\NonPackaged"), "Value"))
                }
                None => query(PUSH, "ToastEnabled")
                    .map(|v| v.trim() != "0x0")
                    .unwrap_or(true),
            }
        } else {
            true
        };
        // debug builds only: LF_PERMS_DENY=麦克风,通知 pretends those are off (for screenshots)
        let pretend = cfg!(debug_assertions)
            && std::env::var("LF_PERMS_DENY")
                .map(|v| v.split(',').any(|x| x == k.name()))
                .unwrap_or(false);
        if ok && !pretend && (k != Kind::Location || location_usable) {
            s.allowed.push(k);
        }
    }
    s
}

/// 同意: switch on everything this user may switch on (the computer-wide switches need an administrator).
pub fn grant_all() {
    if !cfg!(windows) {
        return;
    }
    for k in ALL {
        match k.cap() {
            Some(cap) => {
                add(&format!(r"HKCU\{STORE}\{cap}"), "Value", "REG_SZ", "Allow");
                add(
                    &format!(r"HKCU\{STORE}\{cap}\NonPackaged"),
                    "Value",
                    "REG_SZ",
                    "Allow",
                );
            }
            None => add(PUSH, "ToastEnabled", "REG_DWORD", "1"),
        }
    }
}

/// The system page where this switch is.
pub fn open_settings(k: Kind) {
    if cfg!(windows) {
        let _ = quiet(Command::new("cmd").args(["/C", "start", "", k.settings_uri()])).spawn();
    } else if k == Kind::Location {
        crate::device::open_settings();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_reg_output() {
        let out = "\r\nHKEY_CURRENT_USER\\Software\\Microsoft\\Windows\\CurrentVersion\\CapabilityAccessManager\\ConsentStore\\microphone\r\n    Value    REG_SZ    Deny\r\n\r\n";
        assert_eq!(reg_data(out, "Value").as_deref(), Some("Deny"));
        assert!(denied(reg_data(out, "Value")));
        let t = "    ToastEnabled    REG_DWORD    0x0\r\n";
        assert_eq!(reg_data(t, "ToastEnabled").as_deref(), Some("0x0"));
        assert_eq!(
            reg_data("错误: 系统找不到指定的注册表项或值。", "Value"),
            None
        );
        assert!(!denied(None));
    }
    #[test]
    fn state() {
        let s = State {
            allowed: vec![Kind::Mic, Kind::Camera, Kind::Notify],
            machine_off: vec![],
        };
        assert!(!s.all());
        assert_eq!(s.missing(), vec![Kind::Location]);
        // elsewhere only location counts
        if !cfg!(windows) {
            assert!(check(true).all());
            assert_eq!(check(false).missing(), vec![Kind::Location]);
        }
    }
}
