//! Per-profile preferences and the rules for turning typed text into a search.
use super::*;
use serde::{Deserialize, Serialize};

const MAX_QUERY: usize = 2048;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", from = "String")]
pub enum SearchEngine {
    #[default]
    AddressOnly,
    #[serde(rename = "duckduckgo")]
    DuckDuckGo,
    Google,
    Bing,
    Brave,
}

// An engine removed or added by another version must not make the profile unusable.
impl From<String> for SearchEngine {
    fn from(name: String) -> Self {
        Self::ALL
            .into_iter()
            .find(|engine| engine.id() == name)
            .unwrap_or_default()
    }
}

impl SearchEngine {
    pub const ALL: [Self; 5] = [
        Self::AddressOnly,
        Self::DuckDuckGo,
        Self::Google,
        Self::Bing,
        Self::Brave,
    ];

    pub fn id(self) -> &'static str {
        match self {
            Self::AddressOnly => "address-only",
            Self::DuckDuckGo => "duckduckgo",
            Self::Google => "google",
            Self::Bing => "bing",
            Self::Brave => "brave",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::AddressOnly => "None, open addresses only",
            Self::DuckDuckGo => "DuckDuckGo",
            Self::Google => "Google",
            Self::Bing => "Bing",
            Self::Brave => "Brave Search",
        }
    }

    fn search(self, query: &str) -> Option<String> {
        let base = match self {
            Self::AddressOnly => return None,
            Self::DuckDuckGo => "https://duckduckgo.com/",
            Self::Google => "https://www.google.com/search",
            Self::Bing => "https://www.bing.com/search",
            Self::Brave => "https://search.brave.com/search",
        };
        url::Url::parse_with_params(base, [("q", query)])
            .ok()
            .map(Into::into)
    }
}

/// How the browser's own windows look. Pages follow the system either way.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", from = "String")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

impl From<String> for Theme {
    fn from(name: String) -> Self {
        Self::ALL
            .into_iter()
            .find(|theme| theme.id() == name)
            .unwrap_or_default()
    }
}

impl Theme {
    pub const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub fn id(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::System => "System",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }

    pub fn dark(self, system: bool) -> bool {
        match self {
            Self::System => system,
            Self::Light => false,
            Self::Dark => true,
        }
    }

    /// Native menus, tooltips and the window frame follow this.
    pub fn scheme(self) -> rune::ColorScheme {
        match self {
            Self::System => rune::ColorScheme::System,
            Self::Light => rune::ColorScheme::Light,
            Self::Dark => rune::ColorScheme::Dark,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub theme: Theme,
    pub search_engine: SearchEngine,
    pub restore_tabs: bool,
    pub record_history: bool,
    pub share_site_data: bool,
    /// Registrable domains that keep separate site data in each engine.
    pub separate_sites: std::collections::BTreeSet<String>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            theme: Theme::default(),
            search_engine: SearchEngine::default(),
            restore_tabs: true,
            record_history: true,
            share_site_data: true,
            separate_sites: Default::default(),
        }
    }
}

impl Settings {
    pub fn record(&self, visits: &mut history::Log, url: &str, title: &str) -> Option<i64> {
        if !self.record_history {
            return None;
        }
        visits.record(url, title)
    }
}

const NOT_WEB: &str = "Only HTTP and HTTPS addresses can be opened";
const PRIVATE_TEXT: &str = "Addresses with sign-in details can’t be opened or searched";
const LOCAL: &str = "Local files can’t be opened or searched";
const INVALID: &str = "Enter an HTTP or HTTPS address";

fn is_scheme(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphabetic())
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'-' | b'.'))
}

fn known_scheme(name: &str) -> bool {
    [
        "about",
        "blob",
        "chrome",
        "chrome-extension",
        "data",
        "devtools",
        "file",
        "filesystem",
        "ftp",
        "http",
        "https",
        "javascript",
        "mailto",
        "sms",
        "ssh",
        "tel",
        "vbscript",
        "view-source",
        "ws",
        "wss",
    ]
    .iter()
    .any(|scheme| name.eq_ignore_ascii_case(scheme))
}

fn is_port(rest: &str) -> bool {
    let port = rest.split(['/', '?', '#']).next().unwrap();
    !port.is_empty() && port.bytes().all(|c| c.is_ascii_digit())
}

fn is_local_path(text: &str) -> bool {
    let bytes = text.as_bytes();
    let first = text.split_whitespace().next().unwrap_or_default();
    text.starts_with(['/', '\\'])
        || first == "~"
        || (first.starts_with(['~', '.']) && first.contains(['/', '\\']))
        || (bytes.len() > 2
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'/' | b'\\'))
}

// A spaced relative filename can otherwise fall through to a web search.
// Avoid probing the filesystem while typing. Keep slash-separated prose
// such as "AC/DC lyrics" searchable.
fn looks_like_relative_file(text: &str) -> bool {
    let text = text.trim_end_matches(['"', '\'', '`', '>', ')', ']', '}', '”', '’']);
    let Some((folder, name)) = text.rsplit_once(['/', '\\']) else {
        return false;
    };
    if text.contains("://")
        || folder.ends_with(char::is_whitespace)
        || name.starts_with(char::is_whitespace)
    {
        return false;
    }
    text.contains('\\')
        || folder.contains('/')
        || name.rsplit_once('.').is_some_and(|(_, extension)| {
            !extension.is_empty() && extension.chars().all(char::is_alphanumeric)
        })
}

fn authority(rest: &str) -> &str {
    rest.split(['/', '\\', '?', '#']).next().unwrap()
}

// A URL or credential inside a longer phrase is as sensitive as one on its own.
fn check_word(word: &str) -> Result<(), &'static str> {
    for (i, _) in word.match_indices("://") {
        let name = word[..i]
            .rsplit(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')))
            .next()
            .unwrap();
        if !name.is_empty()
            && !name.eq_ignore_ascii_case("http")
            && !name.eq_ignore_ascii_case("https")
        {
            return Err(NOT_WEB);
        }
        if authority(&word[i + 3..]).contains('@') {
            return Err(PRIVATE_TEXT);
        }
    }
    if !word.contains("://")
        && let Some((user, _)) = authority(word).split_once('@')
        && user.contains(':')
    {
        return Err(PRIVATE_TEXT);
    }
    if let Some((name, rest)) = word.split_once(':')
        && known_scheme(name)
        && !rest.is_empty()
        && !name.eq_ignore_ascii_case("http")
        && !name.eq_ignore_ascii_case("https")
    {
        return Err(NOT_WEB);
    }
    Ok(())
}

// The leading word decides whether the entire entry is some other kind of URL.
fn check_scheme(text: &str) -> Result<(), &'static str> {
    const OPERATORS: [&str; 8] = [
        "cache", "define", "filetype", "intext", "intitle", "inurl", "related", "site",
    ];
    let Some((name, rest)) = text.split_once(':') else {
        return Ok(());
    };
    if !is_scheme(name) || is_port(rest) {
        return Ok(());
    }
    if known_scheme(name) {
        return Err(NOT_WEB);
    }
    // Allow prose ("error: not found"), paths in code ("std::fmt") and
    // search operators, but no other scheme such as an app link.
    let ordinary = rest.is_empty()
        || rest.starts_with(char::is_whitespace)
        || rest.starts_with(':')
        || OPERATORS.iter().any(|op| name.eq_ignore_ascii_case(op));
    if ordinary { Ok(()) } else { Err(NOT_WEB) }
}

// A bare word is a valid host name, but usually a search once an engine is set.
fn looks_like_address(text: &str) -> bool {
    let typed_host = text.split(['/', '?', '#']).next().unwrap();
    if typed_host.contains(char::is_whitespace) {
        return false;
    }
    let Ok(url) = url::Url::parse(&format!("https://{text}")) else {
        return false;
    };
    match url.host() {
        // The URL parser expands numbers such as 3.14 to an IPv4 address.
        Some(url::Host::Ipv4(_)) => {
            let host = typed_host.split(':').next().unwrap();
            host.parse::<std::net::Ipv4Addr>().is_ok()
        }
        Some(url::Host::Ipv6(_)) => true,
        Some(url::Host::Domain(host)) => {
            host == "localhost"
                || host.trim_matches('.').contains('.')
                || typed_host
                    .split_once(':')
                    .is_some_and(|(_, port)| is_port(port))
                || (text.contains('/') && !text.contains(char::is_whitespace))
        }
        None => false,
    }
}

/// Resolve text the user typed and submitted. Saved URLs use `destination`.
pub fn resolve(text: &str, engine: SearchEngine) -> Result<String, &'static str> {
    let text = text.trim();
    if text.is_empty() {
        return Err(INVALID);
    }
    if text == "about:blank" {
        return Ok(text.into());
    }
    let lower = text.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return destination(text).ok_or(INVALID);
    }
    let unquoted = text.trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, '"' | '\'' | '`' | '<' | '(' | '[' | '{' | '“' | '‘')
    });
    if is_local_path(unquoted) {
        return Err(LOCAL);
    }
    for word in unquoted.split_whitespace() {
        check_word(word.trim_start_matches(['"', '\'', '`', '<', '(', '[', '{', '“', '‘']))?;
    }
    check_scheme(unquoted)?;
    if looks_like_address(text) {
        return destination(text).ok_or(INVALID);
    }
    if looks_like_relative_file(unquoted) {
        return Err(LOCAL);
    }
    if engine == SearchEngine::AddressOnly {
        return destination(text)
            .ok_or("Enter an HTTP or HTTPS address, or choose a search engine in Settings");
    }
    // A lone user@host is a sign-in address, not a phrase.
    if !text.contains(char::is_whitespace) && text.find('@').is_some_and(|i| i > 0) {
        return Err(PRIVATE_TEXT);
    }
    if text.len() > MAX_QUERY {
        return Err("This text is too long to search");
    }
    engine.search(text).ok_or(INVALID)
}

impl State {
    pub fn open_settings(&mut self, tx: &mut Tx) {
        self.dismiss_popup();
        self.suggestions = Default::default();
        self.menu = Some(Menu::Settings);
        tx.focus(
            format!("search-{}", self.settings.search_engine.id()),
            false,
        );
    }

    pub fn set_search_engine(&mut self, engine: SearchEngine) {
        if self.settings.search_engine != engine {
            self.settings.search_engine = engine;
            self.save_preferences();
        }
    }

    pub fn set_theme(&mut self, theme: Theme, tx: &mut Tx) {
        if self.settings.theme != theme {
            self.settings.theme = theme;
            tx.set_color_scheme(theme.scheme());
            for tools in self.tabs.iter().filter_map(|tab| tab.tools.as_ref()) {
                tools.set_theme(theme);
            }
            self.save_preferences();
        }
    }

    pub fn toggle_restore_tabs(&mut self) {
        self.settings.restore_tabs = !self.settings.restore_tabs;
        self.save_preferences();
    }

    pub fn toggle_record_history(&mut self) {
        self.settings.record_history = !self.settings.record_history;
        if !self.settings.record_history {
            // Later title changes on open pages must not touch saved visits.
            for tab in &mut self.tabs {
                tab.visit_id = None;
            }
        }
        self.save_preferences();
    }

    pub fn toggle_share_site_data(&mut self) {
        self.settings.share_site_data = !self.settings.share_site_data;
        self.apply_site_policy();
    }

    /// The current page's registrable domain, if sharing could apply to it.
    pub fn shared_site(&self) -> Option<String> {
        let url = url::Url::parse(&self.tab().url).ok()?;
        (firefox::AVAILABLE
            && self.settings.share_site_data
            && matches!(url.scheme(), "http" | "https"))
        .then(|| {
            url.host_str()
                .map(|host| site_data::site_of(host).to_owned())
        })
        .flatten()
    }

    pub fn toggle_separate_site(&mut self, site: String) {
        if !self.settings.separate_sites.remove(&site) {
            self.settings.separate_sites.insert(site);
        }
        self.apply_site_policy();
    }

    fn apply_site_policy(&mut self) {
        if let Some(data) = &self.site_data {
            data.configure(self.site_policy());
        }
        self.save_preferences();
    }

    /// Keep pinned tabs, and replace the rest with a new tab or the launch URL.
    /// Tabs from a crash stay in `session.pending`, behind their own prompt.
    pub fn apply_startup(&mut self, explicit_url: bool) {
        if self.settings.restore_tabs {
            return;
        }
        let tab = if explicit_url {
            self.tabs.remove(self.active)
        } else {
            let tab = Tab::deferred(self.next, String::new());
            self.next += 1;
            tab
        };
        self.tabs.retain(|tab| tab.pinned);
        self.active = self.tabs.len();
        self.tabs.push(tab);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::{Options, Profile};
    use crate::tests::{click, narrow};
    use rune::Mods;

    const PAGE: &str = "https://docs.test/intro";

    fn options(args: &[&str]) -> Options {
        Options::parse(args.iter().map(|s| s.to_string())).unwrap()
    }

    fn launch(root: &std::path::Path, args: &[&str]) -> State {
        let options = options(args);
        let mut s = State::new();
        s.prepare(Profile::named(root, &options).unwrap(), &options)
            .unwrap();
        s.begin_session();
        s
    }

    fn press(rt: &mut rune::Runtime<State>, key: Key, mods: Mods) {
        rt.key(KeyEvent { key, mods });
        rt.frame(0.016);
    }

    #[test]
    fn appearance_follows_the_system_until_you_choose() {
        let dir = tempfile::tempdir().unwrap();
        let s = launch(dir.path(), &[]);
        assert_eq!(s.settings.theme, Theme::System);
        let mut rt = narrow(s);
        rt.set_viewport((420., 700.), 1.);
        rt.frame(0.);
        assert!(rt.find("blank-page").is_none());
        rt.set_system_dark(true);
        rt.frame(0.);
        assert!(rt.find("blank-page").is_some());

        click(&mut rt, "menu");
        click(&mut rt, "menu-settings");
        click(&mut rt, "theme-light");
        assert_eq!(rt.state.settings.theme, Theme::Light);
        assert!(rt.find("blank-page").is_none());
        rt.set_system_dark(false);
        click(&mut rt, "theme-dark");
        assert!(rt.find("blank-page").is_some());
        drop(rt);

        let s = launch(dir.path(), &[]);
        assert_eq!(s.settings.theme, Theme::Dark);
        drop(s);
        assert_eq!(Theme::from("sepia".to_owned()), Theme::System);
    }

    #[test]
    fn a_dark_blank_page_still_takes_clicks() {
        let mut s = State::new();
        s.settings.theme = Theme::Dark;
        let mut rt = narrow(s);
        let focused = |rt: &rune::Runtime<State>| {
            rt.elements()
                .into_iter()
                .find(|e| e.focused)
                .and_then(|e| e.key)
        };
        click(&mut rt, "address");
        assert_eq!(focused(&rt).as_deref(), Some("address"));
        click(&mut rt, "blank-page");
        assert_eq!(focused(&rt).as_deref(), Some("page"));
    }

    #[test]
    fn typed_words_search_and_addresses_navigate() {
        let search = |text| resolve(text, SearchEngine::DuckDuckGo).unwrap();
        for (text, query) in [
            ("rust", "rust"),
            ("  two words ", "two+words"),
            ("C++ & C#?", "C%2B%2B+%26+C%23%3F"),
            ("3.14", "3.14"),
            ("error: not found", "error%3A+not+found"),
            ("std::fmt", "std%3A%3Afmt"),
            ("site:docs.test intro", "site%3Adocs.test+intro"),
            (".net tutorial", ".net+tutorial"),
            ("either / or", "either+%2F+or"),
            ("AC/DC lyrics", "AC%2FDC+lyrics"),
            (
                "info on https://docs.test",
                "info+on+https%3A%2F%2Fdocs.test",
            ),
            ("@someone", "%40someone"),
        ] {
            assert_eq!(search(text), format!("https://duckduckgo.com/?q={query}"));
        }
        for (text, url) in [
            ("example.org", "https://example.org/"),
            ("example.org/a b", "https://example.org/a%20b"),
            (
                "example.org/My File.pdf",
                "https://example.org/My%20File.pdf",
            ),
            ("localhost", "https://localhost/"),
            ("intranet:8080/x", "https://intranet:8080/x"),
            ("intranet/", "https://intranet/"),
            ("127.0.0.1", "https://127.0.0.1/"),
            ("[::1]:3000", "https://[::1]:3000/"),
            ("http://rust", "http://rust/"),
            ("about:blank", "about:blank"),
        ] {
            assert_eq!(search(text), url);
            assert_eq!(resolve(text, SearchEngine::AddressOnly).unwrap(), url);
        }
        assert_eq!(
            resolve("rust", SearchEngine::AddressOnly).unwrap(),
            "https://rust/"
        );
        assert!(resolve("two words", SearchEngine::AddressOnly).is_err());
        assert!(resolve(&"a ".repeat(MAX_QUERY), SearchEngine::Google).is_err());
    }

    #[test]
    fn other_schemes_credentials_and_files_never_become_searches() {
        for engine in SearchEngine::ALL {
            for text in [
                "",
                "javascript:alert(1)",
                "JavaScript: alert('two words')",
                "\"javascript:alert(1)\"",
                "file:///etc/passwd",
                "file:/etc/passwd",
                "open file:///Users/me/notes.txt",
                "data:text/html,hello world",
                "mailto:me@mail.test",
                "chrome://settings",
                "view-source:https://docs.test/",
                "someapp:open the door",
                "ftp://files.test/a b",
                "/etc/passwd",
                "/Users/me/My File.pdf",
                "'/Users/me/My File.pdf'",
                "~/.ssh/id_rsa",
                "../secret notes",
                "Documents/My File.pdf",
                "My Documents/Team Notes.txt",
                "'Notes/Meeting minutes.md'",
                "Notes/Team/Meeting minutes",
                r"Documents\My File.pdf",
                "C:\\Users\\me\\a b.txt",
                "C:/Users/me/a.txt",
                "\\\\server\\share",
                "https://me:secret@docs.test/",
                "https://me:my secret@docs.test/",
                "https://two words/",
                "me:secret@docs.test",
                "123:secret@docs.test",
                "me@docs.test",
                "log in to https://me:secret@docs.test/",
                "log in as me:secret@docs.test",
            ] {
                assert!(resolve(text, engine).is_err(), "{engine:?} {text}");
            }
        }
    }

    #[test]
    fn older_newer_and_saved_preferences_load() {
        let root = tempfile::tempdir().unwrap();
        let profile = Profile::named(root.path(), &options(&[])).unwrap();
        assert_eq!(profile.load().unwrap().settings, Settings::default());
        let file = profile.root.join("preferences.json");
        std::fs::write(&file, r#"{"bookmarks":[],"show_bookmarks":false}"#).unwrap();
        let old = profile.load().unwrap();
        assert!(!old.show_bookmarks);
        assert_eq!(old.settings, Settings::default());
        std::fs::write(
            &file,
            r#"{"bookmarks":[],"show_bookmarks":true,"search_engine":"future","restore_tabs":false}"#,
        )
        .unwrap();
        let new = profile.load().unwrap().settings;
        assert_eq!(new.search_engine, SearchEngine::AddressOnly);
        assert!(!new.restore_tabs && new.record_history && new.share_site_data);
        for search_engine in SearchEngine::ALL {
            let settings = Settings {
                theme: Theme::Dark,
                search_engine,
                restore_tabs: false,
                record_history: false,
                share_site_data: false,
                separate_sites: ["example.com".into()].into(),
            };
            profile.save(&[], true, &settings).unwrap();
            assert_eq!(profile.load().unwrap().settings, settings);
        }
    }

    #[test]
    fn panel_changes_apply_and_persist() {
        let root = tempfile::tempdir().unwrap();
        let mut rt = narrow(launch(root.path(), &[]));
        rt.set_viewport((900., 700.), 1.);
        rt.frame(0.);
        click(&mut rt, "menu");
        click(&mut rt, "menu-settings");
        click(&mut rt, "theme-dark");
        click(&mut rt, "search-duckduckgo");
        for key in [
            "setting-restore",
            "setting-bookmarks",
            "setting-history",
            "setting-site-data",
        ] {
            click(&mut rt, key);
        }
        assert!(rt.find("bookmarks").is_none());
        press(&mut rt, Key::Escape, Mods::NONE);
        assert!(rt.state.menu.is_none());
        drop(rt);
        let s = launch(root.path(), &[]);
        assert!(!s.show_bookmarks);
        assert_eq!(
            s.settings,
            Settings {
                theme: Theme::Dark,
                search_engine: SearchEngine::DuckDuckGo,
                restore_tabs: false,
                record_history: false,
                share_site_data: false,
                separate_sites: Default::default(),
            }
        );
    }

    #[test]
    fn page_information_keeps_one_site_separate_and_remembers_it() {
        if !crate::firefox::AVAILABLE {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let mut rt = narrow(launch(root.path(), &[]));
        for separate in [true, false, true] {
            let tab = rt.state.active;
            rt.state.tabs[tab].url = "https://mail.example.co.uk/inbox".into();
            click(&mut rt, "site");
            click(&mut rt, "separate-site");
            let sites = &rt.state.settings.separate_sites;
            assert_eq!(sites.contains("example.co.uk"), separate);
        }
        drop(rt);
        let s = launch(root.path(), &[]);
        assert!(s.settings.separate_sites.contains("example.co.uk"));
    }

    #[test]
    fn shortcut_opens_the_panel_and_its_controls_fit_a_small_window() {
        let mut rt = narrow(State::new());
        click(&mut rt, "page");
        press(&mut rt, Key::Command(','), Mods::CMD);
        assert!(matches!(rt.state.menu, Some(Menu::Settings)));
        for key in ["search-address-only", "setting-restore", "settings-close"] {
            assert!(rt.find(key).is_some(), "{key}");
        }
        press(&mut rt, Key::Down, Mods::NONE);
        assert_eq!(rt.state.settings.search_engine, SearchEngine::DuckDuckGo);
        click(&mut rt, "settings-close");
        assert!(rt.state.menu.is_none());
    }

    #[test]
    fn enter_searches_but_saved_items_only_open_addresses() {
        let mut s = State::new();
        s.set_search_engine(SearchEngine::DuckDuckGo);
        s.bookmarks.push(Bookmark {
            title: "Damaged".into(),
            url: "two words".into(),
            favicon: None,
        });
        let mut rt = narrow(s);
        click(&mut rt, "address");
        press(&mut rt, Key::Text("two words".into()), Mods::NONE);
        press(&mut rt, Key::Enter, Mods::NONE);
        assert!(rt.state.error.is_none());
        press(&mut rt, Key::Command('l'), Mods::CMD);
        press(&mut rt, Key::Text("javascript:alert(1)".into()), Mods::NONE);
        press(&mut rt, Key::Enter, Mods::NONE);
        assert_eq!(rt.state.error.take().as_deref(), Some(NOT_WEB));
        rt.state.open_bookmark(0, &mut Tx::default());
        assert!(rt.state.error.is_some());
    }

    #[test]
    fn startup_can_begin_fresh_or_with_only_the_launch_url() {
        let root = tempfile::tempdir().unwrap();
        let mut s = launch(root.path(), &[]);
        s.tabs = vec![Tab::deferred(1, PAGE.into()), Tab::deferred(2, PAGE.into())];
        s.checkpoint();
        s.session.finish(true);
        drop(s);

        let mut s = launch(root.path(), &[]);
        assert_eq!(s.tabs.len(), 2);
        s.toggle_restore_tabs();
        s.session.finish(true);
        drop(s);

        let mut s = launch(root.path(), &["example.org"]);
        assert_eq!(s.tabs.len(), 1);
        assert_eq!(s.tab().url, "https://example.org/");
        assert!(!s.tab().restoring);
        s.session.finish(true);
        drop(s);

        let s = launch(root.path(), &[]);
        assert_eq!(s.tabs.len(), 1);
        assert!(s.tab().url.is_empty() && !s.tab().restoring);
        assert!(s.next > s.tab().id);
    }

    #[test]
    fn pinned_tabs_survive_a_fresh_start() {
        let root = tempfile::tempdir().unwrap();
        let mut s = launch(root.path(), &[]);
        s.toggle_restore_tabs();
        s.tabs = vec![Tab::deferred(1, PAGE.into()), Tab::deferred(2, PAGE.into())];
        s.tabs[0].pinned = true;
        s.checkpoint();
        s.session.finish(true);
        drop(s);
        for (args, url) in [(vec![], ""), (vec!["example.org"], "https://example.org/")] {
            let mut s = launch(root.path(), &args);
            assert_eq!(s.tabs.len(), 2);
            assert!(s.tabs[0].pinned && s.tabs[0].url == PAGE);
            assert_eq!((s.active, s.tab().url.as_str()), (1, url));
            assert_ne!(s.tabs[0].id, s.tabs[1].id);
            s.session.finish(true);
        }
    }

    #[test]
    fn a_crash_still_offers_recovery_when_startup_is_fresh() {
        let root = tempfile::tempdir().unwrap();
        let mut s = launch(root.path(), &[]);
        s.toggle_restore_tabs();
        s.tabs = vec![Tab::deferred(1, PAGE.into())];
        s.checkpoint();
        drop(s);
        let s = launch(root.path(), &[]);
        assert!(s.tab().url.is_empty());
        assert_eq!(s.session.pending.as_ref().unwrap().len(), 1);
    }

    #[test]
    fn pausing_history_keeps_old_visits_and_ignores_new_ones() {
        let mut s = State::new();
        s.tabs[0].visit_id = s.settings.record(&mut s.visits, PAGE, "Docs");
        assert!(s.tabs[0].visit_id.is_some());
        s.toggle_record_history();
        assert!(s.tabs[0].visit_id.is_none());
        assert!(
            s.settings
                .record(&mut s.visits, "https://other.test/", "")
                .is_none()
        );
        assert_eq!(s.visits.entries.len(), 1);
        s.toggle_record_history();
        assert!(
            s.settings
                .record(&mut s.visits, "https://other.test/", "")
                .is_some()
        );
    }
}
