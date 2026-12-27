//! Downloads for this window, kept in memory only. Chromium writes into a
//! private folder beside the chosen file, which appears once it is complete.
use super::*;
use browser_protocol::{Download, DownloadAction, DownloadState};
use rune::FileDialogOptions;
use std::{
    fs, io,
    path::{Path, PathBuf},
    thread,
};
use tempfile::TempDir;

const LIMIT: usize = 100;

pub struct Saving {
    // Removes any partial file when the download ends or the window closes.
    folder: TempDir,
    target: PathBuf,
    replace: bool,
}

impl Saving {
    fn new(target: PathBuf) -> io::Result<Self> {
        let invalid = |message| io::Error::new(io::ErrorKind::InvalidInput, message);
        if !target.is_absolute() || target.file_name().is_none() {
            return Err(invalid("invalid file name"));
        }
        let parent = target.parent().ok_or_else(|| invalid("invalid folder"))?;
        // The native dialog already asked about a file that exists now. One
        // that appears later was never part of that answer.
        let replace = match fs::symlink_metadata(&target) {
            Ok(meta) if meta.is_dir() => return Err(invalid("a folder has that name")),
            Ok(_) => true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(e),
        };
        let folder = tempfile::Builder::new()
            .prefix(".browser-download-")
            .tempdir_in(parent)?;
        Ok(Self {
            folder,
            target,
            replace,
        })
    }

    fn file(&self) -> PathBuf {
        self.folder.path().join("download")
    }

    /// Chromium can create the folder again just after it reports a cancel.
    fn discard(self) {
        let path = self.folder.path().to_owned();
        drop(self);
        thread::spawn(move || {
            thread::sleep(Duration::from_secs(1));
            let _ = fs::remove_dir_all(path);
        });
    }

    fn publish(&self) -> io::Result<PathBuf> {
        let staged = self.file();
        if !fs::symlink_metadata(&staged)?.is_file() {
            return Err(io::Error::other("the downloaded file is missing"));
        }
        if self.replace {
            fs::rename(staged, &self.target)?;
            return Ok(self.target.clone());
        }
        for n in 0..1000 {
            let path = numbered(&self.target, n);
            // Claim the name first, so a rename can only replace our own file.
            match fs::File::create_new(&path) {
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
            if let Err(e) = fs::rename(&staged, &path) {
                let _ = fs::remove_file(&path);
                return Err(e);
            }
            return Ok(path);
        }
        Err(io::Error::other("too many files with that name"))
    }
}

fn numbered(path: &Path, n: usize) -> PathBuf {
    if n == 0 {
        return path.to_owned();
    }
    let mut name = path.file_stem().unwrap_or_default().to_owned();
    name.push(format!(" ({n})"));
    if let Some(extension) = path.extension() {
        name.push(".");
        name.push(extension);
    }
    path.with_file_name(name)
}

/// A server picks this name. Keep it to one visible, ordinary component.
fn file_name(name: &str) -> String {
    let clean: String = name
        .chars()
        .filter(|c| {
            !c.is_control()
                && !matches!(c, '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                    | '\u{2060}'..='\u{2069}' | '\u{feff}')
        })
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let clean = clean
        .trim_matches(|c: char| c == '.' || c.is_whitespace())
        .to_owned();
    if clean.is_empty() {
        return "download".into();
    }
    let (stem, extension) = match clean.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() && ext.len() <= 16 => (stem, format!(".{ext}")),
        _ => (clean.as_str(), String::new()),
    };
    let base = stem.split('.').next().unwrap_or_default().trim_end();
    let upper = base.to_ascii_uppercase();
    let device = matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || (upper.len() == 4
            && (upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.ends_with(|c: char| c.is_ascii_digit()));
    // Leave room for a suffix within the usual 255-byte limit.
    let end = stem.floor_char_boundary(200);
    let prefix = if device { "_" } else { "" };
    format!("{prefix}{}{extension}", &stem[..end])
}

fn source(url: &str) -> Option<String> {
    match url::Url::parse(url).ok()?.origin() {
        url::Origin::Tuple(_, host, _) => Some(host.to_string()),
        url::Origin::Opaque(_) => None,
    }
}

pub struct Item {
    pub key: u64,
    tab: TabId,
    /// Cleared when the host that issued it exits. A new host reuses IDs.
    id: Option<u32>,
    pub name: String,
    pub source: String,
    pub received: u64,
    pub total: u64,
    pub speed: u64,
    pub state: DownloadState,
    choosing: bool,
    saving: Option<Saving>,
    pub saved: Option<PathBuf>,
    pub error: Option<String>,
}

impl Item {
    pub fn running(&self) -> bool {
        matches!(
            self.state,
            DownloadState::Waiting | DownloadState::Active | DownloadState::Paused
        )
    }

    /// Received in full but not yet moved to the chosen folder.
    pub fn unpublished(&self) -> bool {
        self.state == DownloadState::Complete && self.saving.is_some()
    }

    fn finish(&mut self) {
        let Some(saving) = &self.saving else { return };
        match saving.publish() {
            Ok(path) => {
                if let Some(name) = path.file_name() {
                    self.name = name.to_string_lossy().into_owned();
                }
                self.saved = Some(path);
                self.saving = None;
                self.error = None;
            }
            Err(e) => self.error = Some(format!("Could not save ({e})")),
        }
    }
}

#[derive(Default)]
pub struct Downloads {
    /// Newest first.
    pub items: Vec<Item>,
    next: u64,
}

impl Downloads {
    pub fn receive(&mut self, tab: TabId, update: Download, page: &str) -> bool {
        let known = self
            .items
            .iter()
            .position(|item| item.tab == tab && item.id == Some(update.id));
        let index = match known {
            Some(index) => index,
            None if matches!(
                update.state,
                DownloadState::Waiting | DownloadState::Failed { .. }
            ) =>
            {
                self.next += 1;
                self.items.insert(
                    0,
                    Item {
                        key: self.next,
                        tab,
                        id: Some(update.id),
                        name: file_name(&update.name),
                        source: source(&update.url)
                            .or_else(|| source(page))
                            .unwrap_or_else(|| "this page".into()),
                        received: 0,
                        total: 0,
                        speed: 0,
                        state: DownloadState::Waiting,
                        choosing: false,
                        saving: None,
                        saved: None,
                        error: None,
                    },
                );
                if self.items.len() > LIMIT
                    && let Some(old) = self
                        .items
                        .iter()
                        .rposition(|i| !i.running() && !i.unpublished())
                {
                    self.items.remove(old);
                }
                0
            }
            None => return false,
        };
        let Some(item) = self.items.get_mut(index) else {
            return false;
        };
        item.received = update.received;
        item.total = update.total;
        item.speed = update.speed;
        // An update sent before Chromium saw the chosen file is out of date.
        if update.state == DownloadState::Waiting && item.saving.is_some() {
            return true;
        }
        item.state = update.state;
        match item.state {
            DownloadState::Complete => {
                item.id = None;
                item.finish();
            }
            DownloadState::Cancelled => {
                item.id = None;
                if let Some(saving) = item.saving.take() {
                    saving.discard();
                }
            }
            _ => {}
        }
        true
    }

    /// The host is gone, along with every transfer it owned.
    pub fn interrupt(&mut self) {
        for item in &mut self.items {
            item.id = None;
            if item.running() || matches!(item.state, DownloadState::Failed { .. }) {
                item.saving = None;
                item.speed = 0;
            }
            if item.running() {
                item.state = DownloadState::Failed {
                    reason: "Chromium stopped".into(),
                    resumable: false,
                };
            }
            if let DownloadState::Failed { resumable, .. } = &mut item.state {
                *resumable = false;
            }
        }
    }

    /// The oldest download still waiting for an answer.
    pub fn waiting(&self) -> Option<&Item> {
        self.items
            .iter()
            .rev()
            .find(|item| item.state == DownloadState::Waiting)
    }

    fn get(&mut self, key: u64) -> Option<&mut Item> {
        self.items.iter_mut().find(|item| item.key == key)
    }

    pub fn finished(&self) -> bool {
        self.items.iter().any(|i| !i.running() && !i.unpublished())
    }
}

impl State {
    pub fn open_downloads(&mut self) {
        self.dismiss_popup();
        self.menu = Some(Menu::Downloads);
    }

    pub fn receive_download(&mut self, tab: TabId, update: Download) -> bool {
        let page = self
            .tabs
            .iter()
            .find(|t| t.id == tab)
            .map(|t| t.url.clone())
            .unwrap_or_default();
        self.downloads.receive(tab, update, &page)
    }

    /// Ask where to save. This dialog is the only way a download gets a path.
    pub fn choose_download(&mut self, key: u64, tx: &mut Tx) {
        let recent = !self.is_private();
        let Some(item) = self.downloads.get(key) else {
            return;
        };
        if item.state != DownloadState::Waiting || item.choosing {
            return;
        }
        item.choosing = true;
        let options = FileDialogOptions {
            title: "Save download".into(),
            directory: dirs::download_dir(),
            file_name: Some(item.name.clone()),
            add_to_recent: recent,
            ..Default::default()
        };
        tx.save_file(options, move |s: &mut State, answer, _| {
            let Some(item) = s.downloads.get(key) else {
                return;
            };
            item.choosing = false;
            match answer {
                Ok(Some(path)) => {
                    s.save_download(key, path);
                    if s.menu.is_none() {
                        s.open_downloads();
                    }
                }
                Ok(None) => {}
                Err(e) => item.error = Some(format!("Could not ask where to save ({e})")),
            }
        });
    }

    pub fn save_download(&mut self, key: u64, target: PathBuf) {
        let Some(item) = self.downloads.get(key) else {
            return;
        };
        let (Some(id), DownloadState::Waiting) = (item.id, &item.state) else {
            return;
        };
        let prepared = Saving::new(target).and_then(|saving| {
            let path = saving
                .file()
                .into_os_string()
                .into_string()
                .map_err(|_| io::Error::other("the folder name is not valid Unicode"))?;
            Ok((saving, path))
        });
        match prepared {
            Ok((saving, path)) => {
                item.saving = Some(saving);
                item.error = None;
                item.state = DownloadState::Active;
                let tab = item.tab;
                self.send(tab, Command::Download(id, DownloadAction::Save(path)));
            }
            Err(e) => item.error = Some(format!("Could not save there ({e})")),
        }
    }

    pub fn control_download(&mut self, key: u64, action: DownloadAction) {
        if let Some(item) = self.downloads.get(key)
            && let Some(id) = item.id
        {
            let tab = item.tab;
            self.send(tab, Command::Download(id, action));
        }
    }

    pub fn retry_publish(&mut self, key: u64) {
        if let Some(item) = self.downloads.get(key)
            && item.unpublished()
        {
            item.finish();
        }
    }

    pub fn reveal_download(&mut self, key: u64, tx: &mut Tx) {
        let Some(item) = self.downloads.get(key) else {
            return;
        };
        if let Some(path) = &item.saved
            && let Err(e) = tx.reveal_path(path)
        {
            item.error = Some(format!("Could not show the file ({e})"));
        }
    }

    /// Cancel a transfer in progress. Otherwise drop it from the list.
    pub fn dismiss_download(&mut self, key: u64) {
        self.control_download(key, DownloadAction::Cancel);
        self.downloads.items.retain(|item| {
            item.key != key || matches!(item.state, DownloadState::Active | DownloadState::Paused)
        });
    }

    pub fn clear_downloads(&mut self) {
        let keys: Vec<_> = self
            .downloads
            .items
            .iter()
            .filter(|i| !i.running() && !i.unpublished())
            .map(|i| i.key)
            .collect();
        for key in keys {
            self.dismiss_download(key);
        }
    }
}

#[cfg(test)]
mod tests;
