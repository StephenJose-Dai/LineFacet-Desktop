//! Windows: embeds the icon (Explorer, taskbar, Alt+Tab) and the version shown in the file's
//! Properties. The version comes from Cargo.toml, which the release workflow sets before building.
//! Every system: compiles the Shine MP3 encoder (native/shine) for recordings in MP3.

fn main() {
    println!("cargo:rerun-if-changed=../packaging/windows/linefacet.ico");
    println!("cargo:rerun-if-changed=native/shine");
    // MP3 recordings (the same Shine encoder as the phone app), only for the window build
    if std::env::var_os("CARGO_FEATURE_GUI").is_some() {
        let mut b = cc::Build::new();
        for e in std::fs::read_dir("native/shine")
            .expect("native/shine")
            .flatten()
        {
            let p = e.path();
            if p.extension().map(|x| x == "c").unwrap_or(false) {
                b.file(p);
            }
        }
        b.include("native/shine").opt_level(2).warnings(false);
        if !b.get_compiler().is_like_msvc() {
            b.flag("-fsigned-char"); // Shine expects signed char (not the default on ARM)
        }
        b.compile("shine");
    }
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
