//! A tab owns a single bounded record. Only the browser process routes
//! individual parts to their committed frames, including out-of-process ones.
mod assets;
use super::*;
use browser_protocol::{
    Document,
    document::{FrameKey, MAX_DOCUMENT_BYTES},
};
use std::collections::HashSet;

const BIND: &str = "browser.session.bind";
const MEDIA: &str = "browser.session.media";
const SAVE: &str = "browser.session.save";
const PROBE: &str = "browser.session.probe";
const READY: &str = "browser.session.ready";
const BLANK: &str = "browser.session.blank";

fn url(frame: &Frame) -> String {
    CefString::from(&frame.url()).to_string()
}
fn id(frame: &Frame) -> String {
    CefString::from(&frame.identifier()).to_string()
}

struct Binding {
    token: i32,
    path: Vec<FrameKey>,
    origin: String,
    ready: bool,
}

pub struct Channel {
    pub permissions: permissions::Pending,
    id: TabId,
    sequence: Cell<i32>,
    url: RefCell<String>,
    document: RefCell<Option<Document>>,
    children: RefCell<HashMap<String, Binding>>,
    next_child: Cell<i32>,
    issued: RefCell<HashSet<(i32, String)>>,
}

impl Channel {
    pub fn new(id: TabId) -> Self {
        Self {
            id,
            permissions: Default::default(),
            sequence: Cell::new(0),
            url: RefCell::default(),
            document: RefCell::default(),
            children: RefCell::default(),
            next_child: Cell::new(0),
            issued: RefCell::default(),
        }
    }

    pub fn tab_id(&self) -> TabId {
        self.id
    }

    pub fn commit(&self, url: &str) -> i32 {
        self.permissions.cancel(self.id);
        let next = self.sequence.get().checked_add(1).unwrap_or(1);
        self.sequence.set(next);
        self.url.replace(url.to_owned());
        self.document.take();
        self.issued.borrow_mut().clear();
        self.children.borrow_mut().clear();
        next
    }

    pub fn main_matches(&self, frame: &Frame) -> bool {
        frame.is_valid() != 0
            && frame.is_main() != 0
            && url(frame) == *self.url.borrow()
            && frame
                .browser()
                .and_then(|b| b.main_frame())
                .is_some_and(|main| id(&main) == id(frame))
    }

    pub fn bind(&self, frame: &Frame, sequence: i32, document: Document) {
        if sequence <= 0 || sequence != self.sequence.get() || !self.main_matches(frame) {
            return;
        }
        let Some(document) = document.checked() else {
            return;
        };
        self.send_bind(frame, sequence, document.for_frame(&[]));
        self.document.replace(Some(document));

        // A fast child can commit before the UI has answered the main commit.
        if let Some(browser) = frame.browser() {
            let mut ids = CefStringList::new();
            browser.frame_identifiers(Some(&mut ids));
            for key in ids {
                if let Some(child) = browser.frame_by_identifier(Some(&key.as_str().into()))
                    && child.is_main() == 0
                {
                    self.attach(&child);
                }
            }
        }
    }

    // CEF owns the URL and name at each level. A renderer supplies only
    // sibling indices to distinguish anonymous or identically named frames.
    fn path(&self, frame: &Frame) -> Option<(Vec<FrameKey>, String)> {
        let mut current = frame.clone();
        let mut path = Vec::new();
        let mut origin = None;
        loop {
            if current.is_valid() == 0 {
                return None;
            }
            let url = url(&current);
            if let Some(rest) = url
                .strip_prefix("https://")
                .or_else(|| url.strip_prefix("http://"))
            {
                let authority = rest.split(['/', '?', '#']).next()?;
                if authority.is_empty() || authority.contains('@') {
                    return None;
                }
                origin.get_or_insert_with(|| {
                    url[..url.len() - rest.len() + authority.len()].to_owned()
                });
            } else if !matches!(url.as_str(), "about:blank" | "about:srcdoc") {
                return None;
            }
            if current.is_main() != 0 {
                if !self.main_matches(&current) {
                    return None;
                }
                path.reverse();
                return Some((path, origin?));
            }
            if path.len() == 8 || url.len() > 4096 {
                return None;
            }
            let mut name = CefString::from(&current.name()).to_string();
            // Chromium appends a random token to dynamically created frames.
            if name.starts_with("<!--") {
                name.clear();
            }
            if name.len() > 256 {
                return None;
            }
            path.push(FrameKey {
                url,
                name,
                index: 0,
            });
            current = current.parent()?;
        }
    }

    fn detach(&self, key: &str) {
        if let Some(old) = self.children.borrow_mut().remove(key) {
            self.issued
                .borrow_mut()
                .retain(|(token, _)| *token != old.token);
            if old.ready
                && self.document.borrow().as_ref().is_some_and(|d| {
                    d.frames.iter().any(|f| {
                        f.path == old.path
                            && f.fields.iter().any(|field| field.kind == "attachment")
                    })
                })
            {
                send(
                    self.id,
                    Event::DropAttachmentPrompts(self.sequence.get(), old.token),
                    &[],
                );
            }
        }
    }

    pub fn attach(&self, frame: &Frame) {
        if frame.is_main() != 0 || self.document.borrow().is_none() {
            return;
        }
        let key = id(frame);
        self.detach(&key);
        if key.is_empty() || self.children.borrow().len() >= 256 {
            return;
        }
        let Some((path, origin)) = self.path(frame) else {
            return;
        };
        let token = self.next_child.get().checked_sub(1).unwrap_or(-1);
        self.next_child.set(token);
        self.children.borrow_mut().insert(
            key,
            Binding {
                token,
                path,
                origin: origin.clone(),
                ready: false,
            },
        );
        transmit(frame, ProcessId::RENDERER, PROBE, token, &[&origin]);
    }

    fn receive_child(
        &self,
        frame: &Frame,
        token: i32,
        slots: Option<&str>,
    ) -> Option<Vec<FrameKey>> {
        let (mut path, origin) = self.path(frame)?;
        let mut children = self.children.borrow_mut();
        let binding = children.get_mut(&id(frame))?;
        if token != binding.token || binding.origin != origin || binding.path.len() != path.len() {
            return None;
        }
        if let Some(slots) = slots {
            if binding.ready || slots.len() > 88 {
                return None;
            }
            let mut slots = slots.split('.');
            for key in &mut binding.path {
                key.index = slots.next()?.parse().ok()?;
            }
            if slots.next().is_some() {
                return None;
            }
            binding.ready = true;
        }
        for (key, saved) in path.iter_mut().zip(&binding.path) {
            key.index = saved.index;
        }
        (binding.ready && path == binding.path).then_some(path)
    }

    pub fn receive(
        &self,
        frame: Option<&mut Frame>,
        source: ProcessId,
        message: Option<&mut ProcessMessage>,
    ) -> i32 {
        let (Some(frame), Some(message)) = (frame, message) else {
            return 0;
        };
        if source != ProcessId::RENDERER {
            return 0;
        }
        let name = CefString::from(&message.name()).to_string();
        if !matches!(name.as_str(), SAVE | READY | BLANK | MEDIA) {
            return 0;
        }
        if self.document.borrow().is_none() {
            return 1;
        }
        if name == BLANK {
            if url(frame) == "about:blank" {
                self.attach(frame);
            }
            return 1;
        }
        let Some(args) = message.argument_list() else {
            return 1;
        };
        if name == MEDIA {
            if args.size() == 3 && self.bound_path(frame, args.int(0)).is_some() {
                self.store_asset(
                    frame,
                    args.int(0),
                    &CefString::from(&args.string(1)).to_string(),
                    CefString::from(&args.string(2)).to_string(),
                );
            }
            return 1;
        }
        if args.size() != 2 {
            return 1;
        }
        let token = args.int(0);
        let data = CefString::from(&args.string(1)).to_string();
        if name == READY {
            if let Some(path) = self.receive_child(frame, token, Some(&data))
                && let Some(document) = self.document.borrow().as_ref()
            {
                self.send_bind(frame, token, document.for_frame(&path));
            }
            return 1;
        }
        let Some(path) = self.bound_path(frame, token) else {
            return 1;
        };
        if let Some(mut data) = Document::decode(&data)
            && let Some(document) = self.document.borrow_mut().as_mut()
        {
            // A renderer may retain a reference it already owns, or consume
            // a new file issued for this specific frame and navigation.
            if data.assets().next().is_some() {
                let old = document.for_frame(&path);
                let mut issued = self.issued.borrow_mut();
                data.fields.retain_mut(|field| {
                    let Some(asset) = &field.asset else {
                        return true;
                    };
                    if let Some(previous) = old
                        .fields
                        .iter()
                        .find(|f| f.key == field.key && f.asset.as_ref() == Some(asset))
                    {
                        if field.kind == "attachment" {
                            field.value.clone_from(&previous.value);
                        }
                    } else if !issued.remove(&(token, asset.clone())) {
                        field.asset = None;
                        return field.kind != "attachment";
                    }
                    true
                });
            }
            document.update_frame(&path, data);
            send(
                self.id,
                Event::Document(self.sequence.get(), document.clone()),
                &[],
            );
        }
        1
    }
}

wrap_frame_handler! {
    pub struct Frames { channel: Local<Channel> }
    impl FrameHandler {
        fn on_frame_detached(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>) {
            if let Some(frame) = frame {
                self.channel.detach(&id(frame));
            }
        }
    }
}

pub fn transmit(frame: &Frame, target: ProcessId, name: &str, token: i32, strings: &[&str]) {
    let Some(mut message) = process_message_create(Some(&name.into())) else {
        return;
    };
    let Some(args) = message.argument_list() else {
        return;
    };
    args.set_int(0, token);
    for (i, value) in strings.iter().enumerate() {
        args.set_string(i + 1, Some(&(*value).into()));
    }
    frame.send_process_message(target, Some(&mut message));
}

// This function is passed directly to a private closure, never published on
// window. No page text, URL or restored value is evaluated as source code.
wrap_v8_handler! {
    struct Publish {}
    impl V8Handler {
        fn execute(&self, _name: Option<&CefString>, _object: Option<&mut V8Value>,
            arguments: Option<&[Option<V8Value>]>, _retval: Option<&mut Option<V8Value>>,
            _exception: Option<&mut CefString>) -> i32 {
            let Some([Some(sequence), Some(data), extra @ ..]) = arguments else { return 0 };
            let Some(frame) = v8_context_get_current_context().and_then(|c| c.frame()) else { return 0 };
            if sequence.is_int() == 0 || data.is_string() == 0 { return 0; }
            let json = CefString::from(&data.string_value()).to_string();
            if let [Some(bytes)] = extra {
                if json.len() > 32 || bytes.is_string() == 0 {return 0;}
                let payload = CefString::from(&bytes.string_value()).to_string();
                if payload.len() > browser_protocol::document::MAX_ASSET_BYTES {return 0;}
                transmit(&frame, ProcessId::BROWSER, MEDIA, sequence.int_value(), &[&json,&payload]);
                return 1;
            }
            if json.len() > MAX_DOCUMENT_BYTES {return 0;}
            transmit(&frame, ProcessId::BROWSER, SAVE, sequence.int_value(), &[&json]);
            1
        }
    }
}

// Keep the original origin from context creation, before page code can
// redefine window.origin. Bind a child token only to the context that
// answered the probe, so a replacement document cannot inherit its reply.
struct Context {
    v8: V8Context,
    origin: String,
    token: i32,
    handler: Option<V8Value>,
}

thread_local! {
    static CONTEXTS: RefCell<Vec<Context>> = const { RefCell::new(Vec::new()) };
}

fn with_context<T>(context: &mut V8Context, f: impl FnOnce(&mut Context) -> T) -> Option<T> {
    CONTEXTS.with_borrow_mut(|items| {
        items
            .iter_mut()
            .find(|c| c.v8.is_same(Some(context)) != 0)
            .map(f)
    })
}

pub fn evaluate(context: &V8Context, script: &str) -> Option<V8Value> {
    let mut result = None;
    let mut error = None;
    context.eval(
        Some(&script.into()),
        None,
        1,
        Some(&mut result),
        Some(&mut error),
    );
    result
}

fn listener(context: &mut V8Context) -> Option<V8Value> {
    if let Some(handler) = with_context(context, |c| c.handler.clone())? {
        return Some(handler);
    }
    let factory = evaluate(context, include_str!("document.js"))?;
    let publish =
        v8_value_create_function(Some(&"saveDocument".into()), Some(&mut Publish::new()))?;
    let editors = evaluate(context, include_str!("document/editors.js"))?;
    let media = evaluate(context, include_str!("document/media.js"))?;
    let handler =
        factory.execute_function(None, Some(&[Some(publish), Some(editors), Some(media)]))?;
    if handler.is_function() == 0 {
        return None;
    }
    with_context(context, |c| c.handler = Some(handler.clone()))?;
    Some(handler)
}

fn process(frame: &Frame, context: &mut V8Context, name: &str, args: &ListValue) {
    let token = args.int(0);
    if name == MEDIA {
        if with_context(context, |c| c.token) == Some(token)
            && let Some(handler) = listener(context)
        {
            handler.execute_function(
                None,
                Some(&[
                    v8_value_create_int(token),
                    v8_value_create_string(Some(&CefString::from(&args.string(1)))),
                    v8_value_create_string(Some(&CefString::from(&args.string(2)))),
                    v8_value_create_bool(1),
                ]),
            );
        }
        return;
    }
    if name == PROBE {
        let expected = CefString::from(&args.string(1)).to_string();
        if frame.is_main() != 0 || !with_context(context, |c| c.origin == expected).unwrap_or(false)
        {
            return;
        }
        let Some(slots) = evaluate(
            context,
            r#"(() => {
            const slots = [];
            for (let w = self; w !== top; w = w.parent) {
                if (slots.length === 8) return;
                const parent = w.parent;
                let i = 0;
                while (i < parent.length && parent[i] !== w) ++i;
                if (i === parent.length) return;
                slots.unshift(i);
            }
            return slots.join(".");
        })()"#,
        ) else {
            return;
        };
        if slots.is_string() == 0 {
            return;
        }
        with_context(context, |c| c.token = token);
        transmit(
            frame,
            ProcessId::BROWSER,
            READY,
            token,
            &[&CefString::from(&slots.string_value()).to_string()],
        );
        return;
    }
    let url = CefString::from(&args.string(1));
    if CefString::from(&frame.url()).to_string() != url.to_string() {
        return;
    }
    if frame.is_main() == 0 && with_context(context, |c| c.token) != Some(token) {
        return;
    }
    with_context(context, |c| c.token = token);
    if let Some(handler) = listener(context) {
        handler.execute_function(
            None,
            Some(&[
                v8_value_create_int(token),
                v8_value_create_string(Some(&url)),
                v8_value_create_string(Some(&CefString::from(&args.string(2)))),
            ]),
        );
    }
}

wrap_render_process_handler! {
    pub struct Documents {}
    impl RenderProcessHandler {
        fn on_context_created(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, context: Option<&mut V8Context>) {
            let (Some(frame),Some(context)) = (frame,context) else {return};
            let Some(origin) = context.global().and_then(|g| g.value_bykey(Some(&"origin".into()))) else {return};
            let origin = CefString::from(&origin.string_value()).to_string();
            if !(origin.starts_with("https://") || origin.starts_with("http://")) {return;}
            if frame.is_main() != 0 {
                store::connect(context, &origin);
            }
            CONTEXTS.with_borrow_mut(|list| list.push(Context { v8: context.clone(), origin, token: 0, handler: None }));
            // An initial empty document can be edited without a navigation.
            if frame.is_main() == 0 && url(frame) == "about:blank" {
                transmit(frame, ProcessId::BROWSER, BLANK, 0, &[]);
            }
        }

        fn on_context_released(&self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>, context: Option<&mut V8Context>) {
            if let Some(context) = context {
                CONTEXTS.with_borrow_mut(|list| list.retain(|c| c.v8.is_same(Some(context)) == 0));
            }
        }

        fn on_process_message_received(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>,
            source: ProcessId, message: Option<&mut ProcessMessage>) -> i32 {
            let (Some(frame),Some(message)) = (frame,message) else { return 0 };
            let name = CefString::from(&message.name()).to_string();
            if source != ProcessId::BROWSER || !matches!(name.as_str(), BIND | PROBE | MEDIA) { return 0; }
            let Some(args) = message.argument_list() else { return 1 };
            let Some(mut context) = frame.v8_context() else { return 1 };
            if context.enter() == 0 { return 1; }
            process(frame, &mut context, &name, &args);
            context.exit();
            1
        }
    }
}
