//! Window shortcuts run before the focused control consumes Tab or edits text.
//! The app-level handler also covers windows with no focused control.
use super::*;
use browser_protocol::ToolsAction;
use rune::{KeyPlatform::Mac, Keybind};
use std::sync::LazyLock;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    Tools,
    Picker,
    Console,
    Dock,
    New,
    Private,
    Reopen,
    Close,
    Address,
    BrowsingHistory,
    Find,
    FindNext,
    Downloads,
    FindPrevious,
    Bookmark,
    Settings,
    BookmarksBar,
    Next,
    Previous,
    Tab(usize),
    Back,
    Forward,
    Reload,
    HardReload,
    ZoomIn,
    ZoomOut,
    ZoomReset,
}

use Shortcut::*;

static BINDINGS: LazyLock<Vec<(Shortcut, Keybind)>> = LazyLock::new(|| {
    let mut keys = vec![
        (
            Tools,
            Keybind::new("ctrl+shift+i, f12").on(Mac, "mod+alt+i, f12, mod+shift+i"),
        ),
        (
            Picker,
            Keybind::new("mod+shift+c").on(Mac, "mod+shift+c, mod+alt+c"),
        ),
        (Console, Keybind::new("mod+shift+j").on(Mac, "mod+alt+j")),
        (Dock, Keybind::new("mod+shift+d")),
        (New, Keybind::new("mod+t")),
        (Private, Keybind::new("mod+shift+n")),
        (Reopen, Keybind::new("mod+shift+t")),
        (Close, Keybind::new("mod+w")),
        (Find, Keybind::new("mod+f")),
        (FindNext, Keybind::new("mod+g, f3")),
        (Downloads, Keybind::new("mod+j").on(Mac, "mod+shift+j")),
        (FindPrevious, Keybind::new("mod+shift+g, shift+f3")),
        (BrowsingHistory, Keybind::new("mod+h").on(Mac, "mod+y")),
        (Address, Keybind::new("mod+l, f6")),
        (Bookmark, Keybind::new("mod+d")),
        (Settings, Keybind::new("mod+,")),
        (BookmarksBar, Keybind::new("mod+shift+b")),
        (Next, Keybind::new("ctrl+tab, ctrl+pagedown, mod+shift+]")),
        (
            Previous,
            Keybind::new("ctrl+shift+tab, ctrl+pageup, mod+shift+["),
        ),
        (Back, Keybind::new("alt+left").on(Mac, "mod+[")),
        (Forward, Keybind::new("alt+right").on(Mac, "mod+]")),
        (Reload, Keybind::new("mod+r, f5")),
        (HardReload, Keybind::new("mod+shift+r, shift+f5, ctrl+f5")),
        (ZoomIn, Keybind::new("mod+=, mod+plus, mod+shift+=")),
        (ZoomOut, Keybind::new("mod+-")),
        (ZoomReset, Keybind::new("mod+0")),
    ];
    keys.extend((1..=9).map(|n| (Tab(n), Keybind::new(&format!("mod+{n}")))));
    keys
});

impl Shortcut {
    pub fn label(self) -> String {
        BINDINGS
            .iter()
            .find(|(id, _)| *id == self)
            .unwrap()
            .1
            .label()
    }
}

fn binding(key: &KeyEvent, tx: &Tx) -> Option<Shortcut> {
    if !key.mods.cmd && !key.mods.ctrl && !key.mods.alt && !matches!(key.key, Key::Function(_)) {
        return None;
    }
    BINDINGS
        .iter()
        .find(|(_, keys)| keys.matches_tx(key, tx))
        .map(|(id, _)| *id)
}

pub fn shortcuts(s: &mut State, key: &KeyEvent, tx: &mut Tx) -> bool {
    match key.key {
        Key::Escape if s.popup_open().is_some() => s.dismiss_popup(),
        Key::Escape
            if s.tab().permission.is_some()
                && s.menu.is_none()
                && s.suggestions.items.is_empty() =>
        {
            let token = s.tab().permission.as_ref().unwrap().token;
            s.answer_permission(s.tab().id, token, None);
        }
        Key::Escape if s.tab().find.open => s.close_find(tx),
        Key::Escape if s.tab().loading => s.stop_loading(),
        _ => return preview(s, key, tx),
    }
    true
}

/// How long to hold the plus button or ⌘T to choose an engine.
pub const HOLD: Duration = Duration::from_millis(400);

fn highlight(s: &mut State, engine: Engine, tx: &mut Tx) {
    s.menu = Some(Menu::NewTab(Some(engine)));
    tx.focus(format!("new-{}", engine.name()), false);
}

/// Holding ⌘T works like ⌘Tab. Tap T to change the engine and let go to use it.
fn choose_engine(s: &mut State, engine: Engine, key: &KeyEvent, tx: &mut Tx) -> bool {
    match key.key {
        Key::Modifier { .. } if key.mods.cmd => {}
        Key::Modifier { pressed: false, .. } | Key::Enter => s.switch_new_tab(engine, tx),
        Key::Escape => {
            s.menu = None;
            tx.focus("address", true);
        }
        _ if tx.key_repeat() => {}
        Key::Up | Key::Down | Key::Left | Key::Right => {
            highlight(s, engine.other(), tx);
        }
        _ if binding(key, tx) == Some(New) => {
            highlight(s, engine.other(), tx);
        }
        _ => {
            s.menu = None;
            return false;
        }
    }
    true
}

pub fn preview(s: &mut State, key: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(Menu::NewTab(Some(engine))) = s.menu
        && choose_engine(s, engine, key, tx)
    {
        return true;
    }
    let Some(action) = binding(key, tx) else {
        return false;
    };
    if action != New {
        s.new_tab_pressed = None;
    } else if !tx.key_repeat() {
        s.new_tab_pressed = firefox::AVAILABLE.then(Instant::now);
    } else if s.new_tab_pressed.is_some_and(|at| at.elapsed() >= HOLD) {
        s.new_tab_pressed = None;
        highlight(s, s.tab().engine.other(), tx);
        return true;
    }
    if action == Dock && s.tab().tools.is_none() {
        return false;
    }
    if tx.key_repeat()
        && !matches!(
            action,
            Next | Previous | FindNext | FindPrevious | ZoomIn | ZoomOut
        )
    {
        return true;
    }
    s.menu = None;
    match action {
        Tools => s.toggle_tools(tx),
        Picker => s.open_tool(ToolsAction::Picker, tx),
        Console => s.open_tool(ToolsAction::Console, tx),
        Dock => s.toggle_dock(tx),
        New => s.add(tx),
        Private => s.open_private(),
        Reopen => s.reopen_closed_tab(tx),
        Close => s.close(s.active, tx),
        Bookmark => s.toggle_bookmark(),
        Settings => s.open_settings(tx),
        BookmarksBar => s.toggle_bookmarks_bar(),
        Find => s.open_find(tx),
        FindNext | FindPrevious => s.step_find(action == FindNext, tx),
        BrowsingHistory => s.open_history(tx),
        Downloads => s.open_downloads(),
        Address => {
            s.suggestions = Default::default();
            let edit = &mut s.tabs[s.active].address;
            edit.set_selection(0, edit.text.len());
            tx.focus("address", true);
        }
        Next | Previous | Tab(_) => {
            let count = s.tabs.len();
            let index = match action {
                Next => (s.active + 1) % count,
                Previous => (s.active + count - 1) % count,
                Tab(9) => count - 1,
                Tab(n) => n - 1,
                _ => unreachable!(),
            };
            if index < count && index != s.active {
                s.select(index);
                tx.focus("page", false);
            }
        }
        Back => s.current(Command::Back),
        Forward => s.current(Command::Forward),
        HardReload if !s.tab().crashed => s.current(Command::ReloadIgnoreCache),
        Reload | HardReload => s.reload_page(),
        ZoomIn => s.current(Command::ZoomIn),
        ZoomOut => s.current(Command::ZoomOut),
        ZoomReset => s.current(Command::ZoomReset),
    }
    true
}

pub fn detached(s: &mut State, key: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(action) = binding(key, tx) else {
        return false;
    };
    let Some(index) = s.detached_index(tx.window_key()) else {
        return false;
    };
    let tools = s.tabs[index].tools.as_ref().unwrap().id;
    match action {
        Close | Tools => tx.close_window(),
        Dock => s.dock_tools(tx),
        Picker | Console => {
            if !tx.key_repeat() {
                let panel = if action == Picker {
                    ToolsAction::Picker
                } else {
                    ToolsAction::Console
                };
                s.send(tools, Command::DevTools(panel));
                tx.focus(format!("inspector-{tools}"), false);
            }
        }
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::{KeyPlatform, Mods};

    #[test]
    fn reserved_chords_do_not_steal_copy_or_shifted_browser_actions() {
        let matches = |platform, key, mods| {
            let event = KeyEvent {
                key: Key::Command(key),
                mods,
            };
            BINDINGS
                .iter()
                .filter(|(_, binding)| binding.matches_on(&event, platform))
                .map(|(action, _)| *action)
                .collect::<Vec<_>>()
        };
        for platform in [Mac, KeyPlatform::Linux, KeyPlatform::Windows] {
            let primary = Mods::CMD;
            let devtools = primary
                | if platform == Mac {
                    Mods::ALT
                } else {
                    Mods::SHIFT
                };
            assert!(matches(platform, 'c', primary).is_empty());
            let history = if platform == Mac { 'y' } else { 'h' };
            assert!(matches(platform, history, primary) == [BrowsingHistory]);
            assert!(matches(platform, 'f', primary) == [Find]);
            assert!(matches(platform, 'g', primary) == [FindNext]);
            let shift = if platform == Mac {
                Mods::SHIFT
            } else {
                Mods::NONE
            };
            assert!(matches(platform, 'j', primary | shift) == [Downloads]);
            assert!(matches(platform, 'g', primary | Mods::SHIFT) == [FindPrevious]);
            assert!(matches(platform, 'n', primary | Mods::SHIFT) == [Private]);
            assert!(matches(platform, 't', primary) == [New]);
            assert!(matches(platform, 't', primary | Mods::SHIFT) == [Reopen]);
            assert!(matches(platform, 'i', devtools) == [Tools]);
            assert!(matches(platform, 'j', devtools) == [Console]);
            assert!(matches(platform, 'c', primary | Mods::SHIFT) == [Picker]);
            assert!(matches(platform, 'd', primary | Mods::SHIFT) == [Dock]);
            assert!(matches(platform, 'r', primary | Mods::SHIFT) == [HardReload]);
            assert!(matches(platform, '0', primary) == [ZoomReset]);
            assert!(matches(platform, '+', primary | Mods::SHIFT) == [ZoomIn]);
        }
    }
}
