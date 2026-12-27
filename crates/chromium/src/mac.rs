//! Package the development host and sandbox helpers in CEF's required layout.
use cef::{
    args::Args,
    build_util::mac::{BundleInfo, bundle},
    library_loader::LibraryLoader,
    sandbox::Sandbox,
};
use std::{env, fs, os::unix::process::CommandExt, process::Command};

pub fn bootstrap(args: &Args) -> (LibraryLoader, Option<Sandbox>) {
    let exe = env::current_exe().unwrap();
    let dir = exe.parent().unwrap();
    if !dir.ends_with("Contents/MacOS") {
        // cef-rs resolves the framework from CEF_PATH at staging time. A
        // separately invoked custom host must not inherit a stock SDK.
        let sdk = option_env!("BROWSER_MV2_SDK");
        if let Some(path) = sdk
            && env::var_os("CEF_PATH").as_deref() != Some(std::ffi::OsStr::new(path))
        {
            panic!(
                "select custom CEF runtime: {}",
                Command::new(&exe)
                    .env("CEF_PATH", path)
                    .args(env::args_os().skip(1))
                    .exec()
            );
        }
        let root = dir.join("cef-dev");
        let app = root.join("chromium-host.app/Contents/MacOS/chromium-host");
        // Hosts that start together after a rebuild would replace each other's
        // copy. The first stages it. The lock ends with exec.
        let lock = fs::File::create(dir.join("cef-dev.lock")).unwrap();
        lock.lock().expect("lock the staged CEF host");
        let current = fs::metadata(&exe).unwrap().modified().unwrap();
        let staged = fs::read_to_string(root.join(".sdk")).ok();
        if staged.as_deref() != sdk
            || !fs::metadata(&app)
                .and_then(|m| m.modified())
                .is_ok_and(|t| t >= current)
        {
            let staging = tempfile::tempdir_in(dir).unwrap();
            let info = BundleInfo::new(
                "chromium-host",
                "dev.fcjr.browser.chromium",
                "Browser Chromium",
                "en",
                env!("CARGO_PKG_VERSION").parse().unwrap(),
            );
            let host = bundle(
                staging.path(),
                dir,
                "chromium-host",
                "chromium-host",
                None,
                info,
            )
            .expect("stage CEF host");
            // Keep this windowless process out of the Dock from launch. Chromium
            // reserves LSUIElement for helpers nested inside its framework and
            // would resolve the wrong framework path if set on the main host.
            let status = Command::new("/usr/bin/plutil")
                .args(["-insert", "LSBackgroundOnly", "-bool", "YES"])
                .arg(host.join("Contents/Info.plist"))
                .status()
                .expect("configure Chromium as a background agent");
            assert!(status.success(), "could not configure Chromium agent");
            for (key, device) in [
                ("NSCameraUsageDescription", "camera"),
                ("NSMicrophoneUsageDescription", "microphone"),
                ("NSLocationUsageDescription", "location"),
            ] {
                let status = Command::new("/usr/bin/plutil")
                    .args(["-replace", key, "-string"])
                    .arg(format!("Share your {device} with a website you allow."))
                    .arg(host.join("Contents/Info.plist"))
                    .status()
                    .expect("configure Chromium privacy descriptions");
                assert!(status.success(), "could not set {key}");
            }
            if let Some(path) = sdk {
                fs::write(staging.path().join(".sdk"), path).expect("record staged CEF runtime");
            }
            if root.exists() {
                fs::remove_dir_all(&root).unwrap();
            }
            fs::rename(staging.path(), &root).unwrap();
        }
        panic!(
            "launch Chromium host: {}",
            Command::new(app).args(env::args_os().skip(1)).exec()
        );
    }
    let helper = exe.file_name().unwrap() != "chromium-host";
    let sandbox = helper.then(|| {
        let mut sandbox = Sandbox::new();
        sandbox.initialize(args.as_main_args());
        sandbox
    });
    let loader = LibraryLoader::new(&exe, helper);
    assert!(loader.load(), "load CEF");
    if !helper {
        unsafe extern "C" {
            fn browser_host_application();
        }
        // SAFETY: the browser process calls this once on the main thread, before CEF initialization.
        unsafe { browser_host_application() };
    }
    (loader, sandbox)
}
