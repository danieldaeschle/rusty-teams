//! Shared iCalendar parse / expand / write helpers for CalDAV and ICS subscriptions.

mod expand;
mod join;
mod parse;
mod resource;
mod timezone;
mod write;

pub use expand::{ExpansionBudget, expand_events};
pub use join::teams_join_url;
pub use parse::{OccurrenceSlot, ParsedEvent, parse_calendar};
pub use resource::{
    AnswerFor, exclude_occurrence_from_ics, holds_series, is_own_attendee, set_partstat,
};
pub use timezone::{
    TimeZoneChoice, computer_zone_label, computer_zone_short_name, resolve_tzid, time_zone_choices,
    zone_short_name,
};
pub use write::{CalDavEventDraft, build_vevent, event_file};
