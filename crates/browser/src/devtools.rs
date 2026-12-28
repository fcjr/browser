//! A toolbox has its own Chromium view. Moving it between Rune windows only
//! changes where its surface and input handlers are mounted.
use super::*;
use rune::{SharedWindowSpec, WindowHandle};

pub struct Inspector {
    pub id: TabId,
    pub surface: NativeSurface,
    pub pointer: Pointer,
    window: Option<WindowHandle>,
}

impl Inspector {
    pub fn docked(&self) -> bool {
        self.window.is_none()
    }

    pub fn set_theme(&self, theme: settings::Theme) {
        if let Some(window) = &self.window {
            window.set_color_scheme(theme.scheme());
        }
    }
}

impl State {
    pub fn toggle_tools(&mut self, tx: &mut Tx) {
        self.menu = None;
        self.dismiss_popup();
        if self.tab().engine == Engine::Firefox {
            self.current(Command::Inspect(self.tab().id));
            tx.focus("page", false);
        } else if self.tab().tools.is_some() {
            self.close_tools(self.active);
            tx.focus("page", false);
        } else {
            self.show_tools(tx);
        }
    }

    pub fn open_tool(&mut self, action: browser_protocol::ToolsAction, tx: &mut Tx) {
        self.menu = None;
        self.dismiss_popup();
        if self.tab().engine == Engine::Firefox {
            self.current(Command::DevTools(action));
            tx.focus("page", false);
            return;
        }
        let id = self.show_tools(tx);
        self.send(id, Command::DevTools(action));
    }

    pub fn show_tools(&mut self, tx: &mut Tx) -> TabId {
        if let Some(tools) = &self.tab().tools {
            if let Some(window) = &tools.window {
                window.focus();
            } else {
                tx.focus(format!("inspector-{}", tools.id), false);
            }
            return tools.id;
        }
        let id = self.next;
        self.next += 1;
        let surface = NativeSurface::new();
        if let Some(host) = &self.host {
            host.attach(id, &surface);
        }
        self.tabs[self.active].tools = Some(Inspector {
            id,
            surface,
            pointer: Pointer::default(),
            window: None,
        });
        self.send(id, Command::Inspect(self.tab().id));
        tx.focus(format!("inspector-{id}"), false);
        id
    }

    pub fn close_tools(&mut self, index: usize) {
        if let Some(tools) = self.tabs[index].tools.take() {
            if let Some(window) = tools.window {
                window.close();
            }
            self.send(tools.id, Command::Close);
        }
    }

    pub fn show_dock(&mut self, visible: bool) {
        if let Some(tools) = self.tab().tools.as_ref().filter(|t| t.docked()) {
            self.send(tools.id, Command::Visible(visible));
        }
    }

    pub fn toggle_dock(&mut self, tx: &mut Tx) {
        if let Some(tools) = &mut self.tabs[self.active].tools {
            if let Some(window) = tools.window.take() {
                window.close();
                tx.focus(format!("inspector-{}", tools.id), false);
            } else {
                self.pop_out(tx);
            }
        }
    }

    pub fn pop_out(&mut self, tx: &mut Tx) {
        let tab = &mut self.tabs[self.active];
        let Some(tools) = tab.tools.as_mut().filter(|t| t.docked()) else {
            return;
        };
        let spec = SharedWindowSpec::new(
            match &self.private_key {
                Some(key) => format!("{key}-devtools-{}", tools.id),
                None => format!("devtools-{}", tools.id),
            },
            format!("DevTools — {}", tab.title),
            (980., 640.),
            view::detached_tools,
        )
        .color_scheme(self.settings.theme.scheme())
        .on_key(keys::detached)
        .on_open_failed(|s, _, tx| s.dock_tools(tx))
        .on_close(|s, tx| {
            // Redocking already cleared the handle. A native window close
            // instead ends this inspector, even if another tab is active.
            if let Some(index) = s.detached_index(tx.window_key()) {
                s.tabs[index].tools.as_mut().unwrap().window = None;
                s.close_tools(index);
            }
        });
        tools.window = Some(tx.open_shared_window(spec));
    }

    pub fn detached_index(&self, key: Option<&str>) -> Option<usize> {
        let key = match &self.private_key {
            Some(parent) => key?.strip_prefix(parent)?.strip_prefix('-')?,
            None => key?,
        };
        let id: TabId = key.strip_prefix("devtools-")?.parse().ok()?;
        self.tabs
            .iter()
            .position(|t| t.tools.as_ref().is_some_and(|i| i.id == id && !i.docked()))
    }

    pub fn dock_tools(&mut self, tx: &mut Tx) {
        if let Some(index) = self.detached_index(tx.window_key()) {
            self.tabs[index].tools.as_mut().unwrap().window = None;
            self.select(index);
            tx.focus_window(self.private_key.as_deref().unwrap_or("main"));
            tx.close_window();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::click;
    use std::time::{Duration, Instant};

    fn runtime() -> rune::Runtime<State> {
        let mut rt = rune::App::new(AppSpec {
            on_key: Some(shortcuts),
            poll: Some(poll),
            ..AppSpec::new("Browser", (980., 780.), State::new, view::view)
        })
        .headless_runtime((980., 780.), rune::Env::new(false, 1.));
        rt.frame(0.);
        rt.frame(0.);
        rt
    }

    #[test]
    fn narrow_menu_and_shortcut_toggle_the_same_dock() {
        let mut rt = runtime();
        rt.set_viewport((360., 530.), 1.);
        rt.frame(0.);
        click(&mut rt, "menu");
        click(&mut rt, "menu-tools");
        assert!(rt.state.menu.is_none());
        assert!(rt.find("pop-out").is_some());
        for open in [false, true] {
            rt.key(KeyEvent {
                key: Key::Function(12),
                mods: Default::default(),
            });
            rt.frame(0.);
            assert_eq!(rt.find("devtools").is_some(), open);
            assert!(rt.shared_window_keys().is_empty());
        }
    }

    #[test]
    fn dock_resizes_and_follows_its_tab() {
        let mut rt = runtime();
        let full = rt.state.viewport;
        click(&mut rt, "tools");
        rt.frame(0.);
        let split = rt.state.viewport;
        assert_eq!(split.0, full.0);
        assert!(split.1 < full.1);
        let (x, y) = rt.find("resize-tools").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_move(x, y - 50.);
        rt.frame(0.);
        rt.pointer_up(x, y - 50.);
        rt.frame(0.);
        rt.frame(0.);
        assert_eq!(rt.state.viewport.1, split.1 - 50);
        click(&mut rt, "new");
        rt.frame(0.);
        assert_eq!(rt.state.viewport, full);
        assert!(rt.find("devtools").is_none());
        click(&mut rt, "tools");
        assert!(rt.find("inspector-4").is_some());
        click(&mut rt, "choose-1");
        assert!(rt.find("inspector-2").is_some());
        click(&mut rt, "close-tools");
        rt.frame(0.);
        assert_eq!(rt.state.viewport, full);
        assert!(rt.state.tabs[1].tools.is_some());
        click(&mut rt, "choose-3");
        click(&mut rt, "pop-out");
        click(&mut rt, "close-3");
        assert_eq!(rt.state.tab().id, 1);
        assert!(rt.state.tab().tools.is_none());
        assert!(rt.find("inspector-4").is_none());
    }

    #[test]
    fn private_inspectors_return_to_their_own_window() {
        let mut rt = runtime();
        rt.state.private_key = Some("private-7".into());
        click(&mut rt, "tools");
        click(&mut rt, "pop-out");
        assert_eq!(rt.shared_window_keys(), ["private-7-devtools-2"]);
        assert!(rt.state.detached_index(Some("devtools-2")).is_none());
        assert!(
            rt.state
                .detached_index(Some("private-8-devtools-2"))
                .is_none()
        );
        rt.with_window("private-7-devtools-2", |w| {
            w.frame(0.);
            click(w, "dock-tools");
        })
        .unwrap();
        rt.frame(0.);
        assert!(rt.find("inspector-2").is_some());
        assert!(rt.shared_window_keys().is_empty());
    }

    #[test]
    fn pop_out_keeps_the_target_and_native_close_ends_only_its_inspector() {
        let mut rt = runtime();
        click(&mut rt, "tools");
        click(&mut rt, "pop-out");
        assert!(rt.find("devtools").is_none());
        assert_eq!(rt.shared_window_keys(), ["devtools-2"]);
        click(&mut rt, "new");
        rt.with_window("devtools-2", |w| {
            w.frame(0.);
            assert!(w.find("inspector-2").is_some());
            click(w, "dock-tools");
        })
        .unwrap();
        rt.frame(0.);
        assert_eq!(rt.state.tab().id, 1);
        assert!(rt.find("inspector-2").is_some());
        assert!(rt.shared_window_keys().is_empty());
        click(&mut rt, "pop-out");
        click(&mut rt, "choose-3");
        assert!(rt.request_close_window("devtools-2"));
        assert!(rt.state.tabs[0].tools.is_none());
        assert_eq!(rt.state.tab().id, 3);
    }

    fn press(rt: &mut rune::Runtime<State>, key: Key, mods: rune::Mods) {
        rt.key(KeyEvent { key, mods });
        rt.frame(0.016);
    }

    fn console(rt: &mut rune::Runtime<State>) {
        let modifier = if cfg!(target_os = "macos") {
            rune::Mods::ALT
        } else {
            rune::Mods::SHIFT
        };
        press(rt, Key::Command('j'), rune::Mods::CMD | modifier);
    }

    #[test]
    #[ignore = "needs a patched Chromium host and a graphical desktop"]
    fn live_shortcuts_pick_and_evaluate_in_the_inspected_tab() {
        let _guard = host::LIVE_TEST.lock().unwrap();
        let mut rt = runtime();
        let mut options =
            profile::Options::parse(["--temporary".into(), "--no-ublock".into()]).unwrap();
        // Nothing here repaints on hover, so only the picker's highlight can.
        // The class comes first because Enter in the Elements panel edits the
        // first attribute, should the console not have focus yet.
        options.url = Some(
            r#"data:text/html,<title>Ready</title><script>var clicked = ''</script>
            <div class="target" id="picked" onclick="clicked = ' and clicked'"
              style="position:absolute;left:40px;top:40px;width:180px;height:120px">Target</div>"#
                .into(),
        );
        let profile = profile::Profile::open(&options).unwrap();
        rt.state
            .start(profile, &options, std::sync::Arc::new(|| {}))
            .unwrap();
        wait(&mut rt, |s| s.tab().title == "Ready");
        click(&mut rt, "address");
        press(
            &mut rt,
            Key::Command('c'),
            rune::Mods::CMD | rune::Mods::SHIFT,
        );
        assert!(rt.find("inspector-2").is_some());
        // The picker is on once each move draws a new highlight. Let the page
        // go quiet before each one, because opening the dock also repaints it.
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut drawn = 0;
        for x in [80., 300.].into_iter().cycle() {
            // Finish over the target.
            if drawn >= 4 && x == 300. {
                break;
            }
            assert!(Instant::now() < deadline, "the picker never started");
            let (left, top) = rt.state.page_origin;
            let frame = |s: &State| s.tab().surface.latest().map(|f| f.id);
            let mut before = frame(&rt.state);
            let mut quiet = Instant::now();
            while quiet.elapsed() < Duration::from_millis(250) {
                settle(&mut rt, 10);
                if frame(&rt.state) != before {
                    before = frame(&rt.state);
                    quiet = Instant::now();
                }
            }
            rt.pointer_move(left + x, top + 90.);
            let sent = Instant::now();
            wait(&mut rt, |s| {
                frame(s) != before || sent.elapsed() > Duration::from_secs(1)
            });
            drawn = if frame(&rt.state) == before {
                0
            } else {
                drawn + 1
            };
        }
        let (left, top) = rt.state.page_origin;
        rt.pointer_down(left + 80., top + 90.);
        rt.pointer_up(left + 80., top + 90.);
        // The console loads on first use and drops keys until it has focus.
        while !rt.state.tab().title.starts_with("picked") {
            assert!(
                Instant::now() < deadline,
                "nothing picked, title {}",
                rt.state.tab().title
            );
            console(&mut rt);
            settle(&mut rt, 400);
            press(
                &mut rt,
                Key::Text("document.title=($0.id||$0.nodeName)+clicked".into()),
                rune::Mods::NONE,
            );
            press(&mut rt, Key::Enter, rune::Mods::NONE);
            let sent = Instant::now();
            wait(&mut rt, |s| {
                s.tab().title.starts_with("picked") || sent.elapsed() > Duration::from_secs(2)
            });
        }
        // The picker must keep its click from the page.
        assert_eq!(rt.state.tab().title, "picked");
        assert_eq!(rt.state.tab().tools.as_ref().unwrap().id, 2);
    }

    #[test]
    fn shortcuts_work_with_address_page_and_inspector_focus() {
        use rune::Mods;
        let mut rt = runtime();
        click(&mut rt, "address");
        press(&mut rt, Key::Command('t'), Mods::CMD);
        press(&mut rt, Key::Command('t'), Mods::CMD);
        assert_eq!(rt.state.active, 2);
        press(&mut rt, Key::Tab, Mods::CTRL);
        assert_eq!(rt.state.active, 0);
        press(&mut rt, Key::Tab, Mods::CTRL | Mods::SHIFT);
        assert_eq!(rt.state.active, 2);
        press(&mut rt, Key::Command('2'), Mods::CMD);
        assert_eq!(rt.state.active, 1);
        press(&mut rt, Key::Command('9'), Mods::CMD);
        assert_eq!(rt.state.active, 2);
        click(&mut rt, "page");
        press(&mut rt, Key::Command('i'), Mods::CMD | Mods::SHIFT);
        assert!(rt.find("inspector-4").is_some());
        press(&mut rt, Key::Command('d'), Mods::CMD | Mods::SHIFT);
        assert_eq!(rt.shared_window_keys(), ["devtools-4"]);
        press(&mut rt, Key::Command('1'), Mods::CMD);
        rt.with_window("devtools-4", |w| {
            w.frame(0.);
            press(w, Key::Command('d'), Mods::CMD | Mods::SHIFT);
        })
        .unwrap();
        rt.frame(0.);
        assert!(rt.shared_window_keys().is_empty());
        assert_eq!(rt.state.active, 2);
        assert!(rt.find("inspector-4").is_some());
        press(&mut rt, Key::Function(12), Mods::NONE);
        assert!(rt.state.tab().tools.is_none());
        click(&mut rt, "menu");
        click(&mut rt, "menu-console");
        assert!(rt.find("inspector-5").is_some());
        click(&mut rt, "menu");
        click(&mut rt, "menu-picker");
        assert!(rt.find("inspector-5").is_some());
    }

    #[test]
    #[ignore = "needs a patched Chromium host and a graphical desktop"]
    fn live_shortcuts_console_opens_and_follows_pop_out() {
        let _guard = host::LIVE_TEST.lock().unwrap();
        let mut rt = runtime();
        let mut options =
            profile::Options::parse(["--temporary".into(), "--no-ublock".into()]).unwrap();
        options.url = Some("data:text/html,<title>First</title>".into());
        let profile = profile::Profile::open(&options).unwrap();
        rt.state
            .start(profile, &options, std::sync::Arc::new(|| {}))
            .unwrap();
        wait(&mut rt, |s| s.tab().title == "First");
        console(&mut rt);
        settle(&mut rt, 1200);
        press(
            &mut rt,
            Key::Text("document.title='Console'".into()),
            rune::Mods::NONE,
        );
        press(&mut rt, Key::Enter, rune::Mods::NONE);
        settle(&mut rt, 500);
        assert_eq!(rt.state.tab().title, "Console");
        press(
            &mut rt,
            Key::Command('d'),
            rune::Mods::CMD | rune::Mods::SHIFT,
        );
        click(&mut rt, "new");
        rt.with_window("devtools-2", |w| {
            w.frame(0.);
            w.frame(0.);
            console(w);
        })
        .unwrap();
        settle(&mut rt, 400);
        rt.with_window("devtools-2", |w| {
            press(
                w,
                Key::Text("document.title='Detached'".into()),
                rune::Mods::NONE,
            );
            press(w, Key::Enter, rune::Mods::NONE);
        })
        .unwrap();
        settle(&mut rt, 500);
        assert_eq!(rt.state.tabs[0].title, "Detached");
        assert_eq!(rt.state.tab().id, 3);
    }

    fn wait(rt: &mut rune::Runtime<State>, ready: impl Fn(&State) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !ready(&rt.state) {
            assert!(rt.state.error.is_none(), "{:?}", rt.state.error);
            rt.frame(0.016);
            assert!(
                Instant::now() < deadline,
                "waiting for inspector, title {}",
                rt.state.tabs[0].title
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    // Keep consuming host messages while the frontend loads and animates.
    fn settle(rt: &mut rune::Runtime<State>, ms: u64) {
        let start = Instant::now();
        wait(rt, |_| start.elapsed() >= Duration::from_millis(ms));
    }
    #[test]
    #[ignore = "needs a patched Chromium host and a graphical desktop"]
    fn live_inspect_selects_the_clicked_node_before_docking() {
        let _guard = host::LIVE_TEST.lock().unwrap();
        let mut rt = runtime();
        rt.set_viewport((980., 780.), 2.);
        rt.frame(0.);
        rt.frame(0.);
        let mut options =
            profile::Options::parse(["--temporary".into(), "--no-ublock".into()]).unwrap();
        // The targets are offset by scrolling, browser chrome, and 2x backing scale.
        options.url = Some(r#"data:text/html,<body style="height:2400px">
            <div id="upper" style="position:absolute;left:100px;top:400px;width:90px;height:50px">A</div>
            <div id="lower" style="position:absolute;left:100px;top:875px;width:90px;height:50px">B</div>
            <div oncontextmenu="document.title='Handled';return false"
                 style="position:absolute;left:200px;top:400px;width:90px;height:50px">C</div>
            <script>scrollTo(0,300);document.title='Ready'</script>"#.into());
        let profile = profile::Profile::open(&options).unwrap();
        rt.state
            .start(profile, &options, std::sync::Arc::new(|| {}))
            .unwrap();
        wait(&mut rt, |s| s.tab().title == "Ready");

        fn right_click(rt: &mut rune::Runtime<State>, x: f32, y: f32) {
            let (left, top) = rt.state.page_origin;
            rt.secondary_down(left + x, top + y);
            rt.secondary_up(left + x, top + y);
            rt.frame(0.016);
        }
        fn open_menu(rt: &mut rune::Runtime<State>, y: f32) -> String {
            right_click(rt, 145., y);
            let deadline = Instant::now() + Duration::from_secs(5);
            while rt.popup_menu().is_none() {
                assert!(
                    Instant::now() < deadline,
                    "no page menu, error {:?}",
                    rt.state.error
                );
                rt.frame(0.016);
                std::thread::sleep(Duration::from_millis(10));
            }
            let menu = rt.popup_menu().unwrap();
            menu.entries()
                .iter()
                .find_map(|entry| match entry {
                    rune::PopupEntry::Item(item) if item.title().contains("Inspect") => {
                        Some(item.id().to_string())
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing Inspect in {menu:?}"))
        }
        fn inspect(rt: &mut rune::Runtime<State>, y: f32) {
            let id = open_menu(rt, y);
            rt.resolve_popup(Some(&id)).unwrap();
            rt.frame(0.016);
        }
        fn check_selection(rt: &mut rune::Runtime<State>, name: &str) {
            // Ask DevTools which element it selected, using its real Console.
            let detached = !rt.state.tab().tools.as_ref().unwrap().docked();
            let top = if detached { 29. } else { 780. - 258. };
            let in_tools =
                |rt: &mut rune::Runtime<State>,
                 action: &mut dyn FnMut(&mut rune::Runtime<State>)| {
                    if detached {
                        rt.with_window("devtools-2", action).unwrap();
                    } else {
                        action(rt);
                    }
                };
            for (x, y) in [(155., 13.), (85., 66.)] {
                in_tools(rt, &mut |w| {
                    w.pointer_down(x, top + y);
                    w.pointer_up(x, top + y);
                    w.frame(0.016);
                });
                settle(rt, 200);
            }
            in_tools(rt, &mut |w| {
                for key in [Key::Text("document.title=$0.id".into()), Key::Enter] {
                    w.key(KeyEvent {
                        key,
                        mods: Default::default(),
                    });
                    w.frame(0.016);
                }
            });
            wait(rt, |s| s.tab().title == name);
        }

        right_click(&mut rt, 245., 125.);
        wait(&mut rt, |s| s.tab().title == "Handled");
        assert!(rt.popup_menu().is_none());
        open_menu(&mut rt, 125.);
        rt.resolve_popup(None).unwrap();
        rt.frame(0.016);
        assert!(rt.state.tab().tools.is_none());
        inspect(&mut rt, 600.);
        wait(&mut rt, |s| s.tab().tools.is_some());
        settle(&mut rt, 1000);
        check_selection(&mut rt, "lower");
        // A second pick from another panel must reuse the same inspector.
        inspect(&mut rt, 125.);
        settle(&mut rt, 400);
        assert_eq!(rt.state.tab().tools.as_ref().unwrap().id, 2);
        check_selection(&mut rt, "upper");

        click(&mut rt, "pop-out");
        rt.with_window("devtools-2", |w| {
            w.frame(0.);
            w.frame(0.);
        })
        .unwrap();
        settle(&mut rt, 250);
        inspect(&mut rt, 600.);
        settle(&mut rt, 400);
        assert!(rt.find("devtools").is_none());
        assert_eq!(rt.shared_window_keys(), ["devtools-2"]);
        check_selection(&mut rt, "lower");
        assert!(rt.request_close_window("devtools-2"));

        // A menu left open across navigation must never inspect a new document.
        let id = open_menu(&mut rt, 125.);
        rt.state.current(Command::Navigate(
            "data:text/html,<title>Next</title>".into(),
        ));
        wait(&mut rt, |s| s.tab().title == "Next");
        rt.resolve_popup(Some(&id)).unwrap();
        settle(&mut rt, 350);
        assert!(rt.state.tab().tools.is_none());
    }

    #[test]
    #[ignore = "needs a patched Chromium host and a graphical desktop"]
    fn live_console_keeps_its_target_across_pop_out() {
        let _guard = host::LIVE_TEST.lock().unwrap();
        let mut rt = runtime();
        let mut options = profile::Options::parse(["--temporary".into()]).unwrap();
        options.url = Some("data:text/html,<title>First</title>".into());
        let profile = profile::Profile::open(&options).unwrap();
        rt.state
            .start(profile, &options, std::sync::Arc::new(|| {}))
            .unwrap();
        wait(&mut rt, |s| s.tab().title == "First");
        assert!(!rt.state.tab().actions.is_empty());
        click(&mut rt, "tools");
        wait(&mut rt, |s| {
            s.tab()
                .tools
                .as_ref()
                .unwrap()
                .surface
                .latest()
                .is_some_and(|f| f.size == browser_protocol::presentation_size([980, 258]))
        });
        // Select Console in the dock. The separate window should retain
        // that panel with its command prompt and the initial tab as target.
        settle(&mut rt, 800);
        let top = 780. - 258.;
        rt.pointer_down(155., top + 13.);
        rt.pointer_up(155., top + 13.);
        rt.frame(0.016);
        settle(&mut rt, 250);
        click(&mut rt, "pop-out");
        click(&mut rt, "new");
        rt.with_window("devtools-2", |w| {
            w.frame(0.);
            w.frame(0.);
        })
        .unwrap();
        wait(&mut rt, |s| {
            s.tabs[0]
                .tools
                .as_ref()
                .unwrap()
                .surface
                .latest()
                .is_some_and(|f| f.size == browser_protocol::presentation_size([980, 611]))
        });
        settle(&mut rt, 250);
        rt.with_window("devtools-2", |w| {
            w.frame(0.);
            w.pointer_down(85., 29. + 66.);
            w.pointer_up(85., 29. + 66.);
            w.frame(0.016);
            for key in [Key::Text("document.title='Inspected'".into()), Key::Enter] {
                w.key(KeyEvent {
                    key,
                    mods: Default::default(),
                });
                w.frame(0.016);
            }
        })
        .unwrap();
        wait(&mut rt, |s| s.tabs[0].title == "Inspected");
        assert_eq!(rt.state.tab().id, 3);
        rt.with_window("devtools-2", |w| click(w, "dock-tools"))
            .unwrap();
        rt.frame(0.);
        assert_eq!(rt.state.tab().title, "Inspected");
        click(&mut rt, "close-tools");
        assert!(rt.state.tab().tools.is_none());
    }
}
