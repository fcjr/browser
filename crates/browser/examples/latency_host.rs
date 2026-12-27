//! Launch the same GPU host without starting Rune, a Dock app or a window.
//! scripts/latency/background.py owns the DevTools pipes and closes stdin to quit.
#[cfg(target_os = "macos")]
#[path = "../src/host/gpu.rs"]
mod gpu;

#[cfg(target_os = "macos")]
fn main() -> std::io::Result<()> {
    use std::process::Command;
    let executable = option_env!("BROWSER_DEFAULT_HOST")
        .ok_or_else(|| std::io::Error::other("build the MV2 host"))?;
    let mut host = Command::new(executable);
    let _listener = gpu::attach(&mut host).expect("Metal IPC required for the benchmark");
    let status = host.args(std::env::args_os().skip(1)).status()?;
    assert!(status.success(), "Chromium exited with {status}");
    Ok(())
}

#[cfg(not(target_os = "macos"))]
fn main() {
    panic!("This benchmark requires macOS");
}
