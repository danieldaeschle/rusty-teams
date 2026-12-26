use chatsvc::{CalendarEvent, ResponseType, ShowAs};

use crate::i18n::tr;

/// One entry of the header's Filter menu; "All" is no filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CalendarFilter {
    Appointments,
    Meetings,
    Organizer,
    Attendee,
    Canceled,
    Category(String),
    ShowAs(ShowAs),
    Single,
    Series,
    Private,
    NotPrivate,
}

impl CalendarFilter {
    /// The name of the entry on the Filter button.
    pub fn label(&self) -> String {
        match self {
            Self::Appointments => tr("calendar.filter.appointments"),
            Self::Meetings => tr("calendar.filter.meetings"),
            Self::Organizer => tr("calendar.filter.organizer"),
            Self::Attendee => tr("calendar.filter.attendee"),
            Self::Canceled => tr("calendar.filter.canceled"),
            Self::Category(name) => name.clone(),
            Self::ShowAs(show_as) => super::new_meeting_dialog::show_as_label(*show_as),
            Self::Single => tr("calendar.filter.single"),
            Self::Series => tr("calendar.view.series"),
            Self::Private => tr("calendar.filter.private"),
            Self::NotPrivate => tr("calendar.filter.not_private"),
        }
    }
}

pub fn shows(filter: Option<&CalendarFilter>, event: &CalendarEvent) -> bool {
    let Some(filter) = filter else {
        return true;
    };
    // A source without `isAppointment` counts an event with nothing to meet in as one.
    let appointment = event
        .appointment
        .unwrap_or(!event.online && event.attendees.is_empty());
    let private = event
        .sensitivity
        .as_deref()
        .is_some_and(|value| value.eq_ignore_ascii_case("private"));
    match filter {
        CalendarFilter::Appointments => appointment,
        CalendarFilter::Meetings => !appointment,
        CalendarFilter::Organizer => event.response == ResponseType::Organizer,
        CalendarFilter::Attendee => event.response != ResponseType::Organizer,
        CalendarFilter::Canceled => event.cancelled,
        CalendarFilter::Category(name) => event.categories.contains(name),
        CalendarFilter::ShowAs(show_as) => event.show_as == *show_as,
        CalendarFilter::Single => !event.series,
        CalendarFilter::Series => event.series,
        CalendarFilter::Private => private,
        CalendarFilter::NotPrivate => !private,
    }
}

#[cfg(test)]
mod tests {
    use chatsvc::{CalendarEvent, ResponseType, ShowAs};

    use super::{CalendarFilter as F, shows};

    #[test]
    fn every_filter_entry_shows_only_its_events() {
        let event = CalendarEvent::default;
        let appointment = CalendarEvent {
            appointment: Some(true),
            response: ResponseType::Organizer,
            ..event()
        };
        let meeting = CalendarEvent {
            appointment: Some(false),
            response: ResponseType::Accepted,
            series: true,
            categories: vec!["Blue".into()],
            sensitivity: Some("private".into()),
            ..event()
        };
        let cancelled = CalendarEvent {
            online: true,
            cancelled: true,
            ..event()
        };
        let all_day = CalendarEvent {
            all_day: true,
            show_as: ShowAs::Free,
            ..event()
        };
        let events = [appointment, meeting, cancelled, all_day];
        let cases = [
            (None, [true, true, true, true]),
            (Some(F::Appointments), [true, false, false, true]),
            (Some(F::Meetings), [false, true, true, false]),
            (Some(F::Organizer), [true, false, false, false]),
            (Some(F::Attendee), [false, true, true, true]),
            (Some(F::Canceled), [false, false, true, false]),
            (
                Some(F::Category("Blue".into())),
                [false, true, false, false],
            ),
            (Some(F::ShowAs(ShowAs::Free)), [false, false, false, true]),
            (
                Some(F::ShowAs(ShowAs::WorkingElsewhere)),
                [false, false, false, false],
            ),
            (
                Some(F::ShowAs(ShowAs::Tentative)),
                [false, false, false, false],
            ),
            (Some(F::ShowAs(ShowAs::Busy)), [true, true, true, false]),
            (
                Some(F::ShowAs(ShowAs::OutOfOffice)),
                [false, false, false, false],
            ),
            (Some(F::Single), [true, false, true, true]),
            (Some(F::Series), [false, true, false, false]),
            (Some(F::Private), [false, true, false, false]),
            (Some(F::NotPrivate), [true, false, true, true]),
        ];
        for (filter, expected) in cases {
            let shown = events.each_ref().map(|event| shows(filter.as_ref(), event));
            assert_eq!(shown, expected, "{filter:?}");
        }
    }
}
