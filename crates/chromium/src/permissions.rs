//! Permission callbacks are confined to CEF's UI thread. A tab has at most one
//! pending decision, cancelled when the requesting document goes away.
use super::*;
use browser_protocol::{Permission, PermissionPrompt};

enum Reply {
    Site(u64, PermissionPromptCallback),
    Device(u32, MediaAccessCallback),
}

impl Reply {
    fn finish(self, allow: Option<bool>) {
        match self {
            Self::Site(_, callback) => callback.cont(match allow {
                Some(true) => PermissionRequestResult::ACCEPT,
                Some(false) => PermissionRequestResult::DENY,
                None => PermissionRequestResult::DISMISS,
            }),
            Self::Device(bits, callback) => {
                if allow == Some(true) {
                    callback.cont(bits);
                } else {
                    callback.cancel();
                }
            }
        }
    }
}

#[derive(Default)]
pub struct Pending {
    next: Cell<u64>,
    reply: RefCell<Option<Reply>>,
}

impl Pending {
    fn ask(&self, id: TabId, origin: &CefString, kind: Permission, reply: Reply) {
        if self.reply.borrow().is_some() {
            reply.finish(None);
            return;
        }
        let token = self.next.get().wrapping_add(1);
        self.next.set(token);
        self.reply.replace(Some(reply));
        send(
            id,
            Event::Permission(PermissionPrompt {
                token,
                origin: origin.to_string(),
                kind,
            }),
            &[],
        );
    }

    pub fn cancel(&self, id: TabId) {
        let reply = self.reply.take();
        if let Some(reply) = reply {
            send(id, Event::PermissionClosed(self.next.get()), &[]);
            reply.finish(None);
        }
    }

    pub fn decide(&self, token: u64, allow: Option<bool>) {
        if token == self.next.get()
            && let Some(reply) = self.reply.take()
        {
            reply.finish(allow);
        }
    }

    fn dismissed(&self, id: TabId, prompt: u64) {
        if matches!(&*self.reply.borrow(), Some(Reply::Site(p, _)) if *p == prompt) {
            self.reply.take();
            send(id, Event::PermissionClosed(self.next.get()), &[]);
        }
    }
}

wrap_permission_handler! {
    pub struct Handler { documents: Local<document::Channel> }
    impl PermissionHandler {
        fn on_request_media_access_permission(&self, _browser: Option<&mut Browser>, frame: Option<&mut Frame>,
            requesting_origin: Option<&CefString>, requested: u32, callback: Option<&mut MediaAccessCallback>) -> i32 {
            let (Some(frame), Some(origin), Some(callback)) = (frame, requesting_origin, callback) else { return 0 };
            if !self.documents.main_matches(frame) { return 0; }
            let mic = MediaAccessPermissionTypes::DEVICE_AUDIO_CAPTURE.get_raw();
            let camera = MediaAccessPermissionTypes::DEVICE_VIDEO_CAPTURE.get_raw();
            let kind = if requested == mic { Permission::Microphone }
                else if requested == camera { Permission::Camera }
                else if requested == mic | camera { Permission::CameraMicrophone }
                else { return 0 }; // Never grant display capture or an unknown combination.
            self.documents.permissions.ask(self.documents.tab_id(), origin, kind, Reply::Device(requested, callback.clone()));
            1
        }

        fn on_show_permission_prompt(&self, browser: Option<&mut Browser>, prompt_id: u64,
            requesting_origin: Option<&CefString>, requested: u32, callback: Option<&mut PermissionPromptCallback>) -> i32 {
            let (Some(frame), Some(origin), Some(callback)) = (browser.and_then(|b| b.main_frame()), requesting_origin, callback) else { return 0 };
            if !self.documents.main_matches(&frame) { return 0; }
            // Desktop 8127 uses the binary geolocation setting. CEF passes
            // monostate, so recheck this when updating to a runtime that
            // enables ApproximateGeolocationPermission on desktop.
            let kind = if requested == PermissionRequestTypes::GEOLOCATION.get_raw() { Permission::Location }
                else if requested == PermissionRequestTypes::NOTIFICATIONS.get_raw() { Permission::Notifications }
                else { return 0 };
            self.documents.permissions.ask(self.documents.tab_id(), origin, kind, Reply::Site(prompt_id, callback.clone()));
            1
        }

        fn on_dismiss_permission_prompt(&self, _browser: Option<&mut Browser>, prompt_id: u64, _result: PermissionRequestResult) {
            self.documents.permissions.dismissed(self.documents.tab_id(), prompt_id);
        }
    }
}

pub fn reset(host: &BrowserHost, browser: &Browser, url: &str) {
    let Some(frame) = browser.main_frame() else {
        return;
    };
    if frame.is_valid() == 0
        || CefString::from(&frame.url()).to_string() != url
        || !(url.starts_with("https://") || url.starts_with("http://"))
    {
        return;
    }
    let Some(context) = host.request_context() else {
        return;
    };
    let url = CefString::from(url);
    // A null value clears this origin's override. Geolocation switched to
    // a dictionary-valued setting in newer Chromium profiles.
    for kind in [
        ContentSettingTypes::NOTIFICATIONS,
        ContentSettingTypes::GEOLOCATION,
        ContentSettingTypes::GEOLOCATION_WITH_OPTIONS,
    ] {
        context.set_website_setting(Some(&url), Some(&url), kind, None);
    }
}
