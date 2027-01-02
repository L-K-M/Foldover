use super::{SOCKET, Window, call, widgets::*};
use adw::prelude::*;
use foldover_client::{
    self as agent, ArchiveRestored, HistoryOutcome, HistoryTrigger, PairConfig, PairId, Side,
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

fn items(count: u64) -> String {
    if count == 1 {
        "1 item".into()
    } else {
        format!("{count} items")
    }
}

fn restore_all_report(result: &ArchiveRestored) -> (String, String) {
    let put_back = result.restored + result.beside;
    let mut report = format!("{} put back.", items(put_back));
    if result.beside > 0 {
        report.push_str(&format!(
            " {} went beside newer files.",
            items(result.beside)
        ));
    }
    if result.failure_count == 0 {
        return ("Archive restore finished".into(), report);
    }
    report.push_str(&format!(
        " {} could not be put back and remain archived.",
        items(result.failure_count)
    ));
    let shown = result.failures.len().min(3);
    for failure in result.failures.iter().take(shown) {
        report.push_str(&format!("\n{}: {}", path(&failure.path), failure.message));
    }
    if result.failure_count > shown as u64 {
        report.push_str(&format!(
            "\n…and {} more.",
            result.failure_count - shown as u64
        ));
    }
    ("Some items remain archived".into(), report)
}

pub(super) fn archive(ui: &Rc<Window>, pair: &PairConfig) {
    let (_, body) = dialog(ui, "Archive");
    body.append(&label(
        "Items a sync replaced or removed stay in the folder’s own archive for 30 days. Putting one back returns it to its original path, or beside a newer file with “(restored)” in its name. The archive is short-term recovery, not a separate backup.",
    ));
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
        let (dialog, body) = dialog(ui, &format!("{name} archive"));
        let parent = dialog.downgrade();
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
                    let browse_name = run.name.clone();
                    let browse = button("View files", &ui, move |ui| self.items(ui, &browse_name));
                    entry.add_suffix(&browse);
                    entry.set_activatable_widget(Some(&browse));
                    let run_name = run.name.clone();
                    let parent = parent.clone();
                    let restore_all = button("Put back all", &ui, move |ui| {
                        let Some(dialog) = parent.upgrade() else {
                            return;
                        };
                        let run_name = run_name.clone();
                        glib::spawn_future_local(glib::clone!(
                            #[strong]
                            ui,
                            async move {
                                let folder = match self.side {
                                    Side::Left => "Folder A",
                                    Side::Right => "Folder B",
                                };
                                let message = format!(
                                    "Put back everything this sync archived in {folder}? Nothing is replaced: items whose place is taken go beside it with “(restored)” in their name. The next sync copies them to the other folder."
                                );
                                if !confirm(
                                    &dialog,
                                    "Put back this archive?",
                                    &message,
                                    "Put back all",
                                    adw::ResponseAppearance::Suggested,
                                )
                                .await
                                {
                                    return;
                                }
                                dialog.set_can_close(false);
                                dialog.set_sensitive(false);
                                let result = call(async move {
                                    agent::put_back_all(
                                        &SOCKET,
                                        self.id,
                                        self.revision,
                                        self.side,
                                        &run_name,
                                    )
                                    .await
                                })
                                .await;
                                dialog.set_sensitive(true);
                                dialog.set_can_close(true);
                                match result {
                                    Ok(restored) => {
                                        dialog.close();
                                        let (title, report) = restore_all_report(&restored);
                                        let alert = adw::AlertDialog::new(
                                            Some(title.as_str()),
                                            Some(report.as_str()),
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
                    entry.add_suffix(&restore_all);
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
                    let entry_weak = entry.downgrade();
                    let rows_weak = rows.downgrade();
                    let restore = button("Put back", &ui, move |ui| {
                        let Some(dialog) = parent.upgrade() else {
                            return;
                        };
                        let run = run.clone();
                        let bytes = item.path.clone();
                        let entry_weak = entry_weak.clone();
                        let rows_weak = rows_weak.clone();
                        glib::spawn_future_local(glib::clone!(
                            #[strong]
                            ui,
                            async move {
                                if !confirm(
                                    &dialog,
                                    "Put this item back?",
                                    &format!(
                                        "{}\n\nThe next sync copies it to the other folder.",
                                        path(&bytes)
                                    ),
                                    "Put back",
                                    adw::ResponseAppearance::Suggested,
                                )
                                .await
                                {
                                    return;
                                }
                                dialog.set_can_close(false);
                                dialog.set_sensitive(false);
                                let request = bytes.clone();
                                let result = call(async move {
                                    agent::put_back(
                                        &SOCKET,
                                        self.id,
                                        self.revision,
                                        self.side,
                                        &run,
                                        &request,
                                    )
                                    .await
                                })
                                .await;
                                dialog.set_sensitive(true);
                                dialog.set_can_close(true);
                                match result {
                                    Ok(placed) => {
                                        if let (Some(rows), Some(entry)) =
                                            (rows_weak.upgrade(), entry_weak.upgrade())
                                        {
                                            rows.remove(&entry);
                                        }
                                        let beside = placed != bytes;
                                        let title = if beside {
                                            "Item put back beside a newer file"
                                        } else {
                                            "Item put back"
                                        };
                                        let report = format!(
                                            "{}\n\nThe next sync copies it to the other folder.",
                                            path(&placed)
                                        );
                                        let alert = adw::AlertDialog::new(
                                            Some(title),
                                            Some(report.as_str()),
                                        );
                                        alert.add_response("close", "Close");
                                        alert.present(Some(&dialog));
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
    use super::{items, restore_all_report};
    use foldover_client::{ArchiveRestored, SyncFailure};

    #[test]
    fn restore_all_report_counts_original_and_beside_places() {
        let report = restore_all_report(&ArchiveRestored {
            restored: 2,
            beside: 1,
            failures: Vec::new(),
            failure_count: 0,
        });
        assert_eq!(report.0, "Archive restore finished");
        assert_eq!(
            report.1,
            "3 items put back. 1 item went beside newer files."
        );
    }

    #[test]
    fn restore_all_report_keeps_failures_visible() {
        let report = restore_all_report(&ArchiveRestored {
            restored: 0,
            beside: 0,
            failures: vec![
                SyncFailure {
                    path: b"docs/a".to_vec(),
                    message: "Permission denied".into(),
                },
                SyncFailure {
                    path: b"docs/b".to_vec(),
                    message: "Missing archive".into(),
                },
            ],
            failure_count: 4,
        });
        assert_eq!(report.0, "Some items remain archived");
        assert!(report.1.contains("4 items could not be put back"));
        assert!(report.1.contains("docs/a: Permission denied"));
        assert!(report.1.contains("and 2 more"));
    }

    #[test]
    fn item_count_uses_the_singular_for_one() {
        assert_eq!(items(1), "1 item");
        assert_eq!(items(2), "2 items");
    }
}
