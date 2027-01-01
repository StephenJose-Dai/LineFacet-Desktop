#![cfg_attr(
    all(windows, feature = "gui", not(debug_assertions)),
    windows_subsystem = "windows"
)]
//! LineFacet desktop softphone.
//!
//! Default build is **headless**: it registers and gives a tiny command REPL, so the SIP/RTP/SRTP core
//! can be driven against a real server from a terminal with no display. The **`gui`** feature adds the
//! eframe/egui window plus cpal audio, nokhwa camera and openh264 video; the GitHub Actions release
//! builds with `--features gui`.

#[cfg(feature = "gui")]
mod brands;
#[cfg(feature = "gui")]
mod countries;
#[cfg(feature = "gui")]
mod device;
#[cfg(feature = "gui")]
mod emoji;
#[cfg(feature = "gui")]
mod files;
#[cfg(feature = "gui")]
mod groups;
#[cfg(feature = "gui")]
mod gui;
#[cfg(feature = "gui")]
mod i18n;
#[cfg(feature = "gui")]
mod instance;
#[cfg(feature = "gui")]
mod media;
#[cfg(feature = "gui")]
mod mediaprep;
#[cfg(feature = "gui")]
mod mp3;
#[cfg(feature = "gui")]
mod paths;
#[cfg(feature = "gui")]
mod pinyin;
#[cfg(feature = "gui")]
mod player;
#[cfg(feature = "gui")]
mod prefs;
#[cfg(feature = "gui")]
mod records;
#[cfg(feature = "gui")]
mod sniff;
#[cfg(feature = "gui")]
mod sync;
#[cfg(feature = "gui")]
mod theme;
#[cfg(feature = "gui")]
mod tones;
#[cfg(feature = "gui")]
mod tray;
mod udp;
#[cfg(feature = "gui")]
mod updater;
#[cfg(feature = "gui")]
mod vault;
#[cfg(feature = "gui")]
mod video;
#[cfg(feature = "gui")]
mod voicemail;

use linefacet_engine::call::Account;
use std::net::{SocketAddr, ToSocketAddrs};

/// Read the account from environment variables (used by the headless build and as GUI defaults):
/// LINEFACET_USER, LINEFACET_PASS, LINEFACET_DOMAIN, LINEFACET_SERVER (host:port),
/// LINEFACET_LOCAL_HOST, LINEFACET_LOCAL_PORT.
pub fn account_from_env() -> Option<(Account, SocketAddr)> {
    let user = std::env::var("LINEFACET_USER").ok()?;
    let pass = std::env::var("LINEFACET_PASS").ok()?;
    let domain = std::env::var("LINEFACET_DOMAIN").ok()?;
    let server = std::env::var("LINEFACET_SERVER").ok()?;
    let addr = server.to_socket_addrs().ok()?.next()?;
    let (server_host, server_port) = (addr.ip().to_string(), addr.port());
    let local_host = std::env::var("LINEFACET_LOCAL_HOST").unwrap_or_else(|_| "0.0.0.0".into());
    let local_port = std::env::var("LINEFACET_LOCAL_PORT")
        .ok()
        .and_then(|p| p.parse().ok())
        .unwrap_or(0);
    Some((
        Account {
            user,
            pass,
            domain,
            server_host,
            server_port,
            local_host,
            local_port,
            secure: std::env::var("LINEFACET_SECURE")
                .map(|v| v == "1" || v == "true")
                .unwrap_or(false),
        },
        addr,
    ))
}

fn main() {
    #[cfg(feature = "gui")]
    {
        gui::run();
    }
    #[cfg(not(feature = "gui"))]
    {
        headless();
    }
}

#[cfg(not(feature = "gui"))]
fn headless() {
    use std::io::BufRead;
    println!("LineFacet Desktop {} (headless)", env!("CARGO_PKG_VERSION"));
    let Some((account, server)) = account_from_env() else {
        eprintln!(
            "设置环境变量后再运行：\n  LINEFACET_USER / LINEFACET_PASS / LINEFACET_DOMAIN\n  LINEFACET_SERVER=host:port  [LINEFACET_LOCAL_HOST] [LINEFACET_LOCAL_PORT]\n命令：dial <分机> | video <分机> | conf <分机,分机> | sms <分机> <内容> | answer | vanswer | hangup | quit"
        );
        return;
    };
    let (cmd, events) = match udp::spawn(account, server, udp::Setup::default()) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("无法建立 UDP 传输：{e}");
            return;
        }
    };
    std::thread::spawn(move || {
        for e in events {
            println!("[事件] {e:?}");
        }
    });
    println!("已发送注册请求。输入命令（dial/video/conf/sms/answer/vanswer/hangup/quit）：");
    let stdin = std::io::stdin();
    for line in stdin.lock().lines().map_while(Result::ok) {
        let parts: Vec<&str> = line.trim().splitn(3, ' ').collect();
        match parts.as_slice() {
            ["dial", t] => cmd
                .send(udp::Command::Dial {
                    target: t.to_string(),
                    video: None,
                })
                .ok(),
            ["video", t] => cmd
                .send(udp::Command::Dial {
                    target: t.to_string(),
                    video: Some(40002),
                })
                .ok(),
            ["sms", t, text] => cmd
                .send(udp::Command::Sms {
                    target: t.to_string(),
                    text: text.to_string(),
                    tag: String::new(),
                })
                .ok(),
            // conf 1202,1203 -> one INVITE to 1202*1203 (server-mixed conference, extensions only)
            ["conf", list] => cmd
                .send(udp::Command::DialConference {
                    target: list.replace([',', ' '], "*"),
                    video: None,
                })
                .ok(),
            ["answer"] => cmd.send(udp::Command::Answer { video: None }).ok(),
            ["vanswer"] => cmd.send(udp::Command::Answer { video: Some(40002) }).ok(),
            ["hangup"] => cmd.send(udp::Command::Hangup).ok(),
            ["decline"] => cmd.send(udp::Command::Decline).ok(),
            ["busy"] => cmd
                .send(udp::Command::Reject {
                    code: 486,
                    reason: "Busy Here".into(),
                    note: "busy".into(),
                })
                .ok(),
            ["quit"] | ["exit"] => {
                cmd.send(udp::Command::Quit).ok();
                // give the worker time to sign out (unregister), so calls stop coming to this address
                std::thread::sleep(std::time::Duration::from_millis(1600));
                break;
            }
            [""] => continue,
            _ => {
                eprintln!("未知命令");
                Some(())
            }
        };
    }
}
