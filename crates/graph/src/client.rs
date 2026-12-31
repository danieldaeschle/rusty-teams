use chrono::{DateTime, Utc};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use session::{ApiResponse, GRAPH, Method, Request, Scope, Session};

use crate::error::{Error, Result};
use crate::models::{Channel, IncomingChannel, Message, Tag, Team, User};
use crate::page::Page;
use crate::urls;

pub const MESSAGE_PAGE_SIZE: usize = 50;
pub const BATCH_SIZE: usize = 20;
const PEOPLE_PAGE_SIZE: usize = 10;

pub struct Graph {
    session: Session,
    home_drive: Option<Session>,
    media_session: Session,
}

impl Graph {
    pub fn new(session: Session) -> Self {
        Graph {
            media_session: session.with_independent_page_queue(),
            session,
            home_drive: None,
        }
    }

    /// Chat files go to the OneDrive of `home`, the account's home tenant.
    /// For a guest org, where the account has no OneDrive.
    pub fn with_home_drive(mut self, home: Session) -> Self {
        self.home_drive = Some(home);
        self
    }

    pub fn session(&self) -> &Session {
        &self.session
    }

    /// The session that owns the file. A home-drive file with no home session is an error:
    /// falling back to the guest session would delete or share it in the wrong tenant.
    pub(crate) fn drive_session(&self, home: bool) -> Result<&Session> {
        if !home {
            return Ok(&self.session);
        }
        self.home_drive.as_ref().ok_or_else(|| {
            Error::Upload(
                "the file is in the home drive, but this session has no home tenant".into(),
            )
        })
    }

    pub(crate) fn has_home_drive(&self) -> bool {
        self.home_drive.is_some()
    }

    /// Incoming chat images can load while the Teams page is busy syncing conversations.
    pub fn media_session(&self) -> &Session {
        &self.media_session
    }

    pub async fn me(&self) -> Result<User> {
        let body = self
            .get(&urls::me(), &Scope::graph("User.ReadBasic.All"))
            .await?;
        Ok(serde_json::from_value(body)?)
    }

    pub async fn joined_teams(&self) -> Result<Vec<Team>> {
        self.get_all(&urls::joined_teams(), Scope::graph("Team.ReadBasic.All"))
            .await
    }

    pub async fn associated_teams(&self) -> Result<Vec<Team>> {
        self.get_all(
            &urls::associated_teams(),
            Scope::graph("Team.ReadBasic.All"),
        )
        .await
    }

    pub async fn team_visibility(&self, team_id: &str) -> Result<Option<String>> {
        let body = self
            .get(
                &urls::team_visibility(team_id),
                &Scope::graph("Team.ReadBasic.All"),
            )
            .await?;
        Ok(body["visibility"].as_str().map(str::to_owned))
    }

    pub async fn team_tags(&self, team_id: &str) -> Result<Vec<Tag>> {
        self.get_all(&urls::team_tags(team_id), Scope::graph("TeamworkTag.Read"))
            .await
    }

    pub async fn channels(&self, team_id: &str) -> Result<Vec<Channel>> {
        self.get_all(
            &urls::channels(team_id),
            Scope::graph("Channel.ReadBasic.All"),
        )
        .await
    }

    pub async fn channel_description(&self, team_id: &str, channel_id: &str) -> Result<String> {
        let body = self
            .get(
                &urls::channel_description(team_id, channel_id),
                &Scope::graph("Channel.ReadBasic.All"),
            )
            .await?;
        Ok(body
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned())
    }

    pub async fn channel_details(&self, team_id: &str, channel_id: &str) -> Result<ChannelDetails> {
        let body = self
            .get(
                &urls::channel(team_id, channel_id),
                &Scope::graph("ChannelSettings.Read.All"),
            )
            .await?;
        Ok(serde_json::from_value(body)?)
    }

    pub async fn update_channel_moderation(
        &self,
        team_id: &str,
        channel_id: &str,
        settings: &ChannelModerationSettings,
    ) -> Result<()> {
        let url = urls::channel(team_id, channel_id);
        let body = json!({ "moderationSettings": settings });
        self.session
            .send(
                Request::with_body(Method::Patch, url, body),
                &Scope::graph("ChannelSettings.ReadWrite.All"),
            )
            .await?;
        Ok(())
    }

    pub async fn channels_for_teams(
        &self,
        team_ids: &[String],
    ) -> Result<Vec<Result<Vec<Channel>>>> {
        self.list_for_teams(team_ids, urls::channels).await
    }

    pub async fn incoming_channels_for_teams(
        &self,
        team_ids: &[String],
    ) -> Result<Vec<Result<Vec<IncomingChannel>>>> {
        self.list_for_teams(team_ids, urls::incoming_channels).await
    }

    async fn list_for_teams<T: DeserializeOwned>(
        &self,
        team_ids: &[String],
        url: fn(&str) -> String,
    ) -> Result<Vec<Result<Vec<T>>>> {
        let scope = Scope::graph("Channel.ReadBasic.All");
        let mut listings = Vec::with_capacity(team_ids.len());
        for chunk in team_ids.chunks(BATCH_SIZE) {
            let requests: Vec<Request> = chunk
                .iter()
                .map(|team_id| Request::get(url(team_id)))
                .collect();
            let answers = self.session.batch(&requests, &scope).await?;
            for (request, answer) in requests.iter().zip(answers) {
                listings.push(self.collect_pages(&request.url, answer, &scope).await);
            }
        }
        Ok(listings)
    }

    pub async fn channel_message(
        &self,
        team_id: &str,
        channel_id: &str,
        message_id: &str,
    ) -> Result<Message> {
        let url = urls::channel_message(team_id, channel_id, message_id);
        let body = self
            .get(&url, &Scope::graph("ChannelMessage.Read.All"))
            .await?;
        Ok(serde_json::from_value(body)?)
    }

    pub async fn channel_reply(
        &self,
        team_id: &str,
        channel_id: &str,
        message_id: &str,
        reply_id: &str,
    ) -> Result<Message> {
        let url = urls::channel_reply(team_id, channel_id, message_id, reply_id);
        let body = self
            .get(&url, &Scope::graph("ChannelMessage.Read.All"))
            .await?;
        Ok(serde_json::from_value(body)?)
    }

    pub async fn channel_replies(
        &self,
        team_id: &str,
        channel_id: &str,
        root_ids: &[String],
    ) -> Result<Vec<Result<Vec<Message>>>> {
        let scope = Scope::graph("ChannelMessage.Read.All");
        let mut listings = Vec::with_capacity(root_ids.len());
        for chunk in root_ids.chunks(BATCH_SIZE) {
            let requests: Vec<Request> = chunk
                .iter()
                .map(|root_id| {
                    Request::get(urls::channel_replies(
                        team_id,
                        channel_id,
                        root_id,
                        MESSAGE_PAGE_SIZE,
                    ))
                })
                .collect();
            let answers = self.session.batch(&requests, &scope).await?;
            for (request, answer) in requests.iter().zip(answers) {
                listings.push(self.collect_pages(&request.url, answer, &scope).await);
            }
        }
        Ok(listings)
    }

    pub async fn channel_delta(
        &self,
        team_id: &str,
        channel_id: &str,
        modified_after: Option<DateTime<Utc>>,
    ) -> Result<Page<Message>> {
        let url = urls::channel_delta(team_id, channel_id, modified_after);
        self.get_page(&url, Scope::graph("ChannelMessage.Read.All"))
            .await
    }

    pub async fn search_people(&self, query: &str) -> Result<Vec<User>> {
        let scope = Scope::graph("User.ReadBasic.All");
        let query = query.trim();
        if query.contains('@') {
            return Ok(self
                .get_page::<User>(&urls::user_by_address(query), scope)
                .await?
                .items);
        }
        match self.search_users(query, true, &scope).await {
            Ok(users) => Ok(users),
            Err(_) => self.search_users(query, false, &scope).await,
        }
    }

    async fn search_users(
        &self,
        query: &str,
        with_alias: bool,
        scope: &Scope,
    ) -> Result<Vec<User>> {
        let mut request = Request::get(urls::people_search(query, PEOPLE_PAGE_SIZE, with_alias));
        request
            .headers
            .push(("ConsistencyLevel".to_owned(), "eventual".to_owned()));
        let answer = self
            .session
            .batch(std::slice::from_ref(&request), scope)
            .await?
            .remove(0);
        if !answer.is_success() {
            return Err(session::Error::api(answer.status, &request.url, answer.body).into());
        }
        Ok(Page::<User>::parse(answer.body, scope.clone())?.items)
    }

    pub async fn channel_messages(
        &self,
        team_id: &str,
        channel_id: &str,
        top: usize,
    ) -> Result<Page<Message>> {
        let url = urls::channel_messages(team_id, channel_id, top.clamp(1, MESSAGE_PAGE_SIZE));
        self.get_page(&url, Scope::graph("ChannelMessage.Read.All"))
            .await
    }

    pub async fn channel_messages_at(&self, next_link: &str) -> Result<Page<Message>> {
        self.get_page(next_link, Scope::graph("ChannelMessage.Read.All"))
            .await
    }

    pub async fn channel_delta_at(&self, link: &str) -> Result<Page<Message>> {
        self.get_page(link, Scope::graph("ChannelMessage.Read.All"))
            .await
    }

    pub async fn next_page<T: DeserializeOwned>(&self, page: &Page<T>) -> Result<Option<Page<T>>> {
        let Some(link) = page.next_link.as_deref() else {
            return Ok(None);
        };
        Ok(Some(self.get_page(link, page.scope.clone()).await?))
    }

    pub(crate) async fn get(&self, url: &str, scope: &Scope) -> Result<Value> {
        ensure_graph_url(url)?;
        Ok(self
            .session
            .request(Method::Get, url, scope, None)
            .await?
            .body)
    }

    async fn get_page<T: DeserializeOwned>(&self, url: &str, scope: Scope) -> Result<Page<T>> {
        let body = self.get(url, &scope).await?;
        Page::parse(body, scope)
    }

    async fn collect_pages<T: DeserializeOwned>(
        &self,
        url: &str,
        answer: ApiResponse,
        scope: &Scope,
    ) -> Result<Vec<T>> {
        if !answer.is_success() {
            return Err(session::Error::api(answer.status, url, answer.body).into());
        }
        let mut page: Page<T> = Page::parse(answer.body, scope.clone())?;
        let mut items = std::mem::take(&mut page.items);
        while let Some(mut next) = self.next_page(&page).await? {
            items.append(&mut std::mem::take(&mut next.items));
            page = next;
        }
        Ok(items)
    }

    pub(crate) async fn get_all<T: DeserializeOwned>(
        &self,
        url: &str,
        scope: Scope,
    ) -> Result<Vec<T>> {
        let mut page: Page<T> = self.get_page(url, scope).await?;
        let mut items = std::mem::take(&mut page.items);
        while let Some(mut next) = self.next_page(&page).await? {
            items.append(&mut std::mem::take(&mut next.items));
            page = next;
        }
        Ok(items)
    }
}

pub(crate) fn ensure_graph_url(url: &str) -> Result<()> {
    match url.strip_prefix(GRAPH) {
        Some(rest) if rest.starts_with('/') => Ok(()),
        _ => Err(Error::ForeignNextLink),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum UserNewMessageRestriction {
    #[default]
    Everyone,
    EveryoneExceptGuests,
    Moderators,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ReplyRestriction {
    #[default]
    Everyone,
    AuthorAndModerators,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelModerationSettings {
    #[serde(default)]
    pub user_new_message_restriction: UserNewMessageRestriction,
    #[serde(default)]
    pub reply_restriction: ReplyRestriction,
    #[serde(default = "default_true")]
    pub allow_new_message_from_bots: bool,
    #[serde(default = "default_true")]
    pub allow_new_message_from_connectors: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChannelDetails {
    pub id: String,
    #[serde(default)]
    pub display_name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub membership_type: Option<String>,
    #[serde(default)]
    pub moderation_settings: Option<ChannelModerationSettings>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_graph_urls_only() {
        assert!(ensure_graph_url("https://graph.microsoft.com/v1.0/me/chats?$skiptoken=x").is_ok());
        assert!(ensure_graph_url("https://graph.microsoft.com.evil.example/v1.0/me").is_err());
        assert!(ensure_graph_url("https://example.com/v1.0/me").is_err());
    }

    #[test]
    fn channel_details_and_moderation_round_trip() {
        let raw = json!({
            "id": "19:abc@thread.tacv2",
            "displayName": "Design",
            "description": "Design reviews",
            "membershipType": "standard",
            "moderationSettings": {
                "userNewMessageRestriction": "moderators",
                "replyRestriction": "authorAndModerators",
                "allowNewMessageFromBots": false,
                "allowNewMessageFromConnectors": true
            }
        });
        let details: ChannelDetails = serde_json::from_value(raw).unwrap();
        assert_eq!(details.display_name, "Design");
        let moderation = details.moderation_settings.unwrap();
        assert_eq!(
            moderation.user_new_message_restriction,
            UserNewMessageRestriction::Moderators
        );
        assert_eq!(
            moderation.reply_restriction,
            ReplyRestriction::AuthorAndModerators
        );
        assert!(!moderation.allow_new_message_from_bots);
        assert!(moderation.allow_new_message_from_connectors);
    }
}
