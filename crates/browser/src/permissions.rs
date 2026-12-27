//! The browser chrome only accepts prompts for the tab's committed origin.
//! Never use an in-progress address edit or a page-provided title as identity.
use super::*;
use browser_protocol::PermissionPrompt;

fn allowed_origin(page: &str, requester: &str) -> Option<String> {
    let page = url::Url::parse(page).ok()?;
    let requester = url::Url::parse(requester).ok()?;
    let local = match page.host()? {
        url::Host::Domain(host) => host == "localhost",
        url::Host::Ipv4(ip) => ip.is_loopback(),
        url::Host::Ipv6(ip) => ip.is_loopback(),
    };
    let secure = page.scheme() == "https" || (page.scheme() == "http" && local);
    (secure && page.origin() == requester.origin()).then(|| page.origin().ascii_serialization())
}

impl State {
    pub fn receive_permission(&mut self, id: TabId, mut prompt: PermissionPrompt) {
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.id == id)
            && !tab.crashed
            && tab.committed
            && tab.permission.is_none()
            && let Some(origin) = allowed_origin(&tab.url, &prompt.origin)
        {
            prompt.origin = origin;
            tab.permission = Some(prompt);
        } else {
            self.send(id, Command::PermissionDecision(prompt.token, None));
        }
    }

    pub fn answer_permission(&mut self, id: TabId, token: u64, allow: Option<bool>) {
        let tab = &mut self.tabs[self.active];
        if tab.id == id && tab.permission.as_ref().is_some_and(|p| p.token == token) {
            tab.permission = None;
            self.send(id, Command::PermissionDecision(token, allow));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use browser_protocol::Permission;

    #[test]
    fn prompt_origin_must_match_the_committed_site_including_port() {
        let page = "https://a.test:8443/path";
        assert_eq!(
            allowed_origin(page, "https://a.test:8443/").as_deref(),
            Some("https://a.test:8443")
        );
        for origin in [
            "https://a.test/",
            "https://a.test.evil:8443",
            "file:///a",
            "http://a.test:8443",
        ] {
            assert!(allowed_origin(page, origin).is_none());
        }
        assert!(allowed_origin("http://a.test", "http://a.test").is_none());
        assert!(allowed_origin("http://127.0.0.1:8000", "http://127.0.0.1:8000/").is_some());
    }

    #[test]
    fn decisions_are_bound_to_the_visible_tab_and_request() {
        let mut s = State::new();
        for id in 1..=2 {
            if id == 2 {
                s.tabs.push(Tab::new(id));
            }
            s.tabs[id as usize - 1].commit("https://one.test/".into(), 0, 1, false, false);
            s.receive_permission(
                id,
                PermissionPrompt {
                    token: 5,
                    origin: "https://one.test".into(),
                    kind: Permission::Location,
                },
            );
        }
        s.answer_permission(2, 5, Some(true));
        s.answer_permission(1, 4, Some(true));
        assert!(s.tabs.iter().all(|t| t.permission.is_some()));
        let mut rt = crate::tests::narrow(s);
        crate::tests::click(&mut rt, "permission-block");
        assert!(rt.state.tabs[0].permission.is_none());
        assert!(rt.state.tabs[1].permission.is_some());
    }
}
