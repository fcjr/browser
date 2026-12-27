//! The Chrome Web Store's own button. Rune asks and installs instead.
use super::*;
use browser_protocol::ExtensionEvent;

const INSTALL: &str = "browser.store.install";
const ORIGIN: &str = "https://chromewebstore.google.com";

wrap_v8_handler! {
    struct Install {}
    impl V8Handler {
        fn execute(&self, _name: Option<&CefString>, _object: Option<&mut V8Value>,
            _arguments: Option<&[Option<V8Value>]>, _retval: Option<&mut Option<V8Value>>,
            _exception: Option<&mut CefString>) -> i32 {
            let Some(frame) = v8_context_get_current_context().and_then(|c| c.frame()) else { return 0 };
            document::transmit(&frame, ProcessId::BROWSER, INSTALL, 0, &[]);
            1
        }
    }
}

/// Runs in the renderer, before the page's own scripts.
pub fn connect(context: &V8Context, origin: &str) {
    if origin != ORIGIN {
        return;
    }
    let install = v8_value_create_function(Some(&"install".into()), Some(&mut Install::new()));
    if let Some(script) = document::evaluate(context, include_str!("store.js")) {
        script.execute_function(None, Some(&[install]));
    }
}

pub fn receive(
    id: TabId,
    frame: Option<&Frame>,
    source: ProcessId,
    message: Option<&ProcessMessage>,
) -> bool {
    let (Some(frame), Some(message)) = (frame, message) else {
        return false;
    };
    if source != ProcessId::RENDERER || CefString::from(&message.name()).to_string() != INSTALL {
        return false;
    }
    let url = CefString::from(&frame.url()).to_string();
    if frame.is_main() != 0 && url.starts_with(&format!("{ORIGIN}/")) {
        send(id, Event::Extension(ExtensionEvent::Install), &[]);
    }
    true
}
