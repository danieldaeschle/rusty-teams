use std::collections::HashMap;

use app_base::format::Zone;
use chrono::{DateTime, NaiveDate, TimeZone, Utc};
use serde::{Deserialize, Serialize};

use crate::reaction_model::UNKNOWN_REACTOR;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Kind {
    Mention,
    Reply,
    Reaction,
    MissedCall,
    Call,
    Posted,
    Team,
    App,
    #[default]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Filter {
    #[default]
    All,
    Mentions,
    Unread,
    Replies,
    Reactions,
    MissedCalls,
}

impl Filter {
    pub const PRIMARY: [Filter; 3] = [Filter::All, Filter::Mentions, Filter::Unread];
    pub const OVERFLOW: [Filter; 3] = [Filter::Replies, Filter::Reactions, Filter::MissedCalls];
    pub const ALL: [Filter; 6] = [
        Filter::All,
        Filter::Mentions,
        Filter::Unread,
        Filter::Replies,
        Filter::Reactions,
        Filter::MissedCalls,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Filter::All => "all",
            Filter::Mentions => "mentions",
            Filter::Unread => "unread",
            Filter::Replies => "replies",
            Filter::Reactions => "reactions",
            Filter::MissedCalls => "missed_calls",
        }
    }

    pub fn from_key(key: &str) -> Option<Filter> {
        Filter::ALL.into_iter().find(|filter| filter.key() == key)
    }

    pub fn label(self) -> String {
        match self {
            Filter::All => app_base::ui_locale::tr("state.activity.filter.all"),
            Filter::Mentions => app_base::ui_locale::tr("state.activity.filter.mentions"),
            Filter::Unread => app_base::ui_locale::tr("state.activity.filter.unread"),
            Filter::Replies => app_base::ui_locale::tr("state.activity.filter.replies"),
            Filter::Reactions => app_base::ui_locale::tr("state.activity.filter.reactions"),
            Filter::MissedCalls => app_base::ui_locale::tr("state.activity.filter.missed_calls"),
        }
    }

    pub fn empty_label(self) -> String {
        match self {
            Filter::All => app_base::ui_locale::tr("state.activity.empty.all"),
            Filter::Mentions => app_base::ui_locale::tr("state.activity.empty.mentions"),
            Filter::Unread => app_base::ui_locale::tr("state.activity.empty.unread"),
            Filter::Replies => app_base::ui_locale::tr("state.activity.empty.replies"),
            Filter::Reactions => app_base::ui_locale::tr("state.activity.empty.reactions"),
            Filter::MissedCalls => app_base::ui_locale::tr("state.activity.empty.missed_calls"),
        }
    }

    fn admits(self, entry: &Entry) -> bool {
        match self {
            Filter::All => true,
            Filter::Mentions => entry.kind == Kind::Mention,
            Filter::Unread => !entry.read,
            Filter::Replies => entry.kind == Kind::Reply,
            Filter::Reactions => entry.kind == Kind::Reaction,
            Filter::MissedCalls => entry.kind == Kind::MissedCall,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bucket {
    Today,
    Yesterday,
    Earlier,
}

impl Bucket {
    pub fn of(time: DateTime<Utc>, today: NaiveDate, offset: impl Into<Zone>) -> Bucket {
        let days_ago = (today - offset.into().at(time).date_naive()).num_days();
        match days_ago {
            ..=0 => Bucket::Today,
            1 => Bucket::Yesterday,
            _ => Bucket::Earlier,
        }
    }

    pub fn label(self) -> String {
        match self {
            Bucket::Today => app_base::ui_locale::tr("regional.today"),
            Bucket::Yesterday => app_base::ui_locale::tr("regional.yesterday"),
            Bucket::Earlier => app_base::ui_locale::tr("state.activity.bucket.earlier"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Actor {
    pub user_id: Option<String>,
    pub name: String,
}

impl Actor {
    pub fn is_unresolved(&self) -> bool {
        self.user_id.is_some() && (self.name.is_empty() || self.name == UNKNOWN_REACTOR)
    }

    pub fn display_name<'a>(&'a self, resolved: &'a HashMap<String, String>) -> &'a str {
        if self.is_unresolved()
            && let Some(name) = self
                .user_id
                .as_ref()
                .and_then(|user_id| resolved.get(user_id))
        {
            return name;
        }
        &self.name
    }
}

/// One Activity row. `id` is the Teams activity message id in `48:notifications`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Entry {
    pub id: String,
    pub conversation_id: String,
    pub kind: Kind,
    pub activity_type: String,
    pub subtype: String,
    pub message_id: String,
    pub actors: Vec<Actor>,
    pub preview: String,
    pub glyphs: Vec<String>,
    pub count: u32,
    pub updated_at: DateTime<Utc>,
    pub read: bool,
    pub counts_for_bell: bool,
    pub source_label: Option<String>,
    /// The app that posted the item (`sourceAppDisplayName`), without the thread topic fallback
    /// of `source_label`.
    pub source_app: Option<String>,
    pub link: Option<String>,
    pub reply_id: Option<String>,
    pub title: Option<String>,
    pub event_range: Option<(DateTime<Utc>, DateTime<Utc>)>,
}

impl Entry {
    pub fn unresolved_user_ids(&self) -> impl Iterator<Item = &String> {
        self.actors
            .iter()
            .filter(|actor| actor.is_unresolved())
            .filter_map(|actor| actor.user_id.as_ref())
    }

    pub fn latest_actor(&self) -> Option<&Actor> {
        self.actors.last()
    }

    /// The message the entry is about: the reply in a channel thread, not its root.
    pub fn source_message_id(&self) -> &str {
        self.reply_id.as_deref().unwrap_or(&self.message_id)
    }

    pub fn is_personal_mention(&self) -> bool {
        self.kind == Kind::Mention && matches!(self.subtype.as_str(), "person" | "tag")
    }

    /// A Calendar item: the start of its event and the subjects that may name it. Only items of
    /// the Calendar app or an event subtype qualify; other meeting items that carry a time
    /// (recaps, recordings, transcripts, a meeting that started) open their chat.
    pub fn calendar_event(&self) -> Option<(DateTime<Utc>, Vec<String>)> {
        let (start, _) = self.event_range?;
        let calendar_app = self
            .source_app
            .as_deref()
            .is_some_and(|label| label.trim().eq_ignore_ascii_case(CALENDAR_APP));
        let event_subtype = EventNews::of(&self.subtype).is_some()
            || CALENDAR_SUBTYPES
                .iter()
                .any(|subtype| self.subtype.eq_ignore_ascii_case(subtype));
        if self.kind != Kind::App || !(calendar_app || event_subtype) {
            return None;
        }
        let subjects = [Some(self.preview.clone()), self.title.clone()]
            .into_iter()
            .flatten()
            .filter(|subject| !subject.trim().is_empty())
            .collect();
        Some((start, subjects))
    }
}

/// The app name Teams gives Calendar items in Activity.
const CALENDAR_APP: &str = "Calendar";
/// Activity subtypes of calendar events (invites, changes, cancellations).
const CALENDAR_SUBTYPES: &[&str] = &["eventCreated", "eventUpdated", "eventCancelled"];

/// What a calendar entry tells: the subtypes behind the two alert settings of Teams.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventNews {
    Created,
    Updated,
    Cancelled,
    /// Somebody forwarded an invitation to me.
    Forwarded,
    /// Somebody forwarded a meeting that I organize.
    OwnForwarded,
}

impl EventNews {
    pub fn of(subtype: &str) -> Option<EventNews> {
        let event = subtype
            .strip_prefix("event")
            .or_else(|| subtype.strip_prefix("privateMeeting"))
            .or_else(|| subtype.strip_prefix("channelMeeting"))
            .or_else(|| subtype.strip_prefix("delegateMeeting"))?;
        Some(match event {
            "Created" => EventNews::Created,
            "Updated" => EventNews::Updated,
            "Canceled" | "Cancelled" => EventNews::Cancelled,
            _ if event.starts_with("ForwardedNotification") => EventNews::OwnForwarded,
            _ if event.starts_with("Forwarded") => EventNews::Forwarded,
            _ => return None,
        })
    }
}

/// "Nov 5, 09:00 - 10:00", with the second day when the event ends on another one.
pub fn event_line<Tz: TimeZone>(start: DateTime<Utc>, end: DateTime<Utc>, zone: &Tz) -> String
where
    Tz::Offset: std::fmt::Display,
{
    let (start, end) = (start.with_timezone(zone), end.with_timezone(zone));
    let dated = |time: &DateTime<Tz>| {
        format!(
            "{}, {}",
            app_base::format::day_month_label(time.date_naive()),
            app_base::format::clock_label(time)
        )
    };
    let end_text = if end.date_naive() == start.date_naive() {
        app_base::format::clock_label(&end)
    } else {
        dated(&end)
    };
    format!("{} - {end_text}", dated(&start))
}

pub struct Section<'a> {
    pub bucket: Bucket,
    pub entries: Vec<&'a Entry>,
}

#[derive(Default)]
pub struct Feed {
    entries: Vec<Entry>,
}

impl Feed {
    pub fn new(entries: Vec<Entry>) -> Feed {
        Feed { entries }
    }

    pub fn get(&self, id: &str) -> Option<&Entry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn unread_count(&self) -> usize {
        self.unread_entries().count()
    }

    pub fn unread_entries(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter().filter(|entry| !entry.read)
    }

    /// The Activity bell: unread rows newer than the last time the feed was opened.
    pub fn bell_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|entry| entry.counts_for_bell)
            .count()
    }

    pub fn sections(
        &self,
        filter: Filter,
        today: NaiveDate,
        offset: impl Into<Zone>,
    ) -> Vec<Section<'_>> {
        let offset = offset.into();
        let mut admitted: Vec<&Entry> = self
            .entries
            .iter()
            .filter(|entry| filter.admits(entry))
            .collect();
        admitted
            .sort_by(|left, right| (right.updated_at, &right.id).cmp(&(left.updated_at, &left.id)));
        let mut sections: Vec<Section<'_>> = Vec::new();
        for entry in admitted {
            let bucket = Bucket::of(entry.updated_at, today, offset);
            match sections.last_mut() {
                Some(section) if section.bucket == bucket => section.entries.push(entry),
                _ => sections.push(Section {
                    bucket,
                    entries: vec![entry],
                }),
            }
        }
        sections
    }
}

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;
    use chrono::TimeZone;

    use super::*;

    fn timed(subtype: &str, source: Option<&str>) -> Entry {
        Entry {
            kind: Kind::App,
            activity_type: "msGraph".into(),
            subtype: subtype.into(),
            preview: "Design review".into(),
            source_app: source.map(str::to_owned),
            event_range: Some((at(5, 14), at(5, 15))),
            ..Entry::default()
        }
    }

    #[test]
    fn only_calendar_items_open_the_calendar() {
        let calendar = timed("eventUpdated", Some("Calendar")).calendar_event();
        assert_eq!(
            calendar,
            Some((at(5, 14), vec!["Design review".to_owned()]))
        );
        assert!(timed("eventCreated", None).calendar_event().is_some());
        assert!(
            timed("somethingNew", Some("calendar"))
                .calendar_event()
                .is_some()
        );
        // Other meeting items carry the meeting time too, but open their chat.
        for subtype in [
            "recapIsReadyV2",
            "recapIsReadyForFollowedMeetingsV2",
            "recordingReady",
            "transcriptReady",
            "meetingStarted",
        ] {
            assert_eq!(
                timed(subtype, Some("Teams")).calendar_event(),
                None,
                "{subtype}"
            );
        }
        let untimed = Entry {
            event_range: None,
            ..timed("eventUpdated", Some("Calendar"))
        };
        assert_eq!(untimed.calendar_event(), None);
        // A meeting named "Calendar" is no Calendar app.
        let topic = Entry {
            source_app: None,
            source_label: Some("Calendar".into()),
            ..timed("recordingReady", None)
        };
        assert_eq!(topic.calendar_event(), None);
        let mention = Entry {
            kind: Kind::Mention,
            ..timed("eventUpdated", Some("Calendar"))
        };
        assert_eq!(mention.calendar_event(), None);
    }

    fn at(day: u32, hour: u32) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, day, hour, 0, 0).unwrap()
    }

    fn entry(id: &str, kind: Kind, updated_at: DateTime<Utc>, read: bool) -> Entry {
        Entry {
            id: id.into(),
            kind,
            updated_at,
            read,
            counts_for_bell: !read,
            ..Entry::default()
        }
    }

    #[test]
    fn filters_round_trip_through_their_key() {
        for filter in Filter::ALL {
            assert_eq!(Filter::from_key(filter.key()), Some(filter));
        }
        assert_eq!(Filter::from_key("other"), None);
    }

    #[test]
    fn sections_group_newest_first_by_day_and_filter() {
        let feed = Feed::new(vec![
            entry("old", Kind::Reply, at(6, 9), true),
            entry("today", Kind::Mention, at(8, 9), false),
            entry("yesterday", Kind::Reaction, at(7, 9), false),
            entry("later", Kind::Mention, at(8, 10), true),
        ]);
        let today = at(8, 12).date_naive();
        let offset = FixedOffset::east_opt(0).unwrap();
        let sections = feed.sections(Filter::All, today, offset);
        let shape: Vec<(Bucket, Vec<&str>)> = sections
            .iter()
            .map(|section| {
                (
                    section.bucket,
                    section
                        .entries
                        .iter()
                        .map(|entry| entry.id.as_str())
                        .collect(),
                )
            })
            .collect();
        assert_eq!(
            shape,
            [
                (Bucket::Today, vec!["later", "today"]),
                (Bucket::Yesterday, vec!["yesterday"]),
                (Bucket::Earlier, vec!["old"]),
            ]
        );
        let mentions = feed.sections(Filter::Mentions, today, offset);
        assert_eq!(mentions[0].entries.len(), 2);
        let unread = feed.sections(Filter::Unread, today, offset);
        assert_eq!(
            unread
                .iter()
                .map(|section| section.entries.len())
                .sum::<usize>(),
            2
        );
        assert_eq!(feed.unread_count(), 2);
        assert_eq!(feed.bell_count(), 2);
    }

    #[test]
    fn kind_filters_keep_only_their_kind() {
        let feed = Feed::new(vec![
            entry("reply", Kind::Reply, at(8, 9), true),
            entry("reaction", Kind::Reaction, at(8, 9), false),
            entry("missed", Kind::MissedCall, at(8, 9), false),
            entry("call", Kind::Call, at(8, 9), false),
        ]);
        let today = at(8, 12).date_naive();
        let offset = FixedOffset::east_opt(0).unwrap();
        let ids = |filter| -> Vec<String> {
            feed.sections(filter, today, offset)
                .iter()
                .flat_map(|section| section.entries.iter().map(|entry| entry.id.clone()))
                .collect()
        };
        assert_eq!(ids(Filter::Replies), ["reply"]);
        assert_eq!(ids(Filter::Reactions), ["reaction"]);
        assert_eq!(ids(Filter::MissedCalls), ["missed"]);
    }
}
