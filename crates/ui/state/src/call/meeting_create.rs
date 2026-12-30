use app_base::diagnostics::SessionDiagnostics;
use std::sync::Arc;

use calling::OptionPicks;
use chatsvc::{Attendee, CalDavEventDraft, CreatedEvent, GoogleEventDraft, NewEvent, ShowAs};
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

/// Write targets used for New meeting (home + extras, de-duplicated). Outlook comes first: the
/// other copies depend on whether it saved the event and invited the guests.
pub fn create_targets(accounts: &CalendarAccounts) -> Vec<CalendarRef> {
    let mut targets = accounts.resolved_write_targets();
    targets.sort_by_key(|target| target.provider != CalendarProvider::Outlook);
    targets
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

/// Sets the picked Teams options of a meeting that was just created, and says so when it could
/// not. That is a warning and not an error: a second Send would create the meeting again.
async fn options_warning(
    launcher: &CallLauncher,
    event_id: Option<&str>,
    join_url: Option<&str>,
    picks: &OptionPicks,
    log: &SessionDiagnostics,
) -> Option<String> {
    if picks.is_empty() {
        return None;
    }
    let error = launcher
        .set_new_meeting_options(event_id, join_url, picks)
        .await
        .err()?;
    log.record(format!("meeting created without its options: {error}"));
    Some(app_base::ui_locale::tr("calls.meeting.options_not_set"))
}

fn joined_notices(notices: impl IntoIterator<Item = String>) -> Option<String> {
    notices
        .into_iter()
        .reduce(|all, notice| format!("{all} {notice}"))
}

pub async fn create_across_targets(
    launcher: Arc<CallLauncher>,
    mut draft: MeetingDraft,
    mut accounts: CalendarAccounts,
    teams_account: Account,
    store: Arc<Store>,
    log: SessionDiagnostics,
) -> Result<CreatedAcrossTargets, String> {
    let picks = std::mem::take(&mut draft.meeting_options);
    let picks = if draft.options.teams_meeting {
        picks
    } else {
        OptionPicks::default()
    };
    if !needs_join_first(&accounts) {
        let event = launcher.create_meeting(draft).await?;
        let join_url = event.join_url.as_deref();
        let warning = options_warning(&launcher, Some(&event.id), join_url, &picks, &log).await;
        return Ok(CreatedAcrossTargets { event, warning });
    }
    let event = launcher.resolve_new_event(draft).await?;
    let join_url = match event.options.teams_meeting {
        true => Some(launcher.create_meet_now(&event.subject).await?),
        false => None,
    };
    // Before the invitations, so that nobody finds the meeting with other options.
    let options_notice = options_warning(&launcher, None, join_url.as_deref(), &picks, &log).await;
    // What the notices call the event by: its link, or its title without one.
    let reference = join_url.clone().unwrap_or_else(|| event.subject.clone());
    let targets = create_targets(&accounts);
    // Without a join link the copies are matched by a UID. Outlook makes its own.
    let mut shared_uid = (join_url.is_none() && targets.len() > 1).then(chatsvc::new_event_uid);
    let mut failed = Vec::new();
    let mut first_id = String::new();
    let mut invited = false;
    let mut caldav_save_only = false;
    let mut outlook_written = false;
    for target in targets {
        match write_target(
            &log,
            launcher.as_ref(),
            &teams_account,
            store.as_ref(),
            &mut accounts,
            &target,
            &event,
            join_url.as_deref(),
            shared_uid.as_deref(),
            outlook_written,
        )
        .await
        {
            Ok(written) => {
                if first_id.is_empty() {
                    first_id = written.id;
                }
                if target.provider == CalendarProvider::Outlook {
                    outlook_written = true;
                    if shared_uid.is_some() && written.ical_uid.is_some() {
                        shared_uid = written.ical_uid;
                    }
                }
                invited |= written.invited;
                caldav_save_only |= written.caldav_save_only;
            }
            Err(error) => failed.push(format!("{} ({error})", target.key())),
        }
    }
    let _ = store::merge_google_tokens(&store, &accounts);
    let _ = store::merge_caldav_metadata(&store, &accounts);
    if !failed.is_empty() {
        log.record("meeting creation: one or more calendar targets failed");
        if first_id.is_empty() {
            let not_saved = nothing_saved_notice(join_url.as_deref(), &failed);
            return Err(
                joined_notices([not_saved].into_iter().chain(options_notice)).unwrap_or_default(),
            );
        }
    }
    let invitations = event.attendees.len() + event.optional_attendees.len() + event.rooms.len();
    let invitations_warning = create_warning(&reference, invitations, invited, caldav_save_only)
        .or_else(|| rooms_warning(&reference, event.rooms.len(), outlook_written));
    if invitations_warning.is_some() {
        log.record("meeting created without sending invitations");
    }
    let warning = joined_notices(
        saved_warning(&failed, invitations_warning)
            .into_iter()
            .chain(options_notice),
    );
    Ok(CreatedAcrossTargets {
        event: CreatedEvent {
            id: if first_id.is_empty() {
                reference
            } else {
                first_id
            },
            ical_uid: shared_uid,
            join_url,
        },
        warning,
    })
}

struct WrittenTarget {
    id: String,
    ical_uid: Option<String>,
    invited: bool,
    caldav_save_only: bool,
}

async fn write_target(
    log: &SessionDiagnostics,
    launcher: &CallLauncher,
    teams_account: &Account,
    store: &Store,
    accounts: &mut CalendarAccounts,
    target: &CalendarRef,
    event: &NewEvent,
    join_url: Option<&str>,
    shared_uid: Option<&str>,
    outlook_written: bool,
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
            if outlook_written {
                // The Outlook copy books the rooms. A second invitation for the same time
                // would be declined by them.
                draft.attendees.clone_from(&event.attendees);
            }
            draft.join_url = join_url.map(str::to_owned);
            draft.shared_uid = shared_uid.map(str::to_owned);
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
            Ok(WrittenTarget {
                id: format!("google:{}:{}", target.account_id, calendar_id),
                ical_uid: None,
                invited: true,
                caldav_save_only: false,
            })
        }
        CalendarProvider::CalDav => {
            let draft = caldav_draft(event, join_url, shared_uid, outlook_written);
            // The CalDAV writer has no ORGANIZER property. Its PUT only stores the event.
            let caldav_save_only =
                !(draft.attendees.is_empty() && draft.optional_attendees.is_empty());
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

/// The guests are left out when Outlook has them: its copy is the one that invited them.
fn caldav_draft(
    event: &NewEvent,
    join_url: Option<&str>,
    shared_uid: Option<&str>,
    outlook_written: bool,
) -> CalDavEventDraft {
    let addresses = |people: &[Attendee]| -> Vec<String> {
        people.iter().map(|person| person.address.clone()).collect()
    };
    let (repeat, repeat_until) = event.repeat_in_utc();
    let mut attendees = addresses(&event.attendees);
    attendees.extend(addresses(&event.rooms));
    let mut draft = crate::caldav_sync::draft_from_meeting(
        &event.subject,
        event.start,
        event.end,
        join_url,
        &attendees,
        !outlook_written,
        repeat,
    );
    if let Some(uid) = shared_uid {
        draft.uid = uid.to_owned();
    }
    draft.location = event.location_line();
    draft.transparent = event.show_as == ShowAs::Free;
    draft.all_day = event.options.all_day;
    draft.repeat_until = repeat_until;
    draft.private = event.options.private;
    draft.reminder = event.options.reminder;
    if !outlook_written {
        draft.optional_attendees = addresses(&event.optional_attendees);
    }
    draft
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
    fn notices_are_told_one_after_the_other() {
        assert_eq!(joined_notices([]), None);
        let both = joined_notices(["No rooms.".to_owned(), "No options.".to_owned()]);
        assert_eq!(both.as_deref(), Some("No rooms. No options."));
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
    fn outlook_is_written_before_the_other_calendars() {
        let mut accounts = google_home();
        accounts.write_targets.push(CalendarRef::outlook());
        let providers: Vec<_> = create_targets(&accounts)
            .iter()
            .map(|target| target.provider)
            .collect();
        assert_eq!(
            providers,
            [CalendarProvider::Outlook, CalendarProvider::Google]
        );
    }

    /// Monday 1:00 in Tehran is still Sunday in UTC, the zone CalDAV gets the times in.
    #[test]
    fn a_caldav_series_repeats_on_the_utc_days() {
        use chrono::{NaiveDate, TimeZone as _, Weekday};
        let start = chrono::Utc
            .with_ymd_and_hms(2026, 12, 20, 21, 30, 0)
            .unwrap();
        let local_start = start.naive_utc() + chrono::Duration::minutes(210);
        let event = NewEvent {
            subject: "Sync".into(),
            start,
            end: start + chrono::Duration::hours(1),
            local_start,
            local_end: local_start + chrono::Duration::hours(1),
            time_zone_name: None,
            day_shift: 0,
            attendees: Vec::new(),
            optional_attendees: Vec::new(),
            repeat: chatsvc::Repeat::weekly_on([Weekday::Mon, Weekday::Wed]),
            details: String::new(),
            show_as: ShowAs::Busy,
            rooms: Vec::new(),
            location: None,
            options: chatsvc::EventOptions {
                repeat_until: NaiveDate::from_ymd_opt(2027, 1, 4),
                ..Default::default()
            },
        };
        let ics = chatsvc::build_vevent(&caldav_draft(&event, None, None, false), start);
        // The last meeting is on January 3 at 21:30 UTC.
        assert!(
            ics.contains("RRULE:FREQ=WEEKLY;BYDAY=TU,SU;UNTIL=20270104T093000Z"),
            "{ics}"
        );
    }

    #[test]
    fn the_caldav_copy_keeps_the_guests_unless_outlook_saved_them() {
        let person = |address: &str| Attendee {
            name: String::new(),
            address: address.into(),
        };
        let start = chrono::DateTime::UNIX_EPOCH;
        let event = NewEvent {
            subject: "Sync".into(),
            start,
            end: start + chrono::Duration::hours(1),
            local_start: start.naive_utc(),
            local_end: start.naive_utc() + chrono::Duration::hours(1),
            time_zone_name: None,
            day_shift: 0,
            attendees: vec![person("mara@example.com")],
            optional_attendees: vec![person("jonas@example.com")],
            repeat: chatsvc::Repeat::Never,
            details: String::new(),
            show_as: ShowAs::Busy,
            rooms: vec![person("room@example.com")],
            location: None,
            options: Default::default(),
        };
        let kept = caldav_draft(&event, None, Some("shared"), false);
        assert_eq!(kept.uid, "shared");
        assert_eq!(kept.attendees, ["mara@example.com", "room@example.com"]);
        assert_eq!(kept.optional_attendees, ["jonas@example.com"]);
        let copy = caldav_draft(&event, None, Some("shared"), true);
        assert!(copy.attendees.is_empty() && copy.optional_attendees.is_empty());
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
