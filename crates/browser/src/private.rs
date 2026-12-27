//! A private window is an independent Rune tree in this app. Its entire
//! Chromium host, including cookies, caches and uBlock, has a fresh profile.
use super::*;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT: AtomicU64 = AtomicU64::new(1);

impl State {
    pub fn is_private(&self) -> bool {
        self.private_key.is_some()
    }

    pub(super) fn private_state(ublock: bool) -> std::io::Result<State> {
        let mut state = State::new();
        let mut options = profile::Options::parse(["--temporary".into()])?;
        options.ublock = ublock;
        let mut profile = profile::Profile::open(&options)?;
        profile.label = "Private window".into();
        state.private_key = Some(format!("private-{}", NEXT.fetch_add(1, Ordering::Relaxed)));
        state.prepare(profile, &options)?;
        Ok(state)
    }

    pub fn open_private(&mut self) {
        self.menu = None;
        self.dismiss_popup();
        match Self::private_state(self.extensions.ublock().is_some()) {
            Ok(mut state) => {
                state.settings.theme = self.settings.theme;
                state.settings.search_engine = self.settings.search_engine;
                state.settings.record_history = self.settings.record_history;
                state.settings.share_site_data = self.settings.share_site_data;
                state.settings.separate_sites = self.settings.separate_sites.clone();
                let key = state.private_key.clone().unwrap();
                rune::open_window(rune::WindowSpec::from_app(key, browser_app(state)));
            }
            Err(e) => self.error = Some(format!("Could not open a private window ({e})")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_menu_creates_independent_window_specs() {
        let mut rt = crate::tests::narrow(State::new());
        for _ in 0..2 {
            crate::tests::click(&mut rt, "menu");
            crate::tests::click(&mut rt, "menu-private");
            assert!(rt.state.menu.is_none() && !rt.state.is_private());
        }
        let windows = rune::windows::take_opened();
        assert_eq!(windows.len(), 2);
        assert_ne!(windows[0].key(), windows[1].key());
        assert!(
            windows
                .iter()
                .all(|w| w.key().starts_with("private-") && !w.is_shared())
        );
    }

    #[test]
    fn private_windows_have_independent_profiles_and_no_recovery_files() {
        let mut first = State::private_state(true).unwrap();
        let second = State::private_state(false).unwrap();
        let root = first.profile.as_ref().unwrap().root.clone();
        assert_ne!(root, second.profile.as_ref().unwrap().root);
        assert_ne!(first.private_key, second.private_key);
        assert!(first.extensions.ublock().is_some() && second.extensions.ublock().is_none());
        first.begin_session();
        first.tabs[0].url = "https://private.test/".into();
        first.toggle_bookmark();
        first.visits.record("https://private.test/", "Private");
        first.checkpoint();
        assert!(!first.session.saving());
        assert!(second.bookmarks.is_empty() && second.visits.entries.is_empty());
        for name in ["preferences.json", "history.sqlite3", "session.json"] {
            assert!(!root.join(name).exists());
        }
        let mut rt = crate::tests::narrow(first);
        rt.set_viewport((360., 600.), 1.);
        rt.frame(0.);
        assert!(rt.find("private-badge").is_some());
        crate::tests::click(&mut rt, "menu");
        assert!(rt.find("menu-private").is_some());
        crate::tests::click(&mut rt, "menu-settings");
        assert!(rt.find("setting-restore").is_none());
        crate::tests::click(&mut rt, "search-brave");
        assert_eq!(
            rt.state.settings.search_engine,
            settings::SearchEngine::Brave
        );
        assert_eq!(
            second.settings.search_engine,
            settings::SearchEngine::AddressOnly
        );
        assert!(!root.join("preferences.json").exists());
        drop(rt);
        assert!(!root.exists());
        assert!(second.profile.as_ref().unwrap().root.exists());
    }
}
