//! What the owners of a team allow its members and guests, and the code people join with.

use std::collections::HashSet;

use serde_json::{Map, Value, json};
use session::{Method, Request};

use crate::error::Result;
use crate::language_settings::with_headers;
use crate::messages::{encode, ensure_success};
use crate::pins::CsaTransport;
use crate::team_admin::{TeamAdmin, refusal};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TeamPermission {
    CreateChannels,
    CreatePrivateChannels,
    DeleteChannels,
    AddApps,
    UploadApps,
    ChangeTabs,
    OwnersDeleteMessages,
    ChangeConnectors,
    DeleteMessages,
    EditMessages,
    MentionTeam,
    MentionChannels,
    Giphy,
    Stickers,
    Memes,
}

impl TeamPermission {
    const ALL: [TeamPermission; 15] = [
        TeamPermission::CreateChannels,
        TeamPermission::CreatePrivateChannels,
        TeamPermission::DeleteChannels,
        TeamPermission::AddApps,
        TeamPermission::UploadApps,
        TeamPermission::ChangeTabs,
        TeamPermission::OwnersDeleteMessages,
        TeamPermission::ChangeConnectors,
        TeamPermission::DeleteMessages,
        TeamPermission::EditMessages,
        TeamPermission::MentionTeam,
        TeamPermission::MentionChannels,
        TeamPermission::Giphy,
        TeamPermission::Stickers,
        TeamPermission::Memes,
    ];

    /// The first key is the one that is read.
    fn keys(self) -> &'static [&'static str] {
        match self {
            TeamPermission::CreateChannels => &["createTopic", "updateTopic"],
            TeamPermission::CreatePrivateChannels => &["createPrivateSpace"],
            TeamPermission::DeleteChannels => &["deleteTopic"],
            TeamPermission::AddApps => &["installApp", "uninstallApp"],
            TeamPermission::UploadApps => &["uploadCustomApp"],
            TeamPermission::ChangeTabs => &["createTab", "deleteTab"],
            TeamPermission::OwnersDeleteMessages => &["adminDeleteEnabled"],
            TeamPermission::ChangeConnectors => &[
                "createIntegration",
                "updateIntegration",
                "deleteIntegration",
            ],
            TeamPermission::DeleteMessages => &["deleteEnabled"],
            TeamPermission::EditMessages => &["editEnabled"],
            TeamPermission::MentionTeam => &["teamMention"],
            TeamPermission::MentionChannels => &["channelMention"],
            TeamPermission::Giphy => &["giphyEnabled"],
            TeamPermission::Stickers => &["stickersEnabled"],
            TeamPermission::Memes => &["customMemesEnabled"],
        }
    }

    /// What holds while the team has no value of its own.
    fn default(self, members: &Value) -> bool {
        match self {
            TeamPermission::UploadApps => members["installApp"].as_bool().unwrap_or(true),
            TeamPermission::AddApps
            | TeamPermission::OwnersDeleteMessages
            | TeamPermission::DeleteMessages
            | TeamPermission::EditMessages
            | TeamPermission::Giphy
            | TeamPermission::Stickers
            | TeamPermission::Memes => true,
            _ => false,
        }
    }

    /// Without that one this one has no effect.
    pub fn needs(self) -> Option<TeamPermission> {
        match self {
            TeamPermission::CreatePrivateChannels => Some(TeamPermission::CreateChannels),
            TeamPermission::Memes => Some(TeamPermission::Stickers),
            _ => None,
        }
    }
}

/// Which GIFs the team sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GiphyRating {
    Strict,
    Moderate,
    NoRestriction,
}

impl GiphyRating {
    pub const ALL: [GiphyRating; 3] = [
        GiphyRating::Strict,
        GiphyRating::Moderate,
        GiphyRating::NoRestriction,
    ];

    fn number(self) -> u8 {
        match self {
            GiphyRating::Strict => 0,
            GiphyRating::Moderate => 1,
            GiphyRating::NoRestriction => 2,
        }
    }

    fn read(value: &Value) -> Self {
        let named = |rating: &GiphyRating| {
            value.as_u64() == Some(rating.number().into())
                || value.as_str() == Some(&format!("{rating:?}"))
        };
        let known = GiphyRating::ALL.into_iter().find(named);
        known.unwrap_or(GiphyRating::Moderate)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TeamSettings {
    pub members: HashSet<TeamPermission>,
    /// Only creating and deleting channels is up to the owners here.
    pub guests: HashSet<TeamPermission>,
    pub giphy_rating: GiphyRating,
}

/// Who can post in the General channel of a team (`generalChannelPosting`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeneralChannelPosting {
    AnyonePost = 0,
    AnyoneWithWarning = 1,
    OwnersPost = 2,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TeamSettingChange {
    Members(TeamPermission, bool),
    Guests(TeamPermission, bool),
    GiphyRating(GiphyRating),
    GeneralChannelPosting(GeneralChannelPosting),
}

impl TeamSettings {
    /// From the main conversation of the team.
    pub fn of_thread(thread: &Value) -> Option<Self> {
        let property = ["properties", "threadProperties"]
            .iter()
            .map(|properties| &thread[properties]["spaceAdminSettings"])
            .find(|property| !property.is_null())?;
        let settings: Value = match property.as_str() {
            Some(text) => serde_json::from_str(text).ok()?,
            None => property.clone(),
        };
        let members = settings.get("userSettings").filter(|set| set.is_object())?;
        let guests = &settings["guestSettings"];
        let of_members = TeamPermission::ALL.into_iter().filter(|permission| {
            flag(&members[permission.keys()[0]]).unwrap_or_else(|| permission.default(members))
        });
        let of_guests = [
            TeamPermission::CreateChannels,
            TeamPermission::DeleteChannels,
        ]
        .into_iter()
        .filter(|permission| flag(&guests[permission.keys()[0]]) == Some(true));
        Some(TeamSettings {
            members: of_members.collect(),
            guests: of_guests.collect(),
            giphy_rating: GiphyRating::read(&members["giphyRating"]),
        })
    }

    /// What is shown as on. A guest never has a right the members do not have.
    pub fn members_may(&self, permission: TeamPermission) -> bool {
        let needed = permission.needs();
        self.members.contains(&permission)
            && needed.is_none_or(|needed| self.members.contains(&needed))
    }

    pub fn apply(&mut self, change: TeamSettingChange) {
        let (set, permission, on) = match change {
            TeamSettingChange::Members(permission, on) => (&mut self.members, permission, on),
            TeamSettingChange::Guests(permission, on) => (&mut self.guests, permission, on),
            TeamSettingChange::GiphyRating(rating) => {
                self.giphy_rating = rating;
                return;
            }
            TeamSettingChange::GeneralChannelPosting(_) => return,
        };
        if on {
            set.insert(permission);
        } else {
            set.remove(&permission);
        }
    }

    /// The change that takes `change` back.
    pub fn undo(&self, change: TeamSettingChange) -> TeamSettingChange {
        match change {
            TeamSettingChange::Members(permission, _) => {
                TeamSettingChange::Members(permission, self.members.contains(&permission))
            }
            TeamSettingChange::Guests(permission, _) => {
                TeamSettingChange::Guests(permission, self.guests.contains(&permission))
            }
            TeamSettingChange::GiphyRating(_) => TeamSettingChange::GiphyRating(self.giphy_rating),
            TeamSettingChange::GeneralChannelPosting(posting) => {
                TeamSettingChange::GeneralChannelPosting(posting)
            }
        }
    }
}

fn flag(value: &Value) -> Option<bool> {
    value
        .as_bool()
        .or_else(|| value.as_str()?.to_lowercase().parse().ok())
}

pub fn team_setting_body(change: TeamSettingChange) -> Value {
    let flags = |permission: TeamPermission, on: bool| -> Value {
        let keys = permission.keys().iter();
        let flags: Map<String, Value> = keys.map(|key| ((*key).to_owned(), json!(on))).collect();
        flags.into()
    };
    let settings = match change {
        TeamSettingChange::Members(permission, on) => {
            json!({"userSettings": flags(permission, on)})
        }
        TeamSettingChange::Guests(permission, on) => {
            json!({"guestSettings": flags(permission, on)})
        }
        TeamSettingChange::GiphyRating(rating) => {
            json!({"userSettings": {"giphyRating": rating.number()}})
        }
        TeamSettingChange::GeneralChannelPosting(posting) => {
            json!({"userSettings": {"generalChannelSetting": posting as u8}})
        }
    };
    // The settings themselves go out as a text.
    json!({"spaceAdminSettings": settings.to_string()})
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JoinCodeRequest {
    Read,
    /// Also takes the old code away.
    New,
    Remove,
}

fn join_code(body: &Value) -> Option<String> {
    let code = body.as_str().or_else(|| body["value"].as_str())?.trim();
    (!code.is_empty()).then(|| code.to_owned())
}

impl<T: CsaTransport> TeamAdmin<T> {
    pub async fn change_team_setting(
        &self,
        team_thread_id: &str,
        change: TeamSettingChange,
    ) -> Result<()> {
        let request = Request::with_body(
            Method::Patch,
            self.teams_url(&format!("{}/teamSettings", encode(team_thread_id))),
            team_setting_body(change),
        );
        let answer = self.middle_tier.send(with_headers(request)).await?;
        refusal(&answer.body, "team setting")?;
        ensure_success(&answer)
    }

    /// The code after the request, `None` when the team has none.
    pub async fn team_join_code(
        &self,
        team_thread_id: &str,
        request: JoinCodeRequest,
    ) -> Result<Option<String>> {
        let url = self.teams_url(&format!("{}/joinCode", encode(team_thread_id)));
        let mut sent = Request::get(url);
        sent.method = match request {
            JoinCodeRequest::Read => Method::Get,
            JoinCodeRequest::New => Method::Put,
            JoinCodeRequest::Remove => Method::Delete,
        };
        let answer = self.middle_tier.send(with_headers(sent)).await?;
        refusal(&answer.body, "team code")?;
        ensure_success(&answer)?;
        match (request, join_code(&answer.body)) {
            (JoinCodeRequest::Remove, _) => Ok(None),
            (JoinCodeRequest::New, None) => {
                Box::pin(self.team_join_code(team_thread_id, JoinCodeRequest::Read)).await
            }
            (_, code) => Ok(code),
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        GeneralChannelPosting, GiphyRating, TeamPermission, TeamSettingChange, TeamSettings,
        join_code, team_setting_body,
    };

    #[test]
    fn general_channel_posting_writes_space_admin_settings() {
        let body = team_setting_body(TeamSettingChange::GeneralChannelPosting(
            GeneralChannelPosting::OwnersPost,
        ));
        assert_eq!(
            body,
            json!({"spaceAdminSettings": "{\"userSettings\":{\"generalChannelSetting\":2}}"})
        );
    }

    #[test]
    fn the_settings_are_read_with_the_defaults_of_teams() {
        let text = json!({
            "userSettings": {
                "createTopic": false,
                "createPrivateSpace": true,
                "installApp": false,
                "editEnabled": false,
                "teamMention": true,
                "giphyRating": 2,
            },
            "guestSettings": {"createTopic": true},
        })
        .to_string();
        let settings =
            TeamSettings::of_thread(&json!({"properties": {"spaceAdminSettings": text}})).unwrap();
        let has = |permission| settings.members.contains(&permission);
        assert!(has(TeamPermission::MentionTeam) && has(TeamPermission::DeleteMessages));
        assert!(has(TeamPermission::Giphy) && has(TeamPermission::Memes));
        for off in [
            TeamPermission::CreateChannels,
            TeamPermission::AddApps,
            TeamPermission::UploadApps,
            TeamPermission::ChangeTabs,
            TeamPermission::EditMessages,
            TeamPermission::MentionChannels,
        ] {
            assert!(!has(off), "{off:?}");
        }
        assert!(has(TeamPermission::CreatePrivateChannels));
        assert!(!settings.members_may(TeamPermission::CreatePrivateChannels));
        assert_eq!(settings.guests, [TeamPermission::CreateChannels].into());
        assert_eq!(settings.giphy_rating, GiphyRating::NoRestriction);
        assert_eq!(TeamSettings::of_thread(&json!({"properties": {}})), None);
    }

    #[test]
    fn a_change_is_taken_back() {
        let thread = json!({"properties": {"spaceAdminSettings": {"userSettings": {}}}});
        let before = TeamSettings::of_thread(&thread).unwrap();
        for change in [
            TeamSettingChange::Members(TeamPermission::Giphy, false),
            TeamSettingChange::Guests(TeamPermission::DeleteChannels, true),
            TeamSettingChange::GiphyRating(GiphyRating::Strict),
        ] {
            let mut settings = before.clone();
            let undo = settings.undo(change);
            settings.apply(change);
            assert_ne!(settings, before);
            settings.apply(undo);
            assert_eq!(settings, before);
        }
    }

    #[test]
    fn a_team_without_a_code_has_none() {
        assert_eq!(join_code(&json!("ab12cd3")).as_deref(), Some("ab12cd3"));
        assert_eq!(join_code(&json!({"value": "x"})).as_deref(), Some("x"));
        assert_eq!(join_code(&json!("")), None);
        assert_eq!(join_code(&json!(null)), None);
    }
}
