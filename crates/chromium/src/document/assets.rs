//! Large draft data stays off the Rune command pipe. Only the browser
//! process chooses filenames. Never interpret a page string as a path.
use super::*;
use browser_protocol::{
    Attachment,
    document::{ASSET_DIRECTORY, MAX_ASSET_BYTES, asset_name},
};
use std::{
    fs,
    io::{self, Read, Write},
    path::PathBuf,
    sync::{OnceLock, mpsc},
};

const PROFILE_LIMIT: u64 = 128 * 1024 * 1024;

fn directory() -> io::Result<PathBuf> {
    let root = std::env::var_os("BROWSER_CHROMIUM_PROFILE")
        .map(PathBuf::from)
        .ok_or_else(|| io::Error::other("missing profile"))?;
    let dir = root
        .parent()
        .ok_or_else(|| io::Error::other("missing profile"))?
        .join(ASSET_DIRECTORY);
    fs::create_dir_all(&dir)?;
    if !dir.symlink_metadata()?.is_dir() {
        return Err(io::Error::other("invalid asset directory"));
    }
    Ok(dir)
}

fn store(prefix: &str, data: &str) -> io::Result<String> {
    let dir = directory()?;
    let mut bytes = data.len() as u64;
    for item in fs::read_dir(&dir)? {
        let item = item?;
        if asset_name(&item.file_name().to_string_lossy()) {
            bytes = bytes.saturating_add(item.metadata()?.len());
            if bytes > PROFILE_LIMIT {
                return Err(io::Error::other("draft storage full"));
            }
        }
    }
    let mut f = tempfile::Builder::new()
        .prefix(prefix)
        .rand_bytes(24)
        .tempfile_in(dir)?;
    f.write_all(data.as_bytes())?;
    f.as_file().sync_all()?;
    let (_, path) = f.keep()?;
    Ok(path.file_name().unwrap().to_string_lossy().into_owned())
}

fn load(asset: &str) -> io::Result<String> {
    if !asset_name(asset) {
        return Err(io::Error::other("invalid asset"));
    }
    let path = directory()?.join(asset);
    let info = path.symlink_metadata()?;
    if !info.is_file() || info.len() > MAX_ASSET_BYTES as u64 {
        return Err(io::Error::other("invalid draft data"));
    }
    let mut data = String::new();
    fs::File::open(path)?
        .take(MAX_ASSET_BYTES as u64)
        .read_to_string(&mut data)?;
    Ok(data)
}

struct Job {
    tab: TabId,
    sequence: i32,
    token: i32,
    frame: String,
    key: String,
    upload: Option<String>,
}

fn enqueue(job: Job) -> Result<(), Job> {
    static QUEUE: OnceLock<mpsc::SyncSender<Job>> = OnceLock::new();
    QUEUE
        .get_or_init(|| {
            let (tx, rx) = mpsc::sync_channel::<Job>(4);
            thread::spawn(move || {
                for job in rx {
                    let result = match job.upload {
                        Some(data) => store(
                            if job.key.starts_with("upload-") {
                                "upload-"
                            } else {
                                "image-"
                            },
                            &data,
                        ),
                        None => load(&job.key),
                    };
                    let mut task = Complete::new(
                        job.tab,
                        job.sequence,
                        job.token,
                        job.frame,
                        job.key,
                        result.unwrap_or_default(),
                    );
                    if post_task(ThreadId::UI, Some(&mut task)) == 0 {
                        break;
                    }
                }
            });
            tx
        })
        .try_send(job)
        .map_err(|e| match e {
            mpsc::TrySendError::Full(job) | mpsc::TrySendError::Disconnected(job) => job,
        })
}

wrap_task! {
    struct Complete { tab: TabId, sequence:i32, token:i32, frame:String, key:String, result:String }
    impl Task {
        fn execute(&self) {
            PAGES.with_borrow(|pages| {
                let Some(page) = pages.get(&self.tab) else {return};
                let ch = &page.documents;
                if self.sequence != ch.sequence.get() {return;}
                let Some(frame) = page.browser.frame_by_identifier(Some(&self.frame.as_str().into())) else {return};
                let Some(path) = ch.bound_path(&frame,self.token) else {return};
                if asset_name(&self.key) {
                    if !ch.has_asset(&path, &self.key) {return;}
                } else if asset_name(&self.result) {
                    ch.issued.borrow_mut().insert((self.token, self.result.clone()));
                }
                transmit(&frame,ProcessId::RENDERER,MEDIA,self.token,&[&self.key,&self.result]);
            });
        }
    }
}

impl Channel {
    pub(super) fn bound_path(&self, frame: &Frame, token: i32) -> Option<Vec<FrameKey>> {
        if frame.is_main() != 0 {
            return (token == self.sequence.get() && self.main_matches(frame)).then(Vec::new);
        }
        self.receive_child(frame, token, None)
    }

    fn has_asset(&self, path: &[FrameKey], asset: &str) -> bool {
        self.document
            .borrow()
            .as_ref()
            .is_some_and(|d| d.for_frame(path).assets().any(|s| s == asset))
    }

    pub(super) fn transfer(&self, frame: &Frame, token: i32, key: &str, data: Option<String>) {
        let job = Job {
            tab: self.id,
            sequence: self.sequence.get(),
            token,
            frame: id(frame),
            key: key.to_owned(),
            upload: data,
        };
        if enqueue(job).is_err() {
            transmit(frame, ProcessId::RENDERER, MEDIA, token, &[key, ""]);
        }
    }

    pub(super) fn store_asset(&self, frame: &Frame, token: i32, key: &str, data: String) {
        let Some(number) = key
            .strip_prefix("upload-")
            .or_else(|| key.strip_prefix("image-"))
        else {
            return;
        };
        if number.len() > 10
            || number.parse::<u32>().is_err()
            || data.is_empty()
            || data.len() > MAX_ASSET_BYTES
            || self.issued.borrow().len() >= 128
        {
            return;
        }
        self.transfer(frame, token, key, Some(data));
    }

    pub(super) fn send_bind(&self, frame: &Frame, token: i32, document: Document) {
        // Do not send even the display filename before approval.
        let mut visible = document.clone();
        for field in &mut visible.fields {
            if field.kind == "attachment" {
                field.value.clear();
            }
        }
        transmit(
            frame,
            ProcessId::RENDERER,
            BIND,
            token,
            &[&url(frame), &visible.encode()],
        );
        for field in document.fields {
            let Some(asset) = field.asset else { continue };
            if field.kind == "attachment" {
                if let Some((_, origin)) = self.path(frame) {
                    let label = field
                        .value
                        .chars()
                        .filter(|c| {
                            !c.is_control()
                                && !matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
                        })
                        .take(96)
                        .collect();
                    send(
                        self.id,
                        Event::Attachment(Attachment {
                            sequence: self.sequence.get(),
                            token,
                            asset,
                            origin,
                            label,
                        }),
                        &[],
                    );
                }
            } else {
                self.transfer(frame, token, &asset, None);
            }
        }
    }

    pub fn choose(&self, browser: &Browser, request: Attachment, allow: bool) {
        if request.sequence != self.sequence.get() || !request.asset.starts_with("upload-") {
            return;
        }
        let frame = if request.token > 0 {
            browser.main_frame()
        } else {
            self.children
                .borrow()
                .iter()
                .find(|(_, b)| b.token == request.token)
                .and_then(|(id, _)| browser.frame_by_identifier(Some(&id.as_str().into())))
        };
        let Some(frame) = frame else { return };
        let Some(path) = self.bound_path(&frame, request.token) else {
            return;
        };
        if !self.has_asset(&path, &request.asset) {
            return;
        }
        if allow {
            self.transfer(&frame, request.token, &request.asset, None);
        } else {
            // Commit Discard in the browser, even if the renderer is stalled.
            // A subsequent renderer snapshot cannot reintroduce this handle.
            if let Some(document) = self.document.borrow_mut().as_mut() {
                let mut record = document.for_frame(&path);
                record
                    .fields
                    .retain(|field| field.asset.as_ref() != Some(&request.asset));
                document.update_frame(&path, record);
                send(
                    self.id,
                    Event::Document(request.sequence, document.clone()),
                    &[],
                );
            }
            transmit(
                &frame,
                ProcessId::RENDERER,
                MEDIA,
                request.token,
                &[&request.asset, ""],
            );
        }
    }
}
