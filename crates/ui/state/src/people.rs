use std::collections::{HashMap, HashSet};

use store::Store;

use crate::app_state::AppState;

fn is_placeholder(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.is_empty()
        || trimmed == "?"
        || trimmed == store::UNKNOWN_USER_NAME
        || trimmed.starts_with(store::UNRESOLVED_NAME_PREFIX)
}

pub fn local_names(state: &AppState) -> HashMap<String, String> {
    let mut names: HashMap<String, String> = HashMap::new();
    let known_people = state
        .directory
        .me
        .iter()
        .map(|me| (me.user_id.clone(), me.display_name.clone()))
        .chain(
            state
                .sidebar
                .chats
                .iter()
                .flat_map(|chat| chat.members.iter())
                .filter_map(|member| Some((member.user_id.clone()?, member.display_name.clone()))),
        );
    for (user_id, name) in known_people {
        if !is_placeholder(&name) {
            names.entry(user_id).or_insert(name);
        }
    }
    names
}

pub fn resolve_names(state: &AppState, user_ids: &[String]) -> HashMap<String, String> {
    if user_ids.is_empty() {
        return HashMap::new();
    }
    let mut names = local_names_of(state, user_ids);
    let missing: Vec<String> = user_ids
        .iter()
        .filter(|user_id| !names.contains_key(*user_id))
        .cloned()
        .collect();
    names.extend(stored_names(&state.store, &missing));
    names
}

/// The names of these people in [`local_names`], without a copy of all the others.
pub fn local_names_of<'a>(
    state: &AppState,
    user_ids: impl IntoIterator<Item = &'a String>,
) -> HashMap<String, String> {
    let wanted: HashSet<&str> = user_ids.into_iter().map(String::as_str).collect();
    let mut names: HashMap<String, String> = HashMap::with_capacity(wanted.len());
    if let Some(me) = state.directory.me.as_ref()
        && wanted.contains(me.user_id.as_str())
        && !is_placeholder(&me.display_name)
    {
        names.insert(me.user_id.clone(), me.display_name.clone());
    }
    if names.len() < wanted.len() {
        'chats: for chat in &state.sidebar.chats {
            for member in &chat.members {
                if let Some(user_id) = member.user_id.as_deref()
                    && wanted.contains(user_id)
                    && !is_placeholder(&member.display_name)
                {
                    names
                        .entry(user_id.to_owned())
                        .or_insert_with(|| member.display_name.clone());
                    if names.len() == wanted.len() {
                        break 'chats;
                    }
                }
            }
        }
    }
    names
}

/// Names the cache knows from chat members and sent messages, for people outside the sidebar.
fn stored_names(store: &Store, user_ids: &[String]) -> HashMap<String, String> {
    if user_ids.is_empty() {
        return HashMap::new();
    }
    store.display_names(user_ids).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn placeholder_names_are_ignored() {
        assert!(is_placeholder(""));
        assert!(is_placeholder("   "));
        assert!(is_placeholder("?"));
        assert!(is_placeholder(store::UNKNOWN_USER_NAME));
        assert!(is_placeholder("orgid:ada"));
        assert!(!is_placeholder("Ada Example"));
    }
}
