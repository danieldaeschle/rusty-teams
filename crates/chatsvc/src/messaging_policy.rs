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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MessagingPolicy {
    pub allow_priority_messages: bool,
    /// Recording a video clip.
    pub allow_video_messages: bool,
}

/// Without an answer Teams web allows urgent messages and no video clips.
pub fn parse_messaging_policy(body: &Value) -> MessagingPolicy {
    let flag = |name: &str| body["messagingPolicy"]["value"][name].as_bool();
    MessagingPolicy {
        allow_priority_messages: flag("allowPriorityMessages").unwrap_or(true),
        allow_video_messages: flag("allowVideoMessages").unwrap_or(false),
    }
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
    fn without_an_answer_urgent_messages_are_allowed_and_video_clips_are_not() {
        let policy =
            |value: Value| parse_messaging_policy(&json!({"messagingPolicy": {"value": value}}));
        let turned = policy(json!({"allowPriorityMessages": false, "allowVideoMessages": true}));
        assert!(!turned.allow_priority_messages);
        assert!(turned.allow_video_messages);
        let silent = policy(json!({}));
        assert!(silent.allow_priority_messages);
        assert!(!silent.allow_video_messages);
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
