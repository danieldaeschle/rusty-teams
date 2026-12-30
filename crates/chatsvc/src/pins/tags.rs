use serde::Deserialize;
use serde_json::{Value, json};
use session::{ApiResponse, Method, Request};

use super::{CsaTransport, Pins};
use crate::messages::{encode, ensure_success};
use crate::{Error, Result};

#[derive(Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TagCard {
    pub tag_id: String,
    pub tag_name: String,
    pub member_count: Option<u32>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    tag_cards: Vec<TagCard>,
}

const ORGID_PREFIX: &str = "8:orgid:";
const MAX_PAGES: usize = 20;
/// Teams asks for the most people a tag can have.
const MEMBERS_PAGE: usize = 200;

/// A tag as "Manage tags" shows it.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TeamTag {
    pub tag_id: String,
    pub tag_name: String,
    #[serde(default)]
    pub member_count: Option<u32>,
    /// Teams refuses a new name for a tag that somebody changed meanwhile.
    #[serde(default)]
    pub version: Option<i64>,
}

/// What the owners of a team decide about its tags.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TeamTagSettings {
    pub only_owners_can_update: bool,
    /// Tags from other apps, such as Shifts. `None` where Teams does not offer them.
    #[serde(default)]
    pub enable_automatic_tags: Option<bool>,
    /// Goes back as it came.
    #[serde(default)]
    disallowed_sources: Option<Vec<Value>>,
    #[serde(default)]
    version: i64,
}

impl TeamTagSettings {
    pub fn for_demo() -> Self {
        TeamTagSettings {
            only_owners_can_update: false,
            enable_automatic_tags: Some(false),
            disallowed_sources: None,
            version: 1,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TeamTags {
    pub tags: Vec<TeamTag>,
    pub settings: Option<TeamTagSettings>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
enum TagPermissions {
    Disabled,
    TeamOwnersAndMembers,
    #[serde(other)]
    TeamOwners,
}

/// What the organization allows.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TagPolicy {
    tag_permissions: TagPermissions,
    #[serde(default)]
    owners_can_overwrite_tag_settings: bool,
}

impl TagPolicy {
    /// Owners and members change tags, as in the demo.
    pub fn for_members() -> Self {
        TagPolicy {
            tag_permissions: TagPermissions::TeamOwnersAndMembers,
            owners_can_overwrite_tag_settings: false,
        }
    }

    pub fn enabled(&self) -> bool {
        self.tag_permissions != TagPermissions::Disabled
    }

    /// Whether the user creates and changes tags, as `canManageTags` of Teams web decides it.
    pub fn may_manage(&self, owner: bool, team: &TeamTags) -> bool {
        self.enabled()
            && (owner
                || if self.owners_can_overwrite_tag_settings {
                    let settings = team.settings.as_ref();
                    settings.is_some_and(|settings| !settings.only_owners_can_update)
                } else {
                    self.tag_permissions == TagPermissions::TeamOwnersAndMembers
                })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TagMember {
    pub user_id: String,
    pub name: Option<String>,
}

/// People are given by their user id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TagChange {
    Create {
        name: String,
        people: Vec<String>,
    },
    Rename {
        tag_id: String,
        version: i64,
        name: String,
    },
    Delete {
        tag_id: String,
    },
    /// Teams finds the tag by its name here.
    AddPeople {
        tag_id: String,
        tag_name: String,
        people: Vec<String>,
    },
    RemovePeople {
        tag_id: String,
        people: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TagOutcome {
    /// With the tag as it is now, when Teams says it.
    Done(Option<TeamTag>),
    /// Also by a tag that was deleted a while ago.
    NameTaken,
    NotAllowed,
    /// Too many tags in the team or for a person, or too many people in the tag.
    LimitReached,
    /// Somebody else changed or deleted the tag meanwhile.
    Outdated,
}

/// The service answers with a sentence. Teams web tells them apart the same way.
fn refusal(answer: &ApiResponse) -> Option<TagOutcome> {
    if !(400..500).contains(&answer.status) {
        return None;
    }
    let text = match &answer.body {
        Value::String(text) => text.clone(),
        body => body.to_string(),
    };
    let says = |parts: &[&str]| parts.iter().any(|part| text.contains(part));
    if says(&[
        "The tag already exists",
        "The tag has been deleted but not purged",
    ]) {
        Some(TagOutcome::NameTaken)
    } else if says(&[
        "Targeting feature is disabled by tenant",
        "Only team owners can manage tags",
        "Guests do not have permission to manage tags",
        "Source is not allowed for tenant",
    ]) {
        Some(TagOutcome::NotAllowed)
    } else if says(&[
        "You have exceeded the max number of",
        "cannot hold more than",
    ]) {
        Some(TagOutcome::LimitReached)
    } else if says(&[
        "Your version of the tag does not match the current version",
        "Tag not found",
        "was not found",
        "Cannot modify a deleted tag",
        "No members in tag",
        "has no members",
    ]) {
        Some(TagOutcome::Outdated)
    } else {
        None
    }
}

/// The answer is the tag, or the changed people with all their tags.
fn answered_tag(body: &Value, tag_id: Option<&str>) -> Option<TeamTag> {
    let read = |value: &Value| serde_json::from_value::<TeamTag>(value.clone()).ok();
    if let Some(people) = body.as_array() {
        return people
            .iter()
            .filter_map(|person| person.get("tags")?.as_array())
            .flatten()
            .filter_map(read)
            .find(|tag| Some(tag.tag_id.as_str()) == tag_id);
    }
    read(body)
}

fn mris(people: &[String]) -> Vec<String> {
    let mri = |user_id: &String| format!("{ORGID_PREFIX}{user_id}");
    people.iter().map(mri).collect()
}

impl<T: CsaTransport> Pins<T> {
    /// Teams addresses tag cards by the team's thread, not the Graph group id.
    pub async fn tag_cards(&self, team_thread: &str) -> Result<Vec<TagCard>> {
        let url = format!(
            "{}/teams/{}/tagCards?tagType=team",
            self.api_url,
            encode(team_thread)
        );
        let mut cards = Vec::new();
        for page in self.tag_pages(url).await? {
            let page: Page = serde_json::from_value(page)
                .map_err(|_| Error::UnexpectedAnswer("invalid team tag cards".into()))?;
            cards.extend(page.tag_cards.into_iter().filter(|tag| {
                !tag.tag_id.is_empty()
                    && !tag.tag_name.trim().is_empty()
                    && tag.member_count != Some(0)
            }));
        }
        Ok(cards)
    }

    pub async fn tag_policy(&self) -> Result<TagPolicy> {
        let url = format!("{}/teams/users/me/tenantTagSettings", self.api_url);
        let answer = self.transport.send(Request::get(url)).await?;
        ensure_success(&answer)?;
        serde_json::from_value(answer.body)
            .map_err(|_| Error::UnexpectedAnswer("invalid tag settings".into()))
    }

    pub async fn team_tags(&self, team_thread: &str) -> Result<TeamTags> {
        let url = format!(
            "{}/teams/{}/tagCards?tagType=team",
            self.api_url,
            encode(team_thread)
        );
        let mut found = TeamTags::default();
        for page in self.tag_pages(url).await? {
            let cards = page["tagCards"].as_array().into_iter().flatten();
            found
                .tags
                .extend(cards.filter_map(|card| serde_json::from_value(card.clone()).ok()));
            if let Ok(settings) =
                serde_json::from_value::<TeamTagSettings>(page["teamTagSettings"].clone())
            {
                found.settings = Some(settings);
            }
        }
        found
            .tags
            .retain(|tag| !tag.tag_id.is_empty() && !tag.tag_name.trim().is_empty());
        Ok(found)
    }

    /// Returns the settings with their new version.
    pub async fn change_tag_settings(
        &self,
        team_thread: &str,
        settings: &TeamTagSettings,
    ) -> Result<TeamTagSettings> {
        let url = format!("{}/teams/{}/tagSettings", self.api_url, encode(team_thread));
        let mut body = json!({
            "onlyOwnersCanUpdate": settings.only_owners_can_update,
            "disallowedSources": settings.disallowed_sources.as_deref().unwrap_or_default(),
        });
        if let Some(on) = settings.enable_automatic_tags {
            body["enableAutomaticTags"] = json!(on);
        }
        let mut request = Request::with_body(Method::Put, url, body);
        request
            .headers
            .push(("if-match".into(), settings.version.to_string()));
        let answer = self.transport.send(request).await?;
        ensure_success(&answer)?;
        serde_json::from_value(answer.body)
            .map_err(|_| Error::UnexpectedAnswer("invalid tag settings".into()))
    }

    pub async fn tag_members(&self, team_thread: &str, tag_id: &str) -> Result<Vec<TagMember>> {
        let url = format!(
            "{}/members?pageSize={MEMBERS_PAGE}",
            self.tag_url(team_thread, tag_id)
        );
        let mut found = Vec::new();
        for page in self.tag_pages(url).await? {
            let members = page["members"].as_array().into_iter().flatten();
            found.extend(members.filter_map(|member| {
                Some(TagMember {
                    user_id: member["memberId"]
                        .as_str()?
                        .strip_prefix(ORGID_PREFIX)?
                        .to_owned(),
                    name: member["displayName"]
                        .as_str()
                        .filter(|name| !name.is_empty())
                        .map(str::to_owned),
                })
            }));
        }
        Ok(found)
    }

    pub async fn change_tag(&self, team_thread: &str, change: &TagChange) -> Result<TagOutcome> {
        let team = encode(team_thread);
        let of_people = |action: &str| {
            format!(
                "{}/teams/{team}/memberTags?tagType=team&action={action}",
                self.api_url
            )
        };
        let (method, url, body, version, tag_id) = match change {
            TagChange::Create { name, people } => (
                Method::Post,
                format!("{}/teams/{team}/tags", self.api_url),
                Some(json!({"tagName": name, "memberIds": mris(people)})),
                None,
                None,
            ),
            TagChange::Rename {
                tag_id,
                version,
                name,
            } => (
                Method::Patch,
                self.tag_url(team_thread, tag_id),
                Some(json!({"tagName": name})),
                Some(*version),
                Some(tag_id.as_str()),
            ),
            TagChange::Delete { tag_id } => (
                Method::Delete,
                self.tag_url(team_thread, tag_id),
                None,
                None,
                Some(tag_id.as_str()),
            ),
            TagChange::AddPeople {
                tag_id,
                tag_name,
                people,
            } => (
                Method::Post,
                of_people("add"),
                Some(json!({"memberIds": mris(people), "tagNames": [tag_name]})),
                None,
                Some(tag_id.as_str()),
            ),
            TagChange::RemovePeople { tag_id, people } => (
                Method::Post,
                of_people("delete"),
                Some(json!({"memberIds": mris(people), "tagIds": [tag_id]})),
                None,
                Some(tag_id.as_str()),
            ),
        };
        let mut request = Request {
            method,
            body,
            ..Request::get(url)
        };
        if let Some(version) = version {
            request
                .headers
                .push(("if-match".into(), version.to_string()));
        }
        let answer = self.transport.send(request).await?;
        if let Some(refused) = refusal(&answer) {
            return Ok(refused);
        }
        ensure_success(&answer)?;
        Ok(TagOutcome::Done(answered_tag(&answer.body, tag_id)))
    }

    fn tag_url(&self, team_thread: &str, tag_id: &str) -> String {
        format!(
            "{}/teams/{}/tags/{}",
            self.api_url,
            encode(team_thread),
            encode(tag_id)
        )
    }

    async fn tag_pages(&self, url: String) -> Result<Vec<Value>> {
        let mut pages = Vec::new();
        let mut continuation: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let mut request = Request::get(url.clone());
            if let Some(token) = continuation {
                request.headers.push(("x-ms-continuation".into(), token));
            }
            let answer = self.transport.send(request).await?;
            ensure_success(&answer)?;
            continuation = answer.body["continuationToken"]
                .as_str()
                .filter(|token| !token.is_empty())
                .map(str::to_owned);
            pages.push(answer.body);
            if continuation.is_none() {
                return Ok(pages);
            }
        }
        Err(Error::UnexpectedAnswer("too many team tag pages".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use session::ApiResponse;
    use std::cell::Cell;

    struct Pages(Cell<usize>);

    impl CsaTransport for Pages {
        async fn send(&self, request: Request) -> Result<ApiResponse> {
            assert_eq!(
                request.url,
                "https://teams.cloud.microsoft/api/csa/emea/api/v1/teams/19%3Ateam%40thread.tacv2/tagCards?tagType=team"
            );
            let body = if self.0.replace(1) == 0 {
                assert!(request.headers.is_empty());
                json!({"tagCards":[{"tagId":"unused","tagName":"Empty","memberCount":0}], "continuationToken":"next"})
            } else {
                assert_eq!(
                    request.headers,
                    vec![("x-ms-continuation".into(), "next".into())]
                );
                json!({"tagCards":[{"tagId":"short","tagName":"Design","memberCount":3}], "continuationToken":""})
            };
            Ok(ApiResponse {
                status: 200,
                body,
                retry_after: None,
            })
        }
    }

    #[tokio::test]
    async fn reads_team_tag_cards_across_pages_and_skips_empty_groups() {
        let client = Pins::with_transport(Pages(Cell::new(0)), "emea");
        let tags = client.tag_cards("19:team@thread.tacv2").await.unwrap();
        assert_eq!(
            tags,
            [TagCard {
                tag_id: "short".into(),
                tag_name: "Design".into(),
                member_count: Some(3)
            }]
        );
    }

    struct Answer(u16, Value);

    impl CsaTransport for Answer {
        async fn send(&self, _: Request) -> Result<ApiResponse> {
            Ok(ApiResponse {
                status: self.0,
                body: self.1.clone(),
                retry_after: None,
            })
        }
    }

    fn policy(value: Value) -> TagPolicy {
        serde_json::from_value(value).unwrap()
    }

    #[tokio::test]
    async fn reads_the_tags_with_their_version_and_who_may_change_them() {
        let body = json!({
            "tagCards": [
                {"tagId": "design", "tagName": "Design", "memberCount": 2, "version": 7, "memberIds": []},
                {"tagId": "", "tagName": "Broken"},
            ],
            "teamTagSettings": {"onlyOwnersCanUpdate": false, "disallowedSources": [], "version": 1},
            "continuationToken": null,
        });
        let team = Pins::with_transport(Answer(200, body), "emea")
            .team_tags("19:team@thread.tacv2")
            .await
            .unwrap();
        assert_eq!(team.tags.len(), 1);
        assert_eq!(team.tags[0].version, Some(7));

        let members = policy(json!({"tagPermissions": "teamOwnersAndMembers"}));
        let owners = policy(json!({"tagPermissions": "teamOwners"}));
        let team_decides =
            policy(json!({"tagPermissions": "teamOwners", "ownersCanOverwriteTagSettings": true}));
        let off = policy(json!({"tagPermissions": "disabled"}));
        assert!(members.may_manage(false, &team));
        assert!(!owners.may_manage(false, &team));
        assert!(owners.may_manage(true, &team));
        assert!(team_decides.may_manage(false, &team));
        assert!(!team_decides.may_manage(false, &TeamTags::default()));
        assert!(!off.may_manage(true, &team) && !off.enabled());
    }

    #[tokio::test]
    async fn reads_who_is_in_a_tag() {
        let body = json!({"members": [
            {"memberId": "8:orgid:ann", "displayName": "Ann"},
            {"memberId": "8:orgid:bert"},
            {"memberId": "28:bot"},
        ]});
        let members = Pins::with_transport(Answer(200, body), "emea")
            .tag_members("19:team@thread.tacv2", "design")
            .await
            .unwrap();
        let ids: Vec<&str> = members
            .iter()
            .map(|member| member.user_id.as_str())
            .collect();
        assert_eq!(ids, ["ann", "bert"]);
        assert_eq!(members[0].name.as_deref(), Some("Ann"));
    }

    #[tokio::test]
    async fn a_change_says_what_the_tag_is_now_or_why_it_was_refused() {
        let change = TagChange::RemovePeople {
            tag_id: "design".into(),
            people: vec!["ann".into()],
        };
        let changed = |status, body| {
            let pins = Pins::with_transport(Answer(status, body), "emea");
            let change = change.clone();
            async move { pins.change_tag("19:team@thread.tacv2", &change).await }
        };
        let people = json!([{"memberId": "8:orgid:ann", "tags": [
            {"tagId": "other", "tagName": "Other", "version": 1},
            {"tagId": "design", "tagName": "Design", "memberCount": 3, "version": 8},
        ]}]);
        let TagOutcome::Done(Some(tag)) = changed(200, people).await.unwrap() else {
            panic!("no tag");
        };
        assert_eq!((tag.member_count, tag.version), (Some(3), Some(8)));
        assert_eq!(
            changed(200, json!([])).await.unwrap(),
            TagOutcome::Done(None)
        );
        for (text, outcome) in [
            ("The tag already exists", TagOutcome::NameTaken),
            ("Only team owners can manage tags", TagOutcome::NotAllowed),
            (
                "You have exceeded the max number of: '100' tags for team :'x'",
                TagOutcome::LimitReached,
            ),
            (
                "Your version of the tag does not match the current version. Your version: 1",
                TagOutcome::Outdated,
            ),
        ] {
            let answer = changed(400, json!({"message": text})).await.unwrap();
            assert_eq!(answer, outcome, "{text}");
        }
        assert!(changed(400, json!("something else")).await.is_err());
        assert!(changed(500, json!("The tag already exists")).await.is_err());
    }
}
