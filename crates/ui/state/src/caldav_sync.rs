use app_base::ui_locale::{tr, tr_with};
use chrono::{DateTime, Utc};
use store::{CalDavAccount, CalDavCalendarInfo, CalendarAccounts};
use uuid::Uuid;

use chatsvc::{
    CalDavClient, CalDavEventDraft, CalendarEvent, Reply, discover_caldav, href_from_object_id,
    new_event_uid, partstat_for_reply,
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
        let calendars: Vec<(String, String)> = account
            .calendars
            .iter()
            .filter(|calendar| calendar.selected)
            .map(|calendar| (calendar.id.clone(), calendar.summary.clone()))
            .collect();
        for (calendar_id, calendar_name) in calendars {
            match client
                .fetch_events(&calendar_id, &account_id, Some(&calendar_name), start, end)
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

pub async fn respond_caldav_event(
    accounts: &mut CalendarAccounts,
    account_id: &str,
    href: &str,
    reply: Reply,
) -> Result<bool, String> {
    let account = accounts
        .caldav_account(account_id)
        .ok_or_else(|| tr("state.calendar.caldav_account_missing"))?;
    let password = load_password_async(account_id.to_owned()).await?;
    let mailto = account
        .user_addresses
        .iter()
        .find(|addr| addr.to_ascii_lowercase().contains('@'))
        .cloned()
        .or_else(|| {
            account
                .username
                .contains('@')
                .then(|| format!("mailto:{}", account.username))
        })
        .ok_or_else(|| tr("state.calendar.caldav_address_missing"))?;
    let notified = account.schedule_outbox.is_some();
    let client = CalDavClient::new(&account.username, password).map_err(|e| e.to_string())?;
    let href = href_from_object_id(href).to_owned();
    client
        .update_partstat(&href, None, &mailto, partstat_for_reply(reply))
        .await
        .map_err(|e| e.to_string())?;
    Ok(notified)
}

pub async fn delete_caldav_event(
    accounts: &mut CalendarAccounts,
    account_id: &str,
    object_id: &str,
    series: bool,
    occurrence_start: DateTime<Utc>,
) -> Result<(), String> {
    let account = accounts
        .caldav_account(account_id)
        .ok_or_else(|| tr("state.calendar.caldav_account_missing"))?;
    let password = load_password_async(account_id.to_owned()).await?;
    let client = CalDavClient::new(&account.username, password).map_err(|e| e.to_string())?;
    let href = href_from_object_id(object_id);
    if series {
        client
            .exclude_occurrence(href, occurrence_start, None)
            .await
            .map_err(|e| e.to_string())
    } else {
        client.delete(href, None).await.map_err(|e| e.to_string())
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
