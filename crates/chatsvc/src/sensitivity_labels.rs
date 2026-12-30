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
    /// The higher, the more sensitive.
    pub priority: i64,
    /// The user may choose it for a meeting. An invitation can carry others too.
    pub for_own_meetings: bool,
    pub is_default: bool,
}

/// What the organization asks for when somebody labels something.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LabelPolicy {
    pub mandatory: bool,
    pub lowering_needs_reason: bool,
}

pub async fn read_label_policy(session: &Session) -> Result<LabelPolicy> {
    let endpoints = endpoints::resolve(session).await;
    let url = format!(
        "{}/beta/users/sensitivityPolicySettings",
        endpoints.middle_tier
    );
    let answer = session
        .request(Method::Get, &url, &spaces_scope(), None)
        .await?;
    Ok(parse_label_policy(&answer.body))
}

fn parse_label_policy(body: &Value) -> LabelPolicy {
    let settings = match &body["value"] {
        Value::Object(_) => &body["value"],
        _ => body,
    };
    LabelPolicy {
        mandatory: settings["isMandatory"] == true,
        lowering_needs_reason: settings["downgradeSensitivityRequiresJustification"] == true,
    }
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
        let Some(mut label) = parse_label(entry, None) else {
            continue;
        };
        let children: Vec<SensitivityLabel> = entry["subLabels"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|child| parse_label(child, Some(&label.name)))
            .collect();
        // A group only holds its labels.
        label.for_own_meetings &= children.is_empty();
        labels.push(label);
        labels.extend(children);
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
        priority: entry["priority"].as_i64().unwrap_or_default(),
        for_own_meetings: entry["isUserScoped"] == true
            && entry["applicableTo"]
                .as_str()
                .is_none_or(|places| places.to_ascii_lowercase().contains("teamwork")),
        is_default: entry["isDefault"] == true,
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
            {"id": INTERNAL, "name": "internal", "displayName": "Internal", "isUserScoped": true, "subLabels": [
                {"id": STAFF, "name": "Staff only", "displayName": null, "isUserScoped": true,
                 "applicableTo": "email,teamwork", "isDefault": true, "priority": 3},
            ]},
            {"id": "no id", "name": "Broken"},
        ]);
        let expected = vec![
            SensitivityLabel {
                id: Uuid::parse_str(INTERNAL).unwrap(),
                name: "Internal".into(),
                parent: None,
                priority: 0,
                for_own_meetings: false,
                is_default: false,
            },
            SensitivityLabel {
                id: Uuid::parse_str(STAFF).unwrap(),
                name: "Staff only".into(),
                parent: Some("Internal".into()),
                priority: 3,
                for_own_meetings: true,
                is_default: true,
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
    fn only_labels_for_the_user_and_for_meetings_can_be_chosen() {
        let own = |label: Value| parse_label(&label, None).unwrap().for_own_meetings;
        let label = |scoped: bool, places: &str| json!({"id": STAFF, "name": "Staff", "isUserScoped": scoped, "applicableTo": places});
        assert!(own(label(true, "email,Teamwork")));
        assert!(!own(label(true, "email,file")));
        assert!(!own(label(false, "teamwork")));
    }

    #[test]
    fn the_policy_asks_for_nothing_unless_it_says_so() {
        let asks = json!({"isMandatory": true, "downgradeSensitivityRequiresJustification": true});
        let strict = LabelPolicy {
            mandatory: true,
            lowering_needs_reason: true,
        };
        assert_eq!(parse_label_policy(&asks), strict);
        assert_eq!(parse_label_policy(&json!({ "value": asks })), strict);
        assert_eq!(parse_label_policy(&Value::Null), LabelPolicy::default());
    }

    #[test]
    fn the_empty_id_means_no_label() {
        assert!(sensitivity_label_id(&json!(INTERNAL)).is_some());
        for none in [json!(""), json!(Uuid::nil().to_string()), Value::Null] {
            assert_eq!(sensitivity_label_id(&none), None);
        }
    }
}
