use super::{SOCKET, Window, call, widgets::*};
use adw::prelude::*;
use foldover_client::{
    self as agent, HistoryOutcome, HistoryRecord, HistoryTrigger, PairConfig, PairId, PairSide,
    Side,
};
use gtk::glib;
use std::rc::Rc;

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
        .content_height(560)
        .build();
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    let body = column();
    toolbar.set_content(Some(&scroll(&body)));
    dialog.set_child(Some(&toolbar));
    dialog.present(Some(&ui.win));
    (dialog, body)
}

/// Whether a sync left files in an archive: the ones it removed or
/// recovered. Files it replaced are archived too, but nothing counts them.
pub(super) fn has_archived_files(archived: u64, recovered: u64) -> bool {
    archived > 0 || recovered > 0
}

/// Whether a history row should link to its run's archive. A sync's
/// `archived` and `recovered` counts name files it moved there. An undo's
/// `recovered` names files it took out, so only its `archived` count does.
fn history_has_archived_files(run: &HistoryRecord) -> bool {
    match run.trigger {
        HistoryTrigger::Undo => run.archived > 0,
        HistoryTrigger::Manual | HistoryTrigger::Scheduled => {
            has_archived_files(run.archived, run.recovered)
        }
    }
}

pub(super) fn show(ui: &Rc<Window>, pair: &PairConfig) {
    let (_, body) = dialog(ui, "Sync history");
    let id = pair.id();
    let pair = pair.clone();
    body.append(&gtk::Spinner::builder().spinning(true).build());
    glib::spawn_future_local(glib::clone!(
        #[strong]
        ui,
        async move {
            let result = call(async move { agent::history(&SOCKET, id).await }).await;
            clear(&body);
            let history = match result {
                Err(e) => return body.append(&label(&e)),
                Ok(history) if history.runs.is_empty() => {
                    return body.append(&label("No syncs yet."));
                }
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
                let archived = run
                    .archive
                    .clone()
                    .filter(|_| history_has_archived_files(&run));
                if let Some(message) = run.message {
                    details.push('\n');
                    details.push_str(&message);
                }
                let entry = row(&date(run.started_ms), &details);
                if let Some(name) = archived {
                    let pair = pair.clone();
                    let view = button("Archived files", &ui, move |ui| open_run(ui, &pair, &name));
                    entry.add_suffix(&view);
                    entry.set_activatable_widget(Some(&view));
                }
                rows.append(&entry);
            }
            body.append(&rows);
        }
    ));
}

/// Open the files one run archived, from its result or its history row. A
/// run archives in the folder that held what it replaced or removed, so
/// look in each folder and ask only when both have some.
pub(super) fn open_run(ui: &Rc<Window>, pair: &PairConfig, run: &str) {
    let (sheet, body) = dialog(ui, "Archived files");
    body.append(&gtk::Spinner::builder().spinning(true).build());
    let pair = pair.clone();
    let run = run.to_owned();
    glib::spawn_future_local(glib::clone!(
        #[strong]
        ui,
        async move {
            let found = call(locate(pair.clone(), run.clone())).await;
            clear(&body);
            let found = match found {
                Err(message) => return body.append(&label(&message)),
                Ok(found) => found,
            };
            let [only] = found.as_slice() else {
                if found.is_empty() {
                    body.append(&label(
                        "No archived files are left from this run. Foldover keeps archives for 30 days.",
                    ));
                } else {
                    body.append(&folder_rows(&ui, &pair, &found, &run));
                }
                return;
            };
            sheet.set_title(&archived_in(only.side));
            only.fill(&ui, &sheet, &body, &run);
        }
    ));
}

fn archived_in(folder: Side) -> String {
    format!("Archived files in folder {}", side(PairSide::from(folder)))
}

/// The folders whose archive holds `run`.
async fn locate(pair: PairConfig, run: String) -> Result<Vec<Archive>, agent::Error> {
    let mut found = Vec::new();
    for folder in [Side::Left, Side::Right] {
        if pair.draft().unrecorded() == Some(folder) {
            continue;
        }
        let archive = Archive {
            id: pair.id(),
            revision: pair.revision(),
            side: folder,
        };
        let listed =
            agent::archive_runs(&SOCKET, archive.id, archive.revision, archive.side).await?;
        if listed.runs.iter().any(|entry| entry.name == run) {
            found.push(archive);
        } else if listed.more
            && agent::archive_items(
                &SOCKET,
                archive.id,
                archive.revision,
                archive.side,
                &run,
                None,
            )
            .await
            .is_ok_and(|page| !page.items.is_empty())
        {
            // Older than the first thousand runs listed.
            found.push(archive);
        }
    }
    Ok(found)
}

/// One row per folder with files from the run.
fn folder_rows(ui: &Rc<Window>, pair: &PairConfig, found: &[Archive], run: &str) -> gtk::ListBox {
    let rows = list();
    let run = run.to_owned();
    for archive in found.iter().copied() {
        let root = if archive.side == Side::Left {
            pair.draft().left()
        } else {
            pair.draft().right()
        };
        let folder = row(&archived_in(archive.side), &path(root.as_bytes()));
        let run = run.clone();
        let view = button("View files", ui, move |ui| archive.items(ui, &run));
        folder.set_activatable_widget(Some(&view));
        folder.add_suffix(&view);
        rows.append(&folder);
    }
    rows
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
        self.fill(ui, &dialog, &body, run);
    }

    /// The run's archived files on this side, a page at a time, each with
    /// its Put back button.
    fn fill(self, ui: &Rc<Window>, dialog: &adw::Dialog, body: &gtk::Box, run: &str) {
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

#[cfg(test)]
mod tests {
    use super::{archived_in, has_archived_files, history_has_archived_files};
    use foldover_client::Side;
    use foldover_client::{HistoryOutcome, HistoryRecord, HistoryTrigger};

    #[test]
    fn only_runs_that_archived_or_recovered_link_to_their_files() {
        assert!(has_archived_files(1, 0));
        assert!(has_archived_files(0, 1));
        assert!(!has_archived_files(0, 0));
    }

    #[test]
    fn only_history_rows_whose_archive_hold_files_link_to_it() {
        let record = |trigger, archived, recovered| HistoryRecord {
            started_ms: 0,
            finished_ms: 0,
            trigger,
            outcome: HistoryOutcome::Completed,
            copied: 0,
            moved: 0,
            updated: 0,
            archived,
            recovered,
            conflicts: 0,
            failures: 0,
            archive: Some("2027-01-02T10-58-35.551Z_x".into()),
            message: None,
        };
        // A sync that removed or recovered files left them in its archive.
        assert!(history_has_archived_files(&record(
            HistoryTrigger::Manual,
            1,
            0
        )));
        assert!(history_has_archived_files(&record(
            HistoryTrigger::Scheduled,
            0,
            1
        )));
        assert!(!history_has_archived_files(&record(
            HistoryTrigger::Manual,
            0,
            0
        )));
        // An undo's recovered files are back in the folder, not in its archive.
        assert!(!history_has_archived_files(&record(
            HistoryTrigger::Undo,
            0,
            3
        )));
        assert!(history_has_archived_files(&record(
            HistoryTrigger::Undo,
            2,
            3
        )));
    }

    #[test]
    fn archived_files_are_shown_with_their_folder() {
        assert_eq!(archived_in(Side::Left), "Archived files in folder A");
        assert_eq!(archived_in(Side::Right), "Archived files in folder B");
    }
}
