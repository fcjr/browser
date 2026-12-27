mod certificates;
mod devtools;
mod downloads;
mod extensions;
mod find;
mod firefox;
use firefox::Engine;
mod history;
mod host;
mod icons;
mod keys;
mod omnibox;
use keys::shortcuts;
#[cfg(target_os = "macos")]
mod mac;
mod permissions;
mod private;
mod profile;
mod session;
mod settings;
mod site_data;
mod tabs;
mod view;

use browser_protocol::{Command, Event, History, Pointer, Press, TabId, Visit};
use host::Host;
use rune::{AppSpec, Key, KeyEvent, NativeSurface, TextEdit, Tx};
use std::collections::HashMap;
use std::sync::mpsc::TryRecvError;
use std::time::{Duration, Instant};

struct Tab {
    engine: Engine,
    id: TabId,
    title: String,
    address: TextEdit,
    find: find::Find,
    permission: Option<browser_protocol::PermissionPrompt>,
    url: String,
    history: History,
    committed: bool,
    visit_id: Option<i64>,
    restoring: bool,
    document_sequence: i32,
    attachments: Vec<browser_protocol::Attachment>,
    deferred: bool,
    pinned: bool,
    muted: bool,
    crashed: bool,
    loading: bool,
    spinner_until: Option<Instant>,
    favicon: Option<rune::Pixels>,
    surface: NativeSurface,
    #[cfg(target_os = "macos")]
    page_view: Option<rune::NativeView>,
    /// Extension buttons, as they apply to this page.
    actions: HashMap<String, extensions::Action>,
    tools: Option<devtools::Inspector>,
    /// The shape that the page wants under the mouse.
    pointer: Pointer,
    /// The tab whose link opened this one.
    opener: Option<TabId>,
}

impl Tab {
    fn deferred(id: TabId, url: String) -> Self {
        let mut tab = Self::new(id);
        tab.deferred = true;
        tab.history.entries.push(Visit {
            url: url.clone(),
            ..Default::default()
        });
        if !url.is_empty() && url != "about:blank" {
            tab.title = url::Url::parse(&url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_owned))
                .unwrap_or_else(|| "New tab".into());
            tab.address = TextEdit::new(url.clone());
            tab.url = url;
        }
        tab
    }

    fn set_loading(&mut self, loading: bool, tx: &mut Tx) {
        self.loading = loading;
        // A cached reload can begin and finish in one UI frame. Keep
        // the spinner visible briefly, but only offer Stop while busy.
        if loading {
            let minimum = Duration::from_millis(240);
            self.spinner_until = Some(Instant::now() + minimum);
            tx.wake_after(minimum);
        }
    }

    fn has_history(&self) -> bool {
        self.history.entries.len() > 1
            || self
                .history
                .current()
                .is_some_and(|v| v.x != 0 || v.y != 0 || !v.document.empty())
    }

    fn new(id: TabId) -> Self {
        let surface = NativeSurface::new();
        #[cfg(debug_assertions)]
        if std::env::var("BROWSER_RENDER_TRACE").as_deref() == Ok("1") {
            host::trace_frames(id, &surface);
        }
        Self {
            id,
            engine: Engine::Chromium,
            title: "New tab".into(),
            address: TextEdit::new(""),
            find: Default::default(),
            permission: None,
            url: String::new(),
            history: History::default(),
            committed: false,
            visit_id: None,
            restoring: false,
            document_sequence: 0,
            attachments: Vec::new(),
            deferred: false,
            pinned: false,
            muted: false,
            crashed: false,
            loading: false,
            spinner_until: None,
            favicon: None,
            surface,
            #[cfg(target_os = "macos")]
            page_view: None,
            actions: HashMap::new(),
            tools: None,
            pointer: Pointer::default(),
            opener: None,
        }
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct Bookmark {
    title: String,
    url: String,
    #[serde(skip)]
    favicon: Option<rune::Pixels>,
}

enum Menu {
    Tabs(&'static str),
    Bookmarks(&'static str),
    Page(Box<certificates::PageInfo>),
    /// Holds the highlighted engine while ⌘T is held down.
    NewTab(Option<Engine>),
    Browser,
    History,
    Downloads,
    Settings,
    /// The button that the panel hangs from.
    Extensions(&'static str),
}

struct State {
    wheel: view::WheelRemainder,
    menu: Option<Menu>,
    new_tab_pressed: Option<Instant>,
    certificate_request: u64,
    extensions: extensions::store::Extensions,
    popup: Option<extensions::Popup>,
    /// The tab whose page Firefox covers with a popup, and its extension.
    native_popup: Option<(TabId, String)>,
    bookmarks: Vec<Bookmark>,
    show_bookmarks: bool,
    settings: settings::Settings,
    tabs: Vec<Tab>,
    active: usize,
    /// Leftmost unpinned tab when the strip overflows.
    first_visible: usize,
    next: TabId,
    viewport: (i32, i32, f32),
    page_origin: (f32, f32),
    screen_origin: [i32; 2],
    dock_height: Option<f32>,
    host: Option<Host>,
    firefox: Option<firefox::Firefox>,
    site_data: Option<site_data::SiteData>,
    downloads: downloads::Downloads,
    wake: Option<rune::Waker>,
    session: session::Session,
    visits: history::Log,
    history_panel: history::Panel,
    suggestions: omnibox::Suggestions,
    private_key: Option<String>,
    profile: Option<profile::Profile>,
    error: Option<String>,
}

fn destination(text: &str) -> Option<String> {
    let value = text.trim();
    if value.is_empty() {
        return None;
    }
    if value == "about:blank" {
        return Some(value.into());
    }
    let candidate = if value.contains("://") {
        value.to_owned()
    } else {
        format!("https://{value}")
    };
    let url = url::Url::parse(&candidate).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none())
    .then(|| url.to_string())
}

impl State {
    fn new() -> Self {
        Self {
            wheel: Default::default(),
            menu: None,
            new_tab_pressed: None,
            certificate_request: 0,
            extensions: Default::default(),
            popup: None,
            native_popup: None,
            bookmarks: Vec::new(),
            show_bookmarks: true,
            settings: Default::default(),
            tabs: vec![Tab::new(1)],
            active: 0,
            first_visible: 0,
            next: 2,
            viewport: (960, 640, 1.),
            page_origin: (0., 0.),
            screen_origin: [0, 0],
            dock_height: None,
            host: None,
            firefox: None,
            site_data: None,
            downloads: Default::default(),
            wake: None,
            session: Default::default(),
            visits: Default::default(),
            history_panel: Default::default(),
            suggestions: Default::default(),
            private_key: None,
            profile: None,
            error: None,
        }
    }
    fn tab(&self) -> &Tab {
        &self.tabs[self.active]
    }
    fn send(&mut self, id: TabId, action: Command) {
        // Pointer and keyboard events almost always target the current tab.
        let target = if self.tab().id == id {
            Some(self.active)
        } else {
            self.tabs.iter().position(|t| t.id == id)
        };
        if let Some(index) = target
            && self.tabs[index].engine == Engine::Firefox
        {
            self.send_firefox(index, action);
            return;
        }
        let Some(host) = self.host.as_mut().filter(|h| h.events.is_some()) else {
            return;
        };
        let action = if let Command::Create(url) = action {
            let tab = self
                .tabs
                .iter()
                .find(|tab| tab.id == id)
                .expect("register the tab before creating its page");
            host.attach(id, &tab.surface);
            #[cfg(target_os = "macos")]
            let layer = self.tabs[self.active].id == id && mac::can_host_layer();
            #[cfg(not(target_os = "macos"))]
            let layer = false;
            if tab.has_history() {
                Command::Restore {
                    history: tab.history.navigation_only(),
                    viewport: self.viewport,
                    layer,
                }
            } else {
                #[cfg(target_os = "macos")]
                if layer {
                    Command::CreateLayer(url)
                } else {
                    Command::Create(url)
                }
                #[cfg(not(target_os = "macos"))]
                Command::Create(url)
            }
        } else {
            action
        };
        if let Err(e) = host.send(id, action) {
            self.error = Some(e.to_string())
        }
    }
    fn current(&mut self, action: Command) {
        self.send(self.tab().id, action)
    }
    fn attachment_choice(&mut self, allow: bool) {
        if let Some(request) = self.tabs[self.active].attachments.pop() {
            self.current(Command::AttachmentChoice(request, allow));
        }
    }

    fn select(&mut self, i: usize) {
        if i == self.active || i >= self.tabs.len() {
            return;
        }
        self.dismiss_page_info();
        self.dismiss_popup();
        self.show_dock(false);
        self.current(Command::Visible(false));
        self.suggestions = Default::default();
        self.active = i;
        self.reveal();
        self.checkpoint();
    }
    fn reveal(&mut self) {
        let id = self.tab().id;
        if self.tab().deferred {
            let url = if self.tab().url.is_empty() {
                "about:blank"
            } else {
                &self.tab().url
            };
            self.current(Command::Create(url.to_owned()));
            self.tabs[self.active].deferred = false;
            if self.tab().muted {
                self.current(Command::SetMuted(true));
            }
        }
        if self.tab().engine == Engine::Firefox {
            let (w, h, scale) = self.viewport;
            self.current(Command::Resize(w, h, scale, self.screen_origin));
        } else if let Some(host) = self.host.as_mut().filter(|h| h.events.is_some())
            && let Err(e) = host.layout(id, self.viewport, Some(self.screen_origin))
        {
            self.error = Some(e.to_string());
        }
        self.current(Command::Visible(true));
        self.show_dock(true);
    }
    fn add(&mut self, tx: &mut Tx) {
        self.add_in(self.tab().engine, tx);
    }
    fn open_tab(&mut self, url: String) {
        self.open_in_engine(url, Engine::Chromium);
    }
    fn close(&mut self, i: usize, tx: &mut Tx) {
        if self.tabs.len() == 1 {
            // Explicitly closing the last tab differs from quitting the app.
            self.tabs[0].url.clear();
            self.tabs[0].history = History::default();
            self.checkpoint();
            self.session.finish(true);
            tx.close_window();
            return;
        }
        self.dismiss_popup();
        self.dismiss_page_info();
        self.close_tools(i);
        if i == self.active {
            self.suggestions = Default::default();
        }
        if !self.tabs[i].deferred {
            self.send(self.tabs[i].id, Command::Close);
        }
        let closing = self.tabs.remove(i);
        self.session.remember_closed(i, &closing);
        if i < self.active {
            self.active -= 1
        } else if i == self.active {
            self.active = i.min(self.tabs.len() - 1);
            self.reveal();
        }
        self.checkpoint();
    }
    fn bookmark_index(&self) -> Option<usize> {
        self.bookmarks.iter().position(|b| b.url == self.tab().url)
    }
    fn toggle_bookmark(&mut self) {
        let tab = self.tab();
        if let Some(i) = self.bookmark_index() {
            self.bookmarks.remove(i);
        } else if tab.url.starts_with("https://") || tab.url.starts_with("http://") {
            self.bookmarks.push(Bookmark {
                title: tab.title.clone(),
                url: tab.url.clone(),
                favicon: tab.favicon.clone(),
            });
        }
        self.save_preferences();
    }
    fn toggle_bookmarks_bar(&mut self) {
        self.show_bookmarks = !self.show_bookmarks;
        self.save_preferences();
    }
    fn save_preferences(&mut self) {
        if self.is_private() {
            return;
        }
        if let Some(profile) = &self.profile
            && let Err(err) = profile.save(&self.bookmarks, self.show_bookmarks, &self.settings)
        {
            self.error = Some(format!("Could not save profile preferences ({err})"));
        }
    }
    fn open_bookmark(&mut self, i: usize, tx: &mut Tx) {
        self.menu = None;
        self.tabs[self.active].address = TextEdit::new(self.bookmarks[i].url.clone());
        self.navigate(tx);
    }
    fn navigate(&mut self, tx: &mut Tx) {
        self.suggestions = Default::default();
        if let Some(url) = destination(&self.tab().address.text) {
            self.error = None;
            self.current(Command::Navigate(url));
            tx.focus("page", false);
        } else {
            self.error = Some("Enter an HTTP or HTTPS address".into())
        }
    }
}

fn setup(s: &mut State, wake: rune::Waker) {
    // Rune also calls setup on a hot patch.
    if s.profile.is_some() && s.wake.is_none() {
        s.wake = Some(wake);
        if let Err(e) = s.start_engine(true) {
            s.error = Some(format!("Browser startup failed ({e})"));
        }
    }
}

impl State {
    fn prepare(
        &mut self,
        profile: profile::Profile,
        options: &profile::Options,
    ) -> std::io::Result<()> {
        let prefs = profile.load()?;
        self.settings = prefs.settings;
        self.load_session(&profile, options);
        self.apply_startup(options.url.is_some());
        if options.firefox {
            if options.url.is_none() && (!self.tab().url.is_empty() || self.tabs.len() > 1) {
                self.tabs.push(Tab::deferred(self.next, String::new()));
                self.next += 1;
                self.active = self.tabs.len() - 1;
            }
            self.tabs[self.active].engine = Engine::Firefox;
        }
        if !options.temporary {
            match history::Log::open(&profile.root) {
                Ok(visits) => self.visits = visits,
                Err(e) => self.error = Some(format!("History is available in memory only ({e})")),
            }
        }
        self.extensions = extensions::store::Extensions::load(&profile.root, options.ublock)?;
        self.profile = Some(profile);
        self.bookmarks = prefs.bookmarks;
        self.show_bookmarks = prefs.show_bookmarks;
        Ok(())
    }

    #[cfg(test)]
    fn start(
        &mut self,
        profile: profile::Profile,
        options: &profile::Options,
        wake: rune::Waker,
    ) -> std::io::Result<()> {
        self.prepare(profile, options)?;
        self.wake = Some(wake);
        self.start_engine(false)
    }

    fn site_policy(&self) -> site_data::Policy {
        site_data::Policy {
            share: self.settings.share_site_data,
            separate: self.settings.separate_sites.clone(),
        }
    }

    fn start_engine(&mut self, initial_window: bool) -> std::io::Result<()> {
        if self.site_data.is_none() {
            let profile = self.profile.as_ref().unwrap();
            let root = (!profile.is_temporary()).then_some(profile.root.as_path());
            self.site_data = Some(site_data::SiteData::start(root, self.site_policy()));
        }
        let packages = self.extensions.packages(Engine::Chromium);
        let host = Host::start(
            self.wake.clone().unwrap(),
            self.profile.as_ref().unwrap(),
            &packages,
            self.extensions.ublock().map(|e| e.id.as_str()),
            self.is_private(),
            self.site_data.as_ref().unwrap(),
            self.settings.share_site_data,
        )?;
        self.host = Some(host);
        self.begin_session();
        // A cold window has no display scale until Rune's first page layout.
        // Wait for it before Gecko capture or restoring Chromium scroll offsets.
        if !initial_window || (self.tab().engine == Engine::Chromium && !self.tab().has_history()) {
            self.reveal();
        }
        Ok(())
    }

    fn restart_engine(&mut self) {
        self.host.take();
        self.downloads.interrupt();
        self.error = None;
        for tab in &mut self.tabs {
            if tab.engine == Engine::Firefox {
                continue;
            }
            *tab = tab.reopen(self.next);
            self.next += 1;
        }
        if let Err(e) = self.start_engine(false) {
            self.error = Some(format!("Chromium could not restart ({e})"));
        }
    }

    fn stop_loading(&mut self) {
        self.current(Command::Stop);
        let tab = &mut self.tabs[self.active];
        tab.loading = false;
        tab.spinner_until = None;
    }

    fn reload_page(&mut self) {
        if !self.tab().crashed {
            self.current(Command::Reload);
            return;
        }
        self.dismiss_page_info();
        self.dismiss_popup();
        self.close_tools(self.active);
        self.current(Command::Close);
        self.tabs[self.active] = self.tab().reopen(self.next);
        self.next += 1;
        self.reveal();
    }

    fn shutdown(&mut self, tx: &mut Tx) {
        // Consume updates already queued since the last UI tick before
        // finishing the writer. Do not request another document snapshot.
        if self.session.saving() {
            poll(self, 0., tx);
        }
        self.session.finish(
            self.host.as_ref().is_some_and(|host| host.events.is_some())
                && !self.tabs.iter().any(|t| t.crashed),
        );
        for index in 0..self.tabs.len() {
            self.close_tools(index);
        }
        // Remove partial files even if the process exits without dropping us.
        self.downloads.interrupt();
        // Return Firefox's last writes to the copy that outlives this session.
        if self.firefox.is_some()
            && let Some(data) = &self.site_data
        {
            data.finish(Duration::from_secs(2));
        }
        self.firefox.take();
        // Rune's fast quit can skip destructors. Close Chromium before
        // removing its temporary directory, including on Cmd+Q.
        if self
            .profile
            .as_ref()
            .is_some_and(profile::Profile::is_temporary)
        {
            self.host.take();
            self.profile.take();
        }
    }
}

#[cfg(test)]
fn drain(s: &mut State) -> bool {
    poll(s, 0., &mut Tx::default())
}

fn poll(s: &mut State, _: f64, tx: &mut Tx) -> bool {
    let mut changed = false;
    if let Some(e) = s.visits.failure() {
        s.error = Some(format!("History changes could not be saved ({e})"));
        changed = true;
    }
    let now = Instant::now();
    for tab in &mut s.tabs {
        if tab.spinner_until.is_some_and(|end| end <= now) {
            tab.spinner_until = None;
            changed |= !tab.loading;
        }
    }
    changed |= s.extensions.poll();
    const BUDGET: usize = 8;
    for n in 0..BUDGET {
        // Alternate first choice so a busy engine cannot starve the other.
        let chromium = || {
            s.host
                .as_ref()
                .and_then(|h| h.events.as_ref())
                .map(|rx| (Engine::Chromium, rx))
        };
        let firefox = || s.firefox.as_ref().map(|h| (Engine::Firefox, &h.events));
        let order = if n % 2 == 0 {
            [chromium(), firefox()]
        } else {
            [firefox(), chromium()]
        };
        let Some((engine, message)) = order.into_iter().flatten().find_map(|(engine, rx)| match rx
            .try_recv()
        {
            Err(TryRecvError::Empty) => None,
            other => Some((engine, other)),
        }) else {
            break;
        };
        let (id, event, payload) = match message {
            Ok(msg) => msg,
            Err(_) if engine == Engine::Firefox => {
                s.firefox_stopped();
                return true;
            }
            Err(_) => {
                s.host.as_mut().unwrap().events = None;
                s.downloads.interrupt();
                s.menu = None;
                s.engine_stopped(Engine::Chromium);
                for i in 0..s.tabs.len() {
                    if s.tabs[i].engine == Engine::Firefox {
                        continue;
                    }
                    s.tabs[i].permission = None;
                    s.tabs[i].find.dismiss();
                    s.tabs[i].loading = false;
                    s.tabs[i].spinner_until = None;
                    s.close_tools(i);
                }
                return true;
            }
        };
        // Multiple IPC wakes can coalesce. Keep draining after a busy
        // navigation even if the final layer or load event is already queued.
        if n + 1 == BUDGET {
            tx.wake_after(Duration::ZERO);
        }
        if matches!(event, Event::Failure(_) | Event::RendererGone)
            && let Some(index) = s
                .tabs
                .iter()
                .position(|t| t.tools.as_ref().is_some_and(|i| i.id == id))
        {
            s.error = Some(match event {
                Event::Failure(reason) => format!("DevTools failed. {reason}"),
                _ => "DevTools stopped. Reopen it to continue.".into(),
            });
            s.close_tools(index);
            return true;
        }
        if let Event::Download(download) = event {
            changed |= s.receive_download(id, download);
            continue;
        }
        let event = match event {
            Event::Extension(_) | Event::PopupSize(..) | Event::Closed => {
                changed |= extensions::receive(s, engine, id, event, tx);
                continue;
            }
            Event::Open { url, background } if id == 0 => {
                s.open_for_extension(engine, &url, background, tx);
                changed = true;
                continue;
            }
            event => event,
        };
        if let Event::Open { url, background } = event {
            changed |= s.open_link(id, &url, background, tx);
            continue;
        }
        if let Event::Pointer(pointer) = event {
            changed |= s.set_pointer(id, pointer);
            continue;
        }
        if let Event::Permission(prompt) = event {
            s.receive_permission(id, prompt);
            changed = true;
            continue;
        }
        if let Event::Document(sequence, document) = event {
            if let Some(i) = s.tabs.iter().position(|t| t.id == id) {
                let tab = &mut s.tabs[i];
                if sequence == tab.document_sequence && !tab.attachments.is_empty() {
                    let before = tab.attachments.len();
                    tab.attachments
                        .retain(|req| document.assets().any(|a| a == req.asset));
                    changed |= before != tab.attachments.len();
                }
                tab.save_document(sequence, document, &s.session, i);
            }
            continue;
        }
        if let Event::Scroll(x, y) = event {
            if let Some(i) = s.tabs.iter().position(|t| t.id == id) {
                s.tabs[i].scroll(x, y, &s.session, i);
            }
            continue;
        }
        if id == s.tab().id && matches!(event, Event::Address { .. }) {
            s.dismiss_page_info();
        }
        let active = id == s.tab().id;
        let is_tab = s.popup.as_ref().is_none_or(|popup| popup.page.id != id);
        let Some(tab) = s
            .tabs
            .iter_mut()
            .chain(s.popup.as_mut().map(|popup| &mut popup.page))
            .find(|tab| tab.id == id && tab.engine == engine)
        else {
            continue;
        };
        match event {
            Event::ContextMenu {
                serial,
                x,
                y,
                items,
            } => {
                if s.tab().id == id && !items.is_empty() {
                    let anchor = (s.page_origin.0 + x as f32, s.page_origin.1 + y as f32);
                    view::page_menu(tx, id, serial, anchor, items);
                } else {
                    s.send(id, Command::MenuChoice(serial, None));
                }
            }
            Event::Permission(_)
            | Event::Download(_)
            | Event::Open { .. }
            | Event::Pointer(_)
            | Event::Extension(_)
            | Event::PopupSize(..)
            | Event::Closed => unreachable!(),
            Event::PermissionClosed(token) => {
                tab.permission.take_if(|p| p.token == token);
            }
            Event::Certificates {
                request,
                url,
                protocol,
                sizes,
            } => {
                s.receive_certificates(id, request, &url, protocol, &sizes, &payload.bytes);
            }
            Event::FindResult {
                request,
                active,
                count,
                selection,
            } => {
                if !tab.find.receive(
                    request,
                    find::Matches {
                        active,
                        count,
                        selection,
                    },
                ) {
                    continue;
                }
            }
            Event::InspectElement => {
                if s.tab().id == id {
                    s.show_tools(tx);
                }
            }
            // A closing tab may have one last unregistered frame in flight.
            #[cfg(target_os = "macos")]
            Event::MetalFrame => continue,
            // The reader threads hand these straight to the broker.
            Event::SiteData(_) => continue,
            #[cfg(target_os = "macos")]
            Event::LayerContext(context) => {
                if !mac::set_page_context(&mut tab.page_view, context) {
                    s.error = Some(format!(
                        "Could not attach {engine:?}’s layer. Restart with BROWSER_PAGE_LAYER=0."
                    ));
                } else if cfg!(debug_assertions)
                    && std::env::var("BROWSER_RENDER_TRACE").as_deref() == Ok("1")
                {
                    eprintln!("{engine:?} tab {id} attached a live compositor layer");
                }
            }
            Event::Frame(..) => continue,
            Event::Scroll(..) => continue,
            Event::Document(..) => continue,
            Event::DropAttachmentPrompts(sequence, token) => {
                tab.attachments
                    .retain(|r| r.sequence != sequence || r.token != token);
            }
            Event::Attachment(request) => {
                if request.sequence == tab.document_sequence
                    && request.sequence != 0
                    && tab
                        .history
                        .current()
                        .is_some_and(|v| v.document.assets().any(|a| a == request.asset))
                {
                    tab.attachments.retain(|r| r.asset != request.asset);
                    tab.attachments.push(request);
                }
            }
            Event::Address {
                sequence,
                url,
                index,
                total,
                post,
                same_document,
                traversal,
                reload,
            } => {
                let stop_find = !same_document && tab.committed && tab.find.open;
                if stop_find {
                    tab.find.dismiss();
                }
                tab.permission = None;
                tab.crashed = false;
                tab.attachments.clear();
                tab.favicon = None;
                if !same_document {
                    tab.pointer = Pointer::default();
                }
                // The initial empty document can commit after the user starts typing.
                let keep_draft = (url == "about:blank" && tab.url.is_empty())
                    || (tx.focused() == Some("address") && active && tab.address.text != tab.url);
                // A child navigation can advance Chromium's cursor without a
                // main-frame commit. On reload move that page's record with it.
                if reload
                    && !traversal
                    && !post
                    && tab.committed
                    && tab.url == url
                    && index != tab.history.index
                    && index < total
                    && index < browser_protocol::MAX_HISTORY
                {
                    let history = &mut tab.history;
                    let current = std::mem::take(&mut history.entries[history.index]);
                    history
                        .entries
                        .resize_with(total.min(browser_protocol::MAX_HISTORY), Visit::default);
                    history.entries[index] = current;
                    history.index = index;
                }
                // A new link after Back can replace an entry at the same
                // index with exactly the same URL. It gets a fresh draft.
                if tab.committed && !traversal && index > tab.history.index {
                    tab.history.entries.truncate(index);
                }
                if is_tab {
                    let restored = tab.restoring && url == tab.url;
                    if url != "about:blank" {
                        tab.restoring = false;
                    }
                    if post || restored {
                        tab.visit_id = None;
                    } else if !(tab.url == url && (same_document || reload)) {
                        let title = if same_document {
                            tab.title.as_str()
                        } else {
                            ""
                        };
                        tab.visit_id = s.settings.record(&mut s.visits, &url, title);
                    }
                }
                tab.commit(url, index, total, post, same_document);
                if !keep_draft {
                    tab.address = TextEdit::new(tab.url.clone());
                }
                let bind = engine == Engine::Chromium
                    && s.session.saving()
                    && !post
                    && !tab.url.is_empty()
                    && session::eligible(&tab.url).is_some();
                tab.document_sequence = if bind { sequence } else { 0 };
                let document = tab
                    .history
                    .current()
                    .filter(|v| bind && v.url == tab.url)
                    .map(|v| v.document.clone());
                if stop_find {
                    s.send(id, Command::StopFinding);
                }
                if is_tab {
                    if let Some(document) = document {
                        s.send(id, Command::BindDocument(sequence, document));
                    }
                    s.checkpoint();
                }
            }
            Event::Favicon(w, h) => {
                tab.favicon = Some(rune::Pixels::from_rgba(w as u32, h as u32, payload.bytes));
                if let Some(bookmark) = s.bookmarks.iter_mut().find(|b| b.url == tab.url) {
                    bookmark.favicon = tab.favicon.clone();
                }
            }
            Event::Loading(loading) => {
                if !is_tab || tab.crashed {
                    continue;
                }
                tab.set_loading(loading, tx);
            }
            Event::Title(title) => {
                if let Some(visit) = tab.visit_id {
                    s.visits.title(visit, &title);
                }
                tab.title = if title.is_empty() || title == "about:blank" {
                    "New tab".into()
                } else {
                    title
                }
            }
            Event::UBlockReady => {
                tab.title = "New tab".into();
                // The host drops commands sent before uBlock was ready.
                if tab.muted {
                    s.send(id, Command::SetMuted(true));
                }
            }
            Event::RendererGone => {
                tab.find.dismiss();
                tab.permission = None;
                tab.crashed = true;
                tab.loading = false;
                tab.spinner_until = None;
                if id == s.tab().id {
                    s.dismiss_page_info();
                    s.dismiss_popup();
                }
                if let Some(i) = s.tabs.iter().position(|t| t.id == id) {
                    s.close_tools(i);
                } else {
                    s.dismiss_popup();
                }
            }
            Event::Failure(reason) => s.error = Some(reason),
        }
        changed = true;
    }
    changed
}

fn main() {
    #[cfg(target_os = "macos")]
    mac::launch().expect("launch Browser.app");

    let mut state = State::new();
    let prepared = (|| {
        let mut options = profile::Options::parse(std::env::args().skip(1))?;
        // Never expose a saved profile to arbitrary development extensions.
        if cfg!(debug_assertions) && std::env::var_os("BROWSER_DEV_EXTENSIONS").is_some() {
            options.temporary = true;
        }
        state.prepare(profile::Profile::open(&options)?, &options)
    })();
    if let Err(e) = prepared {
        state.error = Some(format!("Browser startup failed ({e})"));
    }
    browser_app(state).run();
}

fn browser_app(state: State) -> rune::App<State> {
    let title = if state.is_private() {
        "Browser — Private"
    } else {
        "Browser"
    };
    let placement = state.session.placement();
    let theme = state.settings.theme.scheme();
    let mut app = rune::App::new(AppSpec {
        setup: Some(setup),
        poll: Some(poll),
        on_key: Some(shortcuts),
        ..AppSpec::new(title, (1160., 780.), State::new, view::view)
    })
    .with_state(state);
    if let Some(placement) = placement {
        app = app.window_placement(placement);
    }
    app.on_placement(|s, placement, _| {
        s.session.moved(placement);
        false
    })
    .on_close(State::shutdown)
    .on_quit(State::shutdown)
    // Releasing Command ends the choice that holding ⌘T starts.
    .modifier_keys()
    // Dispatch into Chromium as soon as input arrives, before Rune acquires a drawable.
    .keyboard_dispatch(rune::KeyboardDispatch::Immediate)
    .pointer_dispatch(rune::PointerDispatch::Immediate)
    .titlebar(rune::Titlebar::new(view::STRIP_HEIGHT).traffic_lights(9., 9.))
    .color_scheme(theme)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn narrow(state: State) -> rune::Runtime<State> {
        let mut rt = rune::Runtime::new(
            state,
            view::view,
            (360., 530.),
            rune::Env {
                system_dark: false,
                scale: 1.,
            },
        );
        rt.frame(0.);
        rt
    }

    pub(crate) fn click(rt: &mut rune::Runtime<State>, key: &str) {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.02);
    }

    #[test]
    fn loading_feedback_is_per_tab_and_never_resizes_the_page() {
        let mut s = State::new();
        let mut tx = Tx::default();
        s.tabs.push(Tab::new(2));
        s.tabs[1].set_loading(true, &mut tx);
        let mut rt = narrow(s);
        // Rune delivers the initial layout callback on the following frame.
        rt.frame(0.);
        let bounds = rt.state.viewport;
        assert!(rt.find("reload").is_some());
        assert!(rt.find("loading-2").is_some());
        assert!(rt.find("loading-1").is_none());
        click(&mut rt, "choose-2");
        assert!(rt.find("stop").is_some());
        assert!(rt.find("reload").is_none());
        assert_eq!(rt.state.viewport, bounds);
        click(&mut rt, "stop");
        assert!(!rt.state.tab().loading);
        assert!(rt.find("loading-2").is_none());
        assert!(rt.find("reload").is_some());
        assert_eq!(rt.state.viewport, bounds);
    }

    #[test]
    fn escape_stops_loading_when_page_has_focus() {
        let mut s = State::new();
        s.tabs[0].set_loading(true, &mut Tx::default());
        let mut rt = narrow(s);
        click(&mut rt, "page");
        rt.key(KeyEvent {
            key: Key::Escape,
            mods: Default::default(),
        });
        rt.frame(0.);
        assert!(!rt.state.tab().loading);
        assert!(rt.find("reload").is_some());
    }

    #[test]
    fn cached_reload_shows_a_spinner_even_if_it_finishes_in_one_poll() {
        let mut s = State::new();
        let mut tx = Tx::default();
        s.tabs[0].set_loading(true, &mut tx);
        s.tabs[0].set_loading(false, &mut tx);
        let mut rt = narrow(s);
        assert!(rt.find("loading-1").is_some());
        assert!(rt.find("reload").is_some());
        rt.state.tabs[0].spinner_until = Some(Instant::now());
        assert!(drain(&mut rt.state));
        rt.invalidate();
        rt.frame(0.3);
        assert!(rt.find("loading-1").is_none());
        assert!(!drain(&mut rt.state));
    }

    #[test]
    fn bookmark_controls_use_committed_urls_and_open_saved_pages() {
        let mut s = State::new();
        s.tabs[0].url = "https://example.org/".into();
        s.tabs[0].title = "Example".into();
        s.tabs[0].address = TextEdit::new("unsubmitted.test");
        let mut rt = narrow(s);
        click(&mut rt, "star");
        assert_eq!(rt.state.bookmarks[0].url, "https://example.org/");
        click(&mut rt, "new");
        click(&mut rt, "bookmarks");
        click(&mut rt, "open-0");
        assert!(rt.state.menu.is_none());
        assert_eq!(rt.state.tab().address.text, "https://example.org/");
        click(&mut rt, "choose-1");
        click(&mut rt, "star");
        assert!(rt.state.bookmarks.is_empty());
    }

    #[test]
    fn menus_reach_overflow_and_toggle_bookmark_bar() {
        let mut s = State::new();
        for i in 2..=9 {
            s.tabs.push(Tab::new(i));
            s.tabs[0].url = format!("https://example.org/{i}");
            s.toggle_bookmark();
        }
        s.active = 8;
        s.next = 10;
        let mut rt = narrow(s);
        assert!(rt.find("choose-9").is_some());
        assert!(rt.find("choose-1").is_none());
        click(&mut rt, "overflow-tabs");
        click(&mut rt, "pick-1");
        assert_eq!(rt.state.tab().id, 1);
        click(&mut rt, "more-bookmarks");
        click(&mut rt, "open-7");
        assert_eq!(rt.state.tab().address.text, "https://example.org/9");
        click(&mut rt, "menu");
        click(&mut rt, "menu-bar");
        assert!(rt.find("bookmarks").is_none());
        click(&mut rt, "menu");
        click(&mut rt, "menu-bar");
        assert!(rt.find("bookmarks").is_some());
    }

    #[test]
    fn switching_tabs_keeps_their_address_drafts() {
        let mut rt = rune::Runtime::new(
            State::new(),
            view::view,
            (800., 600.),
            rune::Env {
                system_dark: true,
                scale: 1.,
            },
        );
        rt.state.tabs[0].address = TextEdit::new("one.test");
        rt.frame(0.);
        for (key, id) in [("new", 2), ("choose-1", 1), ("close-1", 2)] {
            let (x, y) = rt.find(key).unwrap();
            rt.pointer_down(x, y);
            rt.pointer_up(x, y);
            rt.frame(0.);
            assert_eq!(rt.state.tab().id, id);
            if id == 1 {
                assert_eq!(rt.state.tab().address.text, "one.test");
            } else {
                assert!(rt.state.tab().address.text.is_empty());
            }
        }
    }

    #[test]
    #[ignore = "needs a built chromium-host and graphical desktop"]
    fn rune_click_reaches_live_page() {
        let _guard = host::LIVE_TEST.lock().unwrap();
        let mut state = State::new();
        let host = host::default_host().unwrap();
        state.host = Some(
            Host::launch(
                &mut std::process::Command::new(host),
                std::sync::Arc::new(|| {}),
            )
            .unwrap(),
        );
        state.current(Command::Create(
            r#"data:text/html,<title>Ready</title><body style="height:100vh;margin:0"
                onclick="document.title=[devicePixelRatio,innerWidth,event.clientX,event.clientY].join('/')">Fixture"#.into()
        ));
        let mut rt = rune::Runtime::new(
            state,
            view::view,
            (800., 600.),
            rune::Env {
                system_dark: true,
                scale: 2.,
            },
        );
        rt.frame(0.);
        for scale in [2, 1] {
            rt.set_viewport((800., 600.), scale as f32);
            rt.frame(0.016);
            // Rune delivers layout changes on the following commit.
            rt.frame(0.016);
            let (w, h, dpr) = rt.state.viewport;
            assert_eq!((w, dpr), (800, scale as f32));
            let size =
                browser_protocol::presentation_size([(w * scale) as u32, (h * scale) as u32]);
            let expected = format!("{scale}/800/400/{}", h / 2);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            let mut clicked = false;
            while rt.state.tab().title != expected {
                drain(&mut rt.state);
                assert!(rt.state.error.is_none(), "{:?}", rt.state.error);
                rt.frame(0.016);
                let tab = rt.state.tab();
                let actual = tab.surface.latest().map(|frame| frame.size);
                assert!(
                    std::time::Instant::now() < deadline,
                    "waiting for {expected} at {size:?}, got {} at {actual:?}",
                    tab.title
                );
                if !clicked && actual == Some(size) && (scale == 1 || tab.title == "Ready") {
                    let (x, y) = rt.find("page").unwrap();
                    rt.pointer_down(x, y);
                    rt.pointer_up(x, y);
                    clicked = true;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
    }
    #[test]
    fn address_bar_only_navigates_web_urls() {
        assert_eq!(
            destination(" example.org ").as_deref(),
            Some("https://example.org/")
        );
        assert_eq!(
            destination("http://localhost:8000").as_deref(),
            Some("http://localhost:8000/")
        );
        for input in [
            "",
            "javascript:alert(1)",
            "file:///etc/passwd",
            "https://foo@bar.test",
            "two words",
        ] {
            assert!(destination(input).is_none(), "{input}");
        }
    }
}

#[cfg(all(test, target_os = "macos", target_arch = "aarch64"))]
mod engine_bench;
#[cfg(test)]
mod resize_tests;
