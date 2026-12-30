//! Where the desktop client keeps its files. The installer puts the program in a read-only place (Program
//! Files, /usr/bin), so nothing may be written next to it:
//!   * settings, contacts, call log, messages, stickers, recordings → per-user data directory
//!     (Windows `%APPDATA%\LineFacet`, Linux `$XDG_DATA_HOME/linefacet` = `~/.local/share/linefacet`,
//!     macOS `~/Library/Application Support/LineFacet`);
//!   * received files → the user's Downloads folder, in a `LineFacet` subfolder.

use std::path::PathBuf;

fn home() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" })
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

/// Per-user data directory (created on first use).
pub fn data_dir() -> PathBuf {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .map(|p| p.join("LineFacet"))
    } else if cfg!(target_os = "macos") {
        home().map(|h| h.join("Library/Application Support/LineFacet"))
    } else {
        std::env::var_os("XDG_DATA_HOME")
            .filter(|x| !x.is_empty())
            .map(PathBuf::from)
            .or_else(|| home().map(|h| h.join(".local/share")))
            .map(|p| p.join("linefacet"))
    };
    let dir = base.unwrap_or_else(|| PathBuf::from("."));
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// A subfolder of the data directory, created if missing.
pub fn sub(name: &str) -> PathBuf {
    let d = data_dir().join(name);
    let _ = std::fs::create_dir_all(&d);
    d
}

/// Downloads/LineFacet (XDG_DOWNLOAD_DIR on Linux when set), created if missing.
pub fn downloads() -> PathBuf {
    let base = std::env::var_os("XDG_DOWNLOAD_DIR")
        .filter(|x| !x.is_empty() && !cfg!(windows))
        .map(PathBuf::from)
        .or_else(|| home().map(|h| h.join("Downloads")))
        .unwrap_or_else(data_dir);
    let d = base.join("LineFacet");
    let _ = std::fs::create_dir_all(&d);
    d
}
