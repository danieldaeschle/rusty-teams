//! Shared iCalendar parse / expand / write helpers for CalDAV and ICS subscriptions.

mod expand;
mod join;
mod parse;
mod timezone;
mod write;

pub use expand::{ExpansionBudget, expand_events};
pub use join::teams_join_url;
pub use parse::{OccurrenceSlot, ParsedEvent, parse_calendar};
pub use timezone::{
    TimeZoneChoice, computer_zone_label, computer_zone_short_name, hour_minute_in_zone,
    resolve_tzid, time_zone_choices, zone_short_name,
};
pub use write::{CalDavEventDraft, build_vevent, event_file, exclude_occurrence_from_ics};
