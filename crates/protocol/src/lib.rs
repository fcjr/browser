//! Inherited pipes carry one JSON line per message. Frames and favicons
//! append pixel bytes. Certificate chains append concatenated DER bytes.
//! Metal frames travel over a paired Mach port.
pub mod document;
pub use document::Document;
#[cfg(target_os = "macos")]
pub mod metal;

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::io::{self, BufRead, Read, Write};

pub type TabId = u64;
pub const MAX_SIDE: i32 = 8192;

/// Extra device pixels to cover the interval between a growing window and
/// Chromium's next paint. Only the presentation surface includes this margin.
pub const EDGE_PAD: u32 = 352;

pub fn presentation_size([width, height]: [u32; 2]) -> [u32; 2] {
    [width + EDGE_PAD, height + EDGE_PAD]
}

// CEF view and input coordinates are logical. Only the backing store scales.
pub fn viewport(width: i32, height: i32, scale: f32) -> (i32, i32, f32) {
    let scale = if scale.is_finite() {
        scale.clamp(1., 4.)
    } else {
        1.
    };
    let max = (MAX_SIDE as f32 / scale).floor() as i32;
    (width.clamp(1, max), height.clamp(1, max), scale)
}

/// Limit for one JSON message about cookies or storage.
pub const MAX_SITE_DATA: usize = 256 * 1024 * 1024;

// Chromium's native controller retains at most 50 navigation entries.
pub const MAX_HISTORY: usize = 50;

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct Visit {
    pub url: String,
    pub x: i32,
    pub y: i32,
    #[serde(default, skip_serializing_if = "Document::empty")]
    pub document: Document,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct History {
    pub entries: Vec<Visit>,
    pub index: usize,
}

impl History {
    pub fn current(&self) -> Option<&Visit> {
        self.entries.get(self.index)
    }

    pub fn navigation_only(&self) -> Self {
        Self {
            index: self.index,
            entries: self
                .entries
                .iter()
                .map(|v| Visit {
                    url: v.url.clone(),
                    x: v.x,
                    y: v.y,
                    document: Document::default(),
                })
                .collect(),
        }
    }

    pub fn creation_metadata(&self) -> String {
        serde_json::to_string(self).expect("history contains only strings and integers")
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum ToolsAction {
    Picker,
    Console,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadState {
    /// Nothing reaches a chosen folder until the user picks a file.
    Waiting,
    Active,
    Paused,
    Complete,
    Cancelled,
    Failed {
        reason: String,
        resumable: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Download {
    /// Unique within one host process.
    pub id: u32,
    /// Suggested by the server. Untrusted.
    pub name: String,
    pub url: String,
    pub received: u64,
    /// Zero when the server doesn't report a size.
    pub total: u64,
    pub speed: u64,
    pub state: DownloadState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DownloadAction {
    /// Absolute path that doesn't exist yet.
    Save(String),
    Pause,
    Resume,
    Cancel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Press {
    pub middle: bool,
    /// Two for a double click.
    pub clicks: i32,
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub meta: bool,
}

impl Default for Press {
    fn default() -> Self {
        Self {
            middle: false,
            clicks: 1,
            shift: false,
            ctrl: false,
            alt: false,
            meta: false,
        }
    }
}

/// The pointer shapes that both engines and the window can show.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Pointer {
    #[default]
    Default,
    Hand,
    Text,
    Grab,
    Grabbing,
    NotAllowed,
    Move,
    Column,
    Row,
    Horizontal,
    Vertical,
}

/// One installed extension. Both engines use the Chromium ID on the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionPackage {
    pub id: String,
    /// The ID in Firefox's manifest.
    pub gecko: String,
    pub version: String,
    /// An unpacked folder for Chromium or an .xpi file for Firefox.
    pub path: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExtensionCommand {
    /// The complete list. Firefox waits for it before the first page.
    Sync(Vec<ExtensionPackage>),
    Load(ExtensionPackage),
    Unload {
        id: String,
        remove: bool,
    },
    /// Press the toolbar button for this page. The position is in page points.
    Click {
        id: String,
        x: i32,
    },
    Options(String),
    /// Close the popup that Firefox draws over its own page.
    Dismiss,
    Permit(u64, bool),
}

/// The state of a toolbar button on one page.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExtensionAction {
    pub id: String,
    pub title: String,
    pub badge: String,
    pub color: [u8; 3],
    pub enabled: bool,
    /// Base64 of 32 by 32 RGBA pixels, or empty.
    pub icon: String,
}

pub const ICON_SIDE: u32 = 32;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ExtensionEvent {
    Action(ExtensionAction),
    /// Chromium leaves the popup's page to the window.
    Popup {
        id: String,
        url: String,
    },
    /// Firefox draws its own popup over the page.
    PopupShown(String),
    PopupHidden,
    Loaded {
        id: String,
        error: Option<String>,
    },
    Permission {
        token: u64,
        id: String,
        warnings: Vec<String>,
    },
    /// An extension activated this tab.
    Select,
    /// Someone pressed the install button on a store's page.
    Install,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Command {
    Create(String),
    /// Create an extension's popup page, which reports its own size.
    Popup(String),
    Extension(ExtensionCommand),
    Restore {
        history: History,
        viewport: (i32, i32, f32),
        layer: bool,
    },
    #[cfg(target_os = "macos")]
    CreateLayer(String),
    BindDocument(i32, Document),
    AttachmentChoice(Attachment, bool),
    Navigate(String),
    Close,
    Back,
    Forward,
    Reload,
    ReloadIgnoreCache,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    SetMuted(bool),
    Find {
        request: u64,
        text: String,
        forward: bool,
    },
    StopFinding,
    Stop,
    /// Create a windowless Chromium inspector for the specified page.
    Inspect(TabId),
    DevTools(ToolsAction),
    Certificates(u64),
    Download(u32, DownloadAction),
    PermissionDecision(u64, Option<bool>),
    ResetPermissions(String),
    /// Logical width, height, backing scale and top-left in desktop points.
    Resize(i32, i32, f32, #[serde(default)] [i32; 2]),
    Visible(bool),
    Focus(bool),
    Move(i32, i32),
    /// The boolean is true on release.
    Button(i32, i32, bool, Press),
    RightClick(i32, i32),
    MenuChoice(u64, Option<i32>),
    Wheel(i32, i32, i32, i32),
    Key(i32, u16),
    /// A JSON payload of this length follows. Keep its contents out of `Debug`.
    SiteData(usize),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MenuEntry {
    pub command: i32,
    pub label: String,
    pub enabled: bool,
    pub checked: bool,
    pub separate: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Attachment {
    pub sequence: i32,
    pub token: i32,
    pub asset: String,
    pub origin: String,
    pub label: String,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub enum Permission {
    Camera,
    Microphone,
    CameraMicrophone,
    Location,
    Notifications,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PermissionPrompt {
    pub token: u64,
    pub origin: String,
    pub kind: Permission,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Event {
    Attachment(Attachment),
    DropAttachmentPrompts(i32, i32),
    ContextMenu {
        serial: u64,
        x: i32,
        y: i32,
        items: Vec<MenuEntry>,
    },
    InspectElement,
    Download(Download),
    Permission(PermissionPrompt),
    PermissionClosed(u64),
    FindResult {
        request: u64,
        active: i32,
        count: i32,
        selection: [i32; 4],
    },
    /// Concatenated DER follows the header, leaf first. Empty means unavailable.
    Certificates {
        request: u64,
        url: String,
        protocol: String,
        sizes: Vec<usize>,
    },
    Frame(i32, i32),
    #[cfg(target_os = "macos")]
    MetalFrame,
    /// A Chromium GPU process context for the native page slot.
    #[cfg(target_os = "macos")]
    LayerContext(u32),
    Favicon(i32, i32),
    Document(i32, Document),
    Address {
        sequence: i32,
        url: String,
        index: usize,
        total: usize,
        post: bool,
        same_document: bool,
        traversal: bool,
        reload: bool,
    },
    Scroll(i32, i32),
    Title(String),
    /// The page asked for another tab through a link or script.
    Open {
        url: String,
        background: bool,
    },
    Pointer(Pointer),
    Loading(bool),
    UBlockReady,
    Extension(ExtensionEvent),
    PopupSize(i32, i32),
    /// The page or an extension closed this page.
    Closed,
    RendererGone,
    Failure(String),
    /// A JSON payload of this length follows. Keep its contents out of `Debug`.
    SiteData(usize),
}

pub fn is_extension_id(id: &str) -> bool {
    id.len() == 32 && id.bytes().all(|b| (b'a'..=b'p').contains(&b))
}

/// Set on the host by the Rune app. Only accept Chromium extension IDs.
pub fn ublock_origin() -> Option<String> {
    let id = std::env::var("BROWSER_UBLOCK_ID").ok()?;
    is_extension_id(&id).then(|| format!("chrome-extension://{id}/"))
}

impl Event {
    pub fn is_frame(&self) -> bool {
        match self {
            Self::Frame(..) => true,
            #[cfg(target_os = "macos")]
            Self::MetalFrame => true,
            _ => false,
        }
    }

    pub fn payload_size(&self) -> io::Result<usize> {
        match *self {
            Self::Certificates { ref sizes, .. } => certificate_size(sizes),
            Self::Frame(w, h) => frame_size(w, h),
            Self::SiteData(length) if length <= MAX_SITE_DATA => Ok(length),
            Self::SiteData(_) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "oversized site data",
            )),
            Self::Favicon(w, h) if w <= 64 && h <= 64 => frame_size(w, h),
            Self::Favicon(..) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "oversized favicon",
            )),
            _ => Ok(0),
        }
    }
}

pub const MAX_CERTIFICATES: usize = 64;

pub fn certificate_size(sizes: &[usize]) -> io::Result<usize> {
    let total = sizes.iter().copied().fold(0usize, usize::saturating_add);
    if sizes.len() > MAX_CERTIFICATES || sizes.contains(&0) || total > 4 * 1024 * 1024 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid certificate chain size",
        ));
    }
    Ok(total)
}

pub fn frame_size(width: i32, height: i32) -> io::Result<usize> {
    if !(1..=MAX_SIDE).contains(&width) || !(1..=MAX_SIDE).contains(&height) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid frame size",
        ));
    }
    Ok(width as usize * height as usize * 4)
}

pub fn write<T: Serialize>(mut out: impl Write, id: TabId, msg: T, bytes: &[u8]) -> io::Result<()> {
    let mut line = serde_json::to_vec(&(id, msg))?;
    line.push(b'\n');
    out.write_all(&line)?;
    out.write_all(bytes)?;
    out.flush()
}

pub fn read<T: DeserializeOwned>(input: &mut impl BufRead) -> io::Result<(TabId, T)> {
    let mut line = Vec::new();
    input.take(128 * 1024).read_until(b'\n', &mut line)?;
    if line.last() != Some(&b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "closed or oversized message",
        ));
    }
    Ok(serde_json::from_slice(&line)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preserves_message_boundaries() {
        let mut pipe = vec![];
        write(&mut pipe, 4, Event::Frame(1, 1), &[10, 0, 1, 2]).unwrap();
        write(&mut pipe, 7, Event::Title("two\nlines".into()), &[]).unwrap();
        let mut input = pipe.as_slice();
        assert!(matches!(read(&mut input), Ok((4, Event::Frame(1, 1)))));
        let mut pixel = [0; 4];
        input.read_exact(&mut pixel).unwrap();
        assert_eq!(pixel, [10, 0, 1, 2]);
        assert!(matches!(read(&mut input),Ok((7,Event::Title(t))) if t=="two\nlines"));
    }
    #[test]
    fn download_names_cannot_split_messages() {
        let mut pipe = vec![];
        let download = Download {
            id: 3,
            name: "two\nlines \u{202e}fdp.exe".into(),
            url: "https://files.test/a".into(),
            received: 5,
            total: u64::MAX,
            speed: 0,
            state: DownloadState::Failed {
                reason: "Connection lost".into(),
                resumable: true,
            },
        };
        write(&mut pipe, 4, Event::Download(download.clone()), &[]).unwrap();
        write(
            &mut pipe,
            4,
            Command::Download(3, DownloadAction::Save("/tmp/a b".into())),
            &[],
        )
        .unwrap();
        let mut input = pipe.as_slice();
        assert!(matches!(read(&mut input), Ok((4, Event::Download(d))) if d == download));
        assert!(matches!(
            read(&mut input),
            Ok((4, Command::Download(3, DownloadAction::Save(p)))) if p == "/tmp/a b"
        ));
    }

    #[test]
    fn display_scale_only_changes_the_backing_store() {
        assert_eq!(viewport(1160, 680, 2.), (1160, 680, 2.));
        assert_eq!(viewport(800, 600, 1.25), (800, 600, 1.25));
        assert_eq!(viewport(0, -1, f32::NAN), (1, 1, 1.));
        assert_eq!(viewport(i32::MAX, 1, 2.), (MAX_SIDE / 2, 1, 2.));
        #[cfg(target_os = "macos")]
        assert_eq!(Event::MetalFrame.payload_size().unwrap(), 0);
    }

    #[test]
    fn bounds_certificate_payloads() {
        assert_eq!(certificate_size(&[]).unwrap(), 0);
        assert_eq!(certificate_size(&[512, 1024]).unwrap(), 1536);
        assert!(certificate_size(&[0]).is_err());
        assert!(certificate_size(&[1; MAX_CERTIFICATES + 1]).is_err());
        assert!(certificate_size(&[4 * 1024 * 1024, 1]).is_err());
        assert!(certificate_size(&[usize::MAX, 1]).is_err());
    }

    #[test]
    fn rejects_invalid_dimensions() {
        assert_eq!(Event::Favicon(16, 32).payload_size().unwrap(), 16 * 32 * 4);
        assert!(Event::Favicon(65, 1).payload_size().is_err());
        assert!(Event::Favicon(1, 0).payload_size().is_err());
        for w in [-1, 0, MAX_SIDE + 1, i32::MAX] {
            assert!(frame_size(w, 1).is_err())
        }
    }
}
