//! Pausing automatic syncs for every pair from the sidebar. A pause is
//! easy to undo, so it needs no confirmation: the menu names how long it
//! lasts, and the banner says when it ends.
use foldover_client::AutomationStatus;
use gtk::{gio, glib};

/// The action the menu items call, with the pause's parameter.
const ACTION: &str = "win.pause";
const MILLISECONDS_PER_SECOND: u64 = 1000;
/// The `ACTION` parameter of a pause that lasts until resumed.
const UNTIL_RESUMED: i32 = 0;

/// How long to pause automatic syncs. The Mac app offers the same three.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Pause {
    OneHour,
    FourHours,
    UntilResumed,
}

impl Pause {
    const ALL: [Self; 3] = [Self::OneHour, Self::FourHours, Self::UntilResumed];

    fn title(self) -> &'static str {
        match self {
            Self::OneHour => "For 1 hour",
            Self::FourHours => "For 4 hours",
            Self::UntilResumed => "Until I resume",
        }
    }

    /// Minutes for `pause_automation`; `None` pauses until resumed.
    pub(super) fn minutes(self) -> Option<u32> {
        match self {
            Self::OneHour => Some(60),
            Self::FourHours => Some(240),
            Self::UntilResumed => None,
        }
    }

    fn parameter(self) -> i32 {
        match self.minutes() {
            Some(minutes) => minutes as i32,
            None => UNTIL_RESUMED,
        }
    }

    /// The pause an `ACTION` parameter names; anything else is ignored.
    pub(super) fn from_parameter(parameter: &glib::Variant) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|pause| parameter.get::<i32>() == Some(pause.parameter()))
    }
}

/// The menu of the sidebar's pause button.
pub(super) fn menu() -> gio::Menu {
    let menu = gio::Menu::new();
    for pause in Pause::ALL {
        menu.append(
            Some(pause.title()),
            Some(&format!("{ACTION}({})", pause.parameter())),
        );
    }
    menu
}

/// What the banner says while automatic syncs are paused for every pair.
pub(super) fn banner(automation: &AutomationStatus) -> String {
    match automation.until_ms.and_then(clock) {
        Some(time) => format!("Automatic syncs paused for all pairs until {time}"),
        None => "Automatic syncs paused for all pairs until you resume".to_owned(),
    }
}

/// A time of day in this computer's time zone; `None` for a timestamp
/// that is not one.
fn clock(millis: u64) -> Option<String> {
    let seconds = i64::try_from(millis / MILLISECONDS_PER_SECOND).ok()?;
    let time = glib::DateTime::from_unix_local(seconds).ok()?;
    Some(time.format("%H:%M").ok()?.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use gio::prelude::MenuModelExt;
    use glib::prelude::ToVariant;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn every_pause_is_reached_by_its_own_menu_item() {
        let menu = menu();
        // A detailed action such as "win.pause(60)" is stored as the
        // action's name and its target.
        let listed: Vec<(String, String, i32)> = (0..menu.n_items())
            .map(|index| {
                let attribute = |name: &str| {
                    menu.item_attribute_value(index, name, None)
                        .and_then(|value| value.get::<String>())
                        .unwrap_or_default()
                };
                let target = menu
                    .item_attribute_value(index, "target", None)
                    .and_then(|value| value.get::<i32>())
                    .unwrap_or(i32::MIN);
                (attribute("label"), attribute("action"), target)
            })
            .collect();
        assert_eq!(
            listed,
            [
                ("For 1 hour".to_owned(), "win.pause".to_owned(), 60),
                ("For 4 hours".to_owned(), "win.pause".to_owned(), 240),
                (
                    "Until I resume".to_owned(),
                    "win.pause".to_owned(),
                    UNTIL_RESUMED
                ),
            ]
        );
        // Each target decodes to the pause its label promises.
        assert_eq!(
            Pause::from_parameter(&60i32.to_variant()),
            Some(Pause::OneHour)
        );
        assert_eq!(
            Pause::from_parameter(&240i32.to_variant()),
            Some(Pause::FourHours)
        );
        assert_eq!(
            Pause::from_parameter(&0i32.to_variant()),
            Some(Pause::UntilResumed)
        );
        assert_eq!(Pause::UntilResumed.minutes(), None);
        assert_eq!(Pause::OneHour.minutes(), Some(60));
    }

    #[test]
    fn unknown_targets_pause_nothing() {
        // A negative number would be refused by the agent; 0 is reserved.
        for value in [-1, 1, 59, 241, i32::MAX] {
            assert_eq!(Pause::from_parameter(&value.to_variant()), None, "{value}");
        }
        assert_eq!(Pause::from_parameter(&"60".to_variant()), None);
    }

    #[test]
    fn the_banner_says_when_a_timed_pause_ends() {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let hour = 60 * 60 * 1000;
        let automation = AutomationStatus {
            paused: true,
            until_ms: Some(now + hour),
            ..status()
        };
        let text = banner(&automation);
        let time = text
            .strip_prefix("Automatic syncs paused for all pairs until ")
            .expect("a timed pause names its end");
        // One hour from now, in this computer's time zone.
        let expected = glib::DateTime::from_unix_local(((now + hour) / 1000) as i64)
            .unwrap()
            .format("%H:%M")
            .unwrap()
            .to_string();
        assert_eq!(time, expected);
    }

    #[test]
    fn the_banner_says_when_a_pause_does_not_end_on_its_own() {
        for until_ms in [None, Some(u64::MAX)] {
            assert_eq!(
                banner(&AutomationStatus {
                    until_ms,
                    ..status()
                }),
                "Automatic syncs paused for all pairs until you resume",
                "{until_ms:?}"
            );
        }
    }

    fn status() -> AutomationStatus {
        AutomationStatus {
            paused: true,
            until_ms: None,
            low_power: foldover_client::LowPowerSyncs::Pause,
            effort: foldover_client::AutomaticEffort::Gentle,
            held_by: None,
        }
    }
}
