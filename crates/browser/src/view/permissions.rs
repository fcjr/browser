use super::*;
use browser_protocol::{Permission, PermissionPrompt};

pub fn prompt(tab: TabId, request: &PermissionPrompt, width: f32) -> El {
    let (what, once) = match request.kind {
        Permission::Location => ("use your location", false),
        Permission::Notifications => ("send notifications", false),
        Permission::Camera => ("use your camera", true),
        Permission::Microphone => ("use your microphone", true),
        Permission::CameraMicrophone => ("use your camera and microphone", true),
    };
    let token = request.token;
    col()
        .key("permission")
        .role("dialog")
        .anchored_fit("site", rune::Side::Bottom, rune::Align::Start, 5.)
        .w((width - 16.).clamp(1., 356.))
        .padding(13.)
        .gap(8.)
        .fill(theme::panel())
        .radius(12.)
        .border(1., outline())
        .shadow(5., 18., shadow())
        .child(
            row()
                .w_full()
                .center_y()
                .gap(8.)
                .child(
                    text(request.origin.clone())
                        .font(TextStyle::new(14., 600.))
                        .color(ink())
                        .min_w(0.)
                        .grow(1.)
                        .wrap_anywhere(),
                )
                .child(
                    button(
                        "permission-dismiss",
                        "Dismiss permission request",
                        &CLOSE,
                        15.,
                    )
                    .on_press(move |s: &mut State| s.answer_permission(tab, token, None)),
                ),
        )
        .child(
            text(format!("Allow this site to {what}?"))
                .font(TextStyle::new(13., 400.))
                .wrap()
                .color(ink()),
        )
        .child(
            row()
                .w_full()
                .gap(6.)
                .center_y()
                .child(el().grow(1.))
                .child(
                    action("permission-block", "Block", false).on_press(move |s: &mut State| {
                        s.answer_permission(tab, token, Some(false))
                    }),
                )
                .child(
                    action(
                        "permission-allow",
                        if once { "Allow once" } else { "Allow" },
                        true,
                    )
                    .on_press(move |s: &mut State| s.answer_permission(tab, token, Some(true))),
                ),
        )
}
