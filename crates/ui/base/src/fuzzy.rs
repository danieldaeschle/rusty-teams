use store::folded_name;

/// Case and accents are ignored.
pub fn score(query: &str, candidate: &str) -> Option<i64> {
    let query: Vec<char> = folded_name(query)
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if query.is_empty() {
        return Some(0);
    }
    let lowered: Vec<char> = folded_name(candidate).chars().collect();
    let plain = score_plain(&query, &lowered, false);
    let word_starts = score_plain(&query, &lowered, true);
    plain.max(word_starts)
}

/// The words of a query. Signs such as the ones in "c#" or "r&d" are part of their word.
pub fn words(query: &str) -> impl Iterator<Item = &str> {
    query
        .split(|character: char| character.is_whitespace() || ",;.-_'’".contains(character))
        .filter(|word| !word.is_empty())
}

/// Whether each word of the query starts a word of the candidate, both without case and accents.
pub fn starts_words(folded_query: &str, folded_candidate: &str) -> bool {
    let starts_a_word = |wanted: &str| {
        folded_candidate.match_indices(wanted).any(|(index, _)| {
            let before = folded_candidate[..index].chars().next_back();
            before.is_none_or(|character| !character.is_alphanumeric())
        })
    };
    words(folded_query).next().is_some() && words(folded_query).all(starts_a_word)
}

/// Whether the query is made of the first letters of words in order, as in "cw" or "annalena".
pub fn is_made_of_word_starts(folded_query: &str, folded_candidate: &str) -> bool {
    let query: Vec<char> = words(folded_query).flat_map(str::chars).collect();
    let mut found_up_to = vec![0];
    for word in words(folded_candidate) {
        for start in found_up_to.clone() {
            let letters = query[start..].iter().zip(word.chars());
            let shared = letters.take_while(|(wanted, letter)| **wanted == *letter);
            found_up_to.extend((start + 1..).zip(shared).map(|(end, _)| end));
        }
        found_up_to.sort_unstable();
        found_up_to.dedup();
    }
    !query.is_empty() && found_up_to.contains(&query.len())
}

fn is_word_start(candidate: &[char], index: usize) -> bool {
    index == 0 || !candidate[index - 1].is_alphanumeric()
}

fn score_plain(query: &[char], candidate: &[char], prefer_word_starts: bool) -> Option<i64> {
    let mut score = 0i64;
    let mut position = 0usize;
    let mut previous_match: Option<usize> = None;
    for &wanted in query {
        let mut occurrences =
            (position..candidate.len()).filter(|&index| candidate[index] == wanted);
        let found = if prefer_word_starts {
            (position..candidate.len())
                .find(|&index| candidate[index] == wanted && is_word_start(candidate, index))
                .or_else(|| occurrences.next())?
        } else {
            occurrences.next()?
        };
        score += 10;
        if previous_match.is_some_and(|previous| previous + 1 == found) {
            score += 15;
        }
        if is_word_start(candidate, found) {
            score += 20;
        } else {
            score -= (found - previous_match.map_or(0, |previous| previous + 1)) as i64;
        }
        previous_match = Some(found);
        position = found + 1;
    }
    Some(score)
}

/// Without a query the items keep their order, so callers decide what comes first.
pub fn rank<T: Clone>(query: &str, items: &[(String, T)], limit: usize) -> Vec<T> {
    if query.trim().is_empty() {
        return items
            .iter()
            .take(limit)
            .map(|(_, item)| item.clone())
            .collect();
    }
    let mut scored: Vec<(i64, usize, usize)> = items
        .iter()
        .enumerate()
        .filter_map(|(index, (label, _))| {
            score(query, label).map(|score| (score, label.chars().count(), index))
        })
        .collect();
    scored.sort_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then(left.1.cmp(&right.1))
            .then(left.2.cmp(&right.2))
    });
    scored
        .into_iter()
        .take(limit)
        .map(|(_, _, index)| items[index].1.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_query_keeps_the_given_order() {
        let items = vec![
            ("Longer recent chat".to_owned(), 1),
            ("?".to_owned(), 2),
            ("fme".to_owned(), 3),
        ];
        assert_eq!(rank("", &items, 2), [1, 2]);
        assert_eq!(rank("  ", &items, 5), [1, 2, 3]);
    }

    #[test]
    fn subsequence_matches_and_misses() {
        assert!(score("pgr", "Project Green").is_some());
        assert!(score("xyz", "Project Green").is_none());
        assert_eq!(score("", "anything"), Some(0));
    }

    #[test]
    fn contiguous_word_start_beats_scattered() {
        let tight = score("proj", "Project Green").unwrap();
        let scattered = score("proj", "Pxxrxxoxxj").unwrap();
        assert!(tight > scattered);
    }

    #[test]
    fn rank_orders_by_score_and_limits() {
        let items = vec![
            ("Alpha Team".to_owned(), 1),
            ("Beta".to_owned(), 2),
            ("Alphabet".to_owned(), 3),
        ];
        let ranked = rank("alph", &items, 5);
        assert_eq!(ranked.len(), 2);
        assert_eq!(rank("a", &items, 1).len(), 1);
    }

    #[test]
    fn initials_beat_a_contiguous_match_inside_a_word() {
        let items = vec![
            ("QA cw review".to_owned(), "meeting"),
            ("Ada Lovelace, Christoph Wiechert".to_owned(), "group"),
            ("Christoph Wiechert".to_owned(), "person"),
        ];
        assert_eq!(rank("cw", &items, 3), ["person", "group", "meeting"]);
    }

    #[test]
    fn case_and_accents_are_ignored() {
        assert!(score("ALPHA", "alpha").is_some());
        assert_eq!(score("elodie", "Élodie"), score("elodie", "Elodie"));
        assert_eq!(score("Müller", "Muller"), score("muller", "Muller"));
    }

    #[test]
    fn initials_and_joined_names_are_made_of_word_starts() {
        assert!(is_made_of_word_starts("cw", "christoph maria wiechert"));
        assert!(is_made_of_word_starts("chwie", "christoph wiechert"));
        assert!(is_made_of_word_starts("obrien", "conan o'brien"));
        assert!(is_made_of_word_starts("annalena", "anna lena berg"));
        assert!(!is_made_of_word_starts("js", "jonas"));
        assert!(!is_made_of_word_starts("berg", "ada lindberg"));
        assert!(!is_made_of_word_starts("wc", "christoph wiechert"));
        assert!(!is_made_of_word_starts("c#", "carl berg"));
        assert!(!is_made_of_word_starts(" ", "carl berg"));
    }

    #[test]
    fn word_starts_need_every_word_of_the_query() {
        assert!(starts_words("love ada", "ada lovelace"));
        assert!(starts_words("marie-e", "marie-elodie petit"));
        assert!(starts_words("o'bri", "conan o'brien"));
        assert!(!starts_words("lace", "ada lovelace"));
        assert!(!starts_words(":)", "ada lovelace"));
        assert!(starts_words("lovelace, ada", "ada lovelace"));
        assert!(starts_words("c#", "the c# guild"));
        assert!(!starts_words("c#", "carl berg"));
        assert!(!starts_words("r&d", "rita dunn"));
        assert!(!starts_words("ada grace", "ada lovelace"));
    }
}
