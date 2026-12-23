//! The people search offers before anything is typed.

use serde::{Deserialize, Serialize};
use store::{ChatRecord, Store, UNKNOWN_USER_NAME};
use teams_core::substrate_search::SearchPerson;

use crate::data::{Person, one_on_one_person};

const META_KEY: &str = "search.top_people";
pub const MAX_TOP_PEOPLE: usize = 8;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TopPerson {
    pub user_id: String,
    pub name: String,
}

impl TopPerson {
    pub fn is(&self, user_id: &str) -> bool {
        self.user_id.eq_ignore_ascii_case(user_id)
    }

    /// First and last name for two lines. "Lindqvist, Mara" is a last name first.
    pub fn name_lines(&self) -> (&str, &str) {
        let name = self.name.trim();
        match name.split_once(',') {
            Some((last, first)) if !first.trim().is_empty() => (first.trim(), last.trim()),
            _ => name
                .split_once(char::is_whitespace)
                .map_or((name, ""), |(first, last)| (first, last.trim())),
        }
    }
}

/// The order Teams gave the last time.
pub fn load(store: &Store) -> Vec<TopPerson> {
    let saved = store.meta(META_KEY).ok().flatten();
    saved
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

pub fn save(store: &Store, people: &[TopPerson]) {
    if let Ok(json) = serde_json::to_string(people) {
        let _ = store.set_meta(META_KEY, &json);
    }
}

/// The people of Teams' answer in its order.
pub fn ranked_by_teams(people: &[SearchPerson], my_user_id: Option<&str>) -> Vec<TopPerson> {
    let people = people.iter().filter_map(|person| {
        Some(TopPerson {
            user_id: person.user_id.clone()?,
            name: person.display_name.clone(),
        })
    });
    first_people(people, my_user_id)
}

/// The partners of the 1:1 chats, in the order of the chats.
pub fn chat_partners(chats: &[ChatRecord], me: Option<&Person>) -> Vec<TopPerson> {
    let partners = chats.iter().filter_map(|chat| one_on_one_person(chat, me));
    partners
        .map(|partner| TopPerson {
            user_id: partner.user_id,
            name: partner.display_name,
        })
        .collect()
}

/// Everyone with a name once, without me, up to the number that fits.
pub fn first_people(
    people: impl IntoIterator<Item = TopPerson>,
    my_user_id: Option<&str>,
) -> Vec<TopPerson> {
    let mut first: Vec<TopPerson> = Vec::new();
    for person in people {
        let is_named = !person.name.trim().is_empty() && person.name != UNKNOWN_USER_NAME;
        let is_known = first.iter().any(|known| known.is(&person.user_id));
        let is_person = !person.user_id.is_empty() && !is_me(&person.user_id, my_user_id);
        if is_named && is_person && !is_known && first.len() < MAX_TOP_PEOPLE {
            first.push(person);
        }
    }
    first
}

fn is_me(user_id: &str, my_user_id: Option<&str>) -> bool {
    my_user_id.is_some_and(|me| me.eq_ignore_ascii_case(user_id))
}

#[cfg(test)]
pub mod tests {
    use store::MemberRecord;

    use super::*;

    pub fn person(user_id: &str) -> TopPerson {
        TopPerson {
            user_id: user_id.to_owned(),
            name: format!("{user_id} Name"),
        }
    }

    pub fn found(user_id: Option<&str>, name: &str) -> SearchPerson {
        SearchPerson {
            user_id: user_id.map(str::to_owned),
            display_name: name.to_owned(),
            ..Default::default()
        }
    }

    fn ids(people: &[TopPerson]) -> Vec<&str> {
        let ids = people.iter().map(|person| person.user_id.as_str());
        ids.collect()
    }

    fn chat(id: &str, kind: &str, members: &[(Option<&str>, &str)]) -> ChatRecord {
        let member = |(user_id, name): &(Option<&str>, &str)| MemberRecord {
            user_id: user_id.map(str::to_owned),
            display_name: (*name).to_owned(),
        };
        ChatRecord {
            id: id.to_owned(),
            kind: kind.to_owned(),
            members: members.iter().map(member).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn teams_order_stays_without_me_doubles_and_people_without_an_id_or_name() {
        let answer = [
            found(Some("mara"), "Mara"),
            found(None, "No Id"),
            found(Some("ME"), "Me"),
            found(Some("Mara"), "Mara again"),
            found(Some("jonas"), " "),
            found(Some("priya"), "Priya"),
        ];
        assert_eq!(
            ids(&ranked_by_teams(&answer, Some("me"))),
            ["mara", "priya"]
        );
        assert!(ranked_by_teams(&[], Some("me")).is_empty());
    }

    #[test]
    fn no_more_people_than_fit_in_the_row() {
        let many = (0..20).map(|number| person(&format!("p{number}")));
        let first = first_people(many, None);
        assert_eq!(first.len(), MAX_TOP_PEOPLE);
        assert_eq!((ids(&first)[0], ids(&first)[7]), ("p0", "p7"));
    }

    #[test]
    fn only_one_on_one_chats_with_a_known_person_have_a_partner() {
        let me = (Some("me"), "Me");
        let chats = [
            chat("mara", "oneOnOne", &[(Some("Mara-Id"), "Mara"), me]),
            chat("group", "group", &[(Some("jonas"), "Jonas"), me]),
            chat("notes", "oneOnOne", &[me]),
            chat("no id", "oneOnOne", &[(None, "Guest"), me]),
            chat("bot", "oneOnOne", &[(Some("28:helper"), "Helper"), me]),
            chat("empty", "oneOnOne", &[]),
            chat("priya", "ONEONONE", &[me, (Some("priya"), "Priya")]),
        ];
        let me = Person {
            user_id: "me".to_owned(),
            display_name: "Me".to_owned(),
        };
        assert_eq!(ids(&chat_partners(&chats, Some(&me))), ["Mara-Id", "priya"]);
    }

    #[test]
    fn a_name_has_the_first_name_above_the_last_name() {
        for (name, lines) in [
            ("Mara Lindqvist", ("Mara", "Lindqvist")),
            ("Lindqvist, Mara", ("Mara", "Lindqvist")),
            ("Lindqvist,", ("Lindqvist,", "")),
            ("Anna  van der Berg", ("Anna", "van der Berg")),
            ("王小明", ("王小明", "")),
            (" Ada ", ("Ada", "")),
        ] {
            let person = TopPerson {
                user_id: "id".into(),
                name: name.into(),
            };
            assert_eq!(person.name_lines(), lines, "{name}");
        }
    }

    #[test]
    fn saved_people_come_back_in_their_order() {
        let store = Store::open_in_memory().unwrap();
        assert!(load(&store).is_empty());
        save(&store, &[person("mara"), person("ada")]);
        assert_eq!(ids(&load(&store)), ["mara", "ada"]);
        store.set_meta(META_KEY, "not json").unwrap();
        assert!(load(&store).is_empty());
    }
}
