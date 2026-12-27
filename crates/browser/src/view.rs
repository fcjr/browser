mod browsing;
mod certificates;
mod downloads;
mod extensions;
mod permissions;
mod settings;
mod theme;

fn page_key(s: &mut State, id: TabId, event: &KeyEvent, tx: &mut Tx) -> bool {
    let (code, ch) = match &event.key {
        Key::Text(t) => {
            for c in t.encode_utf16() {
                let code = u8::try_from(c)
                    .ok()
                    .filter(u8::is_ascii)
                    .map_or(0, |k| i32::from(k.to_ascii_uppercase()));
                page_input(s, id, Command::Key(code, c), tx)
            }
            return true;
        }
        Key::Enter => (13, 13),
        Key::Backspace => (8, 8),
        Key::Delete => (46, 0),
        Key::Tab => (9, 9),
        Key::Escape
            if (s.tab().id == id || s.popup.as_ref().is_some_and(|p| p.page.id == id))
                && shortcuts(s, event, tx) =>
        {
            return true;
        }
        Key::Escape => (27, 0),
        Key::Left => (37, 0),
        Key::Up => (38, 0),
        Key::Right => (39, 0),
        Key::Down => (40, 0),
        _ => return false,
    };
    page_input(s, id, Command::Key(code, ch), tx);
    true
}

// CEF takes whole points. Carry sub-point movement across an individual
// gesture so a slow trackpad scroll doesn't stall or overshoot.
#[derive(Default)]
pub(super) struct WheelRemainder {
    target: Option<TabId>,
    x: f32,
    y: f32,
}

impl WheelRemainder {
    pub(super) fn take(&mut self, id: TabId, e: rune::WheelEvent) -> Option<Command> {
        if self.target != Some(id) || e.phase == rune::GesturePhase::Began {
            *self = Self {
                target: Some(id),
                ..Default::default()
            };
        }
        self.x += e.dx;
        self.y += e.dy;
        let dx = self.x.round_ties_even() as i32;
        let dy = self.y.round_ties_even() as i32;
        self.x -= dx as f32;
        self.y -= dy as f32;
        if e.phase == rune::GesturePhase::Ended {
            self.target = None;
        }
        (dx != 0 || dy != 0).then_some(Command::Wheel(e.x as i32, e.y as i32, dx, dy))
    }
}

// Chromium owns the visual response. Keep the ordinary Rune commit path
// for errors, which need to show a message in the chrome.
fn page_input(s: &mut State, id: TabId, command: Command, tx: &mut Tx) {
    let discrete = matches!(command, Command::Button(..) | Command::Key(..));
    s.send(id, command);
    if s.error.is_none() {
        tx.live_only();
        if discrete {
            // Let the page land before a redundant idle chrome redraw. This
            // never sleeps the UI thread. A wake or resize ends the hold early.
            tx.hold_frame(std::time::Duration::from_millis(8));
        }
    }
}

fn page_layout(
    s: &mut State,
    id: TabId,
    is_page: bool,
    [w, h]: [f32; 2],
    origin: Option<[i32; 2]>,
    tx: &mut Tx,
) {
    let size = browser_protocol::viewport(w.round() as i32, h.round() as i32, tx.scale());
    if is_page {
        s.viewport = size;
        if let Some(origin) = origin {
            s.screen_origin = origin;
        }
        if s.tab().id == id && s.tab().deferred && s.host.is_some() {
            s.reveal();
        }
    }
    if is_page && s.tab().id == id && s.tab().engine == Engine::Firefox {
        s.send(id, Command::Resize(size.0, size.1, size.2, s.screen_origin));
        tx.live_only();
    } else if let Some(host) = s.host.as_mut().filter(|h| h.events.is_some())
        && let Err(e) = host.layout(id, size, origin)
    {
        s.error = Some(e.to_string());
    } else {
        tx.live_only();
    }
}

fn cursor(pointer: Pointer) -> rune::Cursor {
    use rune::Cursor;
    match pointer {
        Pointer::Default => Cursor::Default,
        Pointer::Hand => Cursor::Pointer,
        Pointer::Text => Cursor::Text,
        Pointer::Grab => Cursor::Grab,
        Pointer::Grabbing => Cursor::Grabbing,
        Pointer::NotAllowed => Cursor::NotAllowed,
        Pointer::Move => Cursor::Move,
        Pointer::Column => Cursor::ResizeColumn,
        Pointer::Row => Cursor::ResizeRow,
        Pointer::Horizontal => Cursor::ResizeEw,
        Pointer::Vertical => Cursor::ResizeNs,
    }
}

fn press(drag: &rune::Drag, tx: &Tx) -> Press {
    let mods = drag.press_mods();
    Press {
        middle: tx.button() == rune::PointerButton::Middle,
        clicks: drag.clicks.max(1) as i32,
        shift: mods.shift,
        ctrl: mods.ctrl,
        alt: mods.alt,
        meta: mods.cmd,
    }
}

fn content(id: TabId, surface: &NativeSurface, pointer: Pointer, key: String) -> El {
    let is_page = key == "page";
    let view = el()
        .key(key)
        .w_full()
        .grow(1.)
        .min_h(0.)
        .focusable(true)
        .cursor(cursor(pointer))
        // Keep text fixed to the device pixel grid while Chromium reflows.
        // Clip the edge padding to the page until the window grows.
        .native_surface(surface, SurfaceFit::Fit)
        .surface_anchor(rune::Align::Start, rune::Align::Start)
        .surface_unscaled(true)
        // Local layout also fires on scale-only changes. Screen layout also
        // fires for a window move without any change to the page dimensions.
        .on_layout_tx(move |s: &mut State, [x, y, w, h], tx| {
            if is_page {
                s.page_origin = (x, y);
            }
            page_layout(s, id, is_page, [w, h], None, tx);
        })
        .on_screen_layout_handler(rune::LayoutHandler::new(
            move |s: &mut State, [x, y, w, h], tx| {
                let origin = [x.round() as i32, y.round() as i32];
                page_layout(s, id, is_page, [w, h], Some(origin), tx);
            },
        ))
        .pointer_buttons([rune::PointerButton::Middle])
        .on_drag(move |s: &mut State, p, tx| {
            let (x, y) = (p.x as i32, p.y as i32);
            let action = match p.phase {
                Phase::Down => Command::Button(x, y, false, press(p, tx)),
                Phase::Move => Command::Move(x, y),
                Phase::Up => Command::Button(x, y, true, press(p, tx)),
            };
            page_input(s, id, action, tx)
        })
        .on_pointer_move_local(move |s: &mut State, p, tx| {
            page_input(s, id, Command::Move(p.x as i32, p.y as i32), tx)
        })
        .on_wheel(move |s: &mut State, e, tx| {
            if let Some(command) = s.wheel.take(id, e) {
                page_input(s, id, command, tx);
            } else {
                tx.live_only();
            }
            true
        })
        .on_focus_change(move |s: &mut State, focused, tx| {
            page_input(s, id, Command::Focus(focused), tx)
        })
        .on_key(move |s: &mut State, event, tx| page_key(s, id, event, tx));
    if !is_page {
        return view;
    }
    view.on_secondary_press_local(move |s: &mut State, p, tx| {
        tx.focus("page", false);
        // Chromium receives logical page coordinates and handles the DOM
        // contextmenu event before requesting a native menu.
        s.send(id, Command::RightClick(p.x as i32, p.y as i32));
    })
}

pub fn page_menu(
    tx: &mut Tx,
    id: TabId,
    serial: u64,
    anchor: (f32, f32),
    items: Vec<browser_protocol::MenuEntry>,
) {
    let mut menu = rune::PopupMenu::new();
    for item in items {
        if item.separate {
            menu = menu.separator();
        }
        menu = menu.item(
            rune::PopupItem::new(item.command.to_string(), item.label)
                .enabled(item.enabled)
                .checked(item.checked),
        );
    }
    tx.popup_menu(menu, anchor, move |s: &mut State, picked, _| {
        let choice = picked
            .filter(|_| s.tab().id == id)
            .and_then(|key| key.parse().ok());
        s.send(id, Command::MenuChoice(serial, choice));
    });
}

use super::*;
use browser_protocol::ToolsAction;
use icons::*;
use keys::Shortcut;
use rune::{
    Color, Cx, El, Icon, Phase, SurfaceFit, TextStyle, col, el, icon, row, text, text_input,
};
use theme::{
    accent, control, danger, edge, faint, hover, hovered_tab, ink, off, outline, placeholder,
    primary, primary_hover, quiet, raised, shadow, surface,
};

pub const STRIP_HEIGHT: f32 = 32.;
/// The page inside an extension popup.
pub const POPUP: &str = "popup-page";
pub use extensions::OVERFLOW as EXTENSIONS;
/// Fits "Chromium", the longer engine name.
const ENGINE_NAME: f32 = 59.;
fn label() -> TextStyle {
    TextStyle::new(12., 400.).lh(16.)
}

fn button(key: &str, name: &str, glyph: &'static Icon, size: f32) -> El {
    el().key(key)
        .role("button")
        .label(name)
        .help(name)
        .focusable(true)
        .size(28., 28.)
        .center()
        .radius(7.)
        .hover_fill(hover())
        .child(icon(glyph, size).color(control()))
}

fn favicon(pixels: Option<&rune::Pixels>) -> El {
    match pixels {
        Some(p) => el().size(16., 16.).pixels_fit(p, SurfaceFit::Fit),
        None => icon(&GLOBE, 16.).color(faint()),
    }
}

fn divider() -> El {
    el().size(1., 16.).fill(theme::divider())
}

fn tabs(s: &State, cx: &Cx<State>) -> El {
    let insets = cx.chrome_insets();
    let left = if insets.leading > 0. {
        insets.leading + 9.
    } else {
        5.
    };
    // Reserve the plus button and a draggable end to the strip.
    let available = (cx.window_size().0 - left - insets.trailing - 64.).max(60.);
    let layout = s.strip(available);
    let mut strip = row()
        .w_full()
        .h(STRIP_HEIGHT)
        .pl(left)
        .center_y()
        .window_drag();
    for i in layout.pinned.clone().chain(layout.rest.clone()) {
        let tab = &s.tabs[i];
        let (id, pinned, active) = (tab.id, tab.pinned, i == s.active);
        let (slots, width) = if pinned {
            (layout.pinned.clone(), tabs::PINNED_WIDTH)
        } else {
            (layout.rest.clone(), layout.width)
        };
        let mut name = format!("{} ({})", tab.title, tab.engine.name());
        // A tab without room for the mark beside its title wears it as a badge.
        let badge = pinned || width < 120.;
        if pinned {
            name.push_str(" (pinned)");
        }
        if tab.muted {
            name.push_str(" (muted)");
        }
        let muted = || icon(&tabs::MUTED, 14.).color(control());
        let mut choose = row()
            .key(format!("choose-{}", tab.id))
            .grow(1.)
            .min_w(0.)
            .role("tab")
            .focusable(true)
            .label(&name)
            .help(&name)
            .h_full()
            .pl(if pinned { 8. } else { 6. })
            .gap(6.)
            .center_y()
            .on_press(move |s: &mut State| s.select_tab(id))
            .on_drag(move |s: &mut State, drag, _| s.drag_tab(id, drag, &slots, width))
            .child({
                let site = if tab.loading || tab.spinner_until.is_some() {
                    icon(&SPINNER, 16.)
                        .key(format!("loading-{}", tab.id))
                        .color(accent())
                        .looping(rune::LoopSpec::rotation(0.85))
                } else {
                    favicon(tab.favicon.as_ref())
                };
                let mut slot = el().size(16., 16.).child(site);
                if badge {
                    slot = slot.child(
                        el().key(format!("engine-{id}"))
                            .pin(Some(-5.), None, None, Some(-5.))
                            .size(13., 13.)
                            .radius(6.5)
                            .center()
                            .fill(theme::panel())
                            .child(icon(tab.engine.mark(), 11.)),
                    );
                }
                slot
            });
        if !pinned {
            choose = choose.child(
                text(tab.title.clone())
                    .grow(1.)
                    .min_w(0.)
                    .max_lines(1)
                    .truncate_fade()
                    .font(label())
                    .color(if active { ink() } else { control() }),
            );
            if tab.muted {
                choose = choose.child(muted().key(format!("muted-{id}")));
            }
            if !badge {
                choose = choose.child(icon(tab.engine.mark(), 13.).key(format!("engine-{id}")));
            }
        }
        let mut item = row()
            .key(format!("tab-{}", tab.id))
            .h(28.)
            .w(width - 4.)
            .radius(8.)
            .pr(if pinned { 0. } else { 3. })
            .center_y()
            .no_window_drag()
            .on_secondary_press(move |s: &mut State, at, tx| s.tab_menu(id, at, tx))
            .hover_group()
            .fill(if active { surface() } else { theme::base() })
            .hover_fill(if active { surface() } else { hovered_tab() })
            .child(choose);
        if pinned && tab.muted {
            item = item.child(
                el().key(format!("muted-{id}"))
                    .pin(None, None, Some(1.), Some(1.))
                    .size(14., 14.)
                    .radius(7.)
                    .fill(theme::panel())
                    .child(muted()),
            );
        }
        if !pinned && (active || width >= 130.) {
            item = item.child(
                button(&format!("close-{}", tab.id), "Close tab", &CLOSE, 14.)
                    .size(21., 21.)
                    .group_opacity(if active { 1. } else { 0. }, 1.)
                    .radius(6.)
                    .on_press(move |s: &mut State, tx: &mut Tx| s.close_tab(id, tx)),
            );
        }
        strip = strip.child(item);
        let mut gap = el().size(4., 28.).center();
        if !active && i + 1 != s.active {
            gap = gap.child(divider());
        }
        strip = strip.child(gap);
    }
    let mut new = button("new", "New tab", &PLUS, 16.)
        .no_window_drag()
        .on_press(State::add);
    if firefox::AVAILABLE {
        new = new
            .help("New tab. Hold to choose an engine.")
            .long_press_delay(keys::HOLD)
            .on_long_press(|s: &mut State, _, _| s.menu = Some(Menu::NewTab(None)))
            .on_secondary_press(|s: &mut State, _, _| s.menu = Some(Menu::NewTab(None)));
    }
    strip = strip.child(new);
    if layout.len() < s.tabs.len() {
        strip = strip.child(
            button("overflow-tabs", "All tabs", &MORE, 16.)
                .no_window_drag()
                .on_press(|s: &mut State| s.menu = Some(Menu::Tabs("overflow-tabs"))),
        );
    }
    strip
}

fn location(s: &State) -> El {
    let edit = text_input(&s.tab().address, TextStyle::new(14., 400.).lh(18.))
        .key("address")
        .label("Address")
        .single_line()
        .grow(1.)
        .min_w(0.)
        .h(28.)
        .py(5.)
        .color(ink())
        .placeholder(settings::placeholder(s), placeholder())
        .on_edit(|s: &mut State| &mut s.tabs[s.active].address)
        .on_input_change(State::address_changed)
        .on_focus_change(|s: &mut State, focused, _| {
            if focused {
                s.dismiss_popup();
            } else {
                s.suggestions = Default::default();
            }
        })
        .on_input_key(State::address_key);
    let saved = s.bookmark_index().is_some();
    let star = if saved { &SAVED } else { &STAR };
    let name = if saved {
        "Remove bookmark"
    } else {
        "Bookmark this page"
    };
    let mut bar = row()
        .key("omnibox")
        .grow(1.)
        .min_w(0.)
        .h(28.)
        .center_y()
        .radius(8.)
        .gap(3.)
        .fill(surface())
        .focus_within_ring(1.5, 0., accent())
        .child(
            button("site", "Page information and certificates", &SITE, 15.)
                .on_press(State::page_info),
        )
        .child(edit);
    if s.tab().url.is_empty() {
        bar = bar.child(
            el().size(28., 28.)
                .center()
                .child(icon(star, 15.).color(control().alpha(0.48))),
        );
    } else {
        bar = bar.child(
            el().key("star")
                .role("button")
                .label(name)
                .help(name)
                .focusable(true)
                .size(28., 28.)
                .center()
                .radius(7.)
                .hover_fill(hover())
                .child(icon(star, 15.).color(if saved { accent() } else { control() }))
                .on_press(State::toggle_bookmark),
        );
    }
    bar
}

fn toolbar(s: &State, cx: &Cx<State>, width: f32) -> El {
    let mut bar = row()
        .w_full()
        .h(29.)
        .center_y()
        .px(5.)
        .gap(3.)
        .child(
            button("back", "Back", &BACK, 18.).on_press(|s: &mut State| s.current(Command::Back)),
        )
        .child(
            button("forward", "Forward", &FORWARD, 18.)
                .on_press(|s: &mut State| s.current(Command::Forward)),
        )
        .child(if s.tab().loading {
            button("stop", "Stop loading", &CLOSE, 18.).on_press(State::stop_loading)
        } else {
            button("reload", "Reload", &RELOAD, 18.).on_press(State::reload_page)
        })
        .child(location(s));
    for button in extensions::buttons(s, cx, width) {
        bar = bar.child(button);
    }
    if width >= 460. {
        bar = bar.child(
            button("tools", "Toggle developer tools", &TOOLS, 17.)
                .help(format!("Developer tools  {}", Shortcut::Tools.label()))
                .on_press(State::toggle_tools),
        );
    }
    if width >= 400. {
        let engine = s.tab().engine;
        let mut badge = row()
            .key("engine-badge")
            .label(format!("This tab uses {}", engine.name()))
            .help(format!("This tab uses {}", engine.name()))
            .h(24.)
            .px(5.)
            .gap(4.)
            .center_y()
            .child(icon(engine.mark(), 14.));
        if width >= 560. {
            // Both names take the same room, so changing tabs moves nothing.
            badge = badge.child(
                text(engine.name())
                    .font(label())
                    .color(control())
                    .w(ENGINE_NAME),
            );
        }
        bar = bar.child(badge);
    }
    if s.is_private() {
        let mut badge = row()
            .key("private-badge")
            .label("Private window")
            .help("Private window · Site data is removed when you close this window")
            .h(24.)
            .px(7.)
            .gap(4.)
            .center_y()
            .radius(12.)
            .fill(theme::private())
            .child(icon(&PRIVATE, 14.).color(Color::WHITE));
        if width >= 515. {
            badge = badge.child(text("Private").font(label()).color(Color::WHITE));
        }
        bar = bar.child(badge);
    }
    bar.child(
        button("menu", "Browser menu", &MENU, 17.).on_press(|s: &mut State| {
            s.dismiss_popup();
            s.menu = Some(Menu::Browser);
        }),
    )
}

fn bookmarks(s: &State, width: f32) -> El {
    let mut bar = row()
        .w_full()
        .h(33.)
        .px(5.)
        .gap(3.)
        .center_y()
        .child(
            button("tabs", "Open tabs", &GRID, 17.)
                .on_press(|s: &mut State| s.menu = Some(Menu::Tabs("tabs"))),
        )
        .child(el().w(10.).center().child(divider()));
    // Leave space for the grid, dividers and All Bookmarks, plus an
    // overflow button only when the full set will not fit.
    let slots = ((width - 176.) / 31.).max(0.) as usize;
    let capacity = if s.bookmarks.len() > slots {
        slots.saturating_sub(1)
    } else {
        slots
    };
    for (i, b) in s.bookmarks.iter().take(capacity).enumerate() {
        bar = bar.child(
            el().key(format!("bookmark-{i}"))
                .role("button")
                .focusable(true)
                .size(28., 28.)
                .radius(7.)
                .center()
                .hover_fill(surface())
                .label(&b.title)
                .help(format!("{}\n{}", b.title, b.url))
                .child(favicon(b.favicon.as_ref()))
                .on_press(move |s: &mut State, tx: &mut Tx| s.open_bookmark(i, tx)),
        );
    }
    bar = bar.child(el().grow(1.));
    if s.bookmarks.len() > capacity {
        bar = bar.child(
            button("more-bookmarks", "More bookmarks", &MORE, 16.)
                .on_press(|s: &mut State| s.menu = Some(Menu::Bookmarks("more-bookmarks"))),
        );
    }
    bar.child(divider()).child(
        row()
            .key("bookmarks")
            .role("button")
            .label("All Bookmarks")
            .focusable(true)
            .h(27.)
            .px(7.)
            .gap(7.)
            .center_y()
            .radius(7.)
            .hover_fill(surface())
            .child(icon(&FOLDER, 17.).color(control()))
            .child(text("All Bookmarks").font(label()).color(control()))
            .on_press(|s: &mut State| s.menu = Some(Menu::Bookmarks("bookmarks"))),
    )
}

fn entry(key: &str, title: &str, glyph: El) -> El {
    row()
        .key(key)
        .role("menuitem")
        .label(title)
        .focusable(true)
        .w_full()
        .h(30.)
        .px(8.)
        .gap(9.)
        .center_y()
        .radius(6.)
        .hover_fill(surface())
        .child(glyph)
        .child(
            text(title.to_owned())
                .font(label())
                .color(ink())
                .min_w(0.)
                .grow(1.)
                .max_lines(1)
                .truncate_fade(),
        )
}

fn hint(shortcut: Shortcut) -> El {
    note(shortcut.label())
}

fn note(tip: String) -> El {
    text(tip).font(TextStyle::new(12., 400.)).color(faint())
}

fn menu(s: &State, cx: &Cx<State>, kind: &Menu, width: f32, height: f32) -> El {
    let (anchor, align) = match kind {
        Menu::Browser | Menu::History | Menu::Downloads | Menu::Settings => {
            ("menu", rune::Align::End)
        }
        Menu::Extensions(anchor) => (*anchor, rune::Align::End),
        Menu::Page(_) => ("site", rune::Align::Start),
        Menu::NewTab(_) => ("new", rune::Align::Start),
        Menu::Tabs("tabs") => ("tabs", rune::Align::Start),
        Menu::Tabs(anchor) => (*anchor, rune::Align::End),
        Menu::Bookmarks(anchor) => (*anchor, rune::Align::End),
    };
    let mut panel = col()
        .key("popup")
        .role("menu")
        .w(242.)
        .padding(5.)
        .fill(theme::panel())
        .radius(11.)
        .border(1., outline())
        .shadow(5., 18., shadow())
        .anchored_fit(anchor, rune::Side::Bottom, align, 4.)
        .modal(true, |s: &mut State| s.menu = None);
    let list = |count: usize| {
        col()
            .key("items")
            .w_full()
            .h((count as f32 * 30.).min((height - 115.).clamp(60., 420.)))
            .scroll(rune::ScrollSpec::default())
    };
    let tools = || {
        entry(
            "menu-tools",
            "Developer tools",
            icon(&TOOLS, 16.).color(control()),
        )
        .child(hint(Shortcut::Tools))
        .on_press(State::toggle_tools)
    };
    match kind {
        Menu::Browser => {
            panel = panel
                .w(278_f32.min((width - 12.).max(1.)))
                .max_h((height - 76.).max(60.))
                .scroll(rune::ScrollSpec::default());
            if let Some(profile) = &s.profile {
                panel = panel.child(
                    text(profile.label.clone())
                        .font(label())
                        .color(control())
                        .padding(8.)
                        .max_lines(1)
                        .truncate_fade(),
                );
            }
            let toggle = if s.show_bookmarks {
                "Hide bookmarks bar"
            } else {
                "Show bookmarks bar"
            };
            panel = panel.child(
                entry("menu-new", "New tab", icon(&PLUS, 16.).color(control()))
                    .child(hint(Shortcut::New))
                    .on_press(|s: &mut State, tx: &mut Tx| {
                        s.menu = None;
                        s.add(tx);
                    }),
            );
            if firefox::AVAILABLE {
                let engine = s.tab().engine.other();
                panel = panel.child(
                    entry(
                        "menu-engine",
                        &format!("New {} tab", engine.name()),
                        icon(engine.mark(), 16.),
                    )
                    .on_press(move |s: &mut State, tx: &mut Tx| s.add_in(engine, tx)),
                );
            }
            panel = panel
                .child(
                    entry(
                        "menu-private",
                        "New private window",
                        icon(&PRIVATE, 16.).color(control()),
                    )
                    .child(hint(Shortcut::Private))
                    .on_press(State::open_private),
                )
                .child({
                    let reopen = entry(
                        "menu-reopen",
                        "Reopen closed tab",
                        icon(&REOPEN, 16.).color(control()),
                    )
                    .child(hint(Shortcut::Reopen));
                    if s.session.can_reopen() {
                        reopen.on_press(State::reopen_closed_tab)
                    } else {
                        reopen.disabled(true).opacity(0.45)
                    }
                })
                .child(
                    entry("menu-tabs", "Open tabs", icon(&GRID, 16.).color(control()))
                        .on_press(|s: &mut State| s.menu = Some(Menu::Tabs("menu"))),
                )
                .child(
                    entry(
                        "menu-history",
                        "History",
                        icon(&REOPEN, 16.).color(control()),
                    )
                    .child(hint(Shortcut::BrowsingHistory))
                    .on_press(State::open_history),
                )
                .child(
                    entry(
                        "menu-bookmarks",
                        "All Bookmarks",
                        icon(&FOLDER, 16.).color(control()),
                    )
                    .on_press(|s: &mut State| s.menu = Some(Menu::Bookmarks("menu"))),
                )
                .child(
                    entry("menu-bar", toggle, icon(&STAR, 16.).color(control()))
                        .child(hint(Shortcut::BookmarksBar))
                        .on_press(|s: &mut State| {
                            s.menu = None;
                            s.toggle_bookmarks_bar();
                        }),
                )
                .child(
                    entry(
                        "menu-downloads",
                        "Downloads",
                        icon(&downloads::DOWNLOAD, 16.).color(control()),
                    )
                    .child(hint(Shortcut::Downloads))
                    .on_press(State::open_downloads),
                )
                .child(
                    entry(
                        "menu-extensions",
                        "Extensions",
                        icon(&PUZZLE, 16.).color(control()),
                    )
                    .on_press(|s: &mut State| s.open_extensions(false)),
                )
                .child(
                    entry(
                        "menu-find",
                        "Find in page",
                        icon(&FIND, 16.).color(control()),
                    )
                    .child(hint(Shortcut::Find))
                    .on_press(State::open_find),
                )
                .child(tools())
                .child(
                    entry(
                        "menu-picker",
                        "Inspect element",
                        icon(&PICKER, 16.).color(control()),
                    )
                    .child(hint(Shortcut::Picker))
                    .on_press(|s: &mut State, tx: &mut Tx| s.open_tool(ToolsAction::Picker, tx)),
                )
                .child(
                    entry(
                        "menu-console",
                        "Console",
                        icon(&CONSOLE, 16.).color(control()),
                    )
                    .child(hint(Shortcut::Console))
                    .on_press(|s: &mut State, tx: &mut Tx| s.open_tool(ToolsAction::Console, tx)),
                )
                .child(
                    entry("menu-settings", "Settings", settings::glyph())
                        .child(hint(Shortcut::Settings))
                        .on_press(State::open_settings),
                )
                .child(
                    entry(
                        "menu-close",
                        "Close tab",
                        icon(&CLOSE, 16.).color(control()),
                    )
                    .child(hint(Shortcut::Close))
                    .on_press(|s: &mut State, tx: &mut Tx| {
                        s.menu = None;
                        s.close(s.active, tx);
                    }),
                );
        }
        Menu::History => return browsing::history(s, panel, width, height),
        Menu::Downloads => return downloads::panel(s, panel, width, height),
        Menu::Extensions(_) => return extensions::panel(s, cx, panel, width, height),
        Menu::Settings => return settings::panel(s, panel, width, height),
        Menu::Page(info) => return certificates::panel(s, info, panel, width, height, tools()),
        Menu::NewTab(held) => {
            let held = *held;
            let current = s.tab().engine;
            for engine in [Engine::Chromium, Engine::Firefox] {
                let mut item = entry(
                    &format!("new-{}", engine.name()),
                    &format!("New {} tab", engine.name()),
                    icon(engine.mark(), 16.),
                );
                let key = Shortcut::New.label();
                let tip = match held {
                    Some(picked) if picked == engine => {
                        item = item.fill(surface());
                        Some("Release to open".into())
                    }
                    Some(_) => None,
                    None if engine == current => Some(key),
                    None => Some(format!("Hold {key}")),
                };
                if let Some(tip) = tip {
                    item = item.child(note(tip));
                }
                panel = panel.child(item.on_press(move |s: &mut State, tx: &mut Tx| {
                    if held.is_some() {
                        s.switch_new_tab(engine, tx);
                    } else {
                        s.add_in(engine, tx);
                    }
                }));
            }
        }
        Menu::Tabs(_) => {
            let mut items = list(s.tabs.len());
            for (i, tab) in s.tabs.iter().enumerate() {
                let mut item = entry(
                    &format!("pick-{}", tab.id),
                    &tab.title,
                    favicon(tab.favicon.as_ref()),
                )
                .label(format!("{} ({})", tab.title, tab.engine.name()))
                .child(icon(tab.engine.mark(), 14.));
                if i == s.active {
                    item = item.child(icon(&CHECK, 15.).color(accent()));
                }
                items = items.child(item.on_press(move |s: &mut State| {
                    s.menu = None;
                    s.select(i);
                }));
            }
            panel = panel.child(items);
        }
        Menu::Bookmarks(_) if s.bookmarks.is_empty() => {
            panel = panel.child(
                text("Use the star to save a page for this session.")
                    .font(label())
                    .color(control())
                    .padding(9.),
            );
        }
        Menu::Bookmarks(_) => {
            let mut items = list(s.bookmarks.len());
            for (i, b) in s.bookmarks.iter().enumerate() {
                items = items.child(
                    entry(&format!("open-{i}"), &b.title, favicon(b.favicon.as_ref()))
                        .help(&b.url)
                        .on_press(move |s: &mut State, tx: &mut Tx| s.open_bookmark(i, tx)),
                );
            }
            panel = panel.child(items);
        }
    }
    panel
}

fn find_bar(s: &State, width: f32) -> El {
    const HEIGHT: f32 = 40.;
    const GAP: f32 = 8.;
    let find = &s.tab().find;
    let bar_width = (width - 2. * GAP).clamp(1., 348.);
    let overlaps = find.result.as_ref().is_some_and(|result| {
        let [x, y, w, h] = result.selection;
        result.active > 0
            && y as f32 <= HEIGHT + GAP
            && y + h > 0
            && (x + w) as f32 >= width - bar_width - GAP
    });
    let side = if overlaps {
        rune::Side::Bottom
    } else {
        rune::Side::Top
    };
    let input = text_input(&find.input, TextStyle::new(14., 400.).lh(18.))
        .key("find")
        .label("Find in page")
        .single_line()
        .max_len(4096)
        .grow(1.)
        .min_w(0.)
        .h(28.)
        .py(5.)
        .color(ink())
        .placeholder("Find in page", placeholder())
        .on_edit(|s: &mut State| &mut s.tabs[s.active].find.input)
        .on_input_change(State::find_changed)
        .on_input_key(|s: &mut State, event: &KeyEvent, tx: &mut Tx| {
            match event.key {
                Key::Enter => s.step_find(!event.mods.shift, tx),
                Key::Escape => s.close_find(tx),
                _ => return false,
            }
            true
        });
    let mut bar = row()
        .key("find-bar")
        .w(bar_width)
        .h(HEIGHT)
        .px(7.)
        .gap(4.)
        .center_y()
        .fill(theme::panel())
        .radius(10.)
        .border(1., outline())
        .focus_within_ring(1., 0., accent())
        .shadow(4., 14., shadow())
        // Inset from the page edge, including when DevTools is docked.
        .anchored("page", side, rune::Align::End, -(HEIGHT + GAP))
        .anchored_flip(false)
        .child(icon(&FIND, 16.).color(control()))
        .child(input);
    if let Some(result) = &find.result {
        let color = if result.count == 0 {
            danger()
        } else {
            control()
        };
        bar = bar.child(
            text(format!("{} / {}", result.active, result.count))
                .key("find-count")
                .font(label())
                .color(color)
                .px(4.),
        );
    }
    bar = bar.child(divider());
    for (key, name, glyph, forward) in [
        ("find-previous", "Previous match (Shift+Enter)", &UP, false),
        ("find-next", "Next match (Enter)", &DOWN, true),
    ] {
        let step = button(key, name, glyph, 17.);
        bar = bar.child(
            if find.input.text.is_empty() || find.result.as_ref().is_some_and(|r| r.count == 0) {
                step.disabled(true).opacity(0.4)
            } else {
                step.on_press(move |s: &mut State, tx: &mut Tx| {
                    s.step_find(forward, tx);
                    tx.focus("find", false);
                })
            },
        );
    }
    bar.child(button("find-close", "Close find (Esc)", &CLOSE, 15.).on_press(State::close_find))
}

const TOOLS_HEADER_HEIGHT: f32 = 29.;

fn tools_header() -> El {
    row()
        .w_full()
        .h(TOOLS_HEADER_HEIGHT)
        .px(4.)
        .center_y()
        .fill(theme::tools())
}

fn dock(s: &State, tools: &devtools::Inspector, h: f32) -> El {
    let chrome = STRIP_HEIGHT + 29. + if s.show_bookmarks { 33. } else { 4. } + 1.;
    let room = (h - chrome).max(0.);
    let max = (room - 96.).max(room * 0.5);
    let min = max.min(150.);
    let height = s
        .dock_height
        .unwrap_or((room * 0.42).round())
        .clamp(min, max);
    let grip = row()
        .key("resize-tools")
        .grow(1.)
        .h_full()
        .center_y()
        .px(6.)
        .gap(6.)
        .cursor(rune::Cursor::ResizeNs)
        .label("Resize developer tools")
        .child(icon(&TOOLS, 15.).color(control()))
        .child(text("DevTools").font(label()).color(ink()))
        .child(el().grow(1.))
        .child(el().size(34., 3.).radius(2.).fill(theme::grip()))
        .child(el().grow(1.))
        .on_drag(move |s: &mut State, p, _| {
            if p.phase == Phase::Down {
                p.data = height;
            } else {
                s.dock_height = Some((p.data - p.dy).round().clamp(min, max));
            }
        });
    let header = tools_header()
        .child(grip)
        .child(
            button(
                "pop-out",
                "Open DevTools in a separate window",
                &POPOUT,
                15.,
            )
            .help(format!("Pop out DevTools  {}", Shortcut::Dock.label()))
            .on_press(State::pop_out),
        )
        .child(button("close-tools", "Close DevTools", &CLOSE, 15.).on_press(State::toggle_tools));
    col()
        .key("devtools")
        .w_full()
        .h(height)
        .child(el().h(1.).w_full().fill(theme::grip()))
        .child(header)
        .child(content(
            tools.id,
            &tools.surface,
            tools.pointer,
            format!("inspector-{}", tools.id),
        ))
}

pub fn detached_tools(s: &State, cx: &mut Cx<State>) -> El {
    theme::set(s.settings.theme.dark(cx.system_dark()));
    let Some(index) = s.detached_index(cx.window_key()) else {
        return el();
    };
    let tab = &s.tabs[index];
    let tools = tab.tools.as_ref().unwrap();
    let header = tools_header()
        .gap(6.)
        .child(icon(&TOOLS, 15.).color(control()))
        .child(
            text(format!(
                "Chromium  ·  {}",
                if tab.url.is_empty() {
                    "about:blank"
                } else {
                    &tab.url
                }
            ))
            .font(label())
            .color(control())
            .min_w(0.)
            .grow(1.)
            .truncate_fade(),
        )
        .child(
            button("dock-tools", "Dock DevTools below page", &DOCK, 17.)
                .help(format!("Dock DevTools  {}", Shortcut::Dock.label()))
                .on_press(State::dock_tools),
        );
    col()
        .on_key_preview(keys::detached)
        .w_full()
        .h_full()
        .fill(theme::base())
        .child(header)
        .child(content(
            tools.id,
            &tools.surface,
            tools.pointer,
            format!("inspector-{}", tools.id),
        ))
}

fn notice(message: String) -> El {
    row()
        .w_full()
        .h(40.)
        .px(10.)
        .gap(6.)
        .center_y()
        .fill(theme::notice())
        .child(
            text(message)
                .font(label())
                .color(ink())
                .grow(1.)
                .min_w(0.)
                .max_lines(1)
                .truncate_fade(),
        )
}

fn action(key: &str, name: &str, main: bool) -> El {
    el().key(key)
        .role("button")
        .label(name)
        .focusable(true)
        .h(26.)
        .px(12.)
        .center()
        .radius(7.)
        .fill(if main { primary() } else { raised() })
        .hover_fill(if main { primary_hover() } else { surface() })
        .child(
            text(name.to_owned())
                .font(TextStyle::new(12., 500.))
                .color(if main { Color::WHITE } else { ink() }),
        )
}

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    theme::set(s.settings.theme.dark(cx.system_dark()));
    let (w, h) = cx.window_size();
    let mut root = col()
        .on_key_preview(keys::preview)
        .w_full()
        .h_full()
        .fill(theme::base())
        .child(tabs(s, cx))
        .child(toolbar(s, cx, w));
    if s.show_bookmarks {
        root = root.child(bookmarks(s, w));
    } else {
        root = root.child(el().h(4.));
    }
    root = root.child(el().w_full().h(1.).fill(edge()));
    if s.tab().engine == Engine::Chromium
        && s.wake.is_some()
        && s.host.as_ref().is_none_or(|host| host.events.is_none())
    {
        root = root.child(notice("Chromium stopped".into()).child(
            action("restart-engine", "Restart Chromium", true).on_press(State::restart_engine),
        ));
    } else if s.tab().crashed {
        root = root.child(
            notice("This page stopped working".into())
                .child(action("reload-page", "Reload page", true).on_press(State::reload_page)),
        );
    } else if let Some(saved) = &s.session.pending {
        let count = saved.len();
        let noun = if count == 1 { "tab" } else { "tabs" };
        let message = if w < 490. {
            format!("Restore {count} {noun}?")
        } else {
            format!("Browser closed unexpectedly. Restore {count} {noun}?")
        };
        root = root.child(
            notice(message)
                .child(action("discard-session", "Discard", false).on_press(State::discard_session))
                .child(action("restore-session", "Restore", true).on_press(State::restore_session)),
        );
    } else if let Some(file) = s.tab().attachments.last() {
        root = root.child(
            notice(format!("{} · Reattach {}?", file.origin, file.label))
                .child(
                    action("discard-attachment", "Discard", false)
                        .on_press(|s: &mut State| s.attachment_choice(false)),
                )
                .child(
                    action("restore-attachment", "Reattach", true)
                        .on_press(|s: &mut State| s.attachment_choice(true)),
                ),
        );
    } else if let Some(item) = s.downloads.waiting() {
        root = root.child(downloads::prompt(item));
    } else if let Some(status) = extensions::status(s) {
        root = root.child(status);
    }
    if let Some(e) = &s.error {
        root = root.child(text(e.clone()).font(label()).color(ink()).padding(10.));
    }
    let page = content(s.tab().id, &s.tab().surface, s.tab().pointer, "page".into());
    #[cfg(target_os = "macos")]
    let page = match &s.tab().page_view {
        Some(slot) => page.native_view_under(slot),
        None => page,
    };
    // Engines paint an empty page white.
    let page = if theme::dark() && s.tab().url.is_empty() && s.tab().tools.is_none() {
        page.child(el().key("blank-page").w_full().h_full().fill(theme::base()))
    } else {
        page
    };
    root = root.child(page);
    if let Some(tools) = s.tab().tools.as_ref().filter(|t| t.docked()) {
        root = root.child(dock(s, tools, h));
    }
    if s.tab().find.open {
        root = root.child(find_bar(s, w));
    }
    if let Some(popup) = extensions::popup(s, cx, w, h) {
        root = root.child(popup);
    }
    if s.menu.is_none()
        && s.popup.is_none()
        && s.suggestions.items.is_empty()
        && let Some(prompt) = &s.tab().permission
    {
        root = root.child(permissions::prompt(s.tab().id, prompt, w));
    }
    if s.menu.is_none() && s.popup.is_none() && !s.suggestions.items.is_empty() {
        let width = cx.layout("omnibox").map_or(w, |bounds| bounds[2]);
        root = root.child(browsing::suggestions(
            s,
            width.max(320.).min((w - 16.).max(1.)),
            h,
        ));
    }
    if let Some(staged) = &s.extensions.pending {
        root = root.child(extensions::consent(staged, w));
    } else if let Some(request) = s.extensions.requests.first() {
        root = root.child(extensions::request(s, request, w));
    }
    if let Some(kind) = &s.menu {
        root = root.child(menu(s, cx, kind, w, h));
    }
    root
}
