use serde_json::Value;
use session::{Request, Session};
use uuid::Uuid;

use crate::messages::ensure_success;
use crate::pins::{CsaTransport, DEFAULT_REGION, SessionTransport};
use crate::{CLIENT_VERSION, Error, Result, custom_emoji};

/// Without a continuation token Teams returns the whole organization catalog.
pub async fn reaction_keys(session: &Session) -> Result<Vec<String>> {
    let mut request = Request::get(format!(
        "https://teams.cloud.microsoft/api/csa/{DEFAULT_REGION}/api/v1/customemoji/metadata"
    ));
    request.headers = vec![
        ("x-ms-request-id".into(), Uuid::new_v4().to_string()),
        ("x-ms-client-type".into(), "web".into()),
        ("x-ms-client-version".into(), CLIENT_VERSION.into()),
    ];
    let answer = SessionTransport::new(session).send(request).await?;
    if answer.status == 403 {
        return Ok(Vec::new());
    }
    ensure_success(&answer)?;
    parse_keys(&answer.body)
}

fn parse_keys(body: &Value) -> Result<Vec<String>> {
    let categories = body["categories"]
        .as_array()
        .ok_or_else(|| Error::UnexpectedAnswer("missing custom emoji categories".into()))?;
    let mut keys = Vec::new();
    for emoji in categories
        .iter()
        .filter_map(|category| category["emoticons"].as_array())
        .flatten()
    {
        let Some(key) = emoji["id"].as_str() else {
            continue;
        };
        if emoji["isDeleted"] != true && custom_emoji(key).is_some() {
            keys.push(key.to_owned());
        }
    }
    keys.sort_unstable();
    keys.dedup();
    Ok(keys)
}

#[cfg(test)]
mod tests {
    use super::parse_keys;
    use serde_json::json;

    #[test]
    fn catalog_keeps_sendable_reaction_keys_and_excludes_deleted_emoji() {
        let body = json!({
            "categories": [{"emoticons": [
                {"id": "team-party;0-demo-1", "documentId": "0-demo-1", "shortcuts": ["team-party"]},
                {"id": "team-party;0-demo-1"},
                {"id": "retired;0-demo-2", "isDeleted": true},
                {"id": "like"}, {"id": "bad;../path"}
            ]}],
            "continuationToken": "for-the-next-sync"
        });
        let keys = parse_keys(&body).unwrap();
        assert_eq!(keys, ["team-party;0-demo-1"]);
        assert_eq!(
            crate::reaction_key(&keys[0]).as_deref(),
            Some(keys[0].as_str())
        );
        assert_eq!(crate::reaction_keys(&keys[0]), keys);
    }
}
