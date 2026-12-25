use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};

use crate::fuzzy;
use crate::i18n::tr;
use chrono::NaiveDate;
use store::folded_name;
use teams_core::search_message_preview;
use teams_core::substrate_search::{
    BestMatch, CHANNEL_GROUP, CHAT_GROUP, PEOPLE_GROUP, SearchChat, SearchFile, SearchMessage,
    SearchPerson, Suggestions,
};

use super::switcher::{Candidate, MessageResult};
use super::switcher_people::{PeopleIndex, member_subtitle};
use super::switcher_rows::FileResult;
use crate::app_state::{AppState, MessageJump, Selection};
use crate::format;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonResult {
    pub user_id: String,
    pub name: String,
    pub subtitle: String,
}

pub fn server_person_results(
    people: &[SearchPerson],
    my_user_id: Option<&str>,
) -> Vec<PersonResult> {
    let mut seen = HashSet::new();
    people
        .iter()
        .filter_map(|person| {
            Some(PersonResult {
                user_id: person.user_id.clone()?,
                name: person.display_name.clone(),
                subtitle: person_subtitle(person),
            })
        })
        .filter(|person| Some(person.user_id.as_str()) != my_user_id)
        .filter(|person| seen.insert(person.user_id.clone()))
        .collect()
}

/// The user of this account, also before their profile has loaded.
pub fn my_user_id(state: &AppState) -> Option<String> {
    let me = state.directory.me.as_ref().map(|me| me.user_id.clone());
    me.or_else(|| state.store.meta("me_user_id").ok().flatten())
}

pub fn personal_person_results(
    people: Vec<chatsvc::personal::PersonalPerson>,
    my_user_id: Option<&str>,
) -> Vec<PersonResult> {
    people
        .into_iter()
        .filter(|person| Some(person.user_id.as_str()) != my_user_id)
        .map(|person| {
            let subtitle = [person.email.as_deref(), person.organization.as_deref()]
                .into_iter()
                .flatten()
                .filter(|part| !part.is_empty())
                .collect::<Vec<_>>()
                .join(", ");
            PersonResult {
                user_id: person.user_id,
                name: person.display_name,
                subtitle,
            }
        })
        .collect()
}

/// A broad query matches many people by mail or job title, so chats need room too.
const MAX_TOP_PEOPLE: usize = 3;

/// Puts the conversations in the order of Teams' own search, which also matches mail and job
/// titles. Every local result stays, and Teams' extra ones fill the list up to the limit.
pub fn in_server_order(
    suggestions: &Suggestions,
    local: &[Candidate],
    candidates: &[(String, Candidate)],
    index: &PeopleIndex,
    limit: usize,
) -> Vec<Candidate> {
    let known = known_conversations(local, candidates, index);
    let is_local = |candidate: &Candidate| {
        local
            .iter()
            .any(|shown| shown.selection == candidate.selection)
    };
    let mut free = limit.saturating_sub(local.len());
    let mut seen = HashSet::new();
    let local_people = local
        .iter()
        .filter(|candidate| index.is_one_on_one(&candidate.selection));
    let mut ordered: Vec<Candidate> = server_people(suggestions, index, &known)
        .into_iter()
        .chain(local_people.cloned())
        .chain(server_chats_and_channels(suggestions, index, &known))
        .chain(local.iter().cloned())
        .filter(|candidate| seen.insert(candidate.selection.conversation_id().to_owned()))
        .collect();
    let best = best_match_ids(suggestions, index);
    ordered.sort_by_key(|candidate| {
        let id = candidate.selection.conversation_id();
        best.iter()
            .position(|best| *best == id)
            .unwrap_or(best.len())
    });
    ordered.retain(|candidate| {
        let fits = is_local(candidate) || free > 0;
        if !is_local(candidate) {
            free = free.saturating_sub(1);
        }
        fits
    });
    ordered
}

/// The local results that stay once Teams has answered.
pub fn confirmed_local(
    query: &str,
    suggestions: &Suggestions,
    local: &[Candidate],
    index: &PeopleIndex,
    limit: usize,
) -> Vec<Candidate> {
    local
        .iter()
        .filter(|candidate| !is_scattered_person(query, candidate, suggestions, index))
        .take(limit)
        .cloned()
        .collect()
}

/// Someone found by letters inside their name, such as "js" in "Jonas", whom Teams did not find.
fn is_scattered_person(
    query: &str,
    candidate: &Candidate,
    suggestions: &Suggestions,
    index: &PeopleIndex,
) -> bool {
    let shown = index.shown_in(std::slice::from_ref(candidate));
    let is_shown = |person: &SearchPerson| match &person.user_id {
        Some(user_id) => shown.contains(user_id, &person.display_name),
        None => folded_name(&person.display_name) == folded_name(&candidate.title),
    };
    index.is_one_on_one(&candidate.selection)
        && !index.is_named(query, candidate)
        && !fuzzy::is_made_of_word_starts(query, &folded_name(&candidate.title))
        && !suggestions.people.iter().any(is_shown)
}

/// The conversations and people that Teams puts above all others, as in `Row::id`.
pub fn best_match_ids<'a>(suggestions: &'a Suggestions, index: &'a PeopleIndex) -> Vec<&'a str> {
    let best = suggestions.best_matches.iter();
    best.filter_map(|best| best_match_id(best, suggestions, index))
        .collect()
}

fn best_match_id<'a>(
    best: &BestMatch,
    suggestions: &'a Suggestions,
    index: &'a PeopleIndex,
) -> Option<&'a str> {
    let is_best = |group, reference_id: &Option<String>| best.is(group, reference_id.as_deref());
    let mut people = suggestions.people.iter();
    let mut chats = suggestions.chats.iter();
    let mut channels = suggestions.channels.iter();
    let person = people
        .find(|person| is_best(PEOPLE_GROUP, &person.reference_id))
        .and_then(|person| person.user_id.as_deref())
        .map(|user_id| index.one_on_one_with(user_id).unwrap_or(user_id));
    let chat = chats
        .find(|chat| is_best(CHAT_GROUP, &chat.reference_id))
        .map(|chat| chat.thread_id.as_str());
    let channel = channels
        .find(|channel| is_best(CHANNEL_GROUP, &channel.reference_id))
        .map(|channel| channel.thread_id.as_str());
    person.or(chat).or(channel)
}

/// By conversation id, with the local result where there is one.
fn known_conversations<'a>(
    local: &'a [Candidate],
    candidates: &'a [(String, Candidate)],
    index: &PeopleIndex,
) -> HashMap<&'a str, &'a Candidate> {
    candidates
        .iter()
        .map(|(_, candidate)| candidate)
        .chain(local)
        .filter(|candidate| !index.is_pair_duplicate(&candidate.selection))
        .map(|candidate| (candidate.selection.conversation_id(), candidate))
        .collect()
}

fn server_people(
    suggestions: &Suggestions,
    index: &PeopleIndex,
    known: &HashMap<&str, &Candidate>,
) -> Vec<Candidate> {
    suggestions
        .people
        .iter()
        .filter_map(|person| top_person(person, index, known))
        .take(MAX_TOP_PEOPLE)
        .collect()
}

fn server_chats_and_channels(
    suggestions: &Suggestions,
    index: &PeopleIndex,
    known: &HashMap<&str, &Candidate>,
) -> Vec<Candidate> {
    let chats = suggestions
        .chats
        .iter()
        .filter_map(|chat| Some(found_chat(chat, index, known.get(chat.thread_id.as_str())?)));
    let channels = suggestions
        .channels
        .iter()
        .filter_map(|channel| known.get(channel.thread_id.as_str()).copied().cloned());
    chats.chain(channels).collect()
}

fn top_person(
    person: &SearchPerson,
    index: &PeopleIndex,
    known: &HashMap<&str, &Candidate>,
) -> Option<Candidate> {
    let chat_id = index.one_on_one_with(person.user_id.as_deref()?)?;
    let mut candidate = (*known.get(chat_id)?).clone();
    let subtitle = person_subtitle(person);
    if !subtitle.is_empty() {
        candidate.subtitle = subtitle;
    }
    Some(candidate)
}

/// Names the member that Teams matched, as the title alone does not explain the result.
fn found_chat(chat: &SearchChat, index: &PeopleIndex, candidate: &Candidate) -> Candidate {
    let mut candidate = candidate.clone();
    let participants = index.group_participants(&candidate.selection);
    if let (Some(member), Some(participants)) = (chat.matching_members.first(), participants) {
        candidate.subtitle = member_subtitle(&member.display_name, participants);
    }
    candidate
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
            let highlighted = search_message_preview(message);
            Some(MessageResult {
                jump: MessageJump {
                    selection,
                    message_id: message.message_id.clone(),
                    root_message_id: message.root_message_id.clone(),
                },
                author_id: message.sender_mri.as_deref().map(user_id_of),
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

pub(super) fn user_id_of(mri: &str) -> String {
    mri.strip_prefix("8:orgid:").unwrap_or(mri).to_owned()
}

/// Files without an address cannot be opened, so they are left out.
pub fn file_results(files: &[SearchFile]) -> Vec<FileResult> {
    files
        .iter()
        .filter_map(|file| {
            Some(FileResult {
                name: file.name.clone(),
                author: file.author.clone(),
                url: file.url.clone()?,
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
    // The typeahead has Teams' best order. The preview limit must not cut the server's rows.
    let mut merged = distinct_messages(suggestions.iter().chain(queried));
    let limit = preview_limit.max(merged.len());
    merged.extend_from_slice(local);
    merged = distinct_messages(&merged);
    merged.truncate(limit);
    merged
}

fn distinct_messages<'a>(
    messages: impl IntoIterator<Item = &'a MessageResult>,
) -> Vec<MessageResult> {
    let mut distinct: Vec<MessageResult> = Vec::new();
    let mut places = HashMap::new();
    for message in messages {
        match places.entry(message.key()) {
            Entry::Vacant(place) => {
                place.insert(distinct.len());
                distinct.push(message.clone());
            }
            Entry::Occupied(place) => fill_gaps(&mut distinct[*place.get()], message),
        }
    }
    distinct
}

/// Another copy of a message may know the post it replies to, or the text that matched.
fn fill_gaps(kept: &mut MessageResult, copy: &MessageResult) {
    if kept.jump.root_message_id.is_none() {
        kept.jump.root_message_id = copy.jump.root_message_id.clone();
    }
    if kept.matches.is_empty() && !copy.matches.is_empty() {
        kept.snippet = copy.snippet.clone();
        kept.matches = copy.matches.clone();
    }
}

#[cfg(test)]
mod tests {
    use teams_core::substrate_search::ChatMember;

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
            author_id: None,
            author: "Ada".to_owned(),
            conversation: "Chat".to_owned(),
            date: String::new(),
            snippet: String::new(),
            matches: Vec::new(),
        }
    }

    fn server_result(highlighted_summary: Option<&str>, preview: &str) -> MessageResult {
        let conversations = HashMap::from([(
            "19:a".to_owned(),
            ("Ada".to_owned(), Selection::Chat("19:a".to_owned())),
        )]);
        let message = SearchMessage {
            conversation_id: "19:a".to_owned(),
            message_id: "1".to_owned(),
            highlighted_summary: highlighted_summary.map(str::to_owned),
            preview: preview.to_owned(),
            ..SearchMessage::default()
        };
        server_message_results(
            &[message],
            &conversations,
            NaiveDate::from_ymd_opt(2026, 11, 8).unwrap(),
            chrono::FixedOffset::east_opt(0).unwrap().into(),
        )
        .remove(0)
    }

    #[test]
    fn teams_order_puts_people_first_and_adds_what_only_teams_matched() {
        use super::super::switcher_people::tests::{candidates, chat, index, search};

        let _guard = crate::i18n::locale_test_lock();
        let chats = [
            chat("group", "Java basics", &["Ada", "Grace"]),
            chat("group", "Budget", &["Ada", "Linus"]),
            chat("group", "Linus", &["Linus"]),
            chat("oneOnOne", "Grace", &["Grace"]),
            chat("oneOnOne", "Linus", &["Linus"]),
        ];
        let suggestions = Suggestions {
            people: ["linus", "stranger", "grace"]
                .map(|id| person(id, id))
                .into(),
            chats: vec![
                SearchChat {
                    thread_id: chats[1].id.clone(),
                    total_members: 3,
                    matching_members: vec![ChatMember {
                        display_name: "Linus".into(),
                        mri: None,
                    }],
                    ..Default::default()
                },
                SearchChat {
                    thread_id: chats[2].id.clone(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        };
        let shown = in_server_order(
            &suggestions,
            &search("ja", &chats, 5),
            &candidates(&chats),
            &index(&chats),
            5,
        );
        let rows: Vec<(&str, &str)> = shown
            .iter()
            .map(|row| (row.title.as_str(), row.subtitle.as_str()))
            .collect();
        assert_eq!(
            rows,
            [
                ("Linus", "Engineer, AI"),
                ("Grace", "Engineer, AI"),
                ("Budget", "Group chat with Linus, 3 participants"),
                ("Java basics", ""),
            ]
        );
    }

    #[test]
    fn a_person_only_the_local_search_found_stays_above_the_chats() {
        use super::super::switcher_people::tests::{candidates, chat, index, search};

        let chats = [
            chat("oneOnOne", "Anna Berg", &["Anna Berg"]),
            chat("oneOnOne", "Anna Lind", &["Anna Lind"]),
            chat("group", "Budget", &["Anna Berg", "Linus"]),
        ];
        let suggestions = Suggestions {
            people: vec![person("anna lind", "Anna Lind")],
            chats: vec![SearchChat {
                thread_id: chats[2].id.clone(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let shown = in_server_order(
            &suggestions,
            &search("anna", &chats, 5),
            &candidates(&chats),
            &index(&chats),
            5,
        );
        let titles: Vec<&str> = shown.iter().map(|row| row.title.as_str()).collect();
        assert_eq!(titles, ["Anna Lind", "Anna Berg", "Budget"]);
    }

    #[test]
    fn a_person_with_scattered_letters_needs_teams_to_stay() {
        use super::super::switcher_people::tests::{chat, index, search};

        let chats = [
            chat("oneOnOne", "Jonas", &["Jonas"]),
            chat("oneOnOne", "Jens", &["Jens"]),
            chat("oneOnOne", "Js Person", &["Js Person"]),
            chat("oneOnOne", "John Smith", &["John Smith"]),
            chat("group", "Jobs", &["Ada", "Grace"]),
        ];
        let local = search("js", &chats, usize::MAX);
        let titles = |people: Vec<SearchPerson>, limit| -> Vec<String> {
            let suggestions = Suggestions {
                people,
                ..Default::default()
            };
            let kept = confirmed_local("js", &suggestions, &local, &index(&chats), limit);
            let mut titles: Vec<String> = kept.into_iter().map(|row| row.title).collect();
            titles.sort();
            titles
        };
        let without_id = SearchPerson {
            user_id: None,
            ..person("", "Jens")
        };
        assert_eq!(local.len(), 5);
        assert_eq!(titles(Vec::new(), 3), ["Jobs", "John Smith", "Js Person"]);
        for jens in [person("jens", "J."), without_id] {
            assert_eq!(
                titles(vec![jens], 5),
                ["Jens", "Jobs", "John Smith", "Js Person"]
            );
        }
    }

    #[test]
    fn a_local_person_stays_above_the_chats_below_a_typed_title() {
        use super::super::switcher_people::tests::{candidates, chat, index, search};

        let chats = [
            chat("group", "Design", &["Ada", "Grace"]),
            chat("oneOnOne", "Designer", &["Designer"]),
            chat("group", "Budget", &["Ada", "Linus"]),
        ];
        let suggestions = Suggestions {
            chats: vec![SearchChat {
                thread_id: chats[2].id.clone(),
                ..Default::default()
            }],
            ..Default::default()
        };
        let local = search("design", &chats, 5);
        let all = candidates(&chats);
        let order = in_server_order(&suggestions, &local, &all, &index(&chats), 5);
        let titles: Vec<&str> = order.iter().map(|row| row.title.as_str()).collect();
        assert_eq!(titles, ["Designer", "Budget", "Design"]);
    }

    #[test]
    fn the_best_matches_of_teams_come_first_in_their_order() {
        use super::super::switcher_people::tests::{candidates, chat, index};

        let chats = [
            chat("oneOnOne", "Ada", &["Ada"]),
            chat("oneOnOne", "Grace", &["Grace"]),
            chat("group", "Budget", &["Ada", "Grace"]),
        ];
        let known = |id: &str| SearchPerson {
            reference_id: Some(format!("ref.{id}")),
            ..person(id, id)
        };
        let best = |group: &str, reference_id: &str| BestMatch {
            group: group.to_owned(),
            reference_id: reference_id.to_owned(),
        };
        let suggestions = Suggestions {
            people: vec![known("ada"), known("grace")],
            chats: vec![SearchChat {
                reference_id: Some("ref.budget".to_owned()),
                thread_id: chats[2].id.clone(),
                ..Default::default()
            }],
            best_matches: vec![
                best("Chat", "ref.budget"),
                best("Chat", "ref.ada"),
                best("File", "ref.unknown"),
                best("People", "ref.grace"),
            ],
            ..Default::default()
        };
        let all = candidates(&chats);
        let order = in_server_order(&suggestions, &[], &all, &index(&chats), 5);
        let titles: Vec<&str> = order.iter().map(|row| row.title.as_str()).collect();
        assert_eq!(titles, ["Budget", "Grace", "Ada"]);
    }

    #[test]
    fn teams_order_never_drops_a_local_group() {
        use super::super::switcher_people::tests::{candidates, chat, index, search};

        let names = ["Design A", "Design B", "Design C", "Other D", "Other E"];
        let chats = names.map(|name| chat("group", name, &["Ada", "Grace"]));
        let suggestions = Suggestions {
            chats: [3, 4]
                .map(|index| SearchChat {
                    thread_id: chats[index].id.clone(),
                    ..Default::default()
                })
                .into(),
            ..Default::default()
        };
        let local = search("design", &chats, 5);
        let titles = |limit| -> Vec<String> {
            let order = in_server_order(
                &suggestions,
                &local,
                &candidates(&chats),
                &index(&chats),
                limit,
            );
            order.into_iter().map(|row| row.title).collect()
        };
        assert_eq!(titles(4), ["Other D", "Design A", "Design B", "Design C"]);
        assert_eq!(titles(5).len(), 5);
        assert_eq!(titles(2).len(), local.len());
    }

    #[test]
    fn people_skip_me_and_entries_without_an_id() {
        let mut nameless = person("x", "No Id");
        nameless.user_id = None;
        let people = [
            person("me", "Me Myself"),
            person("b", "Grace Hopper"),
            nameless,
        ];
        let results = server_person_results(&people, Some("me"));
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
        let results = server_person_results(&[person], None);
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
    fn server_summaries_render_links_and_entities_as_text_with_ranges() {
        let with_summary = server_result(
            Some(
                r#"See <a href="https://example.test/x?a=1&amp;b=2"><c0>docs</c0></a> &amp; <c0>notes</c0>"#,
            ),
            "",
        );
        assert_eq!(with_summary.snippet, "See docs & notes");
        assert_eq!(with_summary.matches, [4..8, 11..16]);
        let fallback = server_result(None, r#"<a href="https://example.test/">link</a> open"#);
        assert_eq!(fallback.snippet, "link open");
        assert!(fallback.matches.is_empty());
    }

    #[test]
    fn server_summaries_keep_highlight_ranges_across_links_and_entities() {
        let around_link = server_result(
            Some(r#"<c0>See <a href="https://example.test/">docs</a></c0>"#),
            "",
        );
        assert_eq!(around_link.snippet, "See docs");
        assert_eq!(around_link.matches, [0..8]);
        let inside_link = server_result(
            Some(r#"<a href="https://example.test/"><c0>Tom &amp; Jerry</c0></a>"#),
            "",
        );
        assert_eq!(inside_link.snippet, "Tom & Jerry");
        assert_eq!(inside_link.matches, [0..11]);
        let only_in_href = server_result(
            Some(r#"<a href="https://example.test/<c0>docs</c0>">label</a>"#),
            "",
        );
        assert_eq!(only_in_href.snippet, "label");
        assert!(only_in_href.matches.is_empty());
    }

    #[test]
    fn server_summaries_split_truncated_quotes_at_ddd() {
        let result = server_result(
            Some(r#"See <a href="https://x <ddd/> later <c0>hit</c0>"#),
            "",
        );
        assert_eq!(result.snippet, "See ... later hit");
        assert_eq!(result.matches, [14..17]);
    }

    #[test]
    fn server_summaries_keep_one_space_around_ddd() {
        let result = server_result(Some("end of one <ddd/> start of <c0>two</c0>"), "");
        assert_eq!(result.snippet, "end of one ... start of two");
        assert_eq!(result.matches, [24..27]);
    }

    #[test]
    fn server_summaries_drop_leading_fragments_that_contain_highlight_markers() {
        let result = server_result(
            Some(r#"<ddd/>.example/a.<c0>js</c0>" rel="noreferrer">docs</a> more <c0>js</c0>"#),
            "",
        );
        assert_eq!(result.snippet, "...docs more js");
        assert_eq!(result.matches, [13..15]);
    }

    #[test]
    fn server_summaries_keep_highlights_across_ddd() {
        let result = server_result(Some("<c0>open <ddd/> close</c0> x"), "");
        assert_eq!(result.snippet, "open ... close x");
        assert_eq!(result.matches, [0..14]);
    }

    #[test]
    fn server_summaries_drop_trailing_half_tags_and_leading_fragments_after_ddd() {
        let trailing = server_result(Some("See <a href=\"https://example.test/x"), "");
        assert_eq!(trailing.snippet, "See");
        assert!(trailing.matches.is_empty());
        let leading = server_result(Some(r#"<ddd/>href="https://example.test/x">See docs"#), "");
        assert_eq!(leading.snippet, "...See docs");
        assert!(leading.matches.is_empty());
        let unclosed_marker = server_result(Some("See <c0>docs"), "");
        assert_eq!(unclosed_marker.snippet, "See docs");
        assert!(unclosed_marker.matches.is_empty());
    }

    #[test]
    fn server_summaries_keep_plain_text_less_than_and_entities() {
        let result = server_result(
            Some(
                "a < b, <3, Vec<String>, Tom &amp; Jerry, &lt;a href=&quot;x&quot;&gt;docs&lt;/a&gt;",
            ),
            "",
        );
        assert_eq!(
            result.snippet,
            "a < b, <3, Vec<String>, Tom & Jerry, <a href=\"x\">docs</a>"
        );
        assert!(result.matches.is_empty());
    }

    #[test]
    fn server_summaries_with_only_dropped_markup_are_empty() {
        let image_only = server_result(Some("<p><img src=\"https://example.test/x.png\"></p>"), "");
        assert_eq!(image_only.snippet, "");
        assert!(image_only.matches.is_empty());
    }

    #[test]
    fn server_summaries_fall_back_to_preview_when_summary_is_empty() {
        let image_only = server_result(Some(r#"<img src="x">"#), "See docs");
        assert_eq!(image_only.snippet, "See docs");
        assert!(image_only.matches.is_empty());
        let ellipsis_only = server_result(Some("<ddd/>"), "See docs");
        assert_eq!(ellipsis_only.snippet, "See docs");
        assert!(ellipsis_only.matches.is_empty());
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

    #[test]
    fn a_merged_reply_keeps_its_post_and_the_matching_text() {
        let mut queried = message("reply", "19:a");
        queried.jump.root_message_id = Some("post".to_owned());
        queried.snippet = "the budget".to_owned();
        queried.matches.push(4..10);
        let merged = merge_messages(&[], &[message("reply", "19:a")], &[queried], 3);
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].jump.root_message_id.as_deref(), Some("post"));
        assert_eq!(merged[0].snippet, "the budget");
        assert_eq!(merged[0].matches.first(), Some(&(4..10)));
    }
}
