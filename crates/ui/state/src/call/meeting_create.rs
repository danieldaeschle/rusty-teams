use std::sync::Arc;

use chatsvc::caldav::new_event_uid;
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

/// What to tell the user when no calendar saved the event. A join link that was made works.
pub fn nothing_saved_notice(join_url: Option<&str>, failed: &[String]) -> String {
    match join_url {
        Some(join_url) => partial_create_notice(join_url, failed),
        None => not_saved_notice(failed),
    }
}

fn not_saved_notice(failed: &[String]) -> String {
    app_base::ui_locale::tr_with(
        "calls.meeting.err_calendars",
        &[("calendars", failed.join(", ").as_str())],
    )
}

/// What to tell the user about an event that some calendar saved: which ones did not, as they
/// may be the only ones with its category or guests, and what is wrong with the invitations.
pub fn saved_warning(failed: &[String], invitations: Option<String>) -> Option<String> {
    let not_saved = (!failed.is_empty()).then(|| not_saved_notice(failed));
    not_saved
        .into_iter()
        .chain(invitations)
        .reduce(|all, notice| format!("{all} {notice}"))
}

/// Format a partial-failure notice when the join link exists but a target failed.
pub fn partial_create_notice(join_url: &str, failed: &[String]) -> String {
    app_base::ui_locale::tr_with(
        "calls.meeting.partial_create",
        &[("calendars", failed.join(", ").as_str()), ("url", join_url)],
    )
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

/// Only Outlook books rooms for sure: a room usually refuses an invitation from outside the
/// organization, such as one sent by Google.
pub fn rooms_warning(join_url: &str, room_count: usize, outlook_written: bool) -> Option<String> {
    (room_count > 0 && !outlook_written).then(|| {
        app_base::ui_locale::tr_with("calls.meeting.rooms_not_booked", &[("url", join_url)])
    })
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
    let join_url = match event.options.teams_meeting {
        true => Some(launcher.create_meet_now(&event.subject).await?),
        false => None,
    };
    // What the notices call the event by: its link, or its title without one.
    let reference = join_url.clone().unwrap_or_else(|| event.subject.clone());
    let targets = outlook_first(create_targets(&accounts));
    let mut failed = Vec::new();
    let mut first_id = String::new();
    let mut uid = None;
    let mut invited = false;
    let mut caldav_save_only = false;
    let mut outlook_written = false;
    for target in targets {
        match write_target(
            launcher.as_ref(),
            &teams_account,
            store.as_ref(),
            &mut accounts,
            &target,
            &event,
            join_url.as_deref(),
            SharedCopy {
                outlook_invites: outlook_written,
                uid: join_url
                    .is_none()
                    .then(|| uid.get_or_insert_with(new_event_uid).clone()),
            },
        )
        .await
        {
            Ok(written) => {
                if target.provider == CalendarProvider::Outlook {
                    uid = written.ical_uid;
                }
                if first_id.is_empty() {
                    first_id = written.id;
                }
                outlook_written |= target.provider == CalendarProvider::Outlook;
                invited |= written.invited;
                caldav_save_only |= written.caldav_save_only;
            }
            Err(error) => failed.push(format!("{} ({error})", target.key())),
        }
    }
    let _ = store::save_calendar_accounts(&store, &accounts);
    if !failed.is_empty() {
        crate::diagnostics::record("meeting creation: one or more calendar targets failed");
        if first_id.is_empty() {
            return Err(nothing_saved_notice(join_url.as_deref(), &failed));
        }
    }
    let invitations = event.attendees.len() + event.optional_attendees.len() + event.rooms.len();
    let invitations_warning = create_warning(&reference, invitations, invited, caldav_save_only)
        .or_else(|| rooms_warning(&reference, event.rooms.len(), outlook_written));
    if invitations_warning.is_some() {
        crate::diagnostics::record("meeting created without sending invitations");
    }
    let warning = saved_warning(&failed, invitations_warning);
    Ok(CreatedAcrossTargets {
        event: CreatedEvent {
            id: if first_id.is_empty() {
                reference
            } else {
                first_id
            },
            join_url,
            ical_uid: uid,
        },
        warning,
    })
}

/// Outlook goes first: only what it saved counts, for the guests in the other copies and for the
/// UID they share.
fn outlook_first(mut targets: Vec<CalendarRef>) -> Vec<CalendarRef> {
    targets.sort_by_key(|target| target.provider != CalendarProvider::Outlook);
    targets
}

/// What the copy in one calendar takes from the ones written before.
struct SharedCopy {
    outlook_invites: bool,
    uid: Option<String>,
}

struct WrittenTarget {
    id: String,
    ical_uid: Option<String>,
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
    join_url: Option<&str>,
    SharedCopy {
        outlook_invites,
        uid,
    }: SharedCopy,
) -> Result<WrittenTarget, String> {
    match target.provider {
        CalendarProvider::Outlook => {
            launcher
                .create_resolved_meeting(event, join_url)
                .await
                .map(|created| WrittenTarget {
                    id: created.id,
                    ical_uid: created.ical_uid,
                    invited: true,
                    caldav_save_only: false,
                })
        }
        CalendarProvider::Google => {
            let calendar_id = if target.calendar_id.is_empty() {
                "primary"
            } else {
                target.calendar_id.as_str()
            };
            let mut draft = GoogleEventDraft::from(event);
            if outlook_invites {
                // The Outlook copy books the rooms. A second invitation for the same time
                // would be declined by them.
                draft.attendees.clone_from(&event.attendees);
            }
            draft.join_url = join_url.map(str::to_owned);
            draft.ical_uid = uid;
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
                ical_uid: None,
                invited: true,
                caldav_save_only: false,
            })
        }
        CalendarProvider::CalDav => {
            let attendees: Vec<String> = event
                .attendees
                .iter()
                .chain(&event.rooms)
                .map(|attendee| attendee.address.clone())
                .collect();
            // The CalDAV writer has no ORGANIZER property. Its PUT only stores the event.
            let caldav_save_only =
                !outlook_invites && !(attendees.is_empty() && event.optional_attendees.is_empty());
            let mut draft = crate::caldav_sync::draft_from_meeting(
                &event.subject,
                event.start,
                event.end,
                join_url,
                &attendees,
                !outlook_invites,
                event.repeat,
            );
            if let Some(uid) = uid {
                draft.uid = uid;
            }
            draft.location = event.location_line();
            draft.transparent = event.show_as == ShowAs::Free;
            draft.all_day = event.options.all_day;
            draft.private = event.options.private;
            draft.reminder = event.options.reminder;
            if !outlook_invites {
                draft.optional_attendees = event
                    .optional_attendees
                    .iter()
                    .map(|attendee| attendee.address.clone())
                    .collect();
            }
            crate::caldav_sync::insert_caldav_event(
                accounts,
                &target.account_id,
                &target.calendar_id,
                &draft,
            )
            .await?;
            Ok(WrittenTarget {
                id: format!("caldav:{}:{}", target.account_id, target.calendar_id),
                ical_uid: None,
                invited: false,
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
    fn outlook_is_written_before_the_other_calendars() {
        let outlook = CalendarRef {
            provider: CalendarProvider::Outlook,
            ..CalendarRef::google("", "")
        };
        let ordered = outlook_first(vec![
            CalendarRef::google("g1", "primary"),
            outlook,
            CalendarRef::caldav("c1", "/cal/"),
        ]);
        let providers: Vec<_> = ordered.iter().map(|target| target.provider).collect();
        assert_eq!(
            providers,
            [
                CalendarProvider::Outlook,
                CalendarProvider::Google,
                CalendarProvider::CalDav
            ]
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
    fn a_failed_event_without_a_teams_link_promises_no_link() {
        let failed = ["Google:primary".to_owned()];
        let notice = nothing_saved_notice(None, &failed);
        assert!(notice.contains("Google:primary"));
        assert!(!notice.contains("link"));
        let url = "https://teams.microsoft.com/l/meetup-join/x";
        assert!(nothing_saved_notice(Some(url), &failed).contains(url));
    }

    #[test]
    fn a_calendar_that_did_not_save_the_event_is_named() {
        let failed = ["outlook (rejected)".to_owned()];
        let alone = saved_warning(&failed, None).unwrap();
        assert!(alone.contains("outlook (rejected)"));
        let both = saved_warning(&failed, Some("No invitations.".into())).unwrap();
        assert_eq!(both, format!("{alone} No invitations."));
        assert_eq!(
            saved_warning(&[], Some("No invitations.".into())).as_deref(),
            Some("No invitations.")
        );
        assert_eq!(saved_warning(&[], None), None);
    }

    #[test]
    fn saved_meetings_without_a_scheduling_write_report_unsent_invitations() {
        assert!(invitations_unsent(1, false, true));
        assert!(!invitations_unsent(1, true, true));
        assert!(!invitations_unsent(0, false, true));
        assert!(!invitations_unsent(1, false, false));
        assert!(invitations_missing(1, false));
        assert!(!invitations_missing(1, true));
        assert!(!invitations_missing(0, false));
    }

    #[test]
    fn rooms_without_an_outlook_write_are_reported_as_maybe_not_booked() {
        let url = "https://teams.microsoft.com/l/meetup-join/x";
        assert!(rooms_warning(url, 1, false).is_some_and(|text| text.contains(url)));
        assert!(rooms_warning(url, 1, true).is_none());
        assert!(rooms_warning(url, 0, false).is_none());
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
