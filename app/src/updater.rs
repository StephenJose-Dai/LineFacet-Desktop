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
    /// download mirrors named in update.json (added to the built-in list)
    pub mirrors: Vec<String>,
}

/// GitHub download mirrors built in (update-mirrors.txt, the same list as the phone): each is a prefix put in
/// front of the full GitHub address. GitHub itself is always tried too. Third-party sites come and go; every
/// download is checked (SHA-256), so a broken one is just skipped.
const BUILT_IN_MIRRORS: &str = include_str!("../../update-mirrors.txt");

fn mirror_ok(m: &str) -> bool {
    let rest = match m.strip_prefix("https://") {
        Some(r) => r,
        None => return false,
    };
    !rest.is_empty()
        && rest
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-/_".contains(c))
        && !rest.starts_with(['.', '/'])
}

/// The GitHub address, then the same address through every mirror (each once).
pub fn sources(url: &str, extra: &[String]) -> Vec<String> {
    let mut out = vec![url.to_string()];
    let lines = BUILT_IN_MIRRORS
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty() && !l.starts_with('#'));
    for m in extra.iter().cloned().chain(lines) {
        let m = m.trim().trim_end_matches('/').to_string();
        let full = format!("{m}/{url}");
        if mirror_ok(&m) && !out.contains(&full) {
            out.push(full);
        }
    }
    out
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
        mirrors: v
            .get("mirrors")
            .and_then(|m| m.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str())
                    .filter(|m| mirror_ok(m))
                    .take(32)
                    .map(String::from)
                    .collect()
            })
            .unwrap_or_default(),
    })
}

/// Read update.json from GitHub and every mirror at once; the newest good answer within a short grace period
/// after the first one wins (a mirror may still hold an older copy).
pub fn check(state: Arc<Mutex<State>>) {
    *state.lock().unwrap() = State::Checking;
    std::thread::spawn(move || {
        let url = format!("https://github.com/{REPO}/releases/latest/download/update.json");
        let list = sources(&url, &[]);
        let (tx, rx) = std::sync::mpsc::channel::<Option<Release>>();
        for u in list.clone() {
            let tx = tx.clone();
            std::thread::spawn(move || {
                let r = ureq::AgentBuilder::new()
                    .timeout_connect(Duration::from_secs(8))
                    .timeout(Duration::from_secs(15))
                    .build()
                    .get(&u)
                    .call()
                    .ok()
                    .and_then(|r| {
                        let mut s = String::new();
                        r.into_reader().take(1 << 20).read_to_string(&mut s).ok()?;
                        parse(&s)
                    });
                let _ = tx.send(r);
            });
        }
        drop(tx);
        let started = std::time::Instant::now();
        let mut first_ok: Option<std::time::Instant> = None;
        let mut best: Option<Release> = None;
        let mut answered = 0;
        while answered < list.len() {
            let wait = match first_ok {
                Some(t) => Duration::from_millis(2500).saturating_sub(t.elapsed()),
                None => Duration::from_secs(16).saturating_sub(started.elapsed()),
            };
            if wait.is_zero() {
                break;
            }
            match rx.recv_timeout(wait) {
                Ok(r) => {
                    answered += 1;
                    if let Some(rel) = r {
                        first_ok.get_or_insert_with(std::time::Instant::now);
                        if best
                            .as_ref()
                            .map(|b| newer(&rel.version, &b.version))
                            .unwrap_or(true)
                        {
                            best = Some(rel);
                        }
                    }
                }
                Err(_) => break,
            }
        }
        *state.lock().unwrap() = match best {
            Some(rel) if newer(&rel.version, env!("CARGO_PKG_VERSION")) => State::Found(rel),
            Some(_) => State::Latest,
            None => State::Failed("检查更新失败：GitHub 和加速源都连不上，请稍后再试".into()),
        };
    });
}

/// Download the installer: GitHub first, then each mirror. A source that fails or stalls is left and the next
/// continues where the file stopped (Range); the whole file is checked against the SHA-256 at the end.
pub fn download(state: Arc<Mutex<State>>, rel: Release) {
    *state.lock().unwrap() = State::Downloading(rel.clone(), 0);
    std::thread::spawn(move || {
        let url = format!(
            "https://github.com/{REPO}/releases/download/{}/{}",
            rel.version, rel.name
        );
        let dir = crate::paths::sub("updates");
        let path = dir.join(&rel.name);
        let part = dir.join(format!("{}.part", rel.name));
        let mut last = String::from("下载失败，请检查网络");
        let mut result: Option<std::path::PathBuf> = None;
        'sources: for round in 0..2 {
            for src in sources(&url, &rel.mirrors) {
                match fetch(&src, &part, &rel, &state) {
                    Ok(true) => {}
                    Ok(false) => continue, // this source stopped early: the next one continues
                    Err(e) => {
                        last = e;
                        continue;
                    }
                }
                // complete: check it
                match sha256_of(&part) {
                    Some(h) if h == rel.sha256 => {
                        if std::fs::rename(&part, &path).is_ok() {
                            result = Some(path.clone());
                        } else {
                            last = "无法保存安装包".into();
                        }
                        break 'sources;
                    }
                    _ => {
                        // a source sent a wrong file: start over from the next one
                        let _ = std::fs::remove_file(&part);
                        last = "安装包校验失败，已换下一个下载源".into();
                    }
                }
            }
            if round == 0 {
                std::thread::sleep(Duration::from_secs(2));
            }
        }
        *state.lock().unwrap() = match result {
            Some(p) => State::Ready(rel, p),
            None => State::Failed(last),
        };
    });
}

/// Append to `part` from `src`, starting where it stops. Ok(true): the file is complete (size reached or the
/// source ended normally); Ok(false): the source stopped early; Err: it refused.
fn fetch(
    src: &str,
    part: &std::path::Path,
    rel: &Release,
    state: &Arc<Mutex<State>>,
) -> Result<bool, String> {
    use std::io::Write;
    let have = std::fs::metadata(part).map(|m| m.len()).unwrap_or(0);
    if rel.size > 0 && have >= rel.size {
        return Ok(true);
    }
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(25))
        .build();
    let mut req = agent.get(src);
    if have > 0 {
        req = req.set("Range", &format!("bytes={have}-"));
    }
    let resp = req.call().map_err(|_| "下载源连不上".to_string())?;
    let mut out = if have > 0 && resp.status() == 206 {
        std::fs::OpenOptions::new()
            .append(true)
            .open(part)
            .map_err(|e| e.to_string())?
    } else {
        std::fs::File::create(part).map_err(|e| e.to_string())? // whole file from the start
    };
    let mut got = if resp.status() == 206 { have } else { 0 };
    let mut reader = resp.into_reader().take(1 << 30);
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
                got += n as u64;
                *state.lock().unwrap() = State::Downloading(rel.clone(), got);
            }
            Err(_) => return Ok(false),
        }
    }
    Ok(rel.size == 0 || got >= rel.size)
}

fn sha256_of(p: &std::path::Path) -> Option<String> {
    let mut f = std::fs::File::open(p).ok()?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Some(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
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
