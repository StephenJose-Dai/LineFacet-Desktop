//! What the desktop reports to the server it signs in to — the same headers as the Android client, once the
//! terms are accepted (see assets/terms.txt):
//!   * `X-LineFacet-Device: id=…;brand=…;model=…;os=…;abi=…;app=…;mac=…` with every REGISTER;
//!   * `X-LineFacet-Location: state=on;lat=…;lon=…;acc=…;time=…;src=…` (or `state=off|denied|searching|
//!     unavailable`) with every REGISTER and new call, refreshed about every 5 minutes;
//!   * `Geolocation: <geo:lat,lon;u=acc>` (RFC 6442) on new calls.
//!
//! Location: Windows' own location service (the same switch as "Settings > Privacy > Location"), read
//! with the built-in .NET `GeoCoordinateWatcher` through PowerShell; Linux through GeoClue when installed.
//! Like on the phone the app cannot be used while location is denied or switched off — unless the
//! computer has no location service at all, which is reported as `state=unavailable`.

use std::process::Command;
use std::sync::{Arc, Mutex};

#[derive(Clone, Debug, PartialEq, Default)]
pub struct Fix {
    pub lat: f64,
    pub lon: f64,
    pub acc: f64,
    pub time: u64,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Loc {
    /// Not checked yet.
    Searching,
    On(Fix),
    /// The location service is switched off for the whole computer.
    Off,
    /// LineFacet is not allowed to use location.
    Denied,
    /// This computer has no location service.
    Unavailable,
}

impl Loc {
    /// May the app be used? (Like Android: not while location is denied or off.)
    pub fn usable(&self) -> bool {
        !matches!(self, Loc::Off | Loc::Denied)
    }

    /// `X-LineFacet-Location` value (Android's `Position.report`).
    pub fn report(&self) -> String {
        match self {
            Loc::Searching => "state=searching".into(),
            Loc::Off => "state=off".into(),
            Loc::Denied => "state=denied".into(),
            Loc::Unavailable => "state=unavailable".into(),
            Loc::On(f) => format!(
                "state=on;lat={:.6};lon={:.6};acc={};time={};src=network",
                f.lat,
                f.lon,
                (f.acc.round() as i64).clamp(1, 999_999),
                iso_utc(f.time)
            ),
        }
    }

    /// RFC 5870 `geo:` URI for the Geolocation header, "" without a fix.
    pub fn uri(&self) -> String {
        match self {
            Loc::On(f) => format!(
                "geo:{:.6},{:.6};u={}",
                f.lat,
                f.lon,
                (f.acc.round() as i64).clamp(1, 999_999)
            ),
            _ => String::new(),
        }
    }

    pub fn text(&self) -> String {
        match self {
            Loc::Searching => "正在确定位置…".into(),
            Loc::Off => {
                if cfg!(windows) {
                    "定位服务已关闭：设置 › 隐私和安全性 › 位置，打开“定位服务”".into()
                } else {
                    "定位服务已关闭：请在系统设置的隐私里打开定位服务".into()
                }
            }
            Loc::Denied => {
                if cfg!(windows) {
                    "没有允许使用位置：设置 › 隐私和安全性 › 位置，打开“允许桌面应用访问你的位置”"
                        .into()
                } else {
                    "没有允许 LineFacet 使用位置：请在系统设置的隐私 › 定位服务里允许".into()
                }
            }
            Loc::Unavailable => "暂时定不到位置（电脑没有定位服务，或附近没有可用的信号）".into(),
            Loc::On(f) => format!(
                "{} {:.5}，{} {:.5} · 误差约 {} 米",
                if f.lat < 0.0 { "南纬" } else { "北纬" },
                f.lat.abs(),
                if f.lon < 0.0 { "西经" } else { "东经" },
                f.lon.abs(),
                f.acc.round() as i64
            ),
        }
    }
}

fn iso_utc(t: u64) -> String {
    let days = (t / 86_400) as i64;
    let s = t % 86_400;
    // civil from days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        s / 3600,
        s % 3600 / 60,
        s % 60
    )
}

fn quiet(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console flashing up
    }
    cmd
}

/// Parse `perm=Granted;status=Ready;lat=…;lon=…;acc=…` from the PowerShell probe.
#[cfg_attr(not(windows), allow(dead_code))]
fn parse_windows(out: &str) -> Loc {
    let get = |k: &str| {
        out.split(';')
            .find_map(|p| {
                p.trim()
                    .strip_prefix(&format!("{k}="))
                    .map(|v| v.trim().to_string())
            })
            .unwrap_or_default()
    };
    if get("perm").eq_ignore_ascii_case("denied") {
        return Loc::Denied;
    }
    if get("status").eq_ignore_ascii_case("disabled") {
        return Loc::Off;
    }
    let num = |k: &str| {
        get(k)
            .replace(',', ".")
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite())
    };
    match (num("lat"), num("lon")) {
        (Some(lat), Some(lon))
            if lat.abs() <= 90.0 && lon.abs() <= 180.0 && !(lat == 0.0 && lon == 0.0) =>
        {
            Loc::On(Fix {
                lat,
                lon,
                acc: num("acc").unwrap_or(5000.0).max(1.0),
                time: crate::records::unix_now(),
            })
        }
        _ if out.contains("perm=") => Loc::Searching,
        _ => Loc::Unavailable,
    }
}

/// Ask the system for a position once (takes up to ~25 s; run it off the UI thread). Uses the system's own
/// location service, the way Windows' "Find my device" does: Windows.Devices.Geolocation on Windows (Wi-Fi,
/// GPS, IP), GeoClue2 on Linux. Either asks the user for permission the first time.
pub fn locate() -> Loc {
    #[cfg(windows)]
    {
        match winrt_locate() {
            Some(l) => return l,
            None => return powershell_locate(),
        }
    }
    #[cfg(target_os = "linux")]
    {
        if let Some(l) = geoclue_locate() {
            return l;
        }
        return where_am_i();
    }
    #[allow(unreachable_code)]
    Loc::Unavailable
}

/// Windows.Devices.Geolocation. None when the API itself cannot be used (very old Windows).
#[cfg(windows)]
fn winrt_locate() -> Option<Loc> {
    use windows::Devices::Geolocation::{
        GeolocationAccessStatus, Geolocator, PositionAccuracy, PositionStatus,
    };
    use windows::Foundation::TimeSpan;
    unsafe {
        let _ = windows::Win32::System::WinRT::RoInitialize(
            windows::Win32::System::WinRT::RO_INIT_MULTITHREADED,
        );
    }
    // asks once; afterwards follows Settings > Privacy > Location ("let desktop apps access your location")
    let access = Geolocator::RequestAccessAsync().ok()?.get().ok()?;
    if access == GeolocationAccessStatus::Denied {
        return Some(Loc::Denied);
    }
    let g = Geolocator::new().ok()?;
    let _ = g.SetDesiredAccuracy(PositionAccuracy::High);
    match g.LocationStatus() {
        Ok(s) if s == PositionStatus::Disabled => return Some(Loc::Off),
        Ok(s) if s == PositionStatus::NotAvailable => return Some(Loc::Unavailable),
        _ => {}
    }
    // a position up to 2 minutes old is fine; wait at most 20 s for a new one (100 ns units)
    let age = TimeSpan {
        Duration: 120 * 10_000_000,
    };
    let wait = TimeSpan {
        Duration: 20 * 10_000_000,
    };
    let pos = match g
        .GetGeopositionAsyncWithAgeAndTimeout(age, wait)
        .and_then(|op| op.get())
    {
        Ok(p) => p,
        // E_ACCESSDENIED: switched off for desktop apps
        Err(e) if e.code().0 as u32 == 0x8007_0005 => return Some(Loc::Denied),
        Err(_) => {
            return Some(match g.LocationStatus() {
                Ok(s) if s == PositionStatus::Disabled => Loc::Off,
                _ => Loc::Unavailable,
            })
        }
    };
    let c = pos.Coordinate().ok()?;
    let p = c.Point().ok()?.Position().ok()?;
    if p.Latitude.abs() > 90.0
        || p.Longitude.abs() > 180.0
        || (p.Latitude == 0.0 && p.Longitude == 0.0)
    {
        return Some(Loc::Unavailable);
    }
    Some(Loc::On(Fix {
        lat: p.Latitude,
        lon: p.Longitude,
        acc: c.Accuracy().unwrap_or(5000.0).max(1.0),
        time: crate::records::unix_now(),
    }))
}

/// The older .NET location API through PowerShell (fallback).
#[cfg(windows)]
fn powershell_locate() -> Loc {
    let script = "$ErrorActionPreference='SilentlyContinue';Add-Type -AssemblyName System.Device;\
        $w=New-Object System.Device.Location.GeoCoordinateWatcher([System.Device.Location.GeoPositionAccuracy]::High);\
        $null=$w.TryStart($false,[TimeSpan]::FromSeconds(15));$i=0;\
        while($w.Status -eq 'Initializing' -and $i -lt 30){Start-Sleep -Milliseconds 500;$i++};\
        $c=$w.Position.Location;\
        [Console]::Out.Write(\"perm=$($w.Permission);status=$($w.Status);lat=$($c.Latitude);lon=$($c.Longitude);acc=$($c.HorizontalAccuracy)\");$w.Stop()";
    match quiet(Command::new("powershell.exe").args([
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        script,
    ]))
    .output()
    {
        Ok(o) => match parse_windows(&String::from_utf8_lossy(&o.stdout)) {
            Loc::Searching => Loc::Unavailable, // asked, but no position came: not "still looking" forever
            l => l,
        },
        Err(_) => Loc::Unavailable,
    }
}

/// GeoClue2 over the system D-Bus (GNOME, KDE, Deepin/UOS, Kylin…). The desktop's location agent asks the
/// user the first time ("LineFacet wants to use your location"); the answer is kept by the desktop.
/// None when there is no GeoClue service.
#[cfg(target_os = "linux")]
fn geoclue_locate() -> Option<Loc> {
    use zbus::blocking::{Connection, Proxy};
    use zbus::zvariant::OwnedObjectPath;
    let conn = Connection::system().ok()?;
    let manager = Proxy::new(
        &conn,
        "org.freedesktop.GeoClue2",
        "/org/freedesktop/GeoClue2/Manager",
        "org.freedesktop.GeoClue2.Manager",
    )
    .ok()?;
    let path: OwnedObjectPath = manager.call("GetClient", &()).ok()?;
    let client = Proxy::new(
        &conn,
        "org.freedesktop.GeoClue2",
        path.as_str(),
        "org.freedesktop.GeoClue2.Client",
    )
    .ok()?;
    // the .desktop file name, so the desktop shows LineFacet in its permission list
    if client.set_property("DesktopId", "linefacet").is_err() {
        return Some(Loc::Unavailable);
    }
    let _ = client.set_property("RequestedAccuracyLevel", 8u32); // exact
    if let Err(e) = client.call_method("Start", &()) {
        let t = e.to_string().to_lowercase();
        return Some(if t.contains("denied") || t.contains("not allowed") {
            Loc::Denied
        } else {
            Loc::Off
        });
    }
    let started = std::time::Instant::now();
    let mut result = Loc::Unavailable;
    while started.elapsed() < std::time::Duration::from_secs(25) {
        if let Ok(loc) = client.get_property::<OwnedObjectPath>("Location") {
            if loc.as_str() != "/" {
                if let Ok(p) = Proxy::new(
                    &conn,
                    "org.freedesktop.GeoClue2",
                    loc.as_str(),
                    "org.freedesktop.GeoClue2.Location",
                ) {
                    let lat = p.get_property::<f64>("Latitude").unwrap_or(f64::NAN);
                    let lon = p.get_property::<f64>("Longitude").unwrap_or(f64::NAN);
                    let acc = p.get_property::<f64>("Accuracy").unwrap_or(5000.0);
                    if lat.is_finite() && lon.is_finite() && !(lat == 0.0 && lon == 0.0) {
                        result = Loc::On(Fix {
                            lat,
                            lon,
                            acc: acc.max(1.0),
                            time: crate::records::unix_now(),
                        });
                        break;
                    }
                }
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    let _ = client.call_method("Stop", &());
    Some(result)
}

/// GeoClue's demo client, where it is installed but D-Bus cannot be used directly.
#[cfg(target_os = "linux")]
fn where_am_i() -> Loc {
    for p in [
        "/usr/libexec/geoclue-2.0/demos/where-am-i",
        "/usr/lib/geoclue-2.0/demos/where-am-i",
    ] {
        if std::path::Path::new(p).exists() {
            let o = Command::new("timeout").args(["25", p, "-t", "20"]).output();
            let Ok(o) = o else { break };
            let t = String::from_utf8_lossy(&o.stdout).to_string();
            let num = |k: &str| {
                t.lines()
                    .find_map(|l| l.trim().strip_prefix(k))
                    .and_then(|v| {
                        v.trim()
                            .trim_end_matches('°')
                            .trim_end_matches(" meters")
                            .trim()
                            .parse::<f64>()
                            .ok()
                    })
            };
            return match (num("Latitude:"), num("Longitude:")) {
                (Some(lat), Some(lon)) => Loc::On(Fix {
                    lat,
                    lon,
                    acc: num("Accuracy:").unwrap_or(5000.0),
                    time: crate::records::unix_now(),
                }),
                _ if String::from_utf8_lossy(&o.stderr)
                    .to_lowercase()
                    .contains("denied") =>
                {
                    Loc::Denied
                }
                _ => Loc::Unavailable,
            };
        }
    }
    Loc::Unavailable
}

/// Open the system page where location is switched on / allowed.
pub fn open_settings() {
    if cfg!(windows) {
        let _ =
            quiet(Command::new("cmd").args(["/C", "start", "", "ms-settings:privacy-location"]))
                .spawn();
    } else {
        // GNOME / Deepin / UOS / Kylin settings; KDE; otherwise nothing we can open
        let tries: [(&str, &[&str]); 3] = [
            ("gnome-control-center", &["location"]),
            ("gnome-control-center", &["privacy"]),
            ("systemsettings", &["kcm_location"]),
        ];
        for (cmd, args) in tries {
            if Command::new(cmd).args(args).spawn().is_ok() {
                return;
            }
        }
    }
}

/// Keeps the position fresh: every 5 minutes, or at once when asked.
pub struct Locator {
    pub now: Arc<Mutex<Loc>>,
    wake: std::sync::mpsc::Sender<()>,
}

impl Locator {
    pub fn start() -> Locator {
        let now = Arc::new(Mutex::new(Loc::Searching));
        let (wake, rx) = std::sync::mpsc::channel::<()>();
        let slot = now.clone();
        let _ = std::thread::Builder::new()
            .name("linefacet-location".into())
            .spawn(move || loop {
                let l = locate();
                *slot.lock().unwrap() = l;
                match rx.recv_timeout(std::time::Duration::from_secs(300)) {
                    Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {}
                    Err(_) => return,
                }
            });
        Locator { now, wake }
    }

    pub fn current(&self) -> Loc {
        self.now.lock().unwrap().clone()
    }

    pub fn refresh(&self) {
        let _ = self.wake.send(());
    }
}

// ---------------------------------------------------------------- device report

fn clean(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control() && *c != ';')
        .take(40)
        .collect::<String>()
        .trim()
        .to_string()
}

/// RFC 3986 unreserved stays, everything else %XX (UTF-8), as Android's `Uri.encode`.
fn enc(s: &str) -> String {
    let mut o = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            o.push(b as char);
        } else {
            o.push_str(&format!("%{b:02X}"));
        }
    }
    o
}

fn read(path: &str) -> String {
    std::fs::read_to_string(path)
        .map(|s| s.trim().to_string())
        .unwrap_or_default()
}

fn powershell(cmd: &str) -> String {
    // UTF-8 out: with the console's code page (GBK on Chinese Windows) "·" and Chinese names came out as boxes
    let cmd = format!("[Console]::OutputEncoding=[System.Text.Encoding]::UTF8;{cmd}");
    quiet(Command::new("powershell.exe").args(["-NoProfile", "-NonInteractive", "-Command", &cmd]))
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// The computer's own id (Windows MachineGuid, Linux machine-id), turned into a UUID for LineFacet so the
/// raw system id never leaves the computer. Stays the same after reinstalling the app.
fn device_id(fallback: &str) -> String {
    let raw = if cfg!(windows) {
        powershell("(Get-ItemProperty 'HKLM:\\SOFTWARE\\Microsoft\\Cryptography').MachineGuid")
    } else {
        let m = read("/etc/machine-id");
        if m.is_empty() {
            read("/var/lib/dbus/machine-id")
        } else {
            m
        }
    };
    if raw.len() < 8 {
        return fallback.to_string();
    }
    use sha1::{Digest, Sha1};
    let h = Sha1::digest(format!("LineFacet:{raw}").as_bytes());
    let mut b = [0u8; 16];
    b.copy_from_slice(&h[..16]);
    b[6] = (b[6] & 0x0f) | 0x50;
    b[8] = (b[8] & 0x3f) | 0x80;
    let x: String = b.iter().map(|v| format!("{v:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &x[..8],
        &x[8..12],
        &x[12..16],
        &x[16..20],
        &x[20..]
    )
}

fn maker_model() -> (String, String) {
    if cfg!(windows) {
        let t = powershell("$c=Get-CimInstance Win32_ComputerSystem;[Console]::Out.Write(\"$($c.Manufacturer)|$($c.Model)\")");
        let (a, b) = t.split_once('|').unwrap_or(("", ""));
        (a.to_string(), b.to_string())
    } else {
        (
            read("/sys/class/dmi/id/sys_vendor"),
            read("/sys/class/dmi/id/product_name"),
        )
    }
}

/// The MAC of the network card the computer uses (not virtual or randomised ones).
fn mac() -> String {
    let ok = |m: &str| {
        let h: String = m
            .chars()
            .filter(|c| c.is_ascii_hexdigit())
            .collect::<String>()
            .to_ascii_uppercase();
        let first = u8::from_str_radix(h.get(..2).unwrap_or("02"), 16).unwrap_or(2);
        (h.len() == 12 && h != "000000000000" && first & 2 == 0).then_some(h)
    };
    if cfg!(windows) {
        let t = powershell("(Get-NetAdapter -Physical | Where-Object Status -eq 'Up' | Select-Object -First 1).MacAddress");
        return ok(&t).unwrap_or_default();
    }
    let mut names: Vec<String> = std::fs::read_dir("/sys/class/net")
        .map(|d| {
            d.flatten()
                .map(|e| e.file_name().to_string_lossy().to_string())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    for n in names {
        if n == "lo" || !std::path::Path::new(&format!("/sys/class/net/{n}/device")).exists() {
            continue; // virtual interfaces have no device
        }
        if let Some(m) = ok(&read(&format!("/sys/class/net/{n}/address"))) {
            return m;
        }
    }
    String::new()
}

/// `X-LineFacet-Device` (Android's `DeviceReport.header`). Slow the first time (asks the system): call it
/// off the UI thread and keep the result.
pub fn report(instance: &str) -> String {
    let (brand, model) = maker_model();
    let os = crate::udp::device_info()
        .split("; ")
        .find_map(|p| p.strip_prefix("os=").map(|s| s.to_string()))
        .unwrap_or_default();
    let items = [
        ("id", device_id(instance)),
        ("brand", clean(&brand)),
        ("model", clean(&model)),
        ("os", clean(&os)),
        ("abi", std::env::consts::ARCH.to_string()),
        ("app", env!("CARGO_PKG_VERSION").to_string()),
        ("mac", mac()),
    ];
    items
        .iter()
        .filter(|(_, v)| !v.is_empty())
        .map(|(k, v)| format!("{k}={}", enc(v)))
        .collect::<Vec<_>>()
        .join(";")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn location_reports() {
        let on = Loc::On(Fix {
            lat: 31.230416,
            lon: 121.473701,
            acc: 35.4,
            time: 1_798_646_400,
        });
        assert_eq!(
            on.report(),
            "state=on;lat=31.230416;lon=121.473701;acc=35;time=2026-12-30T16:00:00Z;src=network"
        );
        assert_eq!(on.uri(), "geo:31.230416,121.473701;u=35");
        assert!(!Loc::Denied.usable() && !Loc::Off.usable() && Loc::Unavailable.usable());
        assert_eq!(
            parse_windows("perm=Denied;status=Disabled;lat=NaN;lon=NaN;acc=NaN"),
            Loc::Denied
        );
        assert_eq!(
            parse_windows("perm=Granted;status=Disabled;lat=NaN;lon=NaN;acc=NaN"),
            Loc::Off
        );
        assert_eq!(
            parse_windows("perm=Granted;status=NoData;lat=NaN;lon=NaN;acc=NaN"),
            Loc::Searching
        );
        assert!(
            matches!(parse_windows("perm=Granted;status=Ready;lat=31,2;lon=121,4;acc=60"), Loc::On(f) if f.lat == 31.2)
        );
        assert_eq!(parse_windows(""), Loc::Unavailable);
        assert_eq!(enc("Lenovo 小新"), "Lenovo%20%E5%B0%8F%E6%96%B0");
    }
}

/// What the “本机信息” card shows, like the phone: maker, model, processor, system, device id, MAC, memory
/// and disk (used / total, bytes). Slow on Windows (PowerShell): call it off the UI thread.
pub struct Details {
    pub brand: String,
    pub model: String,
    pub cpu: String,
    pub os: String,
    pub id: String,
    pub mac: String,
    pub ram: (u64, u64),
    pub disk: (u64, u64),
}

pub fn details(instance: &str) -> Details {
    let (brand, model) = maker_model();
    let os = crate::udp::device_info()
        .split("; ")
        .find_map(|p| p.strip_prefix("os=").map(|s| s.to_string()))
        .unwrap_or_default();
    let (cpu, ram, disk) = if cfg!(windows) {
        let t = powershell(
            "$p=(Get-CimInstance Win32_Processor | Select-Object -First 1);$o=Get-CimInstance Win32_OperatingSystem;\
             $d=Get-PSDrive -Name ($env:SystemDrive.TrimEnd(':'));\
             [Console]::Out.Write(\"$($p.Name) · $($p.NumberOfLogicalProcessors)|$($o.TotalVisibleMemorySize)|$($o.FreePhysicalMemory)|$($d.Used)|$($d.Free)\")",
        );
        let f: Vec<&str> = t.split('|').collect();
        let n = |i: usize| {
            f.get(i)
                .and_then(|s| s.trim().parse::<u64>().ok())
                .unwrap_or(0)
        };
        (
            f.first().map(|s| s.trim().to_string()).unwrap_or_default(),
            (n(1).saturating_sub(n(2)) * 1024, n(1) * 1024),
            (n(3), n(3) + n(4)),
        )
    } else {
        let info = read("/proc/cpuinfo");
        let name = info
            .lines()
            .find_map(|l| {
                l.strip_prefix("model name")
                    .and_then(|r| r.split(':').nth(1))
            })
            .or_else(|| {
                info.lines()
                    .find_map(|l| l.strip_prefix("Hardware").and_then(|r| r.split(':').nth(1)))
            })
            .unwrap_or("")
            .trim()
            .to_string();
        let cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(1);
        let mem = read("/proc/meminfo");
        let kb = |k: &str| {
            mem.lines()
                .find_map(|l| l.strip_prefix(k))
                .and_then(|r| r.split_whitespace().next())
                .and_then(|v| v.parse::<u64>().ok())
                .unwrap_or(0)
                * 1024
        };
        let (total, avail) = (kb("MemTotal:"), kb("MemAvailable:"));
        let df = Command::new("df")
            .args(["-kP", &crate::paths::data_dir().display().to_string()])
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).to_string())
            .unwrap_or_default();
        let cols: Vec<u64> = df
            .lines()
            .nth(1)
            .map(|l| {
                l.split_whitespace()
                    .skip(1)
                    .take(3)
                    .filter_map(|v| v.parse().ok())
                    .collect()
            })
            .unwrap_or_default();
        let disk = if cols.len() == 3 {
            (cols[1] * 1024, cols[0] * 1024)
        } else {
            (0, 0)
        };
        (
            format!("{name} · {cores}"),
            (total.saturating_sub(avail), total),
            disk,
        )
    };
    Details {
        brand: clean(&brand),
        model: clean(&model),
        cpu,
        os,
        id: device_id(instance),
        mac: mac(),
        ram,
        disk,
    }
}
