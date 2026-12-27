//! Cargo starts a bare executable and Rune's hot runner calls it "server".
//! Enter an app bundle before AppKit registers either name with the Dock.
use rune::raw_window_handle::{HasWindowHandle, RawWindowHandle};
use std::{env, fs, io, os::unix::process::CommandExt, path::Path, process::Command};

const CONTENTS: &str = "browser-ui/Browser.app/Contents";

pub fn launch() -> io::Result<()> {
    let exe = env::current_exe()?;
    let dir = exe.parent().unwrap();
    if dir.ends_with("Contents/MacOS") {
        return Ok(());
    }

    let binary = stage(&exe, dir)?;
    // Preserve the runner's PID, pipes and hot-reload environment.
    Err(Command::new(binary).args(env::args_os().skip(1)).exec())
}

fn stage(exe: &Path, dir: &Path) -> io::Result<std::path::PathBuf> {
    let contents = dir.join(CONTENTS);
    let binary = contents.join("MacOS/Browser");
    fs::create_dir_all(contents.join("MacOS"))?;

    // Publish complete files by rename. The runner may replace its executable
    // on a rebuild while the previous UI is still using its copy.
    let staging = tempfile::tempdir_in(dir)?;
    let plist = staging.path().join("Info.plist");
    fs::write(
        &plist,
        include_str!("Info.plist").replace("@VERSION@", env!("CARGO_PKG_VERSION")),
    )?;
    fs::rename(plist, contents.join("Info.plist"))?;
    let copy = staging.path().join("Browser");
    fs::copy(exe, &copy)?;
    fs::rename(copy, &binary)?;
    Ok(binary)
}

// The standalone MV2 build keeps the host beside Cargo's original executable.
pub fn build_dir(dir: &Path) -> &Path {
    if dir.ends_with(Path::new(CONTENTS).join("MacOS")) {
        dir.ancestors().nth(4).unwrap()
    } else {
        dir
    }
}

unsafe extern "C" {
    fn browser_layer_supported() -> bool;
    fn browser_layer_attach(view: *mut std::ffi::c_void, context: u32) -> bool;
}

// Use only a native AppKit slot. Headless runtimes and unpatched hosts
// keep the ordinary NativeSurface route.
pub fn can_host_layer() -> bool {
    std::env::var("BROWSER_GPU").as_deref() != Ok("0")
        && std::env::var("BROWSER_PAGE_LAYER").as_deref() != Ok("0")
        // SAFETY: queries the class and main thread without dereferencing a view.
        && unsafe { browser_layer_supported() }
}

// Keep the Rune slot mounted across render-widget swaps, even when the
// page bounds and every other part of the window remain unchanged.
pub fn set_page_context(slot: &mut Option<rune::NativeView>, context: u32) -> bool {
    let view = slot.clone().unwrap_or_default();
    let Ok(handle) = view.window_handle() else {
        return false;
    };
    let RawWindowHandle::AppKit(handle) = handle.as_raw() else {
        return false;
    };
    // SAFETY: Rune owns the container for the duration of the call. The
    // container retains the layer, which takes no input or responder focus.
    if !unsafe { browser_layer_attach(handle.ns_view.as_ptr(), context) } {
        return false;
    }
    *slot = Some(view);
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_launchers_stage_browser_and_keep_the_host_path() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        for name in ["browser", "server"] {
            let source = dir.join(name);
            fs::write(&source, name).unwrap();
            let app = stage(&source, dir).unwrap();
            assert!(app.ends_with("Browser.app/Contents/MacOS/Browser"));
            assert_eq!(fs::read_to_string(&app).unwrap(), name);
            assert_eq!(build_dir(app.parent().unwrap()), dir);
            assert_eq!(build_dir(dir), dir);
        }
    }
}
