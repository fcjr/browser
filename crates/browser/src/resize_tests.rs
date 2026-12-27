use super::*;
use std::time::{Duration, Instant};

#[test]
#[ignore = "measures a live Chromium resize sweep on a graphical desktop"]
fn resize_sweep() {
    let _guard = host::LIVE_TEST.lock().unwrap();
    let mut state = State::new();
    state.host = Some(
        Host::launch(
            &mut std::process::Command::new(host::default_host().unwrap()),
            std::sync::Arc::new(|| {}),
        )
        .unwrap(),
    );
    state.current(Command::Create(
        r#"data:text/html,<title>Ready</title>
           <body style="background:navy;color:white;font:32px system-ui">
           <output></output><script>
           function paint(t) {
             document.querySelector('output').textContent = innerWidth + ' x ' + innerHeight + ' ' + t;
             requestAnimationFrame(paint);
           }
           requestAnimationFrame(paint);
           </script>"#.into()
    ));
    let mut rt = rune::Runtime::new(
        state,
        view::view,
        (800., 600.),
        rune::Env {
            system_dark: false,
            scale: 2.,
        },
    );
    let step = |rt: &mut rune::Runtime<State>| {
        if drain(&mut rt.state) {
            rt.invalidate();
        }
        assert!(rt.state.error.is_none(), "{:?}", rt.state.error);
        rt.frame(1. / 120.);
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    let size = |s: &State| s.tab().surface.latest().map(|f| f.size);
    step(&mut rt);
    step(&mut rt);
    let initial = rt.state.viewport;
    let first = browser_protocol::presentation_size([1600, (initial.1 * 2) as u32]);
    while rt.state.tab().title != "Ready" || size(&rt.state) != Some(first) {
        assert!(Instant::now() < deadline);
        step(&mut rt);
        std::thread::sleep(Duration::from_millis(2));
    }
    let mut ticks = Vec::new();
    let mut updates = 0;
    let mut uncovered = 0;
    let mut extended = 0;
    let mut prev = size(&rt.state);
    let before = rt.stats.commits;
    let start = Instant::now();
    for i in 1..=180 {
        let tick = Instant::now();
        let d = 90 - (90i32 - i).abs();
        rt.set_viewport(((800 + d * 6) as f32, (600 + d * 3) as f32), 2.);
        step(&mut rt);
        let current = size(&rt.state);
        if let Some([w, h]) = current {
            let [needed_w, needed_h] = [(800 + d * 6) as u32 * 2, (initial.1 + d * 3) as u32 * 2];
            let pad = browser_protocol::EDGE_PAD;
            if w < needed_w || h < needed_h {
                uncovered += 1;
                eprintln!("uncovered at {i}: {w} x {h}, needed {needed_w} x {needed_h}");
            } else if w - pad < needed_w || h - pad < needed_h {
                extended += 1;
            }
        }
        if current != prev {
            updates += 1;
            prev = current;
        }
        ticks.push(tick.elapsed());
        let next = start + Duration::from_secs_f64(i as f64 / 120.);
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
    }
    let end = Instant::now();
    let commits = rt.stats.commits - before;
    while size(&rt.state) != Some(first) || rt.state.viewport != initial {
        assert!(
            end.elapsed() < Duration::from_secs(3),
            "stalled at {:?}",
            size(&rt.state)
        );
        step(&mut rt);
        std::thread::sleep(Duration::from_millis(2));
    }
    ticks.sort_unstable();
    eprintln!(
        "180 resize ticks in {:?}, {commits} commits, median {:?}, p95 {:?}, max {:?}, {updates} distinct page sizes, settled in {:?}",
        end - start,
        ticks[90],
        ticks[171],
        ticks[179],
        end.elapsed()
    );
    eprintln!("{extended} ticks covered by extended edges, {uncovered} ticks uncovered");
    assert!(updates > 1);
}

#[test]
fn pending_page_resize_keeps_the_top_left_and_texel_size() {
    let mut rt = tests::narrow(State::new());
    rt.set_viewport((500., 650.), 1.);
    rt.frame(0.016);
    let page = &rt.surfaces()[0];
    let placement = |size| page.fit.placement(page.place, [500., 400.], size).unwrap();
    // The 360 × 300 frame covers the new bounds without scaling. The
    // extra edge pixels stay clipped when the viewport shrinks again.
    let [w, h] = browser_protocol::presentation_size([360, 300]);
    let (rect, crop) = placement((w, h));
    assert_eq!(rect, [0., 0., 500., 400.]);
    assert_eq!(crop, [0., 0., 500. / w as f32, 400. / h as f32]);
    assert_eq!(placement((1000, 800)).1, [0., 0., 0.5, 0.5]);
}

#[test]
fn moving_the_window_preserves_page_coordinates_and_tracks_scale() {
    let mut rt = tests::narrow(State::new());
    rt.frame(0.);
    let local = rt.state.page_origin;
    let (w, h, _) = rt.state.viewport;
    rt.set_window_origin((-1440., 100.));
    rt.frame(0.016);
    rt.frame(0.016);
    let origin = [local.0.round() as i32 - 1440, local.1.round() as i32 + 100];
    assert_eq!(rt.state.screen_origin, origin);
    assert_eq!(rt.state.page_origin, local);
    rt.set_viewport((360., 530.), 2.);
    rt.frame(0.016);
    rt.frame(0.016);
    assert_eq!(rt.state.viewport, (w, h, 2.));
    assert_eq!(rt.state.screen_origin, origin);
}

#[test]
fn continuous_page_input_skips_chrome_layout() {
    let mut rt = tests::narrow(State::new());
    rt.check_live_only(false);
    rt.set_viewport((1160., 780.), 2.);
    rt.frame(0.);
    rt.pointer_move(500., 300.);
    rt.frame(0.016);
    for kind in ["pointer", "wheel", "drag"] {
        if kind == "drag" {
            rt.pointer_down(500., 300.);
            rt.frame(0.016);
        }
        let start = Instant::now();
        let before = rt.stats.commits;
        for i in 0..240 {
            if kind == "wheel" {
                rt.wheel_event(
                    rune::WheelEvent::new(0., -6.25)
                        .at(500., 300.)
                        .precise(true),
                );
            } else {
                rt.pointer_move(500. + i as f32, 300.);
            }
            rt.frame(1. / 120.);
        }
        eprintln!("240 {kind} updates in {:?}", start.elapsed());
        assert_eq!(rt.stats.commits, before, "{kind} rebuilt browser chrome");
    }
}

#[test]
fn wheel_preserves_fractional_travel_within_a_gesture() {
    use rune::{GesturePhase, WheelEvent};
    let mut wheel = view::WheelRemainder::default();
    let mut travel = (0, 0);
    for _ in 0..40 {
        if let Some(Command::Wheel(_, _, x, y)) = wheel.take(1, WheelEvent::new(0.25, -0.125)) {
            travel.0 += x;
            travel.1 += y;
        }
    }
    assert_eq!(travel, (10, -5));
    let small = || WheelEvent::new(0.5, 0.);
    assert!(wheel.take(1, small()).is_none());
    assert!(
        wheel
            .take(1, WheelEvent::new(0., -1.))
            .is_some_and(|cmd| matches!(cmd, Command::Wheel(_, _, 0, -1)))
    );
    assert!(wheel.take(2, small()).is_none());
    assert!(wheel.take(2, small().phase(GesturePhase::Began)).is_none());
    assert!(
        wheel
            .take(2, WheelEvent::new(0., 0.).phase(GesturePhase::Ended))
            .is_none()
    );
    assert!(wheel.take(2, small()).is_none());
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "measures a local scrolling page on a Metal desktop"]
fn scroll_cadence() {
    let _guard = host::LIVE_TEST.lock().unwrap();
    let mut host = Host::launch(
        &mut std::process::Command::new(host::default_host().unwrap()),
        std::sync::Arc::new(|| {}),
    )
    .unwrap();
    let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/scroll.html");
    let url = url::Url::from_file_path(fixture).unwrap();
    host.send(1, Command::Create(url.into())).unwrap();
    host.send(1, Command::Resize(1160, 748, 2., [0, 0]))
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(15);
    let mut measuring = false;
    let mut times = Vec::new();
    let events = host.events.take().unwrap();
    loop {
        let (_, event, _) = events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("scroll timed out");
        match event {
            Event::Title(t) if t == "Measuring scroll" => measuring = true,
            Event::Title(t) if t.starts_with("ScrollBench") => {
                eprintln!("{t}");
                break;
            }
            Event::MetalFrame if measuring => times.push(Instant::now()),
            Event::Failure(e) => panic!("{e}"),
            Event::Frame(..) => panic!("expected Metal frames"),
            _ => {}
        }
    }
    // The display's actual refresh rate and system load vary. Require progress
    // and report timing, leaving the rate out of the pass/fail condition.
    assert!(times.len() > 4, "scroll did not deliver Metal frames");
    let mut intervals = times.windows(2).map(|p| p[1] - p[0]).collect::<Vec<_>>();
    intervals.sort_unstable();
    let elapsed = times.last().unwrap().duration_since(times[0]);
    eprintln!(
        "Metal delivery {:.1} Hz, median {:?}, p95 {:?}",
        intervals.len() as f64 / elapsed.as_secs_f64(),
        intervals[intervals.len() / 2],
        intervals[intervals.len() * 95 / 100]
    );

    // A finished animation should not keep capturing at the active rate.
    let end = Instant::now() + Duration::from_secs(2);
    let mut idle = 0;
    while Instant::now() < end {
        match events.recv_timeout(end.saturating_duration_since(Instant::now())) {
            Ok((_, Event::MetalFrame, _))
                if end.saturating_duration_since(Instant::now()) <= Duration::from_secs(1) =>
            {
                idle += 1
            }
            Ok((_, Event::Failure(e), _)) => panic!("{e}"),
            Ok(_) => {}
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => break,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                panic!("host closed during idle")
            }
        }
    }
    eprintln!("Metal frames in one idle second: {idle}");
    assert!(idle < 10, "capture continued after scrolling stopped");

    // A real wheel input after idle should wake the compositor and move the document.
    let start = Instant::now();
    host.send(1, Command::Wheel(540, 300, 0, -64)).unwrap();
    let mut first = None;
    let mut scrolled = false;
    let deadline = start + Duration::from_secs(3);
    loop {
        let (_, event, _) = events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("wheel did not resume scrolling");
        match event {
            Event::MetalFrame => {
                first.get_or_insert(start.elapsed());
            }
            Event::Title(t) if t == "Scrolled" => scrolled = true,
            Event::Failure(e) => panic!("{e}"),
            _ => {}
        }
        if let Some(elapsed) = first
            && scrolled
        {
            eprintln!("First Metal frame after idle wheel input in {elapsed:?}");
            break;
        }
    }
}

#[test]
fn focused_page_clicks_and_keys_skip_chrome_layout() {
    let mut rt = tests::narrow(State::new());
    rt.set_viewport((1160., 780.), 2.);
    rt.frame(0.);
    rt.pointer_move(500., 300.);
    rt.pointer_down(500., 300.);
    rt.pointer_up(500., 300.);
    rt.frame(0.016);
    let before = rt.stats.commits;
    let skips = rt.live_only_events();
    for key in [Key::Text("abc".into()), Key::Backspace, Key::Enter] {
        rt.key(KeyEvent {
            key,
            mods: Default::default(),
        });
        rt.frame(0.016);
    }
    assert_eq!(rt.stats.commits, before, "keys rebuilt the toolbar");
    assert!(rt.live_only_events() >= skips + 3);
    rt.pointer_down(500., 300.);
    rt.frame(0.016);
    rt.pointer_up(500., 300.);
    rt.frame(0.016);
    assert_eq!(rt.stats.commits, before, "repeat click rebuilt the toolbar");
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires a graphical macOS session and patched Chromium"]
fn live_layer_handles_page_input_and_resizes_without_frame_copies() {
    let _guard = host::LIVE_TEST.lock().unwrap();
    let mut host = Host::launch(
        &mut std::process::Command::new(host::default_host().unwrap()),
        std::sync::Arc::new(|| {}),
    )
    .unwrap();
    let url = r#"data:text/html,<body style="background:navy"><script>
        let readyAt;
        function current(event) {
            return event.timeStamp >= readyAt && event.timeStamp <= performance.now();
        }
        onpointerdown = event => {
            document.title = !current(event) ? 'Stale click' :
                document.hasFocus() ? 'Clicked' : 'Unfocused';
            document.body.style.background = 'green';
            document.body.style.height = '4000px';
            scrollTo(0, 345);
        };
        onkeydown = event => { document.title = current(event) ? 'Typed' : 'Stale key' };
        onresize = () => { if (innerWidth === 812) document.title = 'Resized' };
        requestAnimationFrame(() => requestAnimationFrame(() => {
            readyAt = performance.now();
            document.title = 'Ready';
        }));
    </script>"#;
    host.send(1, Command::CreateLayer(url.into())).unwrap();
    host.send(1, Command::Resize(900, 600, 2., [0, 0])).unwrap();
    host.send(1, Command::Visible(true)).unwrap();
    let events = host.events.take().unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    let (mut ready, mut layer, mut sent) = (false, false, false);
    let (mut scrolled, mut resized) = (false, false);
    loop {
        let (id, event, _) = events
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .expect("page did not respond");
        assert_eq!(id, 1);
        match event {
            Event::LayerContext(id) => {
                assert_ne!(id, 0);
                layer = true;
            }
            Event::Title(t) if t == "Ready" => ready = true,
            Event::Title(t) if t.starts_with("Stale ") => panic!("invalid event timestamp: {t}"),
            Event::Title(t) if t == "Unfocused" => panic!("click did not restore page focus"),
            Event::Title(t) if t == "Clicked" => host.send(1, Command::Key(65, 97)).unwrap(),
            Event::Title(t) if t == "Typed" => {
                host.send(1, Command::Resize(850, 600, 2., [0, 0])).unwrap();
                host.send(1, Command::Resize(812, 600, 2., [0, 0])).unwrap();
            }
            Event::Scroll(_, y) if y != 0 => {
                assert_eq!(y, 345, "scroll offsets must be in CSS pixels");
                scrolled = true;
            }
            Event::Title(t) if t == "Resized" => resized = true,
            Event::Failure(e) => panic!("{e}"),
            Event::MetalFrame | Event::Frame(..) => panic!("expected a live compositor layer"),
            _ => {}
        }
        if resized && scrolled {
            break;
        }
        if ready && layer && !sent {
            sent = true;
            // Simulate returning from an address bar edit.
            host.send(1, Command::Focus(false)).unwrap();
            host.send(1, Command::Button(150, 150, false, Default::default()))
                .unwrap();
            host.send(1, Command::Button(150, 150, true, Default::default()))
                .unwrap();
        }
    }
}
