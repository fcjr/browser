//! Run with a graphical desktop. No external pages, profiles, or login required.
use browser_protocol::{Command, Event, read, write};
use std::{
    io::{BufReader, Read},
    process::{Command as Process, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

#[test]
#[ignore = "starts a real Chromium host and requires a desktop"]
fn paints_and_routes_input_to_independent_tabs() {
    let mut host = Process::new(env!("CARGO_BIN_EXE_chromium-host"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = host.stdin.take().unwrap();
    let mut output = BufReader::new(host.stdout.take().unwrap());
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        while let Ok((id, event)) = read::<Event>(&mut output) {
            let mut first = [0; 4];
            let len = event.payload_size().unwrap();
            if len > 0 {
                let mut pixels = vec![0; len];
                output.read_exact(&mut pixels).unwrap();
                first.copy_from_slice(&pixels[..4]);
            }
            if tx.send((id, event, first)).is_err() {
                break;
            }
        }
    });
    let mut send = |id, cmd| write(&mut input, id, cmd, &[]).unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let receive = || {
        rx.recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("waiting for CEF")
    };
    // Inline image keeps favicon retrieval independent of the network.
    let favicon = r#"<link rel="icon" href="data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg' width='16' height='16'><rect width='16' height='16' fill='red'/></svg>">"#;
    for (id, color) in [(1, "red"), (2, "blue")] {
        send(
            id,
            Command::Create(format!(
                "data:text/html,<title>Page{id}</title>{favicon}<body style='margin:0;background:{color}' onclick='document.title=\"Click{id}\"'>test"
            )),
        );
        send(id, Command::Resize(400, 240, 1., [0, 0]));
    }
    let mut painted = [false; 2];
    let mut saw_icon = false;
    while !painted.iter().all(|x| *x) || !saw_icon {
        match receive() {
            (1, Event::Frame(400, 240), [0, 0, 255, 255]) => painted[0] = true,
            (2, Event::Frame(400, 240), [255, 0, 0, 255]) => painted[1] = true,
            (1, Event::Favicon(..), [255, 0, 0, 255]) => saw_icon = true,
            (_, Event::Failure(e), _) => panic!("{e}"),
            _ => {}
        }
    }
    for id in [2, 1] {
        for up in [false, true] {
            send(id, Command::Button(13, 10, up, Default::default()))
        }
        loop {
            if let (tab, Event::Title(title), _) = receive()
                && title.starts_with("Click")
            {
                assert_eq!(tab, id);
                assert_eq!(title, format!("Click{id}"));
                break;
            }
        }
        send(id, Command::Close);
    }
    drop(input);
    assert!(host.wait().unwrap().success());
}
