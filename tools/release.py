#!/usr/bin/env python3
"""Release helper for the build workflow (runs on Linux and Windows runners, stdlib only).

  check VERSION [--latest TAG]   validate VERSION (X.Y.Z, digits; leading zeros are dropped, so
                                 27.0101.1622 becomes 27.101.1622; each part at most 65535) and that it
                                 is newer than the latest published release; prints the clean version
  set-version VERSION            write VERSION into the workspace Cargo.toml, so the binary
                                 (env!("CARGO_PKG_VERSION")), .deb and .rpm all carry it
  notes --version V --notes N --out FILE
                                 write the Release body; literal "\\n" in N becomes a line break
  sums DIR                       write DIR/SHA256SUMS.txt for every file in DIR
"""
import argparse
import hashlib
import os
import re
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SEMVER = re.compile(r"^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$")


def fail(msg):
    # GitHub Actions shows ::error:: lines as annotations.
    print(f"::error::{msg}")
    sys.exit(1)


def parse(v):
    m = SEMVER.match(v)
    return tuple(int(x) for x in m.groups()) if m else None


def clean(v):
    """27.0101.1622 -> 27.101.1622: a leading zero is dropped (Cargo and the .deb/.rpm tools refuse it), so a
    date-style number such as 年.月日.时分 can be typed as it is read. None when it is not three numbers."""
    v = "".join((v or "").split())
    if v[:1] in ("v", "V"):
        v = v[1:]
    parts = v.split(".")
    if len(parts) != 3 or not all(p.isdigit() for p in parts):
        return None
    return ".".join(str(int(p)) for p in parts)


def cmd_check(a):
    v = clean(a.version)
    if not v or not parse(v):
        fail(f"版本号 {a.version!r} 格式不对，应为 主.次.修订 三段数字，例如 0.12.0 或 27.0101.1622")
    if any(int(x) > 65535 for x in v.split(".")):
        # Windows file versions (the .exe and the Inno Setup wizard) allow 0–65535 in each part
        fail(f"版本号 {v} 每一段不能大于 65535（Windows 安装包的限制），例如 27.0101.1622 可以，27.12.270100 不行")
    latest = clean(a.latest or "") or ""
    if latest and parse(latest) and parse(v) <= parse(latest):
        fail(f"版本号 {v} 必须比已发布的最新版本 {latest} 新")
    print(v)


def cmd_set_version(a):
    v = a.version
    if not parse(v):
        fail(f"版本号 {v!r} 格式不对")
    path = os.path.join(ROOT, "Cargo.toml")
    text = open(path, encoding="utf-8").read()
    # Only the [workspace.package] version; member crates inherit it (version.workspace = true).
    new, n = re.subn(
        r'(\[workspace\.package\][^\[]*?\nversion\s*=\s*")[^"]*(")',
        lambda m: m.group(1) + v + m.group(2),
        text,
        count=1,
        flags=re.S,
    )
    if n != 1:
        fail("Cargo.toml 里没找到 [workspace.package] 的 version")
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        f.write(new)
    print(f"Cargo.toml version = {v}")


def cmd_notes(a):
    body = a.notes.replace("\\n", "\n").strip()
    if not body:
        fail("更新内容不能为空")
    lines = [f"## LineFacet Desktop {a.version}", "", body, "", "### 下载", "",
             "| 系统 | x64 | x86 (32 位) | ARM64 |", "|---|---|---|---|",
             "| Windows 10/11 安装包 | `windows-x64-setup.exe` | `windows-x86-setup.exe` | `windows-arm64-setup.exe` |",
             "| Debian/Ubuntu/Deepin/UOS/麒麟 | `amd64.deb` | `i386.deb` | `arm64.deb` |",
             "| RHEL/Fedora/openEuler/麒麟 | `x86_64.rpm` | `i686.rpm` | `aarch64.rpm` |",
             "",
             "Windows：双击安装包，按向导安装（可选只为自己安装，无需管理员）；之后在开始菜单打开。",
             "Linux：`sudo apt install ./文件名.deb` 或 `sudo dnf install ./文件名.rpm`，装好后在应用菜单里打开。",
             "", "下载后可用 `SHA256SUMS.txt` 校验文件完整性。"]
    with open(a.out, "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(lines) + "\n")


def cmd_sums(a):
    names = sorted(n for n in os.listdir(a.dir)
                   if n != "SHA256SUMS.txt" and os.path.isfile(os.path.join(a.dir, n)))
    if not names:
        fail(f"{a.dir} 里没有文件")
    out = []
    for n in names:
        h = hashlib.sha256()
        with open(os.path.join(a.dir, n), "rb") as f:
            for chunk in iter(lambda: f.read(1 << 20), b""):
                h.update(chunk)
        out.append(f"{h.hexdigest()}  {n}")
    with open(os.path.join(a.dir, "SHA256SUMS.txt"), "w", encoding="utf-8", newline="\n") as f:
        f.write("\n".join(out) + "\n")
    print("\n".join(out))


ARCH = {"amd64": "x64", "x86_64": "x64", "x64": "x64", "i386": "x86", "i686": "x86", "x86": "x86",
        "arm64": "arm64", "aarch64": "arm64"}


def cmd_manifest(a):
    """update.json for the app's online update (app/src/updater.rs): one entry per installer."""
    import json
    import re
    files = []
    for n in sorted(os.listdir(a.dir)):
        path = os.path.join(a.dir, n)
        m = (re.fullmatch(r"LineFacet-Desktop_[0-9.]+_windows-(x64|x86|arm64)-setup\.exe", n)
             or re.fullmatch(r"LineFacet-Desktop_[0-9.]+_(amd64|i386|arm64)\.deb", n)
             or re.fullmatch(r"LineFacet-Desktop_[0-9.]+_(x86_64|i686|aarch64)\.rpm", n))
        if not m:
            continue
        kind = "setup" if n.endswith(".exe") else n.rsplit(".", 1)[1]
        h = hashlib.sha256()
        with open(path, "rb") as f:
            for chunk in iter(lambda: f.read(1 << 20), b""):
                h.update(chunk)
        files.append({"platform": "windows" if kind == "setup" else "linux", "arch": ARCH[m.group(1)], "kind": kind,
                      "name": n, "size": os.path.getsize(path), "sha256": h.hexdigest()})
    if not files:
        fail(f"{a.dir} 里没有安装包")
    # download mirrors (update-mirrors.txt), so apps already installed also use the current list
    mirrors = []
    mpath = os.path.join(ROOT, "update-mirrors.txt")
    if os.path.exists(mpath):
        for line in open(mpath, encoding="utf-8"):
            line = line.strip()
            if line and not line.startswith("#") and re.fullmatch(r"https://[A-Za-z0-9.-]+(/[A-Za-z0-9._/-]*)?", line):
                mirrors.append(line.rstrip("/"))
    doc = {"schema": 1, "version": parse(a.version) and a.version, "notes": a.notes.replace("\\n", "\n"), "files": files,
           "mirrors": mirrors}
    with open(os.path.join(a.dir, "update.json"), "w", encoding="utf-8", newline="\n") as f:
        json.dump(doc, f, ensure_ascii=False, indent=1)
    print(f"update.json: {len(files)} 个安装包")


def main():
    p = argparse.ArgumentParser()
    sub = p.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("check"); c.add_argument("version"); c.add_argument("--latest", default="")
    c.set_defaults(fn=cmd_check)
    s = sub.add_parser("set-version"); s.add_argument("version"); s.set_defaults(fn=cmd_set_version)
    n = sub.add_parser("notes"); n.add_argument("--version", required=True)
    n.add_argument("--notes", required=True); n.add_argument("--out", required=True)
    n.set_defaults(fn=cmd_notes)
    h = sub.add_parser("sums"); h.add_argument("dir"); h.set_defaults(fn=cmd_sums)
    m = sub.add_parser("manifest"); m.add_argument("dir"); m.add_argument("--version", required=True)
    m.add_argument("--notes", default=""); m.set_defaults(fn=cmd_manifest)
    a = p.parse_args()
    a.fn(a)


if __name__ == "__main__":
    main()
