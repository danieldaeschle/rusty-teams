use store::ChatRecord;

use crate::data::{Person, is_one_on_one};

const MIN_MEMBERS_FOR_REMOVAL: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberRow {
    pub user_id: Option<String>,
    pub name: String,
    pub is_self: bool,
    /// An agent or bot: shown with a subtitle; removable like a person when
    /// the chat allows it, which removes its app from the chat.
    pub is_agent: bool,
    pub removable: bool,
}

/// One list of participants, people and agents together, as Teams shows it.
pub fn member_rows(chat: &ChatRecord, me: Option<&Person>) -> Vec<MemberRow> {
    let my_user_id = me.map(|person| person.user_id.as_str());
    let removal_allowed = can_change_members(chat, my_user_id);
    let row = |member: &store::MemberRecord, is_agent: bool| {
        let is_self = member.user_id.is_some() && member.user_id.as_deref() == my_user_id;
        MemberRow {
            user_id: member.user_id.clone(),
            name: member.display_name.clone(),
            is_self,
            is_agent,
            removable: removal_allowed && !is_self && member.user_id.is_some(),
        }
    };
    let mut rows: Vec<MemberRow> = chat
        .members
        .iter()
        .map(|member| row(member, member.is_bot()))
        .chain(chat.bots.iter().map(|member| row(member, true)))
        .collect();
    rows.sort_by_cached_key(|row| store::name_sort_key(&row.name));
    rows
}

/// How many people and how many agents the popup title names. A 1:1 bot
/// chat keeps its bot among the members and counts it as the other side.
pub fn participant_counts(chat: &ChatRecord) -> (usize, usize) {
    if is_one_on_one(chat) {
        return (chat.members.len(), 0);
    }
    (chat.members.len(), chat.bots.len())
}

pub fn can_leave(chat: &ChatRecord, me: Option<&Person>) -> bool {
    can_change_members(chat, me.map(|person| person.user_id.as_str()))
}

fn can_change_members(chat: &ChatRecord, my_user_id: Option<&str>) -> bool {
    let is_member = my_user_id.is_some_and(|user_id| {
        chat.members
            .iter()
            .any(|member| member.user_id.as_deref() == Some(user_id))
    });
    is_member && !is_one_on_one(chat) && chat.members.len() >= MIN_MEMBERS_FOR_REMOVAL
}

#[cfg(test)]
mod tests {
    use store::MemberRecord;

    use super::*;

    fn member(user_id: &str, name: &str) -> MemberRecord {
        MemberRecord {
            user_id: Some(user_id.to_owned()),
            display_name: name.to_owned(),
        }
    }

    fn me() -> Person {
        Person {
            user_id: "me".to_owned(),
            display_name: "Daniel".to_owned(),
        }
    }

    fn group(members: Vec<MemberRecord>) -> ChatRecord {
        ChatRecord {
            id: "19:group@thread.v2".to_owned(),
            kind: "group".to_owned(),
            members,
            ..ChatRecord::default()
        }
    }

    #[test]
    fn rows_are_sorted_by_name_ignoring_case_and_include_self() {
        let chat = group(vec![
            member("u2", "zoe"),
            member("me", "Daniel"),
            member("u1", "Anna"),
        ]);
        let names: Vec<String> = member_rows(&chat, Some(&me()))
            .into_iter()
            .map(|row| row.name)
            .collect();
        assert_eq!(names, ["Anna", "Daniel", "zoe"]);
    }

    #[test]
    fn accented_names_sort_with_their_letter() {
        let chat = group(vec![
            member("u1", "Zoé Martin"),
            member("u2", "Élodie Petit"),
            member("me", "Daniel"),
            member("u3", "Fabien Roux"),
        ]);
        let names: Vec<String> = member_rows(&chat, Some(&me()))
            .into_iter()
            .map(|row| row.name)
            .collect();
        assert_eq!(
            names,
            ["Daniel", "Élodie Petit", "Fabien Roux", "Zoé Martin"]
        );
    }

    #[test]
    fn others_are_removable_in_a_group_of_three() {
        let chat = group(vec![
            member("me", "Daniel"),
            member("u1", "Anna"),
            member("u2", "Zoe"),
        ]);
        let rows = member_rows(&chat, Some(&me()));
        let removable: Vec<(&str, bool)> = rows
            .iter()
            .map(|row| (row.name.as_str(), row.removable))
            .collect();
        assert_eq!(
            removable,
            [("Anna", true), ("Daniel", false), ("Zoe", true)]
        );
        assert!(rows.iter().any(|row| row.is_self && row.name == "Daniel"));
        assert!(can_leave(&chat, Some(&me())));
    }

    #[test]
    fn agents_join_the_list_with_a_remove_button_and_count_separately() {
        let mut chat = group(vec![
            member("me", "Daniel"),
            member("u1", "Anna"),
            member("u2", "Zoe"),
        ]);
        chat.bots = vec![member("28:helper", "Helper")];
        let rows = member_rows(&chat, Some(&me()));
        let names: Vec<&str> = rows.iter().map(|row| row.name.as_str()).collect();
        assert_eq!(names, ["Anna", "Daniel", "Helper", "Zoe"]);
        let helper = rows.iter().find(|row| row.name == "Helper").unwrap();
        assert!(helper.is_agent);
        assert!(helper.removable);
        assert_eq!(participant_counts(&chat), (3, 1));
        // People still decide whether the chat can be left or emptied.
        assert!(can_leave(&chat, Some(&me())));
        // Below the people threshold nobody is removable, agents included.
        let mut small = group(vec![member("me", "Daniel"), member("u1", "Anna")]);
        small.bots = vec![member("28:helper", "Helper")];
        let rows = member_rows(&small, Some(&me()));
        assert!(rows.iter().all(|row| !row.removable));
    }

    #[test]
    fn a_one_on_one_bot_chat_counts_the_bot_as_the_other_side() {
        let chat = ChatRecord {
            id: "19:me_helper@unq.gbl.spaces".to_owned(),
            kind: "oneOnOne".to_owned(),
            members: vec![member("me", "Daniel"), member("28:helper", "Helper")],
            ..ChatRecord::default()
        };
        assert_eq!(participant_counts(&chat), (2, 0));
        let rows = member_rows(&chat, Some(&me()));
        let helper = rows.iter().find(|row| row.name == "Helper").unwrap();
        assert!(helper.is_agent);
        // A 1:1 chat has no member changes, so its bot is not removable.
        assert!(!helper.removable);
    }

    #[test]
    fn nobody_is_removable_below_three_members_or_when_not_a_member() {
        let pair = group(vec![member("me", "Daniel"), member("u1", "Anna")]);
        assert!(
            member_rows(&pair, Some(&me()))
                .iter()
                .all(|row| !row.removable)
        );
        assert!(!can_leave(&pair, Some(&me())));
        let outside = group(vec![
            member("u1", "Anna"),
            member("u2", "Zoe"),
            member("u3", "Max"),
        ]);
        assert!(
            member_rows(&outside, Some(&me()))
                .iter()
                .all(|row| !row.removable)
        );
        assert!(!can_leave(&outside, Some(&me())));
    }
}
