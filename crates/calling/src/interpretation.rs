//! Meetings with interpreters: the server has a language group for every language, and whoever
//! joins one hears its interpreters. One person is in one group at most.

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::captions::SPOKEN_LANGUAGES;
use crate::trouter_events::find_key;

/// Teams: `joinMeetingGroupCompletionTimeoutSec`.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(45);

/// Languages of interpreters that captions do not know (Teams: `liveInterpretationLanguages`).
const MORE_LANGUAGES: [(&str, &str); 21] = [
    ("af", "Afrikaans"),
    ("am", "አማርኛ"),
    ("bs", "Bosanski"),
    ("ca_es_valencia", "Valencià"),
    ("eu", "Euskara"),
    ("fa", "فارسی"),
    ("ga", "Gaeilge"),
    ("gd", "Gàidhlig"),
    ("gl", "Galego"),
    ("ht", "Kreyòl ayisyen"),
    ("mg", "Malagasy"),
    ("mi", "Māori"),
    ("mww", "Hmong Daw"),
    ("otq", "Hñähñu"),
    ("sm", "Gagana Sāmoa"),
    ("so", "Soomaali"),
    ("sw", "Kiswahili"),
    ("to", "Lea faka-Tonga"),
    ("ty", "Reo Tahiti"),
    ("ur", "اردو"),
    ("yua", "Maaya T'aan"),
];

/// The language in its own words, without a region the label does not name.
pub fn language_name(label: &str) -> Option<String> {
    let exact = SPOKEN_LANGUAGES
        .iter()
        .find(|(tag, ..)| tag.eq_ignore_ascii_case(label))
        .map(|(_, name, _)| (*name).to_owned());
    exact.or_else(|| {
        let more = MORE_LANGUAGES
            .iter()
            .find(|(tag, _)| tag.eq_ignore_ascii_case(label));
        if let Some((_, name)) = more {
            return Some((*name).to_owned());
        }
        let (_, name, _) = SPOKEN_LANGUAGES.iter().find(|(tag, ..)| {
            let language = tag.split('-').next().unwrap_or_default();
            language.eq_ignore_ascii_case(label)
        })?;
        Some(name.split(" (").next().unwrap_or(name).to_owned())
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageGroup {
    pub id: String,
    /// The language as a tag: "de", "pt-br".
    pub label: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Interpretation {
    enabled: bool,
    groups: Vec<LanguageGroup>,
    /// The group you listen to. None is the original sound.
    chosen: Option<String>,
    /// You interpret here, so you do not choose what to hear.
    pub interpreter: bool,
}

impl Interpretation {
    pub fn is_offered(&self) -> bool {
        self.enabled && !self.groups.is_empty() && !self.interpreter
    }

    pub fn groups(&self) -> &[LanguageGroup] {
        if self.enabled { &self.groups } else { &[] }
    }

    pub fn chosen(&self) -> Option<&LanguageGroup> {
        let id = self.chosen.as_ref()?;
        self.groups().iter().find(|group| group.id == *id)
    }

    pub fn choose(&mut self, group: Option<String>) {
        self.chosen = group;
    }

    /// Meeting details and your own entry in the roster. True when something changed.
    pub fn apply(&mut self, body: &Value, own_mri: &str, own_endpoint: &str) -> bool {
        let before = self.clone();
        if let Some(enabled) = find_key(body, "meetingCapability")
            .and_then(|capability| capability["interpretationEnabled"].as_bool())
        {
            self.enabled = enabled;
        }
        if let Some(groups) = find_key(body, "meetingGroups") {
            self.groups = language_groups(groups);
        }
        let own = &body["participants"][own_mri];
        if let Some(role) = own["advancedMeetingRole"].as_str() {
            self.interpreter = role.eq_ignore_ascii_case("interpreter");
        }
        if let Some(endpoint) = own["endpoints"].get(own_endpoint) {
            self.chosen = endpoint["meetingGroupDetails"]["groups"]["languageGroup"][0]["id"]
                .as_str()
                .map(str::to_owned);
        }
        *self != before
    }
}

fn language_groups(groups: &Value) -> Vec<LanguageGroup> {
    let listed = groups["groups"]["languageGroup"].as_array();
    listed
        .into_iter()
        .flatten()
        .filter_map(|group| {
            Some(LanguageGroup {
                id: group["id"].as_str()?.to_owned(),
                label: group["label"].as_str()?.to_owned(),
            })
        })
        .collect()
}

pub fn join_group_body(from: Value, group: &str, status_url: &str, operation: &str) -> Value {
    json!({
        "from": from,
        "meetingGroup": group,
        "groupPreferences": {"muteDefaultAudio": false},
        "links": {"joinMeetingGroupStatus": status_url},
        "operationId": operation,
    })
}

pub fn leave_group_body(from: Value, group: &str, status_url: &str, operation: &str) -> Value {
    json!({
        "from": from,
        "meetingGroup": group,
        "links": {"leaveMeetingGroupStatus": status_url},
        "operationId": operation,
    })
}

/// A group you asked for and the server has not answered yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupRequest {
    pub operation: String,
    pub before: Option<String>,
    pub sent: Instant,
}

impl GroupRequest {
    pub fn is_overdue(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.sent) >= ANSWER_TIMEOUT
    }

    /// Some(true) when the server refused this request, None when the answer is for another one.
    pub fn refused(&self, body: &Value) -> Option<bool> {
        let answer = ["joinMeetingGroupResponse", "leaveMeetingGroupResponse"]
            .into_iter()
            .find_map(|key| body.get(key))?;
        if answer["operationId"].as_str() != Some(&self.operation) {
            return None;
        }
        Some(answer["code"].as_i64().is_some_and(|code| code != 0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meeting() -> Value {
        json!({"meetingDetails": {
            "meetingCapability": {"interpretationEnabled": true},
            "meetingGroups": {"groups": {"languageGroup": [
                {"id": "g-de", "label": "de"},
                {"id": "g-fr", "label": "fr"},
            ]}},
        }})
    }

    fn own_endpoint(details: Value) -> Value {
        json!({"participants": {"8:orgid:me": {"endpoints": {"here": details, "phone": {
            "meetingGroupDetails": {"groups": {"languageGroup": [{"id": "g-fr"}]}},
        }}}}})
    }

    #[test]
    fn the_languages_are_offered_and_the_own_one_comes_from_this_device() {
        let mut state = Interpretation::default();
        let mut apply = |body: &Value| {
            let changed = state.apply(body, "8:orgid:me", "here");
            (changed, state.clone())
        };
        let (changed, state_now) = apply(&meeting());
        assert!(changed && state_now.is_offered());
        assert_eq!(state_now.groups().len(), 2);
        assert_eq!(state_now.chosen(), None);

        let listening = json!({
            "meetingGroupDetails": {"groups": {"languageGroup": [{"id": "g-de"}]}},
        });
        let (_, state_now) = apply(&own_endpoint(listening));
        assert_eq!(state_now.chosen().unwrap().label, "de");
        assert!(!apply(&json!({"participants": {}})).0);
        let (_, state_now) = apply(&own_endpoint(json!({"call": {}})));
        assert_eq!(state_now.chosen(), None);
    }

    #[test]
    fn nothing_is_offered_to_interpreters_and_after_the_organizer_turned_it_off() {
        let mut state = Interpretation::default();
        state.apply(&meeting(), "8:orgid:me", "here");
        let role = json!({"participants": {"8:orgid:me": {"advancedMeetingRole": "interpreter"}}});
        state.apply(&role, "8:orgid:me", "here");
        assert!(!state.is_offered());

        let mut state = Interpretation::default();
        state.apply(&meeting(), "8:orgid:me", "here");
        let off = json!({"meetingCapability": {"interpretationEnabled": false}});
        assert!(state.apply(&off, "8:orgid:me", "here"));
        assert!(!state.is_offered());
        assert!(state.groups().is_empty());
    }

    #[test]
    fn only_the_answer_to_the_own_request_counts() {
        let request = GroupRequest {
            operation: "one".into(),
            before: None,
            sent: Instant::now(),
        };
        let answer = |operation: &str, code: i64| json!({"joinMeetingGroupResponse": {"operationId": operation, "code": code}});
        assert_eq!(request.refused(&answer("one", 0)), Some(false));
        assert_eq!(request.refused(&answer("one", 403)), Some(true));
        assert_eq!(request.refused(&answer("two", 403)), None);
        let left = json!({"leaveMeetingGroupResponse": {"operationId": "one"}});
        assert_eq!(request.refused(&left), Some(false));
        assert!(!request.is_overdue(request.sent + Duration::from_secs(44)));
        assert!(request.is_overdue(request.sent + ANSWER_TIMEOUT));
    }
}
