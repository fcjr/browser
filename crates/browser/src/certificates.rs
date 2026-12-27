//! Read-only page information. Chromium owns certificate verification. We
//! keep its leaf-first path only while the popover is open.
use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use sha2::{Digest, Sha256};
use x509_parser::{
    objects::{oid_registry, oid2sn},
    prelude::*,
};

pub struct Certificate {
    pub name: String,
    pub self_issued: bool,
    pub fields: Vec<(&'static str, String)>,
    pem: String,
}

impl Certificate {
    fn from_der(der: &[u8]) -> Self {
        let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
        for chunk in der.chunks(48) {
            BASE64_STANDARD.encode_string(chunk, &mut pem);
            pem.push('\n');
        }
        pem.push_str("-----END CERTIFICATE-----\n");
        let fingerprint = Sha256::digest(der)
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<Vec<_>>()
            .join(":");
        let mut fields = Vec::new();
        let mut name = "Certificate".to_owned();
        let mut self_issued = false;
        if let Ok(([], cert)) = parse_x509_certificate(der) {
            let subject = cert.subject();
            name = subject
                .iter_common_name()
                .chain(subject.iter_organization())
                .find_map(|attr| attr.as_str().ok())
                .map(str::to_owned)
                .unwrap_or_else(|| subject.to_string());
            self_issued = subject == cert.issuer();
            let key = cert.public_key();
            let mut algorithm = oid2sn(&key.algorithm.algorithm, oid_registry())
                .map(str::to_owned)
                .unwrap_or_else(|_| key.algorithm.algorithm.to_string());
            if let Ok(parsed) = key.parsed()
                && parsed.key_size() > 0
            {
                algorithm.push_str(&format!(" · {} bits", parsed.key_size()));
            }
            let signature = &cert.signature_algorithm.algorithm;
            fields.extend([
                ("Subject", subject.to_string()),
                ("Issuer", cert.issuer().to_string()),
                ("Valid from", cert.validity().not_before.to_string()),
                ("Valid until", cert.validity().not_after.to_string()),
                ("Serial number", cert.raw_serial_as_string()),
                ("Public key", algorithm),
                (
                    "Signature algorithm",
                    oid2sn(signature, oid_registry())
                        .map(str::to_owned)
                        .unwrap_or_else(|_| signature.to_string()),
                ),
            ]);
            if let Ok(Some(san)) = cert.subject_alternative_name() {
                let names = san
                    .value
                    .general_names
                    .iter()
                    .map(|n| match n {
                        GeneralName::DNSName(dns) => dns.to_string(),
                        _ => n.to_string(),
                    })
                    .collect::<Vec<_>>();
                fields.push(("Subject alternative names", names.join(", ")));
            }
        } else {
            fields.push((
                "Details",
                "Unable to decode this certificate. Its original data is available as PEM.".into(),
            ));
        }
        fields.push(("SHA-256 fingerprint", fingerprint));
        Self {
            name,
            self_issued,
            fields,
            pem,
        }
    }
}

#[derive(Default)]
pub struct PageInfo {
    pub chain: Vec<Certificate>,
    pub selected: Option<usize>,
    pub message: &'static str,
    pub protocol: String,
    pub copied: bool,
}

impl PageInfo {
    pub fn select(&mut self, index: Option<usize>) {
        self.selected = index;
        self.copied = false;
    }

    fn pem(&self) -> String {
        match self.selected {
            Some(index) => self.chain[index].pem.clone(),
            None => self.chain.iter().map(|c| c.pem.as_str()).collect(),
        }
    }
}

impl State {
    pub fn page_info(&mut self) {
        let message = if self.tab().engine == Engine::Firefox {
            "Certificate details are unavailable for Firefox tabs."
        } else if self.tab().url.starts_with("https://")
            && self.host.as_ref().is_some_and(|h| h.events.is_some())
        {
            self.certificate_request += 1;
            self.current(Command::Certificates(self.certificate_request));
            "Reading certificate chain…"
        } else if self.tab().url.starts_with("http://") {
            "This page uses HTTP and has no TLS certificate."
        } else {
            "No certificate available for this page."
        };
        self.menu = Some(Menu::Page(Box::new(PageInfo {
            message,
            ..Default::default()
        })));
    }

    pub fn dismiss_page_info(&mut self) {
        if matches!(self.menu, Some(Menu::Page(_))) {
            self.menu = None;
        }
    }

    pub fn receive_certificates(
        &mut self,
        id: TabId,
        request: u64,
        url: &str,
        protocol: String,
        sizes: &[usize],
        mut bytes: &[u8],
    ) {
        if id != self.tab().id || request != self.certificate_request {
            return;
        }
        let matches = url == self.tab().url && url.starts_with("https://");
        let Some(Menu::Page(info)) = &mut self.menu else {
            return;
        };
        if !info.chain.is_empty() {
            return;
        }
        if !matches
            || sizes.is_empty()
            || browser_protocol::certificate_size(sizes).ok() != Some(bytes.len())
        {
            info.message = "Chromium has no certificate chain for this page.";
            return;
        }
        info.protocol = protocol;
        for &size in sizes {
            let (der, rest) = bytes.split_at(size);
            info.chain.push(Certificate::from_der(der));
            bytes = rest;
        }
    }

    pub fn copy_certificates(&mut self, tx: &mut Tx) {
        if let Some(Menu::Page(info)) = &self.menu {
            let request = self.certificate_request;
            let selected = info.selected;
            tx.copy_then(info.pem(), move |s: &mut State, result, _| {
                if let Some(Menu::Page(info)) = &mut s.menu
                    && s.certificate_request == request
                    && info.selected == selected
                {
                    info.copied = result.is_ok();
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{click, narrow};

    fn info(s: &State) -> &PageInfo {
        let Some(Menu::Page(page)) = &s.menu else {
            panic!("missing page information")
        };
        page
    }

    #[test]
    fn http_page_ignores_an_unsubmitted_https_address() {
        let mut s = State::new();
        s.tabs[0].url = "http://example.test/".into();
        s.tabs[0].address = TextEdit::new("https://example.test/");
        let mut rt = narrow(s);
        click(&mut rt, "site");
        assert!(info(&rt.state).message.contains("HTTP"));
        assert!(rt.find("copy-certificate").is_none());
        click(&mut rt, "close-site");
        assert!(rt.state.menu.is_none());
    }

    #[test]
    fn chain_is_bound_to_the_open_request_tab_and_committed_page() {
        let mut s = State::new();
        let url = "https://example.test/";
        s.tabs[0].url = url.into();
        s.certificate_request = 3;
        s.page_info();
        for (id, request, page) in [(2, 3, url), (1, 2, url), (1, 3, "https://other.test/")] {
            s.receive_certificates(id, request, page, String::new(), &[1], &[1]);
            assert!(info(&s).chain.is_empty());
        }
        s.receive_certificates(1, 3, url, String::new(), &[2], &[1]);
        assert!(info(&s).chain.is_empty());
        s.receive_certificates(1, 3, url, String::new(), &[1, 2], &[1, 2, 3]);
        let mut rt = narrow(s);
        let pem = info(&rt.state).pem();
        assert_eq!(pem.matches("-----BEGIN CERTIFICATE-----").count(), 2);
        assert!(pem.find("AQ==").unwrap() < pem.find("AgM=").unwrap());
        click(&mut rt, "certificate-1");
        assert!(info(&rt.state).pem().contains("AgM="));
        assert!(!info(&rt.state).pem().contains("AQ=="));
        click(&mut rt, "certificate-back");
        assert_eq!(info(&rt.state).pem(), pem);
        rt.state.open_tab("about:blank".into());
        assert!(rt.state.menu.is_none());
    }

    #[test]
    #[ignore = "needs a built Chromium host, graphical desktop and HTTPS access to example.org"]
    fn live_certificate_chain_and_details() {
        use std::time::{Duration, Instant};
        let _guard = host::LIVE_TEST.lock().unwrap();
        let mut s = State::new();
        s.host = Some(
            Host::launch(
                &mut std::process::Command::new(host::default_host().unwrap()),
                std::sync::Arc::new(|| {}),
            )
            .unwrap(),
        );
        s.current(Command::Create("https://example.org/".into()));
        let mut rt = narrow(s);
        let wait = |rt: &mut rune::Runtime<State>, ready: fn(&State) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(20);
            while !ready(&rt.state) {
                if drain(&mut rt.state) {
                    rt.invalidate();
                }
                rt.frame(0.016);
                assert!(rt.state.error.is_none(), "{:?}", rt.state.error);
                assert!(
                    Instant::now() < deadline,
                    "timeout on {}",
                    rt.state.tab().title
                );
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        wait(&mut rt, |s| s.tab().title == "Example Domain");
        rt.state.tabs[0].address = TextEdit::new("draft.invalid");
        click(&mut rt, "site");
        wait(&mut rt, |s| !info(s).chain.is_empty());
        let page = info(&rt.state);
        let count = page.chain.len();
        assert!(count > 1);
        assert!(page.chain[0].fields.iter().any(|(key, value)| *key
            == "Subject alternative names"
            && value.contains("example.org")));
        assert_eq!(
            page.pem().matches("-----BEGIN CERTIFICATE-----").count(),
            count
        );
        for index in 0..count {
            click(&mut rt, &format!("certificate-{index}"));
            assert!(rt.find("certificate-details").is_some());
            let page = info(&rt.state);
            assert_eq!(page.selected, Some(index));
            assert!(
                page.chain[index]
                    .fields
                    .iter()
                    .any(|(key, _)| *key == "Issuer")
            );
            assert_eq!(page.pem().matches("-----BEGIN CERTIFICATE-----").count(), 1);
            click(&mut rt, "certificate-back");
        }
        rt.state.current(Command::Navigate("about:blank".into()));
        wait(&mut rt, |s| s.tab().url.is_empty());
        assert!(rt.state.menu.is_none());
    }
}
