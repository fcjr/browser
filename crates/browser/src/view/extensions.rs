use super::*;
use crate::extensions::store::{Extension, Request, Source, Staged};

pub const OVERFLOW: &str = "extensions";

pub fn key(id: &str) -> String {
    format!("extension-{id}")
}

/// The buttons that fit, and whether the rest need a menu. They depend only on
/// what is installed, so nothing moves between tabs.
fn shown(s: &State, width: f32) -> (Vec<&Extension>, bool) {
    let all: Vec<_> = s
        .extensions
        .visible()
        .filter(|e| e.enabled && e.button)
        .collect();
    let room = 1 + ((width - 560.) / 31.).max(0.) as usize;
    if all.len() <= room {
        return (all, false);
    }
    (all.into_iter().take(room - 1).collect(), true)
}

fn glyph(s: &State, extension: &Extension, size: f32) -> El {
    let icon_here = s
        .tab()
        .actions
        .get(&extension.id)
        .and_then(|action| action.icon.as_ref());
    match icon_here.or(extension.icon.as_ref()) {
        Some(pixels) => el().size(size, size).pixels_fit(pixels, SurfaceFit::Fit),
        None if extension.is_ublock() => icon(&SHIELD, size),
        None => icon(&PUZZLE, size).color(control()),
    }
}

fn badge(label: &str, [r, g, b]: [u8; 3]) -> El {
    let light = u32::from(r) * 299 + u32::from(g) * 587 + u32::from(b) * 114 > 150_000;
    let fill = Color::srgb(u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b));
    let label: String = label.chars().take(4).collect();
    el().pin(None, None, Some(1.), Some(1.))
        .h(11.)
        .min_w(11.)
        .px(2.5)
        .radius(3.5)
        .center()
        .fill(fill)
        .child(
            text(label)
                .font(TextStyle::new(8.5, 600.).lh(10.))
                .color(if light {
                    Color::srgb(0x222425)
                } else {
                    Color::WHITE
                }),
        )
}

pub fn buttons(s: &State, cx: &Cx<State>, width: f32) -> Vec<El> {
    let (shown, overflow) = shown(s, width);
    // Firefox places its popup over the page, below the button.
    let place = |key: &str| {
        cx.layout(key)
            .map_or(0, |[x, _, w, _]| (x + w / 2. - s.page_origin.0) as i32)
    };
    let mut buttons: Vec<_> = shown
        .into_iter()
        .map(|extension| {
            let key = key(&extension.id);
            let x = place(&key);
            let action = s.tab().actions.get(&extension.id);
            let title = action
                .map(|action| action.title.as_str())
                .filter(|title| !title.is_empty())
                .unwrap_or(&extension.name);
            let mut button = el()
                .key(key)
                .role("button")
                .label(&extension.name)
                .help(title)
                .focusable(true)
                .size(28., 28.)
                .center()
                .radius(7.)
                .hover_fill(hover())
                .child(glyph(s, extension, 17.));
            if let Some(action) = action {
                if !action.enabled {
                    button = button.opacity(0.45);
                }
                if !action.badge.is_empty() {
                    button = button.child(badge(&action.badge, action.color));
                }
            }
            let id = extension.id.clone();
            button.on_press(move |s: &mut State| s.press_extension(&id, x))
        })
        .collect();
    if overflow {
        buttons.push(
            button(OVERFLOW, "Extensions", &PUZZLE, 17.)
                .on_press(|s: &mut State| s.open_extensions(true)),
        );
    }
    buttons
}

fn body(line: impl Into<String>) -> El {
    text(line.into())
        .font(label())
        .color(quiet())
        .wrap()
        .w_full()
}

fn extension(s: &State, extension: &Extension, x: i32) -> El {
    let id = extension.id.clone();
    if s.extensions.removing.as_ref() == Some(&id) {
        return row()
            .key(format!("removing-{id}"))
            .w_full()
            .min_h(44.)
            .px(8.)
            .gap(6.)
            .center_y()
            .child(
                body(format!("Remove {} and its data?", extension.name))
                    .grow(1.)
                    .min_w(0.),
            )
            .child(
                action("extension-keep", "Keep", false)
                    .on_press(|s: &mut State| s.extensions.removing = None),
            )
            .child(
                action("extension-remove", "Remove", true)
                    .on_press(move |s: &mut State| s.remove_extension(&id)),
            );
    }
    let mut about = col().grow(1.).min_w(0.).child(
        text(extension.name.clone())
            .font(TextStyle::new(13., 500.).lh(17.))
            .color(ink())
            .max_lines(1)
            .truncate_fade(),
    );
    for engine in [Engine::Chromium, Engine::Firefox] {
        if let Some(problem) = &extension.problems[engine as usize] {
            about = about.child(
                body(format!("Not running in {}. {problem}", engine.name())).color(danger()),
            );
        }
    }
    let mut item = row()
        .key(format!("installed-{id}"))
        .w_full()
        .min_h(40.)
        .px(8.)
        .gap(4.)
        .center_y()
        .radius(7.)
        .child(glyph(s, extension, 18.).mr(6.))
        .child(about);
    let usable = extension.enabled && extension.button && s.tab().actions.contains_key(&id);
    if usable {
        let id = id.clone();
        item = item
            .role("button")
            .label(format!("Open {}", extension.name))
            .focusable(true)
            .hover_fill(surface())
            .on_press(move |s: &mut State| s.press_extension(&id, x));
    }
    if extension.enabled && extension.options.is_some() {
        let id = id.clone();
        item = item.child(
            button(&format!("options-{id}"), "Options", settings::gear(), 15.)
                .on_press(move |s: &mut State| s.extension_options(&id)),
        );
    }
    if !extension.is_ublock() {
        let id = id.clone();
        item = item.child(
            button(&format!("remove-{id}"), "Remove", &CLOSE, 13.)
                .on_press(move |s: &mut State| s.extensions.removing = Some(id.clone())),
        );
    }
    item.child(
        settings::switch(extension.enabled)
            .key(format!("enable-{id}"))
            .role("switch")
            .label(format!("Use {}", extension.name))
            .checked(extension.enabled)
            .focusable(true)
            .on_press(move |s: &mut State| s.toggle_extension(&id)),
    )
}

pub fn panel(s: &State, cx: &Cx<State>, panel: El, width: f32, height: f32) -> El {
    let anchor = if cx.layout(OVERFLOW).is_some() {
        OVERFLOW
    } else {
        "menu"
    };
    let x = cx
        .layout(anchor)
        .map_or(0, |[x, _, w, _]| (x + w / 2. - s.page_origin.0) as i32);
    let mut items = col().w_full().gap(1.);
    for each in s.extensions.visible() {
        items = items.child(extension(s, each, x));
    }
    let mut panel = panel
        .role("dialog")
        .label("Extensions")
        .instant_changes()
        .w(340_f32.min((width - 16.).max(1.)))
        .max_h((height - 76.).max(60.))
        .scroll(rune::ScrollSpec::default())
        .gap(4.)
        .child(
            row()
                .w_full()
                .h(32.)
                .center_y()
                .pl(8.)
                .child(
                    text("Extensions")
                        .font(TextStyle::new(15., 600.).lh(19.))
                        .color(ink())
                        .grow(1.),
                )
                .child(
                    button("extensions-close", "Close extensions", &CLOSE, 15.)
                        .on_press(|s: &mut State| s.menu = None),
                ),
        )
        .child(items)
        .child(el().h(1.).w_full().fill(theme::rule()));
    if s.is_private() {
        return panel.child(
            el().w_full()
                .padding(8.)
                .child(body("Private windows only use uBlock Origin.")),
        );
    }
    for (key, name, url) in [
        (
            "store-chrome",
            "Chrome Web Store",
            "https://chromewebstore.google.com/category/extensions",
        ),
        (
            "store-firefox",
            "Firefox Add-ons",
            "https://addons.mozilla.org/firefox/extensions/",
        ),
    ] {
        panel = panel.child(
            entry(key, name, icon(&GLOBE, 16.).color(control())).on_press(
                move |s: &mut State, tx: &mut Tx| {
                    s.menu = None;
                    s.open_in_engine(url.into(), s.tab().engine);
                    tx.focus("page", false);
                },
            ),
        );
    }
    panel
        .child(
            entry(
                "extension-file",
                "Add from file…",
                icon(&FOLDER, 16.).color(control()),
            )
            .on_press(State::choose_extension),
        )
        .child(
            el().w_full()
                .px(8.)
                .pb(4.)
                .child(body(if firefox::AVAILABLE {
                    "Extensions from either store run in both Chromium and Firefox tabs."
                } else {
                    "Extensions from either store can run here."
                })),
        )
}

fn dialog(key: &str, title: String, width: f32) -> El {
    col()
        .key(key)
        .role("dialog")
        .label(&title)
        .anchored_fit("menu", rune::Side::Bottom, rune::Align::End, 5.)
        .w((width - 16.).clamp(1., 356.))
        .padding(13.)
        .gap(8.)
        .fill(theme::panel())
        .radius(12.)
        .border(1., outline())
        .shadow(5., 18., shadow())
        .child(
            text(title)
                .font(TextStyle::new(14., 600.))
                .color(ink())
                .wrap_anywhere()
                .w_full(),
        )
}

fn access(mut panel: El, intro: &str, warnings: &[String]) -> El {
    if warnings.is_empty() {
        return panel.child(body("It needs no special access."));
    }
    panel = panel.child(body(intro));
    for line in warnings {
        panel = panel.child(
            row()
                .w_full()
                .gap(7.)
                .child(text("•").font(label()).color(control()))
                .child(body(line).color(ink()).grow(1.).min_w(0.)),
        );
    }
    panel
}

pub fn consent(staged: &Staged, width: f32) -> El {
    let extension = &staged.extension;
    let title = match &staged.replaces {
        Some(old) => format!(
            "Replace {} {old} with {}?",
            extension.name, extension.version
        ),
        None => format!("Add {}?", extension.name),
    };
    access(
        dialog("extension-consent", title, width),
        "It will be able to:",
        &staged.warnings,
    )
    .child(
        row()
            .w_full()
            .gap(6.)
            .center_y()
            .child(el().grow(1.))
            .child(
                action("extension-cancel", "Cancel", false)
                    .on_press(|s: &mut State| s.extensions.pending = None),
            )
            .child(
                action(
                    "extension-add",
                    if staged.replaces.is_some() {
                        "Replace"
                    } else {
                        "Add"
                    },
                    true,
                )
                .on_press(State::confirm_extension),
            ),
    )
}

pub fn request(s: &State, request: &Request, width: f32) -> El {
    let name = s
        .extensions
        .get(&request.id)
        .map_or("An extension", |e| e.name.as_str());
    let token = request.token;
    access(
        dialog(
            "extension-request",
            format!("{name} wants more access"),
            width,
        ),
        &format!(
            "In {} tabs, it would also be able to:",
            request.engine.name()
        ),
        &request.warnings,
    )
    .child(
        row()
            .w_full()
            .gap(6.)
            .center_y()
            .child(el().grow(1.))
            .child(
                action("extension-deny", "Deny", false)
                    .on_press(move |s: &mut State| s.answer_extension(token, false)),
            )
            .child(
                action("extension-allow", "Allow", true)
                    .on_press(move |s: &mut State| s.answer_extension(token, true)),
            ),
    )
}

/// Progress, problems, and the offer on a store's extension page.
pub fn status(s: &State) -> Option<El> {
    if let Some(problem) = &s.extensions.problem {
        return Some(
            notice(problem.clone()).child(
                action("extension-problem", "OK", false)
                    .on_press(|s: &mut State| s.extensions.problem = None),
            ),
        );
    }
    if s.extensions.busy() {
        return Some(notice("Getting the extension…".into()));
    }
    if s.is_private() || s.extensions.pending.is_some() {
        return None;
    }
    let source = Source::page(&s.tab().url).filter(|source| !s.extensions.has(source))?;
    let message = if firefox::AVAILABLE {
        "Add this extension to your Chromium and Firefox tabs"
    } else {
        "Add this extension"
    };
    Some(
        notice(message.into()).child(
            action("extension-get", "Add to Browser", true)
                .on_press(move |s: &mut State| s.add_extension(source.clone())),
        ),
    )
}

pub fn popup(s: &State, cx: &Cx<State>, w: f32, h: f32) -> Option<El> {
    let popup = s.popup.as_ref()?;
    let (width, height) = popup.size?;
    let own = key(&popup.extension);
    let anchor = [own.as_str(), OVERFLOW]
        .into_iter()
        .find(|key| cx.layout(key).is_some())
        .unwrap_or("menu");
    Some(
        col()
            .key("extension-panel")
            .w((width as f32).min((w - 12.).max(1.)))
            .h((height as f32).min((h - 76.).max(120.)))
            .fill(Color::WHITE)
            .radius(9.)
            .border(1., outline())
            .shadow(5., 18., shadow())
            .anchored_fit(anchor, rune::Side::Bottom, rune::Align::End, 4.)
            .modal(true, State::dismiss_popup)
            .child(content(
                popup.page.id,
                &popup.page.surface,
                popup.page.pointer,
                POPUP.into(),
            )),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{click, narrow};
    use browser_protocol::{ExtensionAction, ExtensionEvent};

    fn state(count: usize) -> State {
        let mut s = State::new();
        for i in 0..count {
            let id = format!("{}", (b'a' + i as u8) as char).repeat(32);
            s.extensions.list.push(Extension {
                gecko: format!("{i}@test"),
                name: format!("Sample {i}"),
                version: "1".into(),
                enabled: true,
                button: true,
                options: Some("options.html".into()),
                source: None,
                hidden: false,
                icon: None,
                problems: Default::default(),
                id,
            });
        }
        s
    }

    fn runtime(s: State, width: f32) -> rune::Runtime<State> {
        let mut rt = narrow(s);
        rt.set_viewport((width, 600.), 1.);
        for _ in 0..3 {
            rt.frame(0.02);
        }
        rt
    }

    fn act(s: &mut State, tab: TabId, id: &str, badge: &str) {
        let action = ExtensionAction {
            id: id.into(),
            title: "Now".into(),
            badge: badge.into(),
            color: [200, 0, 0],
            enabled: true,
            icon: String::new(),
        };
        let engine = s.tabs.iter().find(|t| t.id == tab).unwrap().engine;
        s.extension_event(
            engine,
            tab,
            ExtensionEvent::Action(action),
            &mut Tx::default(),
        );
    }

    #[test]
    fn the_toolbar_never_shifts_between_engines_or_tabs() {
        let mut s = state(3);
        let mut other = Tab::new(2);
        other.engine = Engine::Firefox;
        s.tabs.push(other);
        s.next = 3;
        act(&mut s, 1, &"a".repeat(32), "12");
        let mut rt = runtime(s, 1100.);
        let keys = [
            key(&"a".repeat(32)),
            "engine-badge".into(),
            "omnibox".into(),
        ];
        let places = |rt: &rune::Runtime<State>| keys.each_ref().map(|key| rt.find(key).unwrap());
        let before = places(&rt);
        click(&mut rt, "choose-2");
        assert_eq!(rt.state.tab().engine, Engine::Firefox);
        rt.frame(0.5);
        assert_eq!(places(&rt), before);
    }

    #[test]
    fn extra_buttons_move_into_the_panel() {
        let mut rt = runtime(state(9), 660.);
        assert!(rt.find(&key(&"a".repeat(32))).is_some());
        assert!(rt.find(&key(&"i".repeat(32))).is_none());
        click(&mut rt, OVERFLOW);
        assert!(rt.find(&format!("enable-{}", "i".repeat(32))).is_some());
        click(&mut rt, "extensions-close");
        assert!(rt.state.menu.is_none());
        // Few enough to fit need no extra button.
        assert!(runtime(state(1), 360.).find(OVERFLOW).is_none());
    }

    #[test]
    fn the_panel_turns_off_and_removes_extensions() {
        let root = tempfile::tempdir().unwrap();
        let mut s = state(0);
        s.extensions = crate::extensions::store::Extensions::load(root.path(), true).unwrap();
        s.extensions.list.extend(state(1).extensions.list);
        let id = "a".repeat(32);
        std::fs::create_dir_all(root.path().join("extensions").join(&id)).unwrap();
        act(&mut s, 1, &id, "");
        let mut rt = runtime(s, 1000.);
        click(&mut rt, "menu");
        click(&mut rt, "menu-extensions");
        let ublock = rt.state.extensions.list[0].id.clone();
        assert!(rt.find(&format!("remove-{ublock}")).is_none());
        click(&mut rt, &format!("enable-{id}"));
        assert!(!rt.state.extensions.get(&id).unwrap().on());
        assert!(rt.state.tab().actions.is_empty());
        rt.frame(0.02);
        assert!(rt.find(&key(&id)).is_none());
        click(&mut rt, &format!("remove-{id}"));
        assert!(rt.state.extensions.get(&id).is_some());
        click(&mut rt, "extension-remove");
        assert!(rt.state.extensions.get(&id).is_none());
        assert!(!root.path().join("extensions").join(&id).exists());
    }

    #[test]
    fn store_pages_offer_their_extension_once() {
        let mut s = state(1);
        let id = "a".repeat(32);
        s.tabs[0].url = format!("https://chromewebstore.google.com/detail/sample/{id}");
        assert!(status(&s).is_none(), "already installed");
        s.extensions.list.clear();
        assert!(status(&s).is_some());
        s.private_key = Some("private-1".into());
        assert!(status(&s).is_none());
    }

    #[test]
    fn requests_for_access_name_the_extension_and_go_to_their_engine() {
        let mut s = state(1);
        let ask = |id: String| ExtensionEvent::Permission {
            token: 7,
            id,
            warnings: vec!["Read your browsing history".into()],
        };
        s.extension_event(Engine::Firefox, 0, ask("b".repeat(32)), &mut Tx::default());
        assert!(s.extensions.requests.is_empty());
        s.extension_event(Engine::Firefox, 0, ask("a".repeat(32)), &mut Tx::default());
        let mut rt = runtime(s, 700.);
        assert!(rt.find("extension-request").is_some());
        click(&mut rt, "extension-deny");
        assert!(rt.state.extensions.requests.is_empty());
    }

    #[test]
    fn popups_wait_for_their_size_and_close_with_the_tab() {
        let mut s = state(1);
        let id = "a".repeat(32);
        s.popup = Some(crate::extensions::Popup {
            extension: id.clone(),
            page: Tab::new(9),
            size: None,
        });
        s.tabs.push(Tab::new(2));
        let mut rt = runtime(s, 800.);
        assert!(rt.find("extension-panel").is_none());
        assert!(rt.state.resize_popup(9, 300, 240, &mut Tx::default()));
        assert!(!rt.state.resize_popup(9, 300, 240, &mut Tx::default()));
        rt.invalidate();
        rt.frame(0.02);
        assert!(rt.find("extension-panel").is_some());
        rt.state.select(1);
        rt.invalidate();
        rt.frame(0.02);
        assert!(rt.state.popup.is_none() && rt.find("extension-panel").is_none());
    }

    #[test]
    fn escape_closes_a_focused_popup() {
        let mut s = state(1);
        s.popup = Some(crate::extensions::Popup {
            extension: "a".repeat(32),
            page: Tab::new(9),
            size: Some((300, 240)),
        });
        let mut rt = runtime(s, 800.);
        click(&mut rt, POPUP);
        assert!(rt.state.popup.is_some());
        rt.key(rune::KeyEvent {
            key: rune::Key::Escape,
            mods: rune::Mods::NONE,
        });
        rt.frame(0.02);
        assert!(rt.state.popup.is_none());
    }

    #[test]
    fn only_a_visible_store_page_can_offer_an_extension() {
        let mut s = State::new();
        let mut tx = Tx::default();
        s.tabs[0].url = "https://example.com/addon.xpi".into();
        assert!(!s.extension_event(Engine::Firefox, 9, ExtensionEvent::Install, &mut tx));
        assert!(s.extensions.problem.is_none());
        assert!(s.extension_event(Engine::Firefox, 1, ExtensionEvent::Install, &mut tx));
        assert!(s.extensions.problem.is_some() && !s.extensions.busy());
        s.private_key = Some("private-1".into());
        assert!(!s.extension_event(Engine::Firefox, 1, ExtensionEvent::Install, &mut tx));
    }

    #[test]
    fn a_page_cannot_open_extension_addresses() {
        let s = State::new();
        let page = "chrome-extension://abc/page.html";
        assert_eq!(
            s.link_target(Engine::Chromium, "https://a.test/", page),
            None
        );
        assert_eq!(
            s.link_target(Engine::Chromium, "chrome-extension://abc/", page)
                .as_deref(),
            Some(page)
        );
        assert_eq!(
            s.link_target(Engine::Firefox, "moz-extension://abc/", page),
            None
        );
    }

    #[test]
    fn closing_the_only_page_leaves_a_blank_tab() {
        let mut s = state(0);
        s.page_closed(1, &mut Tx::default());
        assert_eq!(s.tabs.len(), 1);
        assert_ne!(s.tab().id, 1);
    }
}
