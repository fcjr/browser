//! Commands for the bundled DevTools frontend only. A shortcut may arrive
//! immediately after creation, while the inspector still has an empty frame.
use super::*;
use browser_protocol::ToolsAction;

#[derive(Default)]
pub(super) struct Frontend {
    loaded: Cell<bool>,
    pending: Cell<Option<ToolsAction>>,
}

impl Frontend {
    pub fn request(&self, browser: &Browser, action: ToolsAction) {
        if self.loaded.get() {
            if let Some(frame) = browser.main_frame() {
                run(&frame, action);
            }
        } else {
            self.pending.set(Some(action));
        }
    }

    pub fn loaded(&self, frame: &Frame) {
        if frame.is_main() == 0 || !is_frontend(frame) {
            return;
        }
        self.loaded.set(true);
        if let Some(action) = self.pending.take() {
            run(frame, action);
        }
    }
}

fn is_frontend(frame: &Frame) -> bool {
    CefString::from(&frame.url()).to_string().split('?').next()
        == Some("devtools://devtools/bundled/devtools_app.html")
}

fn run(frame: &Frame, action: ToolsAction) {
    if !is_frontend(frame) {
        return;
    }
    let command = match action {
        ToolsAction::Picker => "DevToolsAPI.enterInspectElementMode()",
        ToolsAction::Console => "DevToolsAPI.showPanel('console')",
    };
    // DevTools installs both handlers synchronously when it mounts its
    // root view. This can happen after CEF's document load callback.
    let script = format!(
        r#"(() => {{
        if (location.protocol !== 'devtools:') return;
        const run = () => {{ {command}; }};
        if (document.querySelector('.root-view')) return run();
        const observer = new MutationObserver(() => {{
            if (!document.querySelector('.root-view')) return;
            observer.disconnect();
            run();
        }});
        observer.observe(document, {{childList: true, subtree: true}});
    }})()"#
    );
    frame.execute_java_script(Some(&script.as_str().into()), None, 1);
}
