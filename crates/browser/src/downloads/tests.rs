use super::*;
use crate::tests::{click, narrow};
use std::{
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

fn update(id: u32, state: DownloadState) -> Download {
    Download {
        id,
        name: "report.pdf".into(),
        url: "https://files.test/report".into(),
        received: 5,
        total: 10,
        speed: 0,
        state,
    }
}

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<_> = fs::read_dir(folder)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

// Stand in for Chromium by writing the file it would have received.
fn fill(s: &State, contents: &str) {
    fs::write(
        s.downloads.items[0].saving.as_ref().unwrap().file(),
        contents,
    )
    .unwrap();
}

#[test]
fn server_names_become_one_plain_component() {
    for (input, expected) in [
        ("report.pdf", "report.pdf"),
        ("../../.ssh/config", "_.._.ssh_config"),
        ("C:\\Windows\\a.exe", "C__Windows_a.exe"),
        ("invoice\u{202e}fdp.exe", "invoicefdp.exe"),
        ("a\nb\0.txt", "ab.txt"),
        (" .bashrc. ", "bashrc"),
        ("nul.txt", "_nul.txt"),
        ("COM1", "_COM1"),
        ("..", "download"),
        ("", "download"),
    ] {
        assert_eq!(file_name(input), expected, "{input:?}");
    }
    let long = file_name(&format!("{}.pdf", "é".repeat(400)));
    assert!(long.len() <= 204 && long.ends_with(".pdf"));
}

#[test]
fn a_file_that_appears_later_is_never_overwritten() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("a.tar.gz");
    let mut s = State::new();
    s.receive_download(1, update(1, DownloadState::Waiting));
    s.save_download(1, target.clone());
    fill(&s, "new");
    fs::write(&target, "mine").unwrap();
    fs::write(root.path().join("a.tar (1).gz"), "also mine").unwrap();
    s.receive_download(1, update(1, DownloadState::Complete));
    let saved = root.path().join("a.tar (2).gz");
    assert_eq!(s.downloads.items[0].saved.as_ref(), Some(&saved));
    assert_eq!(fs::read_to_string(&target).unwrap(), "mine");
    assert_eq!(fs::read_to_string(saved).unwrap(), "new");
    assert_eq!(names(root.path()).len(), 3);
}

#[test]
fn confirmed_replacement_waits_for_the_complete_file() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("report.pdf");
    fs::write(&target, "old").unwrap();
    let mut s = State::new();
    for (id, state, expected) in [
        (1, DownloadState::Cancelled, "old"),
        (2, DownloadState::Complete, "new"),
    ] {
        s.receive_download(1, update(id, DownloadState::Waiting));
        s.save_download(u64::from(id), target.clone());
        fill(&s, "new");
        assert_eq!(fs::read_to_string(&target).unwrap(), "old");
        s.receive_download(1, update(id, state));
        assert_eq!(fs::read_to_string(&target).unwrap(), expected);
        assert_eq!(names(root.path()), ["report.pdf"]);
    }
}

#[test]
fn unusable_folders_keep_the_question_open() {
    let root = tempfile::tempdir().unwrap();
    let mut s = State::new();
    s.receive_download(1, update(1, DownloadState::Waiting));
    for target in [
        root.path().to_owned(),
        root.path().join("missing/report.pdf"),
        "relative.pdf".into(),
    ] {
        s.save_download(1, target);
        assert_eq!(s.downloads.items[0].state, DownloadState::Waiting);
        assert!(s.downloads.items[0].error.is_some());
    }
    assert!(names(root.path()).is_empty());
}

#[test]
fn a_failed_move_keeps_the_file_until_it_is_retried() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("report.pdf");
    fs::write(&target, "old").unwrap();
    let mut s = State::new();
    s.receive_download(1, update(1, DownloadState::Waiting));
    s.save_download(1, target.clone());
    fill(&s, "new");
    fs::remove_file(&target).unwrap();
    fs::create_dir(&target).unwrap();
    s.receive_download(1, update(1, DownloadState::Complete));
    assert!(s.downloads.items[0].unpublished());
    s.clear_downloads();
    assert_eq!(s.downloads.items.len(), 1);
    fs::remove_dir(&target).unwrap();
    s.retry_publish(1);
    assert_eq!(fs::read_to_string(&target).unwrap(), "new");
    assert!(s.downloads.items[0].error.is_none());
}

#[test]
fn a_restarted_host_cannot_update_old_downloads() {
    let root = tempfile::tempdir().unwrap();
    let mut s = State::new();
    s.receive_download(1, update(1, DownloadState::Waiting));
    s.save_download(1, root.path().join("report.pdf"));
    // A progress update can cross with the answer.
    s.receive_download(1, update(1, DownloadState::Waiting));
    assert!(s.downloads.waiting().is_none());
    s.downloads.interrupt();
    assert!(names(root.path()).is_empty());
    s.receive_download(1, update(1, DownloadState::Complete));
    assert!(matches!(
        s.downloads.items[0].state,
        DownloadState::Failed {
            resumable: false,
            ..
        }
    ));
    s.receive_download(1, update(1, DownloadState::Waiting));
    assert_eq!(s.downloads.items.len(), 2);
}

#[test]
fn only_the_save_dialog_starts_a_download_and_show_reveals_it() {
    let root = tempfile::tempdir().unwrap();
    let target = root.path().join("mine.pdf");
    let mut s = State::new();
    s.receive_download(1, update(1, DownloadState::Waiting));
    let mut rt = narrow(s);
    click(&mut rt, "save-download");
    let (kind, options) = rt.file_dialog().unwrap();
    assert_eq!(kind, rune::FileDialogKind::Save);
    assert_eq!(options.file_name.as_deref(), Some("report.pdf"));
    rt.resolve_file_dialog(None).unwrap();
    rt.frame(0.02);
    assert_eq!(rt.state.downloads.items[0].state, DownloadState::Waiting);

    click(&mut rt, "save-download");
    rt.resolve_file_dialog(Some(target.clone())).unwrap();
    rt.frame(0.02);
    rt.frame(0.02);
    assert!(rt.find("save-download").is_none());
    assert!(rt.find("download-pause-1").is_some());
    assert!(rt.find("download-progress-1").is_some());
    assert!(!target.exists());

    rt.state
        .receive_download(1, update(1, DownloadState::Paused));
    rt.invalidate();
    rt.frame(0.02);
    assert!(rt.find("download-resume-1").is_some());
    fill(&rt.state, "done");
    rt.state
        .receive_download(1, update(1, DownloadState::Complete));
    rt.invalidate();
    rt.frame(0.02);
    assert!(rt.take_path_requests().is_empty(), "opened without a click");
    click(&mut rt, "download-reveal-1");
    let requests = rt.take_path_requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, target);
    assert_eq!(requests[0].action, rune::PathAction::Reveal);

    click(&mut rt, "downloads-clear");
    assert!(rt.state.downloads.items.is_empty());
    assert!(target.exists());
    click(&mut rt, "downloads-close");
    // The browser menu scrolls in a short window.
    rt.set_viewport((900., 900.), 1.);
    rt.frame(0.02);
    rt.frame(0.02);
    click(&mut rt, "menu");
    // Let the panel grow from its previous size before clicking inside it.
    for _ in 0..60 {
        rt.frame(0.02);
    }
    click(&mut rt, "menu-downloads");
    assert!(matches!(rt.state.menu, Some(Menu::Downloads)));
}

const BIG: usize = 6 * 1024 * 1024;

fn byte(i: usize) -> u8 {
    (i % 251) as u8
}

fn serve(socket: TcpStream, release: &AtomicBool, log: &Mutex<Vec<String>>) -> io::Result<()> {
    socket.set_nonblocking(false)?;
    socket.set_read_timeout(Some(Duration::from_secs(5)))?;
    let mut reader = BufReader::new(&socket);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let path = line.split_whitespace().nth(1).unwrap_or("").to_owned();
    let mut start = 0;
    loop {
        line.clear();
        if reader.read_line(&mut line)? == 0 || line.trim().is_empty() {
            break;
        }
        if let Some(range) = line.to_ascii_lowercase().strip_prefix("range: bytes=") {
            start = range.split('-').next().unwrap().parse().unwrap_or(0);
        }
    }
    log.lock().unwrap().push(format!("{path}@{start}"));
    let mut out = &socket;
    let attachment = |name: &str| {
        format!(
            "Content-Type: application/octet-stream\r\nConnection: close\r\n\
             Content-Disposition: attachment; filename=\"{name}\"\r\n\
             ETag: \"one\"\r\nLast-Modified: Mon, 01 Jan 2024 00:00:00 GMT\r\nAccept-Ranges: bytes\r\n"
        )
    };
    let body: Vec<u8> = (0..BIG).map(byte).collect();
    match path.split('?').next().unwrap() {
        "/small" => write!(
            out,
            "HTTP/1.1 200 OK\r\n{}Content-Length: 5\r\n\r\nhello",
            attachment("report.txt")
        ),
        "/extension" => write!(
            out,
            "HTTP/1.1 200 OK\r\nContent-Type: application/x-chrome-extension\r\n\
             Connection: close\r\nContent-Length: 4\r\n\r\nCr24"
        ),
        "/held" | "/broken" | "/early" => {
            if start > 0 {
                write!(
                    out,
                    "HTTP/1.1 206 Partial Content\r\n{}Content-Range: bytes {start}-{}/{BIG}\r\nContent-Length: {}\r\n\r\n",
                    attachment("big.bin"),
                    BIG - 1,
                    BIG - start
                )?;
                return out.write_all(&body[start..]);
            }
            write!(
                out,
                "HTTP/1.1 200 OK\r\n{}Content-Length: {BIG}\r\n\r\n",
                attachment("big.bin")
            )?;
            out.write_all(&body[..BIG / 2])?;
            while !release.load(Ordering::Relaxed) {
                thread::sleep(Duration::from_millis(5));
            }
            if path == "/broken" {
                // Reset rather than close, so Chromium sees a network error.
                return Ok(());
            }
            out.write_all(&body[BIG / 2..])
        }
        _ => write!(
            out,
            "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\nContent-Length: 20\r\n\r\n<title>Files</title>"
        ),
    }
}

struct Site {
    origin: String,
    release: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    log: Arc<Mutex<Vec<String>>>,
    server: Option<thread::JoinHandle<()>>,
}

impl Site {
    fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let (release, stop, log) = <(Arc<AtomicBool>, Arc<AtomicBool>, Arc<Mutex<_>>)>::default();
        let (gate, end, requests) = (release.clone(), stop.clone(), log.clone());
        let server = thread::spawn(move || {
            while !end.load(Ordering::Relaxed) {
                if let Ok((socket, _)) = listener.accept() {
                    let (gate, requests) = (gate.clone(), requests.clone());
                    thread::spawn(move || {
                        // Cancelled downloads close their socket early.
                        let _ = serve(socket, &gate, &requests);
                    });
                } else {
                    thread::sleep(Duration::from_millis(5));
                }
            }
        });
        Self {
            origin,
            release,
            stop,
            log,
            server: Some(server),
        }
    }
}

impl Drop for Site {
    fn drop(&mut self) {
        self.release.store(true, Ordering::Relaxed);
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.server.take().unwrap().join();
    }
}

fn wait(s: &mut State, what: &str, mut ready: impl FnMut(&State) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        crate::drain(s);
        if ready(s) {
            return;
        }
        assert!(s.error.is_none(), "{:?}", s.error);
        assert!(
            Instant::now() < deadline,
            "waiting for {what}, last saw {:?}",
            s.downloads
                .items
                .iter()
                .map(|i| (&i.name, &i.state, i.received, &i.error))
                .collect::<Vec<_>>()
        );
        thread::sleep(Duration::from_millis(5));
    }
}

fn request(s: &mut State, site: &Site, path: &str) -> u64 {
    let last = s.downloads.items.first().map_or(0, |i| i.key);
    s.current(Command::Navigate(format!("{}{path}", site.origin)));
    wait(s, "a download request", |s| {
        s.downloads.items.first().is_some_and(|i| i.key > last)
    });
    s.downloads.items[0].key
}

fn partial(folder: &Path) -> Option<PathBuf> {
    let staging = names(folder)
        .into_iter()
        .find(|n| n.starts_with(".browser-download-"))?;
    Some(folder.join(staging).join("download"))
}

#[test]
#[ignore = "uses the windowless Chromium host with a loopback fixture"]
fn live_downloads_need_consent_and_support_pause_resume_and_cancel() {
    let _guard = crate::host::LIVE_TEST.lock().unwrap();
    let site = Site::start();
    let folder = tempfile::tempdir().unwrap();
    let options = profile::Options::parse([
        "--temporary".into(),
        "--no-ublock".into(),
        format!("{}/page", site.origin),
    ])
    .unwrap();
    let mut s = State::new();
    s.start(
        profile::Profile::open(&options).unwrap(),
        &options,
        Arc::new(|| {}),
    )
    .unwrap();
    wait(&mut s, "the page", |s| s.tab().title == "Files");
    let staging = s
        .profile
        .as_ref()
        .unwrap()
        .root
        .join("chromium/Default/Pending Downloads");
    let state = |s: &State| s.downloads.items[0].state.clone();
    let expected: Vec<u8> = (0..BIG).map(byte).collect();

    // Unanswered bytes stay in the profile. Discarding removes them.
    let key = request(&mut s, &site, "/small");
    assert_eq!(state(&s), DownloadState::Waiting);
    assert_eq!(s.downloads.items[0].name, "report.txt");
    assert_eq!(s.downloads.items[0].source, "127.0.0.1");
    wait(&mut s, "the staged file", |_| names(&staging).len() == 1);
    s.dismiss_download(key);
    wait(&mut s, "the discarded file", |_| names(&staging).is_empty());
    assert!(names(folder.path()).is_empty());

    let key = request(&mut s, &site, "/small");
    let target = folder.path().join("report.txt");
    s.save_download(key, target.clone());
    wait(&mut s, "a small file", |s| {
        s.downloads.items[0].saved.is_some()
    });
    assert_eq!(fs::read_to_string(&target).unwrap(), "hello");
    assert_eq!(names(folder.path()), ["report.txt"]);
    #[cfg(target_os = "macos")]
    assert!(
        std::process::Command::new("/usr/bin/xattr")
            .args(["-p", "com.apple.quarantine"])
            .arg(&target)
            .output()
            .unwrap()
            .status
            .success(),
        "Gatekeeper needs the quarantine mark"
    );

    // Pause with the server still holding the second half.
    let key = request(&mut s, &site, "/held");
    let target = folder.path().join("big.bin");
    s.save_download(key, target.clone());
    wait(&mut s, "half the file", |s| {
        s.downloads.items[0].received >= (BIG / 2) as u64
    });
    assert_eq!(s.downloads.items[0].total, BIG as u64);
    s.control_download(key, DownloadAction::Pause);
    wait(&mut s, "a pause", |s| state(s) == DownloadState::Paused);
    site.release.store(true, Ordering::Relaxed);
    let pause = Instant::now() + Duration::from_millis(700);
    wait(&mut s, "time to pass", |_| Instant::now() > pause);
    assert_eq!(state(&s), DownloadState::Paused);
    assert!(!target.exists());
    s.control_download(key, DownloadAction::Resume);
    wait(&mut s, "the resumed file", |s| {
        s.downloads.items[0].saved.is_some()
    });
    assert!(fs::read(&target).unwrap() == expected);

    // Cancelling a confirmed replacement leaves the old file alone.
    site.release.store(false, Ordering::Relaxed);
    let key = request(&mut s, &site, "/held");
    s.save_download(key, target.clone());
    wait(&mut s, "a partial file", |_| {
        partial(folder.path()).is_some_and(|p| p.exists())
    });
    s.dismiss_download(key);
    wait(&mut s, "a cancellation", |s| {
        state(s) == DownloadState::Cancelled
    });
    assert!(fs::read(&target).unwrap() == expected);
    wait(&mut s, "a clean folder", |_| {
        names(folder.path()) == ["big.bin", "report.txt"]
    });

    // A dropped connection continues from the partial file.
    let key = request(&mut s, &site, "/broken");
    let broken = folder.path().join("broken.bin");
    s.save_download(key, broken.clone());
    wait(&mut s, "half the file", |s| {
        s.downloads.items[0].received >= (BIG / 2) as u64
    });
    site.release.store(true, Ordering::Relaxed);
    let mut retried = false;
    let deadline = Instant::now() + Duration::from_secs(10);
    while s.downloads.items[0].saved.is_none() {
        crate::drain(&mut s);
        if !retried
            && matches!(
                state(&s),
                DownloadState::Failed {
                    resumable: true,
                    ..
                }
            )
        {
            retried = true;
            s.control_download(key, DownloadAction::Resume);
        }
        assert!(Instant::now() < deadline, "stuck at {:?}", state(&s));
        thread::sleep(Duration::from_millis(5));
    }
    assert!(fs::read(&broken).unwrap() == expected);
    assert!(
        site.log
            .lock()
            .unwrap()
            .iter()
            .any(|r| r.starts_with("/broken@") && r != "/broken@0"),
        "{:?}",
        site.log.lock().unwrap()
    );

    request(&mut s, &site, "/extension");
    assert!(matches!(
        state(&s),
        DownloadState::Failed {
            resumable: false,
            ..
        }
    ));

    // A cancel right behind the answer must reach Chromium too. Otherwise these
    // take every connection to the site, and the next download never starts.
    site.release.store(false, Ordering::Relaxed);
    let early = tempfile::tempdir().unwrap();
    for n in 0..20 {
        let key = request(&mut s, &site, &format!("/early?{n}"));
        s.save_download(key, early.path().join("cancelled.bin"));
        s.dismiss_download(key);
        wait(&mut s, "a cancellation", |s| {
            state(s) == DownloadState::Cancelled
        });
    }
    wait(&mut s, "a clean folder", |_| names(early.path()).is_empty());

    // Closing the page ends its download rather than hiding it.
    let key = request(&mut s, &site, "/held");
    s.save_download(key, folder.path().join("closed.bin"));
    wait(&mut s, "a partial file", |_| {
        partial(folder.path()).is_some_and(|p| p.exists())
    });
    s.open_tab("about:blank".into());
    s.close(0, &mut Tx::default());
    wait(&mut s, "a cancellation", |s| {
        state(s) == DownloadState::Cancelled
    });
    wait(&mut s, "a clean folder", |_| {
        names(folder.path()) == ["big.bin", "broken.bin", "report.txt"]
    });
}
