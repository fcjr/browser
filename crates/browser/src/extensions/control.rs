//! Toolbar buttons, popups and the messages that keep both engines in step.
use super::store::{Request, Source, pixels};
use crate::{Command, Engine, Event, Menu, State, Tab, TabId, Tx, destination, view};
use browser_protocol::{ExtensionAction, ExtensionCommand, ExtensionEvent};

/// How one tab shows an extension's button.
pub struct Action {
    pub title: String,
    pub badge: String,
    pub color: [u8; 3],
    pub enabled: bool,
    pub icon: Option<rune::Pixels>,
}

/// A popup from a Chromium extension. Firefox draws its own over the page.
pub struct Popup {
    pub extension: String,
    pub page: Tab,
    /// Unknown until the page has measured its content.
    pub size: Option<(i32, i32)>,
}

fn scheme(engine: Engine) -> &'static str {
    match engine {
        Engine::Chromium => "chrome-extension://",
        Engine::Firefox => "moz-extension://",
    }
}

impl State {
    /// Tell the running engines about a change. The others learn at startup.
    fn tell_engines(&mut self, command: impl Fn(Engine) -> ExtensionCommand) {
        for engine in [Engine::Chromium, Engine::Firefox] {
            self.tell_engine(engine, command(engine));
        }
    }

    fn tell_engine(&mut self, engine: Engine, command: ExtensionCommand) {
        let sent = match engine {
            Engine::Chromium => match self.host.as_mut().filter(|h| h.events.is_some()) {
                Some(host) => host.send(0, Command::Extension(command)),
                None => return,
            },
            Engine::Firefox => match &self.firefox {
                Some(firefox) => firefox.extension(command),
                None => return,
            },
        };
        if let Err(e) = sent {
            self.error = Some(e.to_string());
        }
    }

    fn load_extension(&mut self, id: &str) {
        let Some(extension) = self.extensions.get(id).cloned() else {
            return;
        };
        let packages =
            [Engine::Chromium, Engine::Firefox].map(|e| self.extensions.package(&extension, e));
        self.tell_engines(|engine| ExtensionCommand::Load(packages[engine as usize].clone()));
    }

    pub fn open_extensions(&mut self, overflow: bool) {
        self.dismiss_popup();
        self.extensions.removing = None;
        let anchor = if overflow { view::EXTENSIONS } else { "menu" };
        self.menu = Some(Menu::Extensions(anchor));
    }

    pub fn add_extension(&mut self, source: Source) {
        self.menu = None;
        if let Some(wake) = self.wake.clone().filter(|_| !self.is_private()) {
            self.extensions.prepare(source, wake);
        }
    }

    pub fn choose_extension(&mut self, tx: &mut Tx) {
        self.menu = None;
        let options = rune::FileDialogOptions {
            title: "Add extension".into(),
            filters: vec![(
                "Extensions".into(),
                ["crx", "xpi", "zip"].map(String::from).into(),
            )],
            allow_directories: true,
            ..Default::default()
        };
        tx.open_file(options, |s: &mut State, answer, _| match answer {
            Ok(Some(path)) => s.add_extension(Source::File(path)),
            Ok(None) => {}
            Err(e) => s.extensions.problem = Some(format!("Could not choose a file ({e})")),
        });
    }

    pub fn confirm_extension(&mut self) {
        match self.extensions.install() {
            Ok(id) => self.load_extension(&id),
            Err(e) => self.extensions.problem = Some(e),
        }
    }

    pub fn toggle_extension(&mut self, id: &str) {
        self.dismiss_popup();
        let Some(enabled) = self.extensions.get(id).map(|e| !e.enabled) else {
            return;
        };
        if let Err(e) = self.extensions.set_enabled(id, enabled) {
            self.extensions.problem = Some(e);
        }
        if enabled {
            self.load_extension(id);
        } else {
            self.unload_extension(id, false);
        }
    }

    pub fn remove_extension(&mut self, id: &str) {
        self.dismiss_popup();
        self.extensions.removing = None;
        self.unload_extension(id, true);
        if let Err(e) = self.extensions.remove(id) {
            self.extensions.problem = Some(e);
        }
    }

    fn unload_extension(&mut self, id: &str, remove: bool) {
        for tab in &mut self.tabs {
            tab.actions.remove(id);
        }
        self.tell_engines(|_| ExtensionCommand::Unload {
            id: id.into(),
            remove,
        });
    }

    pub fn extension_options(&mut self, id: &str) {
        self.menu = None;
        let Some(page) = self.extensions.get(id).and_then(|e| e.options.clone()) else {
            return;
        };
        if self.tab().engine == Engine::Firefox && self.firefox.is_some() {
            self.tell_engine(Engine::Firefox, ExtensionCommand::Options(id.into()));
            return;
        }
        let url = format!("chrome-extension://{id}/{page}");
        match self
            .tabs
            .iter()
            .position(|tab| tab.url.split('#').next() == Some(&url))
        {
            Some(i) => self.select(i),
            None => self.open_tab(url),
        }
    }

    pub fn popup_open(&self) -> Option<&str> {
        let own = self.popup.as_ref().map(|popup| popup.extension.as_str());
        own.or(self.native_popup.as_ref().map(|(_, id)| id.as_str()))
    }

    pub fn dismiss_popup(&mut self) {
        if let Some(popup) = self.popup.take() {
            self.send(popup.page.id, Command::Close);
        }
        if let Some((tab, _)) = self.native_popup.take() {
            self.send(tab, Command::Extension(ExtensionCommand::Dismiss));
        }
    }

    /// Press an extension's button for the current page.
    pub fn press_extension(&mut self, id: &str, x: i32) {
        self.menu = None;
        let open = self.popup_open() == Some(id);
        self.dismiss_popup();
        let ready = self.tab().actions.get(id).is_some_and(|a| a.enabled);
        if !open && ready {
            self.current(Command::Extension(ExtensionCommand::Click {
                id: id.into(),
                x,
            }));
        }
    }

    fn open_popup(&mut self, extension: String, url: String) {
        self.dismiss_popup();
        let Some(host) = self.host.as_mut().filter(|h| h.events.is_some()) else {
            return;
        };
        let id = self.next;
        self.next += 1;
        let page = Tab::new(id);
        host.attach(id, &page.surface);
        self.popup = Some(Popup {
            extension,
            page,
            size: None,
        });
        let sent = host
            .send(id, Command::Popup(url))
            .and_then(|()| {
                let size = browser_protocol::viewport(320, 200, self.viewport.2);
                host.layout(id, size, Some(self.screen_origin))
            })
            .and_then(|()| host.send(id, Command::Visible(true)));
        if let Err(e) = sent {
            self.error = Some(e.to_string());
        }
    }

    pub fn resize_popup(&mut self, id: TabId, width: i32, height: i32, tx: &mut Tx) -> bool {
        let Some(popup) = self.popup.as_mut().filter(|p| p.page.id == id) else {
            return false;
        };
        if popup.size.is_none() {
            tx.focus(view::POPUP, false);
        }
        popup.size.replace((width.max(1), height.max(1))) != Some((width, height))
    }

    /// An address that this page may open in its own engine.
    pub fn link_target(&self, engine: Engine, from: &str, url: &str) -> Option<String> {
        let scheme = scheme(engine);
        if from.starts_with(scheme) && url.starts_with(scheme) {
            return Some(url.into());
        }
        destination(url)
    }

    /// Open a page for an extension, which has no tab of its own.
    pub fn open_for_extension(&mut self, engine: Engine, url: &str, background: bool, tx: &mut Tx) {
        let Some(url) = self.link_target(engine, scheme(engine), url) else {
            return;
        };
        let viewed = self.tab().id;
        self.open_in_engine(url, engine);
        if background {
            self.select_tab(viewed);
        } else {
            tx.focus("page", false);
        }
    }

    /// A page closed itself. Only extensions can do that to a tab.
    pub fn page_closed(&mut self, id: TabId, tx: &mut Tx) {
        if self.popup.as_ref().is_some_and(|p| p.page.id == id) {
            self.dismiss_popup();
        } else if self.tabs.iter().any(|tab| tab.id == id) {
            if self.tabs.len() == 1 {
                self.open_in_engine("about:blank".into(), self.tab().engine);
            }
            self.close_tab(id, tx);
        }
    }

    pub fn extension_event(
        &mut self,
        engine: Engine,
        id: TabId,
        event: ExtensionEvent,
        tx: &mut Tx,
    ) -> bool {
        match event {
            ExtensionEvent::Action(action) => return self.receive_action(engine, id, action),
            ExtensionEvent::Popup { id: extension, url } => {
                if self.tab().id != id || !url.starts_with(scheme(Engine::Chromium)) {
                    return false;
                }
                self.open_popup(extension, url);
            }
            ExtensionEvent::PopupShown(extension) => {
                if self.tab().id == id {
                    self.native_popup = Some((id, extension));
                    tx.focus("page", false);
                } else {
                    self.send(id, Command::Extension(ExtensionCommand::Dismiss));
                }
            }
            ExtensionEvent::PopupHidden => {
                return self.native_popup.take_if(|(tab, _)| *tab == id).is_some();
            }
            ExtensionEvent::Loaded { id, error } => self.extensions.report(&id, engine, error),
            ExtensionEvent::Permission {
                token,
                id,
                warnings,
            } => {
                if self.extensions.get(&id).is_some() {
                    self.dismiss_popup();
                    self.extensions.requests.push(Request {
                        engine,
                        token,
                        id,
                        warnings,
                    });
                } else {
                    self.tell_engine(engine, ExtensionCommand::Permit(token, false));
                }
            }
            ExtensionEvent::Select => self.select_tab(id),
            ExtensionEvent::Install => {
                if self.tab().id != id || self.is_private() {
                    return false;
                }
                match Source::page(&self.tab().url) {
                    Some(source) => self.add_extension(source),
                    None => {
                        self.extensions.problem =
                            Some("Add extensions from a store or from a file".into());
                    }
                }
            }
        }
        true
    }

    fn receive_action(&mut self, engine: Engine, id: TabId, action: ExtensionAction) -> bool {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        if self.extensions.get(&action.id).is_none_or(|e| !e.on()) {
            return false;
        }
        let Some(tab) = self
            .tabs
            .iter_mut()
            .find(|tab| tab.id == id && tab.engine == engine)
        else {
            return false;
        };
        let rgba = STANDARD.decode(&action.icon).unwrap_or_default();
        let icon = pixels(rgba.clone());
        if icon.is_some() {
            self.extensions.remember_icon(&action.id, rgba);
        }
        tab.actions.insert(
            action.id,
            Action {
                title: action.title,
                badge: action.badge,
                color: action.color,
                enabled: action.enabled,
                icon,
            },
        );
        id == self.tab().id
    }

    pub fn answer_extension(&mut self, token: u64, allow: bool) {
        let Some(i) = self
            .extensions
            .requests
            .iter()
            .position(|request| request.token == token)
        else {
            return;
        };
        let request = self.extensions.requests.remove(i);
        self.tell_engine(request.engine, ExtensionCommand::Permit(token, allow));
    }

    /// Forget what only a running engine could answer.
    pub fn engine_stopped(&mut self, engine: Engine) {
        self.extensions.requests.retain(|r| r.engine != engine);
        match engine {
            Engine::Chromium => self.popup = None,
            Engine::Firefox => self.native_popup = None,
        }
        for tab in self.tabs.iter_mut().filter(|tab| tab.engine == engine) {
            tab.actions.clear();
        }
    }
}

/// Events that belong to an extension rather than to a page.
pub fn receive(s: &mut State, engine: Engine, id: TabId, event: Event, tx: &mut Tx) -> bool {
    match event {
        Event::Extension(event) => s.extension_event(engine, id, event, tx),
        Event::PopupSize(w, h) => s.resize_popup(id, w, h, tx),
        Event::Closed => {
            s.page_closed(id, tx);
            true
        }
        _ => false,
    }
}
