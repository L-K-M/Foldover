use super::{SOCKET, Window, call, widgets::*};
use adw::prelude::*;
use foldover_client::{
    self as agent, DailySchedule, Filters, InvalidPair, MetadataPolicy, PairConfig, PairDraft,
    PairOptions, PairRoot, PairWarning, Propagation, ReviewPolicy, Schedule, ScheduleInterval,
    Side, SyncMode, TimeOfDay, Weekday, Weekdays,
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

    for row in [&fields.name, &fields.left, &fields.right, &fields.time] {
        row.connect_changed(glib::clone!(
            #[weak]
            problem,
            move |_: &adw::EntryRow| problem.set_visible(false)
        ));
    }
    for row in [&fields.mode, &fields.schedule] {
        row.connect_selected_notify(glib::clone!(
            #[weak]
            problem,
            move |_: &adw::ComboRow| problem.set_visible(false)
        ));
    }
    fields.minutes.connect_value_notify(glib::clone!(
        #[weak]
        problem,
        move |_: &adw::SpinRow| problem.set_visible(false)
    ));
    for row in [
        &fields.review,
        &fields.times,
        &fields.attributes,
        &fields.permissions,
    ]
    .into_iter()
    .chain(&fields.days)
    {
        row.connect_active_notify(glib::clone!(
            #[weak]
            problem,
            move |_: &adw::SwitchRow| problem.set_visible(false)
        ));
    }
    fields.exclusions.connect_changed(glib::clone!(
        #[weak]
        problem,
        move |_: &gtk::TextBuffer| problem.set_visible(false)
    ));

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
                            problem.set_text(&explain_save_error(message));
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
    weekdays: adw::ExpanderRow,
    days: [adw::SwitchRow; 7],
    review: adw::SwitchRow,
    times: adw::SwitchRow,
    attributes: adw::SwitchRow,
    permissions: adw::SwitchRow,
    exclusion_text: gtk::TextView,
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
                    left.text().trim().starts_with("sftp://")
                        || right.text().trim().starts_with("sftp://"),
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
            weekdays,
            days,
            review,
            times,
            attributes,
            permissions,
            exclusion_text: text,
            exclusions,
            options,
        }
    }

    fn draft(&self) -> Result<PairDraft, String> {
        let name = self.name.text().trim().to_owned();
        if name.is_empty() {
            self.name.grab_focus();
            return Err("Enter a name for this pair.".into());
        }
        let left = root(&self.left)?;
        let right = root(&self.right)?;
        if left == right {
            self.right.grab_focus();
            return Err("Folder A and Folder B must be different folders.".into());
        }
        let draft = PairDraft::new(name, left, right, MODES[self.mode.selected() as usize])
            .map_err(pair_error)?;
        let schedule = match self.schedule.selected() {
            0 => Schedule::Manual,
            1 => Schedule::OnChange,
            2 => Schedule::Every(
                ScheduleInterval::from_minutes(self.minutes.value() as u32).map_err(|_| {
                    self.minutes.grab_focus();
                    "Choose an interval of 1 minute to 1 week.".to_owned()
                })?,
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
                let days = Weekdays::of(&days).map_err(|_| {
                    self.weekdays.set_expanded(true);
                    self.days[0].grab_focus();
                    "Select at least one day of the week.".to_owned()
                })?;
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
        let text = self.exclusions.text(&start, &end, false);
        let rules = filter_rules(&text);
        let filters = Filters::new(rules)
            .and_then(|f| f.with_size_limit(self.options.filters().size_limit()))
            .and_then(|f| f.with_age_limit(self.options.filters().age_limit()))
            .map_err(|_| {
                self.exclusion_text.grab_focus();
                "Exclude files: use at most 256 single-line patterns of at most 1024 bytes each."
                    .to_owned()
            })?;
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

fn root(row: &adw::EntryRow) -> Result<PairRoot, String> {
    let title = row.title();
    let parsed = parse_root(&row.text(), &title).map_err(|message| {
        row.grab_focus();
        message
    })?;
    if super::sandboxed() && !matches!(parsed, PairRoot::Local(_)) {
        row.grab_focus();
        return Err(format!("Choose {title} using the file picker."));
    }
    Ok(parsed)
}

fn parse_root(text: &str, title: &str) -> Result<PairRoot, String> {
    let parse = |value: &str| PairRoot::from_bytes(value.as_bytes().to_vec());
    if let Ok(root) = parse(text) {
        return Ok(root);
    }
    let trimmed = text.trim();
    if let Ok(root) = parse(trimmed) {
        return Ok(root);
    }
    if trimmed.is_empty() {
        return Err(format!("Enter a path or an sftp:// address for {title}."));
    }
    if trimmed.starts_with("sftp://") {
        return Err(format!(
            "Check the SFTP address for {title}. Use sftp://user@host/folder or sftp://user@host/~/folder."
        ));
    }
    if trimmed.starts_with("peer://") {
        return Err(format!(
            "The shared folder in {title} is no longer available. Choose it again from Devices."
        ));
    }
    Err(format!(
        "{title} must be a local folder path starting with /, or an sftp:// address such as sftp://user@host/~/Photos."
    ))
}

fn pair_error(error: InvalidPair) -> String {
    match error {
        InvalidPair::Name => "Use a pair name with text and at most 1024 bytes.".into(),
        InvalidPair::IdenticalRoots => "Folder A and Folder B must be different folders.".into(),
        other => other.to_string(),
    }
}

fn filter_rules(text: &str) -> Vec<String> {
    text.lines()
        .filter(|line| !line.trim().is_empty())
        .map(str::to_owned)
        .collect()
}

fn explain_save_error(message: String) -> String {
    if message.starts_with("Filter rule ") {
        format!("Exclude files: {message}")
    } else {
        message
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
    let mut warnings: Vec<_> = call(async move { agent::check_pair(&SOCKET, &check, id).await })
        .await?
        .into_iter()
        .map(warning)
        .collect();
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
    use super::{explain_save_error, filter_rules, pair_error, parse_root, parse_time};
    use foldover_client::InvalidPair;

    #[test]
    fn schedule_uses_local_clock_minutes_without_rolling_over() {
        assert_eq!(parse_time("9:05").unwrap().minutes(), 545);
        assert_eq!(parse_time("23:59").unwrap().minutes(), 1439);
        for input in ["24:00", "8:60", "10", "12:3", "12:00:01", "+1:00"] {
            assert!(parse_time(input).is_none());
        }
    }

    #[test]
    fn folders_are_forgiving_about_pasted_whitespace() {
        let root = |text| parse_root(text, "Folder A").unwrap();
        assert_eq!(root("/work/Photos ").as_bytes(), b"/work/Photos ");
        assert_eq!(root(" /work/Photos ").as_bytes(), b"/work/Photos");
        assert_eq!(
            root(" sftp://server/~/Photos ").as_bytes(),
            b"sftp://server/~/Photos"
        );
        assert_eq!(
            parse_root("   ", "Folder A").unwrap_err(),
            "Enter a path or an sftp:// address for Folder A."
        );
        assert_eq!(
            parse_root("relative/path", "Folder B").unwrap_err(),
            "Folder B must be a local folder path starting with /, or an sftp:// address such as sftp://user@host/~/Photos."
        );
        assert_eq!(
            parse_root("sftp://", "Folder A").unwrap_err(),
            "Check the SFTP address for Folder A. Use sftp://user@host/folder or sftp://user@host/~/folder."
        );
    }

    #[test]
    fn pair_errors_are_plain_sentences() {
        assert_eq!(
            pair_error(InvalidPair::Name),
            "Use a pair name with text and at most 1024 bytes."
        );
        assert_eq!(
            pair_error(InvalidPair::IdenticalRoots),
            "Folder A and Folder B must be different folders."
        );
    }

    #[test]
    fn blank_exclusion_lines_are_dropped_without_touching_rules() {
        let rules = filter_rules(" *.tmp \n\n  \nbuild/\n .cache/ \n");
        assert_eq!(rules, [" *.tmp ", "build/", " .cache/ "]);
    }

    #[test]
    fn save_errors_name_the_exclusion_rules() {
        assert_eq!(
            explain_save_error("Filter rule \"a{\" is not valid: bad glob".into()),
            "Exclude files: Filter rule \"a{\" is not valid: bad glob"
        );
        assert_eq!(
            explain_save_error("The background agent is unavailable.".into()),
            "The background agent is unavailable."
        );
    }
}
