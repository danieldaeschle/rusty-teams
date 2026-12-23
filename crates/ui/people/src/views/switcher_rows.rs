use crate::app_state::Selection;
use crate::i18n::tr;

use super::switcher::{Candidate, MessageResult, SwitcherEvent};
use super::switcher_server::PersonResult;
use crate::top_people::TopPerson;

/// One line of the switcher: before anything is typed the first four, then the results.
#[derive(Clone)]
pub enum Row {
    /// Finds something in the conversation of the main window.
    FindIn(Selection),
    /// Up and Down see one row, Left and Right change who is chosen.
    TopPeople {
        people: Vec<TopPerson>,
        chosen: usize,
    },
    RecentSearch(String),
    Suggestion(Candidate),
    Conversation(Candidate),
    Person(PersonResult),
    Message(MessageResult),
}

/// What picking a row does.
#[derive(Clone)]
pub enum Pick {
    Open(SwitcherEvent),
    Search(String),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Find,
    Suggestions,
    Chats,
    Channels,
    People,
    Messages,
}

impl Group {
    /// The one row of `Find` needs no title.
    pub fn title(self) -> Option<String> {
        let key = match self {
            Self::Find => return None,
            Self::Suggestions => "switcher.group_suggestions",
            Self::Chats => "switcher.group_chats",
            Self::Channels => "switcher.group_channels",
            Self::People => "switcher.group_people",
            Self::Messages => "switcher.group_messages",
        };
        Some(tr(key))
    }
}

impl Row {
    pub fn group(&self) -> Group {
        match self {
            Self::FindIn(_) => Group::Find,
            Self::TopPeople { .. } => Group::People,
            Self::RecentSearch(_) | Self::Suggestion(_) => Group::Suggestions,
            Self::Conversation(candidate) => match candidate.selection {
                Selection::Chat(_) => Group::Chats,
                Selection::Channel(_) => Group::Channels,
            },
            Self::Person(_) => Group::People,
            Self::Message(_) => Group::Messages,
        }
    }

    /// The id of the conversation or person that was found. A message has none.
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::Conversation(candidate) => Some(candidate.selection.conversation_id()),
            Self::Person(person) => Some(&person.user_id),
            _ => None,
        }
    }

    pub fn element_id(&self) -> &'static str {
        match self {
            Self::FindIn(_) => "switch-find",
            Self::TopPeople { .. } => "switch-people",
            Self::RecentSearch(_) => "switch-search",
            Self::Suggestion(_) => "switch-suggestion",
            Self::Conversation(_) => "switch",
            Self::Person(_) => "switch-person",
            Self::Message(_) => "switch-message",
        }
    }

    /// None for an empty people row, which is never shown.
    pub fn pick(&self) -> Option<Pick> {
        let event = match self {
            Self::RecentSearch(text) => return Some(Pick::Search(text.clone())),
            Self::FindIn(_) => SwitcherEvent::FindInConversation,
            Self::TopPeople { people, chosen } => return people.get(*chosen).map(Pick::person),
            Self::Suggestion(candidate) | Self::Conversation(candidate) => {
                SwitcherEvent::Pick(candidate.selection.clone())
            }
            Self::Person(person) => SwitcherEvent::PickPerson {
                user_id: person.user_id.clone(),
            },
            Self::Message(message) => SwitcherEvent::PickMessage(message.jump.clone()),
        };
        Some(Pick::Open(event))
    }

    pub fn is_same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::FindIn(_), Self::FindIn(_)) => true,
            (Self::TopPeople { .. }, Self::TopPeople { .. }) => true,
            (Self::RecentSearch(one), Self::RecentSearch(two)) => one == two,
            (Self::Suggestion(one), Self::Suggestion(two))
            | (Self::Conversation(one), Self::Conversation(two)) => one.selection == two.selection,
            (Self::Person(one), Self::Person(two)) => one.user_id == two.user_id,
            (Self::Message(one), Self::Message(two)) => one.key() == two.key(),
            _ => false,
        }
    }
}

impl Pick {
    pub fn person(person: &TopPerson) -> Self {
        Self::Open(SwitcherEvent::PickPerson {
            user_id: person.user_id.clone(),
        })
    }
}

/// The rows on screen stay where they are, and the new ones come below them.
pub fn kept_in_place(shown: &[Row], ordered: &[Row]) -> Vec<Row> {
    let latest = |row: &Row| {
        let latest = ordered.iter().find(|other| other.is_same(row));
        latest.unwrap_or(row).clone()
    };
    let new = ordered
        .iter()
        .filter(|row| !shown.iter().any(|other| other.is_same(row)));
    shown.iter().map(latest).chain(new.cloned()).collect()
}

/// The place of a row in the list, with the group titles above it.
pub fn row_position(rows: &[Row], index: usize) -> usize {
    let mut groups: Vec<Group> = rows.iter().take(index + 1).map(Row::group).collect();
    groups.dedup();
    let titles = groups.iter().filter(|group| **group != Group::Find).count();
    index + titles
}
