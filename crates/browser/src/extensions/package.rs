//! Read an extension from either browser's store and prepare a copy for each
//! engine. The formats share one API, so most differences are in the manifest.
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    io::{self, Cursor, Read, Write},
    path::Path,
};

const MAX_FILES: usize = 20_000;
const MAX_BYTES: u64 = 512 * 1024 * 1024;

type Files = BTreeMap<String, Vec<u8>>;
type Result<T> = std::result::Result<T, String>;

/// The add-on ID for an extension that only has a Chromium one.
const GECKO_DOMAIN: &str = "chromium-extension";
const WORKER: &str = "browser-worker.js";
const WORKER_SHIM: &str = "browser-worker-shim.js";
/// Firefox runs a service worker as a background page, which lacks these.
const SHIM: &str = "globalThis.importScripts ??= () => {};
globalThis.skipWaiting ??= async () => {};
globalThis.clients ??= {
  claim: async () => {},
  matchAll: async () => [],
  openWindow: async () => null,
};
";

pub struct Package {
    pub id: String,
    pub gecko: String,
    pub name: String,
    pub version: String,
    /// What the extension can do, in the words of an install prompt.
    pub warnings: Vec<String>,
    pub button: bool,
    pub options: Option<String>,
    key: Vec<u8>,
    manifest: Map<String, Value>,
    files: Files,
    /// The original file, when it is already a Firefox add-on.
    signed: Option<Vec<u8>>,
}

/// Chromium derives an ID from a key's hash. The key is never used to verify
/// anything here, so any bytes give a stable ID.
fn chromium_id(key: &[u8]) -> String {
    Sha256::digest(key)[..16]
        .iter()
        .flat_map(|n| [n >> 4, n & 15])
        .map(|n| (b'a' + n) as char)
        .collect()
}

/// Read a protobuf message's length-delimited fields.
fn fields(mut bytes: &[u8]) -> Option<Vec<(u64, &[u8])>> {
    fn varint(bytes: &mut &[u8]) -> Option<u64> {
        let mut value = 0;
        for shift in (0..64).step_by(7) {
            let (&byte, rest) = bytes.split_first()?;
            *bytes = rest;
            value |= u64::from(byte & 0x7f) << shift;
            if byte < 0x80 {
                return Some(value);
            }
        }
        None
    }
    let mut found = Vec::new();
    while !bytes.is_empty() {
        let tag = varint(&mut bytes)?;
        if tag & 7 != 2 {
            return None;
        }
        let length = usize::try_from(varint(&mut bytes)?).ok()?;
        found.push((tag >> 3, bytes.get(..length)?));
        bytes = &bytes[length..];
    }
    Some(found)
}

/// Split a CRX3 file into the key behind its ID and its ZIP archive.
fn crx(bytes: &[u8]) -> Option<(Vec<u8>, &[u8])> {
    const SIGNED_DATA: u64 = 10000;
    let word = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    if word(4)? != 3 {
        return None;
    }
    let end = 12usize.checked_add(word(8)? as usize)?;
    let header = fields(bytes.get(12..end)?)?;
    let signed = header.iter().find(|(tag, _)| *tag == SIGNED_DATA)?.1;
    let id = fields(signed)?.into_iter().find(|(tag, _)| *tag == 1)?.1;
    // The file also carries the store's own key. Only one matches the ID.
    let key = header
        .iter()
        .filter(|(tag, _)| matches!(tag, 2 | 3))
        .filter_map(|(_, proof)| fields(proof)?.into_iter().find(|(tag, _)| *tag == 1))
        .map(|(_, key)| key)
        .find(|key| Sha256::digest(key)[..16] == *id)?;
    Some((key.to_vec(), &bytes[end..]))
}

fn unzip(bytes: &[u8]) -> Result<Files> {
    let broken = |e: &dyn std::fmt::Display| format!("This file is not a valid extension ({e})");
    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|e| broken(&e))?;
    if archive.len() > MAX_FILES {
        return Err("This extension has too many files".into());
    }
    let mut files = Files::new();
    let mut total = 0;
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| broken(&e))?;
        if entry.is_dir() || entry.is_symlink() {
            continue;
        }
        let name = entry
            .enclosed_name()
            .and_then(|path| Some(path.to_str()?.replace('\\', "/")))
            .ok_or("This extension contains an invalid file name")?;
        let mut data = Vec::new();
        entry
            .by_ref()
            .take(MAX_BYTES - total + 1)
            .read_to_end(&mut data)
            .map_err(|e| broken(&e))?;
        total += data.len() as u64;
        if total > MAX_BYTES {
            return Err("This extension is too large".into());
        }
        files.insert(name, data);
    }
    Ok(files)
}

fn read_folder(root: &Path) -> io::Result<Files> {
    let mut files = Files::new();
    let mut total = 0;
    let mut folders = vec![root.to_owned()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(folder)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            if kind.is_dir() {
                folders.push(entry.path());
            } else if kind.is_file() {
                let path = entry.path();
                let name = path
                    .strip_prefix(root)
                    .unwrap()
                    .to_str()
                    .ok_or_else(|| io::Error::other("a file name is not Unicode"))?
                    .replace('\\', "/");
                total += entry.metadata()?.len();
                if files.len() >= MAX_FILES || total > MAX_BYTES {
                    return Err(io::Error::other("the folder is too large"));
                }
                files.insert(name, std::fs::read(path)?);
            }
        }
    }
    Ok(files)
}

/// Both browsers accept `//` comments and a byte order mark in a manifest.
fn parse_json(bytes: &[u8]) -> Result<Value> {
    let text = std::str::from_utf8(bytes).map_err(|_| "The manifest is not UTF-8")?;
    let text = text.trim_start_matches('\u{feff}');
    let mut clean = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut quoted = false;
    while let Some(c) = chars.next() {
        match c {
            '\\' if quoted => {
                clean.push(c);
                clean.extend(chars.next());
                continue;
            }
            '"' => quoted = !quoted,
            '/' if !quoted && chars.peek() == Some(&'/') => {
                while chars.next_if(|c| *c != '\n').is_some() {}
                continue;
            }
            '/' if !quoted && chars.peek() == Some(&'*') => {
                chars.next();
                let mut last = ' ';
                for c in chars.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
                continue;
            }
            _ => {}
        }
        clean.push(c);
    }
    serde_json::from_str(&clean).map_err(|e| format!("Its manifest is invalid ({e})"))
}

fn message(files: &Files, manifest: &Map<String, Value>, field: &str) -> Option<String> {
    let value = manifest.get(field)?.as_str()?;
    let Some(key) = value
        .strip_prefix("__MSG_")
        .and_then(|rest| rest.strip_suffix("__"))
    else {
        return Some(value.to_owned());
    };
    let locale = manifest.get("default_locale")?.as_str()?;
    ["en", "en_US", locale].iter().find_map(|locale| {
        let file = files.get(&format!("_locales/{locale}/messages.json"))?;
        let messages = parse_json(file).ok()?;
        let entry = messages
            .as_object()?
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(key))?;
        Some(entry.1["message"].as_str()?.to_owned())
    })
}

fn strings(value: Option<&Value>) -> impl Iterator<Item = &str> {
    value
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
}

fn gecko_id(manifest: &Map<String, Value>) -> Option<&str> {
    ["browser_specific_settings", "applications"]
        .iter()
        .find_map(|key| manifest.get(*key)?["gecko"]["id"].as_str())
        .filter(|id| !id.is_empty() && id.len() <= 80)
}

/// Put an extension's access into words, most important first.
fn warnings(manifest: &Map<String, Value>) -> Vec<String> {
    let mut hosts = std::collections::BTreeSet::new();
    let mut every = false;
    let scripts = manifest
        .get("content_scripts")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .flat_map(|script| strings(script.get("matches")));
    let granted: Vec<_> = strings(manifest.get("permissions")).collect();
    for pattern in granted
        .iter()
        .copied()
        .chain(strings(manifest.get("host_permissions")))
        .chain(scripts)
    {
        if pattern == "<all_urls>" {
            every = true;
        } else if let Some((_, rest)) = pattern.split_once("://") {
            let host = rest.split('/').next().unwrap_or_default();
            if host == "*" {
                every = true;
            } else if !host.is_empty() {
                hosts.insert(host.trim_start_matches("*.").to_owned());
            }
        }
    }
    let mut lines = Vec::new();
    if every || granted.contains(&"proxy") || granted.contains(&"debugger") {
        lines.push("Read and change your data on every website".into());
    } else if !hosts.is_empty() {
        let shown: Vec<_> = hosts.iter().take(3).map(String::as_str).collect();
        let more = match hosts.len() - shown.len() {
            0 => String::new(),
            1 => " and 1 other site".into(),
            n => format!(" and {n} other sites"),
        };
        lines.push(format!(
            "Read and change your data on {}{more}",
            shown.join(", ")
        ));
    }
    const NAMED: [(&[&str], &str); 14] = [
        (
            &["nativeMessaging"],
            "Exchange messages with other apps on this computer",
        ),
        (&["proxy"], "Control the browser’s proxy settings"),
        (&["history"], "Read and change your browsing history"),
        (
            &["tabs", "webNavigation", "topSites"],
            "See the pages you visit",
        ),
        (&["bookmarks"], "Read and change bookmarks"),
        (&["downloads"], "Manage downloads"),
        (&["cookies"], "Read and change cookies on those sites"),
        (&["clipboardRead"], "Read what you copy"),
        (&["geolocation"], "Detect your location"),
        (&["management"], "Manage your other extensions"),
        (&["privacy"], "Change privacy settings"),
        (&["browsingData"], "Clear browsing data"),
        (
            &["declarativeNetRequest", "webRequestBlocking"],
            "Block content on pages",
        ),
        (&["notifications"], "Show notifications"),
    ];
    for (names, line) in NAMED {
        if names.iter().any(|name| granted.contains(name)) {
            lines.push(line.into());
        }
    }
    lines
}

/// Files that a classic worker imports, in the order that it runs them.
fn imports(files: &Files, script: &str, found: &mut Vec<String>) {
    let name = script.trim_start_matches('/');
    let Some(source) = files
        .get(name)
        .and_then(|data| std::str::from_utf8(data).ok())
    else {
        return;
    };
    let folder = name.rsplit_once('/').map_or("", |(folder, _)| folder);
    for call in source.split("importScripts(").skip(1) {
        let Some((arguments, _)) = call.split_once(')') else {
            continue;
        };
        for argument in arguments.split(',') {
            let argument = argument.trim();
            let Some(path) = ['"', '\'', '`']
                .iter()
                .find_map(|q| argument.strip_prefix(*q)?.strip_suffix(*q))
            else {
                continue;
            };
            let Some(path) = resolve(folder, path) else {
                continue;
            };
            if files.contains_key(&path) && !found.contains(&path) && path != name {
                imports(files, &path, found);
                if !found.contains(&path) {
                    found.push(path);
                }
            }
        }
    }
}

fn resolve(folder: &str, path: &str) -> Option<String> {
    let absolute = path.starts_with('/');
    let mut parts: Vec<_> = if absolute || folder.is_empty() {
        Vec::new()
    } else {
        folder.split('/').collect()
    };
    for part in path.split(['?', '#']).next()?.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop()?;
            }
            _ => parts.push(part),
        }
    }
    Some(parts.join("/"))
}

/// The scripts of a background page.
fn page_scripts(files: &Files, page: &str) -> Vec<(String, bool)> {
    let page = page.trim_start_matches('/');
    let folder = page.rsplit_once('/').map_or("", |(folder, _)| folder);
    let Some(html) = files
        .get(page)
        .and_then(|data| std::str::from_utf8(data).ok())
    else {
        return Vec::new();
    };
    html.split("<script")
        .skip(1)
        .filter_map(|tag| {
            let tag = tag.split('>').next()?;
            let value = tag.split("src=").nth(1)?.trim_start();
            let quote = value.chars().next().filter(|c| matches!(c, '"' | '\''));
            let path = match quote {
                Some(quote) => value[1..].split(quote).next()?,
                None => value.split_whitespace().next()?,
            };
            let module = tag.contains("module");
            Some((resolve(folder, path)?, module))
        })
        .collect()
}

fn drop_svg_icons(manifest: &mut Map<String, Value>) {
    let vector = |value: &Value| {
        value
            .as_str()
            .is_some_and(|path| path.to_ascii_lowercase().ends_with(".svg"))
    };
    let clean = |icons: &mut Value| {
        if let Some(sizes) = icons.as_object_mut() {
            sizes.retain(|_, path| !vector(path));
        }
        vector(icons) || icons.as_object().is_some_and(Map::is_empty)
    };
    if manifest.get_mut("icons").is_some_and(clean) {
        manifest.remove("icons");
    }
    for key in ["action", "browser_action", "page_action"] {
        if let Some(action) = manifest.get_mut(key).and_then(Value::as_object_mut)
            && action.get_mut("default_icon").is_some_and(clean)
        {
            action.remove("default_icon");
        }
    }
}

fn zipped(files: &Files) -> io::Result<Vec<u8>> {
    let mut archive = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default();
    for (name, data) in files {
        archive.start_file(name.as_str(), options)?;
        archive.write_all(data)?;
    }
    Ok(archive.finish()?.into_inner())
}

impl Package {
    pub fn open(path: &Path) -> Result<Self> {
        let failed = |e: io::Error| format!("Could not read this extension ({e})");
        if path.is_dir() {
            let files = read_folder(path).map_err(failed)?;
            return Self::build(files, None, None);
        }
        if std::fs::metadata(path).map_err(failed)?.len() > MAX_BYTES {
            return Err("This extension is too large".into());
        }
        Self::read(std::fs::read(path).map_err(failed)?)
    }

    pub fn read(bytes: Vec<u8>) -> Result<Self> {
        if bytes.starts_with(b"Cr24") {
            let (key, archive) = crx(&bytes).ok_or("This is not a valid Chrome extension file")?;
            return Self::build(unzip(archive)?, Some(key), None);
        }
        let files = unzip(&bytes)?;
        let signed = files.keys().any(|name| name.starts_with("META-INF/"));
        Self::build(files, None, signed.then_some(bytes))
    }

    fn build(mut files: Files, key: Option<Vec<u8>>, signed: Option<Vec<u8>>) -> Result<Self> {
        if !files.contains_key("manifest.json") {
            // An archive of a folder, rather than of its contents.
            let nested = files
                .keys()
                .find_map(|name| Some(name.split_once('/')?.0.to_owned()))
                .map(|folder| folder + "/")
                .filter(|folder| files.contains_key(&format!("{folder}manifest.json")))
                .ok_or("This file has no extension manifest")?;
            files = files
                .into_iter()
                .filter_map(|(name, data)| Some((name.strip_prefix(&nested)?.to_owned(), data)))
                .collect();
        }
        let manifest = parse_json(&files.remove("manifest.json").unwrap())?;
        let Value::Object(manifest) = manifest else {
            return Err("Its manifest is invalid".into());
        };
        if !matches!(
            manifest.get("manifest_version").and_then(Value::as_u64),
            Some(2 | 3)
        ) {
            return Err("This extension uses an unsupported manifest version".into());
        }
        if ["theme", "app", "langpack_id", "dictionaries"]
            .iter()
            .any(|kind| manifest.contains_key(*kind))
        {
            return Err("Themes, apps and language packs are not supported".into());
        }
        let name = message(&files, &manifest, "name")
            .filter(|name| !name.trim().is_empty())
            .ok_or("This extension has no name")?;
        let version = manifest
            .get("version")
            .and_then(Value::as_str)
            .ok_or("This extension has no version")?
            .to_owned();
        let key = key
            .or_else(|| {
                use base64::{Engine as _, engine::general_purpose::STANDARD};
                let text: String = manifest.get("key")?.as_str()?.split_whitespace().collect();
                STANDARD.decode(text).ok()
            })
            .unwrap_or_else(|| match gecko_id(&manifest) {
                Some(id) => format!("gecko:{id}").into_bytes(),
                None => format!("file:{name}").into_bytes(),
            });
        let id = chromium_id(&key);
        let options = manifest
            .get("options_ui")
            .and_then(|ui| ui["page"].as_str())
            .or_else(|| manifest.get("options_page")?.as_str())
            .and_then(|page| resolve("", page));
        Ok(Self {
            gecko: gecko_id(&manifest)
                .map_or_else(|| format!("{id}@{GECKO_DOMAIN}"), str::to_owned),
            // An add-on without its own ID can only load after conversion.
            signed: signed.filter(|_| gecko_id(&manifest).is_some()),
            warnings: warnings(&manifest),
            button: manifest.contains_key("action") || manifest.contains_key("browser_action"),
            options,
            id,
            name,
            version,
            key,
            manifest,
            files,
        })
    }

    fn chromium(&self) -> Result<Files> {
        use base64::{Engine as _, engine::general_purpose::STANDARD};
        let mut manifest = self.manifest.clone();
        let mut files = self.files.clone();
        files.retain(|name, _| !name.starts_with("META-INF/") && !name.starts_with("_metadata/"));
        for key in ["browser_specific_settings", "applications", "update_url"] {
            manifest.remove(key);
        }
        manifest.insert("key".into(), STANDARD.encode(&self.key).into());
        drop_svg_icons(&mut manifest);
        if manifest["manifest_version"] == 3
            && let Some(background) = manifest
                .get_mut("background")
                .and_then(Value::as_object_mut)
        {
            let scripts: Vec<_> = strings(background.get("scripts"))
                .filter_map(|path| resolve("", path))
                .collect();
            let mut module = background.get("type").and_then(Value::as_str) == Some("module");
            background.remove("persistent");
            background.remove("scripts");
            let page = background.remove("page");
            background.remove("preferred_environment");
            if !background.contains_key("service_worker") {
                let scripts = if scripts.is_empty() {
                    let found = page_scripts(
                        &self.files,
                        page.as_ref().and_then(Value::as_str).unwrap_or(""),
                    );
                    module = found.iter().any(|(_, module)| *module);
                    found.into_iter().map(|(path, _)| path).collect()
                } else {
                    scripts
                };
                if scripts.is_empty() {
                    return Err("Its background page can’t run in Chromium".into());
                }
                let worker: String = scripts
                    .iter()
                    .map(|path| {
                        let path = json!(format!("/{path}"));
                        if module {
                            format!("import {path};\n")
                        } else {
                            format!("importScripts({path});\n")
                        }
                    })
                    .collect();
                files.insert(WORKER.into(), worker.into_bytes());
                background.insert("service_worker".into(), WORKER.into());
                if module {
                    background.insert("type".into(), "module".into());
                }
            }
        }
        files.insert("manifest.json".into(), pretty(&manifest));
        Ok(files)
    }

    fn firefox(&self) -> Files {
        let mut manifest = self.manifest.clone();
        let mut files = self.files.clone();
        files.retain(|name, _| !name.starts_with("META-INF/") && !name.starts_with("_metadata/"));
        for key in [
            "update_url",
            "key",
            "minimum_chrome_version",
            "applications",
        ] {
            manifest.remove(key);
        }
        // The browser replaces its own copy, so drop the add-on's own server.
        let mut gecko = manifest
            .get("browser_specific_settings")
            .and_then(|settings| settings["gecko"].as_object().cloned())
            .unwrap_or_default();
        gecko.insert("id".into(), self.gecko.clone().into());
        gecko.remove("update_url");
        gecko.remove("strict_max_version");
        manifest.insert("browser_specific_settings".into(), json!({"gecko": gecko}));
        if manifest.get("incognito").and_then(Value::as_str) == Some("split") {
            manifest.remove("incognito");
        }
        if let Some(page) = manifest.remove("options_page")
            && !manifest.contains_key("options_ui")
        {
            manifest.insert(
                "options_ui".into(),
                json!({"page": page, "open_in_tab": true}),
            );
        }
        if let Some(background) = manifest
            .get_mut("background")
            .and_then(Value::as_object_mut)
            && let Some(worker) = background.remove("service_worker")
            && !background.contains_key("scripts")
            && !background.contains_key("page")
            && let Some(worker) = worker.as_str()
        {
            let mut scripts = vec![WORKER_SHIM.to_owned()];
            if background.get("type").and_then(Value::as_str) != Some("module") {
                imports(&self.files, worker, &mut scripts);
            }
            scripts.push(worker.trim_start_matches('/').to_owned());
            background.insert("scripts".into(), scripts.into());
            files.insert(WORKER_SHIM.into(), SHIM.into());
        }
        files.insert("manifest.json".into(), pretty(&manifest));
        files
    }

    /// Write `chromium/` and `firefox.xpi`.
    pub fn write(&self, folder: &Path) -> Result<()> {
        let failed = |e: io::Error| format!("Could not save this extension ({e})");
        let root = folder.join("chromium");
        for (name, data) in self.chromium()? {
            let path = root.join(&name);
            std::fs::create_dir_all(path.parent().unwrap()).map_err(failed)?;
            std::fs::write(path, data).map_err(failed)?;
        }
        let xpi = match &self.signed {
            Some(bytes) => bytes.clone(),
            None => zipped(&self.firefox()).map_err(failed)?,
        };
        std::fs::write(folder.join("firefox.xpi"), xpi).map_err(failed)
    }
}

fn pretty(manifest: &Map<String, Value>) -> Vec<u8> {
    serde_json::to_vec_pretty(manifest).expect("a manifest is valid JSON")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn package(manifest: Value, files: &[(&str, &str)]) -> Package {
        let mut all: Files = files
            .iter()
            .map(|(name, text)| ((*name).into(), text.as_bytes().to_vec()))
            .collect();
        all.insert("manifest.json".into(), manifest.to_string().into_bytes());
        Package::read(zipped(&all).unwrap()).unwrap()
    }

    fn manifest(files: &Files) -> Value {
        serde_json::from_slice(&files["manifest.json"]).unwrap()
    }

    #[test]
    fn a_chrome_worker_becomes_a_firefox_background_page() {
        let package = package(
            json!({
                "manifest_version": 3, "name": "__MSG_title__", "version": "1.2", "default_locale": "en",
                "update_url": "https://clients2.google.com/service/update2/crx",
                "background": {"service_worker": "/js/worker.js"}, "incognito": "split",
                "options_page": "options.html", "action": {}, "host_permissions": ["<all_urls>"],
            }),
            &[
                (
                    "_locales/en/messages.json",
                    r#"{"TITLE": {"message": "Example"}}"#,
                ),
                (
                    "js/worker.js",
                    "importScripts('lib/a.js', \"../b.js\", computed);",
                ),
                ("js/lib/a.js", "importScripts('c.js')"),
                ("js/lib/c.js", ""),
                ("b.js", ""),
            ],
        );
        assert_eq!(package.name, "Example");
        assert_eq!(package.options.as_deref(), Some("options.html"));
        assert!(package.button);
        assert_eq!(
            package.warnings,
            ["Read and change your data on every website"]
        );
        assert_eq!(package.gecko, format!("{}@{GECKO_DOMAIN}", package.id));
        let files = package.firefox();
        let converted = manifest(&files);
        assert_eq!(
            converted["background"],
            json!({"scripts": [WORKER_SHIM, "js/lib/c.js", "js/lib/a.js", "b.js", "js/worker.js"]})
        );
        assert_eq!(
            converted["browser_specific_settings"]["gecko"]["id"],
            json!(package.gecko)
        );
        assert_eq!(
            converted["options_ui"],
            json!({"page": "options.html", "open_in_tab": true})
        );
        assert!(converted.get("incognito").is_none() && converted.get("update_url").is_none());
        // Chromium keeps the original worker.
        let original = manifest(&package.chromium().unwrap());
        assert_eq!(
            original["background"],
            json!({"service_worker": "/js/worker.js"})
        );
    }

    #[test]
    fn a_firefox_background_page_becomes_a_chrome_worker() {
        let addon = json!({
            "manifest_version": 3, "name": "Add-on", "version": "1",
            "browser_specific_settings": {"gecko": {"id": "a@b.test"}},
            "icons": {"48": "icon.svg", "32": "icon.png"},
            "action": {"default_icon": "icon.svg"},
            "background": {"scripts": ["a.js", "b/c.js"]},
        });
        let one = package(addon.clone(), &[("a.js", ""), ("b/c.js", "")]);
        assert_eq!(one.gecko, "a@b.test");
        let files = one.chromium().unwrap();
        let converted = manifest(&files);
        assert_eq!(converted["background"], json!({"service_worker": WORKER}));
        assert_eq!(
            String::from_utf8_lossy(&files[WORKER]),
            "importScripts(\"/a.js\");\nimportScripts(\"/b/c.js\");\n"
        );
        assert_eq!(converted["icons"], json!({"32": "icon.png"}));
        assert_eq!(converted["action"], json!({}));
        // The key must reproduce the ID, so updates keep the extension's data.
        assert_eq!(package(converted, &[]).id, one.id);
        assert_eq!(package(addon, &[("other.js", "")]).id, one.id);
    }

    #[test]
    fn background_pages_give_up_their_scripts() {
        let page = "<!doctype html><script src=\"../lib.js\"></script>\n<script src='main.js' type=\"module\"></script>";
        let addon = package(
            json!({"manifest_version": 3, "name": "Page", "version": "1", "background": {"page": "bg/index.html"}}),
            &[("bg/index.html", page), ("lib.js", ""), ("bg/main.js", "")],
        );
        let files = addon.chromium().unwrap();
        assert_eq!(
            String::from_utf8_lossy(&files[WORKER]),
            "import \"/lib.js\";\nimport \"/bg/main.js\";\n"
        );
        assert_eq!(manifest(&files)["background"]["type"], "module");
    }

    #[test]
    fn a_signed_add_on_stays_as_mozilla_signed_it() {
        let mut files = Files::from([("META-INF/mozilla.rsa".to_owned(), vec![1])]);
        files.insert(
            "manifest.json".into(),
            json!({"manifest_version": 2, "name": "Signed", "version": "1",
                "applications": {"gecko": {"id": "s@b.test"}}})
            .to_string()
            .into_bytes(),
        );
        let bytes = zipped(&files).unwrap();
        let package = Package::read(bytes.clone()).unwrap();
        let folder = tempfile::tempdir().unwrap();
        package.write(folder.path()).unwrap();
        assert_eq!(
            std::fs::read(folder.path().join("firefox.xpi")).unwrap(),
            bytes
        );
        assert!(!folder.path().join("chromium/META-INF").exists());
    }

    #[test]
    fn crx_files_keep_their_store_id() {
        fn field(tag: u64, data: &[u8]) -> Vec<u8> {
            let mut out = Vec::new();
            for mut n in [tag << 3 | 2, data.len() as u64] {
                while n >= 0x80 {
                    out.push(n as u8 | 0x80);
                    n >>= 7;
                }
                out.push(n as u8);
            }
            out.extend(data);
            out
        }
        let archive = zipped(&Files::from([(
            "manifest.json".into(),
            br#"{ // comment
                "manifest_version": 3, "name": "a//b", "version": "1" /* end */ }"#
                .to_vec(),
        )]))
        .unwrap();
        let build = |id: &[u8]| {
            let mut header = field(2, &field(1, b"the store's key"));
            header.extend(field(2, &field(1, b"the author's key")));
            header.extend(field(10000, &field(1, id)));
            let mut file = b"Cr24\x03\0\0\0".to_vec();
            file.extend((header.len() as u32).to_le_bytes());
            file.extend(header);
            file.extend(&archive);
            Package::read(file)
        };
        let package = build(&Sha256::digest(b"the author's key")[..16]).unwrap();
        assert_eq!(package.id, chromium_id(b"the author's key"));
        assert_eq!(package.name, "a//b");
        assert!(build(&[0; 16]).is_err());
    }

    #[test]
    fn unusable_files_are_refused() {
        assert!(Package::read(b"Cr24".to_vec()).is_err());
        assert!(Package::read(b"nothing".to_vec()).is_err());
        for manifest in [
            json!({"name": "a", "version": "1"}),
            json!({"manifest_version": 3, "version": "1"}),
            json!({"manifest_version": 2, "name": "a", "version": "1", "theme": {}}),
            json!([]),
        ] {
            let files = Files::from([("manifest.json".into(), manifest.to_string().into_bytes())]);
            assert!(Package::read(zipped(&files).unwrap()).is_err());
        }
        let manifest = json!({"manifest_version": 3, "name": "a", "version": "1"});
        for name in ["../a.js", "..\\a.js", "b\\..\\..\\a.js"] {
            let files = Files::from([
                ("manifest.json".into(), manifest.to_string().into_bytes()),
                (name.into(), Vec::new()),
            ]);
            assert!(Package::read(zipped(&files).unwrap()).is_err(), "{name}");
        }
        assert_eq!(resolve("a/b", "../../c.js").as_deref(), Some("c.js"));
        assert_eq!(resolve("a", "../../c.js"), None);
    }

    #[test]
    fn warnings_name_the_sites() {
        let sites = |hosts: &[&str]| {
            let manifest = json!({"host_permissions": hosts, "permissions": ["tabs", "storage"]});
            warnings(manifest.as_object().unwrap())
        };
        assert_eq!(
            sites(&["https://*.a.test/*", "http://a.test/", "https://b.test/x"]),
            [
                "Read and change your data on a.test, b.test",
                "See the pages you visit"
            ]
        );
        let many = [
            "https://a/*",
            "https://b/*",
            "https://c/*",
            "https://d/*",
            "https://e/*",
        ];
        assert_eq!(
            sites(&many)[0],
            "Read and change your data on a, b, c and 2 other sites"
        );
        assert_eq!(
            sites(&["*://*/*"])[0],
            "Read and change your data on every website"
        );
    }

    /// Set BROWSER_PACKAGE to a real .crx or .xpi, and BROWSER_PACKAGE_OUT.
    #[test]
    #[ignore = "converts a file named by the environment"]
    fn convert_a_real_package() {
        let package = Package::open(std::env::var_os("BROWSER_PACKAGE").unwrap().as_ref()).unwrap();
        eprintln!(
            "{} {} {} {} {:?} {:?}",
            package.id,
            package.gecko,
            package.name,
            package.version,
            package.options,
            package.warnings
        );
        package
            .write(std::env::var_os("BROWSER_PACKAGE_OUT").unwrap().as_ref())
            .unwrap();
    }
}
