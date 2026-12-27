//! Tab strip order and the per-tab menu. Pinned tabs always precede the rest.
//! Handlers name tabs by ID, since an index can change during a drag or while
//! a native menu is open.
use super::*;
use rune::{Drag, Icon, Phase, PointerPress, PopupItem, PopupMenu};
use std::ops::Range;

pub static MUTED: Icon = Icon {
    name: "browser-muted",
    view: 24.,
    body: r#"<path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M3 9v6h4l5 5V4L7 9ZM16 9l6 6m0-6-6 6"/>"#,
};

/// Slot widths include the gap after each tab.
pub const PINNED_WIDTH: f32 = 36.;
const MIN_WIDTH: f32 = 86.;
const MAX_WIDTH: f32 = 201.;

/// Indices of the tabs that fit, and the width of each unpinned slot.
#[derive(Debug, PartialEq)]
pub struct Strip {
    pub pinned: Range<usize>,
    pub rest: Range<usize>,
    pub width: f32,
}

impl Strip {
    pub fn len(&self) -> usize {
        self.pinned.len() + self.rest.len()
    }
}

// Keep `active` visible, moving as little as possible from `first`.
fn window(total: usize, count: usize, active: Option<usize>, first: usize) -> Range<usize> {
    let count = count.min(total);
    let mut first = first.min(total - count);
    if let Some(active) = active {
        first = first.clamp((active + 1).saturating_sub(count), active);
    }
    first..first + count
}

impl State {
    fn tab_index(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|tab| tab.id == id)
    }

    pub fn pinned_count(&self) -> usize {
        self.tabs.iter().take_while(|tab| tab.pinned).count()
    }

    pub fn strip(&self, available: f32) -> Strip {
        let pins = self.pinned_count();
        let rest = self.tabs.len() - pins;
        let reserved = if rest > 0 { MIN_WIDTH } else { 0. };
        let slots = ((available - reserved) / PINNED_WIDTH).max(0.) as usize;
        let active = Some(self.active).filter(|i| *i < pins);
        // A pinned active tab stays visible in even the narrowest window.
        let shown = slots.max(usize::from(active.is_some()));
        let pinned = window(pins, shown, active, 0);
        let room = (available - pinned.len() as f32 * PINNED_WIDTH).max(MIN_WIDTH);
        let count = rest.min((room / MIN_WIDTH) as usize);
        let visible = window(
            rest,
            count,
            self.active.checked_sub(pins),
            self.first_visible,
        );
        Strip {
            pinned,
            rest: visible.start + pins..visible.end + pins,
            width: (room / count.max(1) as f32).min(MAX_WIDTH),
        }
    }

    pub fn select_tab(&mut self, id: TabId) {
        if let Some(i) = self.tab_index(id) {
            self.select(i);
        }
    }

    pub fn close_tab(&mut self, id: TabId, tx: &mut Tx) {
        if let Some(i) = self.tab_index(id) {
            self.close(i, tx);
        }
    }

    fn move_tab(&mut self, from: usize, to: usize) {
        let active = self.tab().id;
        let tab = self.tabs.remove(from);
        self.tabs.insert(to, tab);
        self.active = self.tab_index(active).unwrap();
        // Scroll and draft updates address saved pages by index, so the
        // snapshot has to follow every move, including those within a drag.
        self.checkpoint();
    }

    /// Restore the pinned-first order after adding saved tabs.
    pub fn group_pinned(&mut self) {
        let active = self.tab().id;
        self.tabs.sort_by_key(|tab| !tab.pinned);
        self.active = self.tab_index(active).unwrap();
    }

    /// The nearest position to `at` within the tab's own group.
    pub fn group_position(&self, pinned: bool, at: usize) -> usize {
        let pins = self.pinned_count();
        if pinned {
            at.min(pins)
        } else {
            at.clamp(pins, self.tabs.len())
        }
    }

    /// Insert a tab and show it. The previous active tab stays selected until
    /// select() hides its surface and dock.
    pub fn insert_tab(&mut self, at: usize, tab: Tab) {
        let at = self.group_position(tab.pinned, at);
        self.tabs.insert(at, tab);
        if at <= self.active {
            self.active += 1;
        }
        self.select(at);
    }

    /// Open a page's link in the same engine, after its earlier links.
    pub fn open_link(&mut self, from: TabId, url: &str, background: bool, tx: &mut Tx) -> bool {
        // Links in DevTools and extension popups belong to the page beside them.
        let owner = self
            .tabs
            .iter()
            .position(|tab| tab.id == from || tab.tools.as_ref().is_some_and(|t| t.id == from))
            .or_else(|| {
                self.popup
                    .as_ref()
                    .filter(|popup| popup.page.id == from)
                    .map(|_| self.active)
            });
        let Some(i) = owner else { return false };
        let source = match &self.popup {
            Some(popup) if popup.page.id == from => &popup.page.url,
            _ => &self.tabs[i].url,
        };
        let Some(url) = self.link_target(self.tabs[i].engine, source, url) else {
            return false;
        };
        let opener = self.tabs[i].id;
        let viewed = self.tab().id;
        let mut tab = Tab::deferred(self.next, url);
        self.next += 1;
        tab.engine = self.tabs[i].engine;
        tab.opener = Some(opener);
        let siblings = self.tabs[i + 1..]
            .iter()
            .take_while(|tab| tab.opener == Some(opener))
            .count();
        self.insert_tab(i + 1 + siblings, tab);
        if background || viewed != opener {
            // Selecting the tab started its page. Let it load out of sight.
            self.select_tab(viewed);
        } else {
            tx.focus("page", false);
        }
        true
    }

    pub fn set_pointer(&mut self, id: TabId, pointer: Pointer) -> bool {
        let slot = self
            .tabs
            .iter_mut()
            .chain(self.popup.as_mut().map(|popup| &mut popup.page))
            .find_map(|tab| {
                if tab.id == id {
                    return Some(&mut tab.pointer);
                }
                let tools = tab.tools.as_mut()?;
                (tools.id == id).then_some(&mut tools.pointer)
            });
        slot.is_some_and(|slot| std::mem::replace(slot, pointer) != pointer)
    }

    pub fn toggle_pin(&mut self, id: TabId) {
        let Some(i) = self.tab_index(id) else { return };
        let pins = self.pinned_count();
        let pinned = !self.tabs[i].pinned;
        self.tabs[i].pinned = pinned;
        self.move_tab(i, if pinned { pins } else { pins - 1 });
    }

    pub fn toggle_mute(&mut self, id: TabId) {
        let Some(i) = self.tab_index(id) else { return };
        let tab = &mut self.tabs[i];
        tab.muted = !tab.muted;
        // A deferred tab has no page yet. reveal() mutes it on creation.
        if !tab.deferred {
            let muted = tab.muted;
            self.send(id, Command::SetMuted(muted));
        }
        self.checkpoint();
    }

    pub fn duplicate_tab(&mut self, id: TabId, tx: &mut Tx) {
        let Some(i) = self.tab_index(id) else { return };
        let source = &self.tabs[i];
        if !source.can_duplicate() {
            return;
        }
        let mut copy = source.reopen(self.next);
        copy.title.clone_from(&source.title);
        copy.favicon.clone_from(&source.favicon);
        self.next += 1;
        self.insert_tab(i + 1, copy);
        tx.focus("page", false);
    }

    // Bulk closes keep pinned tabs, which need an explicit close.
    fn closable(&self, keep: TabId, after: usize) -> Vec<TabId> {
        self.tabs[after..]
            .iter()
            .filter(|tab| !tab.pinned && tab.id != keep)
            .map(|tab| tab.id)
            .collect()
    }

    fn close_all(&mut self, keep: TabId, ids: Vec<TabId>, tx: &mut Tx) {
        // Leave the active tab first so its deferred neighbors never load.
        if ids.contains(&self.tab().id) {
            self.select_tab(keep);
        }
        for id in ids.into_iter().rev() {
            self.close_tab(id, tx);
        }
    }

    pub fn close_others(&mut self, id: TabId, tx: &mut Tx) {
        if self.tab_index(id).is_some() {
            self.close_all(id, self.closable(id, 0), tx);
        }
    }

    pub fn close_right(&mut self, id: TabId, tx: &mut Tx) {
        if let Some(i) = self.tab_index(id) {
            self.close_all(id, self.closable(id, i + 1), tx);
        }
    }

    pub fn tab_menu(&mut self, id: TabId, at: PointerPress, tx: &mut Tx) {
        let Some(i) = self.tab_index(id) else { return };
        let tab = &self.tabs[i];
        let mut menu = PopupMenu::new();
        if firefox::AVAILABLE {
            let label = format!("Open copy in {}", tab.engine.other().name());
            menu = menu.item(PopupItem::new("other-engine", label).enabled(tab.can_duplicate()));
        }
        let menu = menu
            .item(PopupItem::new("duplicate", "Duplicate").enabled(tab.can_duplicate()))
            .item(PopupItem::new(
                "pin",
                if tab.pinned { "Unpin" } else { "Pin" },
            ))
            .item(PopupItem::new(
                "mute",
                if tab.muted { "Unmute tab" } else { "Mute tab" },
            ))
            .separator()
            .item(PopupItem::new("close", "Close"))
            .item(
                PopupItem::new("close-others", "Close other tabs")
                    .enabled(!self.closable(id, 0).is_empty()),
            )
            .item(
                PopupItem::new("close-right", "Close tabs to the right")
                    .enabled(!self.closable(id, i + 1).is_empty()),
            );
        tx.popup_menu(menu, at, move |s: &mut State, picked, tx| match picked {
            Some("other-engine") => {
                if let Some(i) = s.tab_index(id)
                    && s.tabs[i].can_duplicate()
                {
                    s.open_in_engine(s.tabs[i].url.clone(), s.tabs[i].engine.other());
                    tx.focus("page", false);
                }
            }
            Some("duplicate") => s.duplicate_tab(id, tx),
            Some("pin") => s.toggle_pin(id),
            Some("mute") => s.toggle_mute(id),
            Some("close") => s.close_tab(id, tx),
            Some("close-others") => s.close_others(id, tx),
            Some("close-right") => s.close_right(id, tx),
            _ => {}
        });
    }

    /// Reorder within the tab's group and the part of the strip on screen.
    pub fn drag_tab(&mut self, id: TabId, drag: &mut Drag, slots: &Range<usize>, width: f32) {
        let Some(i) = self.tab_index(id) else { return };
        if drag.phase == Phase::Down {
            drag.data = i as f32;
            // Hold the strip still while the active tab moves through it.
            if !self.tabs[i].pinned {
                self.first_visible = slots.start.saturating_sub(self.pinned_count());
            }
            return;
        }
        let start = drag.data as usize;
        let mut to = start;
        if !drag.cancelled() {
            to = start.saturating_add_signed((drag.dx / width).round() as isize);
            to = to.clamp(slots.start, slots.end - 1);
        }
        // A shortcut may have closed tabs since the press.
        let pins = self.pinned_count();
        let group = if self.tabs[i].pinned {
            0..pins
        } else {
            pins..self.tabs.len()
        };
        to = to.clamp(group.start, group.end - 1);
        if to != i {
            self.move_tab(i, to);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{click, narrow};

    fn state(count: TabId) -> State {
        let mut s = State::new();
        s.tabs[0] = Tab::deferred(1, "https://example.test/1".into());
        for id in 2..=count {
            s.open_tab(format!("https://example.test/{id}"));
        }
        s
    }

    fn wide(s: State) -> rune::Runtime<State> {
        let mut rt = narrow(s);
        rt.set_viewport((980., 600.), 1.);
        rt.frame(0.);
        rt
    }

    fn ids(s: &State) -> Vec<TabId> {
        s.tabs.iter().map(|tab| tab.id).collect()
    }

    fn urls(s: &State) -> Vec<&str> {
        s.tabs.iter().map(|tab| tab.url.as_str()).collect()
    }

    fn open_menu(rt: &mut rune::Runtime<State>, id: TabId) {
        // Let tabs reach their slots before aiming at one.
        for _ in 0..60 {
            rt.frame(0.02);
        }
        let (x, y) = rt.find(&format!("tab-{id}")).unwrap();
        rt.secondary_down(x, y);
        rt.secondary_up(x, y);
        rt.frame(0.02);
    }

    fn pick(rt: &mut rune::Runtime<State>, id: TabId, item: &str) {
        open_menu(rt, id);
        rt.resolve_popup(Some(item)).unwrap();
        rt.frame(0.02);
    }

    fn enabled(rt: &rune::Runtime<State>, item: &str) -> bool {
        rt.popup_menu().unwrap().find(item).unwrap().is_enabled()
    }

    fn drag(rt: &mut rune::Runtime<State>, id: TabId, dx: f32) -> (f32, f32) {
        let (x, y) = rt.find(&format!("choose-{id}")).unwrap();
        rt.pointer_down(x, y);
        // Cross slots one step at a time, with a redraw between the events.
        for step in 1..=10 {
            rt.pointer_move(x + dx * step as f32 / 10., y);
            rt.frame(0.02);
        }
        (x + dx, y)
    }

    #[test]
    fn menu_pins_and_unpins_without_changing_the_active_tab() {
        let mut rt = wide(state(4));
        pick(&mut rt, 3, "pin");
        pick(&mut rt, 2, "pin");
        assert_eq!(ids(&rt.state), [3, 2, 1, 4]);
        assert_eq!(rt.state.tab().id, 4);
        // A pinned tab is compact, with no close button, but still selectable.
        click(&mut rt, "choose-2");
        assert_eq!(rt.state.tab().id, 2);
        assert!(rt.find("close-2").is_none());
        pick(&mut rt, 3, "pin");
        assert_eq!(ids(&rt.state), [2, 3, 1, 4]);
        assert_eq!(rt.state.tab().id, 2);
        assert_eq!(rt.state.pinned_count(), 1);
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    fn engines(s: &State) -> Vec<Engine> {
        s.tabs.iter().map(|tab| tab.engine).collect()
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn holding_the_plus_button_offers_both_engines() {
        use Engine::{Chromium, Firefox};
        let mut rt = wide(state(1));
        click(&mut rt, "new");
        assert_eq!(engines(&rt.state), [Chromium, Chromium]);
        let hold = |rt: &mut rune::Runtime<State>| {
            for _ in 0..60 {
                rt.frame(0.02);
            }
            let (x, y) = rt.find("new").unwrap();
            rt.pointer_down(x, y);
            rt.frame(0.3);
            assert!(rt.find("new-Firefox").is_none());
            rt.frame(0.2);
            rt.frame(0.02);
            assert!(rt.find("new-Firefox").is_some());
            // The menu outlives the press, which opens no tab of its own.
            rt.pointer_up(x, y);
            rt.frame(0.02);
        };
        hold(&mut rt);
        assert_eq!(rt.state.tabs.len(), 2);
        click(&mut rt, "new-Firefox");
        assert!(rt.state.menu.is_none());
        assert_eq!(engines(&rt.state), [Chromium, Chromium, Firefox]);
        // A plain click follows the current tab.
        click(&mut rt, "new");
        assert_eq!(rt.state.tab().engine, Firefox);
        hold(&mut rt);
        click(&mut rt, "new-Chromium");
        assert_eq!(rt.state.tab().engine, Chromium);
        assert_eq!(rt.state.tabs.len(), 5);
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn holding_command_t_switches_the_new_tab() {
        use Engine::{Chromium, Firefox};
        use rune::{Mods, PhysicalInput, PhysicalKeyCode};
        type Rt = rune::Runtime<State>;
        let mut rt = wide(state(1));
        rt.on_key = Some(keys::shortcuts);
        rt.set_modifier_keys(true);
        let command = |rt: &mut Rt, pressed: bool| {
            let input = PhysicalInput::Key {
                key: PhysicalKeyCode::SuperLeft,
                mods: if pressed { Mods::NONE } else { Mods::CMD },
                pressed,
                repeat: false,
                text: None,
                consumed_mods: Default::default(),
            };
            rt.physical_key_input_with_modifier(input, None, None, None);
            rt.frame(0.02);
        };
        let key = |key| KeyEvent {
            key,
            mods: Mods::CMD,
        };
        let tap = |rt: &mut Rt, k| {
            rt.key(key(k));
            rt.frame(0.02);
        };
        let hold = |rt: &mut Rt| {
            command(rt, true);
            tap(rt, Key::Command('t'));
            rt.repeat_key(key(Key::Command('t')));
            rt.frame(0.02);
            assert!(rt.state.menu.is_none(), "a slow tap is not a hold");
            std::thread::sleep(keys::HOLD);
            for _ in 0..3 {
                rt.repeat_key(key(Key::Command('t')));
                rt.frame(0.02);
            }
            assert!(rt.find("new-Firefox").is_some());
        };
        let focused = |rt: &Rt| rt.elements().into_iter().find(|e| e.focused)?.key;

        // A tap opens the current engine at once, and letting go changes nothing.
        command(&mut rt, true);
        tap(&mut rt, Key::Command('t'));
        assert_eq!(engines(&rt.state), [Chromium; 2]);
        command(&mut rt, false);
        assert_eq!(engines(&rt.state), [Chromium; 2]);

        // Hold and let go for the other engine.
        hold(&mut rt);
        assert_eq!(engines(&rt.state), [Chromium; 3]);
        assert_eq!(focused(&rt).as_deref(), Some("new-Firefox"));
        command(&mut rt, false);
        assert!(rt.state.menu.is_none());
        assert_eq!(engines(&rt.state), [Chromium, Chromium, Firefox]);
        assert_eq!(focused(&rt).as_deref(), Some("address"));

        // Another tap on T goes back, and so does Escape.
        hold(&mut rt);
        tap(&mut rt, Key::Command('t'));
        command(&mut rt, false);
        assert_eq!(rt.state.tabs.len(), 4);
        assert_eq!(rt.state.tab().engine, Firefox);
        hold(&mut rt);
        tap(&mut rt, Key::Escape);
        command(&mut rt, false);
        assert_eq!(rt.state.tabs.len(), 5);
        assert_eq!(rt.state.tab().engine, Firefox);

        // If the release of ⌘ goes missing, Shift must not count as it.
        hold(&mut rt);
        let shift = PhysicalInput::Key {
            key: PhysicalKeyCode::ShiftLeft,
            mods: Mods::NONE,
            pressed: true,
            repeat: false,
            text: None,
            consumed_mods: Default::default(),
        };
        rt.physical_key_input_with_modifier(shift, None, None, None);
        rt.frame(0.02);
        assert!(rt.state.menu.is_none());
        assert_eq!(rt.state.tab().engine, Firefox);
        assert!(!rt.state.session.can_reopen());
    }

    #[test]
    fn every_tab_shows_its_engine() {
        let mut s = state(4);
        s.tabs[1].engine = Engine::Firefox;
        s.tabs[2].engine = Engine::Firefox;
        for i in [0, 2] {
            s.tabs[i].pinned = true;
        }
        s.group_pinned();
        let mut rt = wide(s);
        for width in [980., 360.] {
            rt.set_viewport((width, 600.), 1.);
            for _ in 0..60 {
                rt.frame(0.02);
            }
            for i in 0..4 {
                let id = rt.state.tabs[i].id;
                if width > 900. {
                    assert!(rt.find(&format!("engine-{id}")).is_some(), "tab {id}");
                } else if rt.find(&format!("tab-{id}")).is_some() {
                    assert!(rt.find(&format!("engine-{id}")).is_some(), "narrow {id}");
                }
            }
        }
        rt.set_viewport((980., 600.), 1.);
        rt.frame(0.);
        assert!(rt.find("engine-badge").is_some());
    }

    #[test]
    fn links_open_beside_their_page_in_the_same_engine() {
        let mut s = state(3);
        let mut tx = Tx::default();
        s.select_tab(1);
        s.tabs[0].engine = Engine::Firefox;
        // Background links queue up in the order they were clicked.
        assert!(s.open_link(1, "https://example.test/a", true, &mut tx));
        assert!(s.open_link(1, "https://example.test/b", true, &mut tx));
        assert_eq!(ids(&s), [1, 4, 5, 2, 3]);
        assert_eq!(s.tab().id, 1);
        assert!(s.tabs[..3].iter().all(|t| t.engine == Engine::Firefox));
        assert!(!s.tabs[1].deferred && !s.tabs[2].deferred);
        assert!(s.open_link(2, "https://example.test/c", false, &mut tx));
        // Tab 2 isn't on screen, so its link can't take over.
        assert_eq!(s.tab().id, 1);
        assert!(s.open_link(1, "https://example.test/d", false, &mut tx));
        assert_eq!(ids(&s), [1, 4, 5, 7, 2, 6, 3]);
        assert_eq!(s.tab().id, 7);
        assert_eq!(s.tab().url, "https://example.test/d");
        for url in [
            "javascript:alert(1)",
            "file:///etc/hosts",
            "about:blank#x",
            "",
        ] {
            assert!(!s.open_link(7, url, false, &mut tx), "{url}");
        }
        assert!(!s.open_link(99, "https://example.test/", false, &mut tx));
        assert_eq!(s.tabs.len(), 7);
    }

    #[test]
    fn page_cursor_shows_only_over_its_page() {
        let mut s = state(2);
        let id = s.tab().id;
        assert!(s.set_pointer(id, Pointer::Hand));
        assert!(!s.set_pointer(id, Pointer::Hand));
        assert!(!s.set_pointer(99, Pointer::Text));
        let mut rt = wide(s);
        let (x, y) = rt.find("page").unwrap();
        rt.pointer_move(x, y);
        assert_eq!(rt.cursor(), rune::Cursor::Pointer);
        rt.pointer_move(x, 5.);
        assert_ne!(rt.cursor(), rune::Cursor::Pointer);
        click(&mut rt, "choose-1");
        rt.pointer_move(x, y);
        assert_eq!(rt.cursor(), rune::Cursor::Default);
    }

    #[test]
    fn dismissed_or_stale_menus_do_nothing() {
        let mut rt = wide(state(3));
        open_menu(&mut rt, 1);
        rt.resolve_popup(None).unwrap();
        open_menu(&mut rt, 1);
        rt.state.close(0, &mut Tx::default());
        rt.resolve_popup(Some("close")).unwrap();
        rt.frame(0.02);
        assert_eq!(ids(&rt.state), [2, 3]);
        assert_eq!(rt.state.tab().id, 3);
    }

    #[test]
    fn duplicate_gets_its_own_id_beside_the_source() {
        let mut s = state(3);
        s.tabs[0].title = "First".into();
        s.tabs[0].muted = true;
        let mut rt = wide(s);
        pick(&mut rt, 1, "duplicate");
        assert_eq!(ids(&rt.state), [1, 4, 2, 3]);
        assert_eq!(rt.state.tab().id, 4);
        assert_eq!(rt.state.tab().url, rt.state.tabs[0].url);
        assert_eq!(rt.state.tab().title, "First");
        assert!(rt.state.tab().muted);
        // The copy of a pinned tab joins the pinned group.
        pick(&mut rt, 3, "pin");
        pick(&mut rt, 3, "duplicate");
        assert_eq!(ids(&rt.state), [3, 5, 1, 4, 2]);
        assert_eq!(rt.state.pinned_count(), 2);
    }

    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    #[test]
    fn opening_in_another_engine_copies_only_the_address() {
        let mut s = state(2);
        s.tabs[0].history.entries[0].y = 120;
        let mut rt = wide(s);
        pick(&mut rt, 1, "other-engine");
        assert_eq!(rt.state.tab().engine, Engine::Firefox);
        assert_eq!(rt.state.tab().url, "https://example.test/1");
        assert_eq!(rt.state.tab().history.current().unwrap().y, 0);
        assert_eq!(rt.state.tabs[0].history.current().unwrap().y, 120);
        pick(&mut rt, 3, "duplicate");
        assert_eq!(rt.state.tab().engine, Engine::Firefox);
        pick(&mut rt, 4, "other-engine");
        assert_eq!(rt.state.tab().engine, Engine::Chromium);
        assert_eq!(rt.state.tab().url, "https://example.test/1");
        assert_eq!(ids(&rt.state), [1, 2, 3, 4, 5]);
    }

    #[test]
    fn unsafe_pages_cannot_be_duplicated() {
        let mut s = state(3);
        s.tabs[0] = Tab::deferred(1, "chrome-extension://abc/dashboard.html".into());
        s.tabs[1].commit("https://example.test/post".into(), 0, 1, true, false);
        let mut rt = wide(s);
        for (id, allowed) in [(1, false), (2, false), (3, true)] {
            open_menu(&mut rt, id);
            assert_eq!(enabled(&rt, "duplicate"), allowed);
            if firefox::AVAILABLE {
                assert_eq!(enabled(&rt, "other-engine"), allowed);
            }
            rt.resolve_popup(None).unwrap();
        }
        rt.state.duplicate_tab(2, &mut Tx::default());
        assert_eq!(rt.state.tabs.len(), 3);
    }

    #[test]
    fn mute_is_per_tab_and_survives_a_new_page() {
        let mut rt = wide(state(2));
        pick(&mut rt, 1, "mute");
        assert!(rt.state.tabs[0].muted && !rt.state.tabs[1].muted);
        assert!(rt.find("muted-1").is_some() && rt.find("muted-2").is_none());
        assert!(rt.state.tabs[0].reopen(9).muted);
        pick(&mut rt, 1, "pin");
        assert!(rt.find("muted-1").is_some());
        pick(&mut rt, 1, "mute");
        assert!(rt.find("muted-1").is_none());
    }

    #[test]
    fn bulk_closes_keep_pinned_tabs_and_do_not_load_neighbors() {
        let mut s = state(5);
        s.toggle_pin(2);
        for tab in &mut s.tabs {
            tab.deferred = tab.id != 5;
        }
        let mut rt = wide(s);
        assert_eq!(ids(&rt.state), [2, 1, 3, 4, 5]);
        pick(&mut rt, 3, "close-right");
        assert_eq!(ids(&rt.state), [2, 1, 3]);
        assert_eq!(rt.state.tab().id, 3);
        open_menu(&mut rt, 3);
        assert!(!enabled(&rt, "close-right") && enabled(&rt, "close-others"));
        rt.resolve_popup(None).unwrap();
        pick(&mut rt, 1, "close-others");
        assert_eq!(ids(&rt.state), [2, 1]);
        assert_eq!(rt.state.tab().id, 1);
        assert!(rt.state.tabs[0].deferred);
        // Reopening walks back through the closed tabs, in their old places.
        let mut tx = Tx::default();
        for _ in 0..3 {
            rt.state.reopen_closed_tab(&mut tx);
        }
        assert_eq!(
            urls(&rt.state),
            [2, 1, 3, 4, 5].map(|n| format!("https://example.test/{n}"))
        );
    }

    #[test]
    fn closing_a_background_range_keeps_the_active_tab() {
        let mut s = state(4);
        s.select(0);
        let mut rt = wide(s);
        pick(&mut rt, 2, "close-right");
        assert_eq!(ids(&rt.state), [1, 2]);
        assert_eq!(rt.state.tab().id, 1);
    }

    #[test]
    fn drag_reorders_within_a_group_and_keeps_the_active_tab() {
        let mut s = state(5);
        s.toggle_pin(1);
        s.toggle_pin(2);
        let mut rt = wide(s);
        let (x, y) = drag(&mut rt, 3, 390.);
        rt.pointer_up(x, y);
        rt.frame(0.02);
        assert_eq!(ids(&rt.state), [1, 2, 4, 5, 3]);
        assert_eq!(rt.state.tab().id, 5);
        // Neither group can cross the boundary.
        let (x, y) = drag(&mut rt, 3, -900.);
        rt.pointer_up(x, y);
        rt.frame(0.02);
        assert_eq!(ids(&rt.state), [1, 2, 3, 4, 5]);
        let (x, y) = drag(&mut rt, 1, 500.);
        rt.pointer_up(x, y);
        rt.frame(0.02);
        assert_eq!(ids(&rt.state), [2, 1, 3, 4, 5]);
        assert_eq!(rt.state.pinned_count(), 2);
        assert_eq!(rt.state.tab().id, 5);
        // An ordinary click still selects.
        click(&mut rt, "choose-4");
        assert_eq!(rt.state.tab().id, 4);
    }

    #[test]
    fn a_cancelled_drag_restores_the_order() {
        let mut rt = wide(state(4));
        drag(&mut rt, 1, 390.);
        assert_eq!(ids(&rt.state), [2, 3, 1, 4]);
        rt.cancel_pointer();
        rt.frame(0.02);
        assert_eq!(ids(&rt.state), [1, 2, 3, 4]);
        assert_eq!(rt.state.tab().id, 4);
    }

    #[test]
    fn dragging_the_active_tab_does_not_scroll_an_overflowing_strip() {
        let mut rt = narrow(state(9));
        let shown = |rt: &rune::Runtime<State>| {
            (1..=9)
                .filter(|id| rt.find(&format!("tab-{id}")).is_some())
                .collect::<Vec<TabId>>()
        };
        assert_eq!(shown(&rt), [7, 8, 9]);
        let (x, y) = drag(&mut rt, 9, -400.);
        rt.pointer_up(x, y);
        rt.frame(0.02);
        assert_eq!(ids(&rt.state), [1, 2, 3, 4, 5, 6, 9, 7, 8]);
        assert_eq!(shown(&rt), [7, 8, 9]);
        assert_eq!(rt.state.tab().id, 9);
    }

    #[test]
    fn strip_always_shows_the_active_tab() {
        for pins in 0..=12 {
            let mut s = state(12);
            for id in 1..=pins {
                s.toggle_pin(id);
            }
            for available in [60., 100., 291., 900., 3000.] {
                for active in 0..12 {
                    s.active = active;
                    let strip = s.strip(available);
                    assert!(strip.pinned.contains(&active) || strip.rest.contains(&active));
                    assert!(strip.pinned.end <= pins as usize);
                    assert!(strip.rest.start >= pins as usize && strip.rest.end <= 12);
                    assert!(strip.width >= MIN_WIDTH && strip.width <= MAX_WIDTH);
                }
            }
        }
    }
}
