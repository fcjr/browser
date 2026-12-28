//! Each engine runs its own copy of every extension. Both copies come from one
//! package, and the verified uBlock bundles are always part of the app.
mod control;
mod package;
pub mod store;
pub use control::{Action, Popup, receive};

use std::{env, ffi::OsStr, fs, io, path::Path, process::Command};

/// Give Firefox its build of uBlock. Gecko copies it into its own profile.
pub fn install_ublock_xpi(root: &Path) -> io::Result<()> {
    let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/ublock.xpi"));
    let path = root.join("uBlock0.firefox.xpi");
    if fs::read(&path).is_ok_and(|old| old == bytes) {
        return Ok(());
    }
    let mut file = tempfile::NamedTempFile::new_in(root)?;
    io::Write::write_all(&mut file, bytes)?;
    file.persist(path)?;
    Ok(())
}

/// Refresh the verified code while leaving Chromium's extension data in place.
pub fn install_ublock(root: &Path) -> io::Result<std::path::PathBuf> {
    let bytes = include_bytes!(concat!(env!("OUT_DIR"), "/ublock.zip"));
    let stage = tempfile::tempdir_in(root)?;
    let mut archive = zip::ZipArchive::new(io::Cursor::new(bytes))?;
    archive.extract(stage.path())?;
    let (path, _) = ublock_folder(root)?;
    let old = stage.path().join("previous");
    if path.try_exists()? {
        fs::rename(&path, &old)?;
    }
    if let Err(err) = fs::rename(stage.path().join("uBlock0.chromium"), &path) {
        if old.exists() {
            fs::rename(old, &path)?;
        }
        return Err(err);
    }
    Ok(path)
}

/// Unpacked extensions without a key derive their identity from their path.
fn ublock_folder(root: &Path) -> io::Result<(std::path::PathBuf, String)> {
    use sha2::{Digest, Sha256};
    let path = root.join("uBlock0.chromium");
    let value = path
        .to_str()
        .ok_or_else(|| io::Error::other("Profile path must be Unicode"))?;
    #[cfg(windows)]
    let bytes = {
        let mut normalized = value.to_owned();
        if normalized.as_bytes().get(1) == Some(&b':') {
            normalized[..1].make_ascii_uppercase();
        }
        normalized
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<_>>()
    };
    #[cfg(not(windows))]
    let bytes = value.as_bytes();
    let id = Sha256::digest(bytes)[..16]
        .iter()
        .flat_map(|n| [n >> 4, n & 15])
        .map(|n| (b'a' + n) as char)
        .collect();
    Ok((path, id))
}

pub fn configure(command: &mut Command, paths: &OsStr, supports_mv2: bool) -> io::Result<()> {
    let mut dirs = Vec::new();
    let mut needs_mv2 = false;
    for path in env::split_paths(paths) {
        let invalid = |why: &str| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("BROWSER_DEV_EXTENSIONS entry '{}': {why}", path.display()),
            )
        };
        if path.as_os_str().is_empty() || !path.is_dir() {
            return Err(invalid("expected an unpacked extension directory"));
        }
        // canonicalize() may add a verbatim path prefix on Windows.
        let absolute = std::path::absolute(&path)?;
        let dir = absolute
            .to_str()
            .filter(|s| !s.contains(','))
            .ok_or_else(|| invalid("expected a Unicode path without commas"))?;
        let manifest =
            fs::read(absolute.join("manifest.json")).map_err(|err| invalid(&err.to_string()))?;
        let json: serde_json::Value = serde_json::from_slice(&manifest)
            .map_err(|err| invalid(&format!("invalid manifest.json ({err})")))?;
        match json["manifest_version"].as_u64() {
            Some(3) => {}
            Some(2) if supports_mv2 => needs_mv2 = true,
            Some(2) => return Err(invalid("Manifest V2 requires a patched Chromium host")),
            _ => return Err(invalid("unsupported or missing manifest_version")),
        }
        dirs.push(dir.to_owned());
    }
    if dirs.is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "empty extension list",
        ));
    }
    if needs_mv2 {
        command.arg("--browser-enable-mv2");
    }
    command.arg(format!("--load-extension={}", dirs.join(",")));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::host::Host;
    use browser_protocol::{Command as Action, Event};
    use std::{
        io::{BufRead, BufReader, Write},
        net::{TcpListener, TcpStream},
        path::{Path, PathBuf},
        sync::{Arc, mpsc},
        thread,
        time::{Duration, Instant},
    };

    // Starting an engine with uBlock can take most of this on a busy disk.
    const LIMIT: Duration = Duration::from_secs(120);

    fn fixture(version: u8) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("tests/extensions/chromium-mv{version}"))
    }

    #[test]
    fn mv2_needs_both_a_custom_host_and_a_v2_manifest() {
        let mut mixed = Command::new("unused");
        let paths = env::join_paths([fixture(3), fixture(2)]).unwrap();
        configure(&mut mixed, &paths, true).unwrap();
        assert!(mixed.get_args().any(|arg| arg == "--browser-enable-mv2"));
        let mut modern = Command::new("unused");
        configure(&mut modern, fixture(3).as_os_str(), true).unwrap();
        assert!(!modern.get_args().any(|arg| arg == "--browser-enable-mv2"));
    }

    #[test]
    fn reject_unsupported_extensions_before_starting_chromium() {
        for paths in [
            env::join_paths([fixture(3), fixture(2)]).unwrap(),
            fixture(3).join("manifest.json").into_os_string(),
            "".into(),
        ] {
            let mut command = Command::new("unused");
            assert!(configure(&mut command, &paths, false).is_err());
            assert_eq!(command.get_args().count(), 0);
        }
    }

    // Both requests would succeed without extension filtering. Check that
    // /allowed reaches the server while /blocked never leaves the browser.
    const PAGE: &str = r#"<title>Fixture</title><body><script>
      fetch('/allowed').then(() => {
        document.title = 'allowed';
        return fetch('/blocked').then(() => 'unfiltered', () => 'filtered');
      }).then(result => {
        document.title = 'page ' + result;
        document.body.dataset.filter = result;
      }).catch(error => document.title = 'allowed failed ' + error);
    </script>"#;

    #[test]
    #[ignore = "requires a built Chromium host and graphical desktop"]
    fn chrome_extensions_in_two_tabs() {
        let _guard = crate::host::LIVE_TEST.lock().unwrap();
        let host = crate::host::default_host().unwrap();
        check(host.clone(), 3);
        check(host, 2);
    }

    fn serve(mut socket: TcpStream, requests: mpsc::Sender<String>) -> io::Result<()> {
        // A socket can inherit the listener's nonblocking mode on macOS.
        // Chromium may also preconnect before it has a request to send.
        socket.set_nonblocking(false)?;
        socket.set_read_timeout(Some(Duration::from_secs(3)))?;
        let mut buffer = BufReader::new(&socket);
        let mut line = String::new();
        buffer.read_line(&mut line)?;
        let Some(path) = line.split_whitespace().nth(1) else {
            return Ok(());
        };
        let (mime, page) = match path {
            "/reload" => (
                "text/html",
                r#"<!doctype html><body><script>
                const n = sessionStorage.n = Number(sessionStorage.n || 0) + 1;
                document.body.style.background = n % 2 ? "red" : "blue";
                requestAnimationFrame(() => requestAnimationFrame(() => {
                    document.title = "paint-" + n + ":" + innerWidth + "x" + innerHeight;
                }));
            </script>"#,
            ),
            "/slow" => {
                thread::sleep(Duration::from_secs(1));
                ("text/html", "<title>Too late</title>")
            }
            "/firefox-gpu" => (
                "text/html",
                r#"<!doctype html>
                <style>body{margin:0} canvas{display:block;width:100vw;height:100vh}</style>
                <canvas width=128 height=128></canvas><script>
                const gl=document.querySelector("canvas").getContext("webgl2");
                let clicked=false;
                function draw(){
                    gl.disable(gl.SCISSOR_TEST);
                    gl.clearColor(0,clicked?1:0,clicked?0:1,1);
                    gl.clear(gl.COLOR_BUFFER_BIT);
                    gl.enable(gl.SCISSOR_TEST);
                    gl.scissor(0,112,128,16);
                    gl.clearColor(1,0,0,1);
                    gl.clear(gl.COLOR_BUFFER_BIT);
                    document.title=[innerWidth,innerHeight<200?"docked":innerHeight,clicked,document.hidden].join("/");
                }
                onclick=()=>{clicked=true;draw()};
                onload=onresize=document.onvisibilitychange=draw;
                </script>"#,
            ),
            "/engines" => (
                "text/html",
                r#"<!doctype html><body style="margin:0;background:green;height:4000px">
                <input style="width:150px;height:40px">Sample Sample
                <script>
                onload=onresize=()=>document.title=innerHeight<200?"docked":[navigator.userAgent.includes("Firefox/")?"gecko":"chromium",innerWidth,devicePixelRatio].join("/");
                oninput=e=>document.title="typed/"+e.target.value+"/"+e.isTrusted;
                // Stay busy from the first click until all 20 letters arrive.
                const busy=()=>{
                    for(const end=performance.now()+20;performance.now()<end;);
                    if(document.querySelector("input").value.length<20)setTimeout(busy);
                };
                addEventListener("mousedown",busy,{once:true});
                onscroll=()=>document.title="scrolled/"+scrollY;
                </script>"#,
            ),
            "/keys" => (
                "text/html",
                r#"<!doctype html><script>
                onload = onresize = () => {
                    document.title = performance.getEntriesByType("navigation")[0].type +
                        "/" + Math.round(devicePixelRatio * 100);
                };
            </script>"#,
            ),
            "/links" => ("text/html", include_str!("../tests/fixtures/links.html")),
            "/control.js" => ("application/javascript", "window.control = true;"),
            "/ads/cbr.js" => ("application/javascript", "window.leaked = true;"),
            "/upload" => (
                "text/html",
                r#"<!doctype html><input id=upload type=file>
                <script>setInterval(() => {
                    const f = document.querySelector('input').files[0];
                    document.title = f ? f.name+"/"+f.size : "empty";
                }, 50)</script>"#,
            ),
            "/editors" => ("text/html", include_str!("../tests/fixtures/editors.html")),
            "/child" => ("text/html", include_str!("../tests/fixtures/child.html")),
            "/nested" => ("text/html", include_str!("../tests/fixtures/nested.html")),
            "/draft" => ("text/html", include_str!("../tests/fixtures/draft.html")),
            "/permission" => (
                "text/html",
                r#"<!doctype html><title>loading</title><body style="margin:0;height:100vh" onload="requestAnimationFrame(()=>requestAnimationFrame(()=>document.title='ready'))"
                onclick="document.title='clicked';Notification.requestPermission().then(v=>document.title=v)">Request</body>"#,
            ),
            "/persist" => ("text/html", STORAGE_PAGE),
            _ if path.starts_with("/history/") => (
                "text/html",
                r#"
                <!doctype html><body style="width:4000px;height:6000px">
                <script>
                function report() {
                    document.title = [location.pathname, scrollX, scrollY, history.length].join(':');
                }
                onscroll = onpageshow = () => requestAnimationFrame(() => requestAnimationFrame(report));
                if (location.pathname !== '/history/4' && !localStorage.getItem(location.pathname)) {
                    localStorage.setItem(location.pathname, 'visited');
                    requestAnimationFrame(() => scrollTo(101, Number(location.pathname.split('/').pop()) * 450));
                }
                // A fresh tab restored in the middle of a stack has no sessionStorage.
                if (!sessionStorage.started && location.pathname === '/history/2' && history.length === 3) {
                    setTimeout(() => history.back(), 500);
                }
                sessionStorage.started = 'yes';
                </script>"#,
            ),
            "/ubo1" | "/ubo2" => ("text/html", UBO_PAGE),
            _ if path.starts_with("/tab") => ("text/html", PAGE),
            _ => ("text/html", ""),
        };
        // Count the request even if the client disconnects before the reply.
        requests.send(path.to_owned()).unwrap();
        while !line.trim().is_empty() {
            line.clear();
            buffer.read_line(&mut line)?;
        }
        write!(
            socket,
            "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nCache-Control: no-store\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{page}",
            page.len()
        )
    }

    fn site(deadline: Instant) -> (String, mpsc::Sender<()>, thread::JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (stop, shutdown) = mpsc::channel::<()>();
        let server = thread::spawn(move || {
            let (record, requests) = mpsc::channel();
            let mut connections = Vec::new();
            while Instant::now() < deadline
                && matches!(shutdown.try_recv(), Err(mpsc::TryRecvError::Empty))
            {
                match listener.accept() {
                    Ok((socket, _)) => {
                        let record = record.clone();
                        connections.push(thread::spawn(move || serve(socket, record)));
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(e) => panic!("{e}"),
                }
            }
            for worker in connections {
                // An unused speculative connection can close without a request.
                let _ = worker.join().unwrap();
            }
            requests.try_iter().collect::<Vec<_>>()
        });
        (origin, stop, server)
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires a macOS desktop and the patched Chromium host"]
    fn live_layer_reload_without_resize() {
        let _guard = crate::host::LIVE_TEST.lock().unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        let (origin, stop, server) = site(deadline);
        let mut host = Host::launch(
            &mut Command::new(crate::host::default_host().unwrap()),
            Arc::new(|| {}),
        )
        .unwrap();
        let events = host.events.take().unwrap();
        let receive = || {
            let (id, event, _) = events
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .expect("timed out waiting for a new page layer");
            assert_eq!(id, 1);
            match event {
                Event::Failure(e) => panic!("{e}"),
                Event::RendererGone => panic!("renderer crashed"),
                Event::MetalFrame | Event::Frame(..) => panic!("unexpected copied frame"),
                other => other,
            }
        };
        host.send(1, Action::CreateLayer(format!("{origin}/reload")))
            .unwrap();
        host.send(1, Action::Resize(900, 600, 2., [0, 0])).unwrap();
        host.send(1, Action::Visible(true)).unwrap();

        // Each HTTP reload creates a new RenderDocument widget in this build.
        // A title and requestAnimationFrame can both arrive while the old
        // context is blank. Require the new GPU context as well.
        let mut previous = 0;
        for n in 1..=5 {
            if n > 1 {
                host.send(1, Action::Reload).unwrap();
            }
            let mut layer = previous;
            let (mut started, mut finished, mut committed, mut painted) =
                (false, false, false, false);
            while !(started && finished && committed && painted && layer != previous) {
                match receive() {
                    Event::Loading(true) => started = true,
                    Event::Loading(false) if started => finished = true,
                    Event::LayerContext(context) => {
                        assert_ne!(context, 0);
                        layer = context;
                    }
                    Event::Address { reload, .. } => {
                        assert_eq!(reload, n > 1);
                        committed = true;
                    }
                    Event::Title(t) if t.starts_with("paint-") => {
                        assert_eq!(t, format!("paint-{n}:900x600"));
                        painted = true;
                    }
                    _ => {}
                }
            }
            previous = layer;
        }
        host.send(1, Action::Navigate(format!("{origin}/slow")))
            .unwrap();
        while !matches!(receive(), Event::Loading(true)) {}
        host.send(1, Action::Stop).unwrap();
        loop {
            match receive() {
                Event::Loading(false) => break,
                Event::Address { url, .. } if url.ends_with("/slow") => {
                    panic!("Stop allowed the slow navigation to commit");
                }
                _ => {}
            }
        }
        drop(host);
        stop.send(()).unwrap();
        assert_eq!(
            server
                .join()
                .unwrap()
                .iter()
                .filter(|p| *p == "/reload")
                .count(),
            5
        );
    }

    #[test]
    #[ignore = "uses the windowless Chromium host with a loopback fixture"]
    fn live_shortcuts_zoom_reload_and_history() {
        use crate::{
            State,
            profile::{Options, Profile},
        };
        use rune::{Key, KeyEvent, Mods, Tx};
        let _guard = crate::host::LIVE_TEST.lock().unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        let (origin, stop, server) = site(deadline);
        let options = Options::parse([
            "--temporary".into(),
            "--no-ublock".into(),
            format!("{origin}/keys"),
        ])
        .unwrap();
        let mut s = State::new();
        s.start(Profile::open(&options).unwrap(), &options, Arc::new(|| {}))
            .unwrap();
        let press = |s: &mut State, key, mods| {
            assert!(crate::shortcuts(
                s,
                &KeyEvent { key, mods },
                &mut Tx::default()
            ));
        };
        let wait = |s: &mut State, expected: &str| {
            while s.tab().title != expected {
                crate::drain(s);
                assert!(s.error.is_none(), "{:?}", s.error);
                assert!(
                    Instant::now() < deadline,
                    "expected {expected}, saw {}",
                    s.tab().title
                );
                thread::sleep(Duration::from_millis(5));
            }
        };
        wait(&mut s, "navigate/100");
        for (key, expected) in [
            ('=', "navigate/110"),
            ('0', "navigate/100"),
            ('-', "navigate/90"),
            ('0', "navigate/100"),
        ] {
            press(&mut s, Key::Command(key), Mods::CMD);
            wait(&mut s, expected);
        }
        press(&mut s, Key::Command('r'), Mods::CMD | Mods::SHIFT);
        wait(&mut s, "reload/100");
        s.current(Action::Navigate(format!("{origin}/history/4")));
        wait(&mut s, "/history/4:0:0:2");
        let (back, forward, mods) = if cfg!(target_os = "macos") {
            (Key::Command('['), Key::Command(']'), Mods::CMD)
        } else {
            (Key::Left, Key::Right, Mods::ALT)
        };
        press(&mut s, back, mods);
        while !s.tab().url.ends_with("/keys") || s.tab().loading {
            crate::drain(&mut s);
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        press(&mut s, forward, mods);
        wait(&mut s, "/history/4:0:0:2");
        drop(s);
        stop.send(()).unwrap();
        server.join().unwrap();
    }

    fn check(exe: PathBuf, version: u8) {
        eprintln!("Testing MV{version} on {}", exe.display());
        let mut command = Command::new(exe);
        configure(&mut command, fixture(version).as_os_str(), version == 2).unwrap();
        let deadline = Instant::now() + Duration::from_secs(15);
        let (origin, stop, server) = site(deadline);
        let mut host = Host::launch(&mut command, Arc::new(|| {})).unwrap();
        let mut ids = Vec::new();
        for tab in [1, 2] {
            host.send(tab, Action::Create(format!("{origin}/tab{tab}")))
                .unwrap();
            let mut last_title = String::new();
            loop {
                let (id, event, _) = host
                    .events
                    .as_ref()
                    .unwrap()
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap_or_else(|error| panic!("MV{version} tab {tab} waiting for extension response ({error}), last title {last_title:?}"));
                match event {
                    Event::Failure(e) => panic!("{e}"),
                    Event::Title(t) if id == tab && t.contains("/tab") => {
                        let native = t
                            .strip_prefix("filtered/")
                            .and_then(|s| s.strip_suffix(&format!("/tab{tab}")))
                            .unwrap_or_else(|| panic!("unexpected response {t}"));
                        let native: i32 = native.parse().unwrap();
                        assert!(native > 0 && !ids.contains(&native));
                        ids.push(native);
                        break;
                    }
                    Event::Title(t) if id == tab && t.starts_with("allowed failed") => {
                        panic!("MV{version} tab {tab} control request {t}");
                    }
                    Event::Title(t) if id == tab => last_title = t,
                    _ => {}
                }
            }
        }
        drop(host);
        drop(stop);
        let requests = server.join().unwrap();
        assert_eq!(requests.iter().filter(|p| *p == "/allowed").count(), 2);
        assert!(!requests.iter().any(|p| p == "/blocked"));
    }

    // Use real rules from the shipped EasyList and uBO lists. Both scripts
    // have valid responses, and no site stylesheet hides the test element.
    const UBO_PAGE: &str = r#"<!doctype html><title>Loading</title>
      <body id="target" class="pk-page-ready"><div id="sales-banner">Test ad</div>
      <script src="/control.js"></script><script src="/ads/cbr.js"></script>
      <script>
        if (window.leaked || !window.control) document.title = "request failed";
        else {
          document.title = "network filtered";
          const timer = setInterval(() => {
            if (getComputedStyle(document.querySelector('#sales-banner')).display === "none") {
              document.title = "network and cosmetic filtered";
              clearInterval(timer);
            }
          }, 50);
        }
      </script>"#;

    /// The first page of a new profile must already be filtered.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    #[ignore = "starts a fresh Firefox with the verified extension"]
    fn live_ublock_in_firefox() {
        let _guard = crate::host::LIVE_TEST.lock().unwrap();
        let data = tempfile::tempdir().unwrap();
        let (site, stop, server) = site(Instant::now() + LIMIT * 10);
        for (launch, page) in ["ubo1", "ubo2"].into_iter().enumerate() {
            let options =
                crate::profile::Options::parse(["--firefox".into(), format!("{site}/{page}")])
                    .unwrap();
            let profile = crate::profile::Profile::named(data.path(), &options).unwrap();
            let mut state = crate::State::new();
            state.start(profile, &options, Arc::new(|| {})).unwrap();
            let id = state.extensions.ublock().unwrap().id.clone();
            let mut rt = crate::tests::narrow(state);
            let wait = |rt: &mut rune::Runtime<crate::State>,
                        done: &dyn Fn(&crate::State) -> bool| {
                let deadline = Instant::now() + LIMIT;
                while !done(&rt.state) {
                    if crate::drain(&mut rt.state) {
                        rt.invalidate();
                    }
                    assert!(rt.state.error.is_none(), "{:?}", rt.state.error);
                    let tab = rt.state.tab();
                    assert!(
                        Instant::now() < deadline,
                        "launch {launch}: {:?} {:?} {:?} {:?}",
                        tab.title,
                        tab.actions.values().map(|a| &a.badge).collect::<Vec<_>>(),
                        rt.state.native_popup,
                        rt.state.extensions.list[0].problems,
                    );
                    rt.frame(0.016);
                    thread::sleep(Duration::from_millis(10));
                }
            };
            wait(&mut rt, &|s| {
                s.tab().title == "network and cosmetic filtered"
            });
            wait(&mut rt, &|s| {
                s.tab()
                    .actions
                    .get(&id)
                    .is_some_and(|a| !a.badge.is_empty() && a.icon.is_some())
            });
            let button = format!("extension-{id}");
            crate::tests::click(&mut rt, &button);
            wait(&mut rt, &|s| s.native_popup.is_some());
            crate::tests::click(&mut rt, &button);
            assert!(rt.state.native_popup.is_none());
            rt.state.extension_options(&id);
            wait(&mut rt, &|s| {
                s.tabs.len() == 2 && s.tab().title.contains("Dashboard")
            });
            assert!(rt.state.tab().url.starts_with("moz-extension://"));
        }
        drop(stop);
        let requests = server.join().unwrap();
        assert_eq!(requests.iter().filter(|p| *p == "/control.js").count(), 2);
        assert!(!requests.iter().any(|p| p == "/ads/cbr.js"));
    }

    /// Add one extension from each browser, and use both in both engines.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    #[ignore = "starts both engines and adds extensions to them"]
    fn live_shared_extensions() {
        use crate::firefox::Engine;
        let _guard = crate::host::LIVE_TEST.lock().unwrap();
        let data = tempfile::tempdir().unwrap();
        let deadline = Instant::now() + Duration::from_secs(50);
        let (site, stop, server) = site(deadline);
        let start = || {
            let options =
                crate::profile::Options::parse(["--no-ublock".into(), format!("{site}/one")])
                    .unwrap();
            let profile = crate::profile::Profile::named(data.path(), &options).unwrap();
            let mut state = crate::State::new();
            state.start(profile, &options, Arc::new(|| {})).unwrap();
            let mut rt = crate::tests::narrow(state);
            rt.set_viewport((900., 600.), 1.);
            rt.frame(0.);
            rt
        };
        let wait = |rt: &mut rune::Runtime<crate::State>,
                    step: &str,
                    done: &dyn Fn(&crate::State) -> bool| {
            let limit = deadline.min(Instant::now() + Duration::from_secs(12));
            while !done(&rt.state) {
                if crate::drain(&mut rt.state) {
                    rt.invalidate();
                }
                assert!(rt.state.error.is_none(), "{:?}", rt.state.error);
                assert!(
                    Instant::now() < limit,
                    "{step}: {:?} {:?} {:?} {:?} {:?} {:?}",
                    rt.state
                        .tabs
                        .iter()
                        .map(|t| (t.engine, &t.url, &t.title))
                        .collect::<Vec<_>>(),
                    rt.state
                        .tab()
                        .actions
                        .iter()
                        .map(|(id, a)| (id, &a.badge))
                        .collect::<Vec<_>>(),
                    rt.state.popup.as_ref().map(|p| p.size),
                    rt.state.native_popup,
                    rt.state.extensions.problem,
                    rt.state
                        .extensions
                        .list
                        .iter()
                        .map(|e| &e.problems)
                        .collect::<Vec<_>>(),
                );
                rt.frame(0.016);
                thread::sleep(Duration::from_millis(10));
            }
        };
        let running = |engine: Engine, path: &str| {
            let title = format!("worker {path}|background {path} blocked|");
            move |s: &crate::State| {
                let tab = s.tab();
                tab.engine == engine
                    && tab.title.starts_with(&title)
                    && ["c", "f"]
                        .iter()
                        .all(|badge| tab.actions.values().any(|a| a.badge == *badge))
            }
        };
        let mut rt = start();
        wait(&mut rt, "Chromium", &|s| s.tab().url.ends_with("/one"));
        rt.state
            .open_in_engine(format!("{site}/one"), Engine::Firefox);
        wait(&mut rt, "Firefox", &|s| s.tab().url.ends_with("/one"));
        let mut ids = Vec::new();
        for name in ["from-chrome", "from-firefox"] {
            let folder = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("tests/extensions")
                .join(name);
            rt.state.add_extension(store::Source::File(folder));
            wait(&mut rt, "read", &|s| s.extensions.pending.is_some());
            rt.frame(0.016);
            crate::tests::click(&mut rt, "extension-add");
            ids.push(rt.state.extensions.list.last().unwrap().id.clone());
        }
        // Give both engines a moment to load what Rune just handed them.
        thread::sleep(Duration::from_millis(1500));
        for engine in [Engine::Chromium, Engine::Firefox] {
            eprintln!("{engine:?}");
            rt.state.open_in_engine(format!("{site}/two"), engine);
            wait(&mut rt, "content", &running(engine, "/two"));
            crate::tests::click(&mut rt, &format!("extension-{}", ids[1]));
            wait(&mut rt, "click", &|s| s.tab().title.ends_with("|clicked"));
            crate::tests::click(&mut rt, &format!("extension-{}", ids[0]));
            wait(&mut rt, "popup", &|s| {
                s.tab().title.contains("|popup /two|") && s.popup_open().is_some()
            });
            if let Some(popup) = &rt.state.popup {
                assert_eq!(popup.size, Some((240, 180)));
            }
            // The popup has the keyboard, and closes itself.
            let target = match &rt.state.popup {
                Some(popup) => popup.page.id,
                None => rt.state.tab().id,
            };
            rt.state.send(target, Action::Focus(true));
            rt.state.send(target, Action::Key(79, 111));
            wait(&mut rt, "open", &running(engine, "/opened"));
            wait(&mut rt, "close", &|s| s.popup_open().is_none());
            for (id, title) in [(&ids[0], "Chrome options"), (&ids[1], "Firefox options")] {
                rt.state.extension_options(id);
                wait(&mut rt, "options", &|s| s.tab().title == title);
            }
            assert!(
                rt.state
                    .extensions
                    .list
                    .iter()
                    .all(|e| e.problems == [None, None])
            );
        }
        // Turning one off stops it in both, and only it.
        rt.state.toggle_extension(&ids[1]);
        thread::sleep(Duration::from_millis(500));
        for engine in [Engine::Chromium, Engine::Firefox] {
            rt.state.open_in_engine(format!("{site}/three"), engine);
            wait(&mut rt, "off", &|s| {
                s.tab().title.starts_with("worker /three||")
            });
        }
        drop(rt);
        let mut rt = start();
        wait(&mut rt, "restart", &|s| {
            s.tab().title.starts_with("worker /one||")
        });
        rt.state
            .open_in_engine(format!("{site}/four"), Engine::Firefox);
        wait(&mut rt, "restart Firefox", &|s| {
            s.tab().title.starts_with("worker /four||")
        });
        rt.state.remove_extension(&ids[0]);
        thread::sleep(Duration::from_millis(500));
        rt.state
            .open_in_engine(format!("{site}/five"), Engine::Firefox);
        wait(&mut rt, "removed", &|s| s.tab().title.ends_with("/five"));
        drop(rt);
        drop(stop);
        server.join().unwrap();
    }

    #[test]
    #[ignore = "run with cargo ublock --test to stage the verified extension"]
    fn ublock_origin_live() {
        let _guard = crate::host::LIVE_TEST.lock().unwrap();
        let (site, stop, server) = site(Instant::now() + LIMIT * 10);
        let data = tempfile::tempdir().unwrap();
        let options = crate::profile::Options::parse([format!("{site}/ubo1")]).unwrap();
        let profile = crate::profile::Profile::named(data.path(), &options).unwrap();
        let mut state = crate::State::new();
        state.start(profile, &options, Arc::new(|| {})).unwrap();
        let ublock = state.extensions.ublock().unwrap().id.clone();
        let origin = format!("chrome-extension://{ublock}/");
        state.open_tab(format!("{site}/ubo2"));
        let mut rt = crate::tests::narrow(state);
        let wait = |rt: &mut rune::Runtime<crate::State>, condition: fn(&crate::State) -> bool| {
            let deadline = Instant::now() + LIMIT;
            while !condition(&rt.state) {
                if crate::drain(&mut rt.state) {
                    rt.invalidate();
                }
                assert!(rt.state.error.is_none(), "{:?}", rt.state.error);
                assert!(
                    Instant::now() < deadline,
                    "last titles: {:?}, popup {:?}",
                    rt.state
                        .tabs
                        .iter()
                        .map(|t| (
                            &t.title,
                            t.actions.values().map(|a| &a.badge).collect::<Vec<_>>()
                        ))
                        .collect::<Vec<_>>(),
                    rt.state
                        .popup
                        .as_ref()
                        .map(|p| (&p.page.url, &p.page.title, p.size))
                );
                rt.frame(0.016);
                thread::sleep(Duration::from_millis(10));
            }
        };
        wait(&mut rt, |s| {
            s.tabs
                .iter()
                .all(|t| t.title == "network and cosmetic filtered")
        });
        // The badge counts the script that the page could not load.
        let badge = |s: &crate::State| s.tab().actions.values().any(|a| a.badge == "1");
        wait(&mut rt, badge);
        crate::tests::click(&mut rt, &format!("extension-{ublock}"));
        wait(&mut rt, |s| {
            s.popup.as_ref().is_some_and(|p| {
                p.size.is_some()
                    && p.page.title.starts_with("uBlock Origin")
                    && p.page.surface.latest().is_some()
            })
        });
        let popup = rt.state.popup.as_ref().unwrap();
        assert!(
            popup
                .page
                .url
                .starts_with(&format!("{origin}popup-fenix.html"))
        );
        assert!(popup.size.is_some_and(|(w, h)| w > 150 && h > 200));
        rt.frame(0.016);
        assert!(rt.find("extension-panel").is_some());
        rt.state.extension_options(&ublock);
        wait(&mut rt, |s| s.tab().title.contains("Dashboard"));
        assert!(rt.state.popup.is_none());
        assert!(
            rt.state
                .tab()
                .url
                .starts_with(&format!("{origin}dashboard.html"))
        );
        drop(rt);
        drop(stop);
        let requests = server.join().unwrap();
        assert_eq!(requests.iter().filter(|p| *p == "/control.js").count(), 2);
        assert!(!requests.iter().any(|p| p == "/ads/cbr.js"));
    }
    /// Rows of the links fixture and the cursors they ask for.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    const SHAPES: &[(i32, browser_protocol::Pointer)] = {
        use browser_protocol::Pointer::*;
        &[
            (135, Hand),
            (170, Text),
            (255, Column),
            (295, NotAllowed),
            (335, Grab),
            (375, Default),
        ]
    };

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    #[ignore = "real WebRender / Core Animation on macOS, temporary Firefox profile"]
    fn live_firefox_gpu_layer() {
        use crate::{
            Tab,
            firefox::Firefox,
            profile::{Options, Profile},
        };
        let _guard = crate::host::LIVE_TEST.lock().unwrap();
        let profile = Profile::open(&Options::parse(["--temporary".into()]).unwrap()).unwrap();
        let check = profile.root.join("check-layer");
        if std::env::var("BROWSER_TEST_FIREFOX_PIXELS").as_deref() == Ok("1") {
            assert!(
                Command::new("xcrun")
                    .args([
                        "clang",
                        "-fobjc-arc",
                        "-framework",
                        "AppKit",
                        "-framework",
                        "QuartzCore",
                        "-framework",
                        "ScreenCaptureKit",
                        "tests/firefox_layer.m",
                        "src/page_layer.m",
                        "-o"
                    ])
                    .arg(&check)
                    .status()
                    .unwrap()
                    .success()
            );
        }
        let deadline = Instant::now() + Duration::from_secs(60);
        let (site, stop, server) = site(deadline);
        let host = Firefox::launch(&profile, Arc::new(|| {}), true, None).unwrap();
        let tab = Tab::new(7);
        let send = |command| host.send(tab.id, command, &tab, (680, 400, 2.)).unwrap();
        let mut layer = None;
        let mut wait = |title: &str, width: i32, height: i32, color: &str| {
            eprintln!("checking Firefox {title}");
            let mut last = String::new();
            while last != title || layer.is_none() {
                let (id, event, _) = host
                    .events
                    .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                    .unwrap_or_else(|e| panic!("{e}, wanted {title}, got {last}"));
                assert_eq!(id, tab.id);
                match event {
                    Event::LayerContext(context) => {
                        assert_ne!(context, 0);
                        assert!(
                            layer.replace(context).is_none(),
                            "unexpected layer replacement"
                        );
                    }
                    Event::Title(t) => last = t,
                    Event::Failure(e) => panic!("{e}"),
                    Event::RendererGone => panic!("Firefox renderer exited"),
                    _ => {}
                }
            }
            assert!(tab.surface.latest().is_none(), "unexpected software frame");
            if check.exists() && !color.is_empty() {
                assert!(
                    Command::new(&check)
                        .arg(layer.unwrap().to_string())
                        .arg(width.to_string())
                        .arg(height.to_string())
                        .arg(color)
                        .status()
                        .unwrap()
                        .success()
                );
            }
        };
        send(Action::Create(format!("{site}/firefox-gpu")));
        wait("680/400/false/false", 680, 400, "b");
        send(Action::Button(20, 150, false, Default::default()));
        send(Action::Button(20, 150, true, Default::default()));
        wait("680/400/true/false", 680, 400, "g");
        if check.exists() {
            // Outlast the memory trim, first in view and then hidden.
            std::thread::sleep(Duration::from_secs(13));
            wait("", 680, 400, "g");
            send(Action::Visible(false));
            wait("680/400/true/true", 0, 0, "");
            std::thread::sleep(Duration::from_secs(4));
            send(Action::Visible(true));
            wait("680/400/true/false", 680, 400, "g");
        }
        send(Action::Visible(false));
        wait("680/400/true/true", 0, 0, "");
        // Rune updates a returning tab's viewport before revealing it.
        send(Action::Resize(540, 360, 2., [0, 0]));
        send(Action::Visible(true));
        wait("540/360/true/false", 540, 360, "g");
        send(Action::DevTools(browser_protocol::ToolsAction::Console));
        wait("540/docked/true/false", 0, 0, "");
        send(Action::Inspect(tab.id));
        wait("540/360/true/false", 0, 0, "");
        send(Action::Reload);
        wait("540/360/false/false", 540, 360, "b");
        // A regular app would get a Dock icon and could take the menu bar.
        let kind = Command::new("lsappinfo")
            .args(["info", "-only", "ApplicationType", &host.pid().to_string()])
            .output()
            .unwrap();
        let kind = String::from_utf8(kind.stdout).unwrap();
        assert!(kind.contains("BackgroundOnly"), "{kind}");
        send(Action::Navigate(format!("{site}/links")));
        wait("ready", 0, 0, "");
        for &(y, shape) in SHAPES {
            send(Action::Move(20, y - 60));
            send(Action::Move(20, y));
            let mut last = None;
            while last != Some(shape) {
                let (_, event, _) = host
                    .events
                    .recv_timeout(Duration::from_secs(5))
                    .unwrap_or_else(|e| panic!("{e}, wanted {shape:?}, got {last:?}"));
                if let Event::Pointer(pointer) = event {
                    last = Some(pointer);
                }
            }
        }
        // Clicking and typing need page focus but not an active app.
        send(Action::Button(20, 170, false, Default::default()));
        send(Action::Button(20, 170, true, Default::default()));
        send(Action::Key(65, 97));
        wait("focused/a/true", 0, 0, "");
        send(Action::Close);
        drop(host);
        drop(stop);
        server.join().unwrap();
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    #[ignore = "two isolated engines and a local HTTP fixture"]
    fn live_firefox_and_chromium_tabs() {
        use crate::{
            Engine, State,
            profile::{Options, Profile},
        };
        let _guard = crate::host::LIVE_TEST.lock().unwrap();
        let deadline = Instant::now() + Duration::from_secs(35);
        let (site, stop, server) = site(deadline);
        let url = format!("{site}/engines");
        let opts =
            Options::parse(["--temporary".into(), "--no-ublock".into(), url.clone()]).unwrap();
        let mut s = State::new();
        s.start(Profile::open(&opts).unwrap(), &opts, Arc::new(|| {}))
            .unwrap();
        wait_for(&mut s, deadline, |s| s.tab().title.starts_with("chromium/"));
        s.viewport = (680, 400, 2.);
        s.open_in_engine(url.clone(), Engine::Firefox);
        wait_for(&mut s, deadline, |s| {
            s.tab().title == "gecko/680/2"
                && s.tab()
                    .surface
                    .latest()
                    .is_some_and(|f| f.size == [1360, 800])
        });
        assert_eq!(s.tabs[0].url, s.tabs[1].url);
        let id = s.tab().id;
        // Each letter must wait for the click that focuses the field again.
        for _ in 0..20 {
            for y in [300, 20] {
                s.current(Action::Button(30, y, false, Default::default()));
                s.current(Action::Button(30, y, true, Default::default()));
            }
            s.current(Action::Key(65, 97));
        }
        wait_for(&mut s, deadline, |s| {
            s.tab().title == format!("typed/{}/true", "a".repeat(20))
        });
        let serial = s.tab().surface.latest().unwrap().id;
        s.current(Action::Wheel(50, 200, 0, -120));
        while !s.tab().title.starts_with("scrolled/")
            || s.tab().surface.latest().unwrap().id == serial
        {
            crate::drain(&mut s);
            assert!(Instant::now() < deadline, "scroll {}", s.tab().title);
            thread::sleep(Duration::from_millis(10));
        }
        s.select(0);
        assert!(s.tab().title.starts_with("chromium/"));
        s.viewport = (540, 360, 2.);
        s.select(1);
        wait_for(&mut s, deadline, |s| {
            s.tab().title == "gecko/540/2"
                && s.tab()
                    .surface
                    .latest()
                    .is_some_and(|f| f.size == [1080, 720])
        });
        let mut tx = crate::Tx::default();
        s.open_find(&mut tx);
        s.tabs[s.active].find.input.text = "Sample".into();
        s.find_changed(&mut tx);
        wait_for(&mut s, deadline, |s| {
            s.tab()
                .find
                .result
                .as_ref()
                .is_some_and(|r| r.count == 2 && r.active == 1)
        });
        s.step_find(true, &mut tx);
        wait_for(&mut s, deadline, |s| {
            s.tab()
                .find
                .result
                .as_ref()
                .is_some_and(|r| r.count == 2 && r.active == 2)
        });
        s.close_find(&mut tx);
        // Exercise the real Toolbox via the same input channel as the page.
        s.open_tool(browser_protocol::ToolsAction::Console, &mut tx);
        wait_for(&mut s, deadline, |s| s.tab().title == "docked");
        s.current(Action::Button(55, 213, false, Default::default()));
        s.current(Action::Button(55, 213, true, Default::default()));
        for ch in "document.title='console'".bytes() {
            s.current(Action::Key(
                i32::from(ch.to_ascii_uppercase()),
                u16::from(ch),
            ));
        }
        s.current(Action::Key(13, 13));
        wait_for(&mut s, deadline, |s| s.tab().title == "console");
        s.toggle_tools(&mut tx);
        s.current(Action::Navigate(format!("{site}/keys")));
        wait_for(&mut s, deadline, |s| s.tab().title.starts_with("navigate/"));
        s.current(Action::Back);
        wait_for(&mut s, deadline, |s| {
            s.tab().url.ends_with("/engines") && !s.tab().loading
        });
        s.current(Action::Forward);
        wait_for(&mut s, deadline, |s| {
            s.tab().url.ends_with("/keys") && !s.tab().loading
        });
        s.current(Action::Reload);
        wait_for(&mut s, deadline, |s| s.tab().title.starts_with("reload/"));
        s.close(1, &mut crate::Tx::default());
        s.reopen_closed_tab(&mut crate::Tx::default());
        assert_eq!(s.tab().engine, Engine::Firefox);
        assert_ne!(s.tab().id, id);
        wait_for(&mut s, deadline, |s| {
            s.tab().title.starts_with("navigate/") && s.tab().surface.latest().is_some()
        });
        s.select(0);
        s.current(Action::Navigate(format!("{site}/keys")));
        wait_for(&mut s, deadline, |s| s.tab().title.starts_with("navigate/"));
        s.shutdown(&mut crate::Tx::default());
        drop(s);
        drop(stop);
        server.join().unwrap();
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    #[ignore = "two isolated engines and a local HTTP fixture"]
    fn live_links_and_pointer() {
        use crate::{
            Engine, State,
            profile::{Options, Profile},
        };
        use browser_protocol::Press;
        let _guard = crate::host::LIVE_TEST.lock().unwrap();
        let deadline = Instant::now() + Duration::from_secs(50);
        let (site, stop, server) = site(deadline);
        let url = format!("{site}/links");
        let opts =
            Options::parse(["--temporary".into(), "--no-ublock".into(), url.clone()]).unwrap();
        let mut s = State::new();
        s.start(Profile::open(&opts).unwrap(), &opts, Arc::new(|| {}))
            .unwrap();
        let tap = |s: &mut State, y, press| {
            s.current(Action::Move(20, y));
            s.current(Action::Button(20, y, false, press));
            s.current(Action::Button(20, y, true, press));
        };
        let plain = Press::default();
        let command = Press {
            meta: true,
            ..plain
        };
        let middle = Press {
            middle: true,
            ..plain
        };
        for engine in [Engine::Chromium, Engine::Firefox] {
            eprintln!("checking {engine:?}");
            if engine == Engine::Firefox {
                s.open_in_engine(url.clone(), engine);
            }
            wait_for(&mut s, deadline, |s| {
                s.tab().title == "ready" && s.tab().surface.latest().is_some()
            });
            // The page tried to open a window without a click.
            let (page, count) = (s.tab().id, s.tabs.len());
            for (y, name) in [(15, "blank"), (55, "open"), (95, "popup")] {
                eprintln!("  {name}");
                tap(&mut s, y, plain);
                wait_for(&mut s, deadline, |s| s.tab().title.starts_with("navigate/"));
                assert_eq!(s.tabs.len(), count + 1);
                assert_eq!(s.tab().engine, engine);
                assert!(s.tab().url.ends_with(&format!("/keys#{name}")));
                assert_eq!(s.tab().opener, Some(page));
                s.close_tab(s.tab().id, &mut crate::Tx::default());
                s.select_tab(page);
                if name != "blank" {
                    wait_for(&mut s, deadline, |s| s.tab().title == "opened/null");
                }
            }
            for press in [command, middle] {
                eprintln!("  background {press:?}");
                tap(&mut s, 135, press);
                wait_for(&mut s, deadline, |s| {
                    s.tabs.iter().any(|t| {
                        t.opener.is_some()
                            && t.url.ends_with("/keys#plain")
                            && t.title.starts_with("navigate/")
                    })
                });
                assert_eq!(s.tab().id, page);
                assert_eq!(s.tabs.len(), count + 1);
                let opened = s.tabs.iter().find(|t| t.opener == Some(page)).unwrap().id;
                s.close_tab(opened, &mut crate::Tx::default());
            }
            eprintln!("  selection");
            // Firefox ends a drag that starts just as another tab closes.
            thread::sleep(Duration::from_millis(250));
            s.current(Action::Button(2, 170, false, plain));
            for x in [30, 60, 300] {
                s.current(Action::Move(x, 170));
            }
            s.current(Action::Button(300, 170, true, plain));
            wait_for(&mut s, deadline, |s| {
                s.tab().title == "selected/selectable words"
            });
            for clicks in [1, 2] {
                tap(&mut s, 170, Press { clicks, ..plain });
            }
            wait_for(&mut s, deadline, |s| s.tab().title == "double/selectable");
            eprintln!("  modifiers");
            let press = Press {
                shift: true,
                alt: true,
                meta: true,
                ..plain
            };
            tap(&mut s, 215, press);
            wait_for(&mut s, deadline, |s| s.tab().title == "keys/true/true/true");
            // Headless Firefox has no cursor. live_firefox_gpu_layer covers it.
            let shapes = if engine == Engine::Chromium {
                SHAPES
            } else {
                &[]
            };
            for &(y, pointer) in shapes {
                eprintln!("  {pointer:?}");
                s.current(Action::Move(20, y));
                while s.tab().pointer != pointer {
                    crate::drain(&mut s);
                    assert!(Instant::now() < deadline, "{:?}", s.tab().pointer);
                    thread::sleep(Duration::from_millis(5));
                }
            }
            // An ordinary click still stays in this tab.
            tap(&mut s, 135, plain);
            wait_for(&mut s, deadline, |s| s.tab().title.starts_with("navigate/"));
            assert_eq!((s.tab().id, s.tabs.len()), (page, count));
        }
        s.shutdown(&mut crate::Tx::default());
        drop(s);
        drop(stop);
        server.join().unwrap();
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    #[ignore = "uses isolated Firefox and Chromium profiles with a loopback fixture"]
    fn live_firefox_launch_and_recovery() {
        use crate::{
            Engine, State,
            profile::{Options, Profile},
            tests::click,
        };
        let _guard = crate::host::LIVE_TEST.lock().unwrap();
        let deadline = Instant::now() + LIMIT * 2;
        let (site, stop, server) = site(deadline);
        let url = format!("{site}/persist");
        let opts = Options::parse(["--temporary".into(), "--firefox".into(), url.clone()]).unwrap();
        let mut s = State::new();
        s.prepare(Profile::open(&opts).unwrap(), &opts).unwrap();
        crate::setup(&mut s, Arc::new(|| {}));
        let mut rt = rune::Runtime::new(
            s,
            crate::view::view,
            (800., 620.),
            rune::Env {
                system_dark: false,
                scale: 2.,
            },
        );
        rt.frame(0.);
        rt.frame(0.);
        assert_eq!(rt.state.viewport.0, 800);
        assert_eq!(rt.state.tab().engine, Engine::Firefox);
        wait_for(&mut rt.state, deadline, |s| {
            s.tab().title.starts_with("storage/false/false/")
                && s.tab().surface.latest().is_some_and(|f| f.size[0] == 1600)
        });
        rt.frame(0.);
        assert!(rt.find("engine-badge").is_some());
        click(&mut rt, "menu");
        click(&mut rt, "menu-new");
        let s = &mut rt.state;
        assert_eq!(s.tab().engine, Engine::Firefox);
        assert_eq!(s.tabs.len(), 2);
        s.current(Action::Navigate(url.clone()));
        wait_for(s, deadline, |s| {
            s.tab().title.starts_with("storage/true/true/")
        });
        s.open_tab(url);
        // Chromium opens the site with what Firefox saved there.
        wait_for(s, deadline, |s| s.tab().title.starts_with("storage/"));
        assert_eq!(s.tab().title, "storage/true/true/true/false");
        wait_for(s, deadline, |s| !s.tab().actions.is_empty());
        s.firefox.as_ref().unwrap().disconnect();
        wait_for(s, deadline, |s| s.firefox.is_none());
        assert!(!s.tab().crashed && s.tabs[0].crashed && s.tabs[1].crashed);
        s.select(0);
        s.reload_page();
        wait_for(s, deadline, |s| {
            s.tab().title.starts_with("storage/true/true/")
                && s.tab().surface.latest().is_some_and(|f| f.size[0] == 1600)
        });
        s.shutdown(&mut crate::Tx::default());
        drop(rt);
        drop(stop);
        server.join().unwrap();
    }

    #[track_caller]
    fn wait_for(s: &mut crate::State, deadline: Instant, done: fn(&crate::State) -> bool) {
        while !done(s) {
            crate::drain(s);
            assert!(s.error.is_none(), "{:?}", s.error);
            assert!(
                Instant::now() < deadline,
                "title {} frame {:?} prompt {:?} crashed {}",
                s.tab().title,
                s.tab().surface.latest().map(|f| f.size),
                s.tab().permission,
                s.tab().crashed
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    #[ignore = "runs two isolated windowless Chromium hosts"]
    fn live_private_window_isolation() {
        let _guard = crate::host::LIVE_TEST.lock().unwrap();
        let deadline = Instant::now() + Duration::from_secs(40);
        let (site, stop, server) = site(deadline);
        let launch = || {
            let mut s = crate::State::private_state(false).unwrap();
            crate::setup(&mut s, Arc::new(|| {}));
            s.current(Action::Navigate(format!("{site}/persist")));
            wait_for(&mut s, deadline, |s| s.tab().title.starts_with("storage/"));
            assert!(s.tab().title.starts_with("storage/false/false/"));
            s
        };
        let mut first = launch();
        let mut second = launch();
        let root = first.profile.as_ref().unwrap().root.clone();
        first.shutdown(&mut crate::Tx::default());
        assert!(first.host.is_none() && !root.exists());
        first.shutdown(&mut crate::Tx::default());
        second.current(Action::Reload);
        wait_for(&mut second, deadline, |s| {
            s.tab().title.starts_with("storage/true/true/")
        });
        drop(second);
        drop(stop);
        server.join().unwrap();
    }

    #[test]
    #[ignore = "requests notifications on loopback and blocks them in Rune"]
    fn live_permission_block_and_reset() {
        use crate::tests::{click, narrow};
        let _guard = crate::host::LIVE_TEST.lock().unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        let (site, stop, server) = site(deadline);
        let mut s = crate::State::private_state(false).unwrap();
        crate::setup(&mut s, Arc::new(|| {}));
        s.current(Action::Navigate(format!("{site}/permission")));
        wait_for(&mut s, deadline, |s| s.tab().title == "ready");
        let request = |s: &mut crate::State| {
            for up in [false, true] {
                s.current(Action::Button(20, 20, up, Default::default()));
            }
            wait_for(s, deadline, |s| {
                s.tab().permission.is_some() || s.tab().title == "default"
            });
            let prompt = s
                .tab()
                .permission
                .as_ref()
                .expect("Chromium dismissed the request before showing it");
            assert_eq!(prompt.origin, site);
            assert_eq!(prompt.kind, browser_protocol::Permission::Notifications);
        };
        request(&mut s);
        let mut rt = narrow(s);
        click(&mut rt, "permission-block");
        wait_for(&mut rt.state, deadline, |s| s.tab().title == "denied");
        click(&mut rt, "site");
        click(&mut rt, "reset-permissions");
        rt.state.current(Action::Reload);
        wait_for(&mut rt.state, deadline, |s| s.tab().title == "ready");
        request(&mut rt.state);
        rt.state.current(Action::Navigate(format!("{site}/keys")));
        wait_for(&mut rt.state, deadline, |s| {
            s.tab().title.starts_with("navigate/")
        });
        assert!(rt.state.tab().permission.is_none());
        drop(rt);
        drop(stop);
        server.join().unwrap();
    }

    const STORAGE_PAGE: &str = r#"<!doctype html><title>Reading profile</title>
        <script src="/control.js"></script><script src="/ads/cbr.js"></script>
        <script>
        const cookie = document.cookie.includes("profile=present");
        const saved = localStorage.getItem("profile") === "present";
        document.cookie = "profile=present; Max-Age=3600; Path=/; SameSite=Lax";
        localStorage.setItem("profile", "present");
        document.title = "storage/" + [cookie, saved, window.control === true,
            window.leaked === true].join("/");
        </script>"#;

    #[test]
    #[ignore = "uses the windowless Chromium host and an isolated profile"]
    fn live_attachment_choices() {
        use crate::{
            State,
            profile::{Options, Profile},
            tests::{click, narrow},
        };
        use browser_protocol::document::{ASSET_DIRECTORY, Field};
        let _guard = crate::host::LIVE_TEST.lock().unwrap();
        let (site, stop, server) = site(Instant::now() + LIMIT * 10);
        let data = tempfile::tempdir().unwrap();
        let options = Options::parse([format!("{site}/upload")]).unwrap();
        let mut s = State::new();
        s.prepare(Profile::named(data.path(), &options).unwrap(), &options)
            .unwrap();
        let root = s.profile.as_ref().unwrap().root.clone();
        let name = "upload-123456789012345678901234";
        let dir = root.join(ASSET_DIRECTORY);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(name),
            r#"[{"name":"draft.txt","type":"text/plain","lastModified":42,"bytes":"aGk="}]"#,
        )
        .unwrap();
        s.tabs[0].history.entries[0].document.fields.push(Field {
            key: r#"[["upload",[]],"input","",null,""]"#.into(),
            kind: "attachment".into(),
            value: "draft.txt".into(),
            asset: Some(name.into()),
        });
        s.wake = Some(Arc::new(|| {}));
        s.start_engine(false).unwrap();
        let wait = |s: &mut State, done: fn(&State) -> bool| {
            let deadline = Instant::now() + LIMIT;
            while !done(s) {
                crate::drain(s);
                assert!(s.error.is_none(), "{:?}", s.error);
                assert!(Instant::now() < deadline, "{}", s.tab().title);
                thread::sleep(Duration::from_millis(10));
            }
        };
        let pending = |s: &State| s.tab().title == "empty" && s.tab().attachments.len() == 1;
        wait(&mut s, pending);
        let mut rt = narrow(s);
        click(&mut rt, "restore-attachment");
        wait(&mut rt.state, |s| s.tab().title == "draft.txt/2");
        rt.state.shutdown(&mut rune::Tx::default());
        drop(rt);
        assert!(dir.join(name).exists());
        let options = Options::parse([]).unwrap();
        let mut s = State::new();
        s.start(
            Profile::named(data.path(), &options).unwrap(),
            &options,
            Arc::new(|| {}),
        )
        .unwrap();
        wait(&mut s, pending);
        let mut rt = narrow(s);
        click(&mut rt, "discard-attachment");
        wait(&mut rt.state, |s| {
            s.tab().history.current().unwrap().document.empty()
        });
        assert_eq!(rt.state.tab().title, "empty");
        rt.state.shutdown(&mut rune::Tx::default());
        drop(rt);
        assert!(!dir.join(name).exists());
        stop.send(()).unwrap();
        server.join().unwrap();
    }

    #[test]
    #[ignore = "uses the windowless Chromium host and an isolated profile"]
    fn live_embedded_recovery() {
        use crate::{
            State,
            profile::{Options, Profile},
        };
        let _guard = crate::host::LIVE_TEST.lock().unwrap();
        let (site, stop, server) = site(Instant::now() + LIMIT * 10);
        let data = tempfile::tempdir().unwrap();
        let launch = |url: Option<String>| {
            let options = Options::parse(url).unwrap();
            let mut s = State::new();
            s.viewport = (900, 600, 1.);
            s.start(
                Profile::named(data.path(), &options).unwrap(),
                &options,
                Arc::new(|| {}),
            )
            .unwrap();
            s
        };
        let wait = |s: &mut State, title: &str, frames: usize| {
            let until = Instant::now() + LIMIT;
            loop {
                crate::drain(s);
                assert!(s.error.is_none(), "{:?}", s.error);
                if s.tab().title == title
                    && s.tab().history.current().is_some_and(|v| {
                        v.document.frames.len() == frames
                            && v.document
                                .frames
                                .iter()
                                .filter(|f| f.path.len() == 1 && f.path[0].url.ends_with("/child"))
                                .all(|f| f.fields.len() == 1 && f.panes.len() == 2)
                    })
                {
                    break;
                }
                assert!(
                    Instant::now() < until,
                    "expected {title}, got {} {:?}",
                    s.tab().title,
                    s.tab().history
                );
                thread::sleep(Duration::from_millis(10));
            }
        };
        let type_at = |s: &mut State, y, key: u8| {
            for up in [false, true] {
                s.current(Action::Button(18, y, up, Default::default()));
            }
            thread::sleep(Duration::from_millis(80));
            s.current(Action::Key(key.to_ascii_uppercase().into(), key.into()));
        };
        let mut s = launch(Some(format!("{site}/editors")));
        wait(&mut s, "seed/-,0,0,0/-,0,0,0/-,0,0,0/edit/-,0,0,0/blank", 0);
        s.current(Action::Focus(true));
        type_at(&mut s, 12, b'a');
        wait(
            &mut s,
            "seeda/-,0,0,0/-,0,0,0/-,0,0,0/edit/-,0,0,0/blank",
            0,
        );
        type_at(&mut s, 72, b'b');
        wait(
            &mut s,
            "seeda/b,17,200,99/-,0,0,0/-,0,0,0/edit/-,0,0,0/blank",
            1,
        );
        type_at(&mut s, 132, b'c');
        wait(
            &mut s,
            "seeda/b,17,200,99/c,17,200,99/-,0,0,0/edit/-,0,0,0/blank",
            2,
        );
        type_at(&mut s, 192, b'd');
        wait(
            &mut s,
            "seeda/b,17,200,99/c,17,200,99/d,17,200,99/edit/-,0,0,0/blank",
            3,
        );
        type_at(&mut s, 256, b'e');
        wait(
            &mut s,
            "seeda/b,17,200,99/c,17,200,99/d,17,200,99/edite/-,0,0,0/blank",
            4,
        );
        type_at(&mut s, 376, b'g');
        let restored = "seeda/b,17,200,99/c,17,200,99/d,17,200,99/edite/-,0,0,0/blankg";
        wait(&mut s, restored, 5);
        type_at(&mut s, 312, b'f');
        wait(
            &mut s,
            "seeda/b,17,200,99/c,17,200,99/d,17,200,99/edite/f,17,200,99/blankg",
            5,
        );
        let path = s.profile.as_ref().unwrap().root.join("session.json");
        s.shutdown(&mut rune::Tx::default());
        drop(s);
        let file = std::fs::read_to_string(&path).unwrap();
        assert!(!file.contains("javascript:") && !file.contains("not saved"));
        // Also validate the read side independently of the capture filter.
        let mut session: serde_json::Value = serde_json::from_str(&file).unwrap();
        let value =
            &mut session["current"]["pages"][0]["entries"][0]["document"]["fields"][0]["value"];
        let mut nodes: serde_json::Value = serde_json::from_str(value.as_str().unwrap()).unwrap();
        let link = nodes["nodes"]
            .as_array_mut()
            .unwrap()
            .iter_mut()
            .find(|node| node[0] == "a")
            .unwrap();
        link[3] = serde_json::json!("javascript:void(0)");
        *value = serde_json::Value::String(nodes.to_string());
        std::fs::write(path, session.to_string()).unwrap();
        let mut s = launch(None);
        wait(&mut s, restored, 5);
        drop(s);
        let mut s = launch(None);
        assert!(s.session.pending.is_some());
        s.restore_session();
        wait(&mut s, restored, 5);
        // A different origin in the same slot must start with a clean form.
        type_at(&mut s, 12, b'r');
        wait(
            &mut s,
            "seeda/b,17,200,99/c,17,200,99/-,0,0,0/edite/-,0,0,0/blankg",
            5,
        );
        // The next page load supplies newer editor text.
        s.current(Action::Reload);
        wait(
            &mut s,
            "newer/b,17,200,99/c,17,200,99/d,17,200,99/edite/-,0,0,0/blankg",
            5,
        );
        s.shutdown(&mut rune::Tx::default());
        drop(s);
        stop.send(()).unwrap();
        server.join().unwrap();
    }

    #[test]
    #[ignore = "uses the windowless Chromium host and an isolated profile"]
    fn live_document_recovery() {
        use crate::{
            State,
            profile::{Options, Profile},
        };
        let _guard = crate::host::LIVE_TEST.lock().unwrap();
        let (site, stop, server) = site(Instant::now() + LIMIT * 10);
        let data = tempfile::tempdir().unwrap();
        let launch = |url: Option<String>| {
            let options = Options::parse(url).unwrap();
            let mut s = State::new();
            s.start(
                Profile::named(data.path(), &options).unwrap(),
                &options,
                Arc::new(|| {}),
            )
            .unwrap();
            s
        };
        let wait = |s: &mut State, title: &str, fields: usize, panes: usize| {
            let until = Instant::now() + LIMIT;
            loop {
                crate::drain(s);
                assert!(s.error.is_none(), "{:?}", s.error);
                if s.tab().title == title
                    && s.tab().history.current().is_some_and(|v| {
                        v.document.fields.len() == fields && v.document.panes.len() == panes
                    })
                {
                    break;
                }
                assert!(
                    Instant::now() < until,
                    "expected {title}, got {} {:?}",
                    s.tab().title,
                    s.tab().history
                );
                thread::sleep(Duration::from_millis(10));
            }
        };
        let mut s = launch(Some(format!("{site}/draft")));
        wait(&mut s, "-/-/0/0/0/0/0/a", 0, 0);
        s.current(Action::Focus(true));
        s.current(Action::Key(65, 97));
        wait(&mut s, "a/-/13/310/47/526/0/a", 1, 2);
        for _ in 0..2 {
            s.current(Action::Key(9, 9));
            s.current(Action::Key(66, 98));
        }
        for ch in b"zb" {
            s.current(Action::Key(ch.to_ascii_uppercase() as i32, *ch as u16));
        }
        wait(&mut s, "a/bbb/13/310/47/526/0/a", 1, 2);
        // Move focus to the checkbox, toggle it and choose option b.
        for ch in b"x yb" {
            s.current(Action::Key(ch.to_ascii_uppercase() as i32, *ch as u16));
        }
        wait(&mut s, "a/bbb/13/310/47/526/1/b", 3, 2);
        let path = s.profile.as_ref().unwrap().root.join("session.json");
        s.shutdown(&mut rune::Tx::default());
        drop(s);
        let file = std::fs::read_to_string(path).unwrap();
        for excluded in ["private", "payment", "password"] {
            assert!(!file.contains(excluded));
        }
        let mut s = launch(None);
        wait(&mut s, "a/-/13/310/47/526/1/b", 3, 2);
        s.current(Action::Navigate(format!("{site}/history/4")));
        wait(&mut s, "/history/4:0:0:2", 0, 0);
        drop(s);
        let mut s = launch(None);
        assert!(s.session.pending.is_some());
        s.restore_session();
        wait(&mut s, "/history/4:0:0:2", 0, 0);

        // Same URL, distinct entry. Forward should recover this draft,
        // but a new visit that replaces the Forward branch should not.
        s.current(Action::Navigate(format!("{site}/draft")));
        wait(&mut s, "-/-/0/0/0/0/0/a", 0, 0);
        s.current(Action::Focus(true));
        s.current(Action::Key(67, 99));
        wait(&mut s, "c/-/13/310/47/526/0/a", 1, 2);
        s.current(Action::Back);
        wait(&mut s, "/history/4:0:0:3", 0, 0);

        // Reopen the middle entry. The two drafts at the same URL on
        // either side must still belong to separate navigation entries.
        let old = s.tab().id;
        let mut tx = rune::Tx::default();
        s.add(&mut tx);
        s.close(0, &mut tx);
        assert!(crate::shortcuts(
            &mut s,
            &rune::KeyEvent {
                key: rune::Key::Command('t'),
                mods: rune::Mods::CMD | rune::Mods::SHIFT,
            },
            &mut tx
        ));
        assert_ne!(s.tab().id, old);
        assert_eq!(s.active, 0);
        wait(&mut s, "/history/4:0:0:3", 0, 0);
        s.current(Action::Forward);
        wait(&mut s, "c/-/13/310/47/526/0/a", 1, 2);
        s.current(Action::Back);
        wait(&mut s, "/history/4:0:0:3", 0, 0);
        s.current(Action::Navigate(format!("{site}/draft")));
        wait(&mut s, "-/-/0/0/0/0/0/a", 0, 0);
        s.current(Action::Back);
        wait(&mut s, "/history/4:0:0:3", 0, 0);
        s.current(Action::Back);
        wait(&mut s, "a/-/13/310/47/526/1/b", 3, 2);
        s.current(Action::Focus(true));
        s.current(Action::Key(82, 114));
        wait(&mut s, "-/-/13/310/47/526/0/a", 0, 2);
        s.current(Action::Key(65, 97));
        wait(&mut s, "a/-/13/310/47/526/0/a", 1, 2);
        s.current(Action::Key(83, 115));
        wait(&mut s, "a/-/13/310/47/526/0/a", 0, 2);
        s.shutdown(&mut rune::Tx::default());
        drop(s);
        stop.send(()).unwrap();
        server.join().unwrap();
    }

    #[test]
    #[ignore = "uses the windowless Chromium host with a loopback fixture"]
    fn live_address_suggestion_revisits_saved_page() {
        use crate::{
            State,
            profile::{Options, Profile},
            tests::{click, narrow},
        };
        use rune::{Key, KeyEvent, Mods};
        let _guard = crate::host::LIVE_TEST.lock().unwrap();
        let deadline = Instant::now() + Duration::from_secs(45);
        let (site, stop, server) = site(deadline);
        let data = tempfile::tempdir().unwrap();
        let url = format!("{site}/keys");
        let options = Options::parse(["--no-ublock".into()]).unwrap();
        let profile = Profile::named(data.path(), &options).unwrap();
        crate::history::Log::open(&profile.root)
            .unwrap()
            .record(&url, "Saved tutorial");
        let mut s = State::new();
        s.start(profile, &options, Arc::new(|| {})).unwrap();
        let mut rt = narrow(s);
        click(&mut rt, "address");
        for key in [Key::Text("tutorial".into()), Key::Down, Key::Enter] {
            rt.key(KeyEvent {
                key,
                mods: Mods::NONE,
            });
            rt.frame(0.016);
        }
        assert!(rt.find("suggestions").is_none());
        let s = &mut rt.state;
        while !s.tab().title.starts_with("navigate/") {
            crate::drain(s);
            assert!(s.error.is_none(), "{:?}", s.error);
            assert!(
                Instant::now() < deadline,
                "last address {} title {}",
                s.tab().url,
                s.tab().title
            );
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(s.tab().url, url);
        assert_eq!(s.visits.entries.len(), 2);
        assert_eq!(s.visits.entries[0].title, s.tab().title);
        assert_eq!(s.visits.entries[1].title, "Saved tutorial");
        drop(rt);
        drop(stop);
        let requests = server.join().unwrap();
        assert_eq!(requests.iter().filter(|p| *p == "/keys").count(), 1);
    }

    #[test]
    #[ignore = "uses the windowless Chromium host with a loopback fixture"]
    fn live_history_and_scroll() {
        use crate::{
            State,
            profile::{Options, Profile},
        };
        let _guard = crate::host::LIVE_TEST.lock().unwrap();
        let (site, stop, server) = site(Instant::now() + LIMIT * 10);
        for ublock in [true, false] {
            let data = tempfile::tempdir().unwrap();
            let launch = |url: Option<String>| {
                let mut options = Options::parse(url).unwrap();
                options.ublock = ublock;
                let mut s = State::new();
                if ublock == options.url.is_some() {
                    s.viewport = (900, 600, 2.);
                }
                s.start(
                    Profile::named(data.path(), &options).unwrap(),
                    &options,
                    Arc::new(|| {}),
                )
                .unwrap();
                s
            };
            let wait = |s: &mut State, path: i32, scrolled: bool| {
                let (x, y) = if scrolled { (101, path * 450) } else { (0, 0) };
                let prefix = format!("/history/{path}:{x}:{y}:");
                let until = Instant::now() + LIMIT;
                loop {
                    crate::drain(s);
                    assert!(s.error.is_none(), "{:?}", s.error);
                    if s.tab().title.starts_with(&prefix)
                        && s.tab()
                            .history
                            .current()
                            .is_some_and(|v| (v.x, v.y) == (x, y))
                    {
                        break;
                    }
                    assert!(
                        Instant::now() < until,
                        "uBlock={ublock} expected {prefix}, got {} {:?}",
                        s.tab().title,
                        s.tab().history
                    );
                    thread::sleep(Duration::from_millis(10));
                }
            };
            let mut s = launch(Some(format!("{site}/history/1")));
            for page in 1..=3 {
                if page != 1 {
                    s.current(Action::Navigate(format!("{site}/history/{page}")));
                }
                wait(&mut s, page, true);
            }
            assert_eq!(s.visits.entries.len(), 3);
            assert_eq!(s.visits.entries[0].title, s.tab().title);
            s.current(Action::Back);
            wait(&mut s, 2, true);
            assert_eq!(s.visits.entries.len(), 4);
            let last_title = s.tab().title.clone();
            s.shutdown(&mut rune::Tx::default());
            drop(s);
            let mut s = launch(None);
            wait(&mut s, 2, true);
            assert_eq!(s.tab().title, "/history/2:101:900:3");
            // Restoring an existing stack must not manufacture new visits.
            assert_eq!(s.visits.entries.len(), 4);
            assert_eq!(s.visits.entries[0].url, s.tab().url);
            assert_eq!(s.visits.entries[0].title, last_title);
            // The fixture calls history.back() once on the restored middle page.
            wait(&mut s, 1, true);
            for page in [2, 3] {
                s.current(Action::Forward);
                wait(&mut s, page, true);
            }
            s.current(Action::Back);
            wait(&mut s, 2, true);
            s.current(Action::Navigate(format!("{site}/history/4")));
            wait(&mut s, 4, false);
            drop(s);
            let mut s = launch(None);
            s.restore_session();
            wait(&mut s, 4, false);
            assert_eq!(s.tab().title, "/history/4:0:0:3");
            s.current(Action::Back);
            wait(&mut s, 2, true);
        }
        drop(stop);
        server.join().unwrap();
    }

    #[test]
    #[ignore = "uses the windowless Chromium host and an isolated profile"]
    fn live_session_recovery() {
        use crate::{
            State,
            profile::{Options, Profile},
            tests::{click, narrow},
        };
        let _guard = crate::host::LIVE_TEST.lock().unwrap();
        let (site, stop, server) = site(Instant::now() + LIMIT * 10);
        let data = tempfile::tempdir().unwrap();
        let launch = || {
            let options = Options::parse([]).unwrap();
            let mut s = State::new();
            s.prepare(Profile::named(data.path(), &options).unwrap(), &options)
                .unwrap();
            crate::setup(&mut s, Arc::new(|| {}));
            assert!(s.error.is_none(), "{:?}", s.error);
            s
        };
        let wait = |s: &mut State, done: fn(&State) -> bool| {
            let deadline = Instant::now() + LIMIT;
            while !done(s) {
                crate::drain(s);
                assert!(s.error.is_none(), "{:?}", s.error);
                assert!(Instant::now() < deadline, "last title {}", s.tab().title);
                thread::sleep(Duration::from_millis(10));
            }
        };
        let filtered = |s: &State| s.tab().title == "network and cosmetic filtered";
        let mut s = launch();
        s.current(Action::Navigate(format!("{site}/persist")));
        wait(&mut s, |s| s.tab().title.starts_with("storage/"));
        s.open_tab(format!("{site}/ubo1"));
        wait(&mut s, filtered);
        s.shutdown(&mut rune::Tx::default());
        drop(s);

        let mut s = launch();
        assert!(s.session.pending.is_none());
        assert_eq!(s.tabs.len(), 2);
        assert_eq!(s.active, 1);
        assert!(s.tabs[0].deferred);
        wait(&mut s, filtered);
        // Close the input pipe to simulate a host exit without crashing CEF.
        s.host.as_mut().unwrap().end_input();
        wait(&mut s, |s| s.host.as_ref().unwrap().events.is_none());
        let mut rt = narrow(s);
        click(&mut rt, "restart-engine");
        wait(&mut rt.state, filtered);
        assert!(rt.state.tabs[0].deferred);
        drop(rt); // skip both shutdown hooks

        let mut rt = narrow(launch());
        assert!(rt.state.tab().url.is_empty());
        click(&mut rt, "restore-session");
        wait(&mut rt.state, filtered);
        assert_eq!(rt.state.tabs.len(), 2);
        rt.state.select(0);
        wait(&mut rt.state, |s| {
            s.tab().title.starts_with("storage/true/true/")
        });
        rt.state.shutdown(&mut rune::Tx::default());
        drop(rt);
        drop(stop);
        let requests = server.join().unwrap();
        assert_eq!(requests.iter().filter(|p| *p == "/persist").count(), 2);
        assert_eq!(requests.iter().filter(|p| *p == "/ubo1").count(), 4);
        assert!(!requests.iter().any(|p| p == "/ads/cbr.js"));
    }

    #[test]
    #[ignore = "starts fresh Chromium processes in two isolated profiles"]
    fn ublock_origin_live_restart() {
        use crate::profile::{Options, Profile};
        let _guard = crate::host::LIVE_TEST.lock().unwrap();
        let (site, stop, server) = site(Instant::now() + LIMIT * 10);
        let data = tempfile::Builder::new()
            .prefix("Application Support ")
            .tempdir()
            .unwrap();
        let mut default_id = None;
        let wait = |s: &mut crate::State, done: fn(&crate::State) -> bool| {
            let deadline = Instant::now() + LIMIT;
            while !done(s) {
                crate::drain(s);
                assert!(s.error.is_none(), "{:?}", s.error);
                assert!(Instant::now() < deadline, "last title {}", s.tab().title);
                thread::sleep(Duration::from_millis(10));
            }
        };
        for (index, name, saved, allowed) in [
            (0, "default", false, false),
            (1, "default", true, false),
            (2, "default", true, true),
            (3, "other", false, false),
            (4, "other", true, true),
            (5, "other", true, false),
        ] {
            eprintln!("Profile restart {index} ({name})");
            let mut options =
                Options::parse(["--profile".into(), name.into(), format!("{site}/persist")])
                    .unwrap();
            if index == 4 {
                options.ublock = false;
            }
            let profile = Profile::named(data.path(), &options).unwrap();
            let mut s = crate::State::new();
            s.start(profile, &options, Arc::new(|| {})).unwrap();
            wait(&mut s, |s| s.tab().title.starts_with("storage/"));
            assert_eq!(
                s.tab().title,
                format!("storage/{saved}/{saved}/true/{allowed}")
            );
            if options.ublock {
                wait(&mut s, |s| !s.tab().actions.is_empty());
            } else {
                assert!(s.tab().actions.is_empty());
            }
            let ublock = s.extensions.list[0].id.clone();
            if index == 0 {
                default_id = Some(ublock);
                s.toggle_bookmark();
                s.toggle_bookmarks_bar();
            } else if name == "default" {
                assert_eq!(Some(ublock), default_id);
                assert_eq!(s.bookmark_index(), Some(0));
                assert!(!s.show_bookmarks);
            } else {
                assert!(s.bookmarks.is_empty() && s.show_bookmarks);
            }
            if index == 1 {
                // Use the power switch in the pinned extension's real popup. It
                // ignores clicks until its script runs, so check with a reload.
                let deadline = Instant::now() + LIMIT;
                while s.tab().title != "storage/true/true/true/true" {
                    assert!(Instant::now() < deadline, "uBlock stayed on");
                    s.press_extension(&s.extensions.list[0].id.clone(), 0);
                    wait(&mut s, |s| {
                        s.popup.as_ref().is_some_and(|p| {
                            p.size.is_some_and(|(_, h)| h > 200)
                                && p.page.title.starts_with("uBlock Origin")
                        })
                    });
                    let settle = |s: &mut crate::State| {
                        let until = Instant::now() + Duration::from_millis(450);
                        while Instant::now() < until {
                            crate::drain(s);
                            thread::sleep(Duration::from_millis(10));
                        }
                    };
                    settle(&mut s);
                    let popup = s.popup.as_ref().unwrap();
                    let (id, middle) = (popup.page.id, popup.size.unwrap().0 / 2);
                    for up in [false, true] {
                        s.send(id, Action::Button(middle, 90, up, Default::default()));
                    }
                    settle(&mut s);
                    s.dismiss_popup();
                    s.current(Action::Reload);
                    s.tabs[0].title.clear();
                    wait(&mut s, |s| s.tab().title.starts_with("storage/"));
                }
            }
        }
        drop(stop);
        let requests = server.join().unwrap();
        assert_eq!(requests.iter().filter(|p| *p == "/ads/cbr.js").count(), 3);
    }
}
