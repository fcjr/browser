//! Keep CEF's context menu alive while Rune presents its native popup.
use super::*;
use browser_protocol::MenuEntry;

// Chromium embeds mnemonic markers in its translated labels. Rune expects
// plain titles and treats a literal ampersand as part of the label.
fn menu_title(label: &str) -> String {
    let mut chars = label.chars().peekable();
    let mut title = String::new();
    while let Some(c) = chars.next() {
        if c != '&' || chars.next_if_eq(&'&').is_some() {
            title.push(c);
        }
    }
    title
}

#[derive(Default)]
pub struct PendingMenu {
    serial: Cell<u64>,
    // Keep this reference until Rune responds or the next menu replaces it.
    // CEF can cancel during navigation and still uses the callback *after*
    // OnContextMenuDismissed returns. A canceled callback ignores Continue.
    callback: RefCell<Option<RunContextMenuCallback>>,
}

impl PendingMenu {
    pub fn finish(&self, serial: u64, choice: Option<i32>) {
        if self.serial.get() != serial {
            return;
        }
        let callback = self.callback.take();
        if let Some(callback) = callback {
            match choice {
                Some(command) => callback.cont(command, EventFlags::default()),
                None => callback.cancel(),
            }
        }
    }

    pub fn cancel(&self) {
        self.finish(self.serial.get(), None);
    }
}

wrap_context_menu_handler! {
    pub struct PageMenu { id: TabId, pending: Local<PendingMenu> }
    impl ContextMenuHandler {
        fn run_context_menu(
            &self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>,
            params: Option<&mut ContextMenuParams>, model: Option<&mut MenuModel>,
            callback: Option<&mut RunContextMenuCallback>,
        ) -> i32 {
            let (Some(params), Some(model), Some(callback)) = (params, model, callback) else {
                return 0;
            };
            let mut items = Vec::new();
            let mut separate = false;
            for index in 0..model.count() {
                if model.type_at(index) == MenuItemType::SEPARATOR {
                    separate = !items.is_empty();
                    continue;
                }
                if model.is_visible_at(index) == 0 || model.type_at(index) == MenuItemType::SUBMENU {
                    continue;
                }
                let command = model.command_id_at(index);
                // The windowless host has no native print or view-source window.
                if command == MenuId::PRINT.get_raw() as i32 || command == MenuId::VIEW_SOURCE.get_raw() as i32 {
                    continue;
                }
                let label = CefString::from(&model.label_at(index)).to_string();
                items.push(MenuEntry {
                    command, label: menu_title(&label), separate, enabled: model.is_enabled_at(index) != 0,
                    checked: model.is_checked_at(index) != 0,
                });
                separate = false;
                if command == MenuId::FORWARD.get_raw() as i32 {
                    items.push(MenuEntry {
                        command: MenuId::RELOAD.get_raw() as i32, label: "Reload".into(),
                        enabled: true, checked: false, separate: false,
                    });
                }
            }
            let serial = self.pending.serial.get() + 1;
            self.pending.serial.set(serial);
            self.pending.callback.replace(Some(callback.clone()));
            send(self.id, Event::ContextMenu {
                serial, x: params.xcoord(), y: params.ycoord(), items,
            }, &[]);
            1
        }

        fn on_context_menu_command(
            &self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>,
            _params: Option<&mut ContextMenuParams>, command: i32, _flags: EventFlags,
        ) -> i32 {
            // The CEF patch has already hit-tested the source document.
            if command == MenuId::USER_FIRST.get_raw() as i32 {
                send(self.id, Event::InspectElement, &[]);
                return 1;
            }
            0
        }
    }
}
