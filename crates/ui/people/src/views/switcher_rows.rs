use std::ops::Range;

use crate::app_state::Selection;
use crate::i18n::tr;

use super::switcher::{Candidate, MessageResult, SwitcherEvent, find_label};
use super::switcher_meetings::{MeetingResult, meeting_subtitle};
use super::switcher_parts::file_subtitle;
use super::switcher_server::PersonResult;
use app_ui_kit::spoken::joined;
use state::search_page::SearchTab;

/// One result of the switcher.
#[derive(Clone)]
pub enum Row {
    FindInConversation(Selection),
    RecentSearch(String),
    Conversation(Candidate),
    Person(PersonResult),
    Message(MessageResult),
    MoreMessages(String),
    File(FileResult),
    Meeting(MeetingResult),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileResult {
    pub name: String,
    pub author: Option<String>,
    pub url: String,
}

/// The sections of Teams' search dropdown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Find,
    /// The people one writes with most, side by side in one line.
    Contacts,
    Suggestions,
    Top,
    Messages,
    People,
    Files,
    GroupChats,
    Channels,
    Meetings,
}

impl Group {
    pub fn title(self) -> Option<String> {
        let key = match self {
            Self::Find | Self::Top => return None,
            Self::Contacts | Self::People => "switcher.group_people",
            Self::Suggestions => "switcher.group_suggestions",
            Self::Messages => "switcher.group_recent_messages",
            Self::Files => "switcher.group_files",
            Self::GroupChats => "switcher.group_group_chats",
            Self::Channels => "switcher.group_channels",
            Self::Meetings => "switcher.group_meetings",
        };
        Some(tr(key))
    }
}

impl Row {
    /// The id of the conversation or person.
    pub fn id(&self) -> Option<&str> {
        match self {
            Self::Conversation(candidate) => Some(candidate.selection.conversation_id()),
            Self::Person(person) => Some(&person.user_id),
            _ => None,
        }
    }

    pub fn element_id(&self) -> &'static str {
        match self {
            Self::FindInConversation(_) => "switch-find",
            Self::RecentSearch(_) => "switch-recent",
            Self::Conversation(_) => "switch",
            Self::Person(_) => "switch-person",
            Self::Message(_) => "switch-message",
            Self::MoreMessages(_) => "switch-more",
            Self::File(_) => "switch-file",
            Self::Meeting(_) => "switch-meeting",
        }
    }

    /// What the row opens, apart from the other rows of its kind.
    pub fn key(&self) -> String {
        match self {
            Self::FindInConversation(_) => String::new(),
            Self::RecentSearch(query) | Self::MoreMessages(query) => query.clone(),
            Self::Conversation(candidate) => candidate.selection.conversation_id().to_owned(),
            Self::Person(person) => person.user_id.clone(),
            Self::Message(message) => {
                let (conversation, id) = message.key();
                format!("{conversation}/{id}")
            }
            Self::File(file) => file.url.clone(),
            Self::Meeting(meeting) => format!("{} {}", meeting.start, meeting.subject),
        }
    }

    pub fn pick_event(&self) -> SwitcherEvent {
        match self {
            Self::RecentSearch(query) => SwitcherEvent::ShowResults {
                query: query.clone(),
                tab: SearchTab::All,
            },
            Self::MoreMessages(query) => SwitcherEvent::ShowResults {
                query: query.clone(),
                tab: SearchTab::Messages,
            },
            Self::FindInConversation(_) => SwitcherEvent::FindInConversation,
            Self::Conversation(candidate) => SwitcherEvent::Pick(candidate.selection.clone()),
            Self::Person(person) => SwitcherEvent::PickPerson {
                user_id: person.user_id.clone(),
            },
            Self::Message(message) => SwitcherEvent::PickMessage(message.jump.clone()),
            Self::File(file) => SwitcherEvent::OpenLink(file.url.clone()),
            Self::Meeting(meeting) => SwitcherEvent::OpenMeeting {
                start: meeting.start,
                subject: meeting.subject.clone(),
            },
        }
    }

    /// What is drawn in the row, as one text.
    pub fn spoken(&self) -> String {
        match self {
            Self::FindInConversation(open) => find_label(open),
            Self::RecentSearch(query) => joined([tr("common.search"), query.clone()]),
            Self::MoreMessages(query) => {
                format!("{} {query}", tr("switcher.more_messages_for"))
            }
            Self::Conversation(candidate) => {
                joined([candidate.title.clone(), candidate.subtitle.clone()])
            }
            Self::Person(person) => joined([person.name.clone(), person.subtitle.clone()]),
            Self::Message(message) => joined([
                format!("{}: {}", message.author, message.snippet),
                message.conversation.clone(),
                message.date.clone(),
            ]),
            Self::File(file) => joined([file.name.clone(), file_subtitle(file)]),
            Self::Meeting(meeting) => joined([meeting.subject.clone(), meeting_subtitle(meeting)]),
        }
    }

    fn is_same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::FindInConversation(_), Self::FindInConversation(_)) => true,
            (Self::RecentSearch(one), Self::RecentSearch(two)) => one == two,
            (Self::Conversation(one), Self::Conversation(two)) => one.selection == two.selection,
            (Self::Person(one), Self::Person(two)) => one.user_id == two.user_id,
            (Self::Message(one), Self::Message(two)) => one.key() == two.key(),
            (Self::MoreMessages(_), Self::MoreMessages(_)) => true,
            (Self::File(one), Self::File(two)) => one.url == two.url,
            (Self::Meeting(one), Self::Meeting(two)) => one.is_same(two),
            _ => false,
        }
    }
}

#[derive(Clone)]
pub struct Entry {
    pub group: Group,
    pub row: Row,
}

pub fn entries(group: Group, rows: impl IntoIterator<Item = Row>) -> Vec<Entry> {
    rows.into_iter().map(|row| Entry { group, row }).collect()
}

/// The rows on screen stay where they are, and the new ones come below them.
pub fn kept_in_place(shown: &[Entry], ordered: &[Entry]) -> Vec<Entry> {
    let latest = |entry: &Entry| Entry {
        group: entry.group,
        row: ordered
            .iter()
            .find(|other| other.row.is_same(&entry.row))
            .unwrap_or(entry)
            .row
            .clone(),
    };
    let new = ordered
        .iter()
        .filter(|entry| !shown.iter().any(|other| other.row.is_same(&entry.row)));
    shown.iter().map(latest).chain(new.cloned()).collect()
}

/// What the list shows from top to bottom.
#[derive(Debug, PartialEq, Eq)]
pub enum Block {
    Header(Group),
    /// Rows next to each other in one line.
    Strip(Range<usize>),
    Row(usize),
}

pub fn blocks(entries: &[Entry]) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut last_group = None;
    for (index, entry) in entries.iter().enumerate() {
        if last_group != Some(entry.group) {
            last_group = Some(entry.group);
            if entry.group.title().is_some() {
                blocks.push(Block::Header(entry.group));
            }
        }
        match (entry.group, blocks.last_mut()) {
            (Group::Contacts, Some(Block::Strip(strip))) if strip.end == index => {
                strip.end = index + 1;
            }
            (Group::Contacts, _) => blocks.push(Block::Strip(index..index + 1)),
            _ => blocks.push(Block::Row(index)),
        }
    }
    blocks
}

/// The place in `blocks` that shows the row.
pub fn block_position(blocks: &[Block], index: usize) -> usize {
    blocks
        .iter()
        .position(|block| match block {
            Block::Header(_) => false,
            Block::Strip(strip) => strip.contains(&index),
            Block::Row(row) => *row == index,
        })
        .unwrap_or(0)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Up,
    Down,
    Left,
    Right,
}

/// The row an arrow key goes to. Up and down pass a strip in one step, left and right move in it.
pub fn stepped(blocks: &[Block], current: Option<usize>, step: Step) -> Option<usize> {
    let lines: Vec<Range<usize>> = blocks
        .iter()
        .filter_map(|block| match block {
            Block::Header(_) => None,
            Block::Strip(strip) => Some(strip.clone()),
            Block::Row(index) => Some(*index..index + 1),
        })
        .collect();
    let Some(current) = current else {
        return match step {
            Step::Down => lines.first().map(|line| line.start),
            _ => None,
        };
    };
    let place = lines.iter().position(|line| line.contains(&current))?;
    let start_of = |place: usize| lines.get(place).map(|line| line.start);
    Some(match step {
        Step::Up => place.checked_sub(1).and_then(start_of).unwrap_or(current),
        Step::Down => start_of(place + 1).unwrap_or(current),
        Step::Left => current.saturating_sub(1).max(lines[place].start),
        Step::Right => (current + 1).min(lines[place].end - 1),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list() -> Vec<Entry> {
        let search = |text: &str| Row::RecentSearch(text.into());
        let mut list = entries(
            Group::Find,
            [Row::FindInConversation(Selection::Chat("open".into()))],
        );
        list.extend(entries(Group::Contacts, ["a", "b", "c"].map(search)));
        list.extend(entries(Group::Suggestions, ["d", "e"].map(search)));
        list
    }

    #[test]
    fn people_share_one_line_and_only_named_groups_have_a_header() {
        let blocks = blocks(&list());
        assert_eq!(
            blocks,
            [
                Block::Row(0),
                Block::Header(Group::Contacts),
                Block::Strip(1..4),
                Block::Header(Group::Suggestions),
                Block::Row(4),
                Block::Row(5),
            ]
        );
        assert_eq!(block_position(&blocks, 3), 2);
        assert_eq!(block_position(&blocks, 5), 5);
    }

    #[test]
    fn arrows_pass_the_line_of_people_and_walk_in_it() {
        let blocks = blocks(&list());
        let step = |current, step| stepped(&blocks, current, step);
        assert_eq!(step(None, Step::Down), Some(0));
        assert_eq!(step(None, Step::Up), None);
        assert_eq!(step(Some(0), Step::Down), Some(1));
        assert_eq!(step(Some(1), Step::Right), Some(2));
        assert_eq!(step(Some(3), Step::Right), Some(3));
        assert_eq!(step(Some(1), Step::Left), Some(1));
        assert_eq!(step(Some(2), Step::Down), Some(4));
        assert_eq!(step(Some(4), Step::Up), Some(1));
        assert_eq!(step(Some(4), Step::Right), Some(4));
        assert_eq!(step(Some(5), Step::Down), Some(5));
        assert_eq!(step(Some(0), Step::Up), Some(0));
    }
}
