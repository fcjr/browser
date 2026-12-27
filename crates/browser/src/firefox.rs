//! One Gecko parent per profile and one carrier window per live tab. On macOS
//! WebRender presents directly through a CAContext. Headless runs stream JPEG.
use super::*;
use crate::site_data::{Port, Side, SiteData};
use browser_protocol::ExtensionCommand;
use std::{
    collections::HashMap,
    io,
    process::Child,
    sync::{Arc, Mutex, mpsc},
    thread,
};

pub const AVAILABLE: bool = option_env!("BROWSER_FIREFOX").is_some();

#[derive(Default, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    #[default]
    Chromium,
    Firefox,
}

impl Engine {
    pub fn name(self) -> &'static str {
        match self {
            Self::Chromium => "Chromium",
            Self::Firefox => "Firefox",
        }
    }

    pub fn other(self) -> Self {
        match self {
            Self::Chromium => Self::Firefox,
            Self::Firefox => Self::Chromium,
        }
    }

    pub fn mark(self) -> &'static rune::Icon {
        match self {
            Self::Chromium => &icons::CHROMIUM,
            Self::Firefox => &icons::FIREFOX,
        }
    }
}

type Size = (i32, i32, f32);
type Targets = Arc<Mutex<HashMap<TabId, (NativeSurface, Size)>>>;

pub struct Firefox {
    child: Child,
    pub events: mpsc::Receiver<host::Message>,
    commands: mpsc::Sender<Vec<u8>>,
    targets: Targets,
    #[cfg(unix)]
    socket: std::os::unix::net::UnixStream,
}

impl Firefox {
    #[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn disconnect(&self) {
        self.socket.shutdown(std::net::Shutdown::Both).unwrap();
    }

    #[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
    pub(super) fn pid(&self) -> u32 {
        self.child.id()
    }

    #[cfg(not(unix))]
    pub fn start(
        _: &profile::Profile,
        _: rune::Waker,
        _: Option<&SiteData>,
        _: Vec<browser_protocol::ExtensionPackage>,
    ) -> io::Result<Self> {
        Err(io::Error::other("Firefox is unavailable on this platform"))
    }

    #[cfg(unix)]
    pub fn start(
        profile: &profile::Profile,
        wake: rune::Waker,
        site_data: Option<&SiteData>,
        packages: Vec<browser_protocol::ExtensionPackage>,
    ) -> io::Result<Self> {
        extensions::install_ublock_xpi(&profile.root)?;
        #[cfg(target_os = "macos")]
        let layers = mac::can_host_layer();
        #[cfg(not(target_os = "macos"))]
        let layers = false;
        let host = Self::launch(profile, wake, layers, site_data)?;
        host.extension(ExtensionCommand::Sync(packages))?;
        Ok(host)
    }

    #[cfg(unix)]
    pub(super) fn launch(
        profile: &profile::Profile,
        wake: rune::Waker,
        layers: bool,
        site_data: Option<&SiteData>,
    ) -> io::Result<Self> {
        use std::{
            io::Write,
            os::{
                fd::AsRawFd,
                unix::{net::UnixStream, process::CommandExt},
            },
            process::{Command, Stdio},
        };
        let exe = option_env!("BROWSER_FIREFOX")
            .ok_or_else(|| io::Error::other("Firefox is unavailable on this platform"))?;
        let root = profile.root.join("firefox");
        std::fs::create_dir_all(&root)?;
        let (socket, child_end) = UnixStream::pair()?;
        let mut writer = socket.try_clone()?;
        let reader = socket.try_clone()?;
        // Gecko's startup caches do not notice a new host script, so clear them
        // once for each staged build.
        let stamp = root.join("runtime");
        let cached = std::fs::read(&stamp).is_ok_and(|last| last == exe.as_bytes());
        let mut process = Command::new(exe);
        if layers {
            process
                .env_remove("MOZ_HEADLESS")
                .env("MOZ_WINDOW_OCCLUSION", "0");
        } else {
            process.arg("-headless").env("MOZ_HEADLESS", "1");
        }
        process
            .args(["-no-remote", "-profile"])
            .arg(&root)
            .args(["-juggler-pipe", "-silent"])
            .args((!cached).then_some("-purgecaches"))
            .env("MOZ_CRASHREPORTER_DISABLE", "1")
            .env(
                "BROWSER_SITE_DATA",
                if site_data.is_some() { "1" } else { "0" },
            )
            .env_remove("MOZ_LOG_FILE")
            .stdin(Stdio::null())
            .stdout(Stdio::null());
        let fd = child_end.as_raw_fd();
        // SAFETY: only async-signal-safe fd operations after fork. Duplicate
        // above the reserved pair first, even if the socket itself is 3 or 4.
        unsafe {
            process.pre_exec(move || {
                let copy = libc::fcntl(fd, libc::F_DUPFD, 5);
                if copy < 0 || libc::dup2(copy, 3) < 0 || libc::dup2(copy, 4) < 0 {
                    return Err(io::Error::last_os_error());
                }
                libc::close(copy);
                Ok(())
            });
        }
        let child = process.spawn()?;
        drop(child_end);
        if !cached {
            std::fs::write(&stamp, exe)?;
        }
        let targets = Targets::default();
        let surfaces = targets.clone();
        let (commands, output) = mpsc::channel::<Vec<u8>>();
        let ack = commands.clone();
        let outbox = commands.clone();
        let port = site_data.map(|data| {
            data.connect(Side::Firefox, move |message| {
                let mut packet = serde_json::json!([0, {"SiteData": message}])
                    .to_string()
                    .into_bytes();
                packet.push(0);
                let _ = outbox.send(packet);
            })
        });
        let (sender, events) = mpsc::sync_channel(64);
        thread::spawn(move || {
            for packet in output {
                if writer.write_all(&packet).is_err() {
                    break;
                }
            }
        });
        thread::spawn(move || {
            if let Err(error) =
                receive(reader, surfaces, ack, &sender, &wake, layers, port.as_ref())
            {
                eprintln!("Firefox IPC stopped ({error})");
            }
            drop(port);
            drop(sender);
            wake();
        });
        Ok(Self {
            child,
            targets,
            commands,
            socket,
            events,
        })
    }

    /// Pages wait for the first list, so extensions see every request.
    pub fn extension(&self, command: ExtensionCommand) -> io::Result<()> {
        self.queue(serde_json::to_vec(&(0, Command::Extension(command)))?)
    }

    fn queue(&self, mut message: Vec<u8>) -> io::Result<()> {
        message.push(0);
        self.commands
            .send(message)
            .map_err(|_| io::Error::other("Firefox disconnected"))
    }

    pub fn send(&self, id: TabId, command: Command, tab: &Tab, size: Size) -> io::Result<()> {
        let message = match command {
            Command::Create(url) => {
                self.targets
                    .lock()
                    .unwrap()
                    .insert(id, (tab.surface.clone(), size));
                serde_json::to_vec(&(id, serde_json::json!({"Create":{"url":url,"size":size}})))?
            }
            Command::Close => {
                self.targets.lock().unwrap().remove(&id);
                serde_json::to_vec(&(id, command))?
            }
            Command::Resize(w, h, scale, _) => {
                let mut targets = self.targets.lock().unwrap();
                let Some((_, previous)) = targets.get_mut(&id) else {
                    return Ok(());
                };
                if *previous == (w, h, scale) {
                    return Ok(());
                }
                *previous = (w, h, scale);
                serde_json::to_vec(&(id, command))?
            }
            _ => serde_json::to_vec(&(id, command))?,
        };
        self.queue(message)
    }
}

#[cfg(unix)]
fn receive(
    reader: impl io::Read,
    targets: Targets,
    ack: mpsc::Sender<Vec<u8>>,
    events: &mpsc::SyncSender<host::Message>,
    wake: &rune::Waker,
    layers: bool,
    site_data: Option<&Port>,
) -> io::Result<()> {
    const SITE_DATA: &[u8] = br#"[0,{"SiteData":"#;
    use std::io::{BufRead, BufReader, Read};
    let mut input = BufReader::new(reader);
    let mut packet = Vec::new();
    let mut serial = 0;
    loop {
        packet.clear();
        if input
            .by_ref()
            .take(browser_protocol::MAX_SITE_DATA as u64)
            .read_until(0, &mut packet)?
            == 0
        {
            return Ok(());
        }
        if packet.pop() != Some(0) {
            return Err(io::Error::other("invalid Firefox packet length"));
        }
        if serial == 0 {
            let handshake = if layers {
                "Gecko/2-layer"
            } else {
                "Gecko/2-jpeg"
            };
            if packet != serde_json::to_vec(&(0, handshake))? {
                return Err(io::Error::other("incompatible Firefox runtime"));
            }
            serial = 1;
            continue;
        }
        if packet.first() == Some(&b'J') {
            if layers {
                return Err(io::Error::other("unexpected JPEG in layer mode"));
            }
            let split = packet
                .iter()
                .position(|c| *c == b':')
                .ok_or_else(|| io::Error::other("missing frame target"))?;
            let id: TabId = serde_json::from_slice(&packet[1..split])?;
            let target = targets.lock().unwrap().get(&id).cloned();
            if let Some((surface, size)) = target {
                serial += 1;
                paint(&surface, &packet[split + 1..], serial, size)?;
                wake();
            }
            if ack.send(format!("[{id},\"Ack\"]\0").into_bytes()).is_err() {
                return Ok(());
            }
        } else if packet.starts_with(SITE_DATA) {
            if let Some(port) = site_data {
                // Strip the envelope instead of parsing a large message twice.
                port.receive(&packet[SITE_DATA.len()..packet.len() - 2]);
            }
        } else {
            let (id, event): (TabId, Event) = serde_json::from_slice(&packet)?;
            if id != 0 && !targets.lock().unwrap().contains_key(&id) {
                continue;
            }
            if events.send((id, event, host::Payload::default())).is_err() {
                return Ok(());
            }
            wake();
        }
    }
}

#[cfg(unix)]
fn paint(
    surface: &NativeSurface,
    encoded: &[u8],
    serial: u64,
    (w, h, scale): Size,
) -> io::Result<()> {
    use base64::{Engine as _, engine::general_purpose::STANDARD};
    use rune::native_surface::{ByteFrame, ColorInfo, Format};
    use zune_jpeg::{
        JpegDecoder,
        zune_core::{bytestream::ZCursor, colorspace::ColorSpace, options::DecoderOptions},
    };
    let jpeg = STANDARD.decode(encoded).map_err(io::Error::other)?;
    let options = DecoderOptions::default()
        .set_max_width(8192)
        .set_max_height(8192)
        .jpeg_set_out_colorspace(ColorSpace::BGRA);
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(jpeg), options);
    decoder.decode_headers().map_err(io::Error::other)?;
    let info = decoder
        .info()
        .ok_or_else(|| io::Error::other("missing JPEG header"))?;
    let (width, height) = (u32::from(info.width), u32::from(info.height));
    // Ignore a frame still in flight from the previous viewport.
    if width != (w as f32 * scale).round().max(10.) as u32
        || height != (h as f32 * scale).round().max(10.) as u32
    {
        return Ok(());
    }
    let bytes = decoder.decode().map_err(io::Error::other)?;
    surface
        .push_bytes(
            ByteFrame::new(
                width,
                height,
                Format::Bgra,
                ColorInfo::default(),
                [bytes, Vec::new()],
            ),
            serial,
        )
        .map_err(io::Error::other)
}

impl Drop for Firefox {
    fn drop(&mut self) {
        #[cfg(unix)]
        let _ = self.socket.shutdown(std::net::Shutdown::Both);
        // Let Gecko flush the profile before releasing its lock. Bound teardown
        // if the parent crashed or stopped processing the pipe.
        let deadline = Instant::now() + Duration::from_secs(4);
        while matches!(self.child.try_wait(), Ok(None)) {
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl State {
    pub fn add_in(&mut self, engine: Engine, tx: &mut Tx) {
        self.menu = None;
        self.open_in_engine("about:blank".into(), engine);
        tx.focus("address", true);
    }

    /// Replace the blank tab that a held ⌘T just opened.
    pub fn switch_new_tab(&mut self, engine: Engine, tx: &mut Tx) {
        self.menu = None;
        tx.focus("address", true);
        let old = self.tab();
        if old.engine == engine || !old.url.is_empty() {
            return;
        }
        let mut tab = Tab::deferred(self.next, "about:blank".into());
        tab.engine = engine;
        if !old.deferred {
            self.send(old.id, Command::Close);
        }
        self.next += 1;
        self.tabs[self.active] = tab;
        self.reveal();
        self.checkpoint();
    }

    pub fn open_in_engine(&mut self, url: String, engine: Engine) {
        // Firefox reports storage in short batches. Collect the last one, so
        // the copy starts with everything its source has written.
        if engine == Engine::Chromium
            && self.firefox.is_some()
            && let Some(data) = &self.site_data
        {
            data.flush(Duration::from_millis(500));
        }
        let mut tab = Tab::deferred(self.next, url);
        tab.engine = engine;
        self.next += 1;
        self.insert_tab(self.tabs.len(), tab);
    }

    pub fn send_firefox(&mut self, index: usize, action: Command) {
        if self.firefox.is_none() && matches!(action, Command::Create(_)) {
            let (Some(profile), Some(wake)) = (&self.profile, &self.wake) else {
                return;
            };
            let packages = self.extensions.packages(Engine::Firefox);
            match Firefox::start(profile, wake.clone(), self.site_data.as_ref(), packages) {
                Ok(host) => self.firefox = Some(host),
                Err(e) => {
                    self.tabs[index].crashed = true;
                    self.error = Some(format!("Could not start Firefox ({e})"));
                    return;
                }
            }
        }
        let tab = &self.tabs[index];
        if let Some(host) = &self.firefox
            && let Err(e) = host.send(tab.id, action, tab, self.viewport)
        {
            self.error = Some(e.to_string());
        }
    }

    pub fn firefox_stopped(&mut self) {
        self.firefox.take();
        self.engine_stopped(Engine::Firefox);
        for tab in &mut self.tabs {
            if tab.engine == Engine::Firefox && !tab.deferred {
                tab.find.dismiss();
                #[cfg(target_os = "macos")]
                {
                    tab.page_view = None;
                }
                tab.crashed = true;
                tab.loading = false;
                tab.spinner_until = None;
            }
        }
    }
}
