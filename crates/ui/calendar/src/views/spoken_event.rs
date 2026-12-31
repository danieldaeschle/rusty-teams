//! How a meeting in the calendar is read and opened by a screen reader.

use std::rc::Rc;

use app_ui_kit::spoken::{SpokenControl as _, joined};
use chatsvc::CalendarEvent;
use chrono::NaiveDate;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::calendar_event_dialog::{hover_lines, open_calendar_event, with_pauses};
use super::calendar_view::source_label;
use super::new_meeting_dialog::show_as_label;
use crate::CalendarState;
use crate::call::week_grid::{EventLook, event_look};
use crate::format::weekday_long_date_label;
use crate::i18n::tr;

/// Lies over a drawn meeting without taking its clicks. Apart from the meeting, because macOS
/// leaves out what is inside a button, such as Join.
#[derive(IntoElement)]
pub(super) struct SpokenEvent {
    pub id: SharedString,
    pub calendar: Entity<CalendarState>,
    pub event: Rc<CalendarEvent>,
    /// The colleague in whose calendar it stands, when only its place tells.
    pub whose: Option<String>,
}

impl RenderOnce for SpokenEvent {
    fn render(self, window: &mut Window, _: &mut App) -> impl IntoElement {
        div()
            .id(self.id)
            .absolute()
            .inset_0()
            .when(window.is_a11y_active(), |button| {
                button
                    .button_named(spoken_event(&self.event, self.whose))
                    .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                        let event = CalendarEvent::clone(&self.event);
                        open_calendar_event(self.calendar.clone(), event, window, cx)
                    })
            })
    }
}

pub(super) fn spoken_day(date: NaiveDate, today: NaiveDate) -> String {
    let near = near_day(date, today).unwrap_or_default();
    joined([weekday_long_date_label(date), near])
}

pub(super) fn near_day(date: NaiveDate, today: NaiveDate) -> Option<String> {
    match (date - today).num_days() {
        0 => Some(tr("calendar.view.today")),
        1 => Some(tr("regional.tomorrow")),
        _ => None,
    }
}

/// The id of an element for the meeting at `index`. A feed without ids can list one twice.
pub(super) fn event_id(events: &[CalendarEvent], index: usize) -> String {
    let event = &events[index];
    let key = event_key(event);
    let twins = events[..index]
        .iter()
        .filter(|other| other.start == event.start && event_key(other) == key)
        .count();
    format!("{key}-{twins}")
}

/// Two calendars can hold a meeting with the same id, and a feed can leave the ids out.
pub(super) fn event_key(event: &CalendarEvent) -> String {
    let account = event.account_id.as_deref().unwrap_or_default();
    let calendar = event.calendar_id.as_deref().unwrap_or_default();
    let (start, end) = (event.start.timestamp(), event.end.timestamp());
    let (id, subject) = (&event.object_id, &event.subject);
    format!("{account}-{calendar}-{id}-{start}-{end}-{subject}")
}

fn spoken_event(event: &CalendarEvent, whose: Option<String>) -> String {
    let drawn_apart = event_look(event) != EventLook::Busy;
    let show_as = drawn_apart.then(|| show_as_label(event.show_as));
    // A colleague who hides the subjects has the state in their place.
    let show_as = show_as.filter(|label| *label != event.subject);
    let series = event.series.then(|| tr("calls.meeting.recurring"));
    let details = hover_lines(event)
        .into_iter()
        .map(|line| with_pauses(&line))
        .chain([source_label(event)])
        .chain(show_as)
        .chain(series);
    joined(whose.into_iter().chain(details))
}

#[cfg(test)]
mod tests {
    use chatsvc::CalendarEvent;

    use super::event_id;

    #[test]
    fn two_equal_meetings_of_a_feed_without_ids_have_ids_of_their_own() {
        let meeting = |subject: &str| CalendarEvent {
            subject: subject.into(),
            ..CalendarEvent::default()
        };
        let events = ["Yoga", "Choir", "Yoga", "Yoga"].map(meeting);
        let mut ids: Vec<String> = (0..4).map(|index| event_id(&events, index)).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), 4);
    }
}
