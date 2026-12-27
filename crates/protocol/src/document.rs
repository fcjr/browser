//! Per-entry edits and pane offsets travel separately from native navigation.
//! The host sends each renderer only the contents of its own frame.
use serde::{Deserialize, Serialize};

pub const MAX_DOCUMENT_BYTES: usize = 48 * 1024;

#[derive(Debug, Default, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Document {
    pub fields: Vec<Field>,
    pub panes: Vec<Pane>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frames: Vec<Embedded>,
}

/// The top-level URL already belongs to the history entry. The host builds
/// the remaining path from committed CEF frames, outermost first.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct FrameKey {
    pub url: String,
    pub name: String,
    pub index: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Embedded {
    pub path: Vec<FrameKey>,
    pub fields: Vec<Field>,
    pub panes: Vec<Pane>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Field {
    pub key: String,
    pub kind: String,
    pub value: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub asset: Option<String>,
}

pub const MAX_ASSET_BYTES: usize = 12 * 1024 * 1024;
pub const ASSET_DIRECTORY: &str = "session-assets";

/// Only opaque browser-created filenames are eligible for reads or cleanup.
pub fn asset_name(name: &str) -> bool {
    name.strip_prefix("image-")
        .or_else(|| name.strip_prefix("upload-"))
        .is_some_and(|s| s.len() == 24 && s.bytes().all(|b| b.is_ascii_alphanumeric()))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Pane {
    pub key: String,
    pub x: i32,
    pub y: i32,
}

impl Document {
    pub fn assets(&self) -> impl Iterator<Item = &str> {
        self.fields
            .iter()
            .chain(self.frames.iter().flat_map(|frame| &frame.fields))
            .filter_map(|field| field.asset.as_deref())
    }

    pub fn empty(&self) -> bool {
        self.fields.is_empty() && self.panes.is_empty() && self.frames.is_empty()
    }

    /// A renderer gets its own data only, even when it shares a process.
    pub fn for_frame(&self, path: &[FrameKey]) -> Self {
        let (fields, panes) = if path.is_empty() {
            (&self.fields, &self.panes)
        } else if let Some(frame) = self.frames.iter().find(|f| f.path == path) {
            (&frame.fields, &frame.panes)
        } else {
            return Self::default();
        };
        Self {
            fields: fields.clone(),
            panes: panes.clone(),
            frames: Vec::new(),
        }
    }

    pub fn update_frame(&mut self, path: &[FrameKey], data: Self) {
        // Ignore any nested records supplied by a renderer. Only the host
        // is allowed to select the frame being updated.
        if path.is_empty() {
            self.fields = data.fields;
            self.panes = data.panes;
        } else {
            self.frames.retain(|f| f.path != path);
            if !data.fields.is_empty() || !data.panes.is_empty() {
                self.frames.push(Embedded {
                    path: path.to_vec(),
                    fields: data.fields,
                    panes: data.panes,
                });
            }
        }
        // Retain the top page and evict least recently edited frames first.
        while !self.frames.is_empty() && !self.fits() {
            self.frames.remove(0);
        }
    }

    fn fits(&self) -> bool {
        self.frames.len() <= 32
            && self.fields.len() + self.frames.iter().map(|f| f.fields.len()).sum::<usize>() <= 64
            && self.panes.len() + self.frames.iter().map(|f| f.panes.len()).sum::<usize>() <= 64
            && self.encode().len() <= MAX_DOCUMENT_BYTES
    }

    // Bound the complete serialized message, including JSON escapes, before
    // writing it to the 128 KiB line protocol. Also validate files on read.
    pub fn checked(mut self) -> Option<Self> {
        let valid = |key: &str| !key.is_empty() && key.len() <= 1024;
        let check_field = |field: &Field| {
            valid(&field.key)
                && field.value.len() <= 32768
                && match (&field.asset, field.kind.as_str()) {
                    (Some(name), "attachment") => asset_name(name) && name.starts_with("upload-"),
                    (Some(name), "richtext") => asset_name(name) && name.starts_with("image-"),
                    (None, "attachment") | (Some(_), _) => false,
                    _ => true,
                }
                && matches!(
                    field.kind.as_str(),
                    "text"
                        | "textarea"
                        | "richtext"
                        | "attachment"
                        | "email"
                        | "url"
                        | "search"
                        | "tel"
                        | "number"
                        | "date"
                        | "time"
                        | "datetime-local"
                        | "month"
                        | "week"
                        | "range"
                        | "color"
                        | "checkbox"
                        | "radio"
                        | "select-one"
                        | "select-multiple"
                )
        };
        self.fields.retain(check_field);
        self.panes.retain(|pane| valid(&pane.key));
        self.frames.retain_mut(|frame| {
            frame.fields.retain(check_field);
            frame.panes.retain(|pane| valid(&pane.key));
            !frame.path.is_empty()
                && frame.path.len() <= 8
                && frame.path.iter().all(|key| {
                    key.name.len() <= 256
                        && key.url.len() <= 4096
                        && (key.url.starts_with("http://")
                            || key.url.starts_with("https://")
                            || matches!(key.url.as_str(), "about:srcdoc" | "about:blank"))
                })
                && (!frame.fields.is_empty() || !frame.panes.is_empty())
        });
        self.fits().then_some(self)
    }

    pub fn encode(&self) -> String {
        serde_json::to_string(self).expect("document contains only strings and integers")
    }

    pub fn decode(json: &str) -> Option<Self> {
        if json.len() > MAX_DOCUMENT_BYTES {
            return None;
        }
        serde_json::from_str::<Self>(json).ok()?.checked()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{History, Visit};

    #[test]
    fn reject_invalid_fields_and_bound_encoded_documents() {
        let field = |kind: &str, value: &str| Field {
            asset: None,
            key: "editor".into(),
            kind: kind.into(),
            value: value.into(),
        };
        let mut doc = Document {
            fields: vec![
                field("textarea", "draft\n🚀"),
                field("password", "private"),
                field("file", "file"),
                field("hidden", "hidden"),
                field("text", &"x".repeat(32769)),
            ],
            frames: Vec::new(),
            panes: vec![Pane {
                key: "rtl".into(),
                x: -17,
                y: 552,
            }],
        };
        let checked = Document::decode(&doc.encode()).unwrap();
        assert_eq!(checked.fields, [field("textarea", "draft\n🚀")]);
        assert_eq!(checked.panes, doc.panes);
        doc.fields = vec![field("text", &"\"".repeat(30000))];
        assert!(doc.clone().checked().is_none());
        assert!(Document::decode(&doc.encode()).is_none());
        doc.fields = vec![field("text", ""); 65];
        assert!(doc.checked().is_none());
    }

    #[test]
    fn asset_handles_have_one_purpose_and_cannot_be_paths() {
        let image = "image-012345678901234567890123";
        let upload = "upload-012345678901234567890123";
        assert!(!asset_name("../upload-012345678901234567890123"));
        assert!(!asset_name("image-01234567890123456789012/"));
        let field = |kind: &str, name: &str| Field {
            key: "editor".into(),
            kind: kind.into(),
            value: "draft".into(),
            asset: Some(name.into()),
        };
        let document = Document {
            fields: vec![
                field("attachment", upload),
                field("richtext", image),
                field("richtext", upload),
                field("attachment", image),
                field("text", upload),
                field("attachment", "../draft.txt"),
            ],
            ..Default::default()
        }
        .checked()
        .unwrap();
        assert_eq!(document.assets().collect::<Vec<_>>(), [upload, image]);
    }

    #[test]
    fn each_renderer_sees_only_its_own_fields() {
        let child = |url: &str, index| FrameKey {
            url: url.into(),
            name: String::new(),
            index,
        };
        let one = child("https://one.test/editor", 0);
        let two = child("https://one.test/editor", 1);
        let other = child("https://other.test/editor", 0);
        let draft = |value: &str| Document {
            fields: vec![Field {
                asset: None,
                key: "editor".into(),
                kind: "richtext".into(),
                value: value.into(),
            }],
            ..Default::default()
        };
        let mut document = draft("parent");
        document.update_frame(&[one.clone(), two.clone()], draft("nested"));
        document.update_frame(std::slice::from_ref(&one), draft("first"));
        document.update_frame(std::slice::from_ref(&two), draft("second"));
        let mut document = Document::decode(&document.encode()).unwrap();
        assert_eq!(document.for_frame(&[]), draft("parent"));
        assert_eq!(
            document.for_frame(std::slice::from_ref(&one)),
            draft("first")
        );
        assert_eq!(
            document.for_frame(std::slice::from_ref(&two)),
            draft("second")
        );
        assert!(document.for_frame(std::slice::from_ref(&other)).empty());
        assert!(document.for_frame(&[other, two.clone()]).empty());
        let mut reset = Document::default();
        reset.frames.clone_from(&document.frames);
        document.update_frame(std::slice::from_ref(&one), reset);
        assert!(document.for_frame(std::slice::from_ref(&one)).empty());
        assert_eq!(document.for_frame(&[one, two]), draft("nested"));
        assert_eq!(document.frames.len(), 2);
    }

    #[test]
    fn frame_budget_is_shared_across_the_whole_entry() {
        let mut document = Document::default();
        let mut key = FrameKey {
            url: "https://example.test/".into(),
            index: 0,
            name: String::new(),
        };
        let mut data = Document {
            fields: vec![Field {
                asset: None,
                key: "editor".into(),
                kind: "textarea".into(),
                value: "x".into(),
            }],
            ..Default::default()
        };
        for i in 0..40 {
            key.index = i;
            document.update_frame(std::slice::from_ref(&key), data.clone());
        }
        assert_eq!(document.frames.len(), 32);
        assert_eq!(document.frames[0].path[0].index, 8);
        data.fields[0].value = "x".repeat(32000);
        document.update_frame(&[], data.clone());
        document.update_frame(std::slice::from_ref(&key), data.clone());
        assert_eq!(document, data);
        assert!(document.checked().is_some());
    }

    #[test]
    fn creation_metadata_does_not_include_other_pages_drafts() {
        let mut history: History = serde_json::from_str(
            r#"{"entries":[{"url":"https://one.test/","x":1,"y":2}],"index":0}"#,
        )
        .unwrap();
        assert!(history.current().unwrap().document.empty());
        history.entries.push(Visit {
            url: "https://two.test/".into(),
            document: Document {
                fields: vec![Field {
                    asset: None,
                    key: "note".into(),
                    kind: "text".into(),
                    value: "private".into(),
                }],
                ..Default::default()
            },
            ..Default::default()
        });
        let navigation = history.navigation_only();
        assert_eq!(navigation.entries.len(), 2);
        assert_eq!(navigation.current().unwrap().y, 2);
        assert!(!navigation.creation_metadata().contains("private"));
        assert!(!history.entries[1].document.empty());
    }
}
