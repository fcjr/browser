//! Profile-wide visits, separate from a tab's Back/Forward stack.
//! Search the bounded memory copy. Only the writer touches SQLite after startup.
use super::*;
use chrono::{DateTime, Local};
use rusqlite::{Connection, params};
use std::{collections::VecDeque, path::Path, sync::mpsc, thread};

const LIMIT: usize = 10_000;
pub const PAGE_SIZE: usize = 24;

pub struct Entry {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub when: DateTime<Local>,
    pub search: String,
}

impl Entry {
    fn new(id: i64, url: String, title: String, when: DateTime<Local>) -> Self {
        let search = searchable(&url, &title);
        Self {
            id,
            url,
            title,
            when,
            search,
        }
    }
}

pub fn searchable(url: &str, title: &str) -> String {
    format!("{url}\n{title}").to_lowercase()
}

pub fn web_url(url: &str) -> Option<String> {
    if url.len() > 8192 {
        return None;
    }
    session::eligible(url).filter(|u| !u.is_empty())
}

#[derive(Default)]
pub struct Panel {
    pub query: TextEdit,
    pub page: usize,
    pub confirming: bool,
}

#[derive(Default)]
pub struct Log {
    pub entries: VecDeque<Entry>,
    next: i64,
    writer: Option<Writer>,
}

enum Change {
    Add(i64, String, String, i64),
    Title(i64, String),
    Remove(i64),
    Clear,
}

struct Writer {
    queue: mpsc::Sender<Change>,
    task: thread::JoinHandle<rusqlite::Result<()>>,
}

impl Writer {
    fn start(mut db: Connection) -> std::io::Result<Self> {
        let (queue, pending) = mpsc::channel();
        let task = thread::Builder::new()
            .name("browsing-history".into())
            .spawn(move || {
                for change in pending {
                    match change {
                        Change::Add(id, url, title, when) => {
                            let tx = db.transaction()?;
                            tx.execute(
                                "INSERT INTO visits(id,url,title,visited) VALUES(?,?,?,?)",
                                params![id, url, title, when],
                            )?;
                            // IDs may have gaps after deleting individual visits.
                            tx.execute(
                                "DELETE FROM visits WHERE id <= (SELECT id FROM visits
                            ORDER BY id DESC LIMIT 1 OFFSET ?)",
                                [LIMIT as i64],
                            )?;
                            tx.commit()?;
                        }
                        Change::Title(id, title) => {
                            db.execute("UPDATE visits SET title=? WHERE id=?", params![title, id])?;
                        }
                        Change::Remove(id) => {
                            db.execute("DELETE FROM visits WHERE id=?", [id])?;
                        }
                        Change::Clear => {
                            db.execute("DELETE FROM visits", [])?;
                        }
                    }
                }
                Ok(())
            })?;
        Ok(Self { queue, task })
    }

    fn finish(self) -> Result<(), String> {
        drop(self.queue);
        self.task
            .join()
            .map_err(|_| "History writer stopped".to_owned())?
            .map_err(|e| e.to_string())
    }
}

impl Drop for Log {
    fn drop(&mut self) {
        if let Some(writer) = self.writer.take()
            && let Err(e) = writer.finish()
        {
            eprintln!("Could not save browsing history ({e})");
        }
    }
}

impl Log {
    pub fn open(root: &Path) -> Result<Self, Box<dyn std::error::Error>> {
        let db = Connection::open(root.join("history.sqlite3"))?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS visits (
            id INTEGER PRIMARY KEY, url TEXT NOT NULL, title TEXT NOT NULL, visited INTEGER NOT NULL
        )",
        )?;
        let mut log = Self::default();
        {
            let mut stmt =
                db.prepare("SELECT id,url,title,visited FROM visits ORDER BY id DESC LIMIT ?")?;
            let mut rows = stmt.query([LIMIT as i64])?;
            while let Some(row) = rows.next()? {
                let id: i64 = row.get(0)?;
                log.next = log.next.max(id);
                let Some(url) = web_url(&row.get::<_, String>(1)?) else {
                    continue;
                };
                let Some(when) = DateTime::from_timestamp(row.get(3)?, 0) else {
                    continue;
                };
                log.entries
                    .push_back(Entry::new(id, url, row.get(2)?, when.into()));
            }
        }
        log.writer = Some(Writer::start(db)?);
        Ok(log)
    }

    pub fn failure(&mut self) -> Option<String> {
        self.writer
            .take_if(|w| w.task.is_finished())?
            .finish()
            .err()
    }

    fn save(&self, change: Change) {
        if let Some(writer) = &self.writer {
            let _ = writer.queue.send(change);
        }
    }

    pub fn record(&mut self, url: &str, title: &str) -> Option<i64> {
        let url = web_url(url)?;
        self.next = self.next.checked_add(1)?;
        let id = self.next;
        let now = Local::now();
        let title: String = title.chars().take(512).collect();
        self.save(Change::Add(id, url.clone(), title.clone(), now.timestamp()));
        if self.entries.len() == LIMIT {
            self.entries.pop_back();
        }
        self.entries.push_front(Entry::new(id, url, title, now));
        Some(id)
    }

    pub fn title(&mut self, id: i64, value: &str) {
        let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) else {
            return;
        };
        let title: String = value.chars().take(512).collect();
        if title.is_empty() || entry.title == title {
            return;
        }
        entry.search = searchable(&entry.url, &title);
        entry.title = title.clone();
        self.save(Change::Title(id, title));
    }

    pub fn remove(&mut self, id: i64) {
        self.entries.retain(|e| e.id != id);
        self.save(Change::Remove(id));
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.save(Change::Clear);
    }

    pub fn matching(&self, query: &str) -> Vec<&Entry> {
        let query = query.to_lowercase();
        let words: Vec<_> = query.split_whitespace().collect();
        self.entries
            .iter()
            .filter(|e| words.iter().all(|w| e.search.contains(w)))
            .collect()
    }
}

impl State {
    pub fn open_history(&mut self, tx: &mut Tx) {
        self.dismiss_popup();
        self.menu = Some(Menu::History);
        self.history_panel = Panel::default();
        tx.focus("history-search", true);
    }

    pub fn visit_history(&mut self, id: i64, tx: &mut Tx) {
        if let Some(entry) = self.visits.entries.iter().find(|e| e.id == id) {
            self.tabs[self.active].address = TextEdit::new(entry.url.clone());
            self.menu = None;
            self.navigate(tx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{click, narrow};
    use rune::Mods;

    const PAGE: &str = "https://docs.test/intro";

    #[test]
    fn visits_persist_by_id_and_deletion_survives_late_titles() {
        let root = tempfile::tempdir().unwrap();
        let mut log = Log::open(root.path()).unwrap();
        for url in [
            "about:blank",
            "file:///test",
            "chrome://settings",
            "https://user:pass@docs.test/",
        ] {
            assert!(log.record(url, "Private").is_none());
        }
        let first = log.record(PAGE, "").unwrap();
        let second = log.record(PAGE, "").unwrap();
        log.title(first, "One");
        log.title(second, "Résumé");
        drop(log);
        let mut log = Log::open(root.path()).unwrap();
        assert_eq!(log.entries.len(), 2);
        assert_eq!(log.matching("RÉSUMÉ docs")[0].id, second);
        log.remove(second);
        log.title(second, "Gone");
        drop(log);
        let mut log = Log::open(root.path()).unwrap();
        assert_eq!(log.entries.len(), 1);
        assert_eq!(log.entries[0].title, "One");
        log.clear();
        log.title(first, "Late");
        drop(log);
        assert!(Log::open(root.path()).unwrap().entries.is_empty());
    }

    #[test]
    fn temporary_history_is_memory_only() {
        let options = profile::Options::parse(["--temporary".into()]).unwrap();
        let profile = profile::Profile::open(&options).unwrap();
        let path = profile.root.join("history.sqlite3");
        let mut s = State::new();
        s.prepare(profile, &options).unwrap();
        s.visits.record(PAGE, "Docs");
        assert_eq!(s.visits.entries.len(), 1);
        assert!(!path.exists());
    }

    #[test]
    fn menu_search_removal_pagination_and_confirmed_clear() {
        let mut s = State::new();
        let id = s.visits.record(PAGE, "First manual").unwrap();
        for i in 0..PAGE_SIZE {
            s.visits
                .record(&format!("https://example.test/{i}"), "Other");
        }
        let mut rt = narrow(s);
        click(&mut rt, "menu");
        click(&mut rt, "menu-history");
        click(&mut rt, "history-older");
        assert!(rt.find(&format!("visit-{id}")).is_some());
        click(&mut rt, "history-newer");
        click(&mut rt, "history-search");
        rt.key(KeyEvent {
            key: Key::Text("docs manual".into()),
            mods: Mods::NONE,
        });
        rt.frame(0.016);
        assert!(rt.find("history-newer").is_none());
        click(&mut rt, &format!("forget-{id}"));
        assert_eq!(rt.state.visits.entries.len(), PAGE_SIZE);
        click(&mut rt, "history-clear");
        click(&mut rt, "history-cancel");
        assert_eq!(rt.state.visits.entries.len(), PAGE_SIZE);
        click(&mut rt, "history-clear");
        click(&mut rt, "history-confirm");
        assert!(rt.state.visits.entries.is_empty());
        assert!(rt.find("history-search").is_some());
    }

    #[test]
    fn shortcut_focus_and_revisit() {
        let mut s = State::new();
        s.visits.record(PAGE, "Manual");
        s.visits.record("https://other.test/", "Another");
        let mut rt = narrow(s);
        click(&mut rt, "page");
        rt.key(KeyEvent {
            key: Key::Command(if cfg!(target_os = "macos") { 'y' } else { 'h' }),
            mods: Mods::CMD,
        });
        rt.frame(0.016);
        assert!(rt.find("history-search").is_some());
        rt.key(KeyEvent {
            key: Key::Text("manual".into()),
            mods: Mods::NONE,
        });
        rt.frame(0.016);
        assert_eq!(rt.state.history_panel.query.text, "manual");
        rt.key(KeyEvent {
            key: Key::Enter,
            mods: Mods::NONE,
        });
        rt.frame(0.016);
        assert_eq!(rt.state.tab().address.text, PAGE);
        assert!(rt.state.menu.is_none());
    }
}
