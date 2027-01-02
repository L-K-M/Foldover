//! Keyboard shortcut and navigation overview for the GTK window.

use super::{
    Window,
    widgets::{column, scroll},
};
use adw::prelude::*;
use gtk::glib;
use std::rc::Rc;

pub(super) fn show(ui: &Rc<Window>) {
    let dialog = adw::Dialog::builder()
        .title("Keyboard shortcuts")
        .content_width(460)
        .content_height(560)
        .build();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    let body = column();

    let shortcuts = adw::PreferencesGroup::builder().title("Shortcuts").build();
    shortcut(&shortcuts, "New pair", "Ctrl+N");
    if !super::sandboxed() {
        shortcut(&shortcuts, "Devices", "Ctrl+D");
    }
    shortcut(&shortcuts, "Refresh", "Ctrl+R / F5");
    shortcut(&shortcuts, "Keyboard shortcuts", "F1");
    shortcut(&shortcuts, "Close window", "Ctrl+W / Ctrl+Q");
    body.append(&shortcuts);

    let navigation = adw::PreferencesGroup::builder()
        .title("Keyboard navigation")
        .build();
    shortcut(&navigation, "Move between controls", "Tab / Shift+Tab");
    shortcut(
        &navigation,
        "Move between pairs, rows or menu items",
        "Arrow keys",
    );
    shortcut(&navigation, "Activate a button or row", "Enter / Space");
    shortcut(&navigation, "Close a dialog or menu", "Esc");
    body.append(&navigation);

    let tips = adw::PreferencesGroup::builder().title("Tips").build();
    tip(
        &tips,
        "In the pair list, the Up and Down arrows switch pairs and show each preview.",
    );
    tip(
        &tips,
        "Every file action has a labelled button. Use Resolve or the row's Options button to choose what happens to a file.",
    );
    tip(&tips, "Press F1 in the main window to return to this list.");
    body.append(&tips);

    toolbar.set_content(Some(&scroll(&body)));
    dialog.set_child(Some(&toolbar));
    dialog.present(Some(&ui.win));
}

fn shortcut(group: &adw::PreferencesGroup, action: &str, keys: &str) {
    let row = adw::ActionRow::builder().title(action).build();
    let key = gtk::Label::new(Some(keys));
    key.set_valign(gtk::Align::Center);
    key.add_css_class("dim-label");
    // The key strings are constants defined here, not user or file data.
    key.set_markup(&format!("<tt>{}</tt>", glib::markup_escape_text(keys)));
    row.add_suffix(&key);
    group.add(&row);
}

fn tip(group: &adw::PreferencesGroup, text: &str) {
    let row = adw::ActionRow::builder().title(text).title_lines(0).build();
    group.add(&row);
}
