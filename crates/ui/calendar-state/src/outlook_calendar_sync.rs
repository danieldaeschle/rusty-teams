//! The Outlook mailbox's other calendars and the Microsoft 365 group calendars.

use app_base::diagnostics::SessionDiagnostics;
use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use chatsvc::{Calendar, CalendarEvent, OtherCalendar, missing_permission};
use chrono::{DateTime, Utc};
use store::{OutlookCalendarInfo, Store};

/// The list of calendars changes rarely: ask again at most this often.
const LIST_REFRESH: Duration = Duration::from_secs(10 * 60);

/// A week seen a moment ago is not asked for again: going back and forth stays quiet.
const VIEW_CACHE: Duration = Duration::from_secs(2 * 60);

/// When each account last got a list.
static LAST_LIST: Mutex<BTreeMap<String, Instant>> = Mutex::new(BTreeMap::new());

/// Account, calendar id, group, range start and end (Unix seconds).
type ViewKey = (String, String, bool, i64, i64);

static VIEWS: Mutex<Option<HashMap<ViewKey, (Instant, Vec<CalendarEvent>)>>> = Mutex::new(None);

/// The signed-in user's id. A store opened for another account after a switch may reuse the
/// old store's address, so the address alone could serve the old account's list and events.
fn account_key(store: &Store) -> String {
    store
        .meta("me_user_id")
        .ok()
        .flatten()
        .unwrap_or_else(|| format!("store-{:p}", std::ptr::from_ref(store)))
}

/// True when this store's list was never read, or was read more than `LIST_REFRESH` ago.
fn list_due(account: &str) -> bool {
    LAST_LIST
        .lock()
        .map(|last| {
            !last
                .get(account)
                .is_some_and(|listed| listed.elapsed() < LIST_REFRESH)
        })
        .unwrap_or(true)
}

/// Only a list that came back waits for the next refresh. A failed one is asked again on the
/// next load, so a sign-in that was not ready yet does not hide the calendars for ten minutes.
fn mark_listed(account: &str) {
    if let Ok(mut last) = LAST_LIST.lock() {
        last.insert(account.to_owned(), Instant::now());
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

/// The fresh list, or `None` to keep the calendars listed before, with their check boxes.
/// The flag is true when the list counts as read: it came back, or Graph refused it for lack
/// of permission. A refused list is not asked again on every load and shows no banner; a grant
/// that comes back later finds the user's choices still there.
fn listed_or_kept(
    listed: chatsvc::Result<Vec<OtherCalendar>>,
    what: &str,
    outlook_on: bool,
    log: &SessionDiagnostics,
) -> (Option<Vec<OutlookCalendarInfo>>, bool) {
    match listed {
        Ok(listed) => (Some(infos(listed, outlook_on)), true),
        Err(error) if missing_permission(&error) => {
            log.record(format!("calls: {what} kept, no permission: {error}"));
            (None, true)
        }
        Err(error) => {
            log.record(format!("calls: {what} not listed: {error}"));
            (None, false)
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
    log: &SessionDiagnostics,
) -> (Vec<CalendarEvent>, Option<String>) {
    let account = account_key(store);
    let mut accounts = store::load_calendar_accounts(store);
    let relisting = list_due(&account);
    if relisting {
        let (mailbox, groups) =
            tokio::join!(calendar.mailbox_calendars(), calendar.group_calendars());
        let (mailbox, mailbox_read) =
            listed_or_kept(mailbox, "outlook calendars", accounts.outlook_selected, log);
        let (groups, groups_read) =
            listed_or_kept(groups, "group calendars", accounts.outlook_selected, log);
        if mailbox_read || groups_read {
            mark_listed(&account);
        }
        log.record(list_summary(mailbox.as_deref(), groups.as_deref()));
        match store::merge_outlook_calendars(store, mailbox, groups) {
            Ok(merged) => accounts = merged,
            Err(error) => log.record(format!("calls: outlook calendars not saved: {error}")),
        }
    }
    let key = |info: &OutlookCalendarInfo| -> ViewKey {
        (
            account.clone(),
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
        // A refused calendar is asked again only with a new list, not on every load.
        .filter(|info| info.selected && (!info.no_access || relisting))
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
    // (id, group, no access) for the calendars that answered or were refused.
    let mut access = Vec::new();
    let results = calendar.other_calendar_views(&calendars, start, end).await;
    for (info, result) in wanted.iter().zip(results) {
        match result {
            Ok(found) => {
                remember_view(key(info), &found);
                events.extend(found);
                access.push((info.id.clone(), info.group, false));
            }
            Err(error) if missing_permission(&error) => {
                log.record(format!(
                    "calls: a calendar left out, no permission: {error}"
                ));
                access.push((info.id.clone(), info.group, true));
            }
            Err(error) => {
                failed += 1;
                first_error.get_or_insert_with(|| error.to_string());
            }
        }
    }
    if let Err(error) = store::set_outlook_calendar_access(store, &access) {
        log.record(format!("calls: calendar access not saved: {error}"));
    }
    if !calendars.is_empty() {
        log.record(format!(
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
        mark_listed("user-1");
        assert!(!list_due("user-1"));
        assert!(list_due("user-2"));
        mark_listed("user-2");
        assert!(!list_due("user-1"), "two accounts at once");
    }

    #[test]
    fn the_key_is_the_signed_in_user_once_known() {
        let store = Store::open_in_memory().unwrap();
        assert!(account_key(&store).starts_with("store-"));
        store.set_meta("me_user_id", "user-1").unwrap();
        assert_eq!(account_key(&store), "user-1");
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
