//! All toolbar glyphs share a 24-unit grid and round, two-unit strokes.
use rune::Icon;

macro_rules! line {
    ($name:ident, $d:literal) => {
        pub static $name: Icon = Icon {
            name: concat!("browser-", stringify!($name)),
            view: 24.,
            body: concat!(r#"<path fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round" stroke-width="2" d=""#, $d, r#""/>"#),
        };
    };
}

line!(BACK, "M20 12H4m7.5-7.5L4 12l7.5 7.5");
line!(FORWARD, "M4 12h16m-7.5-7.5L20 12l-7.5 7.5");
line!(SPINNER, "M21 12a9 9 0 1 1-9-9");
line!(RELOAD, "M20 10a8 8 0 1 0-1.2 6.2M20 4v6h-6");
line!(FIND, "M17 10a7 7 0 1 1-14 0 7 7 0 1 1 14 0M15 15l6 6");
line!(UP, "M6 15l6-6 6 6");
line!(DOWN, "M6 9l6 6 6-6");
line!(REOPEN, "M3 11a9 9 0 1 1 2 7M3 5v6h6M12 7v5l3 2");
line!(PLUS, "M5 12h14M12 5v14");
line!(CLOSE, "M5.5 5.5l13 13m0-13-13 13");
line!(
    SITE,
    "M3 7a3 3 0 1 0 6 0 3 3 0 1 0-6 0M13 7h8M3 17h8m4 0a3 3 0 1 0 6 0 3 3 0 1 0-6 0"
);
line!(
    GLOBE,
    "M2.5 12a9.5 9.5 0 1 0 19 0 9.5 9.5 0 1 0-19 0M3 12h18M12 2.5c-5.5 5-5.5 14 0 19 5.5-5 5.5-14 0-19Z"
);
line!(
    STAR,
    "M12 2.5 15 9l7 .7-5.2 4.9 1.4 7L12 18l-6.2 3.6 1.4-7L2 9.7 9 9Z"
);
line!(PICKER, "M9 4H4v5m11-5h5v5M4 15v5h5m1-10 11 4-5 2-2 5Z");
line!(CONSOLE, "M4 6l6 6-6 6m9 0h7");
line!(TOOLS, "M7 6l-6 6 6 6m10-12 6 6-6 6M14 4l-4 16");
line!(
    GRID,
    "M3 3h6.5v6.5H3ZM14.5 3H21v6.5h-6.5ZM3 14.5h6.5V21H3ZM14.5 14.5H21V21h-6.5Z"
);
line!(FOLDER, "M2 6q0-2 2-2h5l3 3h8q2 0 2 2v9q0 2-2 2H4q-2 0-2-2Z");
line!(MORE, "M5 7l5 5-5 5M13 7l5 5-5 5");
line!(CHECK, "M4 12l5 5L20 6");

pub static SAVED: Icon = Icon {
    name: "browser-saved",
    view: 24.,
    body: r#"<path fill="currentColor" d="M12 1 15.5 8.3 23 9.2 17.6 14.7 19 22.5 12 18.8 5 22.5 6.4 14.7 1 9.2 8.5 8.3Z"/>"#,
};
pub static MENU: Icon = Icon {
    name: "browser-menu",
    view: 24.,
    body: r#"<g fill="currentColor"><circle cx="12" cy="5" r="2"/><circle cx="12" cy="12" r="2"/><circle cx="12" cy="19" r="2"/></g>"#,
};

pub static SHIELD: Icon = Icon {
    name: "browser-ublock",
    view: 24.,
    body: r##"<path fill="#ab2025" d="M12 1 22 5v6q0 7-10 12Q2 18 2 11V5Z"/><path stroke="#fff" stroke-width="2" fill="none" stroke-linecap="round" d="M8 8v4a4 4 0 0 0 8 0V8"/>"##,
};

// Engine marks differ in shape as well as colour.
pub static CHROMIUM: Icon = Icon {
    name: "browser-chromium",
    view: 24.,
    body: r##"<circle cx="12" cy="12" r="8.75" fill="none" stroke="#2468cf" stroke-width="4.5"/><circle cx="12" cy="12" r="3.6" fill="#2468cf"/>"##,
};
pub static FIREFOX: Icon = Icon {
    name: "browser-firefox",
    view: 24.,
    body: r##"<path fill="#e2571a" d="M13 1c1 5 8 7 8 13.5A9 9 0 0 1 12 23a9 9 0 0 1-9-8.500C3 10.500 5 8.500 6 5.500c1.600 1 2.400 2.400 2.600 4C11 8 13 5 13 1Z"/><path fill="#ffc24b" d="M12.500 12c.4 2.500 3.500 3 3.500 6a4 4 0 0 1-8 0c0-2.600 3.700-3 4.500-6Z"/>"##,
};

line!(
    POPOUT,
    "M13 4H5a1 1 0 0 0-1 1v14a1 1 0 0 0 1 1h14a1 1 0 0 0 1-1v-8M11 13l10-10M15 3h6v6"
);
line!(
    DOCK,
    "M5 4h14a2 2 0 0 1 2 2v12a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2V6a2 2 0 0 1 2-2ZM3 14h18"
);

line!(
    CERTIFICATE,
    "M12 15a6 6 0 1 0 0-12 6 6 0 0 0 0 12Zm-4-1-1 7 5-3 5 3-1-7"
);
line!(COPY, "M9 9h11v12H9zM15 6V3H4v12h2");
line!(CHEVRON, "M9 6l6 6-6 6");

line!(
    PUZZLE,
    "M4 8h4.500a2.500 2.500 0 1 1 5 0H18v4.500a2.500 2.500 0 1 1 0 5V21H4v-4a2.500 2.500 0 1 0 0-5Z"
);

line!(PRIVATE, "M4 11h16v10H4zM7 11V7a5 5 0 0 1 10 0v4M12 15v2");
