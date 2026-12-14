//! The Outlook mailbox's other calendars and the Microsoft 365 group calendars.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use chatsvc::{Calendar, CalendarEvent, OtherCalendar};
use chrono::{DateTime, Utc};
use store::{OutlookCalendarInfo, Store};

/// The list of calendars changes rarely: ask again at most this often.
const LIST_REFRESH: Duration = Duration::from_secs(10 * 60);

static LAST_LIST: Mutex<Option<Instant>> = Mutex::new(None);

/// True when the list was never read, or was read more than `LIST_REFRESH` ago.
fn list_due() -> bool {
    LAST_LIST
        .lock()
        .map(|last| !last.is_some_and(|listed| listed.elapsed() < LIST_REFRESH))
        .unwrap_or(true)
}

/// Only a list that came back waits for the next refresh. A failed one is asked again on the
/// next load, so a sign-in that was not ready yet does not hide the calendars for ten minutes.
fn mark_listed() {
    if let Ok(mut last) = LAST_LIST.lock() {
        *last = Some(Instant::now());
    }
}

/// A new calendar starts on only when it is the user's own (holidays, birthdays) and the
/// default calendar is on. A colleague's shared calendar and a group start off.
fn infos(listed: Vec<OtherCalendar>, outlook_on: bool) -> Vec<OutlookCalendarInfo> {
    listed
        .into_iter()
        .map(|calendar| {
            let mut info = OutlookCalendarInfo::new(calendar.id, calendar.name, calendar.group);
            info.selected = outlook_on && calendar.owned && !calendar.group;
            info
        })
        .collect()
}

/// One line for every calendar that did not load. Calendar names stay out: they can name a
/// private team, and the line goes to the diagnostics log.
fn failure_message(failed: usize, total: usize, first: &str) -> String {
    format!("{failed} of {total} calendars did not load: {first}")
}

/// Events of every selected other calendar, asked for at the same time. A calendar that fails
/// does not hide the others; all failures make one message. A failed list keeps the calendars
/// listed before.
pub async fn fetch_other_outlook_events(
    calendar: &Calendar,
    store: &Store,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> (Vec<CalendarEvent>, Option<String>) {
    let mut accounts = store::load_calendar_accounts(store);
    if list_due() {
        let (mailbox, groups) =
            tokio::join!(calendar.mailbox_calendars(), calendar.group_calendars());
        let mailbox = match mailbox {
            Ok(listed) => Some(infos(listed, accounts.outlook_selected)),
            Err(error) => {
                crate::diagnostics::record(format!("calls: outlook calendars not listed: {error}"));
                None
            }
        };
        let groups = match groups {
            Ok(listed) => Some(infos(listed, accounts.outlook_selected)),
            Err(error) => {
                crate::diagnostics::record(format!("calls: group calendars not listed: {error}"));
                None
            }
        };
        if mailbox.is_some() || groups.is_some() {
            mark_listed();
        }
        match store::merge_outlook_calendars(store, mailbox, groups) {
            Ok(merged) => accounts = merged,
            Err(error) => {
                crate::diagnostics::record(format!("calls: outlook calendars not saved: {error}"))
            }
        }
    }
    let selected: Vec<OtherCalendar> = accounts
        .outlook_calendars
        .iter()
        .filter(|info| info.selected)
        .map(|info| OtherCalendar {
            id: info.id.clone(),
            name: info.name.clone(),
            group: info.group,
            owned: false,
        })
        .collect();
    let mut events = Vec::new();
    let mut failed = 0;
    let mut first_error = None;
    for result in calendar.other_calendar_views(&selected, start, end).await {
        match result {
            Ok(found) => events.extend(found),
            Err(error) => {
                failed += 1;
                first_error.get_or_insert_with(|| error.to_string());
            }
        }
    }
    let failure = first_error.map(|error| failure_message(failed, selected.len(), &error));
    (events, failure)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_users_own_calendars_start_on() {
        let calendar = |id: &str, group, owned| OtherCalendar {
            id: id.into(),
            name: id.into(),
            group,
            owned,
        };
        let listed = vec![
            calendar("holidays", false, true),
            calendar("colleague", false, false),
            calendar("team", true, false),
        ];
        let on: Vec<bool> = infos(listed.clone(), true)
            .iter()
            .map(|info| info.selected)
            .collect();
        assert_eq!(on, [true, false, false]);
        assert!(infos(listed, false).iter().all(|info| !info.selected));
    }

    #[test]
    fn a_failure_line_counts_calendars_without_naming_them() {
        assert_eq!(
            failure_message(2, 3, "HTTP 403"),
            "2 of 3 calendars did not load: HTTP 403"
        );
    }
}
