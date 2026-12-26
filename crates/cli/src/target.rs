use graph::Graph;
use store::Sidebar;
use teams_core::SyncEngine;

use crate::BoxedResult;

#[derive(Debug, Clone, PartialEq)]
pub struct Target {
    pub id: String,
    pub title: String,
    pub is_channel: bool,
}

pub fn all_targets(sidebar: &Sidebar) -> Vec<Target> {
    let chats = sidebar.chats.iter().map(|chat| Target {
        id: chat.id.clone(),
        title: chat.title.clone(),
        is_channel: false,
    });
    let channels = sidebar.teams.iter().flat_map(|entry| {
        entry.channels.iter().map(|channel| Target {
            id: channel.id.clone(),
            title: format!("{} / {}", entry.team.name, channel.name),
            is_channel: true,
        })
    });
    chats.chain(channels).collect()
}

fn matching(sidebar: &Sidebar, needle: &str) -> Vec<Target> {
    let needle = needle.to_lowercase();
    all_targets(sidebar)
        .into_iter()
        .filter(|target| target.title.to_lowercase().contains(&needle))
        .collect()
}

/// How `pick` treats a title that matches more than one chat or channel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ambiguity {
    /// Use the first match: fine for reading.
    First,
    /// Refuse and list the matches: writing to a guessed chat cannot be taken back.
    Refuse,
}

const SHOWN_MATCHES: usize = 10;

/// An exact id wins over title matches, so chats with the same title stay reachable.
pub fn pick(sidebar: &Sidebar, needle: &str, ambiguity: Ambiguity) -> Result<Target, String> {
    if needle.trim().is_empty() {
        return Err("name a chat or channel".to_owned());
    }
    if let Some(target) = all_targets(sidebar)
        .into_iter()
        .find(|target| target.id == needle)
    {
        return Ok(target);
    }
    let mut found = matching(sidebar, needle);
    match found.len() {
        0 => Err(format!("no chat or channel title contains {needle:?}")),
        1 => Ok(found.remove(0)),
        count if ambiguity == Ambiguity::Refuse => {
            let mut titles = found
                .iter()
                .take(SHOWN_MATCHES)
                .map(|target| format!("  {}  {}", target.title, target.id))
                .collect::<Vec<_>>()
                .join("\n");
            if count > SHOWN_MATCHES {
                titles.push_str(&format!("\n  and {} more", count - SHOWN_MATCHES));
            }
            Err(format!(
                "{count} chats or channels match {needle:?}; pass a longer title or one of these ids:\n{titles}"
            ))
        }
        count => {
            eprintln!("{count} matches, using the first: {}", found[0].title);
            Ok(found.remove(0))
        }
    }
}

pub async fn resolve(
    engine: &SyncEngine<Graph>,
    needle: &str,
    ambiguity: Ambiguity,
) -> BoxedResult<Target> {
    // A chat created or renamed since the last sync is not in the cache yet.
    let sidebar = engine.sidebar()?;
    let known = all_targets(&sidebar)
        .iter()
        .any(|target| target.id == needle)
        || !matching(&sidebar, needle).is_empty();
    if !known {
        engine.refresh_sidebar().await?;
    }
    Ok(pick(&engine.sidebar()?, needle, ambiguity)?)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use store::{ChannelRecord, ChatRecord, SidebarTeam, TeamRecord, TeamRights};

    use super::*;

    fn chat(id: &str, title: &str) -> ChatRecord {
        ChatRecord {
            id: id.to_owned(),
            title: title.to_owned(),
            ..ChatRecord::default()
        }
    }

    fn sidebar() -> Sidebar {
        Sidebar {
            chats: vec![
                chat("19:design", "Design review"),
                chat("19:alex-work", "Alex Example"),
                chat("19:alex-home", "Alex Example"),
            ],
            teams: vec![SidebarTeam {
                team: TeamRecord {
                    id: "team-1".to_owned(),
                    name: "Contoso".to_owned(),
                },
                channels: vec![ChannelRecord {
                    id: "19:general".to_owned(),
                    team_id: "team-1".to_owned(),
                    name: "General".to_owned(),
                    membership_type: None,
                    last_message_at: None,
                    unread: false,
                }],
                hidden: false,
                rights: TeamRights::default(),
                hidden_channel_ids: Vec::new(),
                threaded_channel_ids: Vec::new(),
                notifications: HashMap::new(),
                mentions: HashMap::new(),
            }],
        }
    }

    #[test]
    fn matches_titles_without_case() {
        let target = pick(&sidebar(), "design", Ambiguity::Refuse).unwrap();
        assert_eq!(target.id, "19:design");
        assert!(!target.is_channel);
    }

    #[test]
    fn channels_are_titled_with_their_team() {
        let target = pick(&sidebar(), "contoso / gen", Ambiguity::Refuse).unwrap();
        assert_eq!(target.id, "19:general");
        assert!(target.is_channel);
    }

    #[test]
    fn refuses_an_ambiguous_title_and_lists_the_ids() {
        let error = pick(&sidebar(), "alex", Ambiguity::Refuse).unwrap_err();
        assert!(error.contains("19:alex-work"));
        assert!(error.contains("19:alex-home"));
    }

    #[test]
    fn a_long_list_of_matches_is_cut_short() {
        let sidebar = Sidebar {
            chats: (0..25)
                .map(|index| chat(&format!("19:room-{index}"), &format!("Room {index}")))
                .collect(),
            teams: Vec::new(),
        };
        let error = pick(&sidebar, "room", Ambiguity::Refuse).unwrap_err();
        assert_eq!(error.lines().count(), 1 + SHOWN_MATCHES + 1);
        assert!(error.ends_with("and 15 more"));
    }

    #[test]
    fn first_match_is_used_when_allowed() {
        let target = pick(&sidebar(), "alex", Ambiguity::First).unwrap();
        assert_eq!(target.id, "19:alex-work");
    }

    #[test]
    fn exact_id_wins_over_titles() {
        let target = pick(&sidebar(), "19:alex-home", Ambiguity::Refuse).unwrap();
        assert_eq!(target.id, "19:alex-home");
    }

    #[test]
    fn an_empty_name_matches_nothing() {
        assert!(pick(&sidebar(), " ", Ambiguity::First).is_err());
    }

    #[test]
    fn no_match_is_an_error() {
        assert!(pick(&sidebar(), "nobody", Ambiguity::First).is_err());
    }
}
