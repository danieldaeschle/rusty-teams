//! The people whose messages come through "Do not disturb" (Teams: Settings > Privacy > Manage
//! priority access).
use serde_json::Value;
use session::{Method, Session};

use crate::cards::spaces_scope;
use crate::endpoints;
use crate::error::{Error, Result};

/// The MRIs of the priority contacts.
pub async fn list_priority_contacts(session: &Session) -> Result<Vec<String>> {
    let endpoints = endpoints::resolve(session).await;
    let url = format!(
        "{}/beta/userSettings/breakthroughlist",
        endpoints.middle_tier
    );
    let answer = session
        .request(Method::Get, &url, &spaces_scope(), None)
        .await?;
    parse_priority_contacts(&answer.body)
        .ok_or_else(|| Error::UnexpectedAnswer(format!("{url}: no list of priority contacts")))
}

/// Without any priority contact the answer has no `value`.
fn parse_priority_contacts(body: &Value) -> Option<Vec<String>> {
    match &body.as_object()?.get("value") {
        None | Some(Value::Null) => Some(Vec::new()),
        Some(value) => Some(
            value
                .as_array()?
                .iter()
                .filter_map(|mri| mri.as_str().map(str::to_owned))
                .collect(),
        ),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn the_priority_contacts_are_a_list_of_mris() {
        assert_eq!(
            parse_priority_contacts(&json!({"value": ["8:orgid:ann", "8:orgid:ben"]})),
            Some(vec!["8:orgid:ann".to_owned(), "8:orgid:ben".to_owned()])
        );
        assert_eq!(parse_priority_contacts(&json!({})), Some(Vec::new()));
        assert_eq!(parse_priority_contacts(&json!({"value": "x"})), None);
        assert_eq!(parse_priority_contacts(&json!("sign in")), None);
    }
}
