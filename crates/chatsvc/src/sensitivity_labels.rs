//! The organization's sensitivity labels for meetings, as Teams web reads them.
use serde_json::Value;
use session::{Method, Session};
use uuid::Uuid;

use crate::cards::spaces_scope;
use crate::endpoints;
use crate::error::{Error, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SensitivityLabel {
    pub id: Uuid,
    pub name: String,
    pub parent: Option<String>,
}

/// All labels, also those the user may not choose: an invitation can carry them.
pub async fn list_sensitivity_labels(session: &Session) -> Result<Vec<SensitivityLabel>> {
    let endpoints = endpoints::resolve(session).await;
    let url = format!(
        "{}/beta/users/sensitivityLabels?includeUnscopedLabels=true&applicableTo=teamwork&includeAllLabels=true",
        endpoints.middle_tier
    );
    let answer = session
        .request(Method::Get, &url, &spaces_scope(), None)
        .await?;
    parse_sensitivity_labels(&answer.body)
        .ok_or_else(|| Error::UnexpectedAnswer(format!("{url}: no list of sensitivity labels")))
}

/// `None` also for the empty id, which stands for "no label".
pub fn sensitivity_label_id(value: &Value) -> Option<Uuid> {
    Uuid::parse_str(value.as_str()?)
        .ok()
        .filter(|id| !id.is_nil())
}

fn parse_sensitivity_labels(body: &Value) -> Option<Vec<SensitivityLabel>> {
    let mut labels = Vec::new();
    for entry in body.as_array().or_else(|| body["value"].as_array())? {
        let Some(label) = parse_label(entry, None) else {
            continue;
        };
        let parent = label.name.clone();
        labels.push(label);
        labels.extend(
            entry["subLabels"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|child| parse_label(child, Some(&parent))),
        );
    }
    Some(labels)
}

fn parse_label(entry: &Value, parent: Option<&str>) -> Option<SensitivityLabel> {
    let name = ["displayName", "name"]
        .into_iter()
        .filter_map(|key| entry[key].as_str())
        .find(|name| !name.is_empty())?;
    Some(SensitivityLabel {
        id: sensitivity_label_id(&entry["id"])?,
        name: name.to_owned(),
        parent: parent.map(str::to_owned),
    })
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const INTERNAL: &str = "11111111-2222-3333-4444-555555555555";
    const STAFF: &str = "66666666-7777-8888-9999-aaaaaaaaaaaa";

    #[test]
    fn labels_come_with_the_group_they_are_in() {
        let list = json!([
            {"id": INTERNAL, "name": "internal", "displayName": "Internal", "subLabels": [
                {"id": STAFF, "name": "Staff only", "displayName": null},
            ]},
            {"id": "no id", "name": "Broken"},
        ]);
        let expected = vec![
            SensitivityLabel {
                id: Uuid::parse_str(INTERNAL).unwrap(),
                name: "Internal".into(),
                parent: None,
            },
            SensitivityLabel {
                id: Uuid::parse_str(STAFF).unwrap(),
                name: "Staff only".into(),
                parent: Some("Internal".into()),
            },
        ];
        assert_eq!(parse_sensitivity_labels(&list), Some(expected.clone()));
        assert_eq!(
            parse_sensitivity_labels(&json!({ "value": list })),
            Some(expected)
        );
        assert_eq!(parse_sensitivity_labels(&json!("sign in")), None);
    }

    #[test]
    fn the_empty_id_means_no_label() {
        assert!(sensitivity_label_id(&json!(INTERNAL)).is_some());
        for none in [json!(""), json!(Uuid::nil().to_string()), Value::Null] {
            assert_eq!(sensitivity_label_id(&none), None);
        }
    }
}
