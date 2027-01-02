use super::{SOCKET, Window, call, widgets::*};
use adw::prelude::*;
use foldover_client::{
    self as agent, HistoryOutcome, HistoryRecord, HistoryTrigger, PairConfig, PairId, PairSide,
    Side, SideCounts, SyncStatus,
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

/// The folders whose archive holds files of a run, left then right: none
/// when it archived nothing. A folder that keeps no archive is never one.
pub(super) fn archived_folders(
    unrecorded: Option<Side>,
    counts: Option<SideCounts>,
    moved_there: u64,
) -> Vec<Side> {
    let keeps_archive = |side: Side| unrecorded != Some(side);
    match counts {
        Some(counts) => [Side::Left, Side::Right]
            .into_iter()
            .filter(|side| keeps_archive(*side) && on(counts, *side) > 0)
            .collect(),
        // An older agent recorded no counts: its totals know only files
        // a sync removed or recovered, or an undo archived.
        None if moved_there > 0 => [Side::Left, Side::Right]
            .into_iter()
            .filter(|side| keeps_archive(*side))
            .collect(),
        None => Vec::new(),
    }
}

fn on(counts: SideCounts, side: Side) -> u64 {
    match side {
        Side::Left => counts.left,
        Side::Right => counts.right,
    }
}

/// The run and folders behind a result's **View archived files**, when the
/// run left files in an archive.
pub(super) fn archived_result(
    status: &SyncStatus,
    unrecorded: Option<Side>,
) -> Option<(String, Vec<Side>)> {
    let (run, counts) = match status {
        SyncStatus::Finished { result } => (&result.archive, result.archived_in),
        SyncStatus::Undone { result } => (&result.archive, result.archived_in),
        _ => return None,
    };
    let folders = archived_folders(unrecorded, Some(counts), 0);
    (!folders.is_empty()).then(|| (run.clone(), folders))
}

/// Files a history row's totals say went to an archive. An undo's
/// `recovered` names files it took out.
fn moved_there(run: &HistoryRecord) -> u64 {
    match run.trigger {
        HistoryTrigger::Undo => run.archived,
        HistoryTrigger::Manual | HistoryTrigger::Scheduled => run.archived + run.recovered,
    }
}

/// Archived files a history row shows: what the agent counted, which
/// includes earlier versions the run replaced, or what an older agent's
/// totals know.
fn archived_shown(run: &HistoryRecord) -> u64 {
    run.archived_in
        .map_or(run.archived, |counts| counts.left + counts.right)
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
                    archived_shown(&run),
                    run.recovered,
                    run.conflicts,
                    run.failures
                );
                let folders = archived_folders(
                    pair.draft().unrecorded(),
                    run.archived_in,
                    moved_there(&run),
                );
                let archived = run.archive.clone().filter(|_| !folders.is_empty());
                if let Some(message) = run.message {
                    details.push('\n');
                    details.push_str(&message);
                }
                let entry = row(&date(run.started_ms), &details);
                if let Some(name) = archived {
                    let pair = pair.clone();
                    let view = button("Archived files", &ui, move |ui| {
                        open_run(ui, &pair, &name, &folders)
                    });
                    entry.add_suffix(&view);
                    entry.set_activatable_widget(Some(&view));
                }
                rows.append(&entry);
            }
            body.append(&rows);
        }
    ));
}

/// Open the files one run archived, from its result or its history row.
/// `folders` are the ones that hold files of the run; ask only when both
/// do.
pub(super) fn open_run(ui: &Rc<Window>, pair: &PairConfig, run: &str, folders: &[Side]) {
    let (sheet, body) = dialog(ui, "Archived files");
    body.append(&gtk::Spinner::builder().spinning(true).build());
    let pair = pair.clone();
    let run = run.to_owned();
    let folders = folders.to_vec();
    glib::spawn_future_local(glib::clone!(
        #[strong]
        ui,
        async move {
            let found = call(locate(pair.clone(), run.clone(), folders)).await;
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
async fn locate(
    pair: PairConfig,
    run: String,
    folders: Vec<Side>,
) -> Result<Vec<Archive>, agent::Error> {
    let mut found = Vec::new();
    for folder in folders {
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
    use super::{archived_folders, archived_in, archived_result, archived_shown, moved_there};
    use foldover_client::SideCounts;
    use foldover_client::{
        HistoryOutcome, HistoryRecord, HistoryTrigger, Side, SyncResult, SyncStatus,
    };

    fn result(left: u64, right: u64) -> SyncStatus {
        SyncStatus::Finished {
            result: SyncResult {
                cancelled: false,
                copied: 1,
                moved: 0,
                updated: 0,
                archived: 0,
                recovered: 0,
                archived_in: SideCounts { left, right },
                conflicts: 0,
                failures: Vec::new(),
                failure_count: 0,
                archive: "run".into(),
            },
        }
    }

    #[test]
    fn a_result_links_to_the_folders_that_hold_its_files() {
        assert_eq!(
            archived_result(&result(0, 1), None),
            Some(("run".into(), vec![Side::Right]))
        );
        assert_eq!(archived_result(&result(0, 0), None), None);
        assert_eq!(archived_result(&SyncStatus::Idle, None), None);
    }

    fn counts(left: u64, right: u64) -> Option<SideCounts> {
        Some(SideCounts { left, right })
    }

    #[test]
    fn the_counts_name_each_folder_that_holds_files_of_the_run() {
        // Earlier versions a run replaced count, although none was removed.
        assert_eq!(archived_folders(None, counts(0, 2), 0), [Side::Right]);
        assert_eq!(archived_folders(None, counts(3, 0), 0), [Side::Left]);
        assert_eq!(
            archived_folders(None, counts(1, 1), 0),
            [Side::Left, Side::Right]
        );
        assert!(archived_folders(None, counts(0, 0), 5).is_empty());
        // A folder that keeps no archive holds nothing to show.
        assert!(archived_folders(Some(Side::Right), counts(0, 2), 0).is_empty());
    }

    #[test]
    fn a_run_an_older_agent_recorded_is_searched_by_its_totals() {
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
            archived_in: None,
            conflicts: 0,
            failures: 0,
            archive: Some("2027-01-02T10-58-35.551Z_x".into()),
            message: None,
        };
        // Its totals know files a sync removed or recovered.
        let both = [Side::Left, Side::Right];
        let sync = record(HistoryTrigger::Manual, 1, 0);
        assert_eq!(
            archived_folders(None, sync.archived_in, moved_there(&sync)),
            both
        );
        let recovered = record(HistoryTrigger::Scheduled, 0, 1);
        assert_eq!(
            archived_folders(None, recovered.archived_in, moved_there(&recovered)),
            both
        );
        let nothing = record(HistoryTrigger::Manual, 0, 0);
        assert_eq!(
            archived_folders(None, nothing.archived_in, moved_there(&nothing)),
            []
        );
        // An undo's recovered files are back in the folder, not in its archive.
        let undone = record(HistoryTrigger::Undo, 0, 3);
        assert_eq!(
            archived_folders(None, undone.archived_in, moved_there(&undone)),
            []
        );
        assert_eq!(archived_shown(&record(HistoryTrigger::Undo, 2, 3)), 2);
    }

    #[test]
    fn a_row_shows_what_the_agent_counted() {
        let mut run = HistoryRecord {
            started_ms: 0,
            finished_ms: 0,
            trigger: HistoryTrigger::Manual,
            outcome: HistoryOutcome::Completed,
            copied: 2,
            moved: 0,
            updated: 0,
            archived: 0,
            recovered: 0,
            archived_in: counts(1, 1),
            conflicts: 0,
            failures: 0,
            archive: Some("2027-01-02T10-58-35.551Z_x".into()),
            message: None,
        };
        assert_eq!(archived_shown(&run), 2);
        run.archived_in = None;
        assert_eq!(archived_shown(&run), 0);
    }

    #[test]
    fn archived_files_are_shown_with_their_folder() {
        assert_eq!(archived_in(Side::Left), "Archived files in folder A");
        assert_eq!(archived_in(Side::Right), "Archived files in folder B");
    }
}
