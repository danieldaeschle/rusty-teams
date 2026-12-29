use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StorylinePolicy {
    pub yammer_enabled: bool,
    pub storyline_enabled: bool,
    pub allow_storyline_post: bool,
}

pub fn messaging_policy_body() -> Value {
    json!({"messagingPolicy": true})
}

pub fn storyline_policy_body() -> Value {
    json!({
        "userResourcesSettings": true,
        "teamsMessagingConfiguration": true,
        "messagingPolicy": true,
    })
}

/// Teams reads `messagingPolicy.allowPriorityMessages` and allows urgent messages unless it is `false`.
pub fn parse_allow_priority_messages(body: &Value) -> bool {
    body.pointer("/messagingPolicy/value/allowPriorityMessages")
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

/// Teams web keeps an image pasted from another site unless
/// `messagingPolicy.allowPasteInternetImage` is `false`.
pub fn parse_allow_paste_internet_image(body: &Value) -> bool {
    body.pointer("/messagingPolicy/value/allowPasteInternetImage")
        .and_then(Value::as_bool)
        .unwrap_or(true)
}

/// Missing settings count as disabled (`false`), matching Teams web.
pub fn parse_storyline_policy(body: &Value) -> StorylinePolicy {
    let flag = |primary: &str, fallback: &str| {
        body.pointer(primary)
            .or_else(|| body.pointer(fallback))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    };
    StorylinePolicy {
        yammer_enabled: flag(
            "/userResourcesSettings/value/licenseSettings/isYammerEnabled",
            "/userResourcesSettings/licenseSettings/isYammerEnabled",
        ),
        storyline_enabled: flag(
            "/teamsMessagingConfiguration/value/storyline",
            "/teamsMessagingConfiguration/storyline",
        ),
        allow_storyline_post: flag(
            "/messagingPolicy/value/allowStorylinePost",
            "/messagingPolicy/allowStorylinePost",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_body_asks_for_the_messaging_policy() {
        assert_eq!(messaging_policy_body(), json!({"messagingPolicy": true}));
    }

    #[test]
    fn priority_messages_follow_the_policy_and_default_to_allowed() {
        let denied = json!({"messagingPolicy": {"value": {"allowPriorityMessages": false}}});
        let allowed = json!({"messagingPolicy": {"value": {"allowPriorityMessages": true}}});
        assert!(!parse_allow_priority_messages(&denied));
        assert!(parse_allow_priority_messages(&allowed));
        assert!(parse_allow_priority_messages(&json!({})));
    }

    #[test]
    fn internet_images_follow_the_policy_and_default_to_allowed() {
        let denied = json!({"messagingPolicy": {"value": {"allowPasteInternetImage": false}}});
        assert!(!parse_allow_paste_internet_image(&denied));
        assert!(parse_allow_paste_internet_image(&json!({})));
    }

    #[test]
    fn storyline_policy_reads_all_three_flags_and_defaults_missing_to_false() {
        assert_eq!(
            parse_storyline_policy(&json!({})),
            StorylinePolicy::default()
        );
        let enabled = json!({
            "userResourcesSettings": {"value": {"licenseSettings": {"isYammerEnabled": true}}},
            "teamsMessagingConfiguration": {"value": {"storyline": true}},
            "messagingPolicy": {"value": {"allowStorylinePost": true}}
        });
        assert_eq!(
            parse_storyline_policy(&enabled),
            StorylinePolicy {
                yammer_enabled: true,
                storyline_enabled: true,
                allow_storyline_post: true,
            }
        );
        let direct = json!({
            "userResourcesSettings": {"licenseSettings": {"isYammerEnabled": true}},
            "teamsMessagingConfiguration": {"storyline": true},
            "messagingPolicy": {"allowStorylinePost": true}
        });
        assert_eq!(
            parse_storyline_policy(&direct),
            StorylinePolicy {
                yammer_enabled: true,
                storyline_enabled: true,
                allow_storyline_post: true,
            }
        );
    }
}
