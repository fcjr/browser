//! Local, synchronous completions. No page or network requests while typing.
use super::*;
use std::collections::HashMap;

const MAX_RESULTS: usize = 6;

#[derive(Default)]
pub struct Suggestions {
    pub items: Vec<Suggestion>,
    pub selected: Option<usize>,
}

pub struct Suggestion {
    pub title: String,
    pub url: String,
    pub tab: Option<TabId>,
    pub bookmark: bool,
}

#[derive(Default)]
struct Candidate<'a> {
    title: &'a str,
    tab: Option<TabId>,
    bookmark: bool,
    visits: usize,
    latest: i64,
}

fn without_scheme(url: &str) -> &str {
    url.split_once("://").map_or(url, |(_, rest)| rest)
}

// Only extend what the user typed. Never insert a different scheme, a
// query string, or a fragment. A host prefix completes just the origin.
fn complete(typed: &str, url: &str) -> Option<String> {
    if without_scheme(typed).is_empty() {
        return None;
    }
    let value = if typed.contains("://") {
        url
    } else {
        url.strip_prefix("https://")?
    };
    let end = if without_scheme(typed).contains('/') {
        value.find(['?', '#']).unwrap_or(value.len())
    } else {
        value.len() - without_scheme(value).len() + without_scheme(value).find('/')?
    };
    let prefix = value.get(..typed.len())?;
    (typed.len() < end && prefix.eq_ignore_ascii_case(typed))
        .then(|| format!("{typed}{}", &value[typed.len()..end]))
}

impl State {
    fn matches_for(&self, query: &str) -> Vec<Suggestion> {
        let query = query.trim().to_lowercase();
        let words: Vec<_> = query.split_whitespace().collect();
        let matches = |haystack: &str| words.iter().all(|word| haystack.contains(word));
        let mut urls: HashMap<&str, Candidate> = HashMap::new();
        for entry in &self.visits.entries {
            if matches(&entry.search) {
                let candidate = urls.entry(&entry.url).or_default();
                if candidate.visits == 0 {
                    candidate.title = &entry.title;
                    candidate.latest = entry.id;
                }
                candidate.visits += 1;
                if query.is_empty() && urls.len() == MAX_RESULTS {
                    break;
                }
            }
        }
        if !query.is_empty() {
            for saved in &self.bookmarks {
                if history::web_url(&saved.url).is_some()
                    && (urls.contains_key(saved.url.as_str())
                        || matches(&history::searchable(&saved.url, &saved.title)))
                {
                    let candidate = urls.entry(&saved.url).or_default();
                    candidate.bookmark = true;
                    candidate.title = &saved.title;
                }
            }
            for tab in &self.tabs {
                if tab.id != self.tab().id
                    && history::web_url(&tab.url).is_some()
                    && (urls.contains_key(tab.url.as_str())
                        || matches(&history::searchable(&tab.url, &tab.title)))
                {
                    let candidate = urls.entry(&tab.url).or_default();
                    candidate.tab = Some(tab.id);
                    candidate.title = &tab.title;
                }
            }
        }
        let mut ranked: Vec<_> = urls
            .into_iter()
            .map(|(url, candidate)| {
                let host_path = without_scheme(url);
                let prefix = |text: &str| {
                    text.get(..query.len())
                        .is_some_and(|s| s.eq_ignore_ascii_case(&query))
                };
                let quality = if query.is_empty() {
                    0
                } else if host_path.trim_end_matches('/').eq_ignore_ascii_case(&query)
                    || url == query
                {
                    4
                } else if prefix(host_path) || (query.contains("://") && prefix(url)) {
                    3
                } else if prefix(host_path.trim_start_matches("www.")) || prefix(candidate.title) {
                    2
                } else {
                    1
                };
                let score = (
                    quality,
                    candidate.tab.is_some(),
                    candidate.bookmark,
                    if query.is_empty() {
                        0
                    } else {
                        candidate.visits.min(8)
                    },
                    candidate.latest,
                );
                (score, url, candidate)
            })
            .collect();
        type Score = (u8, bool, bool, usize, i64);
        let order = |a: &(Score, &str, Candidate), b: &(Score, &str, Candidate)| {
            b.0.cmp(&a.0).then_with(|| a.1.cmp(b.1))
        };
        if ranked.len() > MAX_RESULTS {
            ranked.select_nth_unstable_by(MAX_RESULTS, order);
            ranked.truncate(MAX_RESULTS);
        }
        ranked.sort_unstable_by(order);
        ranked
            .into_iter()
            .map(|(_, url, c)| Suggestion {
                url: url.to_owned(),
                title: c.title.to_owned(),
                tab: c.tab,
                bookmark: c.bookmark,
            })
            .collect()
    }

    pub fn address_changed(&mut self, tx: &mut Tx) {
        let typed = &self.tab().address.text;
        let items = if typed.trim().is_empty() {
            Vec::new()
        } else {
            self.matches_for(typed)
        };
        let edit = &mut self.tabs[self.active].address;
        let end = edit.text.len();
        if tx.input_cause() == Some(rune::InputCause::Typed)
            && edit.anchor == end
            && edit.focus == end
            && !edit.is_composing()
            && let Some(first) = items.first()
            && let Some(completion) = complete(&edit.text, &first.url)
        {
            edit.amend_text(completion);
            edit.set_selection(end, edit.text.len());
        }
        self.suggestions = Suggestions {
            items,
            selected: None,
        };
        tx.scroll_key_to("suggestion-0", 0.);
    }

    pub fn choose_suggestion(&mut self, index: usize, tx: &mut Tx) {
        let suggestions = std::mem::take(&mut self.suggestions);
        let Some(item) = suggestions.items.get(index) else {
            return;
        };
        if let Some(id) = item.tab
            && let Some(i) = self
                .tabs
                .iter()
                .position(|t| t.id == id && t.url == item.url)
        {
            let tab = &mut self.tabs[self.active];
            tab.address = TextEdit::new(tab.url.clone());
            self.select(i);
            tx.focus("page", false);
        } else {
            self.tabs[self.active].address = TextEdit::new(item.url.clone());
            self.navigate(tx);
        }
    }

    // Only an explicit Enter in the address bar can become a search.
    fn submit_address(&mut self, tx: &mut Tx) {
        self.suggestions = Default::default();
        match settings::resolve(&self.tab().address.text, self.settings.search_engine) {
            Ok(url) => {
                self.error = None;
                self.current(Command::Navigate(url));
                tx.focus("page", false);
            }
            Err(message) => self.error = Some(message.into()),
        }
    }

    pub fn address_key(&mut self, event: &KeyEvent, tx: &mut Tx) -> bool {
        if self.tab().address.is_composing() {
            return false;
        }
        match event.key {
            Key::Down | Key::Up if event.mods.is_empty() => {
                if self.suggestions.items.is_empty() {
                    self.suggestions.items = self.matches_for(&self.tab().address.text);
                }
                let count = self.suggestions.items.len();
                if count == 0 {
                    return false;
                }
                let index = match (&event.key, self.suggestions.selected) {
                    (Key::Down, selected) => selected.map_or(0, |i| (i + 1) % count),
                    (_, selected) => (selected.unwrap_or(0) + count - 1) % count,
                };
                self.suggestions.selected = Some(index);
                tx.scroll_into_view(format!("suggestion-{index}"));
            }
            Key::Enter => {
                if let Some(i) = self.suggestions.selected {
                    self.choose_suggestion(i, tx);
                } else {
                    self.submit_address(tx);
                }
            }
            Key::Escape => {
                self.suggestions = Default::default();
                let tab = &mut self.tabs[self.active];
                tab.address = TextEdit::new(tab.url.clone());
                tx.focus("page", false);
            }
            _ => return false,
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{click, narrow};
    use rune::{Mods, Runtime};

    const ONE: &str = "https://browser.test/docs/intro?token=abc#section";
    const TWO: &str = "https://second.test/hello";

    fn press(rt: &mut Runtime<State>, key: Key, mods: Mods) {
        rt.key(KeyEvent { key, mods });
        rt.frame(0.016);
    }

    fn fixture() -> Runtime<State> {
        let mut s = State::new();
        s.visits.record(ONE, "Browser docs");
        s.visits.record(TWO, "Sample tab");
        s.tabs.push(Tab::deferred(2, TWO.into()));
        s.next = 3;
        s.bookmarks.push(Bookmark {
            title: "Manual".into(),
            url: ONE.into(),
            favicon: None,
        });
        let mut rt = narrow(s);
        rt.set_viewport((900., 600.), 1.);
        rt.frame(0.);
        click(&mut rt, "address");
        rt
    }

    #[test]
    fn typing_selects_only_the_suggested_suffix_and_backspace_cancels_it() {
        let mut rt = fixture();
        let viewport = rt.state.viewport;
        press(&mut rt, Key::Text("br".into()), Mods::NONE);
        let edit = &rt.state.tab().address;
        assert_eq!(edit.text, "browser.test");
        assert_eq!((edit.anchor, edit.focus), (2, 12));
        assert!(rt.find("suggestion-0").is_some());
        assert_eq!(rt.state.suggestions.items.len(), 1);
        assert!(rt.state.suggestions.items[0].bookmark);
        press(&mut rt, Key::Text("o".into()), Mods::NONE);
        assert_eq!(rt.state.tab().address.anchor, 3);
        press(&mut rt, Key::Backspace, Mods::NONE);
        assert_eq!(rt.state.tab().address.text, "bro");
        assert_eq!(rt.state.viewport, viewport);
        press(&mut rt, Key::Escape, Mods::NONE);
        assert!(rt.find("suggestions").is_none());
        assert_eq!(rt.state.tab().address.text, "");
        assert_eq!(
            complete("browser.test/do", ONE).as_deref(),
            Some("browser.test/docs/intro")
        );
        assert_eq!(complete("browser.test/docs/intro?", ONE), None);
        assert_eq!(complete("br", "http://browser.test/"), None);
    }

    #[test]
    fn rows_navigate_or_switch_and_blur_dismisses_the_list() {
        let mut rt = fixture();
        press(&mut rt, Key::Text("manual".into()), Mods::NONE);
        assert_eq!(rt.state.tab().address.text, "manual");
        click(&mut rt, "suggestion-0");
        assert_eq!(rt.state.tab().address.text, ONE);
        assert!(rt.find("suggestions").is_none());
        press(&mut rt, Key::Command('l'), Mods::CMD);
        press(&mut rt, Key::Text("seco".into()), Mods::NONE);
        assert_eq!(rt.state.suggestions.items.len(), 1);
        assert_eq!(rt.state.suggestions.items[0].tab, Some(2));
        press(&mut rt, Key::Down, Mods::NONE);
        assert_eq!(rt.state.suggestions.selected, Some(0));
        press(&mut rt, Key::Enter, Mods::NONE);
        assert_eq!(rt.state.tab().id, 2);
        assert_eq!(rt.state.tabs.len(), 2);
        assert!(rt.find("suggestions").is_none());
        press(&mut rt, Key::Command('l'), Mods::CMD);
        press(&mut rt, Key::Text("bro".into()), Mods::NONE);
        click(&mut rt, "page");
        assert!(rt.find("suggestions").is_none());
    }

    #[test]
    fn ranks_prefix_above_title_and_limits_recent_unique_urls() {
        let mut s = State::new();
        s.visits.record(ONE, "Browser docs");
        for i in 0..10 {
            let url = format!("https://example.test/{i}");
            s.visits.record(&url, "Browser");
            s.visits.record(&url, "Browser");
        }
        let items = s.matches_for("browser");
        assert_eq!(items.len(), MAX_RESULTS);
        assert_eq!(items[0].url, ONE);
        assert_eq!(items[1].url, "https://example.test/9");
        let items = s.matches_for("");
        assert_eq!(items.len(), MAX_RESULTS);
        assert_eq!(items[1].url, "https://example.test/8");
    }
}
