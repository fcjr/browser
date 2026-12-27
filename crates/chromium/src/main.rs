//! One CEF process owns the pages in a profile. CEF itself starts sandbox helpers.
mod certificates;
mod context_menu;
mod devtools;
mod document;
mod downloads;
mod extensions;
#[cfg(target_os = "macos")]
mod mac;
mod permissions;
mod site_data;
mod store;
mod ublock;

use browser_protocol::{Command, Event, MAX_SITE_DATA, Pointer, TabId, frame_size, read, write};
use cef::{args::Args, rc::Rc, *};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    io, ptr,
    rc::Rc as Local,
    thread,
};

fn send(id: TabId, event: Event, bytes: &[u8]) {
    // Losing the receiver closes the input pipe too. The main loop then drains CEF.
    let _ = write(io::stdout().lock(), id, event, bytes);
}

#[cfg(target_os = "macos")]
#[unsafe(no_mangle)]
extern "C" fn browser_layer_context(tab: TabId, context: u32) {
    send(tab, Event::LayerContext(context), &[]);
}

struct Geometry {
    view: Cell<(i32, i32, f32)>,
    #[cfg(target_os = "macos")]
    screen: RefCell<Option<cef::Display>>,
}

impl Geometry {
    // Choose the display with the largest overlap in desktop points. A move
    // within one display doesn't require a new capture or surface ID.
    #[cfg(target_os = "macos")]
    fn update_display(&self, [x, y]: [i32; 2]) -> bool {
        let (width, height, _) = self.view.get();
        let rect = Rect {
            x,
            y,
            width,
            height,
        };
        let Some(next) = display_get_matching_bounds(Some(&rect), 0) else {
            return false;
        };
        let old = self.screen.replace(Some(next.clone()));
        old.is_none_or(|display| display.id() != next.id())
    }
}

#[cfg(target_os = "macos")]
thread_local! {
    // The host UI thread owns the Metal queue and surface pool.
    static METAL: bool = unsafe { browser_protocol::metal::connect() };
}

fn shared_textures() -> bool {
    #[cfg(target_os = "macos")]
    return METAL.with(|enabled| *enabled);
    #[cfg(not(target_os = "macos"))]
    false
}

#[cfg(target_os = "macos")]
fn native_capture(info: &AcceleratedPaintInfoCommon) -> bool {
    let view = &info.visible_rect;
    let content = &info.content_rect;
    let size = (view.width, view.height);
    view.x == 0
        && view.y == 0
        && content.x == 0
        && content.y == 0
        && (content.width, content.height) == size
        && (info.has_source_size == 0 || (info.source_size.width, info.source_size.height) == size)
}

wrap_render_handler! {
    struct Paint { id: TabId, geometry: Local<Geometry> }
    impl RenderHandler {
        fn on_scroll_offset_changed(&self, _browser: Option<&mut Browser>, x: f64, y: f64) {
            if !ublock::waiting(self.id) {
                // Chromium reports root-layer offsets in backing pixels.
                let scale = f64::from(self.geometry.view.get().2);
                send(self.id, Event::Scroll((x / scale).round() as i32, (y / scale).round() as i32), &[]);
            }
        }

        fn view_rect(&self, _browser: Option<&mut Browser>, rect: Option<&mut Rect>) {
            if let Some(rect) = rect {
                (rect.width, rect.height, _) = self.geometry.view.get();
            }
        }
        fn screen_info(&self, _browser: Option<&mut Browser>, info: Option<&mut ScreenInfo>) -> i32 {
            let Some(info) = info else { return 0 };
            let (width, height, scale) = self.geometry.view.get();
            info.device_scale_factor = scale;
            #[cfg(target_os = "macos")]
            if let Some(screen) = self.geometry.screen.borrow().as_ref() {
                info.rect = screen.bounds();
                info.available_rect = screen.work_area();
                return 1;
            }
            info.rect = Rect { width, height, ..Default::default() };
            info.available_rect = info.rect.clone();
            1
        }
        #[cfg(target_os = "macos")]
        fn on_accelerated_paint(
            &self,
            _browser: Option<&mut Browser>,
            kind: PaintElementType,
            _dirty: Option<&[Rect]>,
            info: Option<&AcceleratedPaintInfo>,
        ) {
            let Some(info) = info else { return };
            if kind != PaintElementType::VIEW { return; }
            let rect = &info.extra.visible_rect;
            // During a resize the capturer can fit a new compositor frame
            // into an older buffer. Keep the last native frame until the
            // capture catches up. CEF still receives its normal callback return.
            if !native_capture(&info.extra) { return; }
            // SAFETY: CEF owns the IOSurface until this UI-thread callback returns.
            let ok = unsafe { browser_protocol::metal::publish(
                self.id, info.shared_texture_io_surface, rect.width, rect.height
            ) };
            if ok {
                send(self.id, Event::MetalFrame, &[]);
            } else {
                send(self.id, Event::Failure("Metal frame transfer failed. Try BROWSER_GPU=0.".into()), &[]);
            }
        }
        fn on_paint(
            &self,
            _browser: Option<&mut Browser>,
            kind: PaintElementType,
            _dirty: Option<&[Rect]>,
            buffer: *const u8,
            width: i32,
            height: i32,
        ) {
            if kind != PaintElementType::VIEW || buffer.is_null() {
                return;
            }
            let Ok(len) = frame_size(width, height) else {
                return;
            };
            // SAFETY: CEF supplies a contiguous BGRA view valid only during this callback.
            let bytes = unsafe { std::slice::from_raw_parts(buffer, len) };
            send(self.id, Event::Frame(width, height), bytes);
        }
    }
}

// Both callbacks run on CEF's UI thread. Ignore icons that finish after
// another navigation or an updated icon declaration.
wrap_download_image_callback! {
    struct Favicon { id: TabId, revision: Local<Cell<u64>>, expected: u64 }
    impl DownloadImageCallback {
        fn on_download_image_finished(&self, _url: Option<&CefString>, _status: i32, image: Option<&mut Image>) {
            if self.revision.get() != self.expected { return; }
            let (mut w, mut h) = (0, 0);
            let Some(bitmap) = image.and_then(|image| image.as_bitmap(
                2., ColorType::RGBA_8888, AlphaType::POSTMULTIPLIED, Some(&mut w), Some(&mut h),
            )) else { return };
            let event = Event::Favicon(w, h);
            let Ok(len) = event.payload_size() else { return };
            let mut bytes = vec![0; len];
            if bitmap.data(Some(&mut bytes), 0) == len {
                send(self.id, event, &bytes);
            }
        }
    }
}

// CEF calls OnLoadStart immediately before OnAddressChange only on
// cross-document commits. A pushState/replaceState retains the viewport.
wrap_load_handler! {
    struct Loads { id: TabId, frontend: Option<Local<devtools::Frontend>>, new_document: Local<Cell<bool>>, documents: Local<document::Channel> }
    impl LoadHandler {
        fn on_loading_state_change(&self, _browser: Option<&mut Browser>, loading: i32, _back: i32, _forward: i32) {
            if !ublock::waiting(self.id) {
                send(self.id, Event::Loading(loading != 0), &[]);
            }
        }
        fn on_load_end(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, _status: i32) {
            if let (Some(frontend), Some(frame)) = (&self.frontend, frame) {
                frontend.loaded(frame);
            }
        }
        fn on_load_start(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>, _transition: TransitionType) {
            if let Some(frame) = frame {
                if frame.is_main() != 0 {
                    self.new_document.set(true);
                } else {
                    self.documents.attach(frame);
                }
            }
        }
    }
}

// OnAddressChange runs on the CEF UI thread, where the current-entry
// visitor is synchronous. Read Chromium's cursor, including same-document
// navigation, instead of inferring history from toolbar commands.
wrap_navigation_entry_visitor! {
    struct Cursor { id: TabId, url: String, same_document: bool, sequence: i32 }
    impl NavigationEntryVisitor {
        fn visit(&self, entry: Option<&mut NavigationEntry>, _current: i32, index: i32, total: i32) -> i32 {
            send(self.id, Event::Address {
                sequence: self.sequence,
                url: self.url.clone(),
                index: index.max(0) as usize,
                total: total.max(1) as usize,
                same_document: self.same_document,
                traversal: entry.as_ref().is_some_and(|entry| {
                    entry.transition_type().get_raw() & TransitionType::FORWARD_BACK_FLAG.get_raw() != 0
                }),
                reload: entry.as_ref().is_some_and(|entry| {
                    entry.transition_type().get_raw() & TransitionType::SOURCE_MASK.get_raw() == TransitionType::RELOAD.get_raw()
                }),
                post: entry.is_none_or(|entry| entry.has_post_data() != 0),
            }, &[]);
            0
        }
    }
}

wrap_display_handler! {
    struct Display { id: TabId, revision: Local<Cell<u64>>, new_document: Local<Cell<bool>>, documents: Local<document::Channel> }
    impl DisplayHandler {
        // Only extension popups follow the size of their content.
        fn on_auto_resize(&self, _browser: Option<&mut Browser>, size: Option<&Size>) -> i32 {
            if let Some(size) = size {
                send(self.id, Event::PopupSize(size.width, size.height), &[]);
            }
            1
        }
        fn on_cursor_change(
            &self,
            _browser: Option<&mut Browser>,
            _cursor: *mut u8,
            kind: CursorType,
            _custom: Option<&CursorInfo>,
        ) -> i32 {
            send(self.id, Event::Pointer(pointer(kind)), &[]);
            1
        }
        fn on_address_change(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            url: Option<&CefString>,
        ) {
            if !ublock::waiting(self.id) && frame.is_some_and(|f| f.is_main() != 0)
                && let Some(url) = url
                && let Some(host) = browser.and_then(|b| b.host())
            {
                self.revision.set(self.revision.get() + 1);
                let url = url.to_string();
                let sequence = self.documents.commit(&url);
                host.navigation_entries(Some(&mut Cursor::new(self.id, url, !self.new_document.replace(false), sequence)), 1);
            }
        }
        fn on_favicon_urlchange(&self, browser: Option<&mut Browser>, urls: Option<&mut CefStringList>) {
            let (Some(host), Some(urls)) = (browser.and_then(|b| b.host()), urls) else { return };
            // CefString::default() passes a null output pointer to CEF.
            let mut url = CefString::from("");
            let out: *mut cef_dll_sys::cef_string_utf16_t = (&mut url).into();
            if out.is_null() { return; }
            if string_list_value(Some(urls), 0, Some(&mut url)) == 0 { return; }
            let value = url.to_string();
            if !["https://", "http://", "data:image/"].iter().any(|prefix| value.starts_with(prefix)) {
                return;
            }
            let revision = self.revision.get() + 1;
            self.revision.set(revision);
            let mut callback = Favicon::new(self.id, self.revision.clone(), revision);
            host.download_image(Some(&url), 1, 32, 0, Some(&mut callback));
        }
        fn on_title_change(&self, browser: Option<&mut Browser>, title: Option<&CefString>) {
            if let Some(title) = title {
                if ublock::title(self.id, browser, &title.to_string()) { return; }
                send(self.id, Event::Title(title.to_string()), &[]);
            }
        }
    }
}

thread_local! { static LIVE: Cell<usize> = const{ Cell::new(0) }; }

fn pointer(kind: CursorType) -> Pointer {
    match kind {
        CursorType::HAND => Pointer::Hand,
        CursorType::IBEAM | CursorType::VERTICALTEXT => Pointer::Text,
        CursorType::GRAB => Pointer::Grab,
        CursorType::GRABBING => Pointer::Grabbing,
        CursorType::NOTALLOWED | CursorType::NODROP => Pointer::NotAllowed,
        CursorType::MOVE => Pointer::Move,
        CursorType::COLUMNRESIZE => Pointer::Column,
        CursorType::ROWRESIZE => Pointer::Row,
        CursorType::EASTRESIZE | CursorType::WESTRESIZE | CursorType::EASTWESTRESIZE => {
            Pointer::Horizontal
        }
        CursorType::NORTHRESIZE | CursorType::SOUTHRESIZE | CursorType::NORTHSOUTHRESIZE => {
            Pointer::Vertical
        }
        _ => Pointer::Default,
    }
}

fn open_link(
    id: TabId,
    browser: Option<&mut Browser>,
    url: Option<&CefString>,
    disposition: WindowOpenDisposition,
    user_gesture: i32,
) {
    let Some(url) = url.map(CefString::to_string) else {
        return;
    };
    // An extension's own pages can open each other, with or without a click.
    let extension = browser
        .and_then(|b| b.main_frame())
        .map(|frame| CefString::from(&frame.url()).to_string())
        .is_some_and(|page| {
            page.starts_with("chrome-extension://")
                && page.split('/').nth(2) == url.split('/').nth(2)
                && url.starts_with("chrome-extension://")
        });
    // Block popups that the user didn't ask for.
    let link = user_gesture != 0 && ["https://", "http://"].iter().any(|p| url.starts_with(p));
    if id != 0 && (link || extension) {
        let background = disposition == WindowOpenDisposition::NEW_BACKGROUND_TAB;
        send(id, Event::Open { url, background }, &[]);
    }
}

wrap_life_span_handler! {
    // Zero for hidden pages, which may not open anything.
    struct Lifetime { id: TabId }
    impl LifeSpanHandler {
        // Rune opens the address in a tab of its own. An untracked popup would
        // share this page's output and survive its tab.
        fn on_before_popup(
            &self,
            browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: i32,
            url: Option<&CefString>,
            _name: Option<&CefString>,
            disposition: WindowOpenDisposition,
            user_gesture: i32,
            _features: Option<&PopupFeatures>,
            _window: Option<&mut WindowInfo>,
            _client: Option<&mut Option<Client>>,
            _settings: Option<&mut BrowserSettings>,
            _extra: Option<&mut Option<DictionaryValue>>,
            _no_js: Option<&mut i32>,
        ) -> i32 {
            open_link(self.id, browser, url, disposition, user_gesture);
            1
        }

        fn on_after_created(&self, _browser: Option<&mut Browser>) {
            LIVE.set(LIVE.get() + 1);
        }
        fn on_before_close(&self, browser: Option<&mut Browser>) {
            LIVE.set(LIVE.get() - 1);
            if let Some(browser) = browser {
                let native = browser.identifier();
                extensions::forget(native);
                // Rune removes a page before closing it, so this one closed itself.
                let ours = |pages: &HashMap<TabId, Page>| {
                    pages.get(&self.id).is_some_and(|p| p.browser.identifier() == native)
                };
                if PAGES.with_borrow(ours) {
                    let page = PAGES.with_borrow_mut(|pages| pages.remove(&self.id));
                    drop(page);
                    ublock::cancel(self.id);
                    send(self.id, Event::Closed, &[]);
                }
            }
            check_quit();
        }
    }
}

wrap_request_handler! {
    struct Requests { id: TabId, documents: Local<document::Channel> }
    impl RequestHandler {
        fn on_open_urlfrom_tab(
            &self,
            browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            url: Option<&CefString>,
            disposition: WindowOpenDisposition,
            user_gesture: i32,
        ) -> i32 {
            // A command click or middle click. CEF would replace this page.
            if disposition == WindowOpenDisposition::CURRENT_TAB {
                return 0;
            }
            open_link(self.id, browser, url, disposition, user_gesture);
            1
        }
        fn on_render_process_terminated(
            &self,
            _browser: Option<&mut Browser>,
            _status: TerminationStatus,
            _code: i32,
            _message: Option<&CefString>,
        ) {
            self.documents.permissions.cancel(self.id);
            send(self.id, Event::RendererGone, &[]);
        }
    }
}

wrap_find_handler! {
    struct PageFind { id: TabId, request: Local<Cell<u64>> }
    impl FindHandler {
        fn on_find_result(&self, _browser: Option<&mut Browser>, _identifier: i32,
            count: i32, rect: Option<&Rect>, active: i32, final_update: i32) {
            // Chromium discards superseded searches. Tag the result for Rune
            // too, since the field may have changed while IPC was in flight.
            if final_update != 0 && count >= 0 {
                send(self.id, Event::FindResult {
                    request: self.request.get(),
                    active: active.clamp(0, count),
                    count,
                    selection: rect.map_or([0; 4], |r| [r.x, r.y, r.width, r.height]),
                }, &[]);
            }
        }
    }
}

#[derive(Clone)]
struct PageHandlers {
    id: TabId,
    loads: LoadHandler,
    requests: RequestHandler,
    paint: RenderHandler,
    display: DisplayHandler,
    menu: ContextMenuHandler,
    find: FindHandler,
    downloads: DownloadHandler,
}

wrap_client! {
    struct PageClient {
        documents: Local<document::Channel>,
        handlers: PageHandlers
    }
    impl Client {
        fn download_handler(&self) -> Option<DownloadHandler> { Some(self.handlers.downloads.clone()) }
        fn permission_handler(&self) -> Option<PermissionHandler> {
            Some(permissions::Handler::new(self.documents.clone()))
        }
        fn find_handler(&self) -> Option<FindHandler> { Some(self.handlers.find.clone()) }
        fn on_process_message_received(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>,
            source: ProcessId, message: Option<&mut ProcessMessage>) -> i32 {
            if store::receive(self.handlers.id, frame.as_deref(), source, message.as_deref()) {
                return 1;
            }
            self.documents.receive(frame, source, message)
        }
        fn frame_handler(&self) -> Option<FrameHandler> {
            Some(document::Frames::new(self.documents.clone()))
        }
        fn load_handler(&self) -> Option<LoadHandler> { Some(self.handlers.loads.clone()) }
        fn request_handler(&self) -> Option<RequestHandler> {
            Some(self.handlers.requests.clone())
        }
        fn context_menu_handler(&self) -> Option<ContextMenuHandler> {
            Some(self.handlers.menu.clone())
        }
        fn render_handler(&self) -> Option<RenderHandler> {
            Some(self.handlers.paint.clone())
        }
        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(self.handlers.display.clone())
        }
        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(Lifetime::new(self.handlers.id))
        }
    }
}

wrap_browser_process_handler! {
    struct Ready {}
    impl BrowserProcessHandler {
        fn on_context_initialized(&self) {
            // The custom runtime holds this notification until extensions
            // can observe the first navigation. Leave commands in the pipe.
            if let Err(reason) = ublock::configure_profile() {
                eprintln!("Cannot enable unpacked extensions: {reason}");
                quit_message_loop();
                return;
            }
            if let Err(reason) = downloads::configure_profile() {
                eprintln!("Cannot isolate downloads: {reason}");
                quit_message_loop();
                return;
            }
            extensions::start();
            read_commands();
        }
    }
}

wrap_app! {
    struct HostApp { handler: BrowserProcessHandler }
    impl App {
        fn render_process_handler(&self) -> Option<RenderProcessHandler> {
            Some(document::Documents::new())
        }
        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(self.handler.clone())
        }

        fn on_before_command_line_processing(
            &self,
            _kind: Option<&CefString>,
            cmd: Option<&mut CommandLine>,
        ) {
            if let Some(cmd) = cmd {
                // This unsigned prototype must never request Chrome Safe Storage.
                #[cfg(target_os = "macos")]
                cmd.append_switch(Some(&"use-mock-keychain".into()));
                for flag in [
                    "no-startup-window",
                    "disable-component-update",
                    "disable-background-networking",
                ] {
                    cmd.append_switch(Some(&flag.into()));
                }
                // These sessions tie a cookie to a key inside Chromium. A copy
                // stops working at the next refresh. CEF has already disabled
                // features it depends on here, so add to its list.
                if site_data::enabled() {
                    let name = "disable-features".into();
                    let mut features = CefString::from(&cmd.switch_value(Some(&name))).to_string();
                    if !features.is_empty() {
                        features.push(',');
                    }
                    features.push_str("DeviceBoundSessions");
                    cmd.append_switch_with_value(Some(&name), Some(&features.as_str().into()));
                }
            }
        }
    }
}

struct Page {
    id: TabId,
    frontend: Option<Local<devtools::Frontend>>,
    documents: Local<document::Channel>,
    find_request: Local<Cell<u64>>,
    downloads: Local<downloads::Transfers>,
    focused: Cell<bool>,
    /// CEF event flags for the button held down on this page.
    held: Cell<u32>,
    browser: Browser,
    menu: Local<context_menu::PendingMenu>,
    geometry: Local<Geometry>,
}
impl Page {
    fn open(
        id: TabId,
        url: &str,
        mut extra: Option<DictionaryValue>,
        viewport: (i32, i32, f32),
        frontend: Option<Local<devtools::Frontend>>,
    ) -> Option<Self> {
        let geometry = Local::new(Geometry {
            view: Cell::new(viewport),
            #[cfg(target_os = "macos")]
            screen: RefCell::new(display_get_primary()),
        });
        let menu = Local::new(context_menu::PendingMenu::default());
        let new_document = Local::new(Cell::new(true));
        let documents = Local::new(document::Channel::new(id));
        let find_request = Local::new(Cell::new(0));
        let downloads = Local::new(downloads::Transfers::default());
        let mut client = PageClient::new(
            documents.clone(),
            PageHandlers {
                id,
                loads: Loads::new(
                    id,
                    frontend.clone(),
                    new_document.clone(),
                    documents.clone(),
                ),
                requests: Requests::new(id, documents.clone()),
                paint: Paint::new(id, geometry.clone()),
                display: Display::new(
                    id,
                    Local::new(Cell::new(0)),
                    new_document,
                    documents.clone(),
                ),
                menu: context_menu::PageMenu::new(id, menu.clone()),
                find: PageFind::new(id, find_request.clone()),
                downloads: downloads::Handler::new(id, downloads.clone()),
            },
        );
        let window = WindowInfo {
            windowless_rendering_enabled: 1,
            shared_texture_enabled: i32::from(shared_textures()),
            runtime_style: RuntimeStyle::ALLOY,
            ..Default::default()
        };
        let settings = BrowserSettings {
            windowless_frame_rate: if shared_textures() { 120 } else { 60 },
            ..Default::default()
        };
        let browser = browser_host_create_browser_sync(
            Some(&window),
            Some(&mut client),
            Some(&url.into()),
            Some(&settings),
            extra.as_mut(),
            None,
        )?;
        Some(Self {
            id,
            frontend,
            documents,
            find_request,
            downloads,
            focused: Cell::new(false),
            held: Cell::new(0),
            browser,
            geometry,
            menu,
        })
    }

    fn inspector(id: TabId, target: TabId) -> Option<Self> {
        let native =
            PAGES.with_borrow(|pages| pages.get(&target).map(|p| p.browser.identifier()))?;
        let extra = dictionary_value_create()?;
        if extra.set_int(Some(&"browser.devtools_target".into()), native) == 0 {
            return None;
        }
        Self::open(id, "", Some(extra), (960, 640, 1.), Some(Local::default()))
    }

    // CEF forwards every positive focus request to RenderWidgetHost::GotFocus.
    // Mouse presses only need to acquire focus when entering a different view.
    fn set_focus(&self, host: &BrowserHost, focused: bool) {
        self.focused.set(focused);
        host.set_focus(i32::from(focused));
    }

    fn dispatch(&self, command: Command) {
        let Some(host) = self.browser.host() else {
            return;
        };
        let mouse = |x, y| MouseEvent { x, y, modifiers: 0 };
        match command {
            #[cfg(target_os = "macos")]
            Command::CreateLayer(_) => {}
            Command::Create(_)
            | Command::Restore { .. }
            | Command::Popup(_)
            | Command::Extension(_)
            | Command::Inspect(_)
            | Command::SiteData(_) => {}
            Command::Close => {
                self.documents.permissions.cancel(self.id);
                self.menu.cancel();
                self.downloads.close(self.id);
                host.close_dev_tools();
                host.close_browser(1);
            }
            Command::AttachmentChoice(request, allow) => {
                self.documents.choose(&self.browser, request, allow)
            }
            Command::BindDocument(sequence, document) => {
                if let Some(frame) = self.browser.main_frame() {
                    self.documents.bind(&frame, sequence, document);
                }
            }
            Command::Navigate(url) => {
                if let Some(frame) = self.browser.main_frame() {
                    frame.load_url(Some(&url.as_str().into()));
                }
            }
            Command::PermissionDecision(token, mut allow) => {
                if !self
                    .browser
                    .main_frame()
                    .is_some_and(|f| self.documents.main_matches(&f))
                {
                    allow = None;
                }
                self.documents.permissions.decide(token, allow);
            }
            Command::ResetPermissions(url) => permissions::reset(&host, &self.browser, &url),
            Command::Download(download, action) => {
                self.downloads.dispatch(self.id, download, action)
            }
            Command::Certificates(request) => certificates::reply(self.id, &host, request),
            Command::Back => self.browser.go_back(),
            Command::Forward => self.browser.go_forward(),
            Command::DevTools(action) => {
                if let Some(frontend) = &self.frontend {
                    frontend.request(&self.browser, action);
                }
            }
            Command::Find {
                request,
                text,
                forward,
            } => {
                self.find_request.set(request);
                // In this Chromium revision findNext maps to find_match.
                // Select the first hit on a new query as well as on repeats.
                host.find(Some(&text.as_str().into()), i32::from(forward), 0, 1);
            }
            Command::StopFinding => host.stop_finding(1),
            Command::ZoomIn => host.zoom(ZoomCommand::IN),
            Command::ZoomOut => host.zoom(ZoomCommand::OUT),
            Command::ZoomReset => host.zoom(ZoomCommand::RESET),
            Command::SetMuted(muted) => host.set_audio_muted(i32::from(muted)),
            Command::ReloadIgnoreCache => self.browser.reload_ignore_cache(),
            Command::Reload => self.browser.reload(),
            Command::Stop => self.browser.stop_load(),
            Command::Resize(w, h, scale, _origin) => {
                let next = browser_protocol::viewport(w, h, scale);
                let old = self.geometry.view.replace(next);
                #[cfg(target_os = "macos")]
                let changed_display = self.geometry.update_display(_origin);
                #[cfg(not(target_os = "macos"))]
                let changed_display = false;
                if old.2 != next.2 || changed_display {
                    host.notify_screen_info_changed();
                }
                if old != next {
                    #[cfg(debug_assertions)]
                    if std::env::var("BROWSER_RENDER_TRACE").as_deref() == Ok("1") {
                        eprintln!(
                            "Chromium viewport {next:?}, shared textures {}",
                            shared_textures()
                        );
                    }
                    host.was_resized();
                }
            }
            Command::Focus(focused) => self.set_focus(&host, focused),
            Command::Visible(v) => {
                if !v {
                    self.menu.cancel();
                }
                host.was_hidden(i32::from(!v));
                self.set_focus(&host, v);
                if v {
                    host.invalidate(PaintElementType::VIEW);
                    extensions::activate(&self.browser);
                }
            }
            Command::Move(x, y) => {
                let modifiers = self.held.get();
                host.send_mouse_move_event(Some(&MouseEvent { x, y, modifiers }), 0)
            }
            Command::RightClick(x, y) => {
                if !self.focused.get() {
                    self.set_focus(&host, true);
                }
                for up in [0, 1] {
                    host.send_mouse_click_event(Some(&mouse(x, y)), MouseButtonType::RIGHT, up, 1);
                }
            }
            Command::MenuChoice(serial, choice) => self.menu.finish(serial, choice),
            Command::Button(x, y, up, press) => {
                if !up && !self.focused.get() {
                    self.set_focus(&host, true);
                }
                // CEF's EVENTFLAG_* bits.
                let (button, held) = if press.middle {
                    (MouseButtonType::MIDDLE, 1 << 5)
                } else {
                    (MouseButtonType::LEFT, 1 << 4)
                };
                let held = if up { 0 } else { held };
                let modifiers = held
                    | u32::from(press.shift) << 1
                    | u32::from(press.ctrl) << 2
                    | u32::from(press.alt) << 3
                    | u32::from(press.meta) << 7;
                // A drag selects text only while its moves report the button.
                self.held.set(held);
                host.send_mouse_click_event(
                    Some(&MouseEvent { x, y, modifiers }),
                    button,
                    i32::from(up),
                    press.clicks,
                )
            }
            Command::Wheel(x, y, dx, dy) => host.send_mouse_wheel_event(Some(&mouse(x, y)), dx, dy),
            Command::Key(code, ch) => {
                for kind in [
                    KeyEventType::RAWKEYDOWN,
                    KeyEventType::CHAR,
                    KeyEventType::KEYUP,
                ] {
                    if ch == 0 && kind == KeyEventType::CHAR {
                        continue;
                    }
                    // CEF synthesizes an NSEvent on macOS. A zero native code
                    // is the A key, even for Enter in the DevTools console.
                    #[cfg(target_os = "macos")]
                    let (native_key_code, ch) = match (code, ch) {
                        (13, _) => (36, 13),
                        (9, _) => (48, 9),
                        (8, _) => (51, 127),
                        (27, _) => (53, 27),
                        (46, 0) => (117, 0xf728),
                        (37, 0) => (123, 0xf702),
                        (39, 0) => (124, 0xf703),
                        (40, 0) => (125, 0xf701),
                        (38, 0) => (126, 0xf700),
                        _ => (0, ch),
                    };
                    host.send_key_event(Some(&KeyEvent {
                        #[cfg(target_os = "macos")]
                        native_key_code,
                        type_: kind,
                        windows_key_code: if kind == KeyEventType::CHAR {
                            ch.into()
                        } else {
                            code
                        },
                        character: ch,
                        unmodified_character: ch,
                        ..Default::default()
                    }));
                }
            }
        }
    }
}

thread_local! {
    static PAGES: RefCell<HashMap<TabId, Page>> = RefCell::new(HashMap::new());
    static STOPPING: Cell<bool> = const { Cell::new(false) };
}

fn check_quit() {
    if STOPPING.get() && LIVE.get() == 0 {
        quit_message_loop()
    }
}

wrap_task! {
    struct Dispatch { message: Option<(TabId, Command)> }
    impl Task {
        fn execute(&self) {
            let Some((id, command)) = self.message.clone() else {
                STOPPING.set(true);
                site_data::shutdown();
                let pages = PAGES.take();
                for page in pages.into_values() {
                    page.dispatch(Command::Close)
                }
                check_quit();
                return;
            };
            if let Command::Extension(command) = command {
                extensions::dispatch(id, command);
                return;
            }
            let mut viewport = (960, 640, 1.);
            let (command, layer, session) = match command {
                #[cfg(target_os = "macos")]
                Command::CreateLayer(url) => (Command::Create(url), true, None),
                Command::Restore { mut history, layer, viewport: (w,h,scale) } => {
                    viewport = browser_protocol::viewport(w,h,scale);
                    // Blink PageState stores root-layer pixels, including on
                    // entries that won't load until Back or Forward is used.
                    let factor = f64::from(viewport.2);
                    for visit in &mut history.entries {
                        visit.x = (f64::from(visit.x) * factor).round() as i32;
                        visit.y = (f64::from(visit.y) * factor).round() as i32;
                    }
                    let Some(entry) = history.current() else { return };
                    (Command::Create(entry.url.clone()), layer, Some(history.creation_metadata()))
                }
                other => (other, false, None),
            };
            let extra = if layer || session.is_some() {
                let Some(info) = dictionary_value_create() else { return };
                if layer && shared_textures() {
                    info.set_string(Some(&"browser.layer_tab".into()), Some(&id.to_string().as_str().into()));
                }
                if let Some(session) = session {
                    info.set_string(Some(&"browser.session".into()), Some(&session.as_str().into()));
                }
                Some(info)
            } else { None };
            if matches!(command, Command::Create(_) | Command::Inspect(_) | Command::Popup(_)) {
                if PAGES.with_borrow(|pages| pages.contains_key(&id)) {
                    return;
                }
                let page = match command {
                    Command::Create(url) => {
                        let initial = ublock::begin(id, &url);
                        let page = Page::open(id, initial.as_deref().unwrap_or(&url), extra, viewport, None);
                        if let Some(page) = &page {
                            extensions::register(id, &page.browser, &url);
                        }
                        page
                    }
                    Command::Popup(url) => extensions::popup(id, &url),
                    Command::Inspect(target) => Page::inspector(id, target),
                    _ => unreachable!(),
                };
                if let Some(page) = page {
                    PAGES.with_borrow_mut(|pages| pages.insert(id, page));
                } else {
                    ublock::cancel(id);
                    send(
                        id,
                        Event::Failure("CEF could not create this tab".into()),
                        &[],
                    )
                }
            } else if matches!(command, Command::Close) {
                ublock::cancel(id);
                if let Some(page) = PAGES.with_borrow_mut(|pages| pages.remove(&id)) {
                    page.dispatch(command)
                }
            } else {
                if ublock::hold(id, &command) { return; }
                PAGES.with_borrow(|pages| {
                    if let Some(page) = pages.get(&id) {
                        page.dispatch(command)
                    }
                });
            }
        }
    }
}

fn read_commands() {
    thread::spawn(|| {
        // The windowless helper receives interactive events over this pipe.
        // Only prioritize the reader, which blocks on stdin between commands.
        #[cfg(target_os = "macos")]
        {
            unsafe extern "C" {
                fn browser_input_thread();
            }
            // SAFETY: this only sets scheduling QoS on the calling thread.
            unsafe { browser_input_thread() };
        }
        let mut input = io::stdin().lock();
        while let Ok(message) = read::<Command>(&mut input) {
            if let Command::SiteData(length) = message.1 {
                let mut bytes = vec![0; length.min(MAX_SITE_DATA)];
                if io::Read::read_exact(&mut input, &mut bytes).is_err() {
                    break;
                }
                post_task(ThreadId::UI, Some(&mut site_data::Receive::new(bytes)));
                continue;
            }
            if post_task(ThreadId::UI, Some(&mut Dispatch::new(Some(message)))) == 0 {
                return;
            }
        }
        post_task(ThreadId::UI, Some(&mut Dispatch::new(None)));
    });
}
fn main() {
    let args = Args::new();
    #[cfg(target_os = "macos")]
    let _runtime = mac::bootstrap(&args);
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
    let mut app = HostApp::new(Ready::new());
    let code = execute_process(Some(args.as_main_args()), Some(&mut app), ptr::null_mut());
    if code >= 0 {
        std::process::exit(code);
    }
    // The Rune process owns the profile lock. Bare host tests stay isolated.
    let temporary;
    let root = match std::env::var_os("BROWSER_CHROMIUM_PROFILE") {
        Some(path) => std::path::PathBuf::from(path),
        None => {
            temporary = tempfile::tempdir().expect("create a test profile");
            temporary.path().to_owned()
        }
    };
    assert!(
        root.is_absolute() && root.is_dir(),
        "invalid Chromium profile"
    );
    #[cfg(not(windows))]
    let root = root.canonicalize().expect("resolve Chromium profile");
    let path = root
        .to_str()
        .expect("Chromium profile path must be Unicode");
    let settings = Settings {
        windowless_rendering_enabled: 1,
        root_cache_path: path.into(),
        cache_path: path.into(),
        ..Default::default()
    };
    assert_eq!(
        initialize(
            Some(args.as_main_args()),
            Some(&settings),
            Some(&mut app),
            ptr::null_mut()
        ),
        1
    );
    run_message_loop();
    drop(app);
    shutdown();
}

#[cfg(all(test, target_os = "macos"))]
#[test]
fn reject_transitional_captures_during_resize() {
    let view = Rect {
        width: 1612,
        height: 1016,
        ..Default::default()
    };
    let mut info = AcceleratedPaintInfoCommon {
        content_rect: view.clone(),
        visible_rect: view,
        ..Default::default()
    };
    assert!(native_capture(&info));
    info.content_rect.y = 5;
    info.content_rect.height = 1006;
    assert!(!native_capture(&info));
    info.content_rect = info.visible_rect.clone();
    info.has_source_size = 1;
    info.source_size = cef::Size {
        width: 1696,
        height: 1058,
    };
    assert!(!native_capture(&info));
    info.source_size = cef::Size {
        width: 1612,
        height: 1016,
    };
    assert!(native_capture(&info));
}
