use store::SidebarTeam;

use crate::sidebar_model::{channel_listed, channel_shows_unread};

pub fn channel_filter_placeholder() -> String {
    app_base::ui_locale::tr("sidebar.filter.channel_placeholder")
}

pub fn channel_unread_pill() -> String {
    app_base::ui_locale::tr("sidebar.filter.unread")
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ChannelFilter {
    pub text: String,
    pub unread_only: bool,
}

impl ChannelFilter {
    pub fn is_active(&self) -> bool {
        self.unread_only || !self.text.trim().is_empty()
    }

    pub fn apply(&self, teams: &[SidebarTeam]) -> Vec<SidebarTeam> {
        let needle = self.text.trim().to_lowercase();
        teams
            .iter()
            .filter_map(|entry| {
                let team_matches =
                    needle.is_empty() || entry.team.name.to_lowercase().contains(&needle);
                let channels: Vec<_> = entry
                    .channels
                    .iter()
                    .filter(|channel| team_matches || channel.name.to_lowercase().contains(&needle))
                    .filter(|channel| {
                        !self.unread_only
                            || (channel_shows_unread(entry, channel)
                                && channel_listed(entry, &channel.id))
                    })
                    .cloned()
                    .collect();
                (!channels.is_empty()).then(|| SidebarTeam {
                    channels,
                    hidden: false,
                    hidden_channel_ids: Vec::new(),
                    ..entry.clone()
                })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use store::{ChannelRecord, TeamRecord, TeamRights};

    use super::*;

    fn channel(id: &str, name: &str, unread: bool) -> ChannelRecord {
        ChannelRecord {
            id: id.to_owned(),
            team_id: "t".to_owned(),
            name: name.to_owned(),
            membership_type: None,
            last_message_at: None,
            unread,
        }
    }

    fn team(name: &str, channels: Vec<ChannelRecord>) -> SidebarTeam {
        SidebarTeam {
            access: Default::default(),
            team: TeamRecord {
                id: name.to_owned(),
                name: name.to_owned(),
            },
            channels,
            hidden: false,
            rights: TeamRights::default(),
            hidden_channel_ids: Vec::new(),
            threaded_channel_ids: Vec::new(),
            notifications: HashMap::new(),
            mentions: HashMap::new(),
        }
    }

    fn names(teams: &[SidebarTeam]) -> Vec<(String, Vec<String>)> {
        teams
            .iter()
            .map(|entry| {
                let channels = entry
                    .channels
                    .iter()
                    .map(|channel| channel.name.clone())
                    .collect();
                (entry.team.name.clone(), channels)
            })
            .collect()
    }

    #[test]
    fn filtering_keeps_which_channels_are_threads() {
        let mut entry = team("Platform", vec![channel("c1", "General", true)]);
        entry.threaded_channel_ids = vec!["c1".to_owned()];
        let filter = ChannelFilter {
            unread_only: true,
            ..Default::default()
        };
        let filtered = filter.apply(&[entry]);
        assert_eq!(filtered[0].threaded_channel_ids, ["c1"]);
    }

    #[test]
    fn text_matches_channel_names_or_the_whole_team() {
        let teams = vec![
            team(
                "Platform",
                vec![
                    channel("c1", "General", false),
                    channel("c2", "Releases", true),
                ],
            ),
            team("Release crew", vec![channel("c3", "General", false)]),
        ];
        let filter = ChannelFilter {
            text: " release".to_owned(),
            unread_only: false,
        };
        let filtered = filter.apply(&teams);
        assert_eq!(
            names(&filtered),
            [
                ("Platform".to_owned(), vec!["Releases".to_owned()]),
                ("Release crew".to_owned(), vec!["General".to_owned()]),
            ]
        );
        assert!(
            filtered
                .iter()
                .all(|entry| !entry.hidden && entry.hidden_channel_ids.is_empty())
        );
    }

    #[test]
    fn unread_keeps_only_unread_channels() {
        let teams = vec![
            team(
                "Platform",
                vec![
                    channel("c1", "General", false),
                    channel("c2", "Releases", true),
                ],
            ),
            team("Quiet", vec![channel("c3", "General", false)]),
        ];
        let filter = ChannelFilter {
            text: String::new(),
            unread_only: true,
        };
        assert_eq!(
            names(&filter.apply(&teams)),
            [("Platform".to_owned(), vec!["Releases".to_owned()])]
        );
        assert!(!ChannelFilter::default().is_active());
    }

    #[test]
    fn unread_leaves_out_what_is_hidden_unless_personally_mentioned() {
        let unread = ChannelFilter {
            text: String::new(),
            unread_only: true,
        };
        let channels = || {
            vec![
                channel("c1", "General", true),
                channel("c2", "Releases", true),
            ]
        };
        let mut some_hidden = team("Platform", channels());
        some_hidden.hidden_channel_ids = vec!["c2".to_owned()];
        let mut all_hidden = team("Archive", channels());
        all_hidden.hidden = true;
        all_hidden.hidden_channel_ids = vec!["c2".to_owned()];
        let mut teams = [some_hidden, all_hidden];
        assert_eq!(
            names(&unread.apply(&teams)),
            [("Platform".to_owned(), vec!["General".to_owned()])]
        );
        for team in &mut teams {
            team.mentions.insert(
                "c2".to_owned(),
                store::ChannelMentions {
                    personal: 1,
                    ..Default::default()
                },
            );
        }
        assert_eq!(
            names(&unread.apply(&teams)),
            [
                (
                    "Platform".to_owned(),
                    vec!["General".to_owned(), "Releases".to_owned()]
                ),
                ("Archive".to_owned(), vec!["Releases".to_owned()]),
            ]
        );
        let found = ChannelFilter {
            text: "releases".to_owned(),
            unread_only: false,
        }
        .apply(&teams);
        assert_eq!(found.len(), 2);
        assert!(
            found
                .iter()
                .all(|entry| !entry.hidden && entry.hidden_channel_ids.is_empty())
        );
    }

    #[test]
    fn unread_skips_muted_channels_unless_personally_mentioned() {
        let mut entry = team(
            "Platform",
            vec![
                channel("c1", "General", true),
                channel("c2", "Releases", true),
            ],
        );
        entry.notifications.insert(
            "c2".to_owned(),
            store::ChannelNotifications {
                level: store::ChannelNotificationLevel::Off,
                include_replies: false,
            },
        );
        let filter = ChannelFilter {
            text: String::new(),
            unread_only: true,
        };
        assert_eq!(
            names(&filter.apply(std::slice::from_ref(&entry))),
            [("Platform".to_owned(), vec!["General".to_owned()])]
        );
        entry.mentions.insert(
            "c2".to_owned(),
            store::ChannelMentions {
                team: 1,
                channel: 1,
                ..Default::default()
            },
        );
        assert_eq!(
            names(&filter.apply(std::slice::from_ref(&entry))),
            [("Platform".to_owned(), vec!["General".to_owned()])]
        );
        entry.mentions.insert(
            "c2".to_owned(),
            store::ChannelMentions {
                personal: 1,
                ..Default::default()
            },
        );
        assert_eq!(
            names(&filter.apply(&[entry])),
            [(
                "Platform".to_owned(),
                vec!["General".to_owned(), "Releases".to_owned()]
            )]
        );
    }
}
