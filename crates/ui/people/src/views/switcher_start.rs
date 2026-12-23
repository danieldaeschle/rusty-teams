use super::switcher::{Candidate, MAX_RESULTS, clamp_highlight};
use super::switcher_rows::Row;
use crate::app_state::{AppState, Selection};
use crate::recent_searches;
use crate::top_people::{self, TopPerson};

const MAX_RECENT_SEARCHES: usize = 3;

/// What search shows before anything is typed. It stays the same while search is open, only new
/// people take free places.
pub struct StartList {
    /// The conversation open in the main window, to find something in it.
    open_conversation: Option<Selection>,
    people: Vec<TopPerson>,
    chosen_person: usize,
    recent_searches: Vec<String>,
    conversations: Vec<Candidate>,
}

impl StartList {
    pub fn from_state(state: &AppState, candidates: &[(String, Candidate)]) -> Self {
        let my_user_id = my_user_id(state);
        let partners = top_people::chat_partners(&state.sidebar.chats, state.directory.me.as_ref());
        let people = first_frame_people(
            top_people::load(&state.store),
            partners,
            my_user_id.as_deref(),
        );
        Self {
            open_conversation: state.conversation_on_screen(),
            conversations: latest_conversations(candidates),
            recent_searches: recent_searches::load(&state.store)
                .into_iter()
                .take(MAX_RECENT_SEARCHES)
                .collect(),
            people,
            chosen_person: 0,
        }
    }

    pub fn rows(&self) -> Vec<Row> {
        let find = self.open_conversation.clone().map(Row::FindIn);
        let people = (!self.people.is_empty()).then(|| Row::TopPeople {
            people: self.people.clone(),
            chosen: self.chosen_person,
        });
        let searches = self.recent_searches.iter().cloned().map(Row::RecentSearch);
        let conversations = self.conversations.iter().cloned().map(Row::Suggestion);
        find.into_iter()
            .chain(people)
            .chain(searches)
            .chain(conversations)
            .collect()
    }

    pub fn person_ids(&self) -> Vec<String> {
        let ids = self.people.iter().map(|person| person.user_id.clone());
        ids.collect()
    }

    /// The people on screen keep their places.
    pub fn add_people(&mut self, ranked: Vec<TopPerson>) {
        let shown = std::mem::take(&mut self.people);
        self.people = top_people::first_people(shown.into_iter().chain(ranked), None);
    }

    pub fn step_person(&mut self, delta: isize) {
        self.chosen_person = clamp_highlight(self.chosen_person, delta, self.people.len());
    }
}

/// Enter opens the latest chat, so the highlight starts there.
pub fn first_highlight(rows: &[Row]) -> usize {
    let is_conversation = |row: &Row| matches!(row, Row::Suggestion(_));
    let is_search = |row: &Row| matches!(row, Row::RecentSearch(_));
    rows.iter()
        .position(is_conversation)
        .or_else(|| rows.iter().position(is_search))
        .unwrap_or_default()
}

pub fn my_user_id(state: &AppState) -> Option<String> {
    let me = state.directory.me.as_ref().map(|me| me.user_id.clone());
    me.or_else(|| state.store.meta("me_user_id").ok().flatten())
}

fn first_frame_people(
    ranked_last_time: Vec<TopPerson>,
    partners: Vec<TopPerson>,
    my_user_id: Option<&str>,
) -> Vec<TopPerson> {
    top_people::first_people(ranked_last_time.into_iter().chain(partners), my_user_id)
}

fn latest_conversations(candidates: &[(String, Candidate)]) -> Vec<Candidate> {
    let latest = candidates.iter().take(MAX_RESULTS);
    latest.map(|(_, candidate)| candidate.clone()).collect()
}

#[cfg(test)]
mod tests {
    use store::ChatRecord;

    use super::super::switcher_people::tests::{candidates, chat};
    use super::*;
    use crate::data::Person;
    use crate::top_people::MAX_TOP_PEOPLE;
    use crate::top_people::tests::person;

    fn one_on_one(name: &str) -> ChatRecord {
        chat("oneOnOne", "", &[name])
    }

    fn start_with(people: Vec<TopPerson>, conversations: Vec<Candidate>) -> StartList {
        StartList {
            open_conversation: None,
            people,
            chosen_person: 0,
            recent_searches: Vec::new(),
            conversations,
        }
    }

    fn ids(people: &[TopPerson]) -> Vec<&str> {
        let ids = people.iter().map(|person| person.user_id.as_str());
        ids.collect()
    }

    #[test]
    fn the_order_of_teams_leads_and_chat_partners_fill_the_first_frame() {
        let chats = [one_on_one("Ada"), one_on_one("Grace"), one_on_one("Linus")];
        let me = Person {
            user_id: "me".into(),
            display_name: "Me".into(),
        };
        let partners = top_people::chat_partners(&chats, Some(&me));
        let saved = vec![person("linus"), person("me"), person("ken")];
        assert_eq!(
            ids(&first_frame_people(saved, partners.clone(), Some("me"))),
            ["linus", "ken", "ada", "grace"]
        );
        assert_eq!(
            ids(&first_frame_people(Vec::new(), partners, Some("me"))),
            ["ada", "grace", "linus"]
        );
        assert!(first_frame_people(Vec::new(), Vec::new(), Some("me")).is_empty());
    }

    #[test]
    fn a_later_answer_only_takes_free_places() {
        let mut start = start_with(vec![person("ada"), person("grace")], Vec::new());
        start.add_people(vec![person("ken"), person("Grace"), person("linus")]);
        assert_eq!(ids(&start.people), ["ada", "grace", "ken", "linus"]);
        start.add_people(vec![person("grace"), person("ada")]);
        assert_eq!(ids(&start.people), ["ada", "grace", "ken", "linus"]);

        let many = |prefix: &str| (0..8).map(|n| person(&format!("{prefix}{n}"))).collect();
        let mut full = start_with(many("old"), Vec::new());
        full.add_people(many("new"));
        assert_eq!(full.people, many("old") as Vec<TopPerson>);
    }

    #[test]
    fn the_chosen_person_stays_inside_the_row() {
        let people = (0..MAX_TOP_PEOPLE).map(|n| person(&n.to_string()));
        let mut start = start_with(people.collect(), Vec::new());
        start.step_person(-1);
        assert_eq!(start.chosen_person, 0);
        for _ in 0..20 {
            start.step_person(1);
        }
        assert_eq!(start.chosen_person, MAX_TOP_PEOPLE - 1);
    }

    #[test]
    fn the_highlight_starts_on_the_latest_chat_or_what_is_there() {
        let conversations = latest_conversations(&candidates(&[one_on_one("Ada")]));
        let mut start = start_with(vec![person("ada")], conversations);
        start.recent_searches = vec!["budget".into(), "retro".into()];
        start.open_conversation = Some(Selection::Chat("open".into()));
        assert_eq!(first_highlight(&start.rows()), 4);
        start.conversations.clear();
        assert_eq!(first_highlight(&start.rows()), 2);
        start.recent_searches.clear();
        assert_eq!(first_highlight(&start.rows()), 0);
        assert_eq!(first_highlight(&[]), 0);
    }
}
