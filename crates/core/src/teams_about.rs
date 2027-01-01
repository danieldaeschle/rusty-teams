//! What Teams tells about the teams beside their channels: for the page with all of them.

use std::collections::BTreeMap;

use chatsvc::{TeamAbout, TeamLayout};
use store::Store;

use crate::Result;

const META_TEAMS_ABOUT: &str = "teams_about";

/// By team id.
pub type TeamsAbout = BTreeMap<String, TeamAbout>;

pub(crate) fn about_teams(layout: &[TeamLayout]) -> TeamsAbout {
    layout
        .iter()
        .map(|team| {
            let id = team.group_id.as_ref().unwrap_or(&team.team_id);
            (id.clone(), team.about.clone())
        })
        .collect()
}

pub fn teams_about(store: &Store) -> TeamsAbout {
    store
        .meta(META_TEAMS_ABOUT)
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

/// False until the first answer: a version before this one kept the layout without it, or without
/// the channels with a warning, and would say nothing before a post that reaches everybody.
pub(crate) fn knows_teams_about(store: &Store) -> bool {
    let stored = store.meta(META_TEAMS_ABOUT).ok().flatten();
    stored.is_some_and(|text| text == "{}" || text.contains("\"warning_channel\""))
}

/// Whether something changed.
pub fn save_teams_about(store: &Store, about: &TeamsAbout) -> Result<bool> {
    let changed = teams_about(store) != *about;
    if knows_teams_about(store) && !changed {
        return Ok(false);
    }
    store.set_meta(
        META_TEAMS_ABOUT,
        &serde_json::to_string(about).unwrap_or_default(),
    )?;
    Ok(changed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_teams_tells_is_kept_and_a_change_is_noticed() {
        let store = Store::open_in_memory().unwrap();
        assert!(teams_about(&store).is_empty());
        let about = |people| {
            let team = TeamAbout {
                people,
                private: Some(true),
                ..Default::default()
            };
            TeamsAbout::from([("team".to_owned(), team)])
        };
        let older = r#"{"team":{"people":3,"private":true}}"#;
        store.set_meta(META_TEAMS_ABOUT, older).unwrap();
        assert!(!knows_teams_about(&store));
        save_teams_about(&store, &about(3)).unwrap();
        assert!(knows_teams_about(&store));
        assert!(!save_teams_about(&store, &about(3)).unwrap());
        assert!(save_teams_about(&store, &about(4)).unwrap());
        assert_eq!(teams_about(&store), about(4));
    }
}
