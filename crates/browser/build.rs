//! Compile the engine in a separate Cargo tree so cef-dll-sys sees the patched SDK
//! before its own build script runs. Never invoke a second build of the Rune UI.
use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    println!("cargo::rerun-if-env-changed=BROWSER_WORKSPACE_ROOT");
    let root = env::var_os("BROWSER_WORKSPACE_ROOT")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../.."));
    #[cfg(target_os = "macos")]
    {
        let layer = root.join("crates/browser/src/page_layer.m");
        println!("cargo::rerun-if-changed={}", layer.display());
        cc::Build::new()
            .file(layer)
            .flag("-fobjc-arc")
            .compile("page_layer");
        for framework in ["AppKit", "QuartzCore"] {
            println!("cargo::rustc-link-lib=framework={framework}");
        }
    }
    for input in [
        "Cargo.toml",
        "Cargo.lock",
        "crates/chromium",
        "crates/protocol",
        "scripts/ublock.py",
        "scripts/build_cef.py",
        "scripts/build_firefox.py",
        "engines",
    ] {
        println!("cargo::rerun-if-changed={}", root.join(input).display());
    }
    for var in ["BROWSER_PYTHON", "BROWSER_MV2_DIR", "BROWSER_MV2_SDK"] {
        println!("cargo::rerun-if-env-changed={var}");
    }
    let python = env::var_os("BROWSER_PYTHON")
        .unwrap_or_else(|| if cfg!(windows) { "python" } else { "python3" }.into());
    if env::var("TARGET").unwrap() == "aarch64-apple-darwin" {
        let output = Command::new(&python)
            .current_dir(&root)
            .args(["-B", "scripts/build_firefox.py"])
            .stderr(std::process::Stdio::inherit())
            .output()
            .expect("stage Firefox");
        assert!(output.status.success(), "failed to stage pinned Firefox");
        let path = String::from_utf8(output.stdout).unwrap();
        println!("cargo::rustc-env=BROWSER_FIREFOX={}", path.trim());
        println!("cargo::rerun-if-changed={}", path.trim());
    }
    let status = Command::new(&python)
        .current_dir(&root)
        .args(["-B", "scripts/ublock.py"])
        .arg(env::var_os("OUT_DIR").unwrap())
        .status()
        .expect("prepare pinned uBlock Origin");
    assert!(
        status.success(),
        "failed to prepare the verified uBlock Origin archives"
    );

    // cargo mv2 already builds both packages against the selected SDK.
    if env::var_os("BROWSER_MV2_SDK").is_some() {
        return;
    }
    let work = root.join(env::var_os("BROWSER_MV2_DIR").unwrap_or_else(|| "deps/mv2".into()));
    // Rune's mirror and regular Cargo builds use different target directories,
    // so Cargo does not serialize their build scripts. Queue them here before
    // the CEF builder takes its own nonblocking workspace lock.
    fs::create_dir_all(&work).expect("create Chromium build directory");
    let host_lock = fs::File::options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(work.join(".cargo-host.lock"))
        .expect("open Chromium host build lock");
    host_lock.lock().expect("wait for Chromium host build");

    let profile = env::var("PROFILE").unwrap();
    let mut build = Command::new(python);
    build
        .current_dir(&root)
        .args(["-B", "scripts/build_cef.py", "--host-only"]);
    if profile == "release" {
        build.arg("--release");
    }
    let status = build.status().expect("build patched Chromium host");
    assert!(status.success(), "patched Chromium host failed to build");
    let host = work
        .join("target")
        .join(profile)
        .join(format!("chromium-host{}", env::consts::EXE_SUFFIX));
    assert!(host.is_file(), "missing patched host at {}", host.display());
    println!("cargo::rerun-if-changed={}", host.display());
    println!("cargo::rustc-env=BROWSER_DEFAULT_HOST={}", host.display());
}
