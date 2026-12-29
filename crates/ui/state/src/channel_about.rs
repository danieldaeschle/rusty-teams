//! What the details pane of a channel shows besides its messages: the people, the description and
//! the latest changes.

use std::collections::HashMap;

use chrono::{DateTime, Utc};
use gpui_kit::Context;
use teams_core::roster_event::roster_event;

use crate::app_state::AppState;
use crate::call_rows::CallNames;
use crate::chat_members::MemberRow;
use crate::people::local_names;
use crate::runtime;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ChannelAbout {
    pub channel_id: String,
    /// `None` until Teams answered, or when it did not.
    pub description: Option<String>,
    pub people: Vec<MemberRow>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ChannelUpdate {
    pub message_id: String,
    pub text: String,
    pub created_at: DateTime<Utc>,
}

impl AppState {
    pub fn channel_about(&self, channel_id: &str) -> Option<&ChannelAbout> {
        self.channel_about
            .as_ref()
            .filter(|about| about.channel_id == channel_id)
    }

    pub fn load_channel_about(&mut self, channel_id: &str, cx: &mut Context<Self>) {
        if self.channel_about(channel_id).is_none() {
            self.channel_about = Some(ChannelAbout {
                channel_id: channel_id.to_owned(),
                ..ChannelAbout::default()
            });
        }
        if self.mode.demo {
            let people = crate::demo::team_members()
                .into_iter()
                .filter_map(|member| Some((member.user_id?, member.name)))
                .collect();
            let description = self
                .channel_about(channel_id)
                .and_then(|about| about.description.clone())
                .unwrap_or_else(|| crate::demo::channel_description(channel_id));
            self.keep_channel_people(channel_id, people, cx);
            self.keep_channel_description(channel_id, description, cx);
            return;
        }
        let Some(engine) = self.engine.clone() else {
            return;
        };
        let description = self.load_channel_description(channel_id, cx);
        let id = channel_id.to_owned();
        let people = runtime::spawn(async move { engine.channel_people(&id).await });
        let id = channel_id.to_owned();
        cx.spawn(async move |this, cx| {
            if let Some(description) = description.await {
                this.update(cx, |state, cx| {
                    state.keep_channel_description(&id, description, cx)
                })
                .ok();
            }
            if let Ok(Ok(people)) = people.await {
                this.update(cx, |state, cx| state.keep_channel_people(&id, people, cx))
                    .ok();
            }
        })
        .detach();
    }

    pub(crate) fn keep_channel_description(
        &mut self,
        channel_id: &str,
        description: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(about) = self
            .channel_about
            .as_mut()
            .filter(|about| about.channel_id == channel_id)
        {
            about.description = Some(description.trim().to_owned());
            self.changed(cx);
        }
    }

    fn keep_channel_people(
        &mut self,
        channel_id: &str,
        people: Vec<(String, String)>,
        cx: &mut Context<Self>,
    ) {
        let me = self.directory.me.as_ref().map(|me| me.user_id.clone());
        let Some(about) = self
            .channel_about
            .as_mut()
            .filter(|about| about.channel_id == channel_id)
        else {
            return;
        };
        about.people = people
            .into_iter()
            .map(|(user_id, name)| MemberRow {
                is_self: me.as_ref() == Some(&user_id),
                user_id: Some(user_id),
                name,
                is_agent: false,
                removable: false,
            })
            .collect();
        about
            .people
            .sort_by_cached_key(|row| store::name_sort_key(&row.name));
        self.changed(cx);
    }

    /// Newest first: who came and went, a new name and the other lines Teams itself writes.
    pub fn channel_updates(&self, channel_id: &str, limit: usize) -> Vec<ChannelUpdate> {
        let records = self
            .store
            .system_messages(channel_id, limit)
            .unwrap_or_default();
        let names = if records.is_empty() {
            HashMap::new()
        } else {
            local_names(self)
        };
        let names = CallNames {
            my_user_id: self.directory.me.as_ref().map(|me| me.user_id.as_str()),
            names: &names,
        };
        records
            .iter()
            .filter_map(|record| {
                Some(ChannelUpdate {
                    text: names.roster_line(&roster_event(record)?),
                    message_id: record.message_id.clone(),
                    created_at: record.created_at,
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, TestAppContext};

    use crate::app_state::{AppState, Mode};

    #[gpui_kit::test]
    fn an_edited_description_stays_and_an_answer_for_another_channel_is_dropped(
        cx: &mut TestAppContext,
    ) {
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Mode::default()
        };
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, mode)));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.load_channel_about("one", cx);
                let about = state.channel_about("one").unwrap();
                assert!(!about.people.is_empty());
                state.keep_channel_description("one", " New ".to_owned(), cx);
                state.load_channel_about("one", cx);
                let text = |state: &AppState| state.channel_about("one")?.description.clone();
                assert_eq!(text(state).as_deref(), Some("New"));
                state.keep_channel_description("two", "Other".to_owned(), cx);
                assert_eq!(text(state).as_deref(), Some("New"));
                state.load_channel_about("two", cx);
                assert!(state.channel_about("one").is_none());
            })
        });
    }
}
