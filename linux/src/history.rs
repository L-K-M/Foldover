use super::{SOCKET, Window, call, widgets::*};
use adw::prelude::*;
use foldover_client::{self as agent, HistoryOutcome, HistoryTrigger, PairConfig, PairId, Side};
use gtk::glib;
use std::rc::Rc;

/// When a run started, for its row: relative for the last week, then the
/// date, and the time of day.
fn when(started: u64) -> String {
    glib::DateTime::from_unix_local((started / 1000) as i64)
        .and_then(|start| Ok((start.clone(), glib::DateTime::now_local()?)))
        .map(|(start, now)| when_it_was(start, now))
        .unwrap_or_else(|_| "Unknown time".into())
}

fn when_it_was(start: glib::DateTime, now: glib::DateTime) -> String {
    let date_of = |time: &glib::DateTime| (time.year(), time.month(), time.day_of_month());
    // How many days back the run started, when it is less than a week.
    let days_back = (0..=6).find(|days| {
        now.add_days(-days)
            .is_ok_and(|day| date_of(&day) == date_of(&start))
    });
    let day = match days_back {
        Some(0) => "Today ".to_string(),
        Some(1) => "Yesterday ".to_string(),
        Some(_) => start
            .format("%A")
            .map(|weekday| format!("{weekday} "))
            .unwrap_or_default(),
        None => start
            .format("%-d %b %Y")
            .map(|date| format!("{date} "))
            .unwrap_or_default(),
    };
    format!("{day}{}", clock(&start, hour_cycle()))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum HourCycle {
    /// 3:00 PM, as the platform writes it
    Twelve,
    /// 15:00
    TwentyFour,
}

/// The locale's hour cycle.
pub(super) fn hour_cycle() -> HourCycle {
    let clock_text = |hour: i32| {
        glib::DateTime::from_local(2000, 1, 1, hour, 0, 0.).and_then(|time| time.format("%X"))
    };
    match (clock_text(15), clock_text(3)) {
        (Ok(afternoon), Ok(morning)) => cycle_of(&afternoon, &morning),
        _ => HourCycle::TwentyFour,
    }
}

/// A locale's `%X` differs between three in the afternoon and three in
/// the morning only where its day has twelve hours.
fn cycle_of(afternoon: &str, morning: &str) -> HourCycle {
    let skeleton = |text: &str| -> String {
        text.chars()
            .filter(|c| !c.is_numeric() && !c.is_whitespace())
            .collect()
    };
    match skeleton(afternoon) == skeleton(morning) {
        true => HourCycle::TwentyFour,
        false => HourCycle::Twelve,
    }
}

/// The time of day without seconds.
pub(super) fn clock(time: &glib::DateTime, cycle: HourCycle) -> String {
    let pattern = match cycle {
        HourCycle::Twelve => "%-I:%M %p",
        HourCycle::TwentyFour => "%H:%M",
    };
    time.format(pattern)
        .map(|s| s.to_string())
        .unwrap_or_else(|_| "Unknown time".into())
}

/// How long a run took: seconds, minutes and hours up to what it reached.
fn duration(millis: u64) -> String {
    let seconds = millis / 1000;
    let (hours, minutes, rest) = (seconds / 3600, seconds % 3600 / 60, seconds % 60);
    match (hours, minutes, rest) {
        (0, 0, 0) => "under a second".to_string(),
        (0, 0, _) => format!("{rest} s"),
        (0, _, 0) => format!("{minutes} min"),
        (0, _, _) => format!("{minutes} min {rest} s"),
        (_, 0, _) => format!("{hours} h"),
        (_, _, _) => format!("{hours} h {minutes} min"),
    }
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

pub(super) fn show(ui: &Rc<Window>, pair: &PairConfig) {
    let id = pair.id();
    let (_, body) = dialog(ui, &format!("Sync history: {}", pair.draft().name()));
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
            let took = duration(run.finished_ms.saturating_sub(run.started_ms));
            let mut details = format!(
                "{trigger} · {outcome} · {took}\n{} copied · {} moved · {} updated · {} archived · {} recovered · {} conflicts · {} failed",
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
            rows.append(&row(&when(run.started_ms), &details));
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
                    let entry = row(&when(run.started_ms), "");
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

#[cfg(test)]
mod tests {
    use super::{HourCycle, clock, cycle_of, duration, hour_cycle, when_it_was};
    use gtk::glib::DateTime;

    fn ago(now: &DateTime, days: i32) -> DateTime {
        now.clone().add_days(-days).unwrap()
    }

    #[test]
    fn a_run_says_how_long_it_took() {
        for (millis, text) in [
            (0, "under a second"),
            (999, "under a second"),
            (1_000, "1 s"),
            (59_999, "59 s"),
            (60_000, "1 min"),
            (90_000, "1 min 30 s"),
            (120_000, "2 min"),
            (3_599_000, "59 min 59 s"),
            (3_600_000, "1 h"),
            (3_661_000, "1 h 1 min"),
            (5_400_000, "1 h 30 min"),
        ] {
            assert_eq!(duration(millis), text, "{millis} ms");
        }
        assert!(duration(u64::MAX).contains(" h "), "{}", duration(u64::MAX));
    }

    #[test]
    fn a_run_says_when_relative_to_now() {
        let now = DateTime::now_local().unwrap();
        for (days, word) in [(0, "Today"), (1, "Yesterday")] {
            let start = ago(&now, days);
            assert_eq!(
                when_it_was(start.clone(), now.clone()),
                format!("{word} {}", clock(&start, hour_cycle()))
            );
        }
        let start = ago(&now, 3);
        assert_eq!(
            when_it_was(start.clone(), now.clone()),
            format!(
                "{} {}",
                start.format("%A").unwrap(),
                clock(&start, hour_cycle())
            )
        );
        let start = ago(&now, 30);
        assert_eq!(
            when_it_was(start.clone(), now.clone()),
            format!(
                "{} {}",
                start.format("%-d %b %Y").unwrap(),
                clock(&start, hour_cycle())
            )
        );
    }

    fn at(hour: i32, minute: i32) -> DateTime {
        DateTime::from_local(2027, 1, 2, hour, minute, 0.).unwrap()
    }

    #[test]
    fn a_day_of_twelve_hours_shows_in_the_locales_own_clock() {
        // en_US and hi_IN, as glibc writes them.
        assert_eq!(cycle_of("03:00:00 PM", "03:00:00 AM"), HourCycle::Twelve);
        assert_eq!(
            cycle_of("03:00:00 अपराह्न UTC", "03:00:00 पूर्वाह्न UTC"),
            HourCycle::Twelve
        );
        // C, ar_SA and ja_JP.
        assert_eq!(cycle_of("15:00:00", "03:00:00"), HourCycle::TwentyFour);
        assert_eq!(cycle_of("15:00:00", " 3:00:00"), HourCycle::TwentyFour);
        assert_eq!(
            cycle_of("15時00分00秒", "03時00分00秒"),
            HourCycle::TwentyFour
        );
    }

    #[test]
    fn a_twelve_hour_clock_names_the_meridian_and_midnight() {
        // Unit tests run in the C locale, whose meridians are AM and PM.
        assert_eq!(clock(&at(15, 0), HourCycle::Twelve), "3:00 PM");
        assert_eq!(clock(&at(0, 5), HourCycle::Twelve), "12:05 AM");
        assert_eq!(clock(&at(12, 0), HourCycle::Twelve), "12:00 PM");
    }

    #[test]
    fn a_twenty_four_hour_clock_has_no_meridian() {
        assert_eq!(clock(&at(15, 0), HourCycle::TwentyFour), "15:00");
        assert_eq!(clock(&at(0, 5), HourCycle::TwentyFour), "00:05");
        assert_eq!(clock(&at(12, 0), HourCycle::TwentyFour), "12:00");
    }
}
