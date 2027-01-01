use app_base::ui_locale::{tr, tr_with};
use chrono::{DateTime, Utc};
use store::{CalDavAccount, CalDavCalendarInfo, CalendarAccounts};
use uuid::Uuid;

use chatsvc::{
    AnswerFor, CalDavClient, CalDavEventDraft, CalendarEvent, Reply, discover_caldav,
    href_from_object_id, new_event_uid, occurrence_from_object_id, partstat_for_reply,
};

use crate::caldav_credentials::{load_password_async, store_password_async};

/// Signs in and keeps the password. The caller stores the account.
pub async fn connect_caldav(
    url: &str,
    username: &str,
    password: &str,
) -> Result<CalDavAccount, String> {
    let url = normalize_url(url)?;
    let client = CalDavClient::new(username, password).map_err(|e| e.to_string())?;
    let discovered = discover_caldav(&client, &url)
        .await
        .map_err(|e| e.to_string())?;
    let listed = client
        .list_calendars(&discovered.home_set)
        .await
        .map_err(|e| e.to_string())?;
    if listed.is_empty() {
        return Err(app_base::ui_locale::tr(
            "state.calendar.caldav_no_calendars",
        ));
    }
    let id = Uuid::new_v4().to_string();
    store_password_async(id.clone(), password.to_owned()).await?;
    Ok(CalDavAccount {
        id,
        url,
        username: username.to_owned(),
        display_name: username.to_owned(),
        calendars: listed
            .into_iter()
            .map(|calendar| CalDavCalendarInfo {
                id: calendar.href,
                summary: calendar.summary,
                selected: true,
                writable: calendar.writable,
                color: calendar.color,
            })
            .collect(),
        user_addresses: discovered.user_addresses,
        schedule_outbox: discovered.schedule_outbox,
    })
}

/// Events plus per-calendar failure messages. One bad calendar does not drop the rest.
pub async fn fetch_caldav_events(
    accounts: &mut CalendarAccounts,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
) -> Result<(Vec<CalendarEvent>, Vec<String>), String> {
    let mut all = Vec::new();
    let mut failures = Vec::new();
    for index in 0..accounts.caldav_accounts.len() {
        let account = &accounts.caldav_accounts[index];
        let password = match load_password_async(account.id.clone()).await {
            Ok(password) => password,
            Err(error) => {
                failures.push(tr_with(
                    "state.calendar.caldav_password_missing",
                    &[("user", account.username.as_str()), ("error", &error)],
                ));
                continue;
            }
        };
        let client = match CalDavClient::new(&account.username, &password) {
            Ok(client) => client,
            Err(error) => {
                failures.push(format!("CalDAV {}: {error}", account.username));
                continue;
            }
        };
        let account_id = account.id.clone();
        let addresses = own_addresses(account);
        let calendars: Vec<(String, String)> = account
            .calendars
            .iter()
            .filter(|calendar| calendar.selected)
            .map(|calendar| (calendar.id.clone(), calendar.summary.clone()))
            .collect();
        for (calendar_id, calendar_name) in calendars {
            match client
                .fetch_events(
                    &calendar_id,
                    &account_id,
                    Some(&calendar_name),
                    &addresses,
                    start,
                    end,
                )
                .await
            {
                Ok(events) => all.extend(events.into_iter().map(|item| item.event)),
                Err(error) => failures.push(format!("CalDAV {calendar_name}: {error}")),
            }
        }
    }
    Ok((all, failures))
}

pub async fn insert_caldav_event(
    accounts: &mut CalendarAccounts,
    account_id: &str,
    calendar_id: &str,
    draft: &CalDavEventDraft,
) -> Result<(), String> {
    let account = accounts
        .caldav_account(account_id)
        .ok_or_else(|| tr("state.calendar.caldav_account_missing"))?;
    let password = load_password_async(account_id.to_owned()).await?;
    let client = CalDavClient::new(&account.username, password).map_err(|e| e.to_string())?;
    client
        .put_event(calendar_id, draft, Utc::now())
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// The addresses an invitation can name the account's owner by.
fn own_addresses(account: &CalDavAccount) -> Vec<String> {
    let username = Some(&account.username).filter(|name| name.contains('@'));
    account
        .user_addresses
        .iter()
        .chain(username)
        .cloned()
        .collect()
}

/// Why a change did not reach the calendar.
#[derive(Debug)]
pub struct WriteFailure {
    /// For the log: no address and no title.
    pub reason: String,
    /// What to tell the user instead of "could not": trying again will not help.
    pub notice: Option<String>,
}

impl From<String> for WriteFailure {
    fn from(reason: String) -> Self {
        Self {
            reason,
            notice: None,
        }
    }
}

impl From<chatsvc::Error> for WriteFailure {
    fn from(error: chatsvc::Error) -> Self {
        let unreadable = matches!(error, chatsvc::Error::UnreadableSeries);
        Self {
            reason: error.to_string(),
            notice: unreadable.then(|| tr("calls.meeting.err_caldav_series")),
        }
    }
}

/// Answers the event or the occurrence `object_id` names, or the whole series of it.
pub async fn respond_caldav_event(
    accounts: &mut CalendarAccounts,
    account_id: &str,
    object_id: &str,
    whole_series: bool,
    reply: Reply,
) -> Result<bool, WriteFailure> {
    let answer_for = match occurrence_from_object_id(object_id) {
        _ if whole_series => AnswerFor::Series { now: Utc::now() },
        Some(occurrence) => AnswerFor::Occurrence(occurrence),
        None => AnswerFor::Event,
    };
    let account = accounts
        .caldav_account(account_id)
        .ok_or_else(|| tr("state.calendar.caldav_account_missing"))?;
    let password = load_password_async(account_id.to_owned()).await?;
    let addresses = own_addresses(account);
    if addresses.is_empty() {
        return Err(tr("state.calendar.caldav_address_missing").into());
    }
    let notified = account.schedule_outbox.is_some();
    let client = CalDavClient::new(&account.username, password)?;
    client
        .update_partstat(
            href_from_object_id(object_id),
            answer_for,
            None,
            &addresses,
            partstat_for_reply(reply),
        )
        .await?;
    Ok(notified)
}

pub async fn delete_caldav_event(
    accounts: &mut CalendarAccounts,
    account_id: &str,
    object_id: &str,
) -> Result<(), WriteFailure> {
    let account = accounts
        .caldav_account(account_id)
        .ok_or_else(|| tr("state.calendar.caldav_account_missing"))?;
    let password = load_password_async(account_id.to_owned()).await?;
    let client = CalDavClient::new(&account.username, password)?;
    let href = href_from_object_id(object_id);
    if let Some(occurrence) = occurrence_from_object_id(object_id) {
        client
            .exclude_occurrence(href, occurrence, None)
            .await
            .map_err(WriteFailure::from)
    } else {
        client.delete(href, None).await.map_err(WriteFailure::from)
    }
}

pub fn draft_from_meeting(
    subject: &str,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    join_url: Option<&str>,
    attendees: &[String],
    include_attendees: bool,
    repeat: chatsvc::Repeat,
) -> CalDavEventDraft {
    CalDavEventDraft {
        uid: new_event_uid(),
        summary: subject.to_owned(),
        start,
        end,
        all_day: false,
        description: None,
        location: None,
        join_url: join_url.map(str::to_owned),
        attendees: if include_attendees {
            attendees.to_vec()
        } else {
            Vec::new()
        },
        repeat,
        sequence: 0,
        ..Default::default()
    }
}

fn is_this_computer(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Domain(name)) => name.eq_ignore_ascii_case("localhost"),
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => address.is_loopback(),
        None => false,
    }
}

fn normalize_url(url: &str) -> Result<String, String> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(app_base::ui_locale::tr("state.calendar.caldav_url_empty"));
    }
    let with_scheme = if trimmed.contains("://") {
        trimmed.to_owned()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = url::Url::parse(&with_scheme).map_err(|e| e.to_string())?;
    if parsed.username() != "" || parsed.password().is_some() {
        return Err(app_base::ui_locale::tr("state.calendar.url_credentials"));
    }
    if parsed.scheme() != "https" && !is_this_computer(&parsed) {
        return Err(app_base::ui_locale::tr("state.calendar.url_not_encrypted"));
    }
    Ok(parsed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_password_goes_only_to_an_encrypted_address_or_this_computer() {
        for (typed, url) in [
            ("cal.example.com/dav", "https://cal.example.com/dav"),
            ("https://cal.example.com/", "https://cal.example.com/"),
            ("http://localhost:5232/", "http://localhost:5232/"),
            ("http://127.0.0.1:5232/", "http://127.0.0.1:5232/"),
            ("http://[::1]:5232/", "http://[::1]:5232/"),
        ] {
            assert_eq!(normalize_url(typed).as_deref(), Ok(url));
        }
        for typed in [
            "http://cal.example.com/dav",
            "HTTP://192.168.1.4/",
            "http://localhost.example.com/",
            "ftp://cal.example.com/",
        ] {
            assert!(normalize_url(typed).is_err(), "{typed}");
        }
    }
}
