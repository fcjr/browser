//! A profile owns its Chromium data, stable unpacked extension path and Rune preferences.
//! Keep the lock until the Chromium host exits, including during normal window teardown.
use crate::{Bookmark, destination, settings::Settings};
use serde::{Deserialize, Serialize};
use std::{
    env, fs, io,
    path::{Path, PathBuf},
};
use tempfile::{NamedTempFile, TempDir};

pub struct Options {
    pub name: String,
    pub temporary: bool,
    pub ublock: bool,
    pub firefox: bool,
    pub url: Option<String>,
}

fn invalid(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message)
}

impl Options {
    pub fn parse(args: impl IntoIterator<Item = String>) -> io::Result<Self> {
        let mut args = args.into_iter();
        let mut name = None;
        let mut url = None;
        let mut temporary = false;
        let mut ublock = true;
        let mut firefox = false;
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--profile" if name.is_none() => {
                    name = Some(args.next().ok_or_else(|| invalid("Missing profile name"))?);
                }
                "--temporary" => temporary = true,
                "--no-ublock" => ublock = false,
                "--firefox" if crate::firefox::AVAILABLE => firefox = true,
                _ if !arg.starts_with('-') && url.is_none() => {
                    url = Some(destination(&arg).ok_or_else(|| invalid("Invalid start URL"))?);
                }
                _ => {
                    return Err(invalid(
                        "Usage: browser [--profile NAME | --temporary] [--no-ublock] [--firefox] [URL]",
                    ));
                }
            }
        }
        if temporary && name.is_some() {
            return Err(invalid(
                "Choose either a named profile or a temporary session",
            ));
        }
        let name = name
            .unwrap_or_else(|| "default".into())
            .to_ascii_lowercase();
        if name.starts_with('-')
            || name.is_empty()
            || name.len() > 64
            || !name
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_'))
        {
            return Err(invalid(
                "Use 1–64 letters, digits, underscores or hyphens for a profile name",
            ));
        }
        Ok(Self {
            name,
            temporary,
            ublock,
            firefox,
            url,
        })
    }
}

#[derive(Serialize, Deserialize)]
pub struct Preferences {
    pub bookmarks: Vec<Bookmark>,
    pub show_bookmarks: bool,
    #[serde(flatten)]
    pub settings: Settings,
}

pub struct Profile {
    pub root: PathBuf,
    pub label: String,
    lock: fs::File,
    temporary: Option<TempDir>,
}

impl Drop for Profile {
    fn drop(&mut self) {
        // A process that is just starting briefly shares this file, so closing
        // it here may not release the lock.
        let _ = self.lock.unlock();
    }
}

impl Profile {
    pub fn open(options: &Options) -> io::Result<Self> {
        if options.temporary {
            let tmp = tempfile::tempdir()?;
            return Self::lock(tmp.path().to_owned(), "Temporary session".into(), Some(tmp));
        }
        let data = env::var_os("BROWSER_DATA_DIR")
            .map(PathBuf::from)
            .or_else(|| dirs::data_local_dir().map(|d| d.join("dev.fcjr.browser")))
            .ok_or_else(|| invalid("Cannot locate app data. Set BROWSER_DATA_DIR."))?;
        if !data.is_absolute() {
            return Err(invalid("BROWSER_DATA_DIR must be an absolute path"));
        }
        Self::named(&data, options)
    }

    pub fn named(data: &Path, options: &Options) -> io::Result<Self> {
        Self::lock(
            data.join("profiles")
                .join(format!("profile-{}", options.name)),
            format!("Profile · {}", options.name),
            None,
        )
    }

    fn lock(path: PathBuf, label: String, temporary: Option<TempDir>) -> io::Result<Self> {
        let mut dir = fs::DirBuilder::new();
        dir.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            dir.mode(0o700);
        }
        dir.create(&path)?;
        // Use the same canonical spelling as Chromium for the extension ID.
        #[cfg(not(windows))]
        let path = path.canonicalize()?;
        let lock = fs::File::options()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(path.join("browser.lock"))?;
        lock.try_lock().map_err(|e| match e {
            fs::TryLockError::WouldBlock => io::Error::new(
                io::ErrorKind::WouldBlock,
                "This profile is already open. Close its window or choose another --profile.",
            ),
            fs::TryLockError::Error(err) => err,
        })?;
        dir.create(path.join("chromium"))?;
        Ok(Self {
            root: path,
            label,
            lock,
            temporary,
        })
    }

    pub fn is_temporary(&self) -> bool {
        self.temporary.is_some()
    }

    pub fn load(&self) -> io::Result<Preferences> {
        match fs::read(self.root.join("preferences.json")) {
            Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
            Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(Preferences {
                bookmarks: Vec::new(),
                show_bookmarks: true,
                settings: Settings::default(),
            }),
            Err(err) => Err(err),
        }
    }

    pub fn save(
        &self,
        bookmarks: &[Bookmark],
        show_bookmarks: bool,
        settings: &Settings,
    ) -> io::Result<()> {
        let mut tmp = NamedTempFile::new_in(&self.root)?;
        serde_json::to_writer(
            &mut tmp,
            &serde_json::json!({
                "bookmarks": bookmarks,
                "show_bookmarks": show_bookmarks,
                "theme": settings.theme,
                "search_engine": settings.search_engine,
                "restore_tabs": settings.restore_tabs,
                "record_history": settings.record_history,
                "share_site_data": settings.share_site_data,
                "separate_sites": settings.separate_sites,
            }),
        )?;
        tmp.as_file().sync_all()?;
        tmp.persist(self.root.join("preferences.json"))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> io::Result<Options> {
        Options::parse(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn ordinary_launch_uses_saved_data_and_ublock() {
        let options = parse(&[]).unwrap();
        assert_eq!(options.name, "default");
        assert!(!options.temporary && options.ublock);
        let work = parse(&["--profile", "Work-1", "example.org"]).unwrap();
        assert_eq!(work.name, "work-1");
        assert_eq!(work.url.as_deref(), Some("https://example.org/"));
        let temp = parse(&["--temporary", "--no-ublock"]).unwrap();
        assert!(temp.temporary && !temp.ublock);
        let profile = Profile::open(&temp).unwrap();
        let dir = profile.root.clone();
        drop(profile);
        assert!(!dir.exists());
    }

    #[test]
    fn profile_names_are_single_components() {
        for invalid in [
            "",
            ".",
            "../outside",
            "/data",
            "one/two",
            "a\\b",
            "--temporary",
        ] {
            assert!(parse(&["--profile", invalid]).is_err());
        }
        assert!(parse(&["--temporary", "--profile", "other"]).is_err());
    }

    #[test]
    fn exclusive_lock_and_atomic_settings_are_per_profile() {
        let root = tempfile::tempdir().unwrap();
        let open = |name| Profile::named(root.path(), &parse(&["--profile", name]).unwrap());
        let profile = open("one").unwrap();
        assert!(matches!(open("ONE"), Err(e) if e.kind() == io::ErrorKind::WouldBlock));
        profile.save(&[], false, &Settings::default()).unwrap();
        assert!(open("two").unwrap().load().unwrap().show_bookmarks);
        drop(profile);
        let reopened = open("one").unwrap();
        assert!(!reopened.load().unwrap().show_bookmarks);
        let file = reopened.root.join("preferences.json");
        fs::write(&file, b"invalid").unwrap();
        assert!(reopened.load().is_err());
        assert_eq!(fs::read(file).unwrap(), b"invalid");
    }
}
