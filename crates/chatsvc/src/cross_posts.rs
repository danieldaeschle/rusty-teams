use std::collections::BTreeMap;

use chrono::{SecondsFormat, Utc};
use serde_json::{Value, json};
use session::{Method, Request, Session};

use crate::messages::{EditedMessage, encode, ensure_success, message_body};
use crate::pins::{CsaTransport, DEFAULT_REGION, SessionTransport};
use crate::{Error, Result};

/// As many channels as Teams lets one post go to, its own included.
pub const MAX_CHANNELS: usize = 50;

/// One post for several channels.
pub struct NewCrossPost<'a> {
    pub client_message_id: &'a str,
    /// Where it is written.
    pub channel_id: &'a str,
    pub other_channels: &'a [String],
    pub html: &'a str,
    /// `8:orgid:…` of the author.
    pub author: &'a str,
    pub display_name: &'a str,
    pub properties: &'a Value,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CrossPost {
    pub id: String,
    /// Of the post in the channel where it was written.
    pub message_id: String,
    pub failed: FailedChannels,
}

/// The channels a change did not reach.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FailedChannels {
    pub channel_ids: Vec<String>,
    /// Teams would take a second try.
    pub can_retry: bool,
}

impl FailedChannels {
    fn from_answer(answer: &Value) -> Self {
        let failed: BTreeMap<String, Value> =
            serde_json::from_value(answer["failedChannelIds"].clone()).unwrap_or_default();
        FailedChannels {
            can_retry: (failed.values())
                .any(|status| matches!(status.as_u64(), Some(408 | 409 | 412 | 429 | 500))),
            channel_ids: failed.into_keys().collect(),
        }
    }
}

pub struct CrossPosts<T = SessionTransport> {
    transport: T,
}

impl CrossPosts {
    pub fn new(session: &Session) -> Self {
        CrossPosts::with_transport(SessionTransport::new(session))
    }
}

impl<T: CsaTransport> CrossPosts<T> {
    pub fn with_transport(transport: T) -> Self {
        CrossPosts { transport }
    }

    pub async fn create(&self, post: &NewCrossPost<'_>) -> Result<CrossPost> {
        let mut create = request(Method::Post, "");
        let message = message(post);
        create.body = Some(json!({
            "amsStorageLocations": storage_locations(&message),
            "message": message,
            "parentChannelId": post.channel_id,
            "channelIds": post.other_channels,
        }));
        let answer = self.transport.send(create).await?;
        ensure_success(&answer)?;
        let text = |name: &str| {
            crate::json_id::id_text(&answer.body[name])
                .ok_or_else(|| Error::UnexpectedAnswer(format!("the new cross-post has no {name}")))
        };
        Ok(CrossPost {
            id: text("crossPostId")?,
            message_id: text("parentMessageId")?,
            failed: FailedChannels::from_answer(&answer.body),
        })
    }

    /// Changes the post in all `channels`, the one it was written in included.
    pub async fn edit(
        &self,
        id: &str,
        channel_id: &str,
        channels: &[String],
        edited: &EditedMessage,
    ) -> Result<FailedChannels> {
        let current = &edited.current;
        let mut message = edited.body.clone();
        for name in ["imdisplayname", "clientmessageid", "composetime"] {
            message[name] = current[name].clone();
        }
        message["originalarrivaltime"] = current["originalarrivaltime"].clone();
        let author = current["from"].as_str().unwrap_or_default();
        let author = author.rsplit('/').next().unwrap_or_default();
        complete(&mut message, channel_id, author);
        let locations = storage_locations(&message);
        let has_media = locations.as_object().is_some_and(|found| !found.is_empty());
        let mut edit = request(Method::Put, &format!("/{}", encode(id)));
        edit.body = Some(json!({
            "amsStorageLocations": locations,
            "isAmsResourcesUpdated": has_media,
            "messageId": message["id"],
            "message": message,
            "originatingChannelId": channel_id,
            "channelIds": channels,
        }));
        self.reached(edit).await
    }

    /// Sends the post again to the channels it did not reach.
    pub async fn retry(&self, id: &str) -> Result<FailedChannels> {
        self.reached(request(Method::Post, &format!("/{}", encode(id))))
            .await
    }

    pub async fn delete_everywhere(&self, id: &str) -> Result<FailedChannels> {
        self.reached(request(Method::Delete, &format!("/{}", encode(id))))
            .await
    }

    /// `user_id` is the one of the author.
    pub async fn delete_in(&self, id: &str, channel_id: &str, user_id: &str) -> Result<()> {
        let path = format!(
            "/{}/channels/{}?senderObjectId={}",
            encode(id),
            encode(channel_id),
            encode(user_id)
        );
        let answer = (self.transport)
            .send(request(Method::Delete, &path))
            .await?;
        ensure_success(&answer)
    }

    async fn reached(&self, request: Request) -> Result<FailedChannels> {
        let answer = self.transport.send(request).await?;
        ensure_success(&answer)?;
        Ok(FailedChannels::from_answer(&answer.body))
    }

    /// Every channel the post is in.
    pub async fn channels(&self, id: &str) -> Result<Vec<String>> {
        let answer = (self.transport)
            .send(request(Method::Get, &format!("/{}", encode(id))))
            .await?;
        ensure_success(&answer)?;
        serde_json::from_value(answer.body["successfulChannelIds"].clone())
            .map_err(|_| Error::UnexpectedAnswer("a cross-post without its channels".into()))
    }
}

fn request(method: Method, path: &str) -> Request {
    let mut request = Request::get(format!(
        "https://teams.cloud.microsoft/api/csa/{DEFAULT_REGION}/api/v1/teams/users/me/crossposts{path}"
    ));
    request.method = method;
    request
}

fn message(post: &NewCrossPost<'_>) -> Value {
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true);
    let mut message = message_body(
        post.client_message_id,
        post.html,
        post.display_name,
        post.properties,
        Some("-1"),
    );
    complete(&mut message, post.channel_id, post.author);
    message["composetime"] = json!(now);
    message["originalarrivaltime"] = json!(now);
    message
}

/// What the service wants besides the body of a usual message.
fn complete(message: &mut Value, channel_id: &str, author: &str) {
    let locations = storage_locations(message);
    let media: Vec<&String> = (locations.as_object().into_iter())
        .flat_map(|locations| locations.keys())
        .collect();
    message["amsreferences"] = json!(media);
    message["type"] = json!("Message");
    message["callId"] = json!("");
    message["state"] = json!(0);
    message["conversationid"] = json!(channel_id);
    message["conversationLink"] = json!(format!("blah/{channel_id}"));
    message["from"] = json!(author);
    message["fromUserId"] = json!(author);
    message["version"] = json!("0");
}

/// The pictures and clips in the text. The other channels get copies of them.
fn media_objects(html: &str) -> Vec<String> {
    let mut found = Vec::new();
    for part in html.split("/v1/objects/").skip(1) {
        let id = part.split(['/', '"', '?']).next().unwrap_or_default();
        if !id.is_empty() && !found.iter().any(|known| known == id) {
            found.push(id.to_owned());
        }
    }
    found
}

/// Where each media object of the message is used. The service copies them for the other channels.
fn storage_locations(message: &Value) -> Value {
    const IN_TEXT: u8 = 0;
    const IN_CARD: u8 = 1;
    let text = media_objects(message["content"].as_str().unwrap_or_default());
    let mut locations: BTreeMap<String, u8> = (media_objects(cards(message)).into_iter())
        .map(|object| (object, IN_CARD))
        .collect();
    locations.extend(text.into_iter().map(|object| (object, IN_TEXT)));
    json!(locations)
}

fn cards(message: &Value) -> &str {
    message["properties"]["cards"].as_str().unwrap_or_default()
}
