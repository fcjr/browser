//! Find is local to each live tab. Queries never enter session snapshots.
use super::*;

#[derive(Default)]
pub(super) struct Find {
    pub open: bool,
    pub input: TextEdit,
    request: u64,
    pub result: Option<Matches>,
}

#[derive(Debug)]
pub(super) struct Matches {
    pub active: i32,
    pub count: i32,
    pub selection: [i32; 4],
}

impl Find {
    pub fn receive(&mut self, request: u64, result: Matches) -> bool {
        if !self.open || self.input.text.is_empty() || request != self.request {
            return false;
        }
        self.result = Some(result);
        true
    }

    pub fn dismiss(&mut self) {
        self.open = false;
        self.result = None;
    }
}

impl State {
    pub fn open_find(&mut self, tx: &mut Tx) {
        self.show_find(true, tx);
    }

    fn show_find(&mut self, forward: bool, tx: &mut Tx) {
        self.menu = None;
        self.dismiss_popup();
        let find = &mut self.tabs[self.active].find;
        let resume = !find.open && !find.input.text.is_empty();
        find.open = true;
        find.input.set_selection(0, find.input.text.len());
        tx.focus("find", true);
        if resume {
            self.search(forward);
        }
    }

    pub fn close_find(&mut self, tx: &mut Tx) {
        self.tabs[self.active].find.dismiss();
        self.current(Command::StopFinding);
        tx.focus("page", false);
    }

    pub fn step_find(&mut self, forward: bool, tx: &mut Tx) {
        if !self.tab().find.open {
            self.show_find(forward, tx);
        } else if !self.tab().find.input.text.is_empty() {
            self.search(forward);
        }
    }

    pub fn find_changed(&mut self, _: &mut Tx) {
        self.tabs[self.active].find.result = None;
        self.search(true);
    }

    fn search(&mut self, forward: bool) {
        let find = &mut self.tabs[self.active].find;
        find.request = find.request.wrapping_add(1);
        let command = if find.input.text.is_empty() {
            Command::StopFinding
        } else {
            Command::Find {
                request: find.request,
                text: find.input.text.clone(),
                forward,
            }
        };
        self.current(command);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::click;
    use rune::{Mods, Runtime};

    fn runtime() -> Runtime<State> {
        let mut rt = rune::App::new(AppSpec {
            on_key: Some(shortcuts),
            poll: Some(poll),
            ..AppSpec::new("Browser", (360., 530.), State::new, view::view)
        })
        .headless_runtime((360., 530.), rune::Env::new(false, 1.));
        rt.frame(0.);
        rt.frame(0.);
        rt
    }

    fn press(rt: &mut Runtime<State>, key: Key, mods: Mods) {
        rt.key(KeyEvent { key, mods });
        rt.frame(0.016);
    }

    #[test]
    fn overlay_keeps_page_geometry_and_searches_separate() {
        let mut rt = runtime();
        let viewport = rt.state.viewport;
        click(&mut rt, "address");
        press(&mut rt, Key::Command('f'), Mods::CMD);
        press(&mut rt, Key::Text("cat".into()), Mods::NONE);
        assert_eq!(rt.state.tab().find.input.text, "cat");
        assert!(rt.state.tab().address.text.is_empty());
        let first = rt.state.tab().find.request;
        assert!(first > 0);
        let (_, top) = rt.find("find").unwrap();
        assert!((top - rt.state.page_origin.1 - 28.).abs() < 1.);
        press(&mut rt, Key::Command('f'), Mods::CMD);
        press(&mut rt, Key::Text("fish".into()), Mods::NONE);
        let find = &mut rt.state.tabs[0].find;
        assert_eq!(find.input.text, "fish");
        let result = || Matches {
            active: 2,
            count: 3,
            selection: [300, 10, 35, 17],
        };
        assert!(!find.receive(first, result()));
        assert!(find.receive(find.request, result()));
        rt.invalidate();
        rt.frame(0.016);
        assert!(rt.find("find-count").is_some());
        assert!(rt.find("find").unwrap().1 > top + 200.);
        assert_eq!(rt.state.viewport, viewport);
        press(&mut rt, Key::Command('t'), Mods::CMD);
        assert!(rt.find("find").is_none());
        click(&mut rt, "menu");
        click(&mut rt, "menu-find");
        press(&mut rt, Key::Text("dog".into()), Mods::NONE);
        assert_eq!(rt.state.tab().find.input.text, "dog");
        click(&mut rt, "find-close");
        assert!(rt.find("find").is_none());
        click(&mut rt, "choose-1");
        assert_eq!(rt.state.tab().find.input.text, "fish");
        assert!(rt.find("find-count").is_some());
        click(&mut rt, "page");
        rt.state.tabs[0].loading = true;
        press(&mut rt, Key::Escape, Mods::NONE);
        assert!(rt.state.tab().loading);
        assert!(rt.find("find").is_none());
        assert!(!rt.state.tabs[0].find.receive(first, result()));
    }

    #[test]
    #[ignore = "requires the patched windowless Chromium host"]
    fn live_find_highlights_steps_and_scrolls() {
        let _guard = host::LIVE_TEST.lock().unwrap();
        let mut rt = runtime();
        let mut options =
            profile::Options::parse(["--temporary".into(), "--no-ublock".into()]).unwrap();
        options.url = Some(
            r#"data:text/html,<body>
            <p>Needle</p><p style="margin-top:2600px">NEEDLE</p>
            <iframe srcdoc="<p>Embedded</p>"></iframe>
            <script>onclick=()=>document.title='Clicked';
            onscroll=()=>document.title=scrollY>1000?'Bottom':'Top';
            onkeydown=()=>document.title='Page focused';
            // Chromium drops clicks until the page has painted.
            onload=()=>requestAnimationFrame(()=>requestAnimationFrame(()=>document.title='Ready'))</script>"#
                .into(),
        );
        rt.state
            .start(
                profile::Profile::open(&options).unwrap(),
                &options,
                std::sync::Arc::new(|| {}),
            )
            .unwrap();
        let wait = |rt: &mut Runtime<State>, expected: Option<(i32, i32)>, title: &str| {
            let deadline = Instant::now() + Duration::from_secs(8);
            loop {
                rt.frame(0.016);
                let tab = rt.state.tab();
                assert!(rt.state.error.is_none(), "{:?}", rt.state.error);
                if tab.title == title
                    && tab.find.result.as_ref().map(|r| (r.active, r.count)) == expected
                {
                    break;
                }
                assert!(
                    Instant::now() < deadline,
                    "expected {title} {expected:?}, got {} {:?}",
                    tab.title,
                    tab.find.result
                );
                std::thread::sleep(Duration::from_millis(8));
            }
        };
        wait(&mut rt, None, "Ready");
        // A search starts at the caret, so click above the first match.
        let (x, y) = rt.state.page_origin;
        rt.pointer_down(x + 20., y + 4.);
        rt.pointer_up(x + 20., y + 4.);
        wait(&mut rt, None, "Clicked");
        press(&mut rt, Key::Command('f'), Mods::CMD);
        for ch in "needle".chars() {
            press(&mut rt, Key::Text(ch.to_string()), Mods::NONE);
        }
        wait(&mut rt, Some((1, 2)), "Clicked");
        press(&mut rt, Key::Enter, Mods::NONE);
        wait(&mut rt, Some((2, 2)), "Bottom");
        press(&mut rt, Key::Enter, Mods::SHIFT);
        wait(&mut rt, Some((1, 2)), "Top");
        press(&mut rt, Key::Command('g'), Mods::CMD | Mods::SHIFT);
        wait(&mut rt, Some((2, 2)), "Bottom");
        click(&mut rt, "find-next");
        wait(&mut rt, Some((1, 2)), "Top");
        click(&mut rt, "find-previous");
        wait(&mut rt, Some((2, 2)), "Bottom");
        press(&mut rt, Key::Command('f'), Mods::CMD);
        press(&mut rt, Key::Text("embedded".into()), Mods::NONE);
        wait(&mut rt, Some((1, 1)), "Bottom");
        press(&mut rt, Key::Command('f'), Mods::CMD);
        press(&mut rt, Key::Text("absent".into()), Mods::NONE);
        wait(&mut rt, Some((0, 0)), "Bottom");
        press(&mut rt, Key::Command('f'), Mods::CMD);
        press(&mut rt, Key::Backspace, Mods::NONE);
        assert!(rt.state.tab().find.input.text.is_empty());
        assert!(rt.find("find-count").is_none());
        press(&mut rt, Key::Text("needle".into()), Mods::NONE);
        wait(&mut rt, Some((1, 2)), "Top");
        press(&mut rt, Key::Escape, Mods::NONE);
        assert!(rt.find("find").is_none());
        press(&mut rt, Key::Text("x".into()), Mods::NONE);
        wait(&mut rt, None, "Page focused");
    }
}
