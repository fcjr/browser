//! Downloads wait for Rune to choose a file. Chromium never picks a location,
//! shows a dialog or opens a finished file.
use super::*;
use browser_protocol::{Download, DownloadAction, DownloadState};

// A page can request downloads without a click. Refuse a flood of prompts.
const MAX_WAITING: usize = 16;
const MAX_TEXT: usize = 2048;
const STAGING: &str = "Pending Downloads";

/// Chromium starts receiving before the user answers. Keep those bytes in the
/// profile instead of the default ~/Downloads, and clear any left by a crash.
pub fn configure_profile() -> Result<(), String> {
    let context = request_context_get_global_context().ok_or("missing Chromium context")?;
    let root = CefString::from(&context.cache_path()).to_string();
    if root.is_empty() {
        return Err("missing Chromium profile path".into());
    }
    let staging = std::path::Path::new(&root).join(STAGING);
    match std::fs::remove_dir_all(&staging) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e.to_string()),
        _ => {}
    }
    std::fs::create_dir(&staging).map_err(|e| e.to_string())?;
    let mut value = value_create().ok_or("cannot create preference value")?;
    let path = staging.to_str().ok_or("invalid Chromium profile path")?;
    value.set_string(Some(&path.into()));
    let mut error = CefString::from("");
    if context.set_preference(
        Some(&"download.default_directory".into()),
        Some(&mut value),
        Some(&mut error),
    ) == 0
    {
        return Err(error.to_string());
    }
    Ok(())
}

struct Entry {
    info: Download,
    // Dropping an unanswered callback cancels the download.
    consent: Option<BeforeDownloadCallback>,
    path: Option<String>,
}

/// CEF can call back into this map while handling a request. Never hold a
/// borrow across a CEF call or while dropping a callback.
#[derive(Default)]
pub struct Transfers {
    entries: RefCell<HashMap<u32, Entry>>,
    /// CEF offers these before it asks for a path. Keep them from the start, so
    /// a cancel right after the answer still reaches Chromium.
    controls: RefCell<HashMap<u32, DownloadItemCallback>>,
}

impl Transfers {
    pub fn dispatch(&self, tab: TabId, id: u32, action: DownloadAction) {
        match action {
            DownloadAction::Save(path) => {
                let consent = self.entries.borrow_mut().get_mut(&id).and_then(|entry| {
                    let consent = entry.consent.take()?;
                    entry.path = Some(path.clone());
                    Some(consent)
                });
                if let Some(consent) = consent {
                    consent.cont(Some(&path.as_str().into()), 0);
                }
            }
            DownloadAction::Cancel => {
                let entry = self.entries.borrow_mut().remove(&id);
                let control = self.controls.borrow_mut().remove(&id);
                if let Some(entry) = entry {
                    cancel(tab, entry, control);
                }
            }
            DownloadAction::Pause | DownloadAction::Resume => {
                // CEF spins while pausing a download that has no path yet.
                let answered = self
                    .entries
                    .borrow()
                    .get(&id)
                    .is_some_and(|entry| entry.consent.is_none());
                let control = self
                    .controls
                    .borrow()
                    .get(&id)
                    .filter(|_| answered)
                    .cloned();
                match control {
                    Some(control) if action == DownloadAction::Pause => control.pause(),
                    Some(control) => control.resume(),
                    None => {}
                }
            }
        }
    }

    /// CEF stops reporting progress when a browser closes but lets its
    /// downloads run on. End them here so none can finish out of sight.
    pub fn close(&self, tab: TabId) {
        let entries = self.entries.take();
        let mut controls = self.controls.take();
        for (id, entry) in entries {
            cancel(tab, entry, controls.remove(&id));
        }
    }
}

fn cancel(tab: TabId, entry: Entry, control: Option<DownloadItemCallback>) {
    let Entry {
        mut info, consent, ..
    } = entry;
    if let Some(control) = control {
        control.cancel();
    }
    drop(consent);
    info.speed = 0;
    info.state = DownloadState::Cancelled;
    send(tab, Event::Download(info), &[]);
}

fn short(value: &str) -> String {
    value.chars().take(MAX_TEXT).collect()
}

fn describe(item: &DownloadItem, name: String, state: DownloadState) -> Download {
    Download {
        id: item.id(),
        name,
        url: short(&CefString::from(&item.url()).to_string()),
        received: item.received_bytes().max(0) as u64,
        total: item.total_bytes().max(0) as u64,
        speed: if state == DownloadState::Active {
            item.current_speed().max(0) as u64
        } else {
            0
        },
        state,
    }
}

// Match GetDownloadResumeMode in Chromium, which CEF doesn't expose.
fn interruption(reason: DownloadInterruptReason, url: &str) -> DownloadState {
    use DownloadInterruptReason as R;
    let message = match reason {
        R::FILE_NO_SPACE => "Not enough disk space",
        R::FILE_ACCESS_DENIED => "No permission to write the file",
        R::FILE_NAME_TOO_LONG => "File name is too long",
        R::FILE_TOO_LARGE => "File is too large for this disk",
        R::FILE_VIRUS_INFECTED | R::FILE_BLOCKED | R::FILE_SECURITY_CHECK_FAILED => {
            "Blocked by a security check"
        }
        R::NETWORK_FAILED
        | R::NETWORK_TIMEOUT
        | R::NETWORK_DISCONNECTED
        | R::NETWORK_SERVER_DOWN => "Connection lost",
        R::SERVER_UNAUTHORIZED | R::SERVER_FORBIDDEN => "The server denied access",
        R::SERVER_BAD_CONTENT => "File not found on the server",
        R::SERVER_CERT_PROBLEM => "The server’s certificate is invalid",
        R::SERVER_CONTENT_LENGTH_MISMATCH => "The server sent an incomplete file",
        _ => "Download failed",
    };
    let permanent = matches!(
        reason,
        R::NONE
            | R::NETWORK_INVALID_REQUEST
            | R::FILE_VIRUS_INFECTED
            | R::FILE_BLOCKED
            | R::FILE_SECURITY_CHECK_FAILED
            | R::FILE_SAME_AS_SOURCE
            | R::SERVER_BAD_CONTENT
            | R::SERVER_UNAUTHORIZED
            | R::SERVER_FORBIDDEN
            | R::SERVER_CERT_PROBLEM
            | R::SERVER_CROSS_ORIGIN_REDIRECT
            | R::USER_CANCELED
            | R::USER_SHUTDOWN
    );
    DownloadState::Failed {
        reason: message.into(),
        resumable: !permanent && (url.starts_with("http://") || url.starts_with("https://")),
    }
}

wrap_download_handler! {
    pub struct Handler { tab: TabId, transfers: Local<Transfers> }
    impl DownloadHandler {
        fn can_download(&self, _browser: Option<&mut Browser>, _url: Option<&CefString>,
            _method: Option<&CefString>) -> i32 {
            1
        }

        fn on_before_download(&self, _browser: Option<&mut Browser>, item: Option<&mut DownloadItem>,
            name: Option<&CefString>, callback: Option<&mut BeforeDownloadCallback>) -> i32 {
            // Returning 1 without keeping the callback cancels the download.
            let (Some(item), Some(callback)) = (item, callback) else { return 1 };
            let id = item.id();
            // Chromium asks again when it retries an interrupted download.
            let approved = self.transfers.entries.borrow().get(&id).and_then(|e| e.path.clone());
            if let Some(path) = approved {
                callback.cont(Some(&path.as_str().into()), 0);
                return 1;
            }
            let name = name.map(|n| short(&n.to_string())).unwrap_or_default();
            // Chromium starts installing a package as soon as it finishes.
            if CefString::from(&item.mime_type()).to_string() == "application/x-chrome-extension" {
                let state = DownloadState::Failed {
                    reason: "Extension packages can’t be downloaded".into(),
                    resumable: false,
                };
                send(self.tab, Event::Download(describe(item, name, state)), &[]);
                return 1;
            }
            let waiting = self.transfers.entries.borrow().values()
                .filter(|e| e.consent.is_some()).count();
            if waiting >= MAX_WAITING { return 1; }
            let info = describe(item, name, DownloadState::Waiting);
            let old = self.transfers.entries.borrow_mut().insert(id, Entry {
                info: info.clone(), consent: Some(callback.clone()), path: None,
            });
            drop(old);
            send(self.tab, Event::Download(info), &[]);
            1
        }

        fn on_download_updated(&self, _browser: Option<&mut Browser>, item: Option<&mut DownloadItem>,
            callback: Option<&mut DownloadItemCallback>) {
            let Some(item) = item else { return };
            let id = item.id();
            let ended = item.is_complete() != 0 || item.is_canceled() != 0;
            let old = {
                let mut controls = self.transfers.controls.borrow_mut();
                match callback {
                    Some(control) if !ended => controls.insert(id, control.clone()),
                    _ => controls.remove(&id),
                }
            };
            drop(old);
            let mut entries = self.transfers.entries.borrow_mut();
            let Some(entry) = entries.get_mut(&id) else { return };
            let state = if item.is_complete() != 0 {
                DownloadState::Complete
            } else if item.is_canceled() != 0 {
                DownloadState::Cancelled
            } else if item.is_interrupted() != 0 {
                interruption(item.interrupt_reason(), &entry.info.url)
            } else if entry.consent.is_some() {
                DownloadState::Waiting
            } else if item.is_paused() != 0 {
                DownloadState::Paused
            } else {
                DownloadState::Active
            };
            let info = describe(item, entry.info.name.clone(), state);
            entry.info = info.clone();
            let ended = ended.then(|| entries.remove(&id));
            drop(entries);
            drop(ended);
            send(self.tab, Event::Download(info), &[]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_offers_retry_when_chromium_can_resume() {
        let resumable = |reason, url| match interruption(reason, url) {
            DownloadState::Failed { resumable, .. } => resumable,
            other => panic!("{other:?}"),
        };
        let web = "https://files.test/a";
        assert!(resumable(DownloadInterruptReason::NETWORK_FAILED, web));
        assert!(resumable(DownloadInterruptReason::FILE_NO_SPACE, web));
        assert!(!resumable(DownloadInterruptReason::SERVER_FORBIDDEN, web));
        assert!(!resumable(
            DownloadInterruptReason::FILE_VIRUS_INFECTED,
            web
        ));
        assert!(!resumable(
            DownloadInterruptReason::NETWORK_FAILED,
            "blob:https://files.test/a"
        ));
    }
}
