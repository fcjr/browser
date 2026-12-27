//! Runs one page through both engines with the same input. See
//! docs/firefox-runtime.md for the results and how to read them.
use super::*;
use crate::{
    firefox::Firefox,
    profile::{Options, Profile},
    site_data::{Policy, SiteData},
};
use browser_protocol::Press;
use std::{
    collections::BTreeMap,
    io::{Read, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant, SystemTime},
};

const SIZE: (i32, i32, f32) = (1160, 748, 2.);
const PAGE: &str = include_str!("../tests/fixtures/performance.html");

fn epoch() -> f64 {
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH);
    now.unwrap().as_secs_f64() * 1000.
}

fn serve(stop: Arc<AtomicBool>) -> (String, std::thread::JoinHandle<()>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("http://{}/", listener.local_addr().unwrap());
    let thread = std::thread::spawn(move || {
        while !stop.load(Ordering::Relaxed) {
            let Ok((mut socket, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            };
            std::thread::spawn(move || {
                let _ = socket.set_nonblocking(false);
                let _ = socket.set_read_timeout(Some(Duration::from_secs(5)));
                if socket.read(&mut [0; 4096]).unwrap_or(0) > 0 {
                    let head = "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close";
                    let len = PAGE.len();
                    let _ = write!(socket, "{head}\r\nContent-Length: {len}\r\n\r\n{PAGE}");
                }
            });
        }
    });
    (origin, thread)
}

enum Process {
    Chromium(Host, std::sync::mpsc::Receiver<host::Message>),
    Firefox(Firefox, Box<Tab>),
}

struct Page {
    process: Process,
    id: TabId,
    url: String,
    step: u32,
    window: std::process::Child,
    // Browser always runs Chromium, and Firefox copies site data from it.
    _companion: Option<Host>,
    _data: SiteData,
}

impl Page {
    fn launch(engine: Engine, url: &str, profile: &Profile, start: &mut Instant) -> Self {
        // Energy Saver limits Chromium to 30 frames per second on a low battery.
        std::fs::write(
            profile.root.join("chromium/Local State"),
            r#"{"performance_tuning":{"battery_saver_mode":{"state":0}}}"#,
        )
        .unwrap();
        let viewer = profile.root.join("layer-host");
        let built = std::process::Command::new("xcrun")
            .args(["clang", "-fobjc-arc", "-framework", "AppKit"])
            .args(["-framework", "QuartzCore", "tests/layer_host.m"])
            .args(["src/page_layer.m", "-o"])
            .arg(&viewer)
            .status()
            .unwrap();
        assert!(built.success());
        let window = std::process::Command::new(viewer)
            .args([SIZE.0.to_string(), SIZE.1.to_string()])
            .stdin(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let policy = Policy {
            share: true,
            separate: Default::default(),
        };
        let data = SiteData::start(None, policy);
        let wake: rune::Waker = Arc::new(|| {});
        *start = Instant::now();
        let mut host = Host::start(wake.clone(), profile, &[], None, true, &data, true).unwrap();
        let mut companion = None;
        let process = match engine {
            Engine::Chromium => {
                let events = host.events.take().unwrap();
                Process::Chromium(host, events)
            }
            Engine::Firefox => {
                std::thread::sleep(Duration::from_secs(1));
                companion = Some(host);
                *start = Instant::now();
                let host = Firefox::launch(profile, wake, true, Some(&data)).unwrap();
                Process::Firefox(host, Box::new(Tab::new(1)))
            }
        };
        let mut page = Self {
            process,
            window,
            id: 0,
            url: url.into(),
            step: 0,
            _companion: companion,
            _data: data,
        };
        page.open();
        page
    }

    fn open(&mut self) {
        self.id += 1;
        self.step = 0;
        let url = self.url.clone();
        self.send(match self.process {
            Process::Chromium(..) => Command::CreateLayer(url),
            Process::Firefox(..) => Command::Create(url),
        });
        if matches!(self.process, Process::Chromium(..)) {
            self.send(Command::Resize(SIZE.0, SIZE.1, SIZE.2, [0, 0]));
        }
        self.send(Command::Visible(true));
    }

    fn send(&mut self, command: Command) {
        match &mut self.process {
            Process::Chromium(host, _) => host.send(self.id, command).unwrap(),
            Process::Firefox(host, tab) => host.send(self.id, command, tab, SIZE).unwrap(),
        }
    }

    fn wait(&mut self, name: &str) -> serde_json::Value {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let events = match &self.process {
                Process::Chromium(_, events) => events,
                Process::Firefox(host, _) => &host.events,
            };
            let (id, event, _) = events
                .recv_timeout(left)
                .unwrap_or_else(|e| panic!("{e} waiting for {name}"));
            match event {
                Event::Title(title) if id == self.id => {
                    let mut parts = title.splitn(3, ' ');
                    if let (Some(kind), Some(step), Some(data)) =
                        (parts.next(), parts.next(), parts.next())
                        && kind == name
                        && step == self.step.to_string()
                    {
                        return serde_json::from_str(data).unwrap();
                    }
                }
                Event::LayerContext(context) => {
                    writeln!(self.window.stdin.as_ref().unwrap(), "{context}").unwrap();
                }
                Event::Failure(e) => panic!("{e}"),
                Event::RendererGone => panic!("page exited"),
                _ => {}
            }
        }
    }

    fn call(&mut self, command: &str, answer: &str) -> serde_json::Value {
        self.step += 1;
        let (name, arg) = command.split_once('=').unwrap_or((command, ""));
        let url = format!("{}?2#{name}-{}={arg}", self.url, self.step);
        self.send(Command::Navigate(url));
        self.wait(answer)
    }

    /// Milliseconds from each send to its handler and to the following frame.
    fn latency(&mut self, events: usize, mut send: impl FnMut(&mut Self, usize)) -> [Vec<f64>; 2] {
        self.call("clear", "cleared");
        std::thread::sleep(Duration::from_millis(150));
        let mut sent = Vec::new();
        for i in 0..events {
            sent.push(epoch());
            send(self, i);
            // Avoid a fixed phase against the display.
            std::thread::sleep(Duration::from_micros(30_000 + (i as u64 * 1733) % 8000));
        }
        let data = self.call("input", "input");
        let origin = data["origin"].as_f64().unwrap();
        let data = data["events"].as_array().unwrap();
        assert!(
            data.len() > events / 2,
            "lost {} events",
            events - data.len()
        );
        [0, 1].map(|part| {
            data.iter()
                .map(|e| {
                    let sent = sent[e[2].as_f64().unwrap() as usize];
                    e[part].as_f64().unwrap() + origin - sent
                })
                .collect()
        })
    }

    fn pids(&self) -> Vec<u32> {
        let root = match &self.process {
            Process::Chromium(host, _) => host.pid(),
            Process::Firefox(host, _) => host.pid(),
        };
        let table = std::process::Command::new("ps")
            .args(["-axo", "pid=,ppid="])
            .output()
            .unwrap();
        let table = String::from_utf8(table.stdout).unwrap();
        let rows: Vec<(u32, u32)> = table
            .lines()
            .filter_map(|l| {
                let mut n = l.split_whitespace().filter_map(|n| n.parse().ok());
                Some((n.next()?, n.next()?))
            })
            .collect();
        let mut pids = vec![root];
        let mut i = 0;
        while i < pids.len() {
            let parent = pids[i];
            pids.extend(rows.iter().filter(|r| r.1 == parent).map(|r| r.0));
            i += 1;
        }
        pids
    }

    /// CPU seconds used and physical footprint in MiB.
    fn usage(&self) -> (f64, f64) {
        self.pids().iter().fold((0., 0.), |(cpu, memory), pid| {
            let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
            // SAFETY: the buffer matches the requested flavor.
            let ok = unsafe {
                libc::proc_pid_rusage(*pid as i32, libc::RUSAGE_INFO_V4, (&raw mut info).cast())
            };
            if ok != 0 {
                return (cpu, memory);
            }
            // Apple silicon counts CPU time in 24 MHz ticks.
            let ticks = (info.ri_user_time + info.ri_system_time) as f64;
            (
                cpu + ticks / 24e6,
                memory + info.ri_phys_footprint as f64 / 1048576.,
            )
        })
    }
}

impl Drop for Page {
    fn drop(&mut self) {
        let _ = self.window.kill();
        let _ = self.window.wait();
    }
}

type Results = BTreeMap<String, [Vec<f64>; 2]>;

fn measure(engine: Engine, url: &str, results: &mut Results) {
    let column = usize::from(engine == Engine::Firefox);
    let mut add = |name: &str, value: f64| {
        results.entry(name.into()).or_default()[column].push(value);
    };
    let profile = Profile::open(&Options::parse(["--temporary".into()]).unwrap()).unwrap();
    let mut launch = |name: &str| {
        let mut start = Instant::now();
        let mut page = Page::launch(engine, url, &profile, &mut start);
        page.wait("ready");
        add(name, start.elapsed().as_secs_f64() * 1000.);
        page
    };
    let first = launch("start: first launch of a profile, ms");
    // Let the engine write its startup caches.
    std::thread::sleep(Duration::from_secs(4));
    drop(first);
    let mut page = launch("start: later launch, ms");
    for n in 0..3 {
        let start = Instant::now();
        page.step = 0;
        page.send(Command::Navigate(format!("{url}?{n}")));
        page.wait("ready");
        add("load: next page, ms", start.elapsed().as_secs_f64() * 1000.);
    }
    page.send(Command::Focus(true));

    let plain = Press::default();
    let (x, y) = (400, 40);
    page.send(Command::Move(x, y));
    let mut latency =
        |page: &mut Page, name: &str, count, send: &mut dyn FnMut(&mut Page, usize)| {
            let [handler, painted] = page.latency(count, send);
            for value in handler {
                add(&format!("input: {name} to handler, ms"), value);
            }
            for value in painted {
                add(&format!("input: {name} to frame, ms"), value);
            }
        };
    latency(&mut page, "mouse move", 40, &mut |p, i| {
        p.send(Command::Move(x + 1 + i as i32, y))
    });
    let mut down = false;
    latency(&mut page, "click", 20, &mut |p, _| {
        if down {
            p.send(Command::Button(x, y, true, plain));
        }
        p.send(Command::Button(x, y, false, plain));
        down = true;
    });
    page.send(Command::Button(x, y, true, plain));
    latency(&mut page, "key", 40, &mut |p, _| {
        p.send(Command::Key(65, 97))
    });

    for (name, block) in [("idle page", 0), ("busy page", 30)] {
        page.call(&format!("frames={block}"), "measuring");
        std::thread::sleep(Duration::from_millis(200));
        let start = Instant::now();
        let mut last = 0.;
        for i in 1..=180 {
            // People move the mouse a little while they scroll.
            if i % 4 == 0 {
                page.send(Command::Move(x + i % 7, y + 200));
            }
            last = epoch();
            page.send(Command::Wheel(x, y + 200, 0, -24));
            let next = start + Duration::from_secs_f64(f64::from(i) / 120.);
            std::thread::sleep(next.saturating_duration_since(Instant::now()));
        }
        std::thread::sleep(Duration::from_millis(1500));
        let data = page.call("stop", "frames");
        let get = |key: &str| data[key].as_f64().unwrap();
        // 180 wheel events of 24 points each.
        add(&format!("scroll: {name}, distance of 4320"), get("y"));
        add(&format!("scroll: {name}, frames per second"), get("fps"));
        add(&format!("scroll: {name}, p95 frame gap, ms"), get("p95"));
        add(&format!("scroll: {name}, frames that moved"), get("moved"));
        add(
            &format!("scroll: {name}, lag behind the last wheel, ms"),
            get("last") - last,
        );
    }
    for name in ["script", "dom", "canvas"] {
        for _ in 0..3 {
            let time = page.call(&format!("work={name}"), "work");
            add(&format!("work: {name}, ms"), time.as_f64().unwrap());
        }
    }
    // Firefox frees what it can after ten seconds without input.
    std::thread::sleep(Duration::from_secs(13));
    let (before, _) = page.usage();
    std::thread::sleep(Duration::from_secs(5));
    let (after, memory) = page.usage();
    add("idle: CPU, % of one core", (after - before) / 5. * 100.);
    add("idle: memory, MiB", memory);
    let start = Instant::now();
    page.open();
    page.wait("ready");
    add("start: new tab, ms", start.elapsed().as_secs_f64() * 1000.);
}

fn percentile(values: &mut [f64], at: f64) -> f64 {
    values.sort_by(f64::total_cmp);
    values[((values.len() - 1) as f64 * at).round() as usize]
}

#[test]
#[ignore = "compares both engines on a graphical macOS desktop for about a minute"]
fn engine_performance() {
    let _guard = host::LIVE_TEST.lock().unwrap();
    // Firefox falls back to a 60 Hz timer while the display sleeps.
    unsafe extern "C" {
        fn CGMainDisplayID() -> u32;
        fn CGDisplayIsAsleep(display: u32) -> i32;
    }
    // SAFETY: these take no pointers.
    let asleep = unsafe { CGDisplayIsAsleep(CGMainDisplayID()) } != 0;
    assert!(!asleep, "wake the display before measuring");
    let mut awake = std::process::Command::new("caffeinate")
        .args(["-d", "-w", &std::process::id().to_string()])
        .spawn()
        .unwrap();
    let rounds = std::env::var("ROUNDS").map_or(2, |n| n.parse().unwrap());
    let stop = Arc::new(AtomicBool::new(false));
    let (url, server) = serve(stop.clone());
    let mut results = Results::new();
    for round in 0..rounds {
        let mut order = [Engine::Chromium, Engine::Firefox];
        if round % 2 == 1 {
            order.reverse();
        }
        for engine in order {
            measure(engine, &url, &mut results);
        }
    }
    stop.store(true, Ordering::Relaxed);
    server.join().unwrap();
    let _ = awake.kill();
    let _ = awake.wait();
    eprintln!("{:52}{:>19}{:>19}", "median (p95)", "Chromium", "Firefox");
    for (name, values) in &mut results {
        let cell =
            |v: &mut Vec<f64>| format!("{:.1} ({:.1})", percentile(v, 0.5), percentile(v, 0.95));
        let [chromium, firefox] = values;
        eprintln!("{name:52}{:>19}{:>19}", cell(chromium), cell(firefox));
    }
}
