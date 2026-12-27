//! The window's colors in light and dark.
use rune::Color;
use std::cell::Cell;

thread_local! {
    /// Each window's view sets this before it draws anything.
    static DARK: Cell<bool> = const { Cell::new(false) };
}

pub fn set(dark: bool) {
    DARK.set(dark);
}

pub fn dark() -> bool {
    DARK.get()
}

fn pick(light: u32, dark: u32) -> Color {
    Color::srgb(if DARK.get() { dark } else { light })
}

macro_rules! colors {
    ($($(#[$doc:meta])* $name:ident: $light:literal, $dark:literal;)*) => {
        $($(#[$doc])* pub fn $name() -> Color { pick($light, $dark) })*
    };
}

colors! {
    ink: 0x222425, 0xe8eaed;
    control: 0x484a4b, 0xc6c9cc;
    /// Notes and headings.
    quiet: 0x606469, 0xa2a7ad;
    /// Shortcuts and generic site icons.
    faint: 0x686d71, 0x9a9fa5;
    placeholder: 0x73767a, 0x92979d;
    /// The window behind everything.
    base: 0xffffff, 0x1f2023;
    /// Menus and dialogs above the window.
    panel: 0xffffff, 0x2a2b2f;
    /// The active tab, the address bar and hovered rows.
    surface: 0xededed, 0x393b40;
    hovered_tab: 0xf6f6f7, 0x2b2c30;
    selected: 0xe6effe, 0x2c3d59;
    notice: 0xf1f5fc, 0x263144;
    tools: 0xf5f6f7, 0x292a2e;
    /// A quiet button on a notice or a dialog.
    raised: 0xffffff, 0x4f5258;
    edge: 0xe8e8e8, 0x37393d;
    rule: 0xe6e7e8, 0x3d3f44;
    divider: 0xe1e2e3, 0x4a4c51;
    grip: 0xc7c9cc, 0x5a5d63;
    /// Switches and radio buttons that are off.
    off: 0x8b9095, 0x787d83;
    accent: 0x2568ce, 0x8ab4f8;
    /// Filled controls with white on top.
    primary: 0x2568ce, 0x2f6bd0;
    primary_hover: 0x1957b4, 0x3a78e0;
    danger: 0xb3261e, 0xf28b82;
    private: 0x493870, 0x64509a;
}

/// Tints a button under the pointer.
pub fn hover() -> Color {
    if DARK.get() {
        Color::WHITE.alpha(0.1)
    } else {
        Color::BLACK.alpha(0.065)
    }
}

pub fn outline() -> Color {
    if DARK.get() {
        Color::WHITE.alpha(0.14)
    } else {
        Color::BLACK.alpha(0.12)
    }
}

pub fn shadow() -> Color {
    Color::BLACK.alpha(if DARK.get() { 0.5 } else { 0.16 })
}
