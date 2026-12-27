use super::*;
use crate::settings::{SearchEngine, Theme};

fn heading(title: &str) -> El {
    text(title.to_owned())
        .font(TextStyle::new(11., 550.).lh(15.))
        .color(quiet())
}

fn rule() -> El {
    el().h(1.).w_full().fill(theme::rule())
}

fn note(body: &str) -> El {
    text(body.to_owned())
        .font(label())
        .color(quiet())
        .wrap()
        .w_full()
}

fn themes(s: &State) -> El {
    let mut row = row()
        .key("themes")
        .role("radiogroup")
        .label("Appearance")
        .focus_group()
        .w_full()
        .padding(2.)
        .radius(8.)
        .fill(surface());
    for theme in Theme::ALL {
        let selected = s.settings.theme == theme;
        let mut choice = el()
            .key(format!("theme-{}", theme.id()))
            .role("radio")
            .label(theme.name())
            .checked(selected)
            .focus_selected(selected)
            .focusable(true)
            .grow(1.)
            .flex_basis(0.)
            .h(26.)
            .center()
            .radius(6.)
            .on_press(move |s: &mut State, tx: &mut Tx| s.set_theme(theme, tx))
            .child(
                text(theme.name())
                    .font(TextStyle::new(12., 500.))
                    .color(if selected { ink() } else { control() }),
            );
        choice = if selected {
            choice.fill(raised())
        } else {
            choice.hover_fill(hover())
        };
        row = row.child(choice);
    }
    row
}

fn engine(s: &State, engine: SearchEngine) -> El {
    let selected = s.settings.search_engine == engine;
    let mut mark = el()
        .size(16., 16.)
        .radius(8.)
        .center()
        .border(1.5, if selected { accent() } else { off() });
    if selected {
        mark = mark.child(el().size(8., 8.).radius(4.).fill(accent()));
    }
    row()
        .key(format!("search-{}", engine.id()))
        .role("radio")
        .label(engine.name())
        .checked(selected)
        .focus_selected(selected)
        .focusable(true)
        .w_full()
        .h(30.)
        .px(8.)
        .gap(10.)
        .center_y()
        .radius(7.)
        .hover_fill(surface())
        .on_press(move |s: &mut State| s.set_search_engine(engine))
        .child(mark)
        .child(
            text(engine.name())
                .font(TextStyle::new(13., 400.).lh(17.))
                .color(ink()),
        )
}

pub fn switch(on: bool) -> El {
    row()
        .size(34., 20.)
        .padding(2.)
        .radius(10.)
        .center_y()
        .fill(if on { primary() } else { off() })
        .child(el().w(if on { 14. } else { 0. }))
        .child(el().size(16., 16.).radius(8.).fill(Color::WHITE))
}

fn toggle(key: &str, title: &str, detail: &str, on: bool, change: fn(&mut State)) -> El {
    row()
        .key(key)
        .role("switch")
        .label(title)
        .checked(on)
        .focusable(true)
        .w_full()
        .px(8.)
        .py(7.)
        .gap(12.)
        .center_y()
        .radius(7.)
        .hover_fill(surface())
        .on_press(change)
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .gap(1.)
                .child(
                    text(title.to_owned())
                        .font(TextStyle::new(13., 500.).lh(17.))
                        .color(ink()),
                )
                .child(note(detail)),
        )
        .child(switch(on))
}

pub fn panel(s: &State, panel: El, width: f32, height: f32) -> El {
    let mut title = col().grow(1.).min_w(0.).child(
        text("Settings")
            .font(TextStyle::new(15., 600.).lh(19.))
            .color(ink()),
    );
    if let Some(profile) = &s.profile {
        title = title.child(
            text(profile.label.clone())
                .font(label())
                .color(control())
                .max_lines(1)
                .truncate_fade(),
        );
    }
    let header = row()
        .w_full()
        .min_h(36.)
        .center_y()
        .gap(8.)
        .pl(8.)
        .child(icon(&SETTINGS, 17.).color(control()))
        .child(title)
        .child(
            button("settings-close", "Close settings", &CLOSE, 15.).on_press(
                |s: &mut State, tx: &mut Tx| {
                    s.menu = None;
                    tx.focus("page", false);
                },
            ),
        );
    let mut engines = col()
        .key("search-engines")
        .role("radiogroup")
        .label("Search engine")
        .focus_group()
        .w_full();
    for choice in SearchEngine::ALL {
        engines = engines.child(engine(s, choice));
    }
    let mut body = col()
        .key("settings-body")
        .w_full()
        .gap(6.)
        .child(el().px(8.).child(heading("Appearance")))
        .child(el().w_full().px(8.).pb(4.).child(themes(s)))
        .child(rule())
        .child(el().px(8.).child(heading("Search from the address bar")))
        .child(engines)
        .child(el().w_full().px(8.).pb(4.).child(note(
            "Words are sent only when you press Enter. Suggestions always stay on this device.",
        )))
        .child(rule());
    if !s.is_private() {
        body = body.child(toggle(
            "setting-restore",
            "Reopen tabs at startup",
            "When off, only pinned tabs reopen, beside a new tab.",
            s.settings.restore_tabs,
            State::toggle_restore_tabs,
        ));
    }
    body = body
        .child(toggle(
            "setting-bookmarks",
            "Show bookmarks bar",
            "Keep saved pages below the address bar.",
            s.show_bookmarks,
            State::toggle_bookmarks_bar,
        ))
        .child(toggle(
            "setting-history",
            if s.is_private() {
                "Keep history in this window"
            } else {
                "Save browsing history"
            },
            if s.is_private() {
                "Visits stay in memory until you close the window."
            } else {
                "When off, new visits are not recorded. Existing history stays until you clear it."
            },
            s.settings.record_history,
            State::toggle_record_history,
        ));
    if firefox::AVAILABLE {
        body = body.child(toggle(
            "setting-site-data",
            "Share site data between engines",
            "Stay signed in when you open a site in Chromium or Firefox.",
            s.settings.share_site_data,
            State::toggle_share_site_data,
        ));
    }
    if s.is_private() {
        body = body
            .child(rule())
            .child(el().w_full().px(8.).py(4.).child(note(
                "Changes here last until you close this private window.",
            )));
    }
    panel
        .role("dialog")
        .label("Settings")
        .instant_changes()
        .w(392_f32.min((width - 16.).max(1.)))
        .max_h((height - 76.).max(60.))
        .scroll(rune::ScrollSpec::default())
        .gap(6.)
        .padding(8.)
        .child(header)
        .child(body)
}

// Three sliders, on the same grid as the other toolbar glyphs.
static SETTINGS: Icon = Icon {
    name: "browser-settings",
    view: 24.,
    body: r#"<path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M3 6h9m4 0h5M3 12h3m4 0h11M3 18h11m4 0h3M12 6a2 2 0 1 0 4 0 2 2 0 1 0-4 0M6 12a2 2 0 1 0 4 0 2 2 0 1 0-4 0M14 18a2 2 0 1 0 4 0 2 2 0 1 0-4 0"/>"#,
};

pub fn gear() -> &'static Icon {
    &SETTINGS
}

pub fn glyph() -> El {
    icon(&SETTINGS, 16.).color(control())
}

pub fn placeholder(s: &State) -> &'static str {
    if s.settings.search_engine == SearchEngine::AddressOnly {
        "Enter a web address"
    } else {
        "Search or enter a web address"
    }
}
