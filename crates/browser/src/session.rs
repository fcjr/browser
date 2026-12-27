//! Restore navigation, scroll positions and drafts. Only the main window owns
//! this file. The worker must stop before the profile lock is released.
use super::*;
use browser_protocol::{Document, History, MAX_HISTORY, Visit};
use rune::WindowPlacement;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashSet, VecDeque},
    fs, io,
    io::Write,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Serialize, Deserialize)]
struct Window {
    position: (i32, i32),
    content_size: (u32, u32),
    scale: f64,
    maximized: bool,
    full_screen: bool,
}

impl Window {
    fn placement(self) -> Option<WindowPlacement> {
        let (w, h) = self.content_size;
        if !(0.5..=8.).contains(&self.scale)
            || !(1..=32768).contains(&w)
            || !(1..=32768).contains(&h)
        {
            return None;
        }
        Some(WindowPlacement {
            position: self.position,
            content_size: self.content_size,
            scale: self.scale,
            maximized: self.maximized,
            full_screen: self.full_screen,
            ..Default::default()
        })
    }
}

// Older files have no flags, and older builds ignore them.
#[derive(Clone, Default, Serialize, Deserialize)]
struct Page {
    #[serde(default)]
    engine: Engine,
    #[serde(flatten)]
    history: History,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pinned: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    muted: bool,
}

impl From<History> for Page {
    fn from(history: History) -> Self {
        Self {
            history,
            ..Default::default()
        }
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Tabs {
    #[serde(alias = "urls", deserialize_with = "read_pages")]
    pages: Vec<Page>,
    active: usize,
}

// Version 1 stored each tab as a single URL.
fn read_pages<'de, D: serde::Deserializer<'de>>(input: D) -> Result<Vec<Page>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Saved {
        Url(String),
        Stack(Page),
    }
    Ok(Vec::<Saved>::deserialize(input)?
        .into_iter()
        .map(|page| match page {
            Saved::Url(url) => single(url).into(),
            Saved::Stack(page) => page,
        })
        .collect())
}

fn single(url: String) -> History {
    History {
        entries: vec![Visit {
            url,
            ..Default::default()
        }],
        index: 0,
    }
}

impl Tab {
    fn with_history(id: TabId, history: History) -> Self {
        let url = history.current().map(|v| v.url.clone()).unwrap_or_default();
        let mut tab = Self::deferred(id, url);
        tab.history = history;
        tab.restoring = true;
        tab
    }

    pub(super) fn reopen(&self, id: TabId) -> Self {
        let mut tab = Self::with_history(id, filtered_history(&self.history).unwrap_or_default());
        tab.engine = self.engine;
        tab.pinned = self.pinned;
        tab.muted = self.muted;
        tab
    }

    /// Extension pages and POST results have no address that is safe to reopen.
    pub(super) fn can_duplicate(&self) -> bool {
        self.url.is_empty()
            || filtered_history(&self.history)
                .and_then(|h| h.current().map(|v| !v.url.is_empty()))
                .unwrap_or(false)
    }

    pub(super) fn commit(
        &mut self,
        url: String,
        index: usize,
        total: usize,
        post: bool,
        same_document: bool,
    ) {
        // Chromium owns traversal, replaceState, reload and branch pruning.
        // Empty slots include the uBlock bootstrap and non-replayable POSTs.
        self.url = if url == "about:blank" {
            String::new()
        } else {
            url
        };
        // A freshly created tab may first have an internal extension entry.
        // Its initial URL is only a placeholder until Chromium commits.
        if !self.committed && !self.has_history() {
            self.history.entries.clear();
        }
        self.committed = true;
        let history = &mut self.history;
        let (x, y) = history
            .current()
            .filter(|_| same_document)
            .map_or((0, 0), |v| (v.x, v.y));
        let total = total.clamp(1, MAX_HISTORY);
        let index = index.min(total - 1);
        if history.entries.len() == MAX_HISTORY
            && history.index == MAX_HISTORY - 1
            && index == history.index
            && self.url != history.entries[index].url
        {
            history.entries.remove(0);
        }
        history.entries.resize_with(total, Visit::default);
        history.index = index;
        let visit = &mut history.entries[index];
        if post {
            *visit = Visit::default();
        } else if visit.url != self.url {
            *visit = Visit {
                url: self.url.clone(),
                x,
                y,
                document: Default::default(),
            };
        }
    }

    pub(super) fn save_document(
        &mut self,
        sequence: i32,
        document: Document,
        session: &Session,
        tab_index: usize,
    ) {
        if sequence == 0 || sequence != self.document_sequence {
            return;
        }
        let Some(visit) = self.history.entries.get_mut(self.history.index) else {
            return;
        };
        if visit.url.is_empty() || visit.url != self.url || visit.document == document {
            return;
        }
        if let Some(writer) = &session.writer {
            writer.update(|s| {
                if let Some(Page { history, .. }) = s.current.pages.get_mut(tab_index)
                    && let Some(current) = history.entries.get_mut(history.index)
                    && current.url == visit.url
                {
                    current.document = document.clone();
                }
            });
        }
        visit.document = document;
    }

    pub(super) fn scroll(&mut self, x: i32, y: i32, session: &Session, tab_index: usize) {
        let Some(visit) = self.history.entries.get_mut(self.history.index) else {
            return;
        };
        if visit.url.is_empty() || (visit.x, visit.y) == (x, y) {
            return;
        }
        (visit.x, visit.y) = (x, y);
        // Don't rebuild every tab's history or redraw the chrome on scroll.
        if let Some(writer) = &session.writer {
            writer.update(|s| {
                if let Some(Page { history, .. }) = s.current.pages.get_mut(tab_index)
                    && let Some(current) = history.entries.get_mut(history.index)
                {
                    (current.x, current.y) = (x, y);
                }
            });
        }
    }
}

// Bound the JSON creation command to the 128 KiB IPC line limit. Keep the
// selected page even if its neighbors contain unusually long URLs.
fn filtered_history(history: &History) -> Option<History> {
    let selected = history.current()?;
    let url = eligible(&selected.url)?;
    if url.is_empty() {
        return Some(single(url));
    }
    let mut saved = History::default();
    // Include escaping (a query string may contain literal backslashes).
    let encoded_len = |url: &str| serde_json::to_vec(url).unwrap().len();
    let mut remaining = (112usize * 1024).checked_sub(encoded_len(&url))?;
    for (i, visit) in history.entries.iter().enumerate() {
        if i == history.index {
            saved.index = saved.entries.len();
        } else if visit.url.is_empty()
            || visit.url == "about:blank"
            || saved.entries.len() >= MAX_HISTORY - usize::from(i < history.index)
        {
            continue;
        }
        let Some(url) = eligible(&visit.url) else {
            continue;
        };
        if i != history.index {
            let Some(next) = remaining.checked_sub(encoded_len(&url)) else {
                continue;
            };
            remaining = next;
        }
        saved.entries.push(Visit {
            url,
            x: visit.x,
            y: visit.y,
            document: visit.document.clone().checked().unwrap_or_default(),
        });
    }
    Some(saved)
}

// Never interpret stored data as omnibox input (which can infer a scheme).
pub(super) fn eligible(url: &str) -> Option<String> {
    if url.is_empty() || url == "about:blank" {
        return Some(String::new());
    }
    if url.len() > 65536 || !(url.starts_with("https://") || url.starts_with("http://")) {
        return None;
    }
    destination(url)
}

impl Tabs {
    fn filtered(&self) -> Self {
        let mut saved = Self::default();
        for (i, page) in self.pages.iter().enumerate() {
            if let Some(history) = filtered_history(&page.history) {
                if i <= self.active {
                    saved.active = saved.pages.len();
                }
                saved.pages.push(Page { history, ..*page });
            }
        }
        saved
    }

    fn useful(&self) -> bool {
        self.pages.len() > 1
            || self
                .pages
                .first()
                .and_then(|page| page.history.current())
                .is_some_and(|v| !v.url.is_empty())
    }

    fn append(&mut self, other: Self) {
        self.active = self.pages.len() + other.active;
        self.pages.extend(other.pages);
    }

    pub fn len(&self) -> usize {
        self.pages.len()
    }

    #[cfg(test)]
    fn urls(&self) -> Vec<&str> {
        self.pages
            .iter()
            .map(|p| p.history.current().unwrap().url.as_str())
            .collect()
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Snapshot {
    version: u32,
    clean: bool,
    window: Option<Window>,
    current: Tabs,
    pending: Option<Tabs>,
    // Keep draft files alive for undo without adding closed tabs to session.json.
    #[serde(skip)]
    closed_assets: HashSet<String>,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            version: 2,
            clean: true,
            window: None,
            current: Tabs::default(),
            pending: None,
            closed_assets: HashSet::new(),
        }
    }
}

impl Snapshot {
    fn load(path: &Path) -> io::Result<Self> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => return Err(e),
        };
        let mut saved: Self = serde_json::from_slice(&bytes)?;
        if !matches!(saved.version, 1 | 2) {
            return Err(io::Error::other("unknown session version"));
        }
        for tabs in std::iter::once(&mut saved.current).chain(&mut saved.pending) {
            *tabs = tabs.filtered();
        }
        saved.pending = saved.pending.filter(Tabs::useful);
        if !saved.clean {
            // A second crash while the question is visible must keep both sets.
            let current = std::mem::take(&mut saved.current);
            if current.useful() {
                saved.pending.get_or_insert_default().append(current);
            }
        }
        Ok(saved)
    }

    fn assets(&self) -> HashSet<String> {
        std::iter::once(&self.current)
            .chain(&self.pending)
            .flat_map(|tabs| &tabs.pages)
            .flat_map(|page| &page.history.entries)
            .flat_map(|v| v.document.assets())
            .chain(self.closed_assets.iter().map(String::as_str))
            .filter(|a| browser_protocol::document::asset_name(a))
            .map(str::to_owned)
            .collect()
    }

    fn write(mut self, path: &Path) -> io::Result<()> {
        let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap())?;
        // URL parsing and filtering run here, off the UI thread during browsing.
        // Pending tabs have already passed the same filter at load time.
        self.current = self.current.filtered();
        file.write_all(&serde_json::to_vec(&self)?)?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        Ok(())
    }
}

// Remove a draft only after its replacement checkpoint is durable. While
// Chromium is running, new files may be in transit to the UI. Sweep orphans
// at startup under the profile lock, before the first document is bound.
struct Assets {
    dir: PathBuf,
    previous: HashSet<String>,
}

impl Assets {
    fn open(path: &Path) -> Self {
        use browser_protocol::document::{ASSET_DIRECTORY, asset_name};
        let dir = path.parent().unwrap().join(ASSET_DIRECTORY);
        let mut previous = HashSet::new();
        if dir.symlink_metadata().is_ok_and(|m| m.is_dir())
            && let Ok(entries) = fs::read_dir(&dir)
        {
            for entry in entries.flatten() {
                let name = entry.file_name().to_string_lossy().into_owned();
                if asset_name(&name) {
                    previous.insert(name);
                }
            }
        }
        Self { dir, previous }
    }

    fn checkpoint(&mut self, snapshot: Snapshot, path: &Path) -> io::Result<()> {
        let current = snapshot.assets();
        snapshot.write(path)?;
        if self.dir.symlink_metadata().is_ok_and(|m| m.is_dir()) {
            for name in self.previous.difference(&current) {
                let _ = fs::remove_file(self.dir.join(name));
            }
        }
        self.previous = current;
        Ok(())
    }
}

struct Writer {
    latest: Arc<Mutex<Snapshot>>,
    signal: mpsc::SyncSender<()>,
    worker: thread::JoinHandle<io::Result<()>>,
}

impl Writer {
    fn start(path: PathBuf, initial: Snapshot) -> io::Result<Self> {
        // Mark this run unclean before loading any potentially crashing page.
        let mut assets = Assets::open(&path);
        assets.checkpoint(initial.clone(), &path)?;
        let latest = Arc::new(Mutex::new(initial));
        let pending = latest.clone();
        let (signal, rx) = mpsc::sync_channel(1);
        let worker = thread::Builder::new()
            .name("session".into())
            .spawn(move || {
                while rx.recv().is_ok() {
                    // Bound the delay even during a continuous resize. A disconnected
                    // sender requests an immediate final checkpoint.
                    let deadline = Instant::now() + Duration::from_millis(200);
                    while Instant::now() < deadline {
                        match rx.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                            Ok(()) => (),
                            Err(mpsc::RecvTimeoutError::Timeout) => break,
                            Err(mpsc::RecvTimeoutError::Disconnected) => {
                                return assets.checkpoint(pending.lock().unwrap().clone(), &path);
                            }
                        }
                    }
                    let next = pending.lock().unwrap().clone();
                    if let Err(e) = assets.checkpoint(next, &path) {
                        eprintln!("Could not checkpoint browser session ({e})");
                    }
                }
                Ok(())
            })?;
        Ok(Self {
            latest,
            signal,
            worker,
        })
    }

    fn update(&self, f: impl FnOnce(&mut Snapshot)) {
        f(&mut self.latest.lock().unwrap());
        let _ = self.signal.try_send(());
    }

    fn finish(self, clean: bool) {
        self.update(|snapshot| {
            snapshot.clean = clean;
            snapshot.closed_assets.clear();
        });
        drop(self.signal);
        match self.worker.join() {
            Ok(Ok(())) => (),
            Ok(Err(e)) => eprintln!("Could not save browser session ({e})"),
            Err(_) => eprintln!("Session writer stopped unexpectedly"),
        }
    }
}

const MAX_CLOSED_TABS: usize = 25;

struct ClosedTab {
    engine: Engine,
    position: usize,
    pinned: bool,
    muted: bool,
    history: History,
}

#[derive(Default)]
pub struct Session {
    closed: VecDeque<ClosedTab>,
    path: Option<PathBuf>,
    window: Option<Window>,
    pub pending: Option<Tabs>,
    writer: Option<Writer>,
}

impl Drop for Session {
    fn drop(&mut self) {
        // Dropping State without either native shutdown hook is not a clean quit.
        self.finish(false);
    }
}

impl Session {
    pub(super) fn remember_closed(&mut self, position: usize, tab: &Tab) {
        // Skip blank tabs and the empty placeholders used for POST entries.
        let Some(history) = filtered_history(&tab.history) else {
            return;
        };
        if history.current().is_none_or(|v| v.url.is_empty()) {
            return;
        }
        if self.closed.len() == MAX_CLOSED_TABS {
            self.closed.pop_front();
        }
        self.closed.push_back(ClosedTab {
            position,
            engine: tab.engine,
            pinned: tab.pinned,
            muted: tab.muted,
            history,
        });
    }

    pub(super) fn can_reopen(&self) -> bool {
        !self.closed.is_empty()
    }

    pub(super) fn saving(&self) -> bool {
        self.writer.is_some()
    }

    pub fn placement(&self) -> Option<WindowPlacement> {
        self.window.and_then(Window::placement)
    }

    pub fn moved(&mut self, placement: WindowPlacement) {
        if placement.minimized {
            return;
        }
        let (position, content_size) = placement
            .restore
            .unwrap_or((placement.position, placement.content_size));
        let window = Window {
            position,
            content_size,
            scale: placement.scale,
            maximized: placement.maximized,
            full_screen: placement.full_screen,
        };
        if window.placement().is_some() {
            self.window = Some(window);
            if let Some(writer) = &self.writer {
                writer.update(|s| s.window = Some(window));
            }
        }
    }

    pub fn finish(&mut self, clean: bool) {
        self.closed.clear();
        if let Some(writer) = self.writer.take() {
            writer.finish(clean);
        }
    }
}

impl State {
    pub fn load_session(&mut self, profile: &profile::Profile, options: &profile::Options) {
        let mut saved = Snapshot::default();
        if !options.temporary {
            let path = profile.root.join("session.json");
            match Snapshot::load(&path) {
                Ok(data) => {
                    saved = data;
                    self.session.path = Some(path);
                }
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof
                    ) =>
                {
                    let backup = path.with_extension("corrupt");
                    if !backup.exists() && fs::rename(&path, backup).is_ok() {
                        self.session.path = Some(path);
                        self.error = Some(
                            "Damaged session saved as session.corrupt. Starting fresh.".into(),
                        );
                    } else {
                        self.error = Some("Damaged session. Session saving is disabled.".into());
                    }
                }
                Err(e) => self.error = Some(format!("Session saving is disabled ({e})")),
            }
        }
        self.session.window = saved.window;
        self.session.pending = saved.pending;
        let mut current = saved.current;
        if let Some(url) = &options.url {
            if !current.useful() {
                current.pages.clear();
            }
            current.active = current.pages.len();
            current.pages.push(single(url.clone()).into());
        }
        if current.pages.is_empty() {
            current.pages.push(single(String::new()).into());
        }
        self.tabs.clear();
        self.next = 1;
        self.append_tabs(current);
        if options.url.is_some() {
            // The explicit launch URL is a new navigation, even beside restored tabs.
            self.tabs[self.active].restoring = false;
        }
    }

    fn append_tabs(&mut self, saved: Tabs) {
        self.active = self.tabs.len() + saved.active;
        for page in saved.pages {
            let mut tab = Tab::with_history(self.next, page.history);
            tab.engine = page.engine;
            tab.pinned = page.pinned;
            tab.muted = page.muted;
            self.tabs.push(tab);
            self.next += 1;
        }
        self.group_pinned();
    }

    fn current_tabs(&self) -> Tabs {
        Tabs {
            pages: self
                .tabs
                .iter()
                .map(|t| Page {
                    history: t.history.clone(),
                    engine: t.engine,
                    pinned: t.pinned,
                    muted: t.muted,
                })
                .collect(),
            active: self.active,
        }
    }

    pub fn begin_session(&mut self) {
        if let Some(path) = self.session.path.take() {
            let initial = Snapshot {
                clean: false,
                window: self.session.window,
                current: self.current_tabs(),
                pending: self.session.pending.clone(),
                ..Default::default()
            };
            match Writer::start(path, initial) {
                Ok(writer) => self.session.writer = Some(writer),
                Err(e) => self.error = Some(format!("Session saving is disabled ({e})")),
            }
        }
    }

    pub fn checkpoint(&self) {
        if let Some(writer) = &self.session.writer {
            let current = self.current_tabs();
            let pending = self.session.pending.clone();
            let closed_assets = self
                .session
                .closed
                .iter()
                .flat_map(|tab| &tab.history.entries)
                .flat_map(|visit| visit.document.assets())
                .map(str::to_owned)
                .collect();
            writer.update(|s| {
                s.current = current;
                s.pending = pending;
                s.closed_assets = closed_assets;
            });
        }
    }

    pub(super) fn reopen_closed_tab(&mut self, tx: &mut Tx) {
        let Some(closed) = self.session.closed.pop_back() else {
            return;
        };
        self.menu = None;
        // A fresh ID discards late events from the old page.
        let mut tab = Tab::with_history(self.next, closed.history);
        tab.engine = closed.engine;
        tab.pinned = closed.pinned;
        tab.muted = closed.muted;
        self.next += 1;
        self.insert_tab(closed.position, tab);
        tx.focus("page", false);
    }

    pub fn discard_session(&mut self) {
        self.session.pending = None;
        self.checkpoint();
    }

    pub fn restore_session(&mut self) {
        let Some(saved) = self.session.pending.take() else {
            return;
        };
        self.dismiss_page_info();
        self.dismiss_popup();
        let placeholder = self.tabs.len() == 1
            && self.tab().url.is_empty()
            && self.tab().address.text.is_empty()
            && !self.tab().pinned
            && self.tab().tools.is_none();
        if placeholder {
            self.current(Command::Close);
            self.tabs.clear();
        } else {
            self.show_dock(false);
            self.current(Command::Visible(false));
        }
        self.append_tabs(saved);
        self.checkpoint();
        self.reveal();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{Options, Profile};
    use crate::tests::{click, narrow};

    const ONE: &str = "https://one.test/a?q=1#top";
    const TWO: &str = "http://two.test/b";

    fn launch(root: &Path, args: &[&str]) -> State {
        let options = Options::parse(args.iter().map(|s| s.to_string())).unwrap();
        let profile = Profile::named(root, &options).unwrap();
        let mut s = State::new();
        s.prepare(profile, &options).unwrap();
        s.begin_session();
        s.reveal();
        s
    }

    fn path(s: &State) -> PathBuf {
        s.profile.as_ref().unwrap().root.join("session.json")
    }

    #[test]
    fn mixed_engine_selection_survives_session_restore() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = launch(dir.path(), &[ONE]);
        s.open_in_engine(TWO.into(), Engine::Firefox);
        s.toggle_pin(s.tab().id);
        s.checkpoint();
        s.session.finish(true);
        drop(s);
        let restored = launch(dir.path(), &[]);
        assert_eq!(restored.tab().engine, Engine::Firefox);
        assert_eq!(restored.tab().url, TWO);
        assert!(restored.tab().pinned);
        assert_eq!(restored.tabs[1].engine, Engine::Chromium);
        assert_eq!(restored.tabs[1].url, ONE);
    }

    #[test]
    fn reopen_shortcut_and_menu_restore_tabs_in_reverse_close_order() {
        let mut s = State::new();
        s.tabs[0] = Tab::deferred(1, ONE.into());
        s.open_tab(TWO.into());
        s.open_tab("https://three.test/".into());
        let mut rt = narrow(s);
        rt.set_viewport((980., 600.), 1.);
        rt.frame(0.);
        click(&mut rt, "close-1");
        assert_eq!(rt.state.tab().id, 3);
        click(&mut rt, "page");
        rt.key(KeyEvent {
            key: Key::Command('w'),
            mods: rune::Mods::CMD,
        });
        rt.frame(0.);
        assert_eq!(rt.state.current_tabs().urls(), [TWO]);

        let reopen = KeyEvent {
            key: Key::Command('t'),
            mods: rune::Mods::CMD | rune::Mods::SHIFT,
        };
        click(&mut rt, "address");
        rt.key(reopen.clone());
        rt.frame(0.);
        assert_eq!(rt.state.current_tabs().urls(), [TWO, "https://three.test/"]);
        assert_eq!(rt.state.tab().id, 4);
        click(&mut rt, "menu");
        click(&mut rt, "menu-reopen");
        assert!(rt.state.menu.is_none());
        assert_eq!(
            rt.state.current_tabs().urls(),
            [ONE, TWO, "https://three.test/"]
        );
        assert_eq!(rt.state.active, 0);
        assert_eq!(rt.state.tab().id, 5);
        assert!(!rt.state.session.can_reopen());
        rt.key(reopen);
        rt.frame(0.);
        assert_eq!(rt.state.tabs.len(), 3);
        assert_eq!(rt.state.next, 6);
    }

    #[test]
    fn reopen_keeps_only_recent_safe_entries_and_restores_the_cursor() {
        let mut s = State::new();
        let mut tx = Tx::default();
        for n in 0..=MAX_CLOSED_TABS {
            s.open_tab(format!("https://example.test/{n}"));
            s.close(1, &mut tx);
        }
        assert_eq!(s.session.closed.len(), MAX_CLOSED_TABS);
        assert_eq!(
            s.session.closed[0].history.current().unwrap().url,
            "https://example.test/1"
        );
        s.open_tab(ONE.into());
        let tab = &mut s.tabs[1];
        tab.commit(ONE.into(), 0, 1, false, false);
        tab.scroll(12, 345, &s.session, 1);
        tab.commit("https://one.test/post".into(), 1, 2, true, false);
        tab.commit(TWO.into(), 2, 3, false, false);
        tab.commit(ONE.into(), 0, 3, false, false);
        tab.address = TextEdit::new("unsubmitted");
        s.close(1, &mut tx);
        for url in [
            "about:blank",
            "chrome-extension://id/page",
            "https://user:pass@example.test/",
        ] {
            s.open_tab(url.into());
            s.close(1, &mut tx);
        }
        s.open_tab(ONE.into());
        s.tabs[1].commit("https://one.test/post".into(), 0, 1, true, false);
        s.close(1, &mut tx);
        s.reopen_closed_tab(&mut tx);
        assert_eq!(s.tab().address.text, ONE);
        let history = &s.tab().history;
        assert_eq!(history.index, 0);
        assert_eq!(history.entries.len(), 2);
        assert_eq!(history.entries[1].url, TWO);
        assert_eq!((history.entries[0].x, history.entries[0].y), (12, 345));
    }

    #[test]
    fn closed_tab_assets_survive_checkpoints_but_are_released_on_quit() {
        use browser_protocol::document::{ASSET_DIRECTORY, Field};
        let dir = tempfile::tempdir().unwrap();
        let mut s = launch(dir.path(), &[ONE]);
        let file = path(&s);
        let assets = file.parent().unwrap().join(ASSET_DIRECTORY);
        fs::create_dir_all(&assets).unwrap();
        let name = "upload-123456789012345678901234";
        fs::write(assets.join(name), "contents").unwrap();
        s.open_tab(TWO.into());
        s.tabs[1].history.entries[0].document.fields.push(Field {
            kind: "attachment".into(),
            key: "file".into(),
            value: "draft.txt".into(),
            asset: Some(name.into()),
        });
        let mut tx = Tx::default();
        s.close(1, &mut tx);
        let pending = s
            .session
            .writer
            .as_ref()
            .unwrap()
            .latest
            .lock()
            .unwrap()
            .clone();
        assert!(pending.assets().contains(name));
        let json = serde_json::to_string(&pending).unwrap();
        assert!(!json.contains(TWO) && !json.contains(name));
        s.reopen_closed_tab(&mut tx);
        assert_eq!(
            s.tab().history.current().unwrap().document.assets().next(),
            Some(name)
        );
        s.close(1, &mut tx);
        // Wait for a real checkpoint to track the retained file before shutdown.
        s.open_tab("https://checkpoint.test/".into());
        let deadline = Instant::now() + Duration::from_secs(5);
        while !fs::read_to_string(&file)
            .unwrap()
            .contains("checkpoint.test")
        {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(10));
        }
        assert!(assets.join(name).exists());
        s.session.finish(true);
        assert!(!assets.join(name).exists());
        assert!(!s.session.can_reopen());
        assert!(!fs::read_to_string(file).unwrap().contains(TWO));
    }

    #[test]
    fn clean_exit_restores_selection_order_and_window_and_defers_background_tabs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let mut s = launch(root, &[ONE]);
        s.open_tab("https://closed.test/".into());
        s.open_tab(TWO.into());
        s.close(1, &mut Tx::default());
        s.add(&mut Tx::default());
        s.select(1);
        s.session.moved(WindowPlacement {
            content_size: (1860, 1220),
            position: (-600, 10),
            scale: 2.,
            ..Default::default()
        });
        s.session.moved(WindowPlacement {
            minimized: true,
            ..Default::default()
        });
        s.session.finish(true);
        drop(s);

        let mut s = launch(root, &[]);
        assert!(s.session.pending.is_none());
        assert_eq!(s.current_tabs().urls(), [ONE, TWO, ""]);
        assert_eq!(s.active, 1);
        assert_eq!(s.tab().address.text, TWO);
        assert!(s.tabs[0].deferred && !s.tab().deferred && s.tabs[2].deferred);
        let window = s.session.placement().unwrap();
        assert_eq!(window.content_size, (1860, 1220));
        assert_eq!(window.position, (-600, 10));
        assert_eq!(window.scale, 2.);
        s.select(0);
        assert!(!s.tab().deferred);
        s.session.finish(true);
        drop(s);
        let s = launch(root, &["new.test"]);
        assert_eq!(s.current_tabs().urls(), [ONE, TWO, "", "https://new.test/"]);
        assert_eq!(s.active, 3);
        assert_eq!(
            launch(root, &["--profile", "work"]).current_tabs().urls(),
            [""]
        );
    }

    #[test]
    fn abrupt_exit_recovers_the_background_checkpoint_and_preserves_new_work() {
        // Exit a child with no destructors or Rune close hooks. No crash report
        // and no real browser, profile or foreground window are involved.
        const CHILD: &str = "BROWSER_SESSION_TEST_CHILD";
        if let Some(data) = std::env::var_os(CHILD) {
            let mut s = launch(Path::new(&data), &[ONE]);
            s.open_tab(TWO.into());
            s.select(0);
            let end = Instant::now() + Duration::from_secs(5);
            loop {
                let file: Snapshot = serde_json::from_slice(&fs::read(path(&s)).unwrap()).unwrap();
                if !file.clean && file.current.urls() == [ONE, TWO] && file.current.active == 0 {
                    std::process::exit(17);
                }
                assert!(Instant::now() < end);
                thread::sleep(Duration::from_millis(10));
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "session::tests::abrupt_exit_recovers_the_background_checkpoint_and_preserves_new_work"])
            .env(CHILD, root).status().unwrap();
        assert_eq!(status.code(), Some(17));
        let s = launch(root, &[]);
        assert_eq!(s.current_tabs().urls(), [""]);
        assert_eq!(s.session.pending.as_ref().unwrap().urls(), [ONE, TWO]);
        drop(s);
        let mut rt = narrow(launch(root, &["new.test"]));
        click(&mut rt, "restore-session");
        assert_eq!(
            rt.state.current_tabs().urls(),
            ["https://new.test/", ONE, TWO]
        );
        assert_eq!(rt.state.tab().url, ONE);
        assert!(rt.state.tabs[2].deferred);
        assert!(rt.find("restore-session").is_none());
        rt.state.session.finish(true);
        drop(rt);
        let s = launch(root, &[]);
        assert!(s.session.pending.is_none());
        assert_eq!(s.active, 1);
        assert_eq!(s.tabs.len(), 3);
    }

    #[test]
    fn recovery_replaces_only_an_unused_blank_and_discard_is_durable() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        drop(launch(root, &[ONE]));
        let mut rt = narrow(launch(root, &[]));
        click(&mut rt, "restore-session");
        assert_eq!(rt.state.current_tabs().urls(), [ONE]);
        drop(rt);
        let mut s = launch(root, &[TWO]);
        s.session.finish(true);
        drop(s);
        let mut rt = narrow(launch(root, &[]));
        click(&mut rt, "discard-session");
        assert_eq!(rt.state.current_tabs().urls(), [TWO]);
        rt.state.session.finish(true);
        drop(rt);
        let mut s = launch(root, &[]);
        assert!(s.session.pending.is_none());
        s.close(0, &mut Tx::default());
        s.session.finish(true);
        drop(s);
        assert_eq!(launch(root, &[]).current_tabs().urls(), [""]);
    }

    #[test]
    fn temporary_profiles_skip_session_io_and_transient_data_is_excluded() {
        let options = Options::parse(["--temporary".into(), ONE.into()]).unwrap();
        let mut temp = State::new();
        temp.prepare(Profile::open(&options).unwrap(), &options)
            .unwrap();
        temp.begin_session();
        temp.open_tab(TWO.into());
        temp.session.finish(true);
        assert!(!path(&temp).exists());

        let dir = tempfile::tempdir().unwrap();
        let mut s = launch(dir.path(), &[ONE]);
        s.tabs[0].address = TextEdit::new("draft secret");
        s.tabs[0].title = "private title".into();
        for transient in [
            "chrome-extension://abc/dashboard.html",
            "https://name:pass@host.test/",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "data:text/html,private",
        ] {
            s.open_tab(transient.into());
        }
        s.open_tab(TWO.into());
        s.session.finish(true);
        let file = fs::read_to_string(path(&s)).unwrap();
        for value in [
            "private",
            "draft",
            "extension",
            "name",
            "pass",
            "javascript",
        ] {
            assert!(!file.contains(value));
        }
        drop(s);
        let s = launch(dir.path(), &[]);
        assert_eq!(s.current_tabs().urls(), [ONE, TWO]);
        assert_eq!(s.active, 1);
    }

    #[test]
    fn draft_cleanup_respects_pending_recovery_and_file_names() {
        use browser_protocol::document::{ASSET_DIRECTORY, Field};
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join(ASSET_DIRECTORY);
        fs::create_dir(&dir).unwrap();
        let file = root.path().join("session.json");
        let name = "upload-123456789012345678901234";
        let orphan = "image-123456789012345678901234";
        for path in [name, orphan, "unrelated"] {
            fs::write(dir.join(path), "data").unwrap();
        }
        let mut history = single(ONE.into());
        history.entries[0].document.fields.push(Field {
            kind: "attachment".into(),
            key: "file".into(),
            value: "draft.txt".into(),
            asset: Some(name.into()),
        });
        let initial = Snapshot {
            pending: Some(Tabs {
                pages: vec![history.into()],
                active: 0,
            }),
            ..Default::default()
        };
        let writer = Writer::start(file.clone(), initial).unwrap();
        assert!(dir.join(name).exists());
        assert!(!dir.join(orphan).exists());
        writer.update(|s| s.pending = None);
        writer.finish(true);
        assert!(!dir.join(name).exists());
        assert!(dir.join("unrelated").exists());
    }

    #[test]
    fn damaged_or_untrusted_session_cannot_start_an_unsafe_page() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let file = path(&launch(root, &[]));
        fs::write(&file, b"{").unwrap();
        let mut s = launch(root, &[]);
        assert!(s.error.is_some());
        assert_eq!(fs::read(file.with_extension("corrupt")).unwrap(), b"{");
        assert_eq!(s.current_tabs().urls(), [""]);
        s.session.finish(true);
        drop(s);
        let mut saved = Snapshot::default();
        saved.current.pages = ["javascript:bad()", ONE, "relative", TWO]
            .map(|url| single(url.into()).into())
            .into();
        saved.current.active = usize::MAX;
        fs::write(&file, serde_json::to_vec(&saved).unwrap()).unwrap();
        let s = launch(root, &[]);
        assert_eq!(s.current_tabs().urls(), [ONE, TWO]);
        assert_eq!(s.active, 1);
        drop(s);
        saved.version = 99;
        saved.write(&file).unwrap();
        let before = fs::read(&file).unwrap();
        drop(launch(root, &[]));
        assert_eq!(fs::read(&file).unwrap(), before);
    }

    #[test]
    fn old_url_only_sessions_upgrade_without_losing_tabs() {
        let dir = tempfile::tempdir().unwrap();
        let file = path(&launch(dir.path(), &[]));
        fs::write(
            &file,
            serde_json::to_vec(&serde_json::json!({
                "version": 1, "clean": true, "current": {"urls": [ONE,TWO], "active": 1}
            }))
            .unwrap(),
        )
        .unwrap();
        let mut s = launch(dir.path(), &[]);
        assert_eq!(s.current_tabs().urls(), [ONE, TWO]);
        assert_eq!(s.tab().url, TWO);
        s.session.finish(true);
        let saved = Snapshot::load(&file).unwrap();
        assert_eq!(saved.version, 2);
        assert_eq!(saved.current.urls(), [ONE, TWO]);
    }

    #[test]
    fn pins_mutes_and_moves_survive_restarts_and_reopening() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = launch(dir.path(), &[ONE]);
        s.open_tab(TWO.into());
        s.open_tab("https://three.test/".into());
        s.toggle_pin(3);
        s.toggle_mute(2);
        // Later updates name pages by index and must reach the moved tab.
        s.tabs[0].scroll(0, 77, &s.session, 0);
        s.close(0, &mut Tx::default());
        s.reopen_closed_tab(&mut Tx::default());
        assert!(s.tab().pinned);
        s.select(2);
        s.session.finish(true);
        drop(s);
        let s = launch(dir.path(), &[]);
        assert_eq!(s.current_tabs().urls(), ["https://three.test/", ONE, TWO]);
        assert_eq!(s.active, 2);
        assert_eq!(
            s.tabs
                .iter()
                .map(|t| (t.pinned, t.muted))
                .collect::<Vec<_>>(),
            [(true, false), (false, false), (false, true)]
        );
        assert_eq!(s.tabs[0].history.current().unwrap().y, 77);
        drop(s);
        // Recovered pins join the pinned group ahead of the new window's tabs.
        let mut s = launch(dir.path(), &["new.test"]);
        s.restore_session();
        assert_eq!(
            s.current_tabs().urls(),
            ["https://three.test/", "https://new.test/", ONE, TWO]
        );
        assert_eq!(s.tab().url, TWO);
        assert_eq!(s.pinned_count(), 1);
    }

    #[test]
    fn restore_remaps_the_cursor_and_never_replays_post_or_extension_entries() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = launch(dir.path(), &[ONE]);
        let tab = &mut s.tabs[0];
        tab.commit(ONE.into(), 1, 2, false, false);
        tab.scroll(0, 321, &s.session, 0);
        tab.commit("https://one.test/submit".into(), 2, 3, true, false);
        tab.commit(
            "chrome-extension://abc/dashboard.html".into(),
            3,
            4,
            false,
            false,
        );
        tab.commit(TWO.into(), 4, 5, false, false);
        tab.scroll(54, 789, &s.session, 0);
        tab.commit(ONE.into(), 1, 5, false, false);
        s.checkpoint();
        s.session.finish(true);
        let json = fs::read_to_string(path(&s)).unwrap();
        assert!(!json.contains("submit") && !json.contains("dashboard"));
        drop(s);
        let s = launch(dir.path(), &[]);
        let h = &s.tab().history;
        assert_eq!(h.index, 0);
        assert_eq!(h.entries.len(), 2);
        assert_eq!(h.entries[0].y, 321);
        assert_eq!((h.entries[1].x, h.entries[1].y), (54, 789));
    }

    #[test]
    fn push_replace_reload_and_branching_use_native_indices() {
        let mut tab = Tab::new(1);
        tab.commit(ONE.into(), 0, 1, false, false);
        tab.scroll(23, 456, &Session::default(), 0);
        tab.commit("https://one.test/b".into(), 1, 2, false, true);
        tab.commit("https://one.test/c".into(), 1, 2, false, true);
        assert_eq!(tab.history.entries.len(), 2);
        assert_eq!(tab.history.entries[1].y, 456);
        tab.commit(ONE.into(), 0, 2, false, true);
        tab.commit(TWO.into(), 1, 2, false, false);
        tab.commit(TWO.into(), 1, 2, false, false);
        assert_eq!(tab.history.entries.len(), 2);
        assert_eq!(tab.history.entries[1].url, TWO);
        assert_eq!(tab.history.entries[1].y, 0);
        assert_eq!(tab.history.entries[0].x, 23);
    }

    #[test]
    fn a_long_history_still_fits_one_command_and_retains_the_selected_entry() {
        let mut tab = Tab::new(1);
        for i in 0..MAX_HISTORY + 2 {
            let count = (i + 1).min(MAX_HISTORY);
            tab.commit(
                format!("https://one.test/{i}?{}", "\\".repeat(2200)),
                count - 1,
                count,
                false,
                false,
            );
        }
        assert!(
            tab.history.entries[0]
                .url
                .starts_with("https://one.test/2?")
        );
        let saved = filtered_history(&tab.history).unwrap();
        assert_eq!(saved.current().unwrap().url, tab.url);
        assert!(saved.entries.len() < MAX_HISTORY);
        let mut bytes = Vec::new();
        browser_protocol::write(
            &mut bytes,
            1,
            Command::Restore {
                history: saved,
                layer: false,
                viewport: (640, 480, 2.),
            },
            &[],
        )
        .unwrap();
        browser_protocol::read::<Command>(&mut bytes.as_slice()).unwrap();
    }

    #[test]
    fn drafts_follow_their_entry_and_ignore_late_messages() {
        use browser_protocol::document::Field;
        let dir = tempfile::tempdir().unwrap();
        let mut s = launch(dir.path(), &[ONE]);
        let draft = Document {
            fields: vec![Field {
                asset: None,
                key: "note".into(),
                kind: "textarea".into(),
                value: "hello".into(),
            }],
            ..Default::default()
        };
        let tab = &mut s.tabs[0];
        tab.commit(ONE.into(), 0, 1, false, false);
        tab.document_sequence = 1;
        tab.save_document(1, draft.clone(), &s.session, 0);
        assert!(tab.has_history());
        drop(s);

        let mut s = launch(dir.path(), &[]);
        s.restore_session();
        let tab = &mut s.tabs[0];
        tab.commit(ONE.into(), 0, 1, false, false);
        assert_eq!(tab.history.current().unwrap().document, draft);
        assert_eq!(tab.reopen(42).history.current().unwrap().document, draft);
        tab.commit(TWO.into(), 1, 2, false, false);
        tab.document_sequence = 2;
        tab.save_document(1, draft.clone(), &s.session, 0);
        assert!(tab.history.current().unwrap().document.empty());
        tab.commit(ONE.into(), 0, 2, false, false);
        assert_eq!(tab.history.current().unwrap().document, draft);
        tab.commit(TWO.into(), 0, 2, false, false);
        assert!(tab.history.current().unwrap().document.empty());
        tab.commit(ONE.into(), 0, 2, true, false);
        tab.save_document(2, draft, &s.session, 0);
        assert!(tab.history.current().unwrap().document.empty());
    }

    #[test]
    fn scroll_only_checkpoints_survive_a_crash_and_lazy_tab_selection() {
        let dir = tempfile::tempdir().unwrap();
        let mut s = launch(dir.path(), &[ONE]);
        s.open_tab(TWO.into());
        s.tabs[0].scroll(12, 600, &s.session, 0);
        s.tabs[1].scroll(42, 800, &s.session, 1);
        drop(s);
        let mut s = launch(dir.path(), &[]);
        s.restore_session();
        assert!(s.tabs[0].deferred);
        assert_eq!(s.tab().history.current().unwrap().y, 800);
        s.select(0);
        let entry = s.tab().history.current().unwrap();
        assert_eq!((entry.x, entry.y), (12, 600));
        let reopened = s.tab().reopen(42);
        assert_eq!(reopened.history.current().unwrap().y, 600);
    }

    #[test]
    fn renderer_retry_replaces_only_the_affected_tab() {
        let mut s = State::new();
        s.open_tab(ONE.into());
        s.open_tab(TWO.into());
        s.tabs[2].crashed = true;
        let mut rt = narrow(s);
        click(&mut rt, "reload-page");
        assert_eq!(rt.state.tab().id, 4);
        assert_eq!(rt.state.tab().url, TWO);
        assert_eq!(rt.state.tabs[1].id, 2);
        assert!(rt.find("reload-page").is_none());
    }
}
