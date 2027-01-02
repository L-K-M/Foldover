use super::{SOCKET, Window, call, widgets::*};
use adw::prelude::*;
use foldover_client::{self as agent, HistoryOutcome, HistoryTrigger, PairConfig, PairId, Side};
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
        let all_dialog = dialog.clone();
        let all_run = run.clone();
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
        let restore_all = button("Restore all", ui, move |ui| {
            let dialog = all_dialog.clone();
            let run = all_run.clone();
            let archive = self;
            let ui = ui.clone();
            glib::spawn_future_local(async move {
                if !confirm(
                    &dialog,
                    "Restore all files?",
                    "Restore every file from this archive run. Items whose original path is taken are restored beside the newer file.",
                    "Restore all",
                    adw::ResponseAppearance::Suggested,
                )
                .await
                {
                    return;
                }
                dialog.set_can_close(false);
                dialog.set_sensitive(false);
                let result = call(async move {
                    agent::put_back_all(&SOCKET, archive.id, archive.revision, archive.side, &run)
                        .await
                })
                .await;
                dialog.set_sensitive(true);
                dialog.set_can_close(true);
                match result {
                    Ok(restored) => {
                        dialog.close();
                        let message = format!(
                            "{} restored · {} placed beside newer files · {} failed",
                            restored.restored, restored.beside, restored.failure_count
                        );
                        let alert = adw::AlertDialog::new(Some("Archive restored"), Some(&message));
                        alert.add_response("close", "Close");
                        alert.present(Some(&ui.win));
                        ui.refresh(None);
                    }
                    Err(e) => error(&dialog, &e),
                }
            });
        });
        let footer = horizontal();
        footer.set_halign(gtk::Align::End);
        footer.set_margin_top(4);
        footer.append(&restore_all);
        body.append(&footer);
    }
}
