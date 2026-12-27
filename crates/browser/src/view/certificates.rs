use super::*;
use crate::certificates::PageInfo;

fn section(title: &str) -> El {
    text(title.to_owned())
        .font(TextStyle::new(11., 550.).lh(15.))
        .color(quiet())
}

fn rule() -> El {
    el().h(1.).w_full().fill(theme::rule())
}

fn choose(s: &mut State, index: Option<usize>) {
    if let Some(Menu::Page(info)) = &mut s.menu {
        info.select(index);
    }
}

pub(super) fn panel(
    s: &State,
    info: &PageInfo,
    panel: El,
    width: f32,
    height: f32,
    tools: El,
) -> El {
    let details = info.selected.map(|i| &info.chain[i]);
    let origin = url::Url::parse(&s.tab().url)
        .ok()
        .filter(|u| matches!(u.scheme(), "https" | "http"))
        .map(|u| u.origin().ascii_serialization())
        .unwrap_or_else(|| s.tab().title.clone());
    let title = details.map_or(origin, |cert| cert.name.clone());
    let subtitle = if details.is_some() {
        "Certificate details".to_owned()
    } else if s.tab().engine == Engine::Firefox {
        "Rendered by Firefox".to_owned()
    } else if info.protocol.is_empty() {
        "Rendered by Chromium".to_owned()
    } else {
        format!("Chromium  ·  {}", info.protocol)
    };
    let mut header = row().w_full().center_y().gap(5.).px(4.).h(49.);
    if details.is_some() {
        header = header.child(
            button("certificate-back", "Back to certificate chain", &BACK, 17.)
                .on_press(|s: &mut State| choose(s, None)),
        );
    }
    header = header
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .px(5.)
                .child(
                    text(title.clone())
                        .help(title)
                        .font(TextStyle::new(13., 600.).lh(19.))
                        .color(ink())
                        .max_lines(1)
                        .truncate_fade(),
                )
                .child(text(subtitle).font(label()).color(control())),
        )
        .child(
            button("close-site", "Close page information", &CLOSE, 15.)
                .on_press(State::dismiss_page_info),
        );
    let desired: f32 = if details.is_some() { 424. } else { 354. };
    let mut panel = panel
        .instant_changes()
        .w(desired.min((width - 12.).max(1.)))
        .child(header)
        .child(rule());
    let available = (height - 195.).max(64.);
    if let Some(cert) = details {
        let mut fields = col()
            .key("certificate-details")
            .w_full()
            .h(available.min(356.))
            .padding(10.)
            .gap(12.)
            .scroll(rune::ScrollSpec::default());
        for (key, value) in &cert.fields {
            fields = fields.child(
                col().gap(2.).w_full().child(section(key)).child(
                    text(value.clone())
                        .w_full()
                        .font(label())
                        .color(ink())
                        .wrap_anywhere()
                        .selectable(true),
                ),
            );
        }
        panel = panel.child(fields);
    } else if info.chain.is_empty() {
        panel = panel.child(
            text(info.message)
                .font(label())
                .color(control())
                .wrap()
                .padding(10.),
        );
    } else {
        let mut list = col()
            .key("certificate-chain")
            .w_full()
            .h((info.chain.len() as f32 * 32.).min((available - 24.).max(48.)))
            .scroll(rune::ScrollSpec::default());
        for (level, (index, cert)) in info.chain.iter().enumerate().rev().enumerate() {
            let role = if index == 0 {
                "Site"
            } else if level == 0 && cert.self_issued {
                "Root"
            } else {
                "Issuer"
            };
            let tint = if index == 0 { accent() } else { control() };
            list = list.child(
                entry(
                    &format!("certificate-{index}"),
                    &cert.name,
                    icon(&CERTIFICATE, 17.).color(tint),
                )
                .h(32.)
                .pl(8. + level.min(5) as f32 * 10.)
                .help(&cert.name)
                .child(section(role))
                .child(icon(&CHEVRON, 13.).color(control()))
                .on_press(move |s: &mut State| choose(s, Some(index))),
            );
        }
        panel = panel
            .child(section("Certificate chain").px(9.).py(6.))
            .child(list);
    }
    panel = panel.child(rule());
    if !info.chain.is_empty() {
        let label = if info.copied {
            "Copied"
        } else if details.is_some() {
            "Copy certificate as PEM"
        } else {
            "Copy chain as PEM"
        };
        panel = panel.child(
            entry(
                "copy-certificate",
                label,
                icon(if info.copied { &CHECK } else { &COPY }, 16.).color(control()),
            )
            .on_press(State::copy_certificates),
        );
    }
    if details.is_none() {
        if s.tab().engine == Engine::Chromium
            && (s.tab().url.starts_with("https://") || s.tab().url.starts_with("http://"))
        {
            let id = s.tab().id;
            let url = s.tab().url.clone();
            panel = panel.child(
                entry(
                    "reset-permissions",
                    "Reset location and notifications",
                    icon(&RELOAD, 15.).color(control()),
                )
                .on_press(move |s: &mut State| {
                    if id == s.tab().id && s.tab().url == url {
                        s.current(Command::ResetPermissions(url.clone()));
                        s.dismiss_page_info();
                    }
                }),
            );
        }
        if let Some(site) = s.shared_site() {
            let separate = s.settings.separate_sites.contains(&site);
            panel = panel.child(
                entry(
                    "separate-site",
                    if separate {
                        "Share this site between engines"
                    } else {
                        "Keep this site separate in each engine"
                    },
                    icon(&COPY, 15.).color(control()),
                )
                .on_press(move |s: &mut State| {
                    s.toggle_separate_site(site.clone());
                    s.dismiss_page_info();
                }),
            );
        }
        panel = panel.child(tools);
    }
    panel
}
