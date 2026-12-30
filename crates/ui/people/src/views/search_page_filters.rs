use app_ui_kit::search_filters::{DateRange, Sender, same_user, user_mri};
use chrono::NaiveDate;
use store::{MessageRecord, SearchHit};
use teams_core::substrate_search::{FileFilter, FileKind, MessageFilter, SearchFile};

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

/// What the messages and files tabs narrow the results down to.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filters {
    pub kind: Option<Kind>,
    pub place: Option<Place>,
    pub from: Option<Sender>,
    pub date: Option<DateRange>,
    pub mentions_me: bool,
    pub has_attachment: bool,
    pub hide_apps: bool,
    pub file_kind: Option<FileKind>,
}

impl Filters {
    pub fn is_active(&self) -> bool {
        *self != Self::default()
    }

    pub fn of_messages(&self) -> Filters {
        Filters {
            file_kind: None,
            ..self.clone()
        }
    }

    pub fn of_files(&self) -> Filters {
        Filters {
            place: self.place.clone(),
            from: self.from.clone(),
            file_kind: self.file_kind,
            ..Filters::default()
        }
    }

    pub fn file_filters(&self, team_id: Option<String>) -> Vec<FileFilter> {
        let author = self.from.as_ref().map(|sender| FileFilter::Author {
            name: sender.name.clone(),
        });
        let place = self.place.as_ref().map(|place| match &place.selection {
            Selection::Chat(thread_id) => FileFilter::InChat {
                thread_id: thread_id.clone(),
            },
            Selection::Channel(thread_id) => FileFilter::InChannel {
                thread_id: thread_id.clone(),
                team_id: team_id.unwrap_or_default(),
            },
        });
        let kind = self.file_kind.map(FileFilter::Kind);
        [author, place, kind].into_iter().flatten().collect()
    }

    /// The same for the files of the demo.
    pub fn admits_file(&self, file: &SearchFile) -> bool {
        let extension = file.name.rsplit('.').next().unwrap_or_default();
        self.from
            .as_ref()
            .is_none_or(|sender| file.author.as_deref() == Some(sender.name.as_str()))
            && self
                .file_kind
                .is_none_or(|kind| kind.extensions().contains(&extension))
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
        let date = self.date.map(|range| range.server_filter(today));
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

fn mentions(record: &MessageRecord, my_id: Option<&str>) -> bool {
    let is_me = |id: &str| my_id.is_some_and(|my_id| same_user(id, my_id));
    teams_core::mentions(record)
        .iter()
        .any(|mention| mention.mentioned_user().is_some_and(is_me))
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
