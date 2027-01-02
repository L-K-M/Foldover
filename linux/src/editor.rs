use super::{SOCKET, Window, call, widgets::*};
use adw::prelude::*;
use foldover_client::{
    self as agent, DailySchedule, Filters, MetadataPolicy, PairConfig, PairDraft, PairOptions,
    PairRoot, PairWarning, Propagation, ReviewPolicy, Schedule, ScheduleInterval, Side, SyncMode,
    TimeOfDay, Weekday, Weekdays,
};
use gtk::glib;
use std::rc::Rc;

const MODES: [SyncMode; 5] = [
    SyncMode::Sync,
    SyncMode::Backup { source: Side::Left },
    SyncMode::Backup {
        source: Side::Right,
    },
    SyncMode::Mirror { source: Side::Left },
    SyncMode::Mirror {
        source: Side::Right,
    },
];

pub(super) fn edit(ui: &Rc<Window>, editing: Option<PairConfig>) {
    present(ui, editing, None);
}

pub(super) fn from_device(ui: &Rc<Window>, name: &str, root: &str) {
    present(ui, None, Some((name, root)));
}

fn present(ui: &Rc<Window>, editing: Option<PairConfig>, remote: Option<(&str, &str)>) {
    let original = editing.as_ref().map(PairConfig::draft);
    let title = if original.is_some() {
        "Edit pair"
    } else {
        "New pair"
    };
    let dialog = adw::Dialog::builder()
        .title(title)
        .content_width(520)
        .content_height(660)
        .build();
    let bar = adw::HeaderBar::new();
    let save = primary(gtk::Button::with_label("Save"));
    bar.pack_end(&save);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&bar);
    let body = column();
    let fields = Fields::build(&body, original);
    let problem = label("");
    problem.add_css_class("error");
    problem.set_margin_start(18);
    problem.set_margin_end(18);
    problem.set_margin_top(10);
    problem.set_margin_bottom(12);
    problem.set_visible(false);
    view.add_bottom_bar(&problem);
    view.set_content(Some(&scroll(&body)));
    dialog.set_child(Some(&view));
    if let Some((name, root)) = remote {
        fields.name.set_text(name);
        fields.right.set_text(root);
        dialog.set_focus(Some(&fields.left));
    } else if original.is_none() {
        dialog.set_focus(Some(&fields.name));
    }

    save.connect_clicked(glib::clone!(
        #[weak]
        ui,
        #[weak]
        dialog,
        #[weak]
        view,
        move |_| {
            let draft = match fields.draft() {
                Ok(draft) => draft,
                Err(reason) => {
                    problem.set_text(&reason);
                    problem.set_visible(true);
                    return;
                }
            };
            problem.set_visible(false);
            view.set_sensitive(false);
            dialog.set_can_close(false);
            let current = editing.clone();
            let left = fields.left.clone();
            let right = fields.right.clone();
            glib::spawn_future_local(glib::clone!(
                #[strong]
                problem,
                async move {
                    let result = save_pair(&dialog, current, draft).await;
                    view.set_sensitive(true);
                    dialog.set_can_close(true);
                    match result {
                        Ok(Some(pair)) => {
                            dialog.close();
                            ui.refresh(Some(pair.config.id()));
                        }
                        Ok(None) => (),
                        Err(message) => {
                            if message.contains("Folder A") || message.contains("folder A") {
                                left.grab_focus();
                            } else if message.contains("Folder B") || message.contains("folder B") {
                                right.grab_focus();
                            }
                            problem.set_text(&message);
                            problem.set_visible(true);
                        }
                    }
                }
            ));
        }
    ));
    dialog.present(Some(&ui.win));
}

struct Fields {
    name: adw::EntryRow,
    left: adw::EntryRow,
    right: adw::EntryRow,
    mode: adw::ComboRow,
    schedule: adw::ComboRow,
    minutes: adw::SpinRow,
    time: adw::EntryRow,
    days: [adw::SwitchRow; 7],
    review: adw::SwitchRow,
    times: adw::SwitchRow,
    attributes: adw::SwitchRow,
    permissions: adw::SwitchRow,
    exclusions: gtk::TextBuffer,
    options: PairOptions,
}

impl Fields {
    fn build(body: &gtk::Box, draft: Option<&PairDraft>) -> Self {
        let options = draft.map(|d| d.options().clone()).unwrap_or_default();
        let folders = adw::PreferencesGroup::builder()
            .description(if super::sandboxed() {
                "Choose folders with the file picker. Keep Foldover open to run scheduled syncs."
            } else {
                "Choose existing folders or enter an SFTP address such as sftp://user@host/path."
            })
            .build();
        let name = adw::EntryRow::builder().title("Pair name").build();
        name.set_text(draft.map_or("", PairDraft::name));
        folders.add(&name);
        let left = folder("Folder A", draft.map(PairDraft::left));
        let right = folder("Folder B", draft.map(PairDraft::right));
        folders.add(&left);
        folders.add(&right);
        body.append(&folders);

        let notice = label(
            "Use SFTP only with a trusted server. Changes to links on the server can redirect access outside the selected folder. SFTP omits extended attributes and ACLs. Files with resource forks cannot be copied.",
        );
        let update_notice = glib::clone!(
            #[weak]
            left,
            #[weak]
            right,
            #[weak]
            notice,
            move |_: &adw::EntryRow| {
                notice.set_visible(
                    left.text().starts_with("sftp://") || right.text().starts_with("sftp://"),
                );
            }
        );
        update_notice(&left);
        left.connect_changed(update_notice.clone());
        right.connect_changed(update_notice);
        body.append(&notice);

        let settings = adw::PreferencesGroup::new();
        let selected = draft.map_or(SyncMode::Sync, PairDraft::mode);
        let mode = adw::ComboRow::builder()
            .title("Mode")
            .model(&gtk::StringList::new(&MODES.map(mode)))
            .selected(MODES.iter().position(|m| *m == selected).unwrap() as u32)
            .build();
        let hint = |mode: &adw::ComboRow| {
            mode.set_subtitle(match MODES[mode.selected() as usize] {
                SyncMode::Sync => "Sync both ways.",
                SyncMode::Backup { source: Side::Left } => "Keep extra files in B.",
                SyncMode::Backup {
                    source: Side::Right,
                } => "Keep extra files in A.",
                SyncMode::Mirror { source: Side::Left } => "Archive extra files in B.",
                SyncMode::Mirror {
                    source: Side::Right,
                } => "Archive extra files in A.",
            })
        };
        hint(&mode);
        mode.connect_selected_notify(hint);
        settings.add(&mode);

        let schedules = gtk::StringList::new(&[
            "Manual",
            "When files change",
            "At intervals",
            "On selected days",
        ]);
        let default_time = 9 * 60;
        let (index, interval, at, selected_days) = match options.schedule() {
            Schedule::Manual => (0, 60, default_time, Weekdays::ALL),
            Schedule::OnChange => (1, 60, default_time, Weekdays::ALL),
            Schedule::Every(value) => (2, value.minutes(), default_time, Weekdays::ALL),
            Schedule::Daily(daily) => (3, 60, daily.at().minutes(), daily.days()),
        };
        let schedule = adw::ComboRow::builder()
            .title("Schedule")
            .model(&schedules)
            .selected(index)
            .build();
        let minutes = adw::SpinRow::with_range(1., ScheduleInterval::MAX_MINUTES as f64, 1.);
        minutes.set_title("Minutes between syncs");
        minutes.set_value(interval.into());
        let time = adw::EntryRow::builder().title("Local time (HH:MM)").build();
        time.set_text(&format!("{:02}:{:02}", at / 60, at % 60));
        let weekdays = adw::ExpanderRow::builder()
            .title("Days of the week")
            .build();
        let days = Weekday::ALL.map(|day| {
            let row = adw::SwitchRow::builder()
                .title(match day {
                    Weekday::Monday => "Monday",
                    Weekday::Tuesday => "Tuesday",
                    Weekday::Wednesday => "Wednesday",
                    Weekday::Thursday => "Thursday",
                    Weekday::Friday => "Friday",
                    Weekday::Saturday => "Saturday",
                    Weekday::Sunday => "Sunday",
                })
                .active(selected_days.contains(day))
                .build();
            weekdays.add_row(&row);
            row
        });
        let show_schedule = glib::clone!(
            #[weak]
            minutes,
            #[weak]
            time,
            #[weak]
            weekdays,
            move |s: &adw::ComboRow| {
                minutes.set_visible(s.selected() == 2);
                time.set_visible(s.selected() == 3);
                weekdays.set_visible(s.selected() == 3);
            }
        );
        show_schedule(&schedule);
        schedule.connect_selected_notify(show_schedule);
        settings.add(&schedule);
        settings.add(&minutes);
        settings.add(&time);
        settings.add(&weekdays);
        let review = adw::SwitchRow::builder()
            .title("Require approval before syncing")
            .subtitle("Scheduled syncs also wait for your review.")
            .active(options.review_policy() == ReviewPolicy::Required)
            .build();
        settings.add(&review);
        body.append(&settings);

        let metadata = options.metadata();
        let advanced = adw::ExpanderRow::builder().title("Metadata").build();
        let option = |title: &str, value| {
            let row = adw::SwitchRow::builder()
                .title(title)
                .active(value == Propagation::Sync)
                .build();
            advanced.add_row(&row);
            row
        };
        let times = option("Modification times", metadata.modification_times());
        let attributes = option("Extended attributes", metadata.extended_attributes());
        let permissions = option("Permissions", metadata.permissions());
        settings.add(&advanced);
        let group = adw::PreferencesGroup::builder()
            .title("Exclude files")
            .description("One pattern per line, for example *.tmp or build/.")
            .build();
        let text = gtk::TextView::builder()
            .height_request(76)
            .wrap_mode(gtk::WrapMode::WordChar)
            .accepts_tab(false)
            .left_margin(10)
            .right_margin(10)
            .top_margin(8)
            .bottom_margin(8)
            .build();
        text.update_property(&[gtk::accessible::Property::Label("Exclusion patterns")]);
        let exclusions = text.buffer();
        exclusions.set_text(&options.filters().rules().join("\n"));
        group.add(&gtk::Frame::builder().child(&text).build());
        body.append(&group);
        Self {
            name,
            left,
            right,
            mode,
            schedule,
            minutes,
            time,
            days,
            review,
            times,
            attributes,
            permissions,
            exclusions,
            options,
        }
    }

    fn draft(&self) -> Result<PairDraft, String> {
        let root = |row: &adw::EntryRow| {
            if super::sandboxed() && !row.text().starts_with('/') {
                return Err("Choose a local folder using the file picker.".to_owned());
            }
            PairRoot::from_bytes(row.text().as_bytes().to_vec()).map_err(|e| {
                row.grab_focus();
                format!("{}. {e}", row.title())
            })
        };
        if self.name.text().trim().is_empty() {
            self.name.grab_focus();
            return Err("Enter a name for this pair.".into());
        }
        let draft = PairDraft::new(
            self.name.text().into(),
            root(&self.left)?,
            root(&self.right)?,
            MODES[self.mode.selected() as usize],
        )
        .map_err(|e| e.to_string())?;
        let schedule = match self.schedule.selected() {
            0 => Schedule::Manual,
            1 => Schedule::OnChange,
            2 => Schedule::Every(
                ScheduleInterval::from_minutes(self.minutes.value() as u32)
                    .map_err(|e| e.to_string())?,
            ),
            _ => {
                let at = parse_time(&self.time.text()).ok_or_else(|| {
                    self.time.grab_focus();
                    "Enter a local time from 00:00 to 23:59.".to_owned()
                })?;
                let days = Weekday::ALL
                    .into_iter()
                    .zip(&self.days)
                    .filter_map(|(day, row)| row.is_active().then_some(day))
                    .collect::<Vec<_>>();
                let days =
                    Weekdays::of(&days).map_err(|_| "Select at least one day of the week.")?;
                Schedule::Daily(DailySchedule::new(at, days))
            }
        };
        let policy = if self.review.is_active() {
            ReviewPolicy::Required
        } else {
            ReviewPolicy::Automatic
        };
        let sync = |row: &adw::SwitchRow| {
            if row.is_active() {
                Propagation::Sync
            } else {
                Propagation::Ignore
            }
        };
        let metadata = MetadataPolicy::new(
            sync(&self.times),
            sync(&self.attributes),
            sync(&self.permissions),
        );
        let (start, end) = self.exclusions.bounds();
        let rules = self
            .exclusions
            .text(&start, &end, false)
            .lines()
            .map(str::to_owned)
            .collect();
        let filters = Filters::new(rules)
            .and_then(|f| f.with_size_limit(self.options.filters().size_limit()))
            .and_then(|f| f.with_age_limit(self.options.filters().age_limit()))
            .map_err(|e| e.to_string())?;
        let options = self
            .options
            .clone()
            .with_schedule(schedule)
            .with_metadata(metadata)
            .with_review_policy(policy)
            .with_filters(filters);
        Ok(draft.with_options(options))
    }
}

fn folder(title: &'static str, root: Option<&PairRoot>) -> adw::EntryRow {
    let row = adw::EntryRow::builder().title(title).build();
    if let Some(root) = root {
        row.set_text(std::str::from_utf8(root.as_bytes()).expect("checked before opening editor"));
    }
    let choose = icon("folder-open-symbolic", &format!("Choose {title}"));
    choose.set_valign(gtk::Align::Center);
    choose.add_css_class("flat");
    row.add_suffix(&choose);
    choose.connect_clicked(glib::clone!(
        #[weak]
        row,
        move |_| {
            let parent = row.root().and_downcast::<gtk::Window>();
            let picker = gtk::FileDialog::builder().title(title).build();
            glib::spawn_future_local(async move {
                match picker.select_folder_future(parent.as_ref()).await {
                    Ok(folder) => match folder.path().as_deref().and_then(|p| p.to_str()) {
                        Some(text) => row.set_text(text),
                        None => error(
                            &row,
                            "Choose a mounted folder with a UTF-8 path or enter an SFTP address.",
                        ),
                    },
                    Err(e) if e.matches(gtk::DialogError::Dismissed) => (),
                    Err(e) => error(&row, &e.to_string()),
                }
            });
        }
    ));
    row
}

async fn save_pair(
    dialog: &adw::Dialog,
    current: Option<PairConfig>,
    draft: PairDraft,
) -> Result<Option<agent::PairState>, String> {
    let id = current.as_ref().map(PairConfig::id);
    let check = draft.clone();
    let readiness = readiness_warnings(
        call(async move { agent::check_pair(&SOCKET, &check, id).await }).await?,
    );
    let blocking = readiness.blocking;
    let mut warnings = readiness.messages;
    if let Some(config) = &current {
        let old = config.draft();
        if old.left() != draft.left()
            || old.right() != draft.right()
            || old.options().metadata() != draft.options().metadata()
        {
            warnings.push("Changing folders or metadata resets this pair’s sync history.".into());
        }
    }
    if draft.unrecorded().is_some() {
        warnings.push(
            "The destination keeps no archive. Replaced files cannot be recovered with Undo."
                .into(),
        );
    }
    if draft.options().schedule() != Schedule::Manual
        && draft.options().review_policy() == ReviewPolicy::Automatic
    {
        warnings.push(
            "This schedule can start syncing as soon as you save, without asking for approval."
                .into(),
        );
    }
    if blocking {
        return Err(warnings.join("\n\n"));
    }
    if !warnings.is_empty()
        && !confirm(
            dialog,
            "Save this pair?",
            &warnings.join("\n\n"),
            "Save",
            adw::ResponseAppearance::Suggested,
        )
        .await
    {
        return Ok(None);
    }
    call(async move {
        match current {
            Some(pair) => agent::update_pair(&SOCKET, pair.id(), pair.revision(), &draft).await,
            None => agent::create_pair(&SOCKET, &draft).await,
        }
    })
    .await
    .map(Some)
}

struct ReadinessWarnings {
    messages: Vec<String>,
    blocking: bool,
}

fn readiness_warnings(warnings: Vec<PairWarning>) -> ReadinessWarnings {
    let blocking = warnings.iter().any(|warning| {
        matches!(
            warning,
            PairWarning::Overlap { .. } | PairWarning::Unverified { .. }
        )
    });
    ReadinessWarnings {
        messages: warnings.into_iter().map(warning).collect(),
        blocking,
    }
}

fn warning(warning: PairWarning) -> String {
    match warning {
        PairWarning::CloudManaged { side: s, provider } => {
            format!("{provider} also manages folder {}.", side(s))
        }
        PairWarning::MetadataUnsupported { side: s } => {
            format!("Folder {} cannot store extended attributes.", side(s))
        }
        PairWarning::NamesDiffer { side: s } => {
            format!("Folder {} handles letter case differently.", side(s))
        }
        PairWarning::RecordsUnsupported { side: s } => {
            format!("Folder {} cannot store Foldover records.", side(s))
        }
        PairWarning::Overlap { side: s, pair_name } => format!(
            "Folder {} overlaps with {pair_name}. Choose another folder.",
            side(s)
        ),
        PairWarning::Unverified { side: s, pair_name } => format!(
            "Cannot check folder {} against {pair_name}. Reconnect that pair first.",
            side(s)
        ),
    }
}

fn parse_time(input: &str) -> Option<TimeOfDay> {
    let (hour, minute) = input.trim().split_once(':')?;
    if !(1..=2).contains(&hour.len())
        || minute.len() != 2
        || !hour
            .bytes()
            .chain(minute.bytes())
            .all(|c| c.is_ascii_digit())
    {
        return None;
    }
    let minute = minute.parse::<u32>().ok()?;
    if minute >= 60 {
        return None;
    }
    TimeOfDay::from_minutes(hour.parse::<u32>().ok()? * 60 + minute).ok()
}

#[cfg(test)]
mod tests {
    use super::{parse_time, readiness_warnings};
    use foldover_client::{PairSide, PairWarning};

    #[test]
    fn overlapping_roots_are_blocking_and_keep_all_warning_text() {
        let result = readiness_warnings(vec![
            PairWarning::Overlap {
                side: PairSide::Left,
                pair_name: "Existing".into(),
            },
            PairWarning::CloudManaged {
                side: PairSide::Right,
                provider: "Example Drive".into(),
            },
        ]);
        assert!(result.blocking);
        assert_eq!(result.messages.len(), 2);
        assert!(result.messages[0].contains("overlaps with Existing"));
        assert!(result.messages[1].contains("Example Drive"));
    }

    #[test]
    fn unverifiable_roots_are_blocking() {
        let result = readiness_warnings(vec![PairWarning::Unverified {
            side: PairSide::Right,
            pair_name: "Existing".into(),
        }]);
        assert!(result.blocking);
        assert!(result.messages[0].contains("Reconnect that pair first"));
    }

    #[test]
    fn advisory_warnings_remain_confirmable() {
        let result = readiness_warnings(vec![PairWarning::MetadataUnsupported {
            side: PairSide::Left,
        }]);
        assert!(!result.blocking);
        assert_eq!(result.messages.len(), 1);
    }

    #[test]
    fn schedule_uses_local_clock_minutes_without_rolling_over() {
        assert_eq!(parse_time("9:05").unwrap().minutes(), 545);
        assert_eq!(parse_time("23:59").unwrap().minutes(), 1439);
        for input in ["24:00", "8:60", "10", "12:3", "12:00:01", "+1:00"] {
            assert!(parse_time(input).is_none());
        }
    }
}
