use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use session::{Method, Request, Session};
use uuid::Uuid;

use crate::messages::ensure_success;
use crate::pins::{CsaTransport, DEFAULT_REGION, SessionTransport};
use crate::{CLIENT_VERSION, Error, Result, custom_emoji};

/// An emoji somebody added for the organization.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrgEmoji {
    /// `name;object id`, as in reactions.
    pub key: String,
    /// The user id.
    pub creator: Option<String>,
    pub created_at: Option<DateTime<Utc>>,
}

/// What came of adding an emoji.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmojiCreation {
    Added(OrgEmoji),
    NameTaken,
    /// The organization has as many as Teams allows.
    Full,
}

pub struct CustomEmojis<T = SessionTransport> {
    transport: T,
}

impl CustomEmojis {
    pub fn new(session: &Session) -> Self {
        CustomEmojis::with_transport(SessionTransport::new(session))
    }
}

impl<T: CsaTransport> CustomEmojis<T> {
    pub fn with_transport(transport: T) -> Self {
        CustomEmojis { transport }
    }

    /// Without a continuation token Teams returns the whole organization catalog.
    pub async fn catalog(&self) -> Result<Vec<OrgEmoji>> {
        let answer = self.transport.send(request(Method::Get, "")).await?;
        if answer.status == 403 {
            return Ok(Vec::new());
        }
        ensure_success(&answer)?;
        parse_catalog(&answer.body)
    }

    /// Gives the uploaded picture `object_id` a name.
    pub async fn create(&self, name: &str, object_id: &str) -> Result<EmojiCreation> {
        let mut create = request(Method::Post, "");
        create.body = Some(json!({"shortcuts": [name], "documentId": object_id}));
        let answer = self.transport.send(create).await?;
        if answer.status == 409 {
            return Ok(EmojiCreation::NameTaken);
        }
        let title = answer.body["title"].as_str().unwrap_or_default();
        if answer.status == 400 && title.contains("Max number of emojis") {
            return Ok(EmojiCreation::Full);
        }
        ensure_success(&answer)?;
        parse_emoji(&answer.body)
            .map(EmojiCreation::Added)
            .ok_or_else(|| Error::UnexpectedAnswer("the new emoji has no id".into()))
    }

    pub async fn delete(&self, key: &str) -> Result<()> {
        if custom_emoji(key).is_none() {
            return Err(Error::UnexpectedAnswer("not a custom emoji".into()));
        }
        let delete = request(Method::Delete, &format!("/{key}"));
        ensure_success(&self.transport.send(delete).await?)
    }
}

fn request(method: Method, path: &str) -> Request {
    let mut request = Request::get(format!(
        "https://teams.cloud.microsoft/api/csa/{DEFAULT_REGION}/api/v1/customemoji/metadata{path}"
    ));
    request.method = method;
    request.headers = vec![
        ("x-ms-request-id".into(), Uuid::new_v4().to_string()),
        ("x-ms-client-type".into(), "web".into()),
        ("x-ms-client-version".into(), CLIENT_VERSION.into()),
    ];
    request
}

fn parse_catalog(body: &Value) -> Result<Vec<OrgEmoji>> {
    let categories = body["categories"]
        .as_array()
        .ok_or_else(|| Error::UnexpectedAnswer("missing custom emoji categories".into()))?;
    let mut emojis: Vec<OrgEmoji> = categories
        .iter()
        .filter_map(|category| category["emoticons"].as_array())
        .flatten()
        .filter(|emoji| emoji["isDeleted"] != true)
        .filter_map(parse_emoji)
        .collect();
    emojis.sort_by(|one, other| one.key.cmp(&other.key));
    emojis.dedup_by(|one, other| one.key == other.key);
    Ok(emojis)
}

fn parse_emoji(emoji: &Value) -> Option<OrgEmoji> {
    let key = emoji["id"].as_str()?;
    custom_emoji(key)?;
    let creator = emoji["creator"].as_str().filter(|id| !id.is_empty());
    let created_on = &emoji["createdOn"];
    Some(OrgEmoji {
        key: key.to_owned(),
        creator: creator.map(|id| id.trim_start_matches("8:orgid:").to_owned()),
        created_at: match created_on.as_str() {
            Some(text) => text.parse().ok(),
            None => (created_on.as_i64()).and_then(DateTime::from_timestamp_millis),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::parse_catalog;
    use serde_json::json;

    #[test]
    fn catalog_keeps_sendable_reaction_keys_and_excludes_deleted_emoji() {
        let body = json!({
            "categories": [{"emoticons": [
                {"id": "team-party;0-demo-1", "documentId": "0-demo-1", "shortcuts": ["team-party"],
                    "creator": "8:orgid:ada", "createdOn": "2026-12-01T08:00:00Z"},
                {"id": "team-party;0-demo-1"},
                {"id": "retired;0-demo-2", "isDeleted": true},
                {"id": "like"}, {"id": "bad;../path"}
            ]}],
            "continuationToken": "for-the-next-sync"
        });
        let emojis = parse_catalog(&body).unwrap();
        assert_eq!(emojis[0].creator.as_deref(), Some("ada"));
        assert!(emojis[0].created_at.is_some());
        let keys: Vec<_> = emojis.into_iter().map(|emoji| emoji.key).collect();
        assert_eq!(keys, ["team-party;0-demo-1"]);
        assert_eq!(
            crate::reaction_key(&keys[0]).as_deref(),
            Some(keys[0].as_str())
        );
        assert_eq!(crate::reaction_keys(&keys[0]), keys);
    }
}
