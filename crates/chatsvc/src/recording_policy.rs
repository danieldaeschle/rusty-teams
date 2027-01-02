use serde_json::{Value, json};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecordingPolicy {
    pub meeting_recording: bool,
    pub meeting_transcription: bool,
    pub call_recording: bool,
    pub call_transcription: bool,
    /// `meetingPolicy.liveCaptionsEnabledType`, which group calls follow too.
    pub meeting_captions: bool,
    /// `callingPolicy.liveCaptionsEnabledTypeForCalling`, for one-to-one calls.
    pub call_captions: bool,
    /// Whether the tenant meeting policy allows users to override speaker attribution in live
    /// captions and transcripts (`meetingPolicy.speakerAttributionMode` contains `"UserOverride"`
    /// or is unset).
    pub speaker_attribution_user_override: bool,
    /// Effective tenant default when the user has not saved a preference
    /// (`meetingPolicy.speakerAttributionMode` contains `"Enabled"` or is unset).
    pub speaker_attribution_default: bool,
    /// Whether attendance reports name a user who has not chosen; `None` when the organization
    /// leaves no choice (`meetingPolicy.allowTrackingInReport` without `"UserOverride"`).
    pub attendance_report_default: Option<bool>,
}

impl Default for RecordingPolicy {
    fn default() -> Self {
        RecordingPolicy {
            meeting_recording: true,
            meeting_transcription: true,
            call_recording: true,
            call_transcription: true,
            meeting_captions: true,
            call_captions: true,
            speaker_attribution_user_override: true,
            speaker_attribution_default: true,
            attendance_report_default: None,
        }
    }
}

pub fn recording_policy_body() -> Value {
    json!({"meetingPolicy": true, "callingPolicy": true})
}

pub fn parse_recording_policy(body: &Value) -> RecordingPolicy {
    let flag = |pointer: &str| {
        body.pointer(pointer)
            .and_then(Value::as_bool)
            .unwrap_or(true)
    };
    // The other value, `DisabledUserOverride`, means off until the user turns them on.
    let captions =
        |pointer: &str| body.pointer(pointer).and_then(Value::as_str) != Some("Disabled");
    let attribution_mode = body
        .pointer("/meetingPolicy/value/speakerAttributionMode")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    RecordingPolicy {
        meeting_recording: flag("/meetingPolicy/value/allowCloudRecording"),
        meeting_transcription: flag("/meetingPolicy/value/allowTranscription"),
        call_recording: flag("/callingPolicy/value/allowCloudRecordingForCalls"),
        call_transcription: flag("/callingPolicy/value/allowTranscriptionForCalling"),
        meeting_captions: captions("/meetingPolicy/value/liveCaptionsEnabledType"),
        call_captions: captions("/callingPolicy/value/liveCaptionsEnabledTypeForCalling"),
        speaker_attribution_user_override: attribution_mode
            .is_none_or(|mode| mode.contains("UserOverride")),
        speaker_attribution_default: attribution_mode.is_none_or(|mode| mode.contains("Enabled")),
        attendance_report_default: match body
            .pointer("/meetingPolicy/value/allowTrackingInReport")
            .and_then(Value::as_str)
        {
            Some("EnabledUserOverride") => Some(true),
            Some("DisabledUserOverride") => Some(false),
            _ => None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_body_asks_for_both_policies() {
        assert_eq!(
            recording_policy_body(),
            json!({"meetingPolicy": true, "callingPolicy": true})
        );
    }

    #[test]
    fn parses_the_meeting_and_calling_policy() {
        let body = json!({
            "meetingPolicy": {"value": {"allowCloudRecording": false, "allowTranscription": true}},
            "callingPolicy": {"value": {"allowCloudRecordingForCalls": true, "allowTranscriptionForCalling": false}}
        });
        assert_eq!(
            parse_recording_policy(&body),
            RecordingPolicy {
                meeting_recording: false,
                meeting_transcription: true,
                call_recording: true,
                call_transcription: false,
                ..RecordingPolicy::default()
            }
        );
    }

    #[test]
    fn captions_are_off_only_when_the_organization_says_so() {
        let policy = |meetings: &str, calls: &str| {
            let policy = parse_recording_policy(&json!({
                "meetingPolicy": {"value": {"liveCaptionsEnabledType": meetings}},
                "callingPolicy": {"value": {"liveCaptionsEnabledTypeForCalling": calls}}
            }));
            (policy.meeting_captions, policy.call_captions)
        };
        assert_eq!(policy("DisabledUserOverride", "Disabled"), (true, false));
        assert_eq!(policy("Disabled", "DisabledUserOverride"), (false, true));
    }

    #[test]
    fn parses_speaker_attribution_mode_policy() {
        let locked_on = parse_recording_policy(
            &json!({"meetingPolicy": {"value": {"speakerAttributionMode": "Enabled"}}}),
        );
        assert!(!locked_on.speaker_attribution_user_override);
        assert!(locked_on.speaker_attribution_default);

        let locked_off = parse_recording_policy(
            &json!({"meetingPolicy": {"value": {"speakerAttributionMode": "Disabled"}}}),
        );
        assert!(!locked_off.speaker_attribution_user_override);
        assert!(!locked_off.speaker_attribution_default);

        let disabled_override = parse_recording_policy(
            &json!({"meetingPolicy": {"value": {"speakerAttributionMode": "DisabledUserOverride"}}}),
        );
        assert!(disabled_override.speaker_attribution_user_override);
        assert!(!disabled_override.speaker_attribution_default);

        let enabled_override = parse_recording_policy(
            &json!({"meetingPolicy": {"value": {"speakerAttributionMode": "EnabledUserOverride"}}}),
        );
        assert!(enabled_override.speaker_attribution_user_override);
        assert!(enabled_override.speaker_attribution_default);
    }

    #[test]
    fn the_choice_for_attendance_reports_is_there_when_the_policy_allows_it() {
        for (policy, expected) in [
            ("EnabledUserOverride", Some(true)),
            ("DisabledUserOverride", Some(false)),
            ("Enabled", None),
            ("Disabled", None),
        ] {
            let body = json!({"meetingPolicy": {"value": {"allowTrackingInReport": policy}}});
            let parsed = parse_recording_policy(&body).attendance_report_default;
            assert_eq!(parsed, expected, "{policy}");
        }
    }

    #[test]
    fn missing_fields_are_allowed() {
        assert_eq!(
            parse_recording_policy(&json!({})),
            RecordingPolicy::default()
        );
        let partial = json!({"meetingPolicy": {"value": {"allowTranscription": false}}});
        let policy = parse_recording_policy(&partial);
        assert!(policy.meeting_recording && !policy.meeting_transcription);
        assert!(policy.call_recording && policy.call_transcription);
    }
}
