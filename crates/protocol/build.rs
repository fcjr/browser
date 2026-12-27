fn main() {
    #[cfg(target_os = "macos")]
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        // Rune's hot-build mirror may only contain the Rust sources.
        println!("cargo:rerun-if-env-changed=BROWSER_WORKSPACE_ROOT");
        let source = std::env::var_os("BROWSER_WORKSPACE_ROOT")
            .map(|root| std::path::PathBuf::from(root).join("crates/protocol/src/metal.m"))
            .unwrap_or_else(|| "src/metal.m".into());
        println!("cargo:rerun-if-changed={}", source.display());
        cc::Build::new()
            .file(source)
            .flag("-fobjc-arc")
            .compile("browser_metal");
        println!("cargo:rustc-link-lib=bsm");
        for framework in ["Foundation", "IOSurface", "Metal"] {
            println!("cargo:rustc-link-lib=framework={framework}");
        }
    }
}
