//! Choosing a folder on an SFTP server for a pair side (PLAN.md §4.3,
//! `endpoint.browse`). The dialog lists one folder at a time and walks in
//! and out. It connects only when asked to, and the pair editor's row
//! changes only when a folder is used.
use super::{SOCKET, call, widgets::*};
use adw::prelude::*;
use foldover_client::{self as agent, ServerFolderList};
use gtk::glib;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

const SCHEME: &str = "sftp://";
/// The dialog's height with an address and a problem.
const ADDRESS_HEIGHT: i32 = 300;
/// The dialog's height with a listing: about four folders and the two
/// rows above them fit, with the trust note; longer listings scroll.
const LISTING_HEIGHT: i32 = 600;

/// What the address row starts from: the row's text when it already names
/// a server, so a mistyped path can be corrected by browsing.
fn starting_address(text: &str) -> &str {
    if text.starts_with(SCHEME) { text } else { "" }
}

/// Why an address cannot be browsed, said before the agent is asked: no
/// `sftp://`, or no computer named after it.
fn address_problem(address: &str) -> Option<&'static str> {
    let Some(after) = address.trim().strip_prefix(SCHEME) else {
        return Some("Enter an address such as sftp://user@host/path.");
    };
    let authority = after.split('/').next().unwrap_or_default();
    let host = authority
        .rsplit_once('@')
        .map_or(authority, |(_, host)| host);
    if host.is_empty() {
        Some("Enter an address such as sftp://user@host/path.")
    } else {
        None
    }
}

/// The root the agent is asked to list for a typed address. An address
/// without a path names the server's top folder.
fn root(address: &str) -> Vec<u8> {
    let address = address.trim();
    if address[SCHEME.len()..].contains('/') {
        address.as_bytes().to_vec()
    } else {
        format!("{address}/").into_bytes()
    }
}

/// What comes after the scheme in a root: the server, then the path.
fn after_scheme(root: &[u8]) -> &[u8] {
    root.strip_prefix(SCHEME.as_bytes()).unwrap_or(root)
}

/// The first slash in `bytes`, or its end.
fn slash(bytes: &[u8]) -> usize {
    bytes
        .iter()
        .position(|byte| *byte == b'/')
        .unwrap_or(bytes.len())
}

/// Who is connected to: the part between `sftp://` and the first slash.
fn server(root: &[u8]) -> String {
    let after = after_scheme(root);
    path(&after[..slash(after)])
}

/// A folder's own name: the last part of its path, `/` at the top.
fn folder(root: &[u8]) -> String {
    let after = after_scheme(root);
    let location = &after[slash(after)..];
    // Without trailing slashes; the top folder's path is only one.
    let end = location
        .iter()
        .rposition(|byte| *byte != b'/')
        .map_or(0, |position| position + 1);
    let location = &location[..end];
    let start = location
        .iter()
        .rposition(|byte| *byte == b'/')
        .map_or(0, |position| position + 1);
    let name = &location[start..];
    if name.is_empty() {
        "/".to_owned()
    } else {
        path(name)
    }
}

/// Weak handles to the dialog's widgets. A browse can outlive the dialog
/// it was opened from; nothing then keeps that dialog alive for it.
#[derive(Clone, Default)]
struct Handles {
    dialog: glib::WeakRef<adw::Dialog>,
    address: glib::WeakRef<adw::EntryRow>,
    connect: glib::WeakRef<gtk::Button>,
    use_folder: glib::WeakRef<gtk::Button>,
    problem: glib::WeakRef<gtk::Label>,
    status: glib::WeakRef<gtk::Box>,
    /// The pair editor's row, which outlives this dialog.
    row: glib::WeakRef<adw::EntryRow>,
    /// The folder listed, which **Use this folder** puts in the row.
    listed: Rc<RefCell<Option<Vec<u8>>>>,
    /// Set while a request is in flight, so neither Enter nor Connect
    /// starts a second one before the first has answered.
    pending: Rc<Cell<bool>>,
}

/// Strong references, for the duration of one update.
struct Widgets {
    dialog: adw::Dialog,
    address: adw::EntryRow,
    connect: gtk::Button,
    use_folder: gtk::Button,
    problem: gtk::Label,
    status: gtk::Box,
}

impl Handles {
    fn widgets(&self) -> Option<Widgets> {
        Some(Widgets {
            dialog: self.dialog.upgrade()?,
            address: self.address.upgrade()?,
            connect: self.connect.upgrade()?,
            use_folder: self.use_folder.upgrade()?,
            problem: self.problem.upgrade()?,
            status: self.status.upgrade()?,
        })
    }

    /// Whether the address row still names the listed folder.
    fn names_listed(&self, address: &str) -> bool {
        self.listed
            .borrow()
            .as_deref()
            .is_some_and(|listed| listed == address.trim().as_bytes())
    }
}

pub(super) fn browse(row: &adw::EntryRow, title: &'static str) {
    let dialog = adw::Dialog::builder()
        .title(format!("{title} over SFTP"))
        .content_width(560)
        .content_height(ADDRESS_HEIGHT)
        .build();
    let view = adw::ToolbarView::new();
    let bar = adw::HeaderBar::new();
    let use_folder = primary(gtk::Button::with_label("Use this folder"));
    use_folder.set_sensitive(false);
    bar.pack_end(&use_folder);
    view.add_top_bar(&bar);

    // The address stays above the listing, so it names the folder shown
    // however far the listing has scrolled.
    let address = adw::EntryRow::builder()
        .title("Server address")
        .input_purpose(gtk::InputPurpose::Url)
        .build();
    address.set_text(starting_address(&row.text()));
    let connect = gtk::Button::with_label("Connect");
    address.add_suffix(&connect);
    let group = adw::PreferencesGroup::new();
    group.add(&address);
    let problem = label("");
    problem.add_css_class("error");
    problem.set_visible(false);
    let fixed = column();
    fixed.set_margin_bottom(0);
    fixed.append(&group);
    fixed.append(&problem);

    let body = column();
    let note = label(
        "An address looks like sftp://user@host/path; ~ is your home folder. Foldover connects with your SSH keys and settings, like the ssh command, and cannot ask for a password.",
    );
    note.add_css_class("dim-label");
    body.append(&note);
    let status = gtk::Box::new(gtk::Orientation::Vertical, 12);
    body.append(&status);
    body.append(&label(
        "Use only a trusted server. Changes on the server can redirect Foldover’s access outside the folder you choose.",
    ));
    let content = gtk::Box::new(gtk::Orientation::Vertical, 0);
    content.append(&fixed);
    let listing = scroll(&body);
    listing.set_vexpand(true);
    content.append(&listing);
    view.set_content(Some(&content));
    dialog.set_child(Some(&view));

    let handles = Handles {
        dialog: dialog.downgrade(),
        address: address.downgrade(),
        connect: connect.downgrade(),
        use_folder: use_folder.downgrade(),
        problem: problem.downgrade(),
        status: status.downgrade(),
        row: row.downgrade(),
        ..Handles::default()
    };
    let submitted: Rc<dyn Fn()> = Rc::new({
        let handles = handles.clone();
        move || {
            let Some(widgets) = handles.widgets() else {
                return;
            };
            if handles.pending.get() {
                return;
            }
            let address = widgets.address.text().trim().to_owned();
            match address_problem(&address) {
                Some(problem) => {
                    widgets.problem.set_text(problem);
                    widgets.problem.set_visible(true);
                    *handles.listed.borrow_mut() = None;
                    widgets.use_folder.set_sensitive(false);
                    widgets.address.grab_focus();
                }
                None => {
                    widgets.problem.set_visible(false);
                    request(&handles, root(&address));
                }
            }
        }
    });
    connect.connect_clicked(glib::clone!(
        #[strong]
        submitted,
        move |_| submitted()
    ));
    address.connect_entry_activated(glib::clone!(
        #[strong]
        submitted,
        move |_| submitted()
    ));
    // The action takes the listed folder, so it is offered only while the
    // address still names it.
    address.connect_changed(glib::clone!(
        #[strong]
        handles,
        move |address| {
            let named = handles.names_listed(&address.text());
            if let Some(use_folder) = handles.use_folder.upgrade() {
                use_folder.set_sensitive(named);
            }
        }
    ));
    use_folder.connect_clicked(glib::clone!(
        #[strong]
        handles,
        move |_| {
            let Some(listed) = handles.listed.borrow().clone() else {
                return;
            };
            if let Some(row) = handles.row.upgrade() {
                row.set_text(&String::from_utf8_lossy(&listed));
            }
            if let Some(dialog) = handles.dialog.upgrade() {
                dialog.close();
            }
        }
    ));

    let parent = row.root().and_downcast::<gtk::Window>();
    let focus: gtk::Widget = if address.text().is_empty() {
        address.upcast()
    } else {
        connect.upcast()
    };
    dialog.set_focus(Some(&focus));
    dialog.present(parent.as_ref());
}

/// Lists `root` in the dialog. The dialog may close before the answer;
/// the answer then arrives to nothing.
fn request(handles: &Handles, root: Vec<u8>) {
    let Some(widgets) = handles.widgets() else {
        return;
    };
    handles.pending.set(true);
    *handles.listed.borrow_mut() = None;
    widgets.connect.set_sensitive(false);
    widgets.use_folder.set_sensitive(false);
    widgets.problem.set_visible(false);
    clear(&widgets.status);
    let line = horizontal();
    line.append(&gtk::Spinner::builder().spinning(true).build());
    line.append(&label(&format!("Connecting to {}…", server(&root))));
    widgets.status.append(&line);

    // The address shown when the request started. A listing may replace
    // it; something typed since then may not be replaced.
    let shown = widgets.address.text().trim().to_owned();
    let handles = handles.clone();
    glib::spawn_future_local(async move {
        let result = call(async move { agent::browse_server(&SOCKET, &root).await }).await;
        handles.pending.set(false);
        let Some(widgets) = handles.widgets() else {
            return;
        };
        widgets.connect.set_sensitive(true);
        clear(&widgets.status);
        match result {
            Ok(listing) => show(&widgets, &handles, &listing, &shown),
            Err(message) => failed(&widgets, &format!("Couldn’t list this folder. {message}")),
        }
    });
}

/// Says why nothing is listed, with the dialog back to the height of an
/// address and the address ready to be corrected.
fn failed(widgets: &Widgets, reason: &str) {
    widgets.problem.set_text(reason);
    widgets.problem.set_visible(true);
    widgets.dialog.set_content_height(ADDRESS_HEIGHT);
    widgets.address.grab_focus();
}

/// The listed folder, the folder above it and the folders inside it take
/// more room than the address alone, so the dialog grows to fit them.
fn show(widgets: &Widgets, handles: &Handles, listing: &ServerFolderList, shown: &str) {
    // Only UTF-8 folder names are listed and an address is typed, so this
    // is not reached; an address row cannot show anything else, though.
    let Ok(address) = String::from_utf8(listing.root.clone()) else {
        failed(
            widgets,
            "Couldn’t list this folder. The server named it with characters an address cannot hold.",
        );
        return;
    };
    // The address follows the listing, unless another one was typed
    // while the server answered.
    if widgets.address.text().trim() == shown {
        widgets.address.set_text(&address);
    }
    *handles.listed.borrow_mut() = Some(listing.root.clone());
    widgets
        .use_folder
        .set_sensitive(handles.names_listed(&widgets.address.text()));

    let rows = list();
    let here = row(&folder(&listing.root), &path(&listing.root));
    here.set_subtitle_selectable(true);
    here.add_prefix(&gtk::Image::from_icon_name("folder-remote-symbolic"));
    rows.append(&here);
    let above = listing
        .parent
        .as_ref()
        .map(|parent| opens(&rows, handles, parent, "Enclosing folder", "go-up-symbolic"));
    let mut inside = Vec::new();
    for child in &listing.folders {
        inside.push(opens(
            &rows,
            handles,
            &child.root,
            &path(child.name.as_bytes()),
            "folder-symbolic",
        ));
    }
    widgets.status.append(&rows);
    if listing.folders.is_empty() {
        widgets.status.append(&label("No folders inside this one."));
    }
    widgets.dialog.set_content_height(LISTING_HEIGHT);
    // Keyboard and screen-reader users land on the first row that opens
    // a folder, or on the action when the listing leaves nothing to open.
    match above.or_else(|| inside.first().cloned()) {
        Some(first) => {
            first.grab_focus();
        }
        None => {
            widgets.use_folder.grab_focus();
        }
    }
}

/// A row that opens `root` when activated by pointer, Enter or a tap.
fn opens(
    rows: &gtk::ListBox,
    handles: &Handles,
    root: &[u8],
    title: &str,
    icon: &str,
) -> adw::ActionRow {
    let entry = adw::ActionRow::new();
    entry.set_use_markup(false);
    entry.set_title(title);
    entry.add_prefix(&gtk::Image::from_icon_name(icon));
    entry.set_activatable(true);
    let root = root.to_vec();
    let handles = handles.clone();
    entry.connect_activated(glib::clone!(
        #[strong]
        handles,
        move |_| request(&handles, root.clone())
    ));
    rows.append(&entry);
    entry
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_starts_from_a_server_address_already_in_the_row() {
        assert_eq!(
            starting_address("sftp://alice@nas/~/Photos"),
            "sftp://alice@nas/~/Photos"
        );
        // A local folder is not a server address; nothing replaces it.
        assert_eq!(starting_address("/home/alice/Photos"), "");
        assert_eq!(starting_address(""), "");
        assert_eq!(starting_address("SFTP://alice@nas/"), "");
    }

    #[test]
    fn an_address_needs_a_server_and_the_sftp_scheme() {
        for address in [
            "",
            "  ",
            "sftp://",
            "sftp://   ",
            "sftp:///srv/photos",
            "sftp://alice@/srv/photos",
            "sftp://alice@",
            "/home/alice",
            "alice@nas",
        ] {
            assert!(address_problem(address).is_some(), "{address:?}");
        }
        for address in [
            "sftp://alice@nas/",
            "sftp://nas.local",
            "sftp://alice@nas.local:2222/~/Photos",
            " sftp://[2001:db8::1]/srv ",
            "sftp://alice@[2001:db8::1]:2222",
        ] {
            assert!(address_problem(address).is_none(), "{address:?}");
        }
    }

    #[test]
    fn an_address_without_a_path_names_the_top_folder() {
        assert_eq!(root(" sftp://alice@nas.local "), b"sftp://alice@nas.local/");
        assert_eq!(
            root("sftp://alice@nas.local:2222/~/Photos"),
            b"sftp://alice@nas.local:2222/~/Photos"
        );
        assert_eq!(root("sftp://alice@nas.local/"), b"sftp://alice@nas.local/");
    }

    #[test]
    fn the_server_and_the_folder_are_read_from_a_root() {
        assert_eq!(
            server(b"sftp://alice@nas.local/home/alice"),
            "alice@nas.local"
        );
        assert_eq!(server(b"sftp://nas.local:2222/"), "nas.local:2222");
        assert_eq!(folder(b"sftp://alice@nas.local/home/alice"), "alice");
        assert_eq!(folder(b"sftp://alice@nas.local/"), "/");
        assert_eq!(folder(b"sftp://alice@nas.local/home/alice/"), "alice");
        // Names are shown escaped, as paths are everywhere else.
        assert_eq!(folder("sftp://nas.local/home/a\nb".as_bytes()), "a\\nb");
        assert_eq!(folder(b"sftp://nas.local/home/\xff"), "\\xff");
    }
}
