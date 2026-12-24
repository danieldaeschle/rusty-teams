use app_widgets::search_filters::{DateRange, Sender, same_user, user_mri};
use chrono::{DateTime, Days, Duration, Local, NaiveDate, NaiveTime, TimeZone as _, Utc};
use store::{MessageRecord, SearchHit};
use teams_core::substrate_search::MessageFilter;

use crate::app_state::Selection;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Chat,
    Channel,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub selection: Selection,
    pub title: String,
}

/// What the messages tab narrows the results down to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filters {
    pub kind: Option<Kind>,
    pub place: Option<Place>,
    pub from: Option<Sender>,
    pub date: Option<DateRange>,
    pub mentions_me: bool,
    pub has_attachment: bool,
    pub hide_apps: bool,
}

impl Filters {
    pub fn is_active(&self) -> bool {
        *self != Self::default()
    }

    pub fn server_filters(&self, today: NaiveDate) -> Vec<MessageFilter> {
        let place = self.place.as_ref().map(|place| match &place.selection {
            Selection::Chat(thread_id) => MessageFilter::InChat {
                thread_id: thread_id.clone(),
            },
            Selection::Channel(thread_id) => MessageFilter::InChannel {
                thread_id: thread_id.clone(),
            },
        });
        let kind = self.kind.map(|kind| match kind {
            Kind::Chat => MessageFilter::ChatsOnly,
            Kind::Channel => MessageFilter::ChannelsOnly,
        });
        let from = self.from.as_ref().map(|sender| MessageFilter::FromSender {
            mri: user_mri(&sender.user_id),
        });
        let date = self.date.map(|range| {
            let (first, last) = range.days(today);
            MessageFilter::Sent {
                from: start_of(first),
                before: start_of(last + Days::new(1)),
            }
        });
        let mentions = self.mentions_me.then_some(MessageFilter::MentionsMe);
        let attachment = self.has_attachment.then_some(MessageFilter::HasAttachment);
        let apps = self.hide_apps.then_some(MessageFilter::WithoutApps);
        [place, kind, from, date, mentions, attachment, apps]
            .into_iter()
            .flatten()
            .collect()
    }

    /// The same for a message from the cache.
    pub fn admits(
        &self,
        hit: &SearchHit,
        record: Option<&MessageRecord>,
        selection: &Selection,
        my_id: Option<&str>,
        today: NaiveDate,
    ) -> bool {
        let kind = match selection {
            Selection::Chat(_) => Kind::Chat,
            Selection::Channel(_) => Kind::Channel,
        };
        let sent_on = app_base::format::Zone::Local
            .at(hit.created_at)
            .date_naive();
        let sender_id = hit.sender_id.as_deref();
        let is_from = |sender: &Sender| sender_id.is_some_and(|id| same_user(id, &sender.user_id));
        self.kind.is_none_or(|wanted| wanted == kind)
            && self
                .place
                .as_ref()
                .is_none_or(|place| place.selection == *selection)
            && self.from.as_ref().is_none_or(is_from)
            && self.date.is_none_or(|range| range.contains(sent_on, today))
            && (!self.mentions_me || record.is_some_and(|record| mentions(record, my_id)))
            && (!self.has_attachment || record.is_some_and(has_attachment))
            && !(self.hide_apps && record.is_some_and(is_from_app))
    }
}

fn start_of(day: NaiveDate) -> DateTime<Utc> {
    let midnight = day.and_time(NaiveTime::MIN);
    // Where the clock goes forward at midnight, the day starts an hour later.
    let mut starts = (0..3).map(|hour| midnight + Duration::hours(hour));
    starts
        .find_map(|start| Local.from_local_datetime(&start).earliest())
        .map_or_else(|| midnight.and_utc(), |start| start.to_utc())
}

fn mentions(record: &MessageRecord, my_id: Option<&str>) -> bool {
    let is_me = |id: &str| my_id.is_some_and(|my_id| same_user(id, my_id));
    teams_core::mentions(record)
        .iter()
        .any(|mention| mention.user_id.as_deref().is_some_and(is_me))
}

fn has_attachment(record: &MessageRecord) -> bool {
    !teams_core::files(record).is_empty() || !teams_core::images(record).is_empty()
}

fn is_from_app(record: &MessageRecord) -> bool {
    record.sender_application_id.is_some()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(sender: &str) -> SearchHit {
        SearchHit {
            conversation_id: "chat".into(),
            message_id: "1".into(),
            sender_id: Some(sender.into()),
            sender_name: None,
            created_at: chrono::Utc::now(),
            snippet: String::new(),
        }
    }

    #[test]
    fn a_cached_message_passes_the_same_filters_as_one_of_teams() {
        let today = chrono::Local::now().date_naive();
        let chat = Selection::Chat("chat".into());
        let admits =
            |filters: &Filters| filters.admits(&hit("ann"), None, &chat, Some("me"), today);
        let ann = Sender {
            user_id: "8:orgid:ANN".into(),
            name: "Ann".into(),
        };
        let mut filters = Filters::default();
        assert!(!filters.is_active() && admits(&filters));
        filters.from = Some(ann);
        filters.kind = Some(Kind::Chat);
        filters.date = Some(DateRange::ThisWeek);
        assert!(filters.is_active() && admits(&filters));
        assert_eq!(filters.server_filters(today).len(), 3);
        filters.kind = Some(Kind::Channel);
        assert!(!admits(&filters));
        filters.kind = None;
        filters.mentions_me = true;
        assert!(!admits(&filters));
    }

    #[test]
    fn hiding_apps_leaves_only_what_people_wrote() {
        let today = chrono::Local::now().date_naive();
        let chat = Selection::Chat("chat".into());
        let filters = Filters {
            hide_apps: true,
            ..Filters::default()
        };
        let person = MessageRecord::default();
        let app = MessageRecord {
            sender_application_id: Some("wiki".into()),
            ..MessageRecord::default()
        };
        let admits = |record| filters.admits(&hit("ann"), Some(record), &chat, None, today);
        assert!(admits(&person) && !admits(&app));
        assert_eq!(filters.server_filters(today), [MessageFilter::WithoutApps]);
    }
}
