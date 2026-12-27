use super::*;
use crate::downloads::Item;
use browser_protocol::{DownloadAction, DownloadState};

pub static DOWNLOAD: Icon = Icon {
    name: "browser-download",
    view: 24.,
    body: r#"<path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d="M12 3v12m-5-5 5 5 5-5M4 20h16"/>"#,
};

fn size(bytes: u64) -> String {
    let mut value = bytes as f64;
    let mut unit = "B";
    for next in ["KB", "MB", "GB", "TB"] {
        if value < 1000. {
            break;
        }
        value /= 1000.;
        unit = next;
    }
    if unit == "B" || value >= 100. {
        format!("{value:.0} {unit}")
    } else {
        format!("{value:.1} {unit}")
    }
}

fn status(item: &Item) -> String {
    let progress = if item.total > 0 {
        format!("{} of {}", size(item.received), size(item.total))
    } else {
        size(item.received)
    };
    if let Some(error) = &item.error {
        return error.clone();
    }
    match &item.state {
        DownloadState::Waiting if item.total > 0 => {
            format!("{} · {}", item.source, size(item.total))
        }
        DownloadState::Waiting => item.source.clone(),
        DownloadState::Active if item.speed > 0 => format!("{progress} · {}/s", size(item.speed)),
        DownloadState::Active => progress,
        DownloadState::Paused => format!("Paused · {progress}"),
        DownloadState::Complete => format!("{} · {}", item.source, size(item.received)),
        DownloadState::Cancelled => "Cancelled".into(),
        DownloadState::Failed { reason, .. } => reason.clone(),
    }
}

fn line(item: &Item, width: f32) -> El {
    let key = item.key;
    let failed = item.error.is_some() || matches!(item.state, DownloadState::Failed { .. });
    let mut body = col()
        .min_w(0.)
        .grow(1.)
        .gap(2.)
        .child(
            text(item.name.clone())
                .font(TextStyle::new(13., 500.).lh(17.))
                .color(ink())
                .max_lines(1)
                .truncate_fade(),
        )
        .child(
            text(status(item))
                .key(format!("download-status-{key}"))
                .font(label())
                .color(if failed { danger() } else { control() })
                .max_lines(1)
                .truncate_fade(),
        );
    if matches!(item.state, DownloadState::Active | DownloadState::Paused) && item.total > 0 {
        let done = (item.received as f64 / item.total as f64).clamp(0., 1.) as f32;
        let fill = if item.state == DownloadState::Paused {
            control()
        } else {
            accent()
        };
        body = body.child(
            el().key(format!("download-progress-{key}"))
                .label(format!("{:.0}% downloaded", done * 100.))
                .w(width)
                .h(3.)
                .radius(2.)
                .fill(surface())
                .child(el().w(width * done).h(3.).radius(2.).fill(fill)),
        );
    }
    let mut row = row()
        .key(format!("download-{key}"))
        .label(format!("{}, {}", item.name, status(item)))
        .help(format!("{}\n{}", item.name, status(item)))
        .w_full()
        .h(56.)
        .px(8.)
        .gap(7.)
        .center_y()
        .radius(7.)
        .hover_fill(surface())
        .child(icon(&DOWNLOAD, 16.).color(control()))
        .child(body);
    let control = |key: &str, name: &str, act: DownloadAction, id: u64| {
        action(&format!("{key}-{id}"), name, false)
            .on_press(move |s: &mut State| s.control_download(id, act.clone()))
    };
    row = match &item.state {
        DownloadState::Waiting => row.child(
            action(&format!("download-save-{key}"), "Save as…", true)
                .on_press(move |s: &mut State, tx: &mut Tx| s.choose_download(key, tx)),
        ),
        DownloadState::Active => row.child(control(
            "download-pause",
            "Pause",
            DownloadAction::Pause,
            key,
        )),
        DownloadState::Paused => row.child(control(
            "download-resume",
            "Resume",
            DownloadAction::Resume,
            key,
        )),
        DownloadState::Failed {
            resumable: true, ..
        } => row.child(control(
            "download-retry",
            "Retry",
            DownloadAction::Resume,
            key,
        )),
        DownloadState::Complete if item.unpublished() => row.child(
            action(&format!("download-publish-{key}"), "Try again", false)
                .on_press(move |s: &mut State| s.retry_publish(key)),
        ),
        DownloadState::Complete if item.saved.is_some() => row.child(
            action(&format!("download-reveal-{key}"), "Show", false)
                .help("Show in file manager")
                .on_press(move |s: &mut State, tx: &mut Tx| s.reveal_download(key, tx)),
        ),
        _ => row,
    };
    let dismiss = if item.running() {
        "Cancel download"
    } else if item.unpublished() {
        "Discard downloaded file"
    } else {
        "Remove from list"
    };
    row.child(
        button(&format!("download-dismiss-{key}"), dismiss, &CLOSE, 14.)
            .on_press(move |s: &mut State| s.dismiss_download(key)),
    )
}

pub fn panel(s: &State, panel: El, width: f32, height: f32) -> El {
    let width = 420_f32.min((width - 16.).max(1.));
    let mut header = row()
        .w_full()
        .h(36.)
        .center_y()
        .gap(6.)
        .pl(8.)
        .child(icon(&DOWNLOAD, 17.).color(control()))
        .child(
            text("Downloads")
                .font(TextStyle::new(15., 600.))
                .color(ink())
                .grow(1.),
        );
    if s.downloads.finished() {
        header = header
            .child(action("downloads-clear", "Clear list", false).on_press(State::clear_downloads));
    }
    header = header.child(
        button("downloads-close", "Close downloads", &CLOSE, 15.)
            .on_press(|s: &mut State| s.menu = None),
    );
    let panel = panel
        .instant_changes()
        .w(width)
        .gap(5.)
        .padding(8.)
        .child(header);
    let items = &s.downloads.items;
    if items.is_empty() {
        return panel.child(
            text("No downloads in this window")
                .font(label())
                .color(control())
                .padding(14.),
        );
    }
    let mut list = col()
        .key("downloads-list")
        .w_full()
        .h((items.len() as f32 * 56.).min((height - 140.).clamp(56., 448.)))
        .scroll(rune::ScrollSpec::default());
    for item in items {
        list = list.child(line(item, (width - 200.).max(40.)));
    }
    panel.child(list)
}

pub fn prompt(item: &Item) -> El {
    let key = item.key;
    notice(format!("Save {} from {}?", item.name, item.source))
        .child(
            action("discard-download", "Discard", false)
                .on_press(move |s: &mut State| s.dismiss_download(key)),
        )
        .child(
            action("save-download", "Save as…", true)
                .on_press(move |s: &mut State, tx: &mut Tx| s.choose_download(key, tx)),
        )
}
