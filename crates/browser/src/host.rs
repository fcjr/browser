//! Keep frame reads off Rune's event loop. Drop the receiver before waiting on
//! the host, so a paint already in flight cannot deadlock window teardown.
#[cfg(target_os = "macos")]
mod gpu;

use crate::site_data::{Port, Side, SiteData};
use browser_protocol::{Command, Event, TabId, read, write};
use rune::{
    NativeSurface,
    native_surface::{ByteFrame, ColorInfo, Format},
};
use std::{
    collections::HashMap,
    io::{self, BufReader, Read},
    process::{Child, ChildStdin, Command as Process, Stdio},
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver},
    },
    thread,
};

// On a clean macOS build the first host stages the shared development
// bundle. Keep live browser tests from racing its replacement.
#[cfg(test)]
pub static LIVE_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Default)]
pub struct Payload {
    pub bytes: Vec<u8>,
    #[cfg(target_os = "macos")]
    pub surface: Option<browser_protocol::metal::Surface>,
}
pub type Message = (TabId, Event, Payload);

// Rune's NativeSurface is itself a single-slot mailbox. Publish on the reader
// thread so a window drag can always draw the newest frame without pumping
// UI events or rebuilding the browser chrome. Never import under the map lock.
type Surfaces = Arc<Mutex<HashMap<TabId, NativeSurface>>>;

fn publish(
    target: &NativeSurface,
    event: Event,
    payload: Payload,
    serial: u64,
) -> Result<(), String> {
    match event {
        #[cfg(target_os = "macos")]
        Event::MetalFrame => {
            let surface = payload.surface.ok_or("missing Metal surface")?;
            // SAFETY: the host completed its copy. The lease stays live until
            // Rune finishes the last GPU read, even after the tab closes.
            let frame = unsafe {
                rune::native_surface::GpuFrame::from_iosurface(
                    surface.as_ptr(),
                    ColorInfo::default(),
                )
            }?;
            target.push_gpu_frame(frame.on_release(move || drop(surface)), serial)
        }
        Event::Frame(w, h) => {
            let [width, height] = browser_protocol::presentation_size([w as u32, h as u32]);
            let pixels = extend_edges(&payload.bytes, w as usize, h as usize);
            target.push_bytes(
                ByteFrame::new(
                    width,
                    height,
                    Format::Bgra,
                    ColorInfo::default(),
                    [pixels, Vec::new()],
                ),
                serial,
            )
        }
        _ => unreachable!("only paint events reach a surface"),
    }
}

// Sample across an inset band so a hairline border, a scrollbar or a
// clipped glyph cannot extend through the margin. Match sampleEdges in
// metal.m. A per-channel median rejects sparse foreground colors.
fn edge_color(length: usize, depth: usize, pixel: impl Fn(usize, usize) -> [u8; 4]) -> [u8; 4] {
    let mut channels = [[0; 31]; 4];
    for i in 0..31 {
        let along = (2 * i + 1) * length / 62;
        let inset = depth.saturating_sub(4 + i * 11 % 29);
        for (channel, value) in channels.iter_mut().zip(pixel(along, inset)) {
            channel[i] = value;
        }
    }
    channels.map(|mut values| *values.select_nth_unstable(15).1)
}

fn extend_edges(bytes: &[u8], width: usize, height: usize) -> Vec<u8> {
    let pad = browser_protocol::EDGE_PAD as usize;
    let input = bytes.as_chunks::<4>().0;
    let bottom = edge_color(width, height, |x, y| input[y * width + x]);
    let right = edge_color(height, width, |y, x| input[y * width + x]);
    let stride = (width + pad) * 4;
    let mut output = Vec::with_capacity(stride * (height + pad));
    let side = right.repeat(pad);
    for row in bytes.chunks_exact(width * 4) {
        output.extend_from_slice(row);
        output.extend_from_slice(&side);
    }
    let last = bottom.repeat(width + pad);
    for _ in 0..pad {
        output.extend_from_slice(&last);
    }
    output
}

// Count unique page frames submitted to the GPU, excluding redraws of the
// same surface. Submission time is not physical display presentation time.
#[cfg(debug_assertions)]
pub fn trace_frames(id: TabId, surface: &NativeSurface) {
    #[derive(Default)]
    struct Trace {
        start: Option<std::time::Instant>,
        last: Option<u64>,
        frames: usize,
        reported_gpu: bool,
    }
    let trace = Mutex::new(Trace::default());
    surface.set_observer(Arc::new(move |timing| {
        let mut trace = trace.lock().unwrap();
        if let (Some(start), Some(end)) = (timing.gpu_start_seconds, timing.gpu_end_seconds)
            && !trace.reported_gpu
        {
            trace.reported_gpu = true;
            eprintln!(
                "Rune tab {id} first GPU draw took {:.2} ms",
                (end - start) * 1000.
            );
        }
        if timing.completed_at.is_some() || trace.last == Some(timing.frame_id) {
            return;
        }
        trace.last = Some(timing.frame_id);
        let Some(start) = trace.start else {
            trace.start = Some(timing.submitted_at);
            return;
        };
        trace.frames += 1;
        let seconds = timing
            .submitted_at
            .saturating_duration_since(start)
            .as_secs_f64();
        if seconds >= 1. {
            eprintln!(
                "Rune tab {id} submitted {} new page frames in {seconds:.3}s",
                trace.frames
            );
            trace.frames = 0;
            trace.start = Some(timing.submitted_at);
        }
    }));
}

#[derive(Default, PartialEq)]
struct Layout {
    size: (i32, i32, f32),
    origin: [i32; 2],
}

pub struct Host {
    layouts: HashMap<TabId, Layout>,
    child: Child,
    surfaces: Surfaces,
    pipe: Arc<Mutex<Option<ChildStdin>>>,
    port: Arc<Mutex<Option<Port>>>,
    pub events: Option<Receiver<Message>>,
}
pub fn default_host() -> io::Result<std::path::PathBuf> {
    if let Some(path) = option_env!("BROWSER_DEFAULT_HOST") {
        return Ok(path.into());
    }
    // cargo mv2 builds the host alongside the browser.
    let exe = std::env::current_exe()?;
    let mut dir = exe.parent().unwrap();
    if cfg!(test) && dir.ends_with("deps") {
        dir = dir.parent().unwrap();
    }
    #[cfg(target_os = "macos")]
    let dir = crate::mac::build_dir(dir);
    Ok(dir.join(format!("chromium-host{}", std::env::consts::EXE_SUFFIX)))
}

impl Host {
    pub fn start(
        wake: rune::Waker,
        profile: &crate::profile::Profile,
        packages: &[browser_protocol::ExtensionPackage],
        ublock: Option<&str>,
        private: bool,
        site_data: &SiteData,
        share: bool,
    ) -> io::Result<Self> {
        let exe = std::env::var_os("BROWSER_HOST")
            .map(Into::into)
            .unwrap_or(default_host()?);
        let mut process = Process::new(exe);
        process
            .env("BROWSER_CHROMIUM_PROFILE", profile.root.join("chromium"))
            .env("BROWSER_SITE_DATA", if share { "1" } else { "0" })
            .env_remove("BROWSER_UBLOCK_ID");
        let mut paths = Vec::new();
        if let Some(id) = ublock {
            crate::extensions::install_ublock(&profile.root)?;
            process.env("BROWSER_UBLOCK_ID", id);
        }
        for package in packages.iter().filter(|p| p.enabled) {
            let path = std::path::PathBuf::from(&package.path);
            if path.join("manifest.json").is_file() {
                paths.push(path);
            }
        }
        if private {
            process.env_remove("BROWSER_DEV_EXTENSIONS");
        }
        #[cfg(debug_assertions)]
        if !private && let Some(extra) = std::env::var_os("BROWSER_DEV_EXTENSIONS") {
            paths.extend(std::env::split_paths(&extra));
        }
        // More extensions can arrive at any time, including MV2 ones.
        process.arg("--browser-enable-mv2");
        if !paths.is_empty() {
            let joined = std::env::join_paths(paths).map_err(io::Error::other)?;
            crate::extensions::configure(&mut process, &joined, true)?;
        }
        let host = Self::launch(&mut process, wake)?;
        let pipe = host.pipe.clone();
        *host.port.lock().unwrap() = Some(site_data.connect(Side::Chromium, move |message| {
            let bytes = message.to_string().into_bytes();
            if bytes.len() <= browser_protocol::MAX_SITE_DATA
                && let Some(pipe) = pipe.lock().unwrap().as_mut()
            {
                let _ = write(pipe, 0, Command::SiteData(bytes.len()), &bytes);
            }
        }));
        Ok(host)
    }
    #[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    pub fn launch(process: &mut Process, wake: rune::Waker) -> io::Result<Self> {
        #[cfg(target_os = "macos")]
        let listener = gpu::attach(process);
        let mut child = process
            .env(
                "CEF_PATH",
                option_env!("BROWSER_MV2_SDK")
                    .map(Into::into)
                    .or_else(|| std::env::var_os("CEF_PATH"))
                    .unwrap_or_else(|| env!("CEF_PATH").into()),
            )
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        #[cfg(target_os = "macos")]
        let pid = child.id();
        let pipe = Arc::new(Mutex::new(child.stdin.take()));
        let port = Arc::new(Mutex::new(None::<Port>));
        let site_data = port.clone();
        let mut input = BufReader::new(child.stdout.take().unwrap());
        let (sender, events) = mpsc::sync_channel(3);
        let surfaces = Surfaces::default();
        let targets = surfaces.clone();
        thread::spawn(move || {
            let mut serial = 0;
            while let Ok((id, event)) = read::<Event>(&mut input) {
                let Ok(len) = event.payload_size() else { break };
                let mut bytes = vec![0; len];
                if input.read_exact(&mut bytes).is_err() {
                    break;
                }
                // The broker has its own thread. A large site must not wait
                // for the UI, or hold up its events.
                if matches!(event, Event::SiteData(_)) {
                    if let Some(port) = site_data.lock().unwrap().as_ref() {
                        port.receive(&bytes);
                    }
                    continue;
                }
                // Pair the two channels before queuing. A closed tab can
                // discard its event without desynchronizing other pages.
                #[cfg(target_os = "macos")]
                let surface = if matches!(event, Event::MetalFrame) {
                    let Some(frame) = listener.as_ref().and_then(|port| port.receive(pid, id))
                    else {
                        eprintln!("Invalid or missing Chromium Metal frame");
                        break;
                    };
                    Some(frame)
                } else {
                    None
                };
                let payload = Payload {
                    bytes,
                    #[cfg(target_os = "macos")]
                    surface,
                };
                // Bare host clients can still receive raw frames. Browser
                // tabs register their mailbox before sending Create.
                // Clear any copied fallback frame before a GPU context is
                // reattached. Later paints must win, so do this in pipe order.
                #[cfg(target_os = "macos")]
                if matches!(event, Event::LayerContext(_)) {
                    let surface = targets.lock().unwrap().get(&id).cloned();
                    if let Some(surface) = surface {
                        surface.clear();
                    }
                }
                let target = if event.is_frame() {
                    targets.lock().unwrap().get(&id).cloned()
                } else {
                    None
                };
                if let Some(target) = target {
                    serial += 1;
                    if let Err(error) = publish(&target, event, payload, serial)
                        && sender
                            .send((id, Event::Failure(error), Payload::default()))
                            .is_err()
                    {
                        return;
                    }
                } else if sender.send((id, event, payload)).is_err() {
                    return;
                }
                wake();
            }
            site_data.lock().unwrap().take();
            drop(sender);
            wake();
        });
        Ok(Self {
            layouts: HashMap::new(),
            child,
            surfaces,
            pipe,
            port,
            events: Some(events),
        })
    }
    #[cfg(test)]
    pub fn end_input(&mut self) {
        self.pipe.lock().unwrap().take();
    }

    pub fn attach(&self, id: TabId, surface: &NativeSurface) {
        self.surfaces.lock().unwrap().insert(id, surface.clone());
    }
    // Both layout observers can report the same size. Keep one geometry per
    // surface, including independent DevTools windows and extension popups.
    pub fn layout(
        &mut self,
        id: TabId,
        size: (i32, i32, f32),
        origin: Option<[i32; 2]>,
    ) -> io::Result<()> {
        let last = self.layouts.entry(id).or_default();
        let origin = origin.unwrap_or(last.origin);
        let next = Layout { size, origin };
        if next == *last {
            return Ok(());
        }
        *last = next;
        self.send(id, Command::Resize(size.0, size.1, size.2, origin))
    }

    pub fn send(&mut self, id: TabId, command: Command) -> io::Result<()> {
        if matches!(command, Command::Close) {
            self.layouts.remove(&id);
            self.surfaces.lock().unwrap().remove(&id);
        }
        write(
            self.pipe.lock().unwrap().as_mut().unwrap(),
            id,
            command,
            &[],
        )
    }
}
impl Drop for Host {
    fn drop(&mut self) {
        self.port.lock().unwrap().take();
        self.pipe.lock().unwrap().take();
        self.events.take();
        let _ = self.child.wait();
    }
}

#[cfg(all(test, target_os = "macos"))]
#[test]
#[ignore = "needs a built chromium-host and a Metal desktop"]
fn metal_retina_animation() {
    use browser_protocol::metal::Surface;
    use std::{
        ffi::c_void,
        ptr,
        time::{Duration, Instant},
    };

    // Only the test reads pixels back. Hold one frame while subsequent
    // animation frames exercise the host's IOSurface recycling.
    fn row(s: &Surface, y: usize) -> Vec<[u8; 4]> {
        unsafe extern "C" {
            fn IOSurfaceLock(s: *mut c_void, flags: u32, seed: *mut u32) -> i32;
            fn IOSurfaceUnlock(s: *mut c_void, flags: u32, seed: *mut u32) -> i32;
            fn IOSurfaceGetWidth(s: *mut c_void) -> usize;
            fn IOSurfaceGetHeight(s: *mut c_void) -> usize;
            fn IOSurfaceGetBytesPerRow(s: *mut c_void) -> usize;
            fn IOSurfaceGetBaseAddress(s: *mut c_void) -> *const [u8; 4];
        }
        // SAFETY: a received frame is nonempty BGRA and retained across this read-only lock.
        unsafe {
            assert_eq!(IOSurfaceLock(s.as_ptr(), 1, ptr::null_mut()), 0);
            let stride = IOSurfaceGetBytesPerRow(s.as_ptr());
            assert!(y < IOSurfaceGetHeight(s.as_ptr()));
            let start = IOSurfaceGetBaseAddress(s.as_ptr()).byte_add(y * stride);
            let bgra = std::slice::from_raw_parts(start, IOSurfaceGetWidth(s.as_ptr())).to_vec();
            assert_eq!(IOSurfaceUnlock(s.as_ptr(), 1, ptr::null_mut()), 0);
            bgra
        }
    }

    fn pixel(s: &Surface, x: usize, y: usize) -> [u8; 4] {
        row(s, y)[x]
    }

    let _guard = LIVE_TEST.lock().unwrap();
    let mut host = Host::launch(
        &mut Process::new(default_host().unwrap()),
        std::sync::Arc::new(|| {}),
    )
    .unwrap();
    host.send(
        1,
        Command::Create(
            r#"data:text/html,<body style="background:red">
        <div style="position:fixed;right:0;top:0;bottom:0;width:1px;background:blue"></div>
        <div style="position:fixed;bottom:0;left:0;width:80px;height:1px;background:lime"></div>
        <div style="position:fixed;bottom:-16px;left:100px;color:white;font:32px/32px monospace">Half visible text</div>
        <script>
        let n=0; function paint(){
            document.body.style.background='rgb(255,'+(n++ & 127)+',0)';
            requestAnimationFrame(paint);
        } requestAnimationFrame(paint)</script>"#
                .into(),
        ),
    )
    .unwrap();
    host.send(1, Command::Resize(1160, 680, 2., [0, 0]))
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let receive = |host: &Host| loop {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for Metal frame"
        );
        let (_, event, payload) = host
            .events
            .as_ref()
            .unwrap()
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .unwrap();
        match event {
            Event::MetalFrame => return payload.surface.unwrap(),
            Event::Failure(e) => panic!("{e}"),
            Event::Frame(..) => panic!("unexpected software frame"),
            _ => {}
        }
    };
    let (held, color) = loop {
        let surface = receive(&host);
        let buffer = unsafe {
            rune::native_surface::macos::PixelBuffer::from_iosurface(
                surface.as_ptr(),
                Default::default(),
            )
        }
        .unwrap();
        let color = pixel(&surface, 0, 0);
        if buffer.size().unwrap() == browser_protocol::presentation_size([2320, 1360])
            && matches!(color, [0, _, 255, 255])
        {
            break (surface, color);
        }
    };
    // The last real row cuts through glyphs. No glyph or 1 CSS px border
    // may turn into a streak as Rune exposes the resize margin.
    let [width, height] = browser_protocol::presentation_size([2320, 1360]);
    let x = width as usize - 1;
    let y = height as usize - 1;
    assert_eq!(pixel(&held, 2317, 0), color);
    assert_eq!(pixel(&held, 2318, 0), [255, 0, 0, 255]);
    let last = row(&held, 1359);
    assert!(
        last[200..850].iter().any(|px| px[0] > 200),
        "fixture must clip real glyphs"
    );
    for y in [1360, 1400, y] {
        let streaks = row(&held, y).iter().filter(|&&px| px != color).count();
        assert_eq!(streaks, 0, "foreground pixels repeated into row {y}");
    }
    assert_eq!(pixel(&held, x, 0), color);
    assert_eq!(pixel(&held, 0, 1357), color);
    assert_eq!(pixel(&held, 0, 1358), [0, 255, 0, 255]);

    let start = Instant::now();
    let mut count = 0;
    let mut changed = false;
    while start.elapsed() < Duration::from_secs(2) {
        let frame = receive(&host);
        count += 1;
        if !changed {
            changed = pixel(&frame, 0, 0) != color;
        }
    }
    eprintln!("{count} Metal frames at 2320x1360 in {:?}", start.elapsed());
    assert!(changed && count > 4);
    // Grow horizontally faster than the renderer can repaint. Inspect
    // intermediate buffers too, including the newly exposed bottom edge.
    let mut frames = 0;
    let mut target = 1160;
    loop {
        if target < 1800 {
            for _ in 0..4 {
                target += 20;
                host.send(1, Command::Resize(target, 680, 2., [0, 0]))
                    .unwrap();
            }
        }
        let frame = receive(&host);
        let background = pixel(&frame, 0, 0);
        let bottom = row(&frame, 1360);
        assert!(
            bottom.iter().all(|&px| px == background),
            "text streak during horizontal resize at width {}",
            bottom.len()
        );
        frames += 1;
        if bottom.len() == browser_protocol::presentation_size([3600, 1360])[0] as usize {
            break;
        }
    }
    eprintln!("Checked {frames} Metal frames during rapid horizontal growth");
    assert_eq!(pixel(&held, 0, 0), color);
}

#[test]
fn software_margins_do_not_stretch_clipped_text_or_borders() {
    let (w, h) = (220, 192);
    let dark = [20, 25, 30, 255];
    let light = [245, 240, 235, 255];
    let mut page = vec![light; w * h];
    for (y, row) in page.chunks_exact_mut(w).enumerate() {
        if y >= h - 40 {
            row.fill(dark);
            for x in (0..w).step_by(6) {
                row[x] = light;
            }
        }
        row[w - 1] = [255, 0, 0, 255];
    }
    let pixels = extend_edges(page.as_flattened(), w, h);
    let pixels = pixels.as_chunks::<4>().0;
    let pad = browser_protocol::EDGE_PAD as usize;
    assert_eq!(pixels.len(), (w + pad) * (h + pad));
    for (y, row) in pixels.chunks_exact(w + pad).enumerate() {
        if y < h {
            assert_eq!(&row[..w], &page[y * w..(y + 1) * w]);
            assert!(row[w..].iter().all(|&px| px == light));
        } else {
            assert!(row.iter().all(|&px| px == dark));
        }
    }
    assert!(
        extend_edges(&dark, 1, 1)
            .as_chunks::<4>()
            .0
            .iter()
            .all(|&px| px == dark)
    );
}
