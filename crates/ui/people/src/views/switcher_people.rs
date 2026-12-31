use std::cmp::Reverse;
use std::collections::{HashMap, HashSet};

use store::{ChatRecord, UNKNOWN_USER_NAME, folded_name, is_cjk};

use crate::app_state::{AppState, Selection, chat_title};
use crate::data::{Person, is_one_on_one, others};
use crate::fuzzy;
use crate::i18n::tr_with;

use super::switcher::Candidate;

const MIN_MEMBER_QUERY_LETTERS: usize = 2;
const GROUP_KIND: &str = "group";
const MAX_NAMED_MEMBERS: usize = 4;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub user_id: Option<String>,
    pub name: String,
    folded_name: String,
}

impl Member {
    pub fn new(user_id: Option<String>, name: String) -> Self {
        Self {
            user_id: user_id.map(|id| id.to_ascii_lowercase()),
            folded_name: folded_name(&name),
            name,
        }
    }
}

/// The other people of a chat.
struct ChatPeople {
    one_on_one: bool,
    /// A group chat that nobody named, so it shows the names of its members.
    unnamed_group: bool,
    members: Vec<Member>,
    participants: usize,
}

impl ChatPeople {
    fn new(chat: &ChatRecord, me: Option<&Person>) -> Self {
        let one_on_one = is_one_on_one(chat);
        let mut members: Vec<Member> = others(chat, me)
            .into_iter()
            .map(|(user_id, name)| Member::new(user_id, name))
            .collect();
        if one_on_one && members.is_empty() {
            members.push(Member::new(None, chat_title(chat)));
        }
        Self {
            one_on_one,
            unnamed_group: is_unnamed_group(chat),
            members,
            participants: chat.members.len(),
        }
    }

    fn only_user_id(&self) -> Option<&str> {
        match self.members.as_slice() {
            [member] => member.user_id.as_deref(),
            _ => None,
        }
    }
}

/// Teams sends no name for such a group, so its stored title is the list of its members.
fn is_unnamed_group(chat: &ChatRecord) -> bool {
    let title = chat.title.trim();
    chat.kind.eq_ignore_ascii_case(GROUP_KIND)
        && (title.is_empty() || title == chat.member_summary.trim())
}

/// The people of the chats in the list, by conversation id.
pub struct PeopleIndex {
    chats: HashMap<String, ChatPeople>,
    /// The latest 1:1 chat of each person, by their user id.
    one_on_ones: HashMap<String, String>,
    /// Unnamed group chats with one other person who also has a 1:1 chat.
    pair_duplicates: HashSet<String>,
}

/// People the results already show as a 1:1 chat.
#[derive(Default)]
pub struct ShownPeople(pub Vec<Member>);

impl ShownPeople {
    /// Two people can share a name, so the name only counts without an id.
    pub fn contains(&self, user_id: &str, name: &str) -> bool {
        self.0.iter().any(|member| match &member.user_id {
            Some(shown) => shown.eq_ignore_ascii_case(user_id),
            None => member.name == name,
        })
    }
}

impl PeopleIndex {
    pub fn from_state(state: &AppState) -> Self {
        Self::new(&state.sidebar.chats, state.directory.me.as_ref())
    }

    fn new(chats: &[ChatRecord], me: Option<&Person>) -> Self {
        let chats: Vec<(String, ChatPeople)> = chats
            .iter()
            .map(|chat| (chat.id.clone(), ChatPeople::new(chat, me)))
            .collect();
        let one_on_ones = one_on_ones(&chats);
        let pair_duplicates = pair_duplicates(&chats, &one_on_ones);
        Self {
            chats: chats.into_iter().collect(),
            one_on_ones,
            pair_duplicates,
        }
    }

    pub fn shown_in(&self, results: &[Candidate]) -> ShownPeople {
        let people = results
            .iter()
            .filter_map(|candidate| self.chats.get(candidate.selection.conversation_id()))
            .filter(|people| people.one_on_one)
            .flat_map(|people| people.members.iter().cloned());
        ShownPeople(people.collect())
    }

    /// Finds chats and channels by title, and group chats by a member, below the title matches.
    pub fn search(
        &self,
        query: &str,
        candidates: &[(String, Candidate)],
        limit: usize,
    ) -> Vec<Candidate> {
        if query.trim().is_empty() {
            return fuzzy::rank(query, candidates, limit);
        }
        let query = folded_name(query);
        let mut hits: Vec<Hit> = candidates
            .iter()
            .filter(|(_, candidate)| !self.is_pair_duplicate(&candidate.selection))
            .filter_map(|(title, candidate)| self.best_hit(&query, title, candidate))
            .collect();
        let best_member = hits
            .iter()
            .filter(|hit| hit.member.is_some())
            .map(|hit| hit.score)
            .max();
        // Folding a title is slow, and one letter finds almost every chat.
        hits.sort_by_cached_key(|hit| {
            let is_typed_title = folded_name(&hit.candidate.title) == query.trim();
            (
                !is_typed_title,
                hit.tier(best_member),
                Reverse(hit.score),
                hit.length,
            )
        });
        hits.into_iter().take(limit).map(Hit::into_result).collect()
    }

    pub fn members(&self) -> impl Iterator<Item = &Member> {
        self.chats.values().flat_map(|chat| &chat.members)
    }

    /// The latest 1:1 chat with this person, by conversation id.
    pub fn one_on_one_with(&self, user_id: &str) -> Option<&str> {
        self.one_on_ones
            .get(&user_id.to_ascii_lowercase())
            .map(String::as_str)
    }

    pub fn is_pair_duplicate(&self, selection: &Selection) -> bool {
        self.pair_duplicates.contains(selection.conversation_id())
    }

    /// None for a 1:1 chat.
    pub fn group_participants(&self, selection: &Selection) -> Option<usize> {
        self.chats
            .get(selection.conversation_id())
            .filter(|people| !people.one_on_one)
            .map(|people| people.participants)
    }

    /// The first names of the others in a named group chat: "Ann, Ben, Cleo, +2".
    pub fn member_line(&self, selection: &Selection) -> Option<String> {
        let people = self.chats.get(selection.conversation_id())?;
        if people.one_on_one || people.unnamed_group || people.members.is_empty() {
            return None;
        }
        let first_name = |member: &Member| {
            let name = member.name.split_whitespace().next();
            name.unwrap_or_default().to_owned()
        };
        let shown = people.members.iter().take(MAX_NAMED_MEMBERS);
        let mut names: Vec<String> = shown.map(first_name).collect();
        let more = people.members.len().saturating_sub(MAX_NAMED_MEMBERS);
        if more > 0 {
            names.push(format!("+{more}"));
        }
        Some(names.join(", "))
    }

    /// The other person of a 1:1 chat.
    pub fn partner(&self, selection: &Selection) -> Option<&str> {
        let people = self.chats.get(selection.conversation_id())?;
        people.one_on_one.then(|| people.only_user_id()).flatten()
    }

    pub fn is_one_on_one(&self, selection: &Selection) -> bool {
        self.chats
            .get(selection.conversation_id())
            .is_some_and(|people| people.one_on_one)
    }

    /// A 1:1 chat with someone whose name has the words of the folded query.
    pub fn is_named(&self, query: &str, candidate: &Candidate) -> bool {
        self.is_one_on_one(&candidate.selection)
            && finds_name(query, &folded_name(&candidate.title))
    }

    fn best_hit<'a>(
        &'a self,
        query: &str,
        title: &str,
        candidate: &'a Candidate,
    ) -> Option<Hit<'a>> {
        if self.is_named(query, candidate) {
            return Some(person_hit(query, title, candidate));
        }
        title_hit(query, title, candidate)
            .filter(|hit| hit.starts_words)
            .or_else(|| self.member_hit(query, candidate))
            .or_else(|| title_hit(query, title, candidate))
    }

    fn member_hit<'a>(&'a self, query: &str, candidate: &'a Candidate) -> Option<Hit<'a>> {
        if letter_count(query) < MIN_MEMBER_QUERY_LETTERS && !has_cjk(query) {
            return None;
        }
        let people = self.chats.get(candidate.selection.conversation_id())?;
        if people.one_on_one {
            return None;
        }
        people
            .members
            .iter()
            .filter(|member| member.name != UNKNOWN_USER_NAME)
            .filter(|member| finds_name(query, &member.folded_name))
            .map(|member| Hit {
                score: words_score(query, &member.folded_name),
                length: member.name.chars().count(),
                starts_words: true,
                person: false,
                member: Some((member.name.as_str(), people.participants)),
                candidate,
            })
            .max_by_key(|hit| (hit.score, Reverse(hit.length)))
    }
}

/// The chats come newest first, so the first one with a person is kept.
fn one_on_ones(chats: &[(String, ChatPeople)]) -> HashMap<String, String> {
    let mut latest = HashMap::new();
    for (id, people) in chats.iter().filter(|(_, people)| people.one_on_one) {
        if let Some(user_id) = people.only_user_id() {
            latest
                .entry(user_id.to_owned())
                .or_insert_with(|| id.clone());
        }
    }
    latest
}

fn pair_duplicates(
    chats: &[(String, ChatPeople)],
    one_on_ones: &HashMap<String, String>,
) -> HashSet<String> {
    chats
        .iter()
        .filter(|(_, people)| people.unnamed_group)
        .filter(|(_, people)| {
            people
                .only_user_id()
                .is_some_and(|user_id| one_on_ones.contains_key(user_id))
        })
        .map(|(id, _)| id.clone())
        .collect()
}

fn person_hit<'a>(query: &str, name: &str, candidate: &'a Candidate) -> Hit<'a> {
    Hit {
        score: fuzzy::score(query, name).unwrap_or_else(|| words_score(query, name)),
        length: name.chars().count(),
        starts_words: true,
        person: true,
        member: None,
        candidate,
    }
}

fn title_hit<'a>(query: &str, title: &str, candidate: &'a Candidate) -> Option<Hit<'a>> {
    let starts_words = fuzzy::starts_words(query, &folded_name(title));
    let any_order = || starts_words.then(|| words_score(query, title));
    Some(Hit {
        score: fuzzy::score(query, title).or_else(any_order)?,
        length: title.chars().count(),
        starts_words,
        person: false,
        member: None,
        candidate,
    })
}

/// Chinese, Japanese and Korean names have no space, so a given name can start anywhere.
fn finds_name(query: &str, name: &str) -> bool {
    let without_spaces = |text: &str| text.split_whitespace().collect::<String>();
    fuzzy::starts_words(query, name)
        || has_cjk(query) && without_spaces(name).contains(&without_spaces(query))
}

fn has_cjk(text: &str) -> bool {
    text.chars().any(is_cjk)
}

fn letter_count(query: &str) -> usize {
    query.chars().filter(|c| c.is_alphanumeric()).count()
}

/// Scores each word on its own, so "hopper grace" also finds Grace Hopper.
fn words_score(query: &str, name: &str) -> i64 {
    fuzzy::words(query)
        .filter_map(|word| fuzzy::score(word, name))
        .sum()
}

pub fn member_subtitle(name: &str, participants: usize) -> String {
    tr_with(
        "switcher.group_chat_with_member",
        &[("name", name), ("count", &participants.to_string())],
    )
}

struct Hit<'a> {
    score: i64,
    length: usize,
    starts_words: bool,
    /// A 1:1 chat with someone whose name matches.
    person: bool,
    /// The matching member and the number of participants.
    member: Option<(&'a str, usize)>,
    candidate: &'a Candidate,
}

impl Hit<'_> {
    /// People, then titles, then members, then titles whose scattered letters score below a member.
    fn tier(&self, best_member: Option<i64>) -> u8 {
        if self.person {
            0
        } else if self.member.is_some() {
            2
        } else if self.starts_words || best_member.is_none_or(|best| self.score >= best) {
            1
        } else {
            3
        }
    }

    fn into_result(self) -> Candidate {
        let mut result = self.candidate.clone();
        if let Some((name, participants)) = self.member {
            result.subtitle = member_subtitle(name, participants);
        }
        result
    }
}

#[cfg(test)]
pub(super) mod tests {
    use store::MemberRecord;

    use super::super::switcher::CandidateAvatar;
    use super::*;

    const ME: &str = "me";

    pub fn chat(kind: &str, title: &str, names: &[&str]) -> ChatRecord {
        let member = |name: &str| MemberRecord {
            user_id: Some(name.to_lowercase()),
            display_name: name.to_owned(),
        };
        ChatRecord {
            id: format!("{kind}: {title}{}", names.join("+")),
            kind: kind.to_owned(),
            title: title.to_owned(),
            member_summary: names.join(", "),
            members: names.iter().chain([&ME]).map(|name| member(name)).collect(),
            ..ChatRecord::default()
        }
    }

    pub fn index(chats: &[ChatRecord]) -> PeopleIndex {
        let me = Person {
            user_id: ME.to_owned(),
            display_name: ME.to_owned(),
        };
        PeopleIndex::new(chats, Some(&me))
    }

    pub fn candidates(chats: &[ChatRecord]) -> Vec<(String, Candidate)> {
        chats
            .iter()
            .map(|chat| {
                let title = chat_title(chat);
                let candidate = Candidate {
                    title: title.clone(),
                    subtitle: String::new(),
                    avatar: CandidateAvatar::Team {
                        name: String::new(),
                        key: String::new(),
                    },
                    selection: Selection::Chat(chat.id.clone()),
                };
                (title, candidate)
            })
            .collect()
    }

    pub fn search(query: &str, chats: &[ChatRecord], limit: usize) -> Vec<Candidate> {
        index(chats).search(query, &candidates(chats), limit)
    }

    fn titles(query: &str, chats: &[ChatRecord], limit: usize) -> Vec<String> {
        search(query, chats, limit)
            .into_iter()
            .map(|hit| hit.title)
            .collect()
    }

    #[test]
    fn a_group_chat_is_found_by_a_member_and_names_them() {
        let _guard = crate::i18n::locale_test_lock();
        let chats = [chat("group", "Budget", &["Grace Hopper", "İbrahim Nguyễn"])];
        for query in ["ibrahim", "İbrahim", "nguyen", "nguyễn ibr"] {
            let hits = search(query, &chats, 5);
            assert_eq!(
                hits[0].subtitle,
                "Group chat with İbrahim Nguyễn, 3 participants"
            );
        }
        for query in ["opper", "grace nguyen"] {
            assert!(titles(query, &chats, 5).is_empty(), "{query}");
        }
        assert_eq!(search("g", &chats, 5)[0].subtitle, "");
    }

    #[test]
    fn a_name_without_spaces_is_found_by_any_part() {
        let chats = [chat("group", "Budget", &["王小明", "山田 太郎", "김민준"])];
        for query in ["小明", "王", "山田太郎", "太郎", "민준"] {
            assert_eq!(titles(query, &chats, 5), ["Budget"], "{query}");
        }
        assert!(titles("明小", &chats, 5).is_empty());
    }

    #[test]
    fn the_latest_of_two_chats_with_a_person_is_theirs() {
        let mut latest = chat("oneOnOne", "", &["Ada"]);
        latest.id = "latest".into();
        let older = (0..9).map(|age| {
            let mut older = chat("oneOnOne", "", &["Ada"]);
            older.id = format!("older {age}");
            older
        });
        let chats: Vec<ChatRecord> = std::iter::once(latest).chain(older).collect();
        assert_eq!(index(&chats).one_on_one_with("ADA"), Some("latest"));
    }

    #[test]
    fn a_name_is_found_in_any_word_order() {
        let chats = [
            chat("group", "Budget", &["Grace Hopper"]),
            chat("oneOnOne", "Grace Hopper", &["Grace Hopper"]),
        ];
        assert_eq!(
            titles("hopper grace", &chats, 5),
            ["Grace Hopper", "Budget"]
        );
    }

    #[test]
    fn signs_and_nameless_members_find_no_group_chat() {
        let chats = [chat("group", "Budget", &["Carl", UNKNOWN_USER_NAME])];
        for query in [":)", "🎉🎉", "c#", "unknown"] {
            assert!(titles(query, &chats, 5).is_empty(), "{query}");
        }
    }

    #[test]
    fn signs_in_the_query_find_the_title_that_has_them() {
        let people = ["Carl Berg", "Anna Berg", "Rita Dunn", "Rob Dahl", "Cy Dent"];
        let mut chats: Vec<ChatRecord> = people
            .iter()
            .map(|name| chat("oneOnOne", "", &[name]))
            .collect();
        for title in ["C# Guild", "C++", "A/B tests", "R&D"] {
            chats.push(chat("group", title, &people[..2]));
        }
        for (query, title) in [
            ("c#", "C# Guild"),
            ("c++", "C++"),
            ("a/b", "A/B tests"),
            ("r&d", "R&D"),
        ] {
            assert_eq!(titles(query, &chats, 5), [title], "{query}");
        }
    }

    #[test]
    fn a_typed_title_keeps_its_place_among_many_people() {
        let people = ["Praveen", "Pradeep", "Prakash", "Preeti", "Priya"];
        let mut chats: Vec<ChatRecord> = people
            .iter()
            .map(|name| chat("oneOnOne", "", &[name]))
            .collect();
        chats.push(chat("group", "PR", &["Ada Lovelace", "Grace Hopper"]));
        assert_eq!(titles("pr", &chats, 5)[0], "PR");
        assert_eq!(titles("pri", &chats, 5)[0], "Priya");
    }

    #[test]
    fn equal_matches_stay_newest_first_below_the_typed_title() {
        let mut chats: Vec<ChatRecord> = (10..60)
            .map(|number| chat("group", &format!("Plan {number}"), &["Grace Hopper"]))
            .collect();
        let mut expected: Vec<String> = chats.iter().map(|chat| chat.title.clone()).collect();
        chats.push(chat("group", "Plän", &["Grace Hopper"]));
        expected.insert(0, "Plän".to_owned());
        assert_eq!(titles("plan", &chats, usize::MAX), expected);
    }

    #[test]
    fn a_chinese_or_korean_given_name_puts_the_person_first() {
        let mut chats = vec![
            chat("group", "小明生日", &["Ada Lovelace", "Grace Hopper"]),
            chat("oneOnOne", "", &["王小明"]),
        ];
        for title in ["Budget", "Design", "Hiring", "Office", "Travel"] {
            chats.push(chat("group", title, &["민준 김", "Grace Hopper"]));
        }
        chats.push(chat("oneOnOne", "", &["김민준"]));
        assert_eq!(titles("小明", &chats, 5), ["王小明", "小明生日"]);
        assert_eq!(titles("민준", &chats, 5)[0], "김민준");
    }

    #[test]
    fn many_groups_with_a_member_leave_the_one_on_one_chat_on_top() {
        let mut chats: Vec<ChatRecord> = ["Budget", "Design", "Hiring", "Office", "Travel"]
            .iter()
            .map(|title| chat("group", title, &["Anna Andersson", "Grace Hopper"]))
            .collect();
        chats.push(chat("oneOnOne", "", &["Anna Berg"]));
        let found = titles("anna", &chats, 5);
        assert_eq!(found[0], "Anna Berg");
        assert_eq!(found.len(), 5);
    }

    #[test]
    fn scattered_letters_in_a_title_come_after_a_member() {
        let chats = [
            chat("group", "Android bar", &["Grace Hopper"]),
            chat("group", "Budget", &["Ada Lovelace", "Grace Hopper"]),
            chat("group", "Ada onboarding", &["Grace Hopper"]),
        ];
        assert_eq!(
            titles("ada", &chats, 5),
            ["Ada onboarding", "Budget", "Android bar"]
        );
        assert_eq!(titles("ab", &chats, 5)[0], "Android bar");
    }

    #[test]
    fn an_unnamed_pair_chat_gives_way_to_the_one_on_one_chat_only_while_searching() {
        let chats = [
            chat("group", "Ada Lovelace", &["Ada Lovelace"]),
            chat("group", "", &["Ada Lovelace"]),
            chat("oneOnOne", "", &["Ada Lovelace"]),
            chat("group", "Trip", &["Ada Lovelace"]),
            chat("meeting", "Ada Lovelace", &["Ada Lovelace"]),
            chat("group", "", &["Grace Hopper"]),
        ];
        let mut ids: Vec<String> = search("ada", &chats, 5)
            .iter()
            .map(|hit| hit.selection.conversation_id().to_owned())
            .collect();
        ids.sort();
        assert_eq!(
            ids,
            [
                "group: TripAda Lovelace",
                "meeting: Ada LovelaceAda Lovelace",
                "oneOnOne: Ada Lovelace",
            ]
        );
        assert_eq!(titles("grace", &chats, 5), ["Grace Hopper"]);
        assert_eq!(titles("", &chats, 9).len(), chats.len());
    }

    #[test]
    fn a_shown_person_is_known_by_id_or_without_one_by_name() {
        let mut without_partner = chat("oneOnOne", "Grace Hopper", &[]);
        without_partner.members.clear();
        let chats = [chat("oneOnOne", "", &["Ada"]), without_partner];
        let shown = index(&chats).shown_in(&[
            search("ada", &chats, 1).remove(0),
            search("grace", &chats, 1).remove(0),
        ]);
        assert!(shown.contains("ADA", "Ada Lovelace"));
        assert!(!shown.contains("other", "Ada"));
        assert!(shown.contains("grace-id", "Grace Hopper"));
    }
}
