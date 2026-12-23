use crate::app_state::Selection;
use crate::i18n::tr;

use super::switcher::{Candidate, MessageResult, SwitcherEvent};
use super::switcher_server::PersonResult;

/// One result of the switcher.
#[derive(Clone)]
pub enum Row {
    Conversation(Candidate),
    Person(PersonResult),
    Message(MessageResult),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Chats,
    Channels,
    People,
    Messages,
}

impl Group {
    pub fn title(self) -> String {
        tr(match self {
            Self::Chats => "switcher.group_chats",
            Self::Channels => "switcher.group_channels",
            Self::People => "switcher.group_people",
            Self::Messages => "switcher.group_messages",
        })
    }
}

impl Row {
    pub fn group(&self) -> Group {
        match self {
            Self::Conversation(candidate) => match candidate.selection {
                Selection::Chat(_) => Group::Chats,
                Selection::Channel(_) => Group::Channels,
            },
            Self::Person(_) => Group::People,
            Self::Message(_) => Group::Messages,
        }
    }

    /// The id of the conversation or person. A message has none.
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::Conversation(candidate) => Some(candidate.selection.conversation_id()),
            Self::Person(person) => Some(&person.user_id),
            Self::Message(_) => None,
        }
    }

    pub fn element_id(&self) -> &'static str {
        match self {
            Self::Conversation(_) => "switch",
            Self::Person(_) => "switch-person",
            Self::Message(_) => "switch-message",
        }
    }

    pub fn pick_event(&self) -> SwitcherEvent {
        match self {
            Self::Conversation(candidate) => SwitcherEvent::Pick(candidate.selection.clone()),
            Self::Person(person) => SwitcherEvent::PickPerson {
                user_id: person.user_id.clone(),
            },
            Self::Message(message) => SwitcherEvent::PickMessage(message.jump.clone()),
        }
    }

    fn is_same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Conversation(one), Self::Conversation(two)) => one.selection == two.selection,
            (Self::Person(one), Self::Person(two)) => one.user_id == two.user_id,
            (Self::Message(one), Self::Message(two)) => one.key() == two.key(),
            _ => false,
        }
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

/// The place of a row in the list, with the group headers above it.
pub fn row_position(rows: &[Row], index: usize) -> usize {
    let above = &rows[..rows.len().min(index + 1)];
    let headers = 1 + above
        .windows(2)
        .filter(|pair| pair[0].group() != pair[1].group())
        .count();
    index + headers
}
