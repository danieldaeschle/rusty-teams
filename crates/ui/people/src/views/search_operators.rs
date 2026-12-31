//! `from:`, `with:`, `in:`, `is:`, `has:` and `filetype:` in the text of a search, as in Teams.

use app_ui_kit::search_filters::Sender;
use state::search_page::SearchTab;
use store::folded_name;
use teams_core::substrate_search::FileKind;

use super::search_page_filters::{Filters, Place};

const OPERATORS: [&str; 6] = ["from:", "with:", "in:", "is:", "has:", "filetype:"];

/// What the names after the operators can stand for.
pub struct Known {
    pub people: Vec<Sender>,
    pub places: Vec<Place>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Search {
    /// The words that are left to search for.
    pub text: String,
    pub filters: Filters,
    pub tab: Option<SearchTab>,
}

pub fn read(query: &str, known: &Known, one_on_one_with: impl Fn(&str) -> Option<Place>) -> Search {
    let mut search = Search::default();
    let mut words: Vec<String> = Vec::new();
    for (operator, value) in parts(query) {
        let taken = match operator {
            "from:" => named(&value, &known.people, |person| &person.name).map(|(person, rest)| {
                search.filters.from = Some(person.clone());
                rest
            }),
            "with:" => {
                named(&value, &known.people, |person| &person.name).and_then(|(person, rest)| {
                    search.filters.place = Some(one_on_one_with(&person.user_id)?);
                    Some(rest)
                })
            }
            "in:" => named(&value, &known.places, |place| &place.title).map(|(place, rest)| {
                search.filters.place = Some(place.clone());
                rest
            }),
            "" => None,
            _ => {
                let (first, rest) = first_word(&value);
                set_word(&mut search, operator, first).then(|| rest.to_owned())
            }
        };
        words.push(taken.unwrap_or_else(|| format!("{operator}{value}")));
    }
    words.retain(|word| !word.is_empty());
    search.text = words.join(" ");
    search
}

/// The query with other words for its `text`, and with the same operators. The words come first: a
/// name after an operator can have several words and would take them in.
pub fn with_text(query: &str, text: &str, words: &str) -> String {
    let mut operators: Vec<&str> = query.split_whitespace().collect();
    for word in text.split_whitespace().rev() {
        if let Some(index) = operators.iter().rposition(|part| *part == word) {
            operators.remove(index);
        }
    }
    operators.insert(0, words);
    operators.join(" ")
}

fn set_word(search: &mut Search, operator: &str, word: &str) -> bool {
    let word = word.to_lowercase();
    match (operator, word.as_str()) {
        ("has:", "attachment" | "attachments" | "file") => search.filters.has_attachment = true,
        ("has:", "mention" | "mentions") => search.filters.mentions_me = true,
        ("filetype:", name) => {
            let Some(kind) = FileKind::named(name) else {
                return false;
            };
            search.filters.file_kind = Some(kind);
            search.tab = Some(SearchTab::Files);
            return true;
        }
        ("is:", name) => {
            let Some(tab) = tab_named(name) else {
                return false;
            };
            search.tab = Some(tab);
            return true;
        }
        _ => return false,
    }
    search.tab = Some(SearchTab::Messages);
    true
}

/// In English as in Teams, or as the tab is called in the language of the app.
fn tab_named(name: &str) -> Option<SearchTab> {
    let english = match name {
        "message" | "messages" => Some(SearchTab::Messages),
        "file" | "files" => Some(SearchTab::Files),
        "person" | "people" => Some(SearchTab::People),
        "chat" | "chats" | "groupchat" | "groupchats" => Some(SearchTab::GroupChats),
        "team" | "teams" | "channel" | "channels" => Some(SearchTab::Channels),
        "meeting" | "meetings" => Some(SearchTab::Meetings),
        "image" | "images" => Some(SearchTab::Images),
        _ => None,
    };
    english.or_else(|| {
        SearchTab::ALL
            .into_iter()
            .find(|tab| folded_name(&tab.label()) == folded_name(name))
    })
}

/// The query cut before each operator. The words before the first one have none.
fn parts(query: &str) -> Vec<(&'static str, String)> {
    let mut parts: Vec<(&str, Vec<&str>)> = vec![("", Vec::new())];
    for word in query.split_whitespace() {
        let operator = OPERATORS.into_iter().find(|operator| {
            word.get(..operator.len())
                .is_some_and(|start| start.eq_ignore_ascii_case(operator))
        });
        match operator {
            Some(operator) => parts.push((operator, vec![&word[operator.len()..]])),
            None => parts.last_mut().expect("a first part").1.push(word),
        }
    }
    let joined = |words: Vec<&str>| words.join(" ").trim().to_owned();
    parts
        .into_iter()
        .map(|(operator, words)| (operator, joined(words)))
        .collect()
}

fn first_word(value: &str) -> (&str, &str) {
    let (first, rest) = value.split_once(' ').unwrap_or((value, ""));
    (first.trim_matches('"'), rest)
}

/// The entry that the value starts with, and the words after its name. A name can have several
/// words, so the longest one wins: "in:Release planning budget" is the chat "Release planning".
/// In quotes the name is exactly what they hold.
fn named<'a, T>(value: &str, entries: &'a [T], name: fn(&T) -> &String) -> Option<(&'a T, String)> {
    let quoted = value
        .strip_prefix('"')
        .and_then(|value| value.split_once('"'));
    let words: Vec<&str> = match quoted {
        Some((inside, _)) => vec![inside],
        None => value.split_whitespace().collect(),
    };
    let after = quoted.map(|(_, after)| after.trim());
    let find = |wanted: &str, whole: bool| {
        let wanted = folded_name(wanted);
        entries.iter().find(|entry| {
            let name = folded_name(name(entry));
            if whole {
                name == wanted
            } else {
                !wanted.is_empty()
                    && (name.starts_with(&wanted) || name.contains(&format!(" {wanted}")))
            }
        })
    };
    (1..=words.len())
        .rev()
        .flat_map(|count| [(count, true), (count, false)])
        .find_map(|(count, whole)| {
            let entry = find(&words[..count].join(" "), whole)?;
            let rest = after.map_or_else(|| words[count..].join(" "), str::to_owned);
            Some((entry, rest))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app_state::Selection;

    fn place(id: &str, title: &str) -> Place {
        Place {
            selection: Selection::Chat(id.into()),
            title: title.into(),
        }
    }

    fn search(query: &str) -> Search {
        let person = |id: &str, name: &str| Sender {
            user_id: id.into(),
            name: name.into(),
        };
        let known = Known {
            people: vec![person("ada", "Ada Example"), person("ben", "Ben Sample")],
            places: vec![
                place("release", "Release"),
                place("planning", "Release planning"),
            ],
        };
        read(query, &known, |user_id| {
            (user_id == "ada").then(|| place("with-ada", "Ada Example"))
        })
    }

    #[test]
    fn names_of_several_words_end_where_the_search_words_start() {
        let found = search("in:Release planning budget from:ada");
        assert_eq!(found.text, "budget");
        assert_eq!(
            found.filters.place,
            Some(place("planning", "Release planning"))
        );
        assert_eq!(found.filters.from.unwrap().user_id, "ada");
        assert_eq!(
            found.tab, None,
            "messages and files both have these filters"
        );
        let quoted = search("in:\"Release\" planning");
        assert_eq!(quoted.text, "planning");
        assert_eq!(quoted.filters.place, Some(place("release", "Release")));
    }

    #[test]
    fn with_is_the_chat_with_the_person() {
        let found = search("with:Ada plan");
        assert_eq!(found.text, "plan");
        assert_eq!(found.filters.place, Some(place("with-ada", "Ada Example")));
        assert_eq!(search("with:Ben plan").text, "with:Ben plan");
    }

    #[test]
    fn has_is_and_filetype_choose_filters_and_the_tab() {
        let found = search("plan has:mention HAS:attachment");
        assert_eq!(found.text, "plan");
        assert!(found.filters.mentions_me && found.filters.has_attachment);
        assert_eq!(found.tab, Some(SearchTab::Messages));
        let found = search("filetype:xlsx budget");
        assert_eq!(found.text, "budget");
        assert_eq!(found.filters.file_kind, Some(FileKind::Excel));
        assert_eq!(found.tab, Some(SearchTab::Files));
        assert_eq!(search("is:meetings weekly").tab, Some(SearchTab::Meetings));
    }

    #[test]
    fn other_words_keep_the_operators() {
        for (query, text, changed) in [
            ("budgte", "budgte", "budget plan"),
            ("budgte from:ada pln", "budgte pln", "budget plan from:ada"),
            (
                "in:Release plan plan",
                "plan",
                "budget plan in:Release plan",
            ),
            ("from:ada ada", "ada", "budget plan from:ada"),
        ] {
            assert_eq!(with_text(query, text, "budget plan"), changed);
        }
    }

    #[test]
    fn what_names_nothing_stays_in_the_search() {
        for query in [
            "from:nobody plan",
            "filetype:xyz",
            "is:it done",
            "plan in time",
        ] {
            let found = search(query);
            assert_eq!((found.text.as_str(), found.tab), (query, None));
            assert!(!found.filters.is_active());
        }
    }
}
