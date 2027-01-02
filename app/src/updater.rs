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

/// How the download goes (shown as a progress bar, like WavePilot).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Progress {
    pub got: u64,
    pub total: u64,
    /// bytes per second over the last moment
    pub speed: u64,
    /// "直连" / "加速 1"…; empty while the fastest route is being chosen
    pub route: String,
    /// "select" (choosing a route), "download", "retry", "verify"
    pub phase: &'static str,
}

static CANCEL: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Stop the download in progress.
pub fn cancel() {
    CANCEL.store(true, std::sync::atomic::Ordering::Relaxed);
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum State {
    #[default]
    Idle,
    Checking,
    Latest,
    Found(Release),
    Downloading(Release, Progress),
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

/// Download the installer the way WavePilot does: every route (GitHub itself and the mirrors) is tried at
/// once, a little apart, and the first that sends real package data wins (an HTML error page or a wrong size
/// is refused before anything is saved). A route that is too slow in the first seconds, or that breaks, is
/// left and the next continues where the file stopped (Range). The whole file is checked (SHA-256).
pub fn download(state: Arc<Mutex<State>>, rel: Release) {
    use std::sync::atomic::Ordering;
    CANCEL.store(false, Ordering::Relaxed);
    let set = {
        let (state, rel) = (state.clone(), rel.clone());
        move |p: Progress| *state.lock().unwrap() = State::Downloading(rel.clone(), p)
    };
    set(Progress {
        total: rel.size,
        phase: "select",
        ..Default::default()
    });
    std::thread::spawn(move || {
        let url = format!(
            "https://github.com/{REPO}/releases/download/{}/{}",
            rel.version, rel.name
        );
        let dir = crate::paths::sub("updates");
        let path = dir.join(&rel.name);
        let part = dir.join(format!("{}.part", rel.name));
        let _ = std::fs::remove_file(&part);
        let mut routes: Vec<(String, String)> = sources(&url, &rel.mirrors)
            .into_iter()
            .enumerate()
            .map(|(i, u)| {
                (
                    if i == 0 {
                        "直连".to_string()
                    } else {
                        format!("加速 {i}")
                    },
                    u,
                )
            })
            .collect();
        let mut last = String::from("下载失败，请检查网络");
        let mut got: u64 = 0;
        let outcome: Result<(), String> = loop {
            if CANCEL.load(Ordering::Relaxed) {
                break Err("已取消下载".into());
            }
            if routes.is_empty() {
                break Err(format!("所有下载线路都失败了：{last}"));
            }
            set(Progress {
                got,
                total: rel.size,
                phase: if got == 0 && last.starts_with("下载失败") {
                    "select"
                } else {
                    "retry"
                },
                ..Default::default()
            });
            let Some((route, resp, head)) = race(&routes, &rel, got) else {
                routes.clear();
                last = "线路都连不上或返回的不是安装包".into();
                continue;
            };
            routes.retain(|(r, _)| *r != route);
            match pump(
                resp,
                head,
                &part,
                &mut got,
                &rel,
                &route,
                &set,
                !routes.is_empty(),
            ) {
                Ok(()) => break Ok(()),
                Err(e) => last = e,
            }
        };
        let result = outcome.and_then(|_| {
            set(Progress {
                got,
                total: rel.size,
                phase: "verify",
                ..Default::default()
            });
            match sha256_of(&part) {
                Some(h) if h == rel.sha256 => {
                    std::fs::rename(&part, &path).map_err(|_| "无法保存安装包".to_string())
                }
                _ => {
                    let _ = std::fs::remove_file(&part);
                    Err("安装包校验失败（文件不完整或被改动），请重试".to_string())
                }
            }
        });
        *state.lock().unwrap() = match result {
            Ok(()) => State::Ready(rel, path),
            Err(e) => State::Failed(e),
        };
    });
}

type Reader = Box<dyn Read + Send>;

/// Starts every route 450 ms apart; the first whose answer is real package data wins. With `from` > 0 the
/// routes are asked for the rest of the file (206).
fn race(
    routes: &[(String, String)],
    rel: &Release,
    from: u64,
) -> Option<(String, Reader, Vec<u8>)> {
    let (tx, rx) = std::sync::mpsc::channel::<Option<(String, Reader, Vec<u8>)>>();
    let won = Arc::new(std::sync::atomic::AtomicBool::new(false));
    for (i, (route, url)) in routes.iter().cloned().enumerate() {
        let (tx, won, size) = (tx.clone(), won.clone(), rel.size);
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(450 * i as u64));
            if won.load(std::sync::atomic::Ordering::Relaxed) {
                let _ = tx.send(None);
                return;
            }
            let _ = tx.send(probe(&url, size, from).map(|(r, h)| (route, r, h)));
        });
    }
    drop(tx);
    let deadline = std::time::Instant::now() + Duration::from_secs(20 + routes.len() as u64);
    loop {
        let left = deadline.saturating_duration_since(std::time::Instant::now());
        match rx.recv_timeout(left) {
            Ok(Some(w)) => {
                won.store(true, std::sync::atomic::Ordering::Relaxed);
                return Some(w);
            }
            Ok(None) => continue,
            Err(_) => return None,
        }
    }
}

/// Asks one route and reads the first 64 KB: refused when it is not the package (status, size, an HTML page).
fn probe(url: &str, size: u64, from: u64) -> Option<(Reader, Vec<u8>)> {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(6))
        .timeout_read(Duration::from_secs(12))
        .user_agent(concat!(
            "LineFacet-Desktop-Updater/",
            env!("CARGO_PKG_VERSION")
        ))
        .build();
    let mut req = agent.get(url);
    if from > 0 {
        req = req.set("Range", &format!("bytes={from}-"));
    }
    let resp = req.call().ok()?;
    let want = if from > 0 { 206 } else { 200 };
    if resp.status() != want || resp.content_type().starts_with("text/") {
        return None;
    }
    if let Some(len) = resp
        .header("content-length")
        .and_then(|v| v.parse::<u64>().ok())
    {
        if size > 0 && len != size - from {
            return None;
        }
    }
    let mut r: Reader = Box::new(resp.into_reader().take(1 << 31));
    let mut head = Vec::with_capacity(65536);
    let mut buf = [0u8; 16384];
    while head.len() < 65536 {
        match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => head.extend_from_slice(&buf[..n]),
            Err(_) => return None,
        }
    }
    if head.is_empty() || (from == 0 && head[0] == b'<') {
        return None;
    }
    Some((r, head))
}

/// Writes the winning route's data, reporting the speed; gives up on a route that is too slow at first
/// (when others are left) or breaks.
#[allow(clippy::too_many_arguments)]
fn pump(
    mut r: Reader,
    head: Vec<u8>,
    part: &std::path::Path,
    got: &mut u64,
    rel: &Release,
    route: &str,
    set: &dyn Fn(Progress),
    others: bool,
) -> Result<(), String> {
    use std::io::Write;
    let mut out = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(part)
        .map_err(|_| "无法写入安装包".to_string())?;
    let started = std::time::Instant::now();
    let start_got = *got;
    let (mut last_t, mut last_b) = (std::time::Instant::now(), *got);
    let mut speed = 0u64;
    let mut write = |data: &[u8], got: &mut u64| -> Result<(), String> {
        out.write_all(data)
            .map_err(|_| "无法写入安装包".to_string())?;
        *got += data.len() as u64;
        let dt = last_t.elapsed().as_secs_f64();
        if dt >= 0.25 {
            speed = ((*got - last_b) as f64 / dt) as u64;
            last_t = std::time::Instant::now();
            last_b = *got;
            set(Progress {
                got: *got,
                total: rel.size,
                speed,
                route: route.to_string(),
                phase: "download",
            });
        }
        Ok(())
    };
    write(&head, got)?;
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        if CANCEL.load(std::sync::atomic::Ordering::Relaxed) {
            return Err("已取消下载".into());
        }
        if rel.size > 0 && *got >= rel.size {
            return Ok(());
        }
        match r.read(&mut buf) {
            Ok(0) => {
                return if rel.size == 0 || *got >= rel.size {
                    Ok(())
                } else {
                    Err(format!("{route} 线路中断"))
                };
            }
            Ok(n) => write(&buf[..n], got)?,
            Err(_) => return Err(format!("{route} 线路中断")),
        }
        // the first 10 s under 128 KB: too slow, another route continues from here
        if others && started.elapsed() >= Duration::from_secs(10) && *got - start_got < 128 * 1024 {
            return Err(format!("{route} 线路太慢"));
        }
    }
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

    fn serve(body: Vec<u8>, ctype: &'static str) -> String {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let a = l.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((mut c, _)) = l.accept() {
                use std::io::Write;
                let mut b = [0u8; 2048];
                let _ = std::io::Read::read(&mut c, &mut b);
                let _ = write!(c, "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
                let _ = c.write_all(&body);
            }
        });
        format!("http://{a}/f")
    }

    #[test]
    fn probe_takes_only_the_package() {
        let pkg: Vec<u8> = (0..200_000u32).map(|i| (i % 251) as u8 + 1).collect();
        // a mirror's HTML error page with status 200, a wrong size, then the real file
        assert!(probe(
            &serve(b"<html>rate limited</html>".to_vec(), "text/html"),
            0,
            0
        )
        .is_none());
        assert!(probe(
            &serve(b"<!doctype html>".to_vec(), "application/octet-stream"),
            0,
            0
        )
        .is_none());
        assert!(probe(&serve(pkg.clone(), "application/octet-stream"), 12345, 0).is_none());
        let (mut r, head) = probe(
            &serve(pkg.clone(), "application/octet-stream"),
            pkg.len() as u64,
            0,
        )
        .unwrap();
        let mut rest = Vec::new();
        r.read_to_end(&mut rest).unwrap();
        assert_eq!([head, rest].concat(), pkg);
    }
}
