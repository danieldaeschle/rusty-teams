//! Offers to send a message when the working hours of the other person start.
//! Teams web: worker inner~2 `ts`, compose `ScheduledMessageDeliverySuggestion`.

use chatsvc::ical::resolve_tzid;
use chrono::{DateTime, Datelike as _, Days, Duration, NaiveDate, NaiveTime, TimeZone, Utc};
use graph::{Graph, MailboxWorkingHours};

use crate::engine::SyncEngine;
use crate::error::Result;
use crate::remote::Remote;

/// Shortly before the working hours a message may arrive at once.
const EARLY_MINUTES: i64 = 30;
const DAYS_AHEAD: u64 = 7;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SendSuggestion {
    pub hours: MailboxWorkingHours,
    /// The user sent at once although a time was suggested.
    pub quiet_until: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendSuggestionAnswer {
    /// Teams suggests a time only with a licence of Viva Insights.
    NoLicence,
    /// The working hours of this person are not known.
    NoHours,
    Known(SendSuggestion),
}

impl SendSuggestion {
    /// The next start of the working hours, or `None` while the person works.
    pub fn time(&self, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
        if self.quiet_until.is_some_and(|until| until > now) {
            return None;
        }
        let zone = resolve_tzid(self.hours.time_zone.as_deref()?)?;
        next_start(&self.hours, &zone, now)
    }
}

fn next_start<Z: TimeZone>(
    hours: &MailboxWorkingHours,
    zone: &Z,
    now: DateTime<Utc>,
) -> Option<DateTime<Utc>> {
    working_times(hours, zone, now)
        .next()
        .map(|(start, _)| start)
        .filter(|start| *start - Duration::minutes(EARLY_MINUTES) > now)
        .filter(|start| *start <= now + Duration::days(DAYS_AHEAD as i64))
}

/// Start and end of each working day of the next week, without those that are over. Empty for
/// hours that go past midnight.
pub(crate) fn working_times<Z: TimeZone>(
    hours: &MailboxWorkingHours,
    zone: &Z,
    now: DateTime<Utc>,
) -> impl Iterator<Item = (DateTime<Utc>, DateTime<Utc>)> {
    let moment = |day: NaiveDate, time: NaiveTime| {
        let local = zone.from_local_datetime(&day.and_time(time)).earliest()?;
        Some(local.with_timezone(&Utc))
    };
    let today = now.with_timezone(zone).date_naive();
    (0..=DAYS_AHEAD)
        .filter(|_| hours.start < hours.end)
        .filter_map(move |ahead| today.checked_add_days(Days::new(ahead)))
        .filter(|day| hours.days.contains(&day.weekday()))
        .filter_map(move |day| Some((moment(day, hours.start)?, moment(day, hours.end)?)))
        .filter(move |(_, end)| now <= *end)
}

pub(crate) async fn load(
    graph: &Graph,
    chat_id: &str,
    user_id: &str,
) -> Result<SendSuggestionAnswer> {
    if !graph.has_viva_insights().await? {
        return Ok(SendSuggestionAnswer::NoLicence);
    }
    let Some(mail) = graph.user_mail(user_id).await? else {
        return Ok(SendSuggestionAnswer::NoHours);
    };
    let Some(hours) = graph.working_hours_of(&mail).await? else {
        return Ok(SendSuggestionAnswer::NoHours);
    };
    let listing = chatsvc::ChatListing::new(graph.session());
    let conversation = listing.conversation(chat_id).await?;
    Ok(SendSuggestionAnswer::Known(SendSuggestion {
        hours,
        quiet_until: chatsvc::send_suggestion_quiet_until(&conversation),
    }))
}

impl<R: Remote> SyncEngine<R> {
    pub async fn send_suggestion(
        &self,
        chat_id: &str,
        user_id: &str,
    ) -> Result<SendSuggestionAnswer> {
        self.remote.send_suggestion(chat_id, user_id).await
    }

    pub async fn quiet_send_suggestion(&self, chat_id: &str, until: DateTime<Utc>) -> Result<()> {
        self.remote.quiet_send_suggestion(chat_id, until).await
    }
}

#[cfg(test)]
mod tests {
    use chrono::Weekday::{Fri, Mon, Thu, Tue, Wed};

    use super::*;

    fn at(text: &str) -> DateTime<Utc> {
        text.parse().unwrap()
    }

    fn suggestion(zone: &str) -> SendSuggestion {
        SendSuggestion {
            hours: MailboxWorkingHours {
                days: vec![Mon, Tue, Wed, Thu, Fri],
                start: NaiveTime::from_hms_opt(8, 0, 0).unwrap(),
                end: NaiveTime::from_hms_opt(17, 0, 0).unwrap(),
                time_zone: Some(zone.to_owned()),
                locale: None,
            },
            quiet_until: None,
        }
    }

    #[test]
    fn the_next_working_day_is_suggested_outside_the_working_hours() {
        let berlin = suggestion("W. Europe Standard Time");
        // Friday, October 9, 2026: Berlin is two hours ahead of UTC.
        assert_eq!(berlin.time(at("2026-10-09T09:00:00Z")), None);
        let early = berlin.time(at("2026-10-09T04:00:00Z"));
        assert_eq!(early, Some(at("2026-10-09T06:00:00Z")));
        let evening = berlin.time(at("2026-10-09T16:00:00Z"));
        assert_eq!(evening, Some(at("2026-10-12T06:00:00Z")));
    }

    #[test]
    fn half_an_hour_before_work_counts_as_work() {
        let berlin = suggestion("W. Europe Standard Time");
        assert_eq!(berlin.time(at("2026-10-09T05:30:00Z")), None);
        assert!(berlin.time(at("2026-10-09T05:29:00Z")).is_some());
    }

    #[test]
    fn the_hours_count_where_the_person_is() {
        let tokyo = suggestion("Tokyo Standard Time");
        let monday = tokyo.time(at("2026-10-09T09:00:00Z"));
        assert_eq!(monday, Some(at("2026-10-11T23:00:00Z")));
        assert_eq!(tokyo.time(at("2026-10-12T00:00:00Z")), None);
    }

    #[test]
    fn the_start_follows_the_change_to_winter_time() {
        let berlin = suggestion("W. Europe Standard Time");
        let monday = berlin.time(at("2026-10-23T18:00:00Z"));
        assert_eq!(monday, Some(at("2026-10-26T07:00:00Z")));
    }

    #[test]
    fn nothing_is_suggested_while_quiet_or_without_usable_hours() {
        let evening = at("2026-10-09T16:00:00Z");
        let mut berlin = suggestion("W. Europe Standard Time");
        berlin.quiet_until = Some(at("2026-10-12T06:00:00Z"));
        assert_eq!(berlin.time(evening), None);
        assert!(berlin.time(at("2026-10-12T18:00:00Z")).is_some());
        assert_eq!(suggestion("Customized Time Zone").time(evening), None);
        let mut night = suggestion("UTC");
        night.hours.start = NaiveTime::from_hms_opt(22, 0, 0).unwrap();
        assert_eq!(night.time(evening), None);
        let mut nobody = suggestion("UTC");
        nobody.hours.days.clear();
        assert_eq!(nobody.time(evening), None);
    }
}
