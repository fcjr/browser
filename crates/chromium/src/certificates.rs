//! Snapshot Chromium's navigation entry on the CEF UI thread. Never open a
//! second TLS connection or construct a different path from system roots.
use super::*;

pub fn reply(id: TabId, host: &BrowserHost, request: u64) {
    let (url, protocol, sizes, bytes) = snapshot(host).unwrap_or_default();
    send(
        id,
        Event::Certificates {
            request,
            url,
            protocol,
            sizes,
        },
        &bytes,
    );
}

fn snapshot(host: &BrowserHost) -> Option<(String, String, Vec<usize>, Vec<u8>)> {
    let entry = host.visible_navigation_entry()?;
    let url = CefString::from(&entry.url()).to_string();
    if !url.starts_with("https://") {
        return None;
    }
    let ssl = entry.sslstatus()?;
    let protocol = match ssl.sslversion() {
        SslVersion::TLS1_3 => "TLS 1.3",
        SslVersion::TLS1_2 => "TLS 1.2",
        SslVersion::TLS1_1 => "TLS 1.1",
        SslVersion::TLS1 => "TLS 1.0",
        SslVersion::QUIC => "QUIC",
        _ => "HTTPS",
    };
    let leaf = ssl.x509_certificate()?;
    // CEF's issuer getter takes a caller-sized output array, excluding the leaf.
    let count = leaf.issuer_chain_size();
    if count >= browser_protocol::MAX_CERTIFICATES {
        return None;
    }
    let mut issuers = vec![None; count];
    if count != 0 {
        leaf.derencoded_issuer_chain(Some(&mut issuers));
        if issuers.len() != count {
            return None;
        }
    }
    let chain = std::iter::once(leaf.derencoded())
        .chain(issuers)
        .collect::<Option<Vec<_>>>()?;
    let sizes: Vec<_> = chain.iter().map(|value| value.size()).collect();
    let total = browser_protocol::certificate_size(&sizes).ok()?;
    let mut bytes = Vec::with_capacity(total);
    for (value, &size) in chain.iter().zip(&sizes) {
        let mut der = vec![0; size];
        if value.data(Some(&mut der), 0) != size {
            return None;
        }
        bytes.extend_from_slice(&der);
    }
    Some((url, protocol.into(), sizes, bytes))
}
