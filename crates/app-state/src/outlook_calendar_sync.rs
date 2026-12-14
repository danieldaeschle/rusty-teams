//! The Outlook mailbox's other calendars and the Microsoft 365 group calendars.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use chatsvc::{Calendar, CalendarEvent, OtherCalendar};
use chrono::{DateTime, Utc};
use store::{OutlookCalendarInfo, Store};

/// The list of calendars changes rarely: ask again at most this often.
const LIST_REFRESH: Duration = Duration::from_secs(10 * 60);

static LAST_LIST: Mutex<Option<Instant>> = Mutex::new(None);

/// True once per `LIST_REFRESH`, and on the first call.
fn list_due() -> bool {
    let Ok(mut last) = LAST_LIST.lock() else {
        return true;
    };
    if last.is_some_and(|listed| listed.elapsed() < LIST_REFRESH) {
        return false;
    }
    *last = Some(Instant::now());
    true
}

fn infos(listed: Vec<OtherCalendar>) -> Vec<OutlookCalendarInfo> {
    listed
        .into_iter()
        .map(|calendar| OutlookCalendarInfo::new(calendar.id, calendar.name, calendar.group))
        .collect()
}

/// Events of every selected other calendar. A calendar that fails leaves a message and does
/// not hide the others. A failed list keeps the calendars listed before.
pub async fn fetch_other_outlook_events(
    calendar: &Calendar,
    store: &Store,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> (Vec<CalendarEvent>, Vec<String>) {
    let mut accounts = store::load_calendar_accounts(store);
    if list_due() {
        let mailbox = match calendar.mailbox_calendars().await {
            Ok(listed) => Some(infos(listed)),
            Err(error) => {
                crate::diagnostics::record(format!("calls: outlook calendars not listed: {error}"));
                None
            }
        };
        let groups = match calendar.group_calendars().await {
            Ok(listed) => Some(infos(listed)),
            Err(error) => {
                crate::diagnostics::record(format!("calls: group calendars not listed: {error}"));
                None
            }
        };
        match store::merge_outlook_calendars(store, mailbox, groups) {
            Ok(merged) => accounts = merged,
            Err(error) => {
                crate::diagnostics::record(format!("calls: outlook calendars not saved: {error}"))
            }
        }
    }
    let mut events = Vec::new();
    let mut failures = Vec::new();
    for info in accounts
        .outlook_calendars
        .iter()
        .filter(|info| info.selected)
    {
        let other = OtherCalendar {
            id: info.id.clone(),
            name: info.name.clone(),
            group: info.group,
        };
        match calendar.other_calendar_view(&other, start, end).await {
            Ok(found) => events.extend(found),
            Err(error) => failures.push(format!("{}: {error}", info.name)),
        }
    }
    (events, failures)
}
