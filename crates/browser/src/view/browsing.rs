use super::*;
use crate::history::PAGE_SIZE;

fn lines(title: &str, url: &str) -> El {
    let primary = if title.is_empty() { url } else { title };
    let mut body = col().min_w(0.).grow(1.).child(
        text(primary.to_owned())
            .font(TextStyle::new(13., 500.).lh(17.))
            .color(ink())
            .max_lines(1)
            .truncate_fade(),
    );
    if primary != url {
        body = body.child(
            text(url.to_owned())
                .font(label())
                .color(control())
                .max_lines(1)
                .truncate_fade(),
        );
    }
    body
}

pub fn suggestions(s: &State, width: f32, height: f32) -> El {
    let mut list = col()
        .key("suggestions")
        .role("listbox")
        .w(width)
        .h((s.suggestions.items.len() as f32 * 44. + 10.).min((height - 76.).max(54.)))
        .anchored_fit("omnibox", rune::Side::Bottom, rune::Align::Start, 4.)
        .instant_changes()
        .padding(5.)
        .radius(11.)
        .fill(theme::panel())
        .shadow(5., 18., shadow())
        .border(1., outline())
        .preserve_focus_on_press(true)
        .scroll(rune::ScrollSpec::default());
    for (i, item) in s.suggestions.items.iter().enumerate() {
        let selected = s.suggestions.selected == Some(i);
        let (glyph, source) = if item.tab.is_some() {
            (&GRID, "Switch to tab")
        } else if item.bookmark {
            (&SAVED, "Bookmark")
        } else {
            (&REOPEN, "History")
        };
        let mut option = row()
            .key(format!("suggestion-{i}"))
            .role("option")
            .label(format!("{} {} {source}", item.title, item.url))
            .help(&item.url)
            .preserve_focus_on_press(true)
            .w_full()
            .h(44.)
            .px(9.)
            .gap(10.)
            .center_y()
            .radius(7.)
            .fill(if selected {
                theme::selected()
            } else {
                theme::panel()
            })
            .hover_fill(surface())
            .on_press(move |s: &mut State, tx: &mut Tx| s.choose_suggestion(i, tx))
            .child(icon(glyph, 16.).color(if selected || item.tab.is_some() {
                accent()
            } else {
                control()
            }))
            .child(lines(&item.title, &item.url));
        if item.tab.is_some() {
            option = option.child(text(source).font(label()).color(accent()));
        }
        list = list.child(option);
    }
    list
}

fn close(s: &mut State, tx: &mut Tx) {
    s.menu = None;
    tx.focus("page", false);
}

pub fn history(s: &State, panel: El, width: f32, height: f32) -> El {
    let state = &s.history_panel;
    let mut header = row()
        .w_full()
        .h(36.)
        .center_y()
        .gap(6.)
        .pl(8.)
        .child(icon(&REOPEN, 17.).color(control()))
        .child(
            text("History")
                .font(TextStyle::new(15., 600.))
                .color(ink())
                .grow(1.),
        );
    if !s.visits.entries.is_empty() && !state.confirming {
        header = header.child(
            action("history-clear", "Clear all…", false)
                .on_press(|s: &mut State| s.history_panel.confirming = true),
        );
    }
    let panel = panel
        .instant_changes()
        .w(472_f32.min((width - 16.).max(1.)))
        .gap(5.)
        .padding(8.)
        .child(header.child(button("history-close", "Close history", &CLOSE, 15.).on_press(close)));
    if state.confirming {
        return panel
            .child(
                text("Clear all browsing history for this profile?")
                    .font(TextStyle::new(14., 500.))
                    .color(ink())
                    .px(8.),
            )
            .child(
                text("Open tabs, bookmarks and Back/Forward history will stay available.")
                    .font(label())
                    .color(control())
                    .px(8.),
            )
            .child(
                row()
                    .w_full()
                    .center_y()
                    .gap(5.)
                    .h(38.)
                    .child(el().grow(1.))
                    .child(action("history-cancel", "Cancel", false).on_press(
                        |s: &mut State, tx: &mut Tx| {
                            s.history_panel.confirming = false;
                            tx.focus("history-search", true);
                        },
                    ))
                    .child(action("history-confirm", "Clear history", true).on_press(
                        |s: &mut State, tx: &mut Tx| {
                            s.visits.clear();
                            s.open_history(tx);
                        },
                    )),
            );
    }
    let matches = s.visits.matching(&state.query.text);
    let pages = matches.len().div_ceil(PAGE_SIZE).max(1);
    let page = state.page.min(pages - 1);
    let entries = &matches[page * PAGE_SIZE..matches.len().min((page + 1) * PAGE_SIZE)];
    let first = entries.first().map(|visit| visit.id);
    let search = text_input(&state.query, TextStyle::new(14., 400.).lh(18.))
        .key("history-search")
        .label("Search history")
        .placeholder("Search history", placeholder())
        .single_line()
        .max_len(512)
        .grow(1.)
        .min_w(0.)
        .h(30.)
        .py(6.)
        .color(ink())
        .on_edit(|s: &mut State| &mut s.history_panel.query)
        .on_input_change(|s: &mut State, tx| {
            s.history_panel.page = 0;
            tx.scroll_key_to("history-first", 0.);
        })
        .on_input_key(move |s: &mut State, event: &KeyEvent, tx: &mut Tx| {
            match event.key {
                Key::Enter => {
                    if let Some(id) = first {
                        s.visit_history(id, tx);
                    }
                }
                Key::Escape => close(s, tx),
                _ => return false,
            }
            true
        });
    let mut panel = panel.child(
        row()
            .w_full()
            .h(32.)
            .px(9.)
            .center_y()
            .gap(7.)
            .radius(8.)
            .fill(surface())
            .focus_within_ring(1.5, 0., accent())
            .child(icon(&FIND, 16.).color(control()))
            .child(search),
    );
    if entries.is_empty() {
        let message = if s.visits.entries.is_empty() {
            "No browsing history yet"
        } else {
            "No matching visits"
        };
        return panel.child(text(message).font(label()).color(control()).padding(14.));
    }
    let mut list = col()
        .key(format!("history-list-{page}"))
        .scroll(rune::ScrollSpec::default())
        .w_full()
        .h((entries.len() as f32 * 47.).min((height - 210.).clamp(48., 460.)));
    for (i, visit) in entries.iter().enumerate() {
        let id = visit.id;
        let mut line = row()
            .w_full()
            .h(47.)
            .center_y()
            .gap(4.)
            .radius(7.)
            .hover_fill(surface());
        if i == 0 {
            line = line.key("history-first");
        }
        list = list.child(
            line.child(
                row()
                    .key(format!("visit-{id}"))
                    .min_w(0.)
                    .grow(1.)
                    .h_full()
                    .center_y()
                    .gap(7.)
                    .pl(8.)
                    .role("button")
                    .focusable(true)
                    .label(&visit.url)
                    .help(&visit.url)
                    .on_press(move |s: &mut State, tx: &mut Tx| s.visit_history(id, tx))
                    .child(lines(&visit.title, &visit.url))
                    .child(
                        text(visit.when.format("%b %-d, %Y  %H:%M").to_string())
                            .font(TextStyle::new(11., 400.))
                            .color(control()),
                    ),
            )
            .child(
                button(&format!("forget-{id}"), "Remove visit", &CLOSE, 14.)
                    .on_press(move |s: &mut State| s.visits.remove(id)),
            ),
        );
    }
    panel = panel.child(list);
    if pages > 1 {
        let mut footer = row().w_full().center_y().gap(4.).h(30.).pl(8.).child(
            text(format!("{} visits · {} / {pages}", matches.len(), page + 1))
                .font(label())
                .color(control())
                .grow(1.),
        );
        for (key, name, glyph, target) in [
            (
                "history-newer",
                "Newer visits",
                &BACK,
                page.saturating_sub(1),
            ),
            (
                "history-older",
                "Older visits",
                &FORWARD,
                (page + 1).min(pages - 1),
            ),
        ] {
            let nav = button(key, name, glyph, 16.);
            footer = footer.child(if target == page {
                nav.disabled(true).opacity(0.4)
            } else {
                nav.on_press(move |s: &mut State| s.history_panel.page = target)
            });
        }
        panel = panel.child(footer);
    }
    panel
}
