//! Windows: embeds the icon (Explorer, taskbar, Alt+Tab) and the version shown in the file's
//! Properties. The version comes from Cargo.toml, which the release workflow sets before building.
//! Other systems need nothing here.

fn main() {
    println!("cargo:rerun-if-changed=../packaging/windows/linefacet.ico");
    #[cfg(windows)]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../packaging/windows/linefacet.ico")
            .set("ProductName", "LineFacet")
            .set("FileDescription", "LineFacet Desktop")
            .set("CompanyName", "戴戴的Linux")
            .set("LegalCopyright", "© 2026 戴戴的Linux · GPL-3.0")
            .set("OriginalFilename", "linefacet.exe");
        if let Err(e) = res.compile() {
            // A missing resource compiler only loses the icon; the program itself still builds.
            println!("cargo:warning=Windows resources not embedded: {e}");
        }
    }
}
