use std::collections::{HashMap, HashSet};

use crate::i18n::tr;
use chrono::NaiveDate;
use teams_core::substrate_search::{SearchMessage, SearchPerson, split_highlights};

use super::switcher::MessageResult;
use crate::app_state::{MessageJump, Selection};
use crate::format;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonResult {
    pub user_id: String,
    pub name: String,
    pub subtitle: String,
}

pub fn people_results(
    people: &[SearchPerson],
    shown_titles: &HashSet<String>,
    my_user_id: Option<&str>,
    limit: usize,
) -> Vec<PersonResult> {
    people
        .iter()
        .filter_map(|person| {
            let user_id = person.user_id.clone()?;
            let subtitle = person_subtitle(person);
            Some(PersonResult {
                user_id,
                name: person.display_name.clone(),
                subtitle,
            })
        })
        .filter(|person| Some(person.user_id.as_str()) != my_user_id)
        .filter(|person| !shown_titles.contains(&person.name))
        .take(limit)
        .collect()
}

fn person_subtitle(person: &SearchPerson) -> String {
    let primary = person
        .job_title
        .as_deref()
        .filter(|title| !title.is_empty())
        .or_else(|| person.email_addresses.first().map(String::as_str));
    let extra = person
        .company_name
        .as_deref()
        .filter(|name| !name.is_empty())
        .or_else(|| {
            person
                .job_title
                .as_deref()
                .filter(|title| !title.is_empty())
                .and_then(|_| {
                    person
                        .department
                        .as_deref()
                        .filter(|department| !department.is_empty())
                })
        });
    [primary, extra]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(", ")
}

pub fn server_message_results(
    messages: &[SearchMessage],
    conversations: &HashMap<String, (String, Selection)>,
    today: NaiveDate,
    offset: app_base::format::Zone,
) -> Vec<MessageResult> {
    messages
        .iter()
        .filter_map(|message| {
            let (conversation, selection) = conversations.get(&message.conversation_id)?.clone();
            let highlighted = split_highlights(
                message
                    .highlighted_summary
                    .as_deref()
                    .unwrap_or(&message.preview),
            );
            Some(MessageResult {
                jump: MessageJump {
                    selection,
                    message_id: message.message_id.clone(),
                    root_message_id: message.root_message_id.clone(),
                },
                author: message
                    .sender_name
                    .clone()
                    .unwrap_or_else(|| tr("switcher.unknown_sender")),
                conversation,
                date: message
                    .sent_at
                    .map(|sent_at| format::list_time_label(sent_at, today, offset))
                    .unwrap_or_default(),
                snippet: highlighted.text.replace(['\n', '\r'], " "),
                matches: highlighted.hits,
            })
        })
        .collect()
}

pub fn merge_messages(
    local: &[MessageResult],
    suggestions: &[MessageResult],
    queried: &[MessageResult],
    preview_limit: usize,
) -> Vec<MessageResult> {
    // The preview limit must not truncate the ranked Messages page.
    let mut seen = HashSet::new();
    queried
        .iter()
        .chain(suggestions)
        .chain(local)
        .filter(|message| seen.insert(message.key()))
        .take(preview_limit.max(queried.len()))
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(user_id: &str, name: &str) -> SearchPerson {
        SearchPerson {
            reference_id: None,
            user_id: Some(user_id.to_owned()),
            mri: None,
            display_name: name.to_owned(),
            given_name: None,
            surname: None,
            email_addresses: Vec::new(),
            user_principal_name: None,
            job_title: Some("Engineer".to_owned()),
            department: Some("AI".to_owned()),
            company_name: None,
            office_location: None,
            people_subtype: None,
        }
    }

    fn message(id: &str, conversation_id: &str) -> MessageResult {
        MessageResult {
            jump: MessageJump {
                selection: Selection::Chat(conversation_id.to_owned()),
                message_id: id.to_owned(),
                root_message_id: None,
            },
            author: "Ada".to_owned(),
            conversation: "Chat".to_owned(),
            date: String::new(),
            snippet: String::new(),
            matches: Vec::new(),
        }
    }

    #[test]
    fn people_skip_me_shown_chats_and_entries_without_an_id() {
        let mut nameless = person("x", "No Id");
        nameless.user_id = None;
        let people = [
            person("me", "Me Myself"),
            person("a", "Ada Lovelace"),
            person("b", "Grace Hopper"),
            nameless,
        ];
        let shown = HashSet::from(["Ada Lovelace".to_owned()]);
        let results = people_results(&people, &shown, Some("me"), 5);
        assert_eq!(
            results,
            [PersonResult {
                user_id: "b".to_owned(),
                name: "Grace Hopper".to_owned(),
                subtitle: "Engineer, AI".to_owned(),
            }]
        );
    }

    #[test]
    fn an_external_person_shows_email_and_organization() {
        let mut person = person("ada", "Ada Lovelace");
        person.job_title = None;
        person.department = None;
        person.email_addresses = vec!["ada@other.example".into()];
        person.company_name = Some("Other AG".into());
        let results = people_results(&[person], &HashSet::new(), None, 5);
        assert_eq!(results[0].subtitle, "ada@other.example, Other AG");
    }

    #[test]
    fn server_messages_need_a_known_conversation_and_keep_highlights() {
        let conversations = HashMap::from([(
            "19:a".to_owned(),
            ("Ada".to_owned(), Selection::Chat("19:a".to_owned())),
        )]);
        let hit = |conversation_id: &str| SearchMessage {
            conversation_id: conversation_id.to_owned(),
            message_id: "1".to_owned(),
            highlighted_summary: Some("the <c0>build</c0>\nis green".to_owned()),
            ..SearchMessage::default()
        };
        let today = NaiveDate::from_ymd_opt(2026, 11, 8).unwrap();
        let offset = chrono::FixedOffset::east_opt(0).unwrap().into();
        let results = server_message_results(
            &[hit("19:a"), hit("19:unknown")],
            &conversations,
            today,
            offset,
        );
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].snippet, "the build is green");
        assert_eq!(results[0].matches, [4..9]);
    }

    #[test]
    fn a_full_cache_does_not_hide_a_channel_suggestion() {
        let mut post = message("1", "19:reviews");
        post.jump.selection = Selection::Channel("19:reviews".into());
        let merged = merge_messages(
            &[message("1", "19:a"), message("2", "19:a")],
            &[post],
            &[],
            2,
        );
        assert_eq!(merged[0].key(), ("19:reviews", "1"));
        assert_eq!(merged[1].key(), ("19:a", "1"));
    }

    #[test]
    fn merged_messages_keep_server_order_without_duplicates() {
        let merged = merge_messages(
            &[message("1", "19:a"), message("3", "19:a")],
            &[message("2", "19:a"), message("1", "19:a")],
            &[],
            3,
        );
        let ids: Vec<&str> = merged
            .iter()
            .map(|message| message.jump.message_id.as_str())
            .collect();
        assert_eq!(ids, ["2", "1", "3"]);
    }
}
