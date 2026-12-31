//! Online update, like the phone: at start (and from "检查更新") read `update.json`, which the release
//! workflow attaches to every GitHub release; when it is newer, download this computer's installer, check
//! its SHA-256, and start it (Windows) or hand it to the system installer (Linux).

use std::io::Read;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use sha2::{Digest, Sha256};

pub const REPO: &str = "StephenJose-Dai/LineFacet-Desktop";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Release {
    pub version: String,
    pub notes: String,
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Idle,
    Checking,
    Latest,
    Found(Release),
    Downloading(Release, u64),
    Ready(Release, std::path::PathBuf),
    Failed(String),
}

/// `0.10.2` > `0.9.9`. Non-numeric parts count as 0.
pub fn newer(a: &str, b: &str) -> bool {
    let p = |s: &str| -> Vec<u64> {
        s.trim_start_matches(['v', 'V'])
            .split(['.', '-'])
            .take(3)
            .map(|x| x.parse().unwrap_or(0))
            .collect()
    };
    p(a) > p(b)
}

/// Which installer this computer needs: (platform, arch, package kind).
fn wanted() -> (&'static str, &'static str, &'static str) {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "arm64",
        _ => "x86",
    };
    if cfg!(windows) {
        return ("windows", arch, "setup");
    }
    let rpm = std::path::Path::new("/etc/redhat-release").exists()
        || std::fs::read_to_string("/etc/os-release")
            .map(|t| {
                t.contains("fedora")
                    || t.contains("rhel")
                    || t.contains("openEuler")
                    || t.contains("suse")
            })
            .unwrap_or(false);
    ("linux", arch, if rpm { "rpm" } else { "deb" })
}

/// Pick our file from update.json.
pub fn parse(text: &str) -> Option<Release> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    if v.get("schema")?.as_u64()? != 1 {
        return None;
    }
    let version = v.get("version")?.as_str()?.to_string();
    let (platform, arch, kind) = wanted();
    let f = v.get("files")?.as_array()?.iter().find(|f| {
        f.get("platform").and_then(|x| x.as_str()) == Some(platform)
            && f.get("arch").and_then(|x| x.as_str()) == Some(arch)
            && f.get("kind").and_then(|x| x.as_str()) == Some(kind)
    })?;
    let name = f.get("name")?.as_str()?.to_string();
    let sha256 = f.get("sha256")?.as_str()?.to_ascii_lowercase();
    let ok_name = !name.is_empty()
        && name.len() < 120
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
        && !name.starts_with('.');
    if !ok_name || sha256.len() != 64 || !sha256.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(Release {
        version,
        notes: v
            .get("notes")
            .and_then(|x| x.as_str())
            .unwrap_or("")
            .to_string(),
        name,
        size: f.get("size").and_then(|x| x.as_u64()).unwrap_or(0),
        sha256,
    })
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(60))
        .build()
}

pub fn check(state: Arc<Mutex<State>>) {
    *state.lock().unwrap() = State::Checking;
    std::thread::spawn(move || {
        let url = format!("https://github.com/{REPO}/releases/latest/download/update.json");
        let r = agent()
            .get(&url)
            .call()
            .ok()
            .and_then(|r| r.into_string().ok());
        *state.lock().unwrap() = match r.as_deref().and_then(parse) {
            Some(rel) if newer(&rel.version, env!("CARGO_PKG_VERSION")) => State::Found(rel),
            Some(_) => State::Latest,
            None => State::Failed("检查更新失败，请稍后再试".into()),
        };
    });
}

pub fn download(state: Arc<Mutex<State>>, rel: Release) {
    *state.lock().unwrap() = State::Downloading(rel.clone(), 0);
    std::thread::spawn(move || {
        let url = format!(
            "https://github.com/{REPO}/releases/download/{}/{}",
            rel.version, rel.name
        );
        let result = (|| -> Result<std::path::PathBuf, String> {
            let resp = agent()
                .get(&url)
                .call()
                .map_err(|_| "下载失败，请检查网络".to_string())?;
            let mut reader = resp.into_reader().take(1 << 30);
            let mut hasher = Sha256::new();
            let dir = crate::paths::sub("updates");
            let path = dir.join(&rel.name);
            let part = dir.join(format!("{}.part", rel.name));
            let mut out = std::fs::File::create(&part).map_err(|e| e.to_string())?;
            let mut buf = vec![0u8; 64 * 1024];
            let mut got = 0u64;
            loop {
                let n = reader
                    .read(&mut buf)
                    .map_err(|_| "下载中断，请重试".to_string())?;
                if n == 0 {
                    break;
                }
                hasher.update(&buf[..n]);
                std::io::Write::write_all(&mut out, &buf[..n]).map_err(|e| e.to_string())?;
                got += n as u64;
                *state.lock().unwrap() = State::Downloading(rel.clone(), got);
            }
            drop(out);
            let hex: String = hasher
                .finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            if hex != rel.sha256 {
                let _ = std::fs::remove_file(&part);
                return Err("安装包校验失败，已删除".into());
            }
            std::fs::rename(&part, &path).map_err(|e| e.to_string())?;
            Ok(path)
        })();
        *state.lock().unwrap() = match result {
            Ok(p) => State::Ready(rel, p),
            Err(e) => State::Failed(e),
        };
    });
}

/// Start the installer. Windows: the setup wizard (it closes LineFacet itself); Linux: the system's
/// package installer.
pub fn install(path: &std::path::Path) -> bool {
    if cfg!(windows) {
        std::process::Command::new(path).spawn().is_ok()
    } else {
        std::process::Command::new("xdg-open")
            .arg(path)
            .spawn()
            .is_ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions_and_manifest() {
        assert!(newer("0.10.0", "0.9.9") && !newer("0.9.0", "0.9.0") && newer("v1.0.0", "0.99.1"));
        let (p, a, k) = wanted();
        let doc = format!(
            r#"{{"schema":1,"version":"9.9.9","notes":"x","files":[{{"platform":"{p}","arch":"{a}","kind":"{k}","name":"LineFacet-Desktop_9.9.9_x.bin","size":3,"sha256":"{}"}}]}}"#,
            "a".repeat(64)
        );
        let r = parse(&doc).unwrap();
        assert_eq!(r.version, "9.9.9");
        assert!(parse(&doc.replace("LineFacet-Desktop_9.9.9_x.bin", "../evil")).is_none());
    }
}
