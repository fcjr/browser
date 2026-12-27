use std::{env, fs, path::PathBuf};

fn main() {
    println!("cargo::rerun-if-changed=src/application.m");
    println!("cargo::rerun-if-changed=../../engines/chromium.json");
    let pin: serde_json::Value =
        serde_json::from_str(include_str!("../../engines/chromium.json")).unwrap();
    assert!(
        pin["patches"].as_array().unwrap().is_empty(),
        "The stock CEF package cannot satisfy a patched build. A matching custom runtime is required."
    );
    let dir = PathBuf::from(env::var_os("DEP_CEF_DLL_WRAPPER_CEF_DIR").expect("CEF SDK directory"));
    println!("cargo::rerun-if-env-changed=BROWSER_MV2_SDK");
    let record = dir.join("browser-build.json");
    if let Some(requested) = env::var_os("BROWSER_MV2_SDK") {
        assert_eq!(
            fs::canonicalize(requested).unwrap(),
            dir.canonicalize().unwrap(),
            "cef-dll-sys selected a different SDK for the MV2 build"
        );
        println!("cargo::rerun-if-changed={}", record.display());
        let build: serde_json::Value = serde_json::from_slice(
            &fs::read(record).expect("MV2 requires a local build record. Run cargo mv2."),
        )
        .unwrap();
        assert_eq!(build["recipe"]["pin"], pin, "MV2 recipe mismatch");
        for patch in ["patches", "cef_patches"]
            .into_iter()
            .flat_map(|key| pin["mv2"][key].as_array().unwrap())
        {
            println!(
                "cargo::rerun-if-changed=../../engines/{}",
                patch.as_str().unwrap()
            );
        }
    } else {
        assert!(!record.exists(), "Use cargo mv2 for the patched SDK");
    }
    let header = dir.join("include/cef_version.h");
    println!("cargo::rerun-if-changed={}", header.display());
    let version = fs::read_to_string(header).expect("read CEF version header");
    for (key, field) in [
        ("CEF_VERSION", "cef_version"),
        ("CEF_COMMIT_HASH", "cef_revision"),
    ] {
        let expected = format!("#define {key} {}", pin[field]);
        assert!(
            version.lines().any(|line| line.trim() == expected),
            "CEF package mismatch, expected {expected}"
        );
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        cc::Build::new()
            .file("src/application.m")
            .include(dir)
            .define("OS_MAC", None)
            .compile("cef_application");
    }
}
