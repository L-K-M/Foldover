use super::{Rc, Window};
use adw::prelude::*;
use foldover_client::{PairSide, Side, SyncMode};
use gtk::glib;
use std::cell::Cell;
use std::collections::HashMap;

const PAGE_CACHE_LIMIT: usize = 8;

#[derive(Clone, Default)]
struct Generation(Rc<Cell<u64>>);

impl Generation {
    fn advance(&self) -> u64 {
        let next = self.0.get() + 1;
        self.0.set(next);
        next
    }
}

// Invalidate outstanding responses when the pager's controls are destroyed,
// including when a preview filter replaces the whole pager.
struct PagerLifetime(Generation);

impl Drop for PagerLifetime {
    fn drop(&mut self) {
        self.0.advance();
    }
}

pub(super) fn horizontal() -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, 8)
}

pub(super) fn column() -> gtk::Box {
    gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(16)
        .margin_start(18)
        .margin_end(18)
        .margin_top(16)
        .margin_bottom(24)
        .build()
}

pub(super) fn clear(container: &gtk::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

pub(super) fn scroll(child: &impl IsA<gtk::Widget>) -> gtk::ScrolledWindow {
    gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(child)
        .build()
}

pub(super) fn label(text: &str) -> gtk::Label {
    gtk::Label::builder()
        .label(text)
        .xalign(0.)
        .wrap(true)
        .wrap_mode(gtk::pango::WrapMode::WordChar)
        .hexpand(true)
        .build()
}

pub(super) fn row(title: &str, subtitle: &str) -> adw::ActionRow {
    // Construction can apply title before use-markup. Set both strings
    // afterwards so GTK never interprets a filename as Pango markup.
    let row = adw::ActionRow::new();
    row.set_use_markup(false);
    row.set_title(title);
    row.set_subtitle(subtitle);
    row
}

pub(super) fn list() -> gtk::ListBox {
    let list = gtk::ListBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .build();
    list.add_css_class("boxed-list");
    list
}

pub(super) fn icon(name: &str, tip: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(name);
    button.set_tooltip_text(Some(tip));
    button.update_property(&[gtk::accessible::Property::Label(tip)]);
    button
}

pub(super) fn button(
    title: &str,
    ui: &Rc<Window>,
    run: impl Fn(&Rc<Window>) + 'static,
) -> gtk::Button {
    let button = gtk::Button::with_label(title);
    button.set_valign(gtk::Align::Center);
    let weak = Rc::downgrade(ui);
    button.connect_clicked(move |_| {
        if let Some(ui) = weak.upgrade() {
            run(&ui);
        }
    });
    button
}

pub(super) fn primary(button: gtk::Button) -> gtk::Button {
    button.add_css_class("suggested-action");
    button
}

pub(super) fn error(parent: &impl IsA<gtk::Widget>, message: &str) {
    let dialog = adw::AlertDialog::new(Some("Foldover"), Some(message));
    dialog.add_response("close", "Close");
    dialog.present(Some(parent));
}

pub(super) async fn confirm(
    parent: &impl IsA<gtk::Widget>,
    title: &str,
    message: &str,
    action: &str,
    appearance: adw::ResponseAppearance,
) -> bool {
    let dialog = adw::AlertDialog::new(Some(title), Some(message));
    dialog.add_responses(&[("cancel", "Cancel"), ("apply", action)]);
    dialog.set_response_appearance("apply", appearance);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
    dialog.choose_future(Some(parent)).await == "apply"
}

pub(super) fn mode(mode: SyncMode) -> &'static str {
    match mode {
        SyncMode::Sync => "Two-way sync",
        SyncMode::Backup { source: Side::Left } => "Backup from A to B",
        SyncMode::Backup {
            source: Side::Right,
        } => "Backup from B to A",
        SyncMode::Mirror { source: Side::Left } => "Mirror A to B",
        SyncMode::Mirror {
            source: Side::Right,
        } => "Mirror B to A",
    }
}

pub(super) fn side(value: PairSide) -> &'static str {
    match value {
        PairSide::Left => "A",
        PairSide::Right => "B",
    }
}

// Keep paths distinguishable even when a filename contains a newline,
// an invalid UTF-8 byte or a literal escape sequence. Actions use raw bytes.
pub(super) fn path(bytes: &[u8]) -> String {
    let mut out = String::new();
    for chunk in bytes.utf8_chunks() {
        for c in chunk.valid().chars() {
            if c.is_control()
                || c == '\\'
                || matches!(c, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')
            {
                out.extend(c.escape_default());
            } else {
                out.push(c);
            }
        }
        for byte in chunk.invalid() {
            out.push_str(&format!("\\x{byte:02x}"));
        }
    }
    out
}

pub(super) fn size(bytes: u64) -> String {
    glib::format_size(bytes).to_string()
}

// Each page owns its rows. Keep only raw cursors for previous pages,
// so a large preview or archive never needs a widget for every file.
pub(super) struct Page {
    pub rows: gtk::ListBox,
    pub next: Option<Vec<u8>>,
}

pub(super) fn pages<F: Future<Output = Result<Page, String>> + 'static>(
    load: impl Fn(Option<Vec<u8>>) -> F + 'static,
) -> gtk::Box {
    let pane = gtk::Box::new(gtk::Orientation::Vertical, 10);
    let nav = horizontal();
    let back = gtk::Button::with_label("Previous");
    let next = gtk::Button::with_label("Next");
    let count = label("");
    nav.append(&count);
    nav.append(&back);
    nav.append(&next);
    pane.append(&nav);
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    pane.append(&content);
    let cursors = Rc::new(std::cell::RefCell::new(vec![None]));
    let cache = Rc::new(std::cell::RefCell::new(HashMap::<usize, Page>::new()));
    let load = Rc::new(load);
    let generation = Generation::default();
    let lifetime = PagerLifetime(generation.clone());
    let show = glib::clone!(
        #[weak]
        nav,
        #[weak]
        content,
        #[weak]
        count,
        #[weak]
        back,
        #[weak]
        next,
        #[strong]
        cache,
        #[strong]
        generation,
        #[strong]
        lifetime,
        move |index: usize| {
            let request_generation = generation.advance();
            if let Some(page) = cache.borrow().get(&index) {
                clear(&content);
                content.append(&page.rows);
                count.set_text(&format!("Page {}", index + 1));
                back.set_sensitive(index > 0);
                next.set_sensitive(cursors.borrow().len() > index + 1);
                nav.set_visible(index > 0 || next.is_sensitive() || cursors.borrow().len() > 1);
                nav.set_sensitive(true);
                return;
            }
            nav.set_sensitive(false);
            clear(&content);
            content.append(&gtk::Spinner::builder().spinning(true).build());
            let request = load(cursors.borrow()[index].clone());
            glib::spawn_future_local(glib::clone!(
                #[strong]
                cursors,
                #[strong]
                cache,
                #[strong]
                generation,
                async move {
                    let result = request.await;
                    if request_generation != generation.0.get() {
                        return;
                    }
                    clear(&content);
                    let mut cursors = cursors.borrow_mut();
                    cursors.truncate(index + 1);
                    match result {
                        Ok(page) => {
                            if let Some(after) = page.next {
                                cursors.push(Some(after));
                            }
                            let mut cache = cache.borrow_mut();
                            if cache.len() == PAGE_CACHE_LIMIT {
                                let oldest = cache.keys().min().copied();
                                if let Some(oldest) = oldest {
                                    cache.remove(&oldest);
                                }
                            }
                            content.append(&page.rows);
                            cache.insert(index, page);
                        }
                        Err(reason) => content.append(&label(&reason)),
                    }
                    count.set_text(&format!("Page {}", index + 1));
                    back.set_sensitive(index > 0);
                    next.set_sensitive(cursors.len() > index + 1);
                    nav.set_visible(index > 0 || next.is_sensitive() || cursors.len() > 1);
                    nav.set_sensitive(true);
                }
            ));
        }
    );
    let index = Rc::new(std::cell::Cell::new(0usize));
    back.connect_clicked(glib::clone!(
        #[strong]
        show,
        #[strong]
        index,
        move |_| {
            index.set(index.get().saturating_sub(1));
            show(index.get());
        }
    ));
    next.connect_clicked(glib::clone!(
        #[strong]
        show,
        move |_| {
            index.set(index.get() + 1);
            show(index.get());
        }
    ));
    show(0);
    pane
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dropping_a_pager_invalidates_its_outstanding_response() {
        let generation = Generation::default();
        let lifetime = PagerLifetime(generation.clone());
        let request = generation.advance();
        assert_eq!(request, generation.0.get());
        drop(lifetime);
        assert_ne!(request, generation.0.get());
    }

    #[test]
    fn each_navigation_invalidates_the_previous_request() {
        let generation = Generation::default();
        let first = generation.advance();
        let second = generation.advance();
        assert_ne!(first, second);
        assert_eq!(second, generation.0.get());
    }
}
