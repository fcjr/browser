//! Chromium's half of site data sharing. Rune's broker owns the policy.
//!
//! Cookies use two exports from our CEF patch. Storage uses a hidden page per
//! site. Every request that page makes is answered here, so nothing reaches
//! the network, but it reads and writes the site's own first-party storage.
use super::*;
use serde_json::{Value, json};
use std::{
    ffi::{c_char, c_int, c_void},
    sync::OnceLock,
};

const AGENT: &str = include_str!("../../../engines/site-data.js");
const PAGE: &[u8] = b"<!doctype html><link rel=icon href=\"data:,\"><title></title>";

pub fn enabled() -> bool {
    std::env::var("BROWSER_SITE_DATA").as_deref() == Ok("1")
}

fn report(message: Value) {
    let bytes = message.to_string().into_bytes();
    send(0, Event::SiteData(bytes.len()), &bytes);
}

type Sink = extern "C" fn(*const c_char, usize);
struct Cookies {
    observe: extern "C" fn(Sink),
    apply: extern "C" fn(*const c_char, usize),
}

// The CEF loader keeps its handle private, so its symbols need a second lookup.
pub fn export(name: &std::ffi::CStr) -> Option<*mut c_void> {
    #[cfg(target_os = "macos")]
    {
        unsafe extern "C" {
            fn dlopen(path: *const c_char, mode: c_int) -> *mut c_void;
            fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
        }
        const NOLOAD_LAZY: c_int = 0x10 | 0x1;
        let path = std::env::current_exe().ok()?.parent()?.join(
            "../Frameworks/Chromium Embedded Framework.framework/Chromium Embedded Framework",
        );
        let path = path.canonicalize().ok()?;
        let path = std::ffi::CString::new(path.to_str()?).ok()?;
        // SAFETY: CEF is already loaded for the life of the process.
        let symbol = unsafe {
            let handle = dlopen(path.as_ptr(), NOLOAD_LAZY);
            if handle.is_null() {
                return None;
            }
            dlsym(handle, name.as_ptr())
        };
        (!symbol.is_null()).then_some(symbol)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = name;
        None
    }
}

fn cookies() -> Option<&'static Cookies> {
    static EXPORTS: OnceLock<Option<Cookies>> = OnceLock::new();
    EXPORTS
        .get_or_init(|| {
            let observe = export(c"browser_cookies_observe")?;
            let apply = export(c"browser_cookies_apply")?;
            // SAFETY: both signatures match engines/patches/cef/site-cookies.patch.
            unsafe {
                Some(Cookies {
                    observe: std::mem::transmute::<*mut c_void, extern "C" fn(Sink)>(observe),
                    apply: std::mem::transmute::<*mut c_void, extern "C" fn(*const c_char, usize)>(
                        apply,
                    ),
                })
            }
        })
        .as_ref()
}

extern "C" fn cookie_message(json: *const c_char, length: usize) {
    // SAFETY: the patch passes a valid UTF-8 buffer for this call only.
    let bytes = unsafe { std::slice::from_raw_parts(json.cast::<u8>(), length) };
    send(0, Event::SiteData(length), bytes);
}

struct Agent {
    browser: Browser,
    _observer: Option<Registration>,
    next: i32,
    context: Option<i64>,
    waiting: Vec<Value>,
}

thread_local! {
    static AGENTS: RefCell<HashMap<String, Agent>> = RefCell::new(HashMap::new());
}

fn with<T>(origin: &str, run: impl FnOnce(&mut Agent) -> T) -> Option<T> {
    AGENTS.with_borrow_mut(|agents| agents.get_mut(origin).map(run))
}

impl Agent {
    // CEF requires increasing IDs. Fixed setup steps come first.
    fn call(&mut self, method: &str, params: Value) {
        self.next += 1;
        let message = json!({"id": self.next, "method": method, "params": params}).to_string();
        if let Some(host) = self.browser.host() {
            host.send_dev_tools_message(Some(message.as_bytes()));
        }
    }

    fn post(&mut self, message: Value) {
        let Some(context) = self.context else {
            self.waiting.push(message);
            return;
        };
        // Embed the JSON as a string literal. It is data, never code.
        let argument = Value::String(message.to_string()).to_string();
        self.call(
            "Runtime.evaluate",
            json!({"contextId": context, "expression": format!("void runeAgent({argument})")}),
        );
    }
}

fn close(origin: &str) {
    if let Some(agent) = AGENTS.with_borrow_mut(|agents| agents.remove(origin))
        && let Some(host) = agent.browser.host()
    {
        host.close_browser(1);
    }
}

pub fn shutdown() {
    for origin in AGENTS.with_borrow(|agents| agents.keys().cloned().collect::<Vec<_>>()) {
        close(&origin);
    }
}

fn fail(origin: &str, reason: &str) {
    close(origin);
    report(json!({"site": origin, "failed": reason}));
}

fn open(origin: &str) {
    if AGENTS.with_borrow(|agents| agents.contains_key(origin)) {
        with(origin, |agent| agent.post(json!({"open": true})));
        return;
    }
    let mut client = AgentClient::new(origin.into());
    let window = WindowInfo {
        windowless_rendering_enabled: 1,
        runtime_style: RuntimeStyle::ALLOY,
        ..Default::default()
    };
    // Keep the page visible, so Chromium doesn't throttle it. A static page
    // paints once.
    let settings = BrowserSettings {
        windowless_frame_rate: 1,
        ..Default::default()
    };
    let Some(browser) = browser_host_create_browser_sync(
        Some(&window),
        Some(&mut client),
        Some(&"".into()),
        Some(&settings),
        None,
        None,
    ) else {
        report(json!({"site": origin, "failed": "cannot create a page"}));
        return;
    };
    let observer = browser.host().and_then(|host| {
        host.add_dev_tools_message_observer(Some(&mut Observer::new(origin.into())))
    });
    let mut agent = Agent {
        browser,
        _observer: observer,
        next: 0,
        context: None,
        waiting: vec![json!({"open": true})],
    };
    // A service worker would otherwise answer this navigation with site code.
    agent.call("Network.enable", json!({}));
    agent.call("Network.setBypassServiceWorker", json!({"bypass": true}));
    agent.call("Runtime.enable", json!({}));
    agent.call("Runtime.addBinding", json!({"name": "runeSend"}));
    AGENTS.with_borrow_mut(|agents| agents.insert(origin.into(), agent));
    with(origin, |agent| {
        agent.call("Page.navigate", json!({"url": format!("{origin}/")}))
    });
}

// Site content scripts can run in the main world. Keep ours out of reach.
fn loaded(origin: &str, frame: &str) {
    with(origin, |agent| {
        agent.call(
            "Page.createIsolatedWorld",
            json!({"frameId": frame, "worldName": "rune-site-data"}),
        );
        agent.call("Storage.trackIndexedDBForOrigin", json!({"origin": origin}));
    });
}

fn start(origin: &str, context: i64) {
    let script = format!(
        r#"{AGENT};
        if (location.origin !== {origin}) throw new Error("wrong origin");
        globalThis.runeAgent = siteDataAgent({{
            indexedDB,
            local: {{
                all() {{
                    const all = {{}};
                    for (let i = 0; i < localStorage.length; i++) {{
                        const key = localStorage.key(i);
                        all[JSON.stringify(key)] = JSON.stringify(localStorage.getItem(key));
                    }}
                    return all;
                }},
                set(key, value) {{
                    if (value === null) localStorage.removeItem(JSON.parse(key));
                    else localStorage.setItem(JSON.parse(key), JSON.parse(value));
                }},
            }},
            send: (message) => runeSend(JSON.stringify(message)),
            delay: (ms) => new Promise((resolve) => setTimeout(resolve, ms)),
        }});
        addEventListener("storage", (event) => {{
            if (event.storageArea === localStorage) runeSend('{{"changed":"local"}}');
        }});
        0"#,
        origin = Value::from(origin),
    );
    with(origin, |agent| {
        agent.call(
            "Runtime.evaluate",
            json!({"contextId": context, "expression": script}),
        );
        agent.context = Some(context);
        for message in std::mem::take(&mut agent.waiting) {
            agent.post(message);
        }
    });
}

fn event(origin: &str, method: &str, params: &Value) {
    match method {
        "Runtime.executionContextCreated" => {
            let context = &params["context"];
            if context["name"] == "rune-site-data" {
                if let Some(id) = context["id"].as_i64() {
                    start(origin, id);
                }
            } else if context["origin"] == origin
                && context["auxData"]["isDefault"] == true
                && let Some(frame) = context["auxData"]["frameId"].as_str()
            {
                loaded(origin, frame);
            }
        }
        "Runtime.bindingCalled" => {
            let Some(mut message) = params["payload"]
                .as_str()
                .and_then(|p| serde_json::from_str::<Value>(p).ok())
            else {
                return;
            };
            if message["changed"] == "local" {
                with(origin, |agent| agent.post(json!({"scan": "local"})));
            } else if let Some(error) = message.get("error") {
                eprintln!("Site data for {origin}: {error}");
            } else if let Some(fields) = message.as_object_mut() {
                fields.insert("site".into(), origin.into());
                report(message);
            }
        }
        "Storage.indexedDBContentUpdated" | "Storage.indexedDBListUpdated" => {
            with(origin, |agent| agent.post(json!({"scan": "databases"})));
        }
        _ => {}
    }
}

const EVENTS: [&str; 4] = [
    "Runtime.executionContextCreated",
    "Runtime.bindingCalled",
    "Storage.indexedDBContentUpdated",
    "Storage.indexedDBListUpdated",
];

wrap_task! {
    struct Handle { origin: String, method: String, params: Vec<u8> }
    impl Task {
        fn execute(&self) {
            if let Ok(params) = serde_json::from_slice(&self.params) {
                event(&self.origin, &self.method, &params);
            }
        }
    }
}

wrap_task! {
    struct Fail { origin: String, reason: &'static str }
    impl Task {
        fn execute(&self) {
            fail(&self.origin, self.reason);
        }
    }
}

wrap_dev_tools_message_observer! {
    struct Observer { origin: String }
    impl DevToolsMessageObserver {
        fn on_dev_tools_event(&self, _browser: Option<&mut Browser>, method: Option<&CefString>, params: Option<&[u8]>) {
            let (Some(method), Some(params)) = (method, params) else { return };
            let method = method.to_string();
            if EVENTS.contains(&method.as_str()) {
                // CEF forbids DevTools calls from inside this callback.
                post_task(ThreadId::UI, Some(&mut Handle::new(self.origin.clone(), method, params.to_vec())));
            }
        }
        fn on_dev_tools_method_result(&self, _browser: Option<&mut Browser>, _id: i32, success: i32, result: Option<&[u8]>) {
            let text = String::from_utf8_lossy(result.unwrap_or_default());
            if success == 0 || text.contains("\"exceptionDetails\"") {
                eprintln!("Site data for {}: {text}", self.origin);
            } else if text.contains("\"errorText\"") {
                post_task(ThreadId::UI, Some(&mut Fail::new(self.origin.clone(), "cannot load a page")));
            }
        }
    }
}

wrap_client! {
    struct AgentClient { origin: String }
    impl Client {
        fn render_handler(&self) -> Option<RenderHandler> { Some(Blank::new()) }
        fn life_span_handler(&self) -> Option<LifeSpanHandler> { Some(Lifetime::new(0)) }
        fn request_handler(&self) -> Option<RequestHandler> {
            Some(AgentRequests::new(self.origin.clone()))
        }
    }
}

wrap_render_handler! {
    struct Blank {}
    impl RenderHandler {
        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            if let Some(rect) = rect {
                *rect = Rect { x: 0, y: 0, width: 1, height: 1 };
            }
        }
    }
}

wrap_request_handler! {
    struct AgentRequests { origin: String }
    impl RequestHandler {
        fn resource_request_handler(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _navigation: i32,
            _download: i32,
            _initiator: Option<&CefString>,
            _disable: Option<&mut i32>,
        ) -> Option<ResourceRequestHandler> {
            Some(Offline::new())
        }
        fn on_render_process_terminated(&self, _browser: Option<&mut Browser>, _status: TerminationStatus,
            _code: i32, _message: Option<&CefString>) {
            post_task(ThreadId::UI, Some(&mut Fail::new(self.origin.clone(), "renderer stopped")));
        }
    }
}

wrap_resource_request_handler! {
    struct Offline {}
    impl ResourceRequestHandler {
        fn on_before_resource_load(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>,
            _request: Option<&mut Request>, _callback: Option<&mut Callback>) -> ReturnValue {
            ReturnValue::CONTINUE
        }
        fn resource_handler(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>,
            _request: Option<&mut Request>) -> Option<ResourceHandler> {
            Some(BlankPage::new(std::sync::Arc::default()))
        }
    }
}

wrap_resource_handler! {
    struct BlankPage { position: std::sync::Arc<std::sync::atomic::AtomicUsize> }
    impl ResourceHandler {
        fn open(&self, _request: Option<&mut Request>, handle: Option<&mut i32>, _callback: Option<&mut Callback>) -> i32 {
            if let Some(handle) = handle { *handle = 1; }
            1
        }
        fn response_headers(&self, response: Option<&mut Response>, length: Option<&mut i64>, _redirect: Option<&mut CefString>) {
            if let Some(response) = response {
                response.set_status(200);
                response.set_mime_type(Some(&"text/html".into()));
                response.set_header_by_name(Some(&"Content-Security-Policy".into()),
                    Some(&"default-src 'none'; img-src data:".into()), 1);
                response.set_header_by_name(Some(&"Cache-Control".into()), Some(&"no-store".into()), 1);
            }
            if let Some(length) = length { *length = PAGE.len() as i64; }
        }
        fn read(&self, out: *mut u8, size: i32, read: Option<&mut i32>, _callback: Option<&mut ResourceReadCallback>) -> i32 {
            use std::sync::atomic::Ordering;
            let start = self.position.load(Ordering::Relaxed);
            let count = (PAGE.len() - start).min(size.max(0) as usize);
            // SAFETY: CEF supplies at least `size` writable bytes for this call.
            unsafe { ptr::copy_nonoverlapping(PAGE[start..].as_ptr(), out, count) };
            self.position.store(start + count, Ordering::Relaxed);
            if let Some(read) = read { *read = count as i32; }
            i32::from(count > 0)
        }
    }
}

pub fn receive(bytes: &[u8]) {
    let Ok(message) = serde_json::from_slice::<Value>(bytes) else {
        return;
    };
    if let Some(cookie) = message.get("cookie") {
        if let Some(exports) = cookies() {
            let json = cookie.to_string();
            (exports.apply)(json.as_ptr().cast(), json.len());
        }
    } else if message.get("observe").is_some() {
        match cookies() {
            Some(exports) => (exports.observe)(cookie_message),
            None => eprintln!("This Chromium build cannot share cookies"),
        }
    } else if let Some(origin) = message["site"].as_str() {
        if message.get("open").is_some() {
            open(origin);
        } else if message.get("close").is_some() {
            close(origin);
        } else {
            with(origin, |agent| agent.post(message.clone()));
        }
    }
}

wrap_task! {
    pub struct Receive { bytes: Vec<u8> }
    impl Task {
        fn execute(&self) {
            if !STOPPING.get() {
                receive(&self.bytes);
            }
        }
    }
}
