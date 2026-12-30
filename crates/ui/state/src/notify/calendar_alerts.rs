//! Banners for invitations, updates and cancellations, made from the Activity feed.

use std::collections::HashSet;

use app_base::ui_locale::tr_with;
use chrono::{DateTime, Local, TimeDelta, Utc};
use teams_core::{ActivitySnapshot, NotificationAccountSettings};

use crate::activity::server::entry_of;
use crate::activity::{Entry, EventNews, event_line};

/// The event a banner opens: its start and the subjects that may name it.
#[derive(Debug, Clone, PartialEq)]
pub struct EventTarget {
    pub start: DateTime<Utc>,
    pub subjects: Vec<String>,
    /// Its Activity entry, read once the banner is clicked.
    pub entry_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CalendarAlert {
    pub title: String,
    pub sender_id: Option<String>,
    pub text: String,
    pub target: EventTarget,
}

impl CalendarAlert {
    pub fn demo(now: DateTime<Utc>) -> Self {
        let start = now + TimeDelta::days(1);
        let time = event_line(start, start + TimeDelta::hours(1), &Local);
        CalendarAlert {
            title: tr_with("state.activity.event_created", &[("name", &"Mara Lindt")]),
            sender_id: None,
            text: format!("Design review\n{time}"),
            target: EventTarget {
                start,
                subjects: vec!["Design review".to_owned()],
                entry_id: None,
            },
        }
    }
}

pub struct CalendarAlerts {
    since: DateTime<Utc>,
    known: HashSet<(String, DateTime<Utc>)>,
}

impl CalendarAlerts {
    pub fn new(since: DateTime<Utc>) -> Self {
        CalendarAlerts {
            since,
            known: HashSet::new(),
        }
    }

    /// The calendar entries that came since the last call and that the account wants a banner for.
    pub fn collect(
        &mut self,
        feed: &ActivitySnapshot,
        settings: &NotificationAccountSettings,
    ) -> Vec<CalendarAlert> {
        let since = self.since;
        feed.items
            .iter()
            .filter(|item| item.timestamp_ms > since.timestamp_millis())
            .map(|item| (feed.is_read(item), entry_of(item)))
            .filter(|(_, entry)| entry.calendar_event().is_some())
            .filter(|(_, entry)| self.known.insert((entry.id.clone(), entry.updated_at)))
            .filter(|(read, entry)| !read && wants_banner(entry, settings))
            .filter_map(|(_, entry)| alert_of(entry))
            .collect()
    }
}

fn wants_banner(entry: &Entry, settings: &NotificationAccountSettings) -> bool {
    match EventNews::of(&entry.subtype) {
        Some(EventNews::OwnForwarded) => settings.event_forwards.shows_banner(),
        _ => settings.event_invites.shows_banner(),
    }
}

fn alert_of(entry: Entry) -> Option<CalendarAlert> {
    let (start, subjects) = entry.calendar_event()?;
    let (_, end) = entry.event_range?;
    let actor = entry.latest_actor();
    let title = entry
        .title
        .clone()
        .or_else(|| entry.source_label.clone())
        .or_else(|| actor.map(|actor| actor.name.clone()))
        .unwrap_or_default();
    let time = event_line(start, end, &Local);
    Some(CalendarAlert {
        title,
        sender_id: actor.and_then(|actor| actor.user_id.clone()),
        text: [entry.preview.as_str(), &time]
            .into_iter()
            .filter(|line| !line.is_empty())
            .collect::<Vec<_>>()
            .join("\n"),
        target: EventTarget {
            start,
            subjects,
            entry_id: Some(entry.id),
        },
    })
}

#[cfg(test)]
mod tests {
    use chrono::{DateTime, Utc};
    use teams_core::{ActivityAlert, ActivityItem, ActivitySnapshot, NotificationAccountSettings};

    use super::CalendarAlerts;

    const START_MS: i64 = 1_793_865_600_000;

    fn item(id: &str, subtype: &str, timestamp_ms: i64) -> ActivityItem {
        ActivityItem {
            message_id: id.into(),
            activity_type: "msGraph".into(),
            activity_subtype: subtype.into(),
            source_user_id: Some("8:orgid:user-1".into()),
            source_user_name: "Ada Example".into(),
            preview: "Design review".into(),
            timestamp_ms,
            version_ms: timestamp_ms,
            event_start_ms: Some(START_MS),
            event_end_ms: Some(START_MS + 3_600_000),
            ..ActivityItem::default()
        }
    }

    fn feed(items: Vec<ActivityItem>) -> ActivitySnapshot {
        ActivitySnapshot {
            items,
            ..ActivitySnapshot::default()
        }
    }

    fn alerts() -> CalendarAlerts {
        CalendarAlerts::new(DateTime::<Utc>::from_timestamp_millis(1_000).unwrap())
    }

    #[test]
    fn a_new_cancellation_is_told_once() {
        let _guard = app_base::ui_locale::locale_test_lock();
        let mut alerts = alerts();
        let settings = NotificationAccountSettings::default();
        let old = item("old", "privateMeetingCreated", 900);
        let read = ActivityItem {
            read_flag: true,
            ..item("read", "privateMeetingUpdated", 2_000)
        };
        let recap = item("recap", "recapIsReadyV2", 2_000);
        let feed = feed(vec![
            old,
            read,
            recap,
            item("new", "privateMeetingCanceled", 2_000),
        ]);
        let told = alerts.collect(&feed, &settings);
        assert_eq!(told.len(), 1, "{told:?}");
        assert_eq!(told[0].title, "Ada Example cancelled event");
        assert_eq!(told[0].sender_id.as_deref(), Some("user-1"));
        assert!(told[0].text.starts_with("Design review\n"));
        assert_eq!(told[0].target.start.timestamp_millis(), START_MS);
        assert_eq!(told[0].target.entry_id.as_deref(), Some("new"));
        assert!(alerts.collect(&feed, &settings).is_empty());
    }

    #[test]
    fn the_two_settings_decide_about_banners() {
        let _guard = app_base::ui_locale::locale_test_lock();
        let feed = feed(vec![
            item("invite", "privateMeetingForwarded", 2_000),
            item(
                "mine",
                "privateMeetingForwardedNotificationWithAttendee",
                2_000,
            ),
        ]);
        let told = |event_invites, event_forwards| {
            let settings = NotificationAccountSettings {
                event_invites,
                event_forwards,
                ..NotificationAccountSettings::default()
            };
            alerts().collect(&feed, &settings).len()
        };
        use ActivityAlert::{BannerAndFeed, Off, OnlyFeed};
        assert_eq!(told(BannerAndFeed, BannerAndFeed), 2);
        assert_eq!(told(OnlyFeed, BannerAndFeed), 1);
        assert_eq!(told(Off, OnlyFeed), 0);
    }
}
