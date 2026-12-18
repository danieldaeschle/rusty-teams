//! Labels and ids of the meeting items at the top of the macOS menu bar menu.

use crate::ui_locale::tr_with;

const ID_PREFIX: &str = "meeting:";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeetingMark {
    Soon,
    Started,
    Live,
}

/// Start time and title; a meeting the start reminder covers says so after the title.
pub fn label(clock: &str, title: &str, mark: Option<MeetingMark>) -> String {
    let key = match mark {
        None => "tray.meeting",
        Some(MeetingMark::Soon) => "tray.meeting_soon",
        Some(MeetingMark::Started) => "tray.meeting_started",
        Some(MeetingMark::Live) => "tray.meeting_live",
    };
    // The menu reads a single `&` as a mnemonic marker and drops it.
    let title = title.replace('&', "&&");
    tr_with(key, &[("clock", clock), ("title", title.as_str())])
}

pub fn item_id(index: usize) -> String {
    format!("{ID_PREFIX}{index}")
}

pub fn parse_item_id(id: &str) -> Option<usize> {
    id.strip_prefix(ID_PREFIX)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn item_ids_round_trip_and_reject_other_ids() {
        for index in 0..3 {
            assert_eq!(parse_item_id(&item_id(index)), Some(index));
        }
        assert_eq!(parse_item_id("open"), None);
        assert_eq!(parse_item_id("meeting:x"), None);
        assert_eq!(parse_item_id("status:busy"), None);
    }

    #[test]
    fn the_label_is_start_time_then_title() {
        assert_eq!(label("10:30", "Team standup", None), "10:30  Team standup");
    }

    #[test]
    fn a_marked_meeting_says_why_after_the_title() {
        assert_eq!(
            label("10:30", "Team standup", Some(MeetingMark::Soon)),
            "10:30  Team standup - starting soon"
        );
        assert_eq!(
            label("10:30", "Team standup", Some(MeetingMark::Started)),
            "10:30  Team standup - started"
        );
        assert_eq!(
            label("10:30", "Team standup", Some(MeetingMark::Live)),
            "10:30  Team standup - live now"
        );
    }

    #[test]
    fn an_ampersand_in_the_title_stays_visible() {
        assert_eq!(label("9:00", "Q&A", None), "9:00  Q&&A");
    }
}
