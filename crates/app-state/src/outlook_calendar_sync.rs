//! The Outlook mailbox's other calendars and the Microsoft 365 group calendars.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chatsvc::{Calendar, CalendarEvent, OtherCalendar, missing_permission};
use chrono::{DateTime, Utc};
use store::{OutlookCalendarInfo, Store};

/// The list of calendars changes rarely: ask again at most this often.
const LIST_REFRESH: Duration = Duration::from_secs(10 * 60);

/// A week seen a moment ago is not asked for again: going back and forth stays quiet.
const VIEW_CACHE: Duration = Duration::from_secs(2 * 60);

/// When each account's store last got a list. Keyed by store, so another account lists at once.
static LAST_LIST: Mutex<Option<(usize, Instant)>> = Mutex::new(None);

/// Store, calendar id, group, range start and end (Unix seconds).
type ViewKey = (usize, String, bool, i64, i64);

static VIEWS: Mutex<Option<HashMap<ViewKey, (Instant, Vec<CalendarEvent>)>>> = Mutex::new(None);

fn store_key(store: &Store) -> usize {
    std::ptr::from_ref(store) as usize
}

/// True when this store's list was never read, or was read more than `LIST_REFRESH` ago.
fn list_due(store: usize) -> bool {
    LAST_LIST
        .lock()
        .map(|last| {
            !last.is_some_and(|(listed_for, listed)| {
                listed_for == store && listed.elapsed() < LIST_REFRESH
            })
        })
        .unwrap_or(true)
}

/// Only a list that came back waits for the next refresh. A failed one is asked again on the
/// next load, so a sign-in that was not ready yet does not hide the calendars for ten minutes.
fn mark_listed(store: usize) {
    if let Ok(mut last) = LAST_LIST.lock() {
        *last = Some((store, Instant::now()));
    }
}

fn cached_view(key: &ViewKey) -> Option<Vec<CalendarEvent>> {
    let views = VIEWS.lock().ok()?;
    let (saved, events) = views.as_ref()?.get(key)?;
    (saved.elapsed() < VIEW_CACHE).then(|| events.clone())
}

fn remember_view(key: ViewKey, events: &[CalendarEvent]) {
    if let Ok(mut views) = VIEWS.lock() {
        let views = views.get_or_insert_with(HashMap::new);
        views.retain(|_, (saved, _)| saved.elapsed() < VIEW_CACHE);
        views.insert(key, (Instant::now(), events.to_vec()));
    }
}

/// A list Graph refused for lack of consent is empty: the section hides without a banner.
/// Any other failure keeps the calendars listed before (`None`).
fn listed_or_hidden(
    listed: chatsvc::Result<Vec<OtherCalendar>>,
    what: &str,
    outlook_on: bool,
) -> Option<Vec<OutlookCalendarInfo>> {
    match listed {
        Ok(listed) => Some(infos(listed, outlook_on)),
        Err(error) if missing_permission(&error) => {
            crate::diagnostics::record(format!("calls: {what} hidden, no permission: {error}"));
            Some(Vec::new())
        }
        Err(error) => {
            crate::diagnostics::record(format!("calls: {what} not listed: {error}"));
            None
        }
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
            info.shared = !calendar.owned && !calendar.group;
            info
        })
        .collect()
}

/// Counts only: names can name a private team.
fn list_summary(
    mailbox: Option<&[OutlookCalendarInfo]>,
    groups: Option<&[OutlookCalendarInfo]>,
) -> String {
    let count = |list: Option<&[OutlookCalendarInfo]>| {
        list.map_or_else(|| "kept".to_owned(), |list| list.len().to_string())
    };
    let shared = mailbox.map_or(0, |list| list.iter().filter(|info| info.shared).count());
    format!(
        "calls: other calendars listed: mailbox {} ({shared} shared), groups {}",
        count(mailbox),
        count(groups)
    )
}

/// One line for every calendar that did not load. Calendar names stay out: they can name a
/// private team, and the line goes to the diagnostics log.
fn failure_message(failed: usize, total: usize, first: &str) -> String {
    format!("{failed} of {total} calendars did not load: {first}")
}

/// Events of every selected other calendar, a few at a time, from the cache when the same
/// range was loaded a moment ago. A calendar that fails does not hide the others; all failures
/// make one message. A calendar the token may not read is left out without a message. A failed
/// list keeps the calendars listed before.
pub async fn fetch_other_outlook_events(
    calendar: &Calendar,
    store: &Store,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> (Vec<CalendarEvent>, Option<String>) {
    let store_id = store_key(store);
    let mut accounts = store::load_calendar_accounts(store);
    if list_due(store_id) {
        let (mailbox, groups) =
            tokio::join!(calendar.mailbox_calendars(), calendar.group_calendars());
        let mailbox = listed_or_hidden(mailbox, "outlook calendars", accounts.outlook_selected);
        let groups = listed_or_hidden(groups, "group calendars", accounts.outlook_selected);
        if mailbox.is_some() || groups.is_some() {
            mark_listed(store_id);
        }
        crate::diagnostics::record(list_summary(mailbox.as_deref(), groups.as_deref()));
        match store::merge_outlook_calendars(store, mailbox, groups) {
            Ok(merged) => accounts = merged,
            Err(error) => {
                crate::diagnostics::record(format!("calls: outlook calendars not saved: {error}"))
            }
        }
    }
    let key = |info: &OutlookCalendarInfo| -> ViewKey {
        (
            store_id,
            info.id.clone(),
            info.group,
            start.timestamp(),
            end.timestamp(),
        )
    };
    let mut events = Vec::new();
    let mut wanted = Vec::new();
    for info in accounts
        .outlook_calendars
        .iter()
        .filter(|info| info.selected)
    {
        match cached_view(&key(info)) {
            Some(cached) => events.extend(cached),
            None => wanted.push(info),
        }
    }
    let calendars: Vec<OtherCalendar> = wanted
        .iter()
        .map(|info| OtherCalendar {
            id: info.id.clone(),
            name: info.name.clone(),
            group: info.group,
            owned: !info.shared,
        })
        .collect();
    let mut failed = 0;
    let mut first_error = None;
    let results = calendar.other_calendar_views(&calendars, start, end).await;
    for (info, result) in wanted.iter().zip(results) {
        match result {
            Ok(found) => {
                remember_view(key(info), &found);
                events.extend(found);
            }
            Err(error) if missing_permission(&error) => crate::diagnostics::record(format!(
                "calls: a calendar left out, no permission: {error}"
            )),
            Err(error) => {
                failed += 1;
                first_error.get_or_insert_with(|| error.to_string());
            }
        }
    }
    if !calendars.is_empty() {
        crate::diagnostics::record(format!(
            "calls: other calendars: {} asked, {failed} failed, {} events",
            calendars.len(),
            events.len()
        ));
    }
    let failure = first_error.map(|error| failure_message(failed, calendars.len(), &error));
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
    fn another_account_lists_its_calendars_at_once() {
        mark_listed(1);
        assert!(!list_due(1));
        assert!(list_due(2));
    }

    #[test]
    fn a_colleagues_calendar_is_read_as_shared() {
        let listed = vec![OtherCalendar {
            id: "megan".into(),
            name: "Megan".into(),
            group: false,
            owned: false,
        }];
        assert!(infos(listed, true)[0].shared);
    }

    #[test]
    fn a_failure_line_counts_calendars_without_naming_them() {
        assert_eq!(
            failure_message(2, 3, "HTTP 403"),
            "2 of 3 calendars did not load: HTTP 403"
        );
    }
}
