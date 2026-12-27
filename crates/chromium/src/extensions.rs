//! Chromium's half of the extension window. The CEF patch presents every page
//! here as one browser window, and Rune draws its buttons, menus and popups.
use super::*;
use browser_protocol::{ExtensionAction, ExtensionCommand, ExtensionEvent, is_extension_id};
use serde_json::{Value, json};
use std::{
    ffi::{c_char, c_void},
    sync::OnceLock,
};

type Sink = extern "C" fn(*const c_char, usize);
struct Bridge {
    observe: extern "C" fn(Sink),
    apply: extern "C" fn(*const c_char, usize),
}

fn bridge() -> Option<&'static Bridge> {
    static EXPORTS: OnceLock<Option<Bridge>> = OnceLock::new();
    EXPORTS
        .get_or_init(|| {
            let observe = site_data::export(c"browser_extensions_observe")?;
            let apply = site_data::export(c"browser_extensions_apply")?;
            // SAFETY: both signatures match engines/patches/cef/extension-window.patch.
            unsafe {
                Some(Bridge {
                    observe: std::mem::transmute::<*mut c_void, extern "C" fn(Sink)>(observe),
                    apply: std::mem::transmute::<*mut c_void, extern "C" fn(*const c_char, usize)>(
                        apply,
                    ),
                })
            }
        })
        .as_ref()
}

thread_local! {
    /// Pages by CEF browser ID.
    static BROWSERS: RefCell<HashMap<i32, TabId>> = RefCell::new(HashMap::new());
    /// Folders that are loading, with the ID each one should get.
    static LOADING: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
}

fn apply(message: Value) {
    if let Some(bridge) = bridge() {
        let bytes = message.to_string();
        (bridge.apply)(bytes.as_ptr().cast(), bytes.len());
    }
}

pub fn start() {
    if let Some(bridge) = bridge() {
        (bridge.observe)(receive);
    }
}

fn page(message: &Value) -> Option<TabId> {
    let browser = i32::try_from(message["browser"].as_i64()?).ok()?;
    BROWSERS.with_borrow(|pages| pages.get(&browser).copied())
}

// The patch can call this while it handles `apply`, so hold no borrow there.
extern "C" fn receive(json: *const c_char, length: usize) {
    // SAFETY: the patch passes a valid UTF-8 buffer for this call only.
    let bytes = unsafe { std::slice::from_raw_parts(json.cast::<u8>(), length) };
    let Ok(message) = serde_json::from_slice::<Value>(bytes) else {
        return;
    };
    let text = |name: &str| message[name].as_str().unwrap_or_default().to_owned();
    match message["op"].as_str() {
        Some("action") => {
            let Some(id) = page(&message) else { return };
            let part = |i: usize| message["color"][i].as_u64().unwrap_or(0).min(255) as u8;
            let action = ExtensionAction {
                id: text("id"),
                title: text("title"),
                badge: text("badge"),
                color: [part(0), part(1), part(2)],
                enabled: message["enabled"].as_bool().unwrap_or(false),
                icon: text("icon"),
            };
            send(id, Event::Extension(ExtensionEvent::Action(action)), &[]);
        }
        Some("popup") => {
            if let Some(id) = page(&message) {
                let event = ExtensionEvent::Popup {
                    id: text("id"),
                    url: text("url"),
                };
                send(id, Event::Extension(event), &[]);
            }
        }
        Some("open") => {
            let background = !message["active"].as_bool().unwrap_or(true);
            let url = text("url");
            send(0, Event::Open { url, background }, &[]);
        }
        Some("select") => {
            if let Some(id) = page(&message) {
                send(id, Event::Extension(ExtensionEvent::Select), &[]);
            }
        }
        Some("loaded") => {
            let Some(expected) = LOADING.with_borrow_mut(|all| all.remove(&text("path"))) else {
                return;
            };
            let error = match message["id"].as_str() {
                Some(id) if id == expected => None,
                Some(_) => Some("Chromium gave this extension another ID".into()),
                None => Some(text("error")),
            };
            let event = ExtensionEvent::Loaded {
                id: expected,
                error,
            };
            send(0, Event::Extension(event), &[]);
        }
        Some("permission") => {
            let warnings = message["warnings"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|line| line.as_str().map(str::to_owned))
                .collect();
            let event = ExtensionEvent::Permission {
                token: message["token"].as_u64().unwrap_or(0),
                id: text("id"),
                warnings,
            };
            send(0, Event::Extension(event), &[]);
        }
        _ => {}
    }
}

/// Make a page a tab that extensions can see. `url` is what Rune asked for,
/// even while the page waits for uBlock.
pub fn register(id: TabId, browser: &Browser, url: &str) {
    let native = browser.identifier();
    BROWSERS.with_borrow_mut(|pages| pages.insert(native, id));
    apply(json!({"op": "tab", "browser": native, "url": url}));
}

pub fn activate(browser: &Browser) {
    if BROWSERS.with_borrow(|pages| pages.contains_key(&browser.identifier())) {
        apply(json!({"op": "active", "browser": browser.identifier()}));
    }
}

pub fn forget(native: i32) {
    BROWSERS.with_borrow_mut(|pages| pages.remove(&native));
}

pub fn dispatch(id: TabId, command: ExtensionCommand) {
    match command {
        ExtensionCommand::Load(package) => {
            if !is_extension_id(&package.id) {
                return;
            }
            LOADING.with_borrow_mut(|all| all.insert(package.path.clone(), package.id.clone()));
            apply(json!({"op": "load", "path": package.path}));
            ublock::set_enabled(&package.id, true);
        }
        ExtensionCommand::Unload { id, remove } => {
            ublock::set_enabled(&id, false);
            apply(json!({"op": "unload", "id": id, "remove": remove}));
        }
        ExtensionCommand::Click { id: extension, .. } => {
            let browser = PAGES.with_borrow(|pages| pages.get(&id).map(|p| p.browser.identifier()));
            if let Some(browser) = browser {
                apply(json!({"op": "click", "browser": browser, "id": extension}));
            }
        }
        ExtensionCommand::Permit(token, allow) => {
            apply(json!({"op": "permit", "token": token, "allow": allow}));
        }
        // Rune lists Chromium's extensions on its command line, opens their
        // option pages by address and closes their popups itself.
        ExtensionCommand::Sync(_) | ExtensionCommand::Options(_) | ExtensionCommand::Dismiss => {}
    }
}

/// Create a popup page. It has no tab, and grows with its content.
pub fn popup(id: TabId, url: &str) -> Option<Page> {
    let extra = dictionary_value_create()?;
    extra.set_bool(Some(&"browser.extension_popup".into()), 1);
    let page = Page::open(id, url, Some(extra), (320, 200, 1.), None)?;
    if let Some(host) = page.browser.host() {
        let size = |width, height| Size { width, height };
        host.set_auto_resize_enabled(1, Some(&size(25, 25)), Some(&size(800, 600)));
    }
    Some(page)
}
