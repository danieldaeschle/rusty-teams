//! Which teams the page with all of them lists, and in which order. As Teams' own resolver
//! `ManageTeamsTeamsByFilterResolver` does it.

use std::cmp::Reverse;

use store::{SidebarTeam, name_sort_key};
use teams_core::{TeamAbout, TeamRole, TeamsAbout};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TeamFilter {
    #[default]
    All,
    Owned,
    ChannelsHidden,
    ChannelsShown,
    Archived,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TeamSort {
    #[default]
    AToZ,
    ZToA,
    TeamType,
    MembershipType,
    VisibilityType,
}

impl TeamSort {
    pub const ALL: [TeamSort; 5] = [
        TeamSort::AToZ,
        TeamSort::ZToA,
        TeamSort::TeamType,
        TeamSort::MembershipType,
        TeamSort::VisibilityType,
    ];
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedTeam {
    pub id: String,
    pub name: String,
    pub about: TeamAbout,
    pub channels: usize,
    /// At least one channel is not hidden.
    pub shows_channels: bool,
}

pub fn listed_teams(
    teams: &[SidebarTeam],
    about: &TeamsAbout,
    query: &str,
    filter: TeamFilter,
    sort: TeamSort,
) -> Vec<ListedTeam> {
    let query = query.trim().to_lowercase();
    let mut listed: Vec<ListedTeam> = teams
        .iter()
        .filter(|entry| entry.team.name.to_lowercase().contains(&query))
        .map(|entry| listed_team(entry, about))
        .filter(|team| match filter {
            TeamFilter::All => true,
            TeamFilter::Owned => team.about.role == TeamRole::Owner,
            TeamFilter::ChannelsHidden => !team.shows_channels,
            TeamFilter::ChannelsShown => team.shows_channels,
            TeamFilter::Archived => team.about.archived,
        })
        .collect();
    listed.sort_by_cached_key(|team| name_sort_key(&team.name));
    match sort {
        TeamSort::AToZ => {}
        TeamSort::ZToA => listed.sort_by_cached_key(|team| Reverse(name_sort_key(&team.name))),
        TeamSort::TeamType => listed.sort_by_key(|team| team.about.private == Some(false)),
        TeamSort::MembershipType => listed.sort_by_key(|team| match team.about.role {
            TeamRole::Member => 0,
            TeamRole::Guest => 1,
            TeamRole::Owner => 2,
        }),
        TeamSort::VisibilityType => listed.sort_by_key(|team| team.shows_channels),
    }
    listed
}

fn listed_team(entry: &SidebarTeam, about: &TeamsAbout) -> ListedTeam {
    let role = match entry.rights.owner {
        true => TeamRole::Owner,
        false => TeamRole::Member,
    };
    let unknown = || TeamAbout {
        role,
        ..Default::default()
    };
    ListedTeam {
        id: entry.team.id.clone(),
        name: entry.team.name.clone(),
        about: about.get(&entry.team.id).cloned().unwrap_or_else(unknown),
        channels: entry.channels.len(),
        shows_channels: (entry.channels.iter())
            .any(|channel| !entry.hidden_channel_ids.contains(&channel.id)),
    }
}

#[cfg(test)]
mod tests {
    use store::{ChannelRecord, TeamRecord};

    use super::*;

    fn team(name: &str, hidden: bool) -> SidebarTeam {
        let id = name.to_lowercase();
        let channel = ChannelRecord {
            id: format!("{id}-general"),
            team_id: id.clone(),
            name: "General".into(),
            membership_type: None,
            last_message_at: None,
            unread: false,
        };
        SidebarTeam {
            team: TeamRecord {
                id: id.clone(),
                name: name.into(),
            },
            hidden: false,
            rights: Default::default(),
            hidden_channel_ids: match hidden {
                true => vec![channel.id.clone()],
                false => Vec::new(),
            },
            channels: vec![channel],
            threaded_channel_ids: Vec::new(),
            notifications: Default::default(),
            mentions: Default::default(),
            access: Default::default(),
        }
    }

    fn about(private: bool, role: TeamRole, archived: bool) -> TeamAbout {
        TeamAbout {
            private: Some(private),
            role,
            archived,
            ..Default::default()
        }
    }

    fn names(query: &str, filter: TeamFilter, sort: TeamSort) -> Vec<String> {
        let teams = [
            team("Delta", false),
            team("beta", true),
            team("Alpha", false),
        ];
        let about = TeamsAbout::from([
            ("alpha".into(), about(false, TeamRole::Owner, false)),
            ("beta".into(), about(true, TeamRole::Guest, true)),
            ("delta".into(), about(true, TeamRole::Member, false)),
        ]);
        let listed = listed_teams(&teams, &about, query, filter, sort);
        listed.into_iter().map(|team| team.name).collect()
    }

    #[test]
    fn a_filter_leaves_the_teams_it_names() {
        let filtered = |filter| names("", filter, TeamSort::AToZ);
        assert_eq!(filtered(TeamFilter::All), ["Alpha", "beta", "Delta"]);
        assert_eq!(filtered(TeamFilter::Owned), ["Alpha"]);
        assert_eq!(filtered(TeamFilter::ChannelsHidden), ["beta"]);
        assert_eq!(filtered(TeamFilter::ChannelsShown), ["Alpha", "Delta"]);
        assert_eq!(filtered(TeamFilter::Archived), ["beta"]);
        assert_eq!(names(" ELT ", TeamFilter::All, TeamSort::AToZ), ["Delta"]);
        assert!(names("ELT", TeamFilter::Owned, TeamSort::AToZ).is_empty());
    }

    #[test]
    fn teams_of_the_same_kind_are_sorted_by_name() {
        let sorted = |sort| names("", TeamFilter::All, sort);
        assert_eq!(sorted(TeamSort::ZToA), ["Delta", "beta", "Alpha"]);
        assert_eq!(sorted(TeamSort::TeamType), ["beta", "Delta", "Alpha"]);
        assert_eq!(sorted(TeamSort::MembershipType), ["Delta", "beta", "Alpha"]);
        assert_eq!(sorted(TeamSort::VisibilityType), ["beta", "Alpha", "Delta"]);
    }

    #[test]
    fn a_team_nothing_is_known_about_yet_is_listed() {
        let mut own = team("Alpha", false);
        own.rights.owner = true;
        let listed = listed_teams(
            &[own],
            &TeamsAbout::new(),
            "",
            TeamFilter::Owned,
            TeamSort::AToZ,
        );
        assert_eq!(listed[0].about.private, None);
        assert_eq!(listed[0].channels, 1);
    }
}
