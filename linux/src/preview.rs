use super::{SOCKET, Snapshot, Window, call, editor, history, widgets::*};
use adw::{
    ResponseAppearance::{Destructive, Suggested},
    prelude::*,
};
use foldover_client::{
    self as agent, Automation, PairConfig, PairId, PairSide, PairState, ReviewToken, Schedule,
    Side, SyncAction, SyncConflict, SyncFailure, SyncItem, SyncJob, SyncMode, SyncPreview,
    SyncStatus, Weekday, Weekdays,
};
use gtk::glib;
use std::rc::Rc;

#[derive(Clone, Copy)]
struct Review {
    id: PairId,
    token: ReviewToken,
    left: u64,
    right: u64,
}

impl Review {
    fn new(pair: &PairConfig, plan: &SyncPreview) -> Option<Self> {
        if plan.pair_revision != pair.revision() {
            return None;
        }
        Some(Self {
            id: pair.id(),
            token: plan.review_token.parse().ok()?,
            left: plan.left.deletions,
            right: plan.right.deletions,
        })
    }

    async fn run(self) -> Result<(), String> {
        call(async move {
            agent::start_run(&SOCKET, self.id, self.left, self.right, Some(self.token)).await
        })
        .await
        .map(|_| ())
    }
}

impl Window {
    pub(super) fn show_pair(self: &Rc<Self>, state: &Snapshot) {
        clear(&self.tools);
        clear(&self.actions);
        self.detail.set_reveal_bottom_bars(false);
        self.banner.set_revealed(false);
        let Some(pair) = state
            .pairs
            .iter()
            .find(|p| Some(p.config.id()) == state.active)
        else {
            self.title.set_title("Foldover");
            self.title.set_subtitle("");
            let page = adw::StatusPage::builder()
                .title("Choose two folders")
                .description("Set up a pair to see what will change before you sync.")
                .icon_name("folder-symbolic")
                .build();
            let add = primary(button("New pair", self, |ui| editor::edit(ui, None)));
            add.add_css_class("pill");
            add.set_halign(gtk::Align::Center);
            page.set_child(Some(&add));
            self.detail.set_content(Some(&page));
            return;
        };
        let draft = pair.config.draft();
        let id = pair.config.id();
        self.title.set_title(draft.name());
        self.title.set_subtitle(mode(draft.mode()));
        let working = matches!(state.status, SyncStatus::Working { .. });
        self.pair_menu(pair, &state.status);
        let body = column();
        let roots = list();
        let names = match draft.mode() {
            SyncMode::Sync => ["Folder A", "Folder B"],
            SyncMode::Backup { source: Side::Left } | SyncMode::Mirror { source: Side::Left } => {
                ["Source · A", "Destination · B"]
            }
            _ => ["Destination · A", "Source · B"],
        };
        // When it syncs on its own is the first thing to know about a pair,
        // and nothing else on the page says it.
        body.append(&label(&schedule(draft.options().schedule())));
        for (name, root) in names.into_iter().zip([draft.left(), draft.right()]) {
            let location = path(root.as_bytes());
            let item = row(name, &location);
            item.set_subtitle_selectable(true);
            let glyph = if location.starts_with("sftp://") {
                "folder-remote-symbolic"
            } else if location.starts_with("peer://") {
                "computer-symbolic"
            } else {
                "folder-symbolic"
            };
            let icon = gtk::Image::from_icon_name(glyph);
            icon.set_pixel_size(24);
            icon.add_css_class("accent");
            item.add_prefix(&icon);
            roots.append(&item);
        }
        body.append(&roots);
        if draft.unrecorded().is_some() {
            body.append(&label("Replacements in the backup are permanent. The destination keeps no archive and Undo is unavailable."));
        }
        if let Some(safe) = state.safe_mode {
            body.append(&label(&format!(
                "The agent stopped unexpectedly {} times. Syncing is suspended.",
                safe.unclean_stops
            )));
            body.append(&button("Leave safe mode", self, |ui| {
                ui.perform(async { call(agent::leave_safe_mode(&SOCKET)).await.map(|_| ()) });
            }));
        } else if state.paused || pair.automation == Automation::Paused {
            self.banner.set_title(if state.paused {
                "Automatic syncs paused for all pairs"
            } else {
                "Automatic syncs paused for this pair"
            });
            self.banner.set_revealed(true);
        }
        let actions = &self.actions;
        if !working && state.safe_mode.is_none() {
            let preview = button("Preview", self, move |ui| {
                ui.perform(async move {
                    call(async move { agent::start_preview(&SOCKET, id).await })
                        .await
                        .map(|_| ())
                });
            });
            preview.add_css_class("pill");
            preview.set_halign(gtk::Align::End);
            preview.set_hexpand(true);
            if !matches!(&state.status,
                SyncStatus::Previewed { preview } | SyncStatus::NeedsApproval { preview }
                    if Review::new(&pair.config, preview).is_some()
            ) {
                preview.add_css_class("suggested-action");
            }
            actions.append(&preview);
        }
        match &state.status {
            SyncStatus::Idle => body.append(&label(
                "Preview to compare the folders without changing files.",
            )),
            SyncStatus::Working {
                job,
                cancelling,
                progress,
                pair: context,
            } => {
                let action = match job {
                    SyncJob::Preview => "Comparing folders",
                    SyncJob::Run => "Syncing",
                    SyncJob::Undo => "Undoing sync",
                };
                let heading = if *cancelling { "Stopping…" } else { action };
                actions.append(&gtk::Spinner::builder().spinning(true).build());
                actions.append(&label(heading));
                let cancel = button("Cancel", self, move |ui| {
                    ui.perform(async move {
                        call(async move { agent::cancel_sync(&SOCKET, id).await })
                            .await
                            .map(|_| ())
                    });
                });
                cancel.set_sensitive(!cancelling);
                actions.append(&cancel);
                if context.revision != pair.config.revision() {
                    body.append(&label(&format!(
                        "This job is using the previous folders\nA  {}\nB  {}",
                        path(&context.left_root),
                        path(&context.right_root)
                    )));
                }
                if let Some(owner) = &progress.waiting_for {
                    body.append(&label(&format!("Waiting for {owner} to finish.")));
                } else if progress.changes > 0 {
                    let bar = gtk::ProgressBar::new();
                    bar.set_fraction((progress.applied as f64 / progress.changes as f64).min(1.));
                    body.append(&bar);
                    body.append(&label(&format!(
                        "{} of {} changes applied · {} of {} copied",
                        progress.applied,
                        progress.changes,
                        size(progress.copied),
                        size(progress.bytes)
                    )));
                } else {
                    body.append(&label(&format!(
                        "{} items found · {} checked",
                        progress.listed, progress.checked
                    )));
                }
            }
            SyncStatus::Previewed { preview } | SyncStatus::NeedsApproval { preview } => {
                if let Some(review) = Review::new(&pair.config, preview) {
                    if matches!(state.status, SyncStatus::NeedsApproval { .. }) {
                        body.append(&label(
                            "Sync stopped for approval. Review this plan before syncing.",
                        ));
                    }
                    let summary = summary(preview);
                    let unchanged = preview.counts == agent::SyncCounts::default()
                        && preview.failure_count == 0;
                    if unchanged {
                        let done = adw::StatusPage::builder()
                            .icon_name("emblem-ok-symbolic")
                            .title("No changes")
                            .description("Sync now records the current state of both folders.")
                            .build();
                        done.add_css_class("compact");
                        body.append(&done);
                    } else {
                        let total = label(&summary);
                        total.add_css_class("heading");
                        total.set_margin_top(8);
                        body.append(&total);
                    }
                    let counts = preview.counts;
                    if state.safe_mode.is_none() {
                        let mut message = format!("{}\n\n{summary}", draft.name());
                        if review.left > 0 || review.right > 0 {
                            message.push_str(&format!(
                                "\n\nRemove {} from folder A and {} from folder B.",
                                review.left, review.right
                            ));
                        }
                        if unchanged {
                            message.push_str("\n\nFoldover will record the current state of both folders. No files need to be copied or removed.");
                        } else if draft.unrecorded().is_some() {
                            message.push_str("\n\nReplaced backup files cannot be recovered.");
                        } else {
                            message.push_str("\n\nReplaced and removed files go to the archive.");
                        }
                        if counts.conflicts > 0 {
                            message.push_str(" Unresolved conflicts stay unchanged.");
                        }
                        let run = primary(button("Sync now", self, move |ui| {
                            let message = message.clone();
                            let win = ui.win.clone();
                            ui.perform(async move {
                                if confirm(
                                    &win,
                                    if unchanged {
                                        "Record this sync?"
                                    } else {
                                        "Sync these changes?"
                                    },
                                    &message,
                                    "Sync now",
                                    Suggested,
                                )
                                .await
                                {
                                    review.run().await?;
                                }
                                Ok(())
                            });
                        }));
                        run.add_css_class("pill");
                        actions.append(&run);
                    }
                    failures(&body, &preview.failures);
                    if !preview.items.is_empty() {
                        self.changes(&body, review, preview);
                    }
                } else {
                    body.append(&label(
                        "This preview is out of date. Preview again to review the current pair.",
                    ));
                }
            }
            SyncStatus::Finished { result } => {
                let outcome = if result.cancelled {
                    "Sync cancelled"
                } else if result.failure_count > 0 {
                    "Sync finished with errors"
                } else {
                    "Sync finished"
                };
                body.append(&label(&format!("{outcome}\n{} copied · {} moved · {} updated · {} archived · {} conflicts · {} failed",
                    result.copied, result.moved, result.updated, result.archived, result.conflicts, result.failure_count)));
                failures(&body, &result.failures);
            }
            SyncStatus::Undone { result } => {
                let outcome = if result.cancelled {
                    "Undo cancelled"
                } else {
                    "Undo finished"
                };
                body.append(&label(&format!("{outcome}\n{} restored · {} archived · {} restored beside newer files · {} left unchanged",
                    result.restored, result.removed, result.beside, result.not_undone_count)));
                failures(&body, &result.not_undone);
            }
            SyncStatus::Failed { message } => body.append(&label(message)),
            SyncStatus::Waiting { side: s } => body.append(&label(&format!(
                "Reconnect folder {} to continue.",
                side(*s)
            ))),
            SyncStatus::Interrupted { resumes, .. } => {
                body.append(&label(if *resumes {
                    "The interrupted sync will resume automatically."
                } else {
                    "Sync was interrupted. Preview again to continue."
                }));
                actions.append(&button("Cancel sync", self, move |ui| {
                    ui.perform(async move {
                        call(async move { agent::cancel_sync(&SOCKET, id).await })
                            .await
                            .map(|_| ())
                    });
                }));
            }
        }
        self.detail
            .set_reveal_bottom_bars(actions.first_child().is_some());
        self.detail.set_content(Some(&scroll(
            &adw::Clamp::builder().maximum_size(900).child(&body).build(),
        )));
    }

    fn pair_menu(self: &Rc<Self>, pair: &PairState, status: &SyncStatus) {
        let id = pair.config.id();
        let revision = pair.config.revision();
        let draft = pair.config.draft();
        let working = matches!(status, SyncStatus::Working { .. });
        let history = icon("document-open-recent-symbolic", "Sync history");
        history.connect_clicked(glib::clone!(
            #[weak(rename_to = ui)]
            self,
            move |_| history::show(&ui, id)
        ));
        self.tools.append(&history);
        let menu = gtk::MenuButton::builder()
            .icon_name("view-more-symbolic")
            .tooltip_text("Pair options")
            .build();
        let popover = gtk::Popover::new();
        let items = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let add = |b: gtk::Button| {
            b.add_css_class("flat");
            b.connect_clicked(glib::clone!(
                #[weak]
                popover,
                move |_| popover.popdown()
            ));
            items.append(&b);
        };
        let config = pair.config.clone();
        let edit = button("Edit pair", self, move |ui| {
            let draft = config.draft();
            if [draft.left(), draft.right()]
                .iter()
                .any(|root| std::str::from_utf8(root.as_bytes()).is_err())
            {
                error(
                    &ui.win,
                    "This pair has a non-UTF-8 folder name. Edit it with the command line to preserve the original path.",
                );
            } else {
                editor::edit(ui, Some(config.clone()));
            }
        });
        edit.set_sensitive(!working);
        add(edit);
        if draft.options().schedule() != Schedule::Manual || pair.automation == Automation::Paused {
            let paused = pair.automation == Automation::Paused;
            add(button(
                if paused {
                    "Resume schedule"
                } else {
                    "Pause schedule"
                },
                self,
                move |ui| {
                    ui.perform(async move {
                        call(async move {
                            if paused {
                                agent::resume_pair(&SOCKET, id).await
                            } else {
                                agent::pause_pair(&SOCKET, id).await
                            }
                        })
                        .await
                        .map(|_| ())
                    });
                },
            ));
        }
        let config = pair.config.clone();
        add(button("Browse archive", self, move |ui| {
            history::archive(ui, &config)
        }));
        if draft.unrecorded().is_none()
            && matches!(status, SyncStatus::Finished { result } if result.copied > 0 || result.archived > 0)
        {
            let name = draft.name().to_owned();
            let undo = button("Undo last sync", self, move |ui| {
                let message = format!(
                    "Undo the newest sync that changed files in {name}. Created files move to the archive. Replaced files are restored."
                );
                let win = ui.win.clone();
                ui.perform(async move {
                    if confirm(&win, "Undo last sync?", &message, "Undo sync", Destructive).await {
                        call(async move { agent::undo_sync(&SOCKET, id).await }).await?;
                    }
                    Ok(())
                });
            });
            undo.set_sensitive(!working);
            add(undo);
        }
        let name = draft.name().to_owned();
        let remove = button("Remove pair", self, move |ui| {
            let win = ui.win.clone();
            let message = format!(
                "Remove {name} and its sync history from Foldover. Both folders and their files stay in place."
            );
            ui.perform(async move {
                if confirm(&win, "Remove pair?", &message, "Remove pair", Destructive).await {
                    call(async move { agent::remove_pair(&SOCKET, id, revision).await }).await?;
                }
                Ok(())
            });
        });
        remove.set_sensitive(!working);
        remove.add_css_class("destructive-action");
        add(remove);
        popover.set_child(Some(&items));
        menu.set_popover(Some(&popover));
        self.tools.append(&menu);
    }

    fn changes(self: &Rc<Self>, body: &gtk::Box, review: Review, plan: &SyncPreview) {
        let counts = plan.counts;
        let total = counts.copies
            + counts.updates
            + counts.archives
            + counts.conflicts
            + counts.blocked
            + counts.kept
            + counts.moves;
        let choices = gtk::CheckButton::with_label("Only conflicts");
        if counts.conflicts > 0 && counts.conflicts < total {
            body.append(&choices);
        }
        let pane = gtk::Box::new(gtk::Orientation::Vertical, 0);
        body.append(&pane);
        let show = glib::clone!(
            #[weak(rename_to = ui)]
            self,
            #[weak]
            pane,
            move |filter| {
                clear(&pane);
                let weak = Rc::downgrade(&ui);
                pane.append(&pages(move |after| {
                    let weak = weak.clone();
                    async move {
                        let page = call(async move {
                            agent::sync_items(
                                &SOCKET,
                                review.id,
                                review.token,
                                after.as_deref(),
                                filter,
                            )
                            .await
                        })
                        .await?;
                        let ui = weak.upgrade().ok_or("Window closed")?;
                        let rows = list();
                        for item in &page.items {
                            ui.change(&rows, review, item);
                        }
                        let next = if page.more {
                            page.items.last().map(|i| i.path.clone())
                        } else {
                            None
                        };
                        Ok(Page { rows, next })
                    }
                }));
            }
        );
        show(None);
        choices
            .connect_toggled(move |b| show(b.is_active().then_some(agent::SyncItemKind::Conflict)));
    }

    fn change(self: &Rc<Self>, rows: &gtk::ListBox, review: Review, item: &SyncItem) {
        let title = path(&item.path);
        let entry = row(&title, &describe(item));
        entry.set_title_selectable(true);
        let (glyph, style) = match item.action {
            SyncAction::Copy { to: PairSide::Left } => ("go-previous-symbolic", "accent"),
            SyncAction::Copy {
                to: PairSide::Right,
            } => ("go-next-symbolic", "accent"),
            SyncAction::Archive { .. } => ("package-x-generic-symbolic", "warning"),
            SyncAction::Conflict { .. } => ("dialog-warning-symbolic", "warning"),
            SyncAction::Blocked => ("action-unavailable-symbolic", "error"),
            SyncAction::Move { .. } => ("go-jump-symbolic", "accent"),
            SyncAction::Update { .. } => ("document-edit-symbolic", "accent"),
            SyncAction::Keep => ("emblem-ok-symbolic", "dim-label"),
        };
        let image = gtk::Image::from_icon_name(glyph);
        image.add_css_class(style);
        entry.add_prefix(&image);
        let actions = choices(item.action);
        if !actions.is_empty() {
            let tip = format!("Options for {title}");
            let choose = button("Options", self, {
                let item = item.clone();
                move |ui| {
                    let dialog = adw::AlertDialog::new(Some(&title), Some(&describe(&item)));
                    dialog.add_response("cancel", "Cancel");
                    dialog.set_close_response("cancel");
                    dialog.set_default_response(Some("cancel"));
                    for (index, (name, _)) in actions.iter().enumerate() {
                        dialog.add_response(&index.to_string(), name);
                    }
                    let choices = actions.clone();
                    let bytes = item.path.clone();
                    let win = ui.win.clone();
                    ui.perform(async move {
                        let response = dialog.choose_future(Some(&win)).await;
                        let Ok(index) = response.parse::<usize>() else { return Ok(()) };
                        let choice = choices[index].1;
                        if choice == Choice::Both && !confirm(&win, "Keep both versions?",
                            "Save a copy of folder B’s version beside the file now. The next sync will keep folder A’s version at the original path.",
                            "Keep both", Suggested).await { return Ok(()); }
                        call(async move {
                            match choice {
                                Choice::Keep(side) => agent::resolve_conflict(&SOCKET, review.id, &bytes, side, review.token).await,
                                Choice::Both => agent::keep_both(&SOCKET, review.id, &bytes, review.token).await,
                                Choice::Skip => agent::skip_once(&SOCKET, review.id, &bytes, review.token).await,
                            }
                        }).await.map(|_| ())
                    });
                }
            });
            choose.set_tooltip_text(Some(&tip));
            choose.update_property(&[gtk::accessible::Property::Label(&tip)]);
            if matches!(item.action, SyncAction::Conflict { .. }) {
                choose.set_label("Resolve");
            } else {
                choose.set_icon_name("view-more-symbolic");
                choose.add_css_class("flat");
                choose.add_css_class("circular");
            }
            entry.add_suffix(&choose);
            entry.set_activatable_widget(Some(&choose));
        }
        rows.append(&entry);
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Choice {
    Keep(Side),
    Both,
    Skip,
}

fn choices(action: SyncAction) -> Vec<(&'static str, Choice)> {
    let mut options = Vec::new();
    match action {
        SyncAction::Conflict {
            conflict: SyncConflict::NameClash,
        }
        | SyncAction::Blocked
        | SyncAction::Keep
        | SyncAction::Move { .. } => return options,
        SyncAction::Conflict { conflict } => {
            if conflict != SyncConflict::TypeMismatch {
                options.push(("Keep A", Choice::Keep(Side::Left)));
                options.push(("Keep B", Choice::Keep(Side::Right)));
            }
            if conflict == SyncConflict::BothChanged {
                options.push(("Keep both", Choice::Both));
            }
        }
        SyncAction::Copy { to } | SyncAction::Update { to } | SyncAction::Archive { on: to } => {
            options.push((
                if to == PairSide::Left {
                    "Keep A"
                } else {
                    "Keep B"
                },
                Choice::Keep(to.into()),
            ));
        }
    }
    options.push(("Skip once", Choice::Skip));
    options
}

fn describe(item: &SyncItem) -> String {
    match item.action {
        SyncAction::Copy { to } => format!("Copy to {} · {}", side(to), size(item.bytes)),
        SyncAction::Update { to } => format!("Update metadata in {}", side(to)),
        SyncAction::Archive { on } => format!("Archive in {}", side(on)),
        SyncAction::Move { on } => format!(
            "Move in {} from {}",
            side(on),
            path(item.moved_from.as_deref().unwrap_or_default())
        ),
        SyncAction::Blocked => "Waiting for a conflict in a parent folder".into(),
        SyncAction::Keep => "Keep in backup".into(),
        SyncAction::Conflict { conflict } => match conflict {
            SyncConflict::BothChanged => "Conflict · Changed in both folders",
            SyncConflict::DeletedVersusEdited => {
                "Conflict · Deleted in one folder and edited in the other"
            }
            SyncConflict::MetadataOnly => "Conflict · Metadata changed in both folders",
            SyncConflict::NameClash => "Name conflict · Rename one of these files",
            SyncConflict::TypeMismatch => "Conflict · Different file types",
        }
        .into(),
    }
}

/// When a pair syncs on its own, in one sentence.
fn schedule(schedule: Schedule) -> String {
    const HOUR: u32 = 60;
    const DAY: u32 = 24 * HOUR;
    const WEEK: u32 = 7 * DAY;
    match schedule {
        Schedule::Manual => "Syncs only when you start it.".into(),
        Schedule::OnChange => "Syncs on its own when files change.".into(),
        Schedule::Every(interval) => {
            let minutes = interval.minutes();
            let every = match minutes {
                WEEK => "week".into(),
                DAY => "day".into(),
                HOUR => "hour".into(),
                minutes if minutes.is_multiple_of(HOUR) => format!("{} hours", minutes / HOUR),
                minutes => format!("{minutes} minutes"),
            };
            format!("Syncs on its own every {every}.")
        }
        Schedule::Daily(daily) => {
            let at = daily.at().minutes();
            format!(
                "Syncs on its own at {:02}:{:02} {}.",
                at / HOUR,
                at % HOUR,
                days(daily.days())
            )
        }
    }
}

/// The days a daily schedule covers, as a person would say them.
fn days(days: Weekdays) -> String {
    let names = |wanted: &[Weekday]| {
        wanted
            .iter()
            .filter(|day| days.contains(**day))
            .map(|day| match day {
                Weekday::Monday => "Monday",
                Weekday::Tuesday => "Tuesday",
                Weekday::Wednesday => "Wednesday",
                Weekday::Thursday => "Thursday",
                Weekday::Friday => "Friday",
                Weekday::Saturday => "Saturday",
                Weekday::Sunday => "Sunday",
            })
            .collect::<Vec<_>>()
    };
    const WEEKDAYS: [Weekday; 5] = [
        Weekday::Monday,
        Weekday::Tuesday,
        Weekday::Wednesday,
        Weekday::Thursday,
        Weekday::Friday,
    ];
    const WEEKEND: [Weekday; 2] = [Weekday::Saturday, Weekday::Sunday];
    if days == Weekdays::ALL {
        return "every day".into();
    }
    if names(&WEEKDAYS).len() == 5 {
        return "on weekdays".into();
    }
    if names(&WEEKEND).len() == 2 {
        return "on weekends".into();
    }
    let mut names = names(&Weekday::ALL);
    let last = names.pop().unwrap_or_default();
    match names.as_slice() {
        [] => format!("on {last}"),
        [only] => format!("on {only} and {last}"),
        rest => format!("on {} and {last}", rest.join(", ")),
    }
}

fn summary(plan: &SyncPreview) -> String {
    let c = plan.counts;
    let mut parts = Vec::new();
    if c.copies > 0 {
        parts.push(format!("{} to copy ({})", c.copies, size(c.copy_bytes)));
    }
    for (number, kind) in [
        (c.moves, "to move"),
        (c.updates, "to update"),
        (c.archives, "to archive"),
        (c.conflicts, "in conflict"),
        (c.blocked, "blocked"),
        (c.kept, "kept in backup"),
        (plan.failure_count, "could not be checked"),
    ] {
        if number > 0 {
            parts.push(format!("{number} {kind}"));
        }
    }
    if parts.is_empty() {
        "No changes".into()
    } else {
        parts.join(" · ")
    }
}

pub(super) fn failures(body: &gtk::Box, failures: &[SyncFailure]) {
    if failures.is_empty() {
        return;
    }
    let rows = list();
    for failure in failures {
        rows.append(&row(&path(&failure.path), &failure.message));
    }
    body.append(&rows);
}

#[cfg(test)]
mod schedule_tests {
    use super::{days, schedule};
    use foldover_client::{
        DailySchedule, Schedule, ScheduleInterval, TimeOfDay, Weekday, Weekdays,
    };

    fn daily(hour: u32, minute: u32, days: &[Weekday]) -> Schedule {
        Schedule::Daily(DailySchedule::new(
            TimeOfDay::from_minutes(hour * 60 + minute).unwrap(),
            Weekdays::of(days).unwrap(),
        ))
    }

    #[test]
    fn each_schedule_reads_as_one_sentence() {
        assert_eq!(schedule(Schedule::Manual), "Syncs only when you start it.");
        assert_eq!(
            schedule(Schedule::OnChange),
            "Syncs on its own when files change."
        );
        let every =
            |minutes: u32| Schedule::Every(ScheduleInterval::from_minutes(minutes).unwrap());
        assert_eq!(schedule(every(15)), "Syncs on its own every 15 minutes.");
        assert_eq!(schedule(every(60)), "Syncs on its own every hour.");
        assert_eq!(schedule(every(120)), "Syncs on its own every 2 hours.");
        assert_eq!(schedule(every(1440)), "Syncs on its own every day.");
        assert_eq!(schedule(every(1440 * 7)), "Syncs on its own every week.");
    }

    #[test]
    fn daily_schedules_name_their_days_as_a_person_would() {
        assert_eq!(
            schedule(daily(21, 0, &Weekday::ALL)),
            "Syncs on its own at 21:00 every day."
        );
        assert_eq!(
            schedule(daily(
                9,
                5,
                &[
                    Weekday::Monday,
                    Weekday::Tuesday,
                    Weekday::Wednesday,
                    Weekday::Thursday,
                    Weekday::Friday
                ]
            )),
            "Syncs on its own at 09:05 on weekdays."
        );
        assert_eq!(
            schedule(daily(0, 30, &[Weekday::Saturday, Weekday::Sunday])),
            "Syncs on its own at 00:30 on weekends."
        );
        assert_eq!(
            schedule(daily(23, 59, &[Weekday::Wednesday])),
            "Syncs on its own at 23:59 on Wednesday."
        );
        assert_eq!(
            days(Weekdays::of(&[Weekday::Friday, Weekday::Monday]).unwrap()),
            "on Monday and Friday"
        );
        assert_eq!(
            days(Weekdays::of(&[Weekday::Friday, Weekday::Monday, Weekday::Wednesday]).unwrap()),
            "on Monday, Wednesday and Friday"
        );
    }
}
