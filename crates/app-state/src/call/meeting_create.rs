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

/// RFC 6638: a calendar without a schedule-outbox stores the event and sends nothing.
pub fn caldav_can_send_invites(schedule_outbox: Option<&str>) -> bool {
    schedule_outbox.is_some_and(|url| !url.is_empty())
}

/// CalDAV owns invitations only when Outlook is not among the write targets.
pub fn caldav_invite_blocked(
    outlook_invites: bool,
    attendee_count: usize,
    schedule_outbox: Option<&str>,
) -> bool {
    !outlook_invites && attendee_count > 0 && !caldav_can_send_invites(schedule_outbox)
}

/// Warn only when nobody who can invite actually wrote the event.
pub fn invitations_unsent(attendee_count: usize, invited: bool, caldav_save_only: bool) -> bool {
    attendee_count > 0 && !invited && caldav_save_only
}

/// After a successful save, invitations are missing when nobody who can invite wrote.
pub fn invitations_missing(attendee_count: usize, invited: bool) -> bool {
    attendee_count > 0 && !invited
}

pub fn caldav_save_only_notice(join_url: &str) -> String {
    app_base::ui_locale::tr_with("calls.meeting.caldav_save_only", &[("url", join_url)])
}

pub fn invites_unsent_notice(join_url: &str) -> String {
    app_base::ui_locale::tr_with("calls.meeting.invites_unsent", &[("url", join_url)])
}

pub fn create_warning(
    join_url: &str,
    attendee_count: usize,
    invited: bool,
    caldav_save_only: bool,
) -> Option<String> {
    if invitations_unsent(attendee_count, invited, caldav_save_only) {
        Some(caldav_save_only_notice(join_url))
    } else if invitations_missing(attendee_count, invited) {
        Some(invites_unsent_notice(join_url))
    } else {
        None
    }
}

pub struct CreatedAcrossTargets {
    pub event: CreatedEvent,
    pub warning: Option<String>,
}

pub async fn create_across_targets(
    launcher: Arc<CallLauncher>,
    draft: MeetingDraft,
    mut accounts: CalendarAccounts,
    teams_account: Account,
    store: Arc<Store>,
) -> Result<CreatedAcrossTargets, String> {
    if !needs_join_first(&accounts) {
        return launcher
            .create_meeting(draft)
            .await
            .map(|event| CreatedAcrossTargets {
                event,
                warning: None,
            });
    }
    let event = launcher.resolve_new_event(draft).await?;
    let join_url = launcher.create_meet_now(&event.subject).await?;
    let targets = create_targets(&accounts);
    let outlook_invites = targets
        .iter()
        .any(|target| target.provider == CalendarProvider::Outlook);
    let mut failed = Vec::new();
    let mut first_id = String::new();
    let mut invited = false;
    let mut caldav_save_only = false;
    for target in targets {
        match write_target(
            launcher.as_ref(),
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
            Ok(written) => {
                if first_id.is_empty() {
                    first_id = written.id;
                }
                invited |= written.invited;
                caldav_save_only |= written.caldav_save_only;
            }
            Err(error) => failed.push(format!("{} ({error})", target.key())),
        }
    }
    let _ = store::save_calendar_accounts(&store, &accounts);
    if !failed.is_empty() {
        crate::diagnostics::record(partial_create_notice(&join_url, &failed));
        if first_id.is_empty() {
            return Err(partial_create_notice(&join_url, &failed));
        }
    }
    let warning = create_warning(&join_url, event.attendees.len(), invited, caldav_save_only);
    if let Some(warning) = &warning {
        crate::diagnostics::record(warning);
    }
    Ok(CreatedAcrossTargets {
        event: CreatedEvent {
            id: if first_id.is_empty() {
                join_url.clone()
            } else {
                first_id
            },
            join_url: Some(join_url),
        },
        warning,
    })
}

struct WrittenTarget {
    id: String,
    invited: bool,
    caldav_save_only: bool,
}

async fn write_target(
    launcher: &CallLauncher,
    teams_account: &Account,
    store: &Store,
    accounts: &mut CalendarAccounts,
    target: &CalendarRef,
    event: &NewEvent,
    join_url: &str,
    outlook_invites: bool,
) -> Result<WrittenTarget, String> {
    match target.provider {
        CalendarProvider::Outlook => launcher
            .create_meeting_with_join(event.clone(), join_url)
            .await
            .map(|created| WrittenTarget {
                id: created.id,
                invited: true,
                caldav_save_only: false,
            }),
        CalendarProvider::Google => {
            let calendar_id = if target.calendar_id.is_empty() {
                "primary"
            } else {
                target.calendar_id.as_str()
            };
            let mut draft = GoogleEventDraft::from(event);
            draft.join_url = Some(join_url.to_owned());
            crate::google_calendar_sync::insert_google_event(
                teams_account,
                store,
                accounts,
                &target.account_id,
                calendar_id,
                &draft,
            )
            .await
            .map_err(|error| crate::google_calendar_sync::localize_error(&error))?;
            Ok(WrittenTarget {
                id: format!("google:{}:{}", target.account_id, calendar_id),
                invited: true,
                caldav_save_only: false,
            })
        }
        CalendarProvider::CalDav => {
            let attendees: Vec<String> = event
                .attendees
                .iter()
                .map(|attendee| attendee.address.clone())
                .collect();
            let schedule_outbox = accounts
                .caldav_account(&target.account_id)
                .and_then(|account| account.schedule_outbox.as_deref());
            let caldav_save_only =
                caldav_invite_blocked(outlook_invites, attendees.len(), schedule_outbox);
            let invited = !outlook_invites
                && !attendees.is_empty()
                && caldav_can_send_invites(schedule_outbox);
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
            Ok(WrittenTarget {
                id: format!("caldav:{}:{}", target.account_id, target.calendar_id),
                invited,
                caldav_save_only,
            })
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

    #[test]
    fn caldav_without_an_outbox_cannot_invite() {
        assert!(!caldav_can_send_invites(None));
        assert!(!caldav_can_send_invites(Some("")));
        assert!(caldav_can_send_invites(Some("/dav/outbox/")));
        assert!(caldav_invite_blocked(false, 1, None));
        assert!(!caldav_invite_blocked(false, 1, Some("/dav/outbox/")));
        assert!(!caldav_invite_blocked(false, 0, None));
        assert!(!caldav_invite_blocked(true, 1, None));
        assert!(invitations_unsent(1, false, true));
        assert!(!invitations_unsent(1, true, true));
        assert!(!invitations_unsent(0, false, true));
        assert!(!invitations_unsent(1, false, false));
        assert!(invitations_missing(1, false));
        assert!(!invitations_missing(1, true));
        assert!(!invitations_missing(0, false));
    }

    #[test]
    fn save_only_notice_keeps_join_url() {
        let notice = caldav_save_only_notice("https://teams.microsoft.com/l/meetup-join/x");
        assert!(notice.contains("teams.microsoft.com"));
    }

    #[test]
    fn failed_outlook_write_warns_that_invites_were_not_sent() {
        let url = "https://teams.microsoft.com/l/meetup-join/x";
        let warning = create_warning(url, 1, false, false).expect("warning");
        assert!(warning.contains("teams.microsoft.com"));
        assert!(create_warning(url, 1, true, false).is_none());
        let save_only = create_warning(url, 1, false, true).expect("save-only");
        assert!(save_only.contains("teams.microsoft.com"));
        assert_ne!(warning, save_only);
    }
}
