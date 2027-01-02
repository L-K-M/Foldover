use super::{SOCKET, Window, call, widgets::*};
use adw::prelude::*;
use foldover_client::{self as agent, HistoryOutcome, HistoryTrigger, PairConfig, PairId, Side};
use gtk::glib;
use std::cell::Cell;
use std::rc::Rc;

/// Height of the archive and history dialogs, from a spinner or a couple
/// of rows to a full page. A short list leaves no empty space below it,
/// and a long one scrolls.
const SMALLEST_DIALOG: i32 = 180;
const LARGEST_DIALOG: i32 = 560;

fn date(millis: u64) -> String {
    glib::DateTime::from_unix_local((millis / 1000) as i64)
        .and_then(|d| d.format("%x %X"))
        .map(|s| s.to_string())
        .unwrap_or_else(|_| "Unknown time".into())
}

fn dialog(ui: &Window, title: &str) -> (adw::Dialog, gtk::Box) {
    let dialog = adw::Dialog::builder()
        .title(title)
        .content_width(520)
        .content_height(SMALLEST_DIALOG)
        .build();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    let body = column();
    let scrolled = scroll(&body);
    fit_to_rows(&dialog, &scrolled, &body);
    toolbar.set_content(Some(&scrolled));
    dialog.set_child(Some(&toolbar));
    dialog.present(Some(&ui.win));
    (dialog, body)
}

/// Set the dialog's height to its title bar and rows, no smaller than
/// `SMALLEST_DIALOG` and no taller than `LARGEST_DIALOG`, whenever a layout
/// moved them. libadwaita 1.5 cannot do that itself: a dialog that follows
/// its content shrinks to its narrowest row, and a width request that
/// outgrows a narrow window aborts the app.
fn fit_to_rows(dialog: &adw::Dialog, scrolled: &gtk::ScrolledWindow, body: &gtk::Box) {
    let pending = Rc::new(Cell::new(false));
    scrolled.vadjustment().connect_changed(glib::clone!(
        #[weak]
        dialog,
        #[weak]
        scrolled,
        #[weak]
        body,
        #[strong]
        pending,
        move |_: &gtk::Adjustment| {
            // Each layout that moved the rows changes the scroll range.
            if pending.replace(true) {
                return;
            }
            // Measuring inside that layout counts half-formed rows.
            glib::idle_add_local_once(glib::clone!(
                #[weak]
                dialog,
                #[weak]
                scrolled,
                #[weak]
                body,
                #[strong]
                pending,
                move || {
                    pending.set(false);
                    // Rows are still coming: keep the height until they are here.
                    if shows_spinner(body.upcast_ref()) {
                        return;
                    }
                    // `measure` takes and returns a size with the widget's
                    // margins on both sides; `width` leaves them out.
                    let full_width = body.width() + body.margin_start() + body.margin_end();
                    // What the dialog shows besides the rows: its title bar.
                    let frame = dialog
                        .child()
                        .map_or(0, |toolbar| toolbar.height() - scrolled.height());
                    if full_width > 0 && frame > 0 {
                        let (_, rows, _, _) = body.measure(gtk::Orientation::Vertical, full_width);
                        dialog.set_content_height(
                            (frame + rows).clamp(SMALLEST_DIALOG, LARGEST_DIALOG),
                        );
                    }
                }
            ));
        }
    ));
}

/// Whether `widget` or anything in it is a spinner.
fn shows_spinner(widget: &gtk::Widget) -> bool {
    if widget.is::<gtk::Spinner>() {
        return true;
    }
    let mut next = widget.first_child();
    while let Some(child) = next {
        if shows_spinner(&child) {
            return true;
        }
        next = child.next_sibling();
    }
    false
}

pub(super) fn show(ui: &Window, id: PairId) {
    let (_, body) = dialog(ui, "Sync history");
    body.append(&gtk::Spinner::builder().spinning(true).build());
    glib::spawn_future_local(async move {
        let result = call(async move { agent::history(&SOCKET, id).await }).await;
        clear(&body);
        let history = match result {
            Err(e) => return body.append(&label(&e)),
            Ok(history) if history.runs.is_empty() => return body.append(&label("No syncs yet.")),
            Ok(history) => history,
        };
        let rows = list();
        for run in history.runs {
            let trigger = match run.trigger {
                HistoryTrigger::Manual => "Manual sync",
                HistoryTrigger::Scheduled => "Scheduled sync",
                HistoryTrigger::Undo => "Undo",
            };
            let outcome = match run.outcome {
                HistoryOutcome::Completed => "Completed",
                HistoryOutcome::Cancelled => "Cancelled",
                HistoryOutcome::Failed => "Failed",
                HistoryOutcome::NeedsApproval => "Needs approval",
            };
            let mut details = format!(
                "{trigger} · {outcome}\n{} copied · {} moved · {} updated · {} archived · {} recovered · {} conflicts · {} failed",
                run.copied,
                run.moved,
                run.updated,
                run.archived,
                run.recovered,
                run.conflicts,
                run.failures
            );
            if let Some(message) = run.message {
                details.push('\n');
                details.push_str(&message);
            }
            rows.append(&row(&date(run.started_ms), &details));
        }
        body.append(&rows);
    });
}

#[derive(Clone, Copy)]
struct Archive {
    id: PairId,
    revision: u64,
    side: Side,
}

pub(super) fn archive(ui: &Rc<Window>, pair: &PairConfig) {
    let (_, body) = dialog(ui, "Archive");
    let folders = list();
    for (side, name, root) in [
        (Side::Left, "Folder A", pair.draft().left()),
        (Side::Right, "Folder B", pair.draft().right()),
    ] {
        if pair.draft().unrecorded() == Some(side) {
            continue;
        }
        let archive = Archive {
            id: pair.id(),
            revision: pair.revision(),
            side,
        };
        let folder = row(name, &path(root.as_bytes()));
        let browse = button("Browse", ui, move |ui| archive.runs(ui, name));
        folder.set_activatable_widget(Some(&browse));
        folder.add_suffix(&browse);
        folders.append(&folder);
    }
    body.append(&folders);
}

impl Archive {
    fn runs(self, ui: &Rc<Window>, name: &str) {
        let (_, body) = dialog(ui, &format!("{name} archive"));
        body.append(&gtk::Spinner::builder().spinning(true).build());
        glib::spawn_future_local(glib::clone!(
            #[strong]
            ui,
            async move {
                let result = call(async move {
                    agent::archive_runs(&SOCKET, self.id, self.revision, self.side).await
                })
                .await;
                clear(&body);
                let archive = match result {
                    Err(e) => return body.append(&label(&e)),
                    Ok(archive) if archive.runs.is_empty() => {
                        return body.append(&label("No archived files in this folder."));
                    }
                    Ok(archive) => archive,
                };
                if archive.more {
                    body.append(&label("Showing the most recent archives."));
                }
                let rows = list();
                for run in archive.runs {
                    let entry = row(&date(run.started_ms), "");
                    entry.set_tooltip_text(Some(&run.name));
                    let browse = button("View files", &ui, move |ui| self.items(ui, &run.name));
                    entry.add_suffix(&browse);
                    entry.set_activatable_widget(Some(&browse));
                    rows.append(&entry);
                }
                body.append(&rows);
            }
        ));
    }

    fn items(self, ui: &Rc<Window>, run: &str) {
        let (dialog, body) = dialog(ui, "Archived files");
        body.append(&label(
            "If the original path is taken, Foldover restores the item beside the newer file.",
        ));
        let weak = Rc::downgrade(ui);
        let parent = dialog.downgrade();
        let run = run.to_owned();
        body.append(&pages(move |after| {
            let run = run.clone();
            let name = run.clone();
            let weak = weak.clone();
            let parent = parent.clone();
            async move {
                let page = call(async move {
                    agent::archive_items(
                        &SOCKET,
                        self.id,
                        self.revision,
                        self.side,
                        &name,
                        after.as_deref(),
                    )
                    .await
                })
                .await?;
                let ui = weak.upgrade().ok_or("Window closed")?;
                let rows = list();
                let next = if page.more {
                    page.items.last().map(|i| i.path.clone())
                } else {
                    None
                };
                for item in page.items {
                    let entry = row(&path(&item.path), &size(item.size));
                    let run = run.clone();
                    let parent = parent.clone();
                    let restore = button("Put back", &ui, move |ui| {
                        let Some(dialog) = parent.upgrade() else {
                            return;
                        };
                        let run = run.clone();
                        let bytes = item.path.clone();
                        glib::spawn_future_local(glib::clone!(
                            #[strong]
                            ui,
                            async move {
                                if !confirm(
                                    &dialog,
                                    "Put this item back?",
                                    &path(&bytes),
                                    "Put back",
                                    adw::ResponseAppearance::Suggested,
                                )
                                .await
                                {
                                    return;
                                }
                                dialog.set_can_close(false);
                                dialog.set_sensitive(false);
                                let result = call(async move {
                                    agent::put_back(
                                        &SOCKET,
                                        self.id,
                                        self.revision,
                                        self.side,
                                        &run,
                                        &bytes,
                                    )
                                    .await
                                })
                                .await;
                                dialog.set_sensitive(true);
                                dialog.set_can_close(true);
                                match result {
                                    Ok(placed) => {
                                        dialog.close();
                                        let alert = adw::AlertDialog::new(
                                            Some("Item restored"),
                                            Some(&path(&placed)),
                                        );
                                        alert.add_response("close", "Close");
                                        alert.present(Some(&ui.win));
                                        ui.refresh(None);
                                    }
                                    Err(e) => error(&dialog, &e),
                                }
                            }
                        ));
                    });
                    entry.add_suffix(&restore);
                    rows.append(&entry);
                }
                Ok(Page { rows, next })
            }
        }));
    }
}
