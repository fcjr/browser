//! Shared by the windowed app and the windowless latency benchmark.
use browser_protocol::metal::Listener;
use std::process::Command;

unsafe extern "C" {
    fn browser_native_rounded_fill_supported() -> bool;
}

pub fn attach(process: &mut Command) -> Option<Listener> {
    let listener = Listener::attach(process)?;
    // Don't halve main-thread animation cadence on high-refresh displays.
    // Display sync and idle throttling stay enabled.
    if std::env::var("BROWSER_PAGE_LAYER").as_deref() == Ok("0") {
        process.arg("--disable-features=ThrottleMainFrameTo60Hz");
    } else {
        // Wake the renderer locally after idle. Let the GPU acquire the tile
        // during encoding, then flush the batch during frame preparation.
        // Viz validates dependencies separately without a synchronous IPC.
        let mut features = String::from(concat!(
            "--enable-features=BrowserLateWakeDeadline,ManualBeginFrame,",
            "BrowserStreamRaster,BrowserEarlyRasterFlush,BrowserInlineGpuTile,",
            "BrowserReuseShapeRaster,",
            "BrowserPromptOverlayRelease,BrowserLargerGpuTiles,EnableDrDc,SyncPointGraphValidation"
        ));
        // Sending a rounded fill without native color support would allocate
        // an IOSurface for each new color. Enable both halves together.
        // SAFETY: This is a pure OS availability check with no thread affinity.
        if unsafe { browser_native_rounded_fill_supported() } {
            features.push_str(",BrowserRoundedFillQuad,BrowserNativeRoundedFill");
        }
        // Skip Chromium's test variations and keep layer trees in the renderer.
        process
            .arg("--disable-field-trial-config")
            .arg("--disable-features=ThrottleMainFrameTo60Hz,TreesInViz")
            .arg(features);
    }
    Some(listener)
}
