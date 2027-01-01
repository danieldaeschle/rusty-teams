use serde_json::{Value, json};

use crate::message_report::ReportRights;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StorylinePolicy {
    pub yammer_enabled: bool,
    pub storyline_enabled: bool,
    pub allow_storyline_post: bool,
}

pub fn messaging_policy_body() -> Value {
    json!({"messagingPolicy": true})
}

/// With what else the app asks once at the start.
pub fn account_policy_body() -> Value {
    json!({"messagingPolicy": true, "clientSettings": true, "userResourcesSettings": true,
        "teamsMessagingConfiguration": true})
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
    pub allow_immersive_reader: bool,
    /// Blocking somebody of the own organization.
    pub may_block_colleagues: bool,
    /// Channels can have an email address.
    pub allow_channel_email: bool,
    pub student: bool,
    /// Teams suggests answers to the latest message of a chat.
    pub suggests_replies: bool,
    /// Adding an emoji for everyone in the organization.
    pub create_custom_emoji: bool,
    pub delete_custom_emoji: bool,
    pub reports: ReportRights,
}

/// Without an answer Teams web allows urgent messages, no video clips and no email into channels.
pub fn parse_messaging_policy(body: &Value) -> MessagingPolicy {
    let flag = |name: &str| body["messagingPolicy"]["value"][name].as_bool();
    let told = |group: &str, name: &str| {
        let group = &body[group];
        group["value"]
            .get(name)
            .or_else(|| group.get(name))
            .cloned()
    };
    // Some client settings come as text.
    let is_on = |value: Value| value == true || value.as_str() == Some("true");
    let licence = told("userResourcesSettings", "licenseType");
    let licence = licence.as_ref().and_then(Value::as_str);
    // Teams web has these on unless the organization says otherwise.
    let custom_emoji = told("teamsMessagingConfiguration", "customEmojis") != Some(false.into());
    MessagingPolicy {
        allow_priority_messages: flag("allowPriorityMessages").unwrap_or(true),
        allow_video_messages: flag("allowVideoMessages").unwrap_or(false),
        allow_immersive_reader: flag("allowImmersiveReader").unwrap_or(true),
        may_block_colleagues: told(
            "teamsMessagingConfiguration",
            "enableInOrganizationChatControl",
        )
        .is_some_and(is_on)
            && body["messagingPolicy"]["value"]["inOrganizationChatControl"] == "BlockingAllowed",
        allow_channel_email: told("clientSettings", "allowEmailIntoChannel").is_some_and(is_on),
        student: licence == Some("Student"),
        suggests_replies: flag("allowSmartReply").unwrap_or(false)
            && !matches!(licence, Some("Student" | "Teacher")),
        create_custom_emoji: custom_emoji && flag("createCustomEmojis").unwrap_or(true),
        delete_custom_emoji: custom_emoji
            && (flag("deleteCustomEmojis").unwrap_or(true)
                || told("userResourcesSettings", "isTenantAdmin").is_some_and(is_on)),
        reports: ReportRights {
            inappropriate: flag("allowCommunicationComplianceEndUserReporting").unwrap_or(false),
            security_risk: flag("allowSecurityEndUserReporting").unwrap_or(false),
            wrong_warning: told(
                "teamsMessagingConfiguration",
                "reportIncorrectSecurityDetections",
            )
            .is_some_and(is_on),
        },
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
    fn colleagues_are_blocked_only_where_both_settings_allow_it() {
        let may_block = |on: Value, control: &str| {
            let body = json!({
                "teamsMessagingConfiguration": {"enableInOrganizationChatControl": on},
                "messagingPolicy": {"value": {"inOrganizationChatControl": control}},
            });
            parse_messaging_policy(&body).may_block_colleagues
        };
        assert!(may_block(true.into(), "BlockingAllowed"));
        assert!(!may_block(true.into(), "BlockingDisallowed"));
        assert!(!may_block(Value::Null, "BlockingAllowed"));
    }

    #[test]
    fn without_an_answer_urgent_messages_are_allowed_and_video_clips_are_not() {
        let policy =
            |value: Value| parse_messaging_policy(&json!({"messagingPolicy": {"value": value}}));
        let turned = policy(json!({"allowPriorityMessages": false, "allowVideoMessages": true}));
        assert!(!turned.allow_priority_messages);
        assert!(turned.allow_video_messages);
        assert!(policy(json!({"allowSmartReply": true})).suggests_replies);
        assert!(!turned.suggests_replies);
        assert!(turned.create_custom_emoji && turned.delete_custom_emoji);
        let locked = json!({"createCustomEmojis": false, "deleteCustomEmojis": false});
        let locked_policy = policy(locked.clone());
        assert!(!locked_policy.create_custom_emoji && !locked_policy.delete_custom_emoji);
        let admin = parse_messaging_policy(&json!({
            "messagingPolicy": {"value": locked},
            "userResourcesSettings": {"value": {"isTenantAdmin": true}},
        }));
        assert!(!admin.create_custom_emoji && admin.delete_custom_emoji);
        let off = parse_messaging_policy(&json!({
            "teamsMessagingConfiguration": {"value": {"customEmojis": false}},
        }));
        assert!(!off.create_custom_emoji && !off.delete_custom_emoji);
        let silent = policy(json!({}));
        assert!(silent.allow_priority_messages);
        assert!(!silent.allow_video_messages);
        assert!(silent.allow_immersive_reader);
        assert!(!policy(json!({"allowImmersiveReader": false})).allow_immersive_reader);
        assert!(!silent.allow_channel_email && !silent.student);
    }

    #[test]
    fn reports_need_the_yes_of_the_organization() {
        assert_eq!(
            parse_messaging_policy(&json!({})).reports,
            ReportRights::default()
        );
        let policy = parse_messaging_policy(&json!({
            "messagingPolicy": {"value": {
                "allowCommunicationComplianceEndUserReporting": true,
                "allowSecurityEndUserReporting": true,
            }},
            "teamsMessagingConfiguration": {"value": {"reportIncorrectSecurityDetections": true}},
        }));
        assert_eq!(policy.reports, ReportRights::all());
    }

    #[test]
    fn email_into_channels_needs_the_yes_of_the_organization() {
        for yes in [json!(true), json!("true")] {
            let settings = json!({"allowEmailIntoChannel": yes});
            let policy = parse_messaging_policy(&json!({"clientSettings": {"value": settings}}));
            assert!(policy.allow_channel_email);
        }
        let no = json!({
            "clientSettings": {"value": {"allowEmailIntoChannel": "false"}},
            "userResourcesSettings": {"value": {"licenseType": "Student"}},
        });
        let policy = parse_messaging_policy(&no);
        assert!(!policy.allow_channel_email);
        assert!(policy.student);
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
