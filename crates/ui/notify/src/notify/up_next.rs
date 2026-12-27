//! Meeting actions in the Teams taskbar menu (upstream issue #1370).
use std::hash::{BuildHasher, RandomState};
use std::sync::LazyLock;

use chatsvc::{CalendarEvent, ResponseType};
use chrono::{DateTime, Local, Utc};
use teams_core::{MeetingLink, parse_meeting_link};

use super::platform::MeetingShortcut;
use crate::app_state::AppState;
use crate::call::CallKind;
use crate::i18n::tr;

// Never put meeting URLs, passcodes, or calendar IDs in command lines. A
// different process must not resolve a stale action from a previous launch.
static KEYS: LazyLock<RandomState> = LazyLock::new(RandomState::new);

pub(super) enum Action {
    Return,
    Join(String, String),
}

pub(super) struct Choice {
    pub shortcut: MeetingShortcut,
    pub action: Action,
}

pub(super) enum TrayAction {
    Join(String, String),
    Open(CalendarEvent),
}

pub(super) struct TrayChoice {
    pub shortcut: MeetingShortcut,
    pub action: TrayAction,
}

struct Current<'a> {
    id: u64,
    thread: Option<&'a str>,
    post: Option<&'a str>,
    code: Option<&'a str>,
}

fn joined(model: &crate::call::CallModel) -> bool {
    model.kind == CallKind::Meeting && model.is_live() && !model.lobby
}

pub(super) fn current_key(calls: &AppState, call_org: impl std::hash::Hash) -> Option<u64> {
    calls
        .call
        .as_ref()
        .filter(|c| joined(&c.model))
        .map(|c| KEYS.hash_one((call_org, c.id)))
}

pub(super) fn choices(
    home: &AppState,
    calls: &AppState,
    call_org: impl std::hash::Hash,
) -> Vec<Choice> {
    let current = current_key(calls, call_org)
        .zip(calls.call.as_ref())
        .map(|(id, c)| {
            let target = c.meeting_target.as_ref();
            Current {
                id,
                thread: target
                    .map(|t| t.thread_id.as_str())
                    .or(c.conversation_id.as_deref()),
                post: target.and_then(|t| t.message_id.as_deref()),
                code: target
                    .and_then(|t| t.meeting_data.as_ref())
                    .and_then(|data| data["meetingCode"].as_str()),
            }
        });
    let events = if home.mode.read_only {
        &[][..]
    } else {
        &home.calendar_events
    };
    build(events, current, Utc::now())
}

fn label(title: &str, start: Option<DateTime<Utc>>) -> String {
    let when = start
        .map(|t| crate::format::clock_label(&t.with_timezone(&Local)))
        .unwrap_or_else(|| tr("tray.now"));
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let title = if title.is_empty() || title == tr("calls.chrome.meet_now") {
        tr("calls.model.meeting")
    } else {
        title
    };
    format!("{when} - {title}")
}

fn build(
    events: &[CalendarEvent],
    current: Option<Current<'_>>,
    now: DateTime<Utc>,
) -> Vec<Choice> {
    let today = now.with_timezone(&Local).date_naive();
    let mut scheduled = Vec::new();
    let mut matching = None;
    for event in events {
        if event.cancelled
            || event.source == chatsvc::CalendarSource::OutlookOther
            || event.all_day
            || event.is_series_master
            || event.response == ResponseType::Declined
            || event.end <= event.start
            || event.start.with_timezone(&Local).date_naive() > today
        {
            continue;
        }
        let Some(url) = event.join_url.as_deref() else {
            continue;
        };
        let Some(link) = parse_meeting_link(url) else {
            continue;
        };
        let title = match event.sensitivity.as_deref() {
            Some(s) if s.eq_ignore_ascii_case("normal") => event.subject.as_str(),
            _ => "",
        };
        let (thread, post) = match &link {
            MeetingLink::Thread(t) => (Some(t.thread_id.as_str()), t.message_id.as_deref()),
            MeetingLink::Code(_) => (event.thread_id.as_deref(), None),
        };
        if current.as_ref().is_some_and(|c| {
            (thread.is_some() && c.thread == thread && c.post.unwrap_or("0") == post.unwrap_or("0"))
                || matches!(&link, MeetingLink::Code(code) if Some(code.code.as_str()) == c.code)
        }) {
            // Recurring meetings can reuse the same link. Prefer the
            // occurrence in progress, then the closest start.
            let rank = (
                !(event.start <= now && now < event.end),
                (event.start - now).abs(),
            );
            if matching.is_none_or(|(best, _, _)| rank < best) {
                matching = Some((rank, event, title));
            }
        }
        if event.end > now {
            scheduled.push((event, url, title));
        }
    }
    scheduled.sort_by_key(|(event, _, _)| event.start);
    let mut items = Vec::new();
    if let Some(c) = current {
        items.push(Choice {
            shortcut: MeetingShortcut {
                key: c.id,
                // A call can outlive a private invitation. Its model keeps
                // the original subject even when the calendar drops it.
                label: label(matching.map_or("", |(_, _, title)| title), None),
            },
            action: Action::Return,
        });
    }
    let mut seen = std::collections::HashSet::new();
    for (event, url, title) in scheduled {
        if matching.is_some_and(|(_, selected, _)| {
            selected.start == event.start && selected.join_url == event.join_url
        }) {
            continue;
        }
        if items.len() == 3 {
            break;
        }
        if !seen.insert((url, event.start)) {
            continue;
        }
        let running = event.start <= now;
        items.push(Choice {
            shortcut: MeetingShortcut {
                key: KEYS.hash_one((&event.object_id, event.start, url)),
                label: label(title, (!running).then_some(event.start)),
            },
            action: Action::Join(url.to_owned(), event.subject.clone()),
        });
    }
    items
}

pub(super) fn tray_choices(home: &AppState) -> Vec<TrayChoice> {
    let events = if home.mode.read_only {
        &[][..]
    } else {
        &home.calendar_events
    };
    build_tray(events, Utc::now())
}

pub(super) fn build_tray(events: &[CalendarEvent], now: DateTime<Utc>) -> Vec<TrayChoice> {
    let today = now.with_timezone(&Local).date_naive();
    let mut scheduled = Vec::new();
    for event in events {
        if event.cancelled
            || event.source == chatsvc::CalendarSource::OutlookOther
            || event.all_day
            || event.is_series_master
            || event.response == ResponseType::Declined
            || event.end <= event.start
            || event.start.with_timezone(&Local).date_naive() != today
            || event.end <= now
        {
            continue;
        }
        scheduled.push(event);
    }
    scheduled.sort_by_key(|event| event.start);
    let mut items = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for event in scheduled {
        if items.len() == 3 {
            break;
        }
        if !seen.insert((&event.object_id, event.start)) {
            continue;
        }
        let title = match event.sensitivity.as_deref() {
            Some(s) if s.eq_ignore_ascii_case("normal") => event.subject.as_str(),
            _ => "",
        };
        let action = match event
            .join_url
            .as_deref()
            .filter(|url| parse_meeting_link(url).is_some())
        {
            Some(url) => TrayAction::Join(url.to_owned(), event.subject.clone()),
            None => TrayAction::Open(event.clone()),
        };
        items.push(TrayChoice {
            shortcut: MeetingShortcut {
                key: KEYS.hash_one((&event.object_id, event.start)),
                label: label(title, Some(event.start)),
            },
            action,
        });
    }
    items
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, TimeZone};

    fn noon() -> DateTime<Utc> {
        Local
            .with_ymd_and_hms(2026, 6, 8, 12, 0, 0)
            .unwrap()
            .to_utc()
    }

    fn event(id: &str, minutes: i64) -> CalendarEvent {
        let start = noon() + Duration::minutes(minutes);
        CalendarEvent {
            object_id: id.into(),
            subject: id.into(),
            sensitivity: Some("normal".into()),
            start,
            end: start + Duration::minutes(30),
            join_url: Some(format!("https://teams.microsoft.com/meet/{id}?p=secret")),
            ..Default::default()
        }
    }

    fn active() -> Current<'static> {
        Current {
            id: 42,
            thread: None,
            post: None,
            code: Some("review"),
        }
    }

    #[test]
    fn up_next_shows_one_current_meeting_then_two_local_times() {
        let mut now = event("review", -5);
        now.subject = "Design review".into();
        let events = [
            event("later", 90),
            event("next", 15),
            now,
            event("last", 150),
        ];
        let menu = build(&events, Some(active()), noon());
        assert_eq!(menu.len(), 3);
        assert_eq!(
            menu[0].shortcut.label,
            format!("{} - Design review", tr("tray.now"))
        );
        assert!(matches!(menu[0].action, Action::Return));
        assert_eq!(menu[1].shortcut.label, label("next", Some(events[1].start)));
        assert!(menu[2].shortcut.label.ends_with(" - later"));
        assert!(menu.iter().all(|c| !c.shortcut.label.contains("secret")));
        let without_call = build(&events, None, noon());
        assert_eq!(without_call[0].shortcut.label, menu[0].shortcut.label);
        assert!(matches!(without_call[0].action, Action::Join(..)));
        assert_ne!(without_call[0].shortcut.key, menu[0].shortcut.key);
    }

    #[test]
    fn up_next_returns_only_to_a_joined_meeting_including_recovery() {
        use crate::call::CallModel;
        use calling::{CallState, EndReason};
        let since = std::time::Instant::now();
        let mut direct = CallModel::incoming("Demo", "8:orgid:demo", "Demo");
        direct.state = CallState::Connected { since };
        assert!(!joined(&direct));
        let mut meeting = CallModel::meeting("Standup", false);
        meeting.state = CallState::Connecting;
        assert!(!joined(&meeting));
        meeting.state = CallState::Connected { since };
        meeting.lobby = true;
        assert!(!joined(&meeting));
        meeting.lobby = false;
        assert!(joined(&meeting));
        meeting.state = CallState::Reconnecting { since };
        assert!(joined(&meeting));
        meeting.state = CallState::Ended {
            reason: EndReason::Dropped,
        };
        assert!(!joined(&meeting));
    }

    #[test]
    fn up_next_hides_sensitive_titles_and_uses_a_generic_meet_now_label() {
        let generic = label("", None);
        for title in ["   ".to_owned(), tr("calls.chrome.meet_now")] {
            assert_eq!(label(&title, None), generic);
        }
        let mut private = event("review", -5);
        private.sensitivity = Some("Private".into());
        let mut later = event("review", 80);
        later.subject = "Later occurrence".into();
        let menu = build(&[private, later], Some(active()), noon());
        assert_eq!(menu[0].shortcut.label, generic);
        assert!(menu[1].shortcut.label.ends_with(" - Later occurrence"));
        assert_eq!(
            build(&[], Some(active()), noon())[0].shortcut.label,
            generic
        );
        assert_eq!(label("Daily\nsync", None), label("Daily sync", None));
        for source in [
            chatsvc::CalendarSource::Google,
            chatsvc::CalendarSource::CalDav,
            chatsvc::CalendarSource::Outlook,
        ] {
            let mut unknown = event("private", -5);
            unknown.source = source;
            unknown.sensitivity = None;
            assert_eq!(build(&[unknown], None, noon())[0].shortcut.label, generic);
        }
    }

    #[test]
    fn up_next_revalidates_keys_and_filters_unavailable_meetings() {
        let mut a = event("a", 10);
        let mut b = event("b", 20);
        let old = build(&[a.clone(), b.clone()], None, noon());
        let key = old[1].shortcut.key;
        a.cancelled = true;
        let mut declined = event("no", 5);
        declined.response = ResponseType::Declined;
        let mut other = event("outside", 15);
        other.join_url = Some("https://example.test/meet/a".into());
        let menu = build(
            &[
                a,
                declined,
                other,
                event("ended", -30),
                event("tomorrow", 1440),
                b.clone(),
                b.clone(),
            ],
            None,
            noon(),
        );
        assert_eq!(menu.len(), 1);
        assert_eq!(menu[0].shortcut.key, key);
        b.join_url = event("changed", 20).join_url;
        assert_ne!(build(&[b], None, noon())[0].shortcut.key, key);
    }

    #[test]
    fn tray_events_picks_three_today_events_including_non_teams_ones() {
        let mut non_link = event("1on1", 15);
        non_link.join_url = None;
        let a = event("a", 5);
        let b = event("b", 25);
        let c = event("c", 35);
        let tomorrow = event("tomorrow", 1440);
        let ended = event("ended", -40);
        let items = build_tray(&[c, ended, b, non_link, a, tomorrow], noon());
        assert_eq!(items.len(), 3);
        assert!(matches!(items[0].action, TrayAction::Join(_, _)));
        assert!(matches!(items[1].action, TrayAction::Open(_)));
        assert!(matches!(items[2].action, TrayAction::Join(_, _)));
    }
}
