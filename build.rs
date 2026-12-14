fn main() {
    // The DLLs polyrec.exe imports (d3d11, mfplat, dwmapi, ...) load from
    // System32 only (LOAD_LIBRARY_SEARCH_SYSTEM32), not from the exe's own
    // folder first -- where a planted one would otherwise win. See
    // .cargo/config.toml for the C runtime.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    }
    if std::env::var("CARGO_CFG_WINDOWS").is_ok() {
        // The exe's Properties > Details show the same copyright line as the
        // NOTICE file shipped beside it (installer/polyrec.iss repeats it as
        // AppCopyright).
        // Naming any rerun-if-changed file limits reruns to the files named,
        // so the icon is listed too.
        println!("cargo:rerun-if-changed=NOTICE");
        println!("cargo:rerun-if-changed=assets/icon.ico");
        let notice = std::fs::read_to_string("NOTICE").expect("failed to read NOTICE");
        let copyright = notice
            .lines()
            .find(|line| line.starts_with("Copyright"))
            .expect("NOTICE has no Copyright line");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("LegalCopyright", copyright);
        res.set("CompanyName", "yusukensanta");
        res.compile().expect("failed to embed version resource");
    }
}
