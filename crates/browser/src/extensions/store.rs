//! The extensions in a profile. Each has one ID here, and a copy per engine.
use super::package::Package;
use crate::firefox::Engine;
use browser_protocol::{ExtensionPackage, ICON_SIDE, is_extension_id};
use rune::Pixels;
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::mpsc::{Receiver, TryRecvError, channel},
    thread,
    time::Duration,
};
use tempfile::TempDir;

pub const UBLOCK: &str = "uBlock0@raymondhill.net";
const UBLOCK_IN_CHROME_STORE: &str = "cjpalhdlnbpafiamejdnhcphjbkeiagm";
const STAGING: &str = ".adding-";
const MAX_DOWNLOAD: u64 = 256 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Extension {
    pub id: String,
    pub gecko: String,
    pub name: String,
    pub version: String,
    pub enabled: bool,
    pub button: bool,
    pub options: Option<String>,
    /// The store page that this came from.
    #[serde(default)]
    pub source: Option<String>,
    /// Listed, but turned off by `--no-ublock` for this launch.
    #[serde(skip)]
    pub hidden: bool,
    #[serde(skip)]
    pub icon: Option<Pixels>,
    /// Why each engine could not load it.
    #[serde(skip)]
    pub problems: [Option<String>; 2],
}

impl Extension {
    pub fn is_ublock(&self) -> bool {
        self.gecko == UBLOCK
    }

    pub fn on(&self) -> bool {
        self.enabled && !self.hidden
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    File(PathBuf),
    Chrome(String),
    Mozilla(String),
}

impl Source {
    /// Recognize an extension's page in either store.
    pub fn page(url: &str) -> Option<Self> {
        let url = url::Url::parse(url)
            .ok()
            .filter(|u| u.scheme() == "https")?;
        let parts: Vec<_> = url
            .path_segments()?
            .filter(|part| !part.is_empty())
            .collect();
        match (url.host_str()?, parts.as_slice()) {
            ("chromewebstore.google.com", ["detail", rest @ ..])
            | ("chrome.google.com", ["webstore", "detail", rest @ ..]) => rest
                .iter()
                .take(2)
                .find(|part| is_extension_id(part))
                .map(|id| Self::Chrome((*id).into())),
            ("addons.mozilla.org", [_, "firefox", "addon", slug, ..]) => {
                Some(Self::Mozilla((*slug).into()))
            }
            _ => None,
        }
    }

    pub fn key(&self) -> Option<String> {
        match self {
            Self::File(_) => None,
            Self::Chrome(id) => Some(format!("chrome:{id}")),
            Self::Mozilla(slug) => Some(format!("mozilla:{slug}")),
        }
    }

    fn open(&self) -> Result<Package, String> {
        match self {
            Self::File(path) => Package::open(path),
            Self::Chrome(id) => {
                let bytes = download(&format!(
                    "https://clients2.google.com/service/update2/crx?response=redirect&prodversion=158.0.0.0&acceptformat=crx3&x=id%3D{id}%26installsource%3Dondemand%26uc"
                ))?;
                if bytes.is_empty() {
                    return Err("The Chrome Web Store has no download for this extension".into());
                }
                let package = Package::read(bytes)?;
                if package.id != *id {
                    return Err("The Chrome Web Store sent a different extension".into());
                }
                Ok(package)
            }
            Self::Mozilla(slug) => {
                let mut api =
                    url::Url::parse("https://addons.mozilla.org/api/v5/addons/addon/").unwrap();
                let slug = percent_decoded(slug);
                api.path_segments_mut()
                    .unwrap()
                    .pop_if_empty()
                    .push(&slug)
                    .push("");
                let details: serde_json::Value =
                    serde_json::from_slice(&download(api.as_str())?)
                        .map_err(|_| "Firefox Add-ons sent an unreadable reply")?;
                if details["type"] != "extension" {
                    return Err("Only extensions can be added, not themes".into());
                }
                let file = &details["current_version"]["file"];
                let hash = file["hash"]
                    .as_str()
                    .and_then(|h| h.strip_prefix("sha256:"));
                let (url, hash) = file["url"]
                    .as_str()
                    .zip(hash)
                    .filter(|(url, _)| url.starts_with("https://addons.mozilla.org/"))
                    .ok_or("Firefox Add-ons has no download for this extension")?;
                let bytes = download(url)?;
                if hex(&bytes) != hash {
                    return Err("The download from Firefox Add-ons was damaged".into());
                }
                Package::read(bytes)
            }
        }
    }
}

fn percent_decoded(text: &str) -> String {
    url::form_urlencoded::parse(format!("s={}", text.replace('+', "%2B")).as_bytes())
        .next()
        .map_or_else(String::new, |(_, value)| value.into_owned())
}

fn hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    use std::fmt::Write;
    Sha256::digest(bytes)
        .iter()
        .fold(String::new(), |mut text, byte| {
            let _ = write!(text, "{byte:02x}");
            text
        })
}

fn download(url: &str) -> Result<Vec<u8>, String> {
    let agent = ureq::Agent::config_builder()
        .https_only(true)
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_global(Some(Duration::from_secs(300)))
        .user_agent("Mozilla/5.0")
        .build()
        .new_agent();
    agent
        .get(url)
        .call()
        .and_then(|mut reply| {
            reply
                .body_mut()
                .with_config()
                .limit(MAX_DOWNLOAD)
                .read_to_vec()
        })
        .map_err(|e| match e {
            ureq::Error::StatusCode(404) => "This extension is not in the store anymore".into(),
            e => format!("The download failed ({e})"),
        })
}

/// An extension that is ready to install once the user agrees.
pub struct Staged {
    folder: TempDir,
    pub extension: Extension,
    pub warnings: Vec<String>,
    /// The version that this one replaces.
    pub replaces: Option<String>,
}

/// More access that an extension asked for while it was running.
pub struct Request {
    pub engine: Engine,
    pub token: u64,
    pub id: String,
    pub warnings: Vec<String>,
}

#[derive(Default)]
pub struct Extensions {
    pub list: Vec<Extension>,
    root: PathBuf,
    job: Option<Receiver<Result<Staged, String>>>,
    pub pending: Option<Staged>,
    pub requests: Vec<Request>,
    pub problem: Option<String>,
    /// The extension whose removal needs confirmation.
    pub removing: Option<String>,
}

impl Extensions {
    pub fn load(root: &Path, ublock: bool) -> io::Result<Self> {
        let mut this = Self {
            root: root.to_owned(),
            ..Default::default()
        };
        let file = this.home().join("list.json");
        let saved = match fs::read(&file) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                this.problem = Some(format!(
                    "The extension list was damaged and is now empty ({e})"
                ));
                let _ = fs::rename(&file, file.with_extension("damaged.json"));
                Vec::new()
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        this.list.push(Extension {
            id: super::ublock_folder(root)?.1,
            gecko: UBLOCK.into(),
            name: "uBlock Origin".into(),
            version: String::new(),
            enabled: true,
            button: true,
            options: Some("dashboard.html".into()),
            source: None,
            hidden: !ublock,
            icon: None,
            problems: Default::default(),
        });
        for extension in saved {
            let extension: Extension = extension;
            if extension.is_ublock() {
                this.list[0].enabled = extension.enabled;
            } else if is_extension_id(&extension.id) && this.get(&extension.id).is_none() {
                this.list.push(extension);
            }
        }
        for i in 0..this.list.len() {
            this.list[i].icon = fs::read(this.icon_file(&this.list[i]))
                .ok()
                .and_then(pixels);
        }
        // An interrupted install leaves its staging folder.
        for entry in fs::read_dir(this.home()).into_iter().flatten().flatten() {
            if entry.file_name().to_string_lossy().starts_with(STAGING) {
                let _ = fs::remove_dir_all(entry.path());
            }
        }
        Ok(this)
    }

    fn home(&self) -> PathBuf {
        self.root.join("extensions")
    }

    fn icon_file(&self, extension: &Extension) -> PathBuf {
        if extension.is_ublock() {
            self.root.join("uBlock0.icon")
        } else {
            self.home().join(&extension.id).join("icon")
        }
    }

    /// Everything to show the user.
    pub fn visible(&self) -> impl Iterator<Item = &Extension> {
        self.list.iter().filter(|e| !e.hidden)
    }

    pub fn get(&self, id: &str) -> Option<&Extension> {
        self.list.iter().find(|e| e.id == id)
    }

    fn get_mut(&mut self, id: &str) -> Option<&mut Extension> {
        self.list.iter_mut().find(|e| e.id == id)
    }

    pub fn ublock(&self) -> Option<&Extension> {
        self.list.iter().find(|e| e.is_ublock() && e.on())
    }

    pub fn package(&self, extension: &Extension, engine: Engine) -> ExtensionPackage {
        let path = match (extension.is_ublock(), engine) {
            (true, Engine::Chromium) => self.root.join("uBlock0.chromium"),
            (true, Engine::Firefox) => self.root.join("uBlock0.firefox.xpi"),
            (false, Engine::Chromium) => self.home().join(&extension.id).join("chromium"),
            (false, Engine::Firefox) => self.home().join(&extension.id).join("firefox.xpi"),
        };
        ExtensionPackage {
            id: extension.id.clone(),
            gecko: extension.gecko.clone(),
            version: extension.version.clone(),
            path: path.to_string_lossy().into_owned(),
            enabled: extension.on(),
        }
    }

    /// The complete list for an engine that is about to start.
    pub fn packages(&mut self, engine: Engine) -> Vec<ExtensionPackage> {
        let packages: Vec<_> = self.list.iter().map(|e| self.package(e, engine)).collect();
        for (extension, package) in self.list.iter_mut().zip(&packages) {
            // uBlock's files are refreshed when an engine starts.
            let missing = !extension.is_ublock() && !Path::new(&package.path).exists();
            extension.problems[engine as usize] =
                missing.then(|| "Its files are missing. Remove it and add it again.".into());
        }
        packages
    }

    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    pub fn has(&self, source: &Source) -> bool {
        let key = source.key();
        self.list.iter().any(|e| {
            e.source == key
                || matches!(source, Source::Chrome(id) if *id == e.id)
                || (e.is_ublock()
                    && match source {
                        Source::Chrome(id) => id == UBLOCK_IN_CHROME_STORE,
                        Source::Mozilla(slug) => slug == "ublock-origin",
                        Source::File(_) => false,
                    })
        })
    }

    pub fn prepare(&mut self, source: Source, wake: rune::Waker) {
        if self.busy() {
            return;
        }
        self.problem = None;
        self.pending = None;
        let (sender, job) = channel();
        self.job = Some(job);
        let home = self.home();
        thread::spawn(move || {
            let _ = sender.send(stage(&source, &home));
            wake();
        });
    }

    /// Collect the finished download. Returns whether anything changed.
    pub fn poll(&mut self) -> bool {
        let Some(job) = &self.job else { return false };
        match job.try_recv() {
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                self.problem = Some("The extension could not be read".into());
            }
            Ok(Err(e)) => self.problem = Some(e),
            Ok(Ok(mut staged)) => {
                staged.replaces = self
                    .get(&staged.extension.id)
                    .map(|old| old.version.clone());
                self.pending = Some(staged);
            }
        }
        self.job = None;
        true
    }

    /// Move the approved files into place. Returns the extension's ID.
    pub fn install(&mut self) -> Result<String, String> {
        let Some(staged) = self.pending.take() else {
            return Err("There is no extension to add".into());
        };
        let id = staged.extension.id.clone();
        let target = self.home().join(&id);
        let old = staged.folder.path().join("previous");
        let failed = |e: io::Error| format!("Could not save this extension ({e})");
        let replaced = target.exists();
        if replaced {
            fs::rename(&target, &old).map_err(failed)?;
        }
        if let Err(e) = fs::rename(staged.folder.path().join("package"), &target) {
            if replaced {
                let _ = fs::rename(old, target);
            }
            return Err(failed(e));
        }
        match self.get_mut(&id) {
            Some(old) => *old = staged.extension,
            None => self.list.push(staged.extension),
        }
        self.save()?;
        Ok(id)
    }

    pub fn set_enabled(&mut self, id: &str, enabled: bool) -> Result<(), String> {
        if let Some(extension) = self.get_mut(id) {
            extension.enabled = enabled;
            extension.problems = Default::default();
        }
        self.save()
    }

    pub fn remove(&mut self, id: &str) -> Result<(), String> {
        self.list.retain(|e| e.is_ublock() || e.id != id);
        self.requests.retain(|r| r.id != id);
        self.save()?;
        if self.get(id).is_none() && is_extension_id(id) {
            fs::remove_dir_all(self.home().join(id))
                .map_err(|e| format!("Could not delete the extension’s files ({e})"))?;
        }
        Ok(())
    }

    /// Keep one icon for tabs that have not reported theirs.
    pub fn remember_icon(&mut self, id: &str, rgba: Vec<u8>) {
        let Some(i) = self.list.iter().position(|e| e.id == id) else {
            return;
        };
        if self.list[i].icon.is_none() {
            let _ = fs::write(self.icon_file(&self.list[i]), &rgba);
            self.list[i].icon = pixels(rgba);
        }
    }

    pub fn report(&mut self, id: &str, engine: Engine, error: Option<String>) {
        if let Some(extension) = self.get_mut(id) {
            extension.problems[engine as usize] = error;
        }
    }

    fn save(&self) -> Result<(), String> {
        let write = || -> io::Result<()> {
            fs::create_dir_all(self.home())?;
            let mut file = tempfile::NamedTempFile::new_in(self.home())?;
            serde_json::to_writer_pretty(&mut file, &self.list)?;
            file.as_file().sync_all()?;
            file.persist(self.home().join("list.json"))?;
            Ok(())
        };
        write().map_err(|e| format!("Could not save the extension list ({e})"))
    }
}

pub fn pixels(rgba: Vec<u8>) -> Option<Pixels> {
    let size = (ICON_SIDE * ICON_SIDE * 4) as usize;
    (rgba.len() == size).then(|| Pixels::from_rgba(ICON_SIDE, ICON_SIDE, rgba))
}

fn stage(source: &Source, home: &Path) -> Result<Staged, String> {
    let package = source.open()?;
    if package.gecko == UBLOCK || package.id == UBLOCK_IN_CHROME_STORE {
        return Err("uBlock Origin is already included".into());
    }
    let failed = |e: io::Error| format!("Could not save this extension ({e})");
    fs::create_dir_all(home).map_err(failed)?;
    let folder = tempfile::Builder::new()
        .prefix(STAGING)
        .tempdir_in(home)
        .map_err(failed)?;
    package.write(&folder.path().join("package"))?;
    Ok(Staged {
        folder,
        warnings: package.warnings,
        replaces: None,
        extension: Extension {
            id: package.id,
            gecko: package.gecko,
            name: package.name,
            version: package.version,
            enabled: true,
            button: package.button,
            options: package.options,
            source: source.key(),
            hidden: false,
            icon: None,
            problems: Default::default(),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "eimadpbcbfnmbkopoojfekhnkhdbieeh";

    fn source(root: &Path, version: &str) -> Source {
        let folder = root.join("source");
        fs::create_dir_all(&folder).unwrap();
        fs::write(
            folder.join("manifest.json"),
            format!(
                r#"{{"manifest_version": 3, "name": "Sample", "version": "{version}", "action": {{}},
                    "permissions": ["history"]}}"#
            ),
        )
        .unwrap();
        Source::File(folder)
    }

    fn add(all: &mut Extensions, source: Source) -> Result<String, String> {
        all.prepare(source, std::sync::Arc::new(|| {}));
        while !all.poll() {
            thread::sleep(Duration::from_millis(1));
        }
        match all.problem.take() {
            Some(problem) => Err(problem),
            None => all.install(),
        }
    }

    #[test]
    fn store_pages_name_their_extension() {
        let page = |url: &str| Source::page(url);
        for url in [
            format!("https://chromewebstore.google.com/detail/dark-reader/{ID}?hl=en"),
            format!("https://chromewebstore.google.com/detail/{ID}"),
            format!("https://chrome.google.com/webstore/detail/dark-reader/{ID}/reviews"),
        ] {
            assert_eq!(page(&url), Some(Source::Chrome(ID.into())), "{url}");
        }
        assert_eq!(
            page("https://addons.mozilla.org/en-US/firefox/addon/darkreader/"),
            Some(Source::Mozilla("darkreader".into()))
        );
        for url in [
            "https://chromewebstore.google.com/category/extensions",
            "https://addons.mozilla.org/en-US/firefox/extensions/",
            "https://addons.mozilla.org/en-US/android/addon/darkreader/",
            "http://addons.mozilla.org/en-US/firefox/addon/darkreader/",
        ] {
            assert_eq!(page(url), None, "{url}");
        }
        let evil = format!("https://chromewebstore.google.com.evil.test/detail/a/{ID}");
        assert_eq!(page(&evil), None);
    }

    #[test]
    fn installs_survive_a_restart_and_updates_keep_the_identity() {
        let root = tempfile::tempdir().unwrap();
        let mut all = Extensions::load(root.path(), true).unwrap();
        assert!(all.ublock().is_some());
        let id = add(&mut all, source(root.path(), "1.0")).unwrap();
        for engine in [Engine::Chromium, Engine::Firefox] {
            let package = all.packages(engine).pop().unwrap();
            assert!(package.enabled && Path::new(&package.path).exists());
        }
        all.set_enabled(&id, false).unwrap();
        let ublock = all.list[0].id.clone();
        all.set_enabled(&ublock, false).unwrap();
        drop(all);

        let mut all = Extensions::load(root.path(), true).unwrap();
        assert_eq!(all.list.len(), 2);
        assert!(all.ublock().is_none() && !all.get(&id).unwrap().on());
        assert_eq!(add(&mut all, source(root.path(), "2.0")).unwrap(), id);
        assert_eq!(all.list.len(), 2);
        assert_eq!(all.get(&id).unwrap().version, "2.0");
        assert!(all.get(&id).unwrap().on());
        all.remove(&id).unwrap();
        all.remove(&ublock).unwrap();
        assert_eq!(all.list.len(), 1, "uBlock is part of the app");
        let left: Vec<_> = fs::read_dir(root.path().join("extensions"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(left, ["list.json"]);
    }

    #[test]
    fn hiding_ublock_for_one_launch_keeps_its_setting() {
        let root = tempfile::tempdir().unwrap();
        let mut all = Extensions::load(root.path(), false).unwrap();
        assert!(all.ublock().is_none() && all.visible().next().is_none());
        // Firefox still learns about it, so it keeps uBlock's data.
        assert!(!all.packages(Engine::Firefox)[0].enabled);
        add(&mut all, source(root.path(), "1.0")).unwrap();
        assert!(
            Extensions::load(root.path(), true)
                .unwrap()
                .ublock()
                .is_some()
        );
    }

    #[test]
    fn damaged_or_missing_files_do_not_stop_the_browser() {
        let root = tempfile::tempdir().unwrap();
        let mut all = Extensions::load(root.path(), true).unwrap();
        let id = add(&mut all, source(root.path(), "1.0")).unwrap();
        fs::remove_dir_all(root.path().join("extensions").join(&id)).unwrap();
        all.packages(Engine::Chromium);
        assert!(all.get(&id).unwrap().problems[Engine::Chromium as usize].is_some());
        fs::write(root.path().join("extensions/list.json"), "oops").unwrap();
        let all = Extensions::load(root.path(), true).unwrap();
        assert!(all.problem.is_some() && all.list.len() == 1);
        assert!(root.path().join("extensions/list.damaged.json").exists());
    }
}
