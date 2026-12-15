use std::sync::Arc;

use chatsvc::{CreatedEvent, GoogleEventDraft, NewEvent, ShowAs};
use store::account::Account;
use store::{CalendarAccounts, CalendarProvider, CalendarRef, Store};

use super::launcher::CallLauncher;
use super::schedule::MeetingDraft;

/// Whether create must mint a Teams join URL before per-target inserts.
pub fn needs_join_first(accounts: &CalendarAccounts) -> bool {
    accounts
        .resolved_write_targets()
        .iter()
        .any(|target| target.provider != CalendarProvider::Outlook)
}

/// Write targets used for New meeting (home + extras, de-duplicated).
pub fn create_targets(accounts: &CalendarAccounts) -> Vec<CalendarRef> {
    accounts.resolved_write_targets()
}

/// Format a partial-failure notice when the join link exists but a target failed.
pub fn partial_create_notice(join_url: &str, failed: &[String]) -> String {
    app_base::ui_locale::tr_with(
        "calls.meeting.partial_create",
        &[("calendars", failed.join(", ").as_str()), ("url", join_url)],
    )
}

pub async fn create_across_targets(
    launcher: Arc<CallLauncher>,
    draft: MeetingDraft,
    mut accounts: CalendarAccounts,
    teams_account: Account,
    store: Arc<Store>,
    log: app_base::diagnostics::SessionDiagnostics,
) -> Result<CreatedEvent, String> {
    if !needs_join_first(&accounts) {
        return launcher.create_meeting(draft).await;
    }
    let event = launcher.resolve_new_event(draft).await?;
    let join_url = launcher.create_meet_now(&event.subject).await?;
    let targets = create_targets(&accounts);
    let outlook_invites = targets
        .iter()
        .any(|target| target.provider == CalendarProvider::Outlook);
    let mut failed = Vec::new();
    let mut first_id = String::new();
    for target in targets {
        match write_target(
            launcher.as_ref(),
            &log,
            &teams_account,
            store.as_ref(),
            &mut accounts,
            &target,
            &event,
            &join_url,
            outlook_invites,
        )
        .await
        {
            Ok(id) => {
                if first_id.is_empty() {
                    first_id = id;
                }
            }
            Err(error) => failed.push(format!("{} ({error})", target.key())),
        }
    }
    let _ = store::save_calendar_accounts(&store, &accounts);
    if !failed.is_empty() {
        log.record(partial_create_notice(&join_url, &failed));
        if first_id.is_empty() {
            return Err(partial_create_notice(&join_url, &failed));
        }
    }
    Ok(CreatedEvent {
        id: if first_id.is_empty() {
            join_url.clone()
        } else {
            first_id
        },
        join_url: Some(join_url),
    })
}

async fn write_target(
    launcher: &CallLauncher,
    log: &app_base::diagnostics::SessionDiagnostics,
    teams_account: &Account,
    store: &Store,
    accounts: &mut CalendarAccounts,
    target: &CalendarRef,
    event: &NewEvent,
    join_url: &str,
    outlook_invites: bool,
) -> Result<String, String> {
    match target.provider {
        CalendarProvider::Outlook => launcher
            .create_meeting_with_join(event.clone(), join_url)
            .await
            .map(|created| created.id),
        CalendarProvider::Google => {
            let calendar_id = if target.calendar_id.is_empty() {
                "primary"
            } else {
                target.calendar_id.as_str()
            };
            let mut draft = GoogleEventDraft::from(event);
            draft.join_url = Some(join_url.to_owned());
            crate::google_calendar_sync::insert_google_event(
                log,
                teams_account,
                store,
                accounts,
                &target.account_id,
                calendar_id,
                &draft,
            )
            .await
            .map_err(|error| crate::google_calendar_sync::localize_error(&error))?;
            Ok(format!("google:{}:{}", target.account_id, calendar_id))
        }
        CalendarProvider::CalDav => {
            let attendees: Vec<String> = event
                .attendees
                .iter()
                .map(|attendee| attendee.address.clone())
                .collect();
            let mut draft = crate::caldav_sync::draft_from_meeting(
                &event.subject,
                event.start,
                event.end,
                Some(join_url),
                &attendees,
                !outlook_invites,
                event.repeat,
            );
            draft.transparent = event.show_as == ShowAs::Free;
            crate::caldav_sync::insert_caldav_event(
                accounts,
                &target.account_id,
                &target.calendar_id,
                &draft,
            )
            .await?;
            Ok(format!(
                "caldav:{}:{}",
                target.account_id, target.calendar_id
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use store::{CalendarRef, GoogleAccount, GoogleCalendarInfo, GoogleTokenSet};

    use super::*;

    fn google_home() -> CalendarAccounts {
        let mut accounts = CalendarAccounts::default();
        accounts.home = CalendarRef::google("g1", "primary");
        accounts.google_accounts.push(GoogleAccount {
            id: "g1".into(),
            email: "joe@example.com".into(),
            calendars: vec![GoogleCalendarInfo {
                id: "primary".into(),
                summary: "Joe".into(),
                selected: true,
                primary: true,
            }],
            tokens: GoogleTokenSet::default(),
        });
        accounts
    }

    #[test]
    fn outlook_only_home_keeps_one_step() {
        let accounts = CalendarAccounts::default();
        assert!(!needs_join_first(&accounts));
        assert_eq!(create_targets(&accounts).len(), 1);
        assert_eq!(
            create_targets(&accounts)[0].provider,
            CalendarProvider::Outlook
        );
    }

    #[test]
    fn google_home_needs_join_first() {
        assert!(needs_join_first(&google_home()));
    }

    #[test]
    fn caldav_only_home_needs_join_first() {
        let mut accounts = CalendarAccounts::default();
        accounts.home = CalendarRef::caldav("c1", "/cal/");
        assert!(needs_join_first(&accounts));
    }

    #[test]
    fn outlook_home_with_google_extra_needs_join_first() {
        let mut accounts = CalendarAccounts::default();
        accounts
            .write_targets
            .push(CalendarRef::google("g1", "primary"));
        assert!(needs_join_first(&accounts));
        assert_eq!(create_targets(&accounts).len(), 2);
    }

    #[test]
    fn partial_notice_keeps_join_url() {
        let notice = partial_create_notice(
            "https://teams.microsoft.com/l/meetup-join/x",
            &["Google:primary".into()],
        );
        assert!(notice.contains("teams.microsoft.com"));
        assert!(notice.contains("Google:primary"));
    }
}
