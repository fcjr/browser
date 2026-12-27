//! uBO reloads itself on installation, then builds its filter engine asynchronously.
//! Keep each new tab on the extension's own empty page until its network listeners
//! are running.
use super::*;
use std::time::{Duration, Instant};

// uBO's first-install reload is a developer install in Chromium. Set the
// supported preference on the browser's own profile and respect policy failures.
pub fn configure_profile() -> Result<(), String> {
    let context = request_context_get_global_context().ok_or("missing Chromium context")?;
    let mut enabled = value_create().ok_or("cannot create preference value")?;
    enabled.set_bool(1);
    let mut error = CefString::from("");
    if context.set_preference(
        Some(&"extensions.ui.developer_mode".into()),
        Some(&mut enabled),
        Some(&mut error),
    ) == 0
    {
        return Err(error.to_string());
    }
    Ok(())
}

struct Pending {
    blank: String,
    destination: String,
    deadline: Instant,
    ready: bool,
    probes: u32,
}

thread_local! {
    static WAITING: RefCell<HashMap<TabId, Pending>> = RefCell::new(HashMap::new());
    static ENABLED: Cell<bool> = const { Cell::new(true) };
}

/// Pages stop waiting for uBlock once the user turns it off.
pub fn set_enabled(id: &str, enabled: bool) {
    if browser_protocol::ublock_origin().is_none_or(|origin| !origin.contains(id)) {
        return;
    }
    ENABLED.set(enabled);
    if enabled {
        return;
    }
    for (id, tab) in WAITING.take() {
        let page = PAGES.with_borrow(|pages| pages.get(&id).map(|p| p.browser.clone()));
        if let Some(frame) = page.and_then(|browser| browser.main_frame()) {
            frame.load_url(Some(&tab.destination.as_str().into()));
        }
    }
}

pub fn begin(id: TabId, url: &str) -> Option<String> {
    let origin = browser_protocol::ublock_origin().filter(|_| ENABLED.get())?;
    if url.starts_with(&origin) {
        return None;
    }
    let blank = format!("{origin}blank.html");
    WAITING.with_borrow_mut(|tabs| {
        tabs.insert(
            id,
            Pending {
                blank: blank.clone(),
                destination: url.to_owned(),
                deadline: Instant::now() + Duration::from_secs(30),
                ready: false,
                probes: 0,
            },
        )
    });
    send(id, Event::Title("Starting uBlock Origin…".into()), &[]);
    schedule(id);
    Some(blank)
}

pub fn cancel(id: TabId) {
    WAITING.with_borrow_mut(|tabs| tabs.remove(&id));
}

pub fn waiting(id: TabId) -> bool {
    WAITING.with_borrow(|tabs| tabs.contains_key(&id))
}

pub fn hold(id: TabId, command: &Command) -> bool {
    WAITING.with_borrow_mut(|tabs| {
        let Some(tab) = tabs.get_mut(&id) else {
            return false;
        };
        match command {
            Command::Navigate(url) => tab.destination.clone_from(url),
            Command::Visible(_) | Command::Resize(..) => return false,
            _ => {}
        }
        true
    })
}

pub fn title(id: TabId, browser: Option<&mut Browser>, title: &str) -> bool {
    WAITING.with_borrow_mut(|tabs| {
        let Some(tab) = tabs.get_mut(&id) else {
            return false;
        };
        if title == "ubo-ready"
            && let Some(frame) = browser.and_then(|b| b.main_frame())
            && CefString::from(&frame.url()).to_string() == tab.blank
        {
            tab.ready = true;
        }
        true
    })
}

fn schedule(id: TabId) {
    post_delayed_task(ThreadId::UI, Some(&mut Probe::new(id)), 50);
}

wrap_task! {
    struct Probe { id: TabId }
    impl Task {
        fn execute(&self) {
            probe(self.id);
        }
    }
}

fn probe(id: TabId) {
    let Some(mut tab) = WAITING.with_borrow_mut(|tabs| tabs.remove(&id)) else {
        return;
    };
    let Some(browser) = PAGES.with_borrow(|pages| pages.get(&id).map(|p| p.browser.clone())) else {
        return;
    };
    if tab.ready {
        // The last retry may still be loading the empty page. Chromium can't
        // restore this tab's history until that finishes.
        if browser.is_loading() != 0 && Instant::now() < tab.deadline {
            WAITING.with_borrow_mut(|tabs| tabs.insert(id, tab));
            schedule(id);
            return;
        }
        send(id, Event::UBlockReady, &[]);
        if let Some(frame) = browser.main_frame() {
            frame.load_url(Some(&tab.destination.as_str().into()));
        }
        return;
    }
    if Instant::now() >= tab.deadline {
        send(
            id,
            Event::Failure("uBlock Origin did not initialize. Navigation stopped.".into()),
            &[],
        );
        // Keep this tab closed to navigation until the user closes it.
        WAITING.with_borrow_mut(|tabs| tabs.insert(id, tab));
        return;
    }
    tab.probes += 1;
    let retry = tab.probes.is_multiple_of(10);
    let blank = tab.blank.clone();
    WAITING.with_borrow_mut(|tabs| tabs.insert(id, tab));
    if browser.is_loading() == 0
        && let Some(frame) = browser.main_frame()
    {
        if CefString::from(&frame.url()).to_string() == blank {
            // allReadyAfter is populated after webRequest.start() in the pinned release.
            frame.execute_java_script(Some(&r#"
                        (() => {
                            if (location.protocol !== 'chrome-extension:' || location.pathname !== '/blank.html') return;
                            if (!chrome.runtime?.id) return;
                            const ubo = chrome.extension?.getBackgroundPage()?.µBlock;
                            if (!ubo?.readyToFilter || !/^\d+ ms/.test(ubo.supportStats.allReadyAfter)) return;
                            document.title = 'ubo-ready';
                        })()
                    "#.into()), None, 1);
        }
        // A first-install runtime.reload() can invalidate this extension document.
        if retry {
            frame.load_url(Some(&blank.as_str().into()));
        }
    }
    schedule(id);
}
