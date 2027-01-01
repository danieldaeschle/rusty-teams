use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::meeting_timer::transaction_failed;
use crate::roster::{AttendeeLimits, MeetingRole};
use crate::signaling::{Callee, MEETING_MESSAGE_ID, MeetingTarget, Participant};
use crate::together::{TOGETHER_BOT_MRI, TOGETHER_STATE};
use crate::transfer::Replacement;
use crate::trouter_events::{CallbackLinks, find_key};

/// Teams: `updateParticipantsPropertiesCompletionTimeoutSec`.
const RENAME_TIMEOUT: Duration = Duration::from_secs(45);
const SPOTLIGHT: &str = "spotlight";
const MANAGE_ROOMS: &str = "manageBreakoutRooms";
const AUDIO: &str = "audio";
const SPECIFIED: &str = "specified";
const PRESENTER: &str = "presenter";
const DISABLE_AUDIO: &str = "DisableAudio";
const DISABLE_VIDEO: &str = "DisableVideo";
const DISABLE_AUDIO_AND_VIDEO: &str = "DisableAv";
const UNRESTRICTED: &str = "UnRestricted";
const RECORDER_NONE: &str = "None";
const RECORDER_ORGANIZERS: &str = "OrganizerAndCoOrganizersOnly";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RecorderOption {
    #[default]
    OrganizersAndPresenters,
    OrganizersOnly,
    Nobody,
}

impl RecorderOption {
    fn parse(text: &str) -> Self {
        match text {
            RECORDER_NONE => RecorderOption::Nobody,
            RECORDER_ORGANIZERS => RecorderOption::OrganizersOnly,
            _ => RecorderOption::OrganizersAndPresenters,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MeetingCapability {
    pub locked: bool,
    pub attendee_mic_off: bool,
    pub attendee_camera_off: bool,
    pub recorder_option: RecorderOption,
    pub allow_cloud_recording: Option<bool>,
    pub allow_transcription: Option<bool>,
    /// People may change the name the meeting shows for them.
    pub renaming: bool,
    /// The label of the organization on the meeting.
    pub sensitivity_label: Option<uuid::Uuid>,
}

impl MeetingCapability {
    pub fn apply(&mut self, body: &Value) -> bool {
        let Some(capability) = find_key(body, "meetingCapability") else {
            return false;
        };
        let before = *self;
        if let Some(locked) = capability["lockMeeting"].as_bool() {
            self.locked = locked;
        }
        if let Some(restrictions) = capability["attendeeRestrictions"].as_str() {
            let both = restrictions.contains(DISABLE_AUDIO_AND_VIDEO);
            self.attendee_mic_off = both || restrictions.contains(DISABLE_AUDIO);
            self.attendee_camera_off = both || restrictions.contains(DISABLE_VIDEO);
        }
        if let Some(option) = capability["recorderOption"].as_str() {
            self.recorder_option = RecorderOption::parse(option);
        }
        if let Some(allowed) = capability["allowCloudRecording"].as_bool() {
            self.allow_cloud_recording = Some(allowed);
        }
        if let Some(allowed) = capability["allowTranscription"].as_bool() {
            self.allow_transcription = Some(allowed);
        }
        if let Some(allowed) = capability["enableParticipantRenaming"].as_bool() {
            self.renaming = allowed;
        }
        if let Some(label) = capability["sensitivityLabelId"].as_str() {
            self.sensitivity_label = uuid::Uuid::parse_str(label).ok().filter(|id| !id.is_nil());
        }
        *self != before
    }
}

pub fn restrictions_value(mic_off: bool, camera_off: bool) -> String {
    let flags: Vec<&str> = [(mic_off, DISABLE_AUDIO), (camera_off, DISABLE_VIDEO)]
        .into_iter()
        .filter_map(|(on, flag)| on.then_some(flag))
        .collect();
    if flags.is_empty() {
        UNRESTRICTED.to_owned()
    } else {
        flags.join(",")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Modality {
    Mic,
    Camera,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StateStep {
    Publish(&'static str),
    Remove(String),
}

impl Modality {
    fn blocked_type(self) -> &'static str {
        match self {
            Modality::Mic => "attendeeAudioRestricted",
            Modality::Camera => "attendeeVideoRestricted",
        }
    }

    fn released_type(self) -> &'static str {
        match self {
            Modality::Mic => "attendeeModalitiesUnrestricted",
            Modality::Camera => "attendeeVideoUnrestricted",
        }
    }

    fn attendees_off(self, capability: MeetingCapability) -> bool {
        match self {
            Modality::Mic => capability.attendee_mic_off,
            Modality::Camera => capability.attendee_camera_off,
        }
    }

    fn states(self, limits: &AttendeeLimits) -> (Option<&str>, Option<&str>) {
        let (blocked, released) = match self {
            Modality::Mic => (&limits.mic_blocked, &limits.mic_released),
            Modality::Camera => (&limits.camera_blocked, &limits.camera_released),
        };
        (
            blocked.as_ref().map(|state| state.state_id.as_str()),
            released.as_ref().map(|state| state.state_id.as_str()),
        )
    }
}

pub fn modality_allowed(
    modality: Modality,
    capability: MeetingCapability,
    limits: &AttendeeLimits,
) -> bool {
    let (blocked, released) = modality.states(limits);
    if blocked.is_some() {
        return false;
    }
    !modality.attendees_off(capability) || released.is_some()
}

pub fn modality_steps(
    modality: Modality,
    allowed: bool,
    capability: MeetingCapability,
    limits: &AttendeeLimits,
) -> Vec<StateStep> {
    let (blocked, released) = modality.states(limits);
    let attendees_off = modality.attendees_off(capability);
    let mut steps = Vec::new();
    if allowed {
        if let Some(state_id) = blocked {
            steps.push(StateStep::Remove(state_id.to_owned()));
        }
        if attendees_off && released.is_none() {
            steps.push(StateStep::Publish(modality.released_type()));
        }
    } else {
        if let Some(state_id) = released {
            steps.push(StateStep::Remove(state_id.to_owned()));
        }
        if !attendees_off && blocked.is_none() {
            steps.push(StateStep::Publish(modality.blocked_type()));
        }
    }
    steps
}

#[derive(Debug, Clone, Copy)]
pub struct Target<'a> {
    pub mri: &'a str,
    pub display_name: &'a str,
}

impl Target<'_> {
    fn wire(&self) -> Value {
        json!({"id": self.mri, "displayName": self.display_name})
    }
}

pub fn admit_body(
    from: Value,
    target: Target<'_>,
    callbacks: &CallbackLinks,
    cause_id: &str,
) -> Value {
    json!({
        "participants": {"from": from, "to": [target.wire()]},
        "links": {
            "admitFailure": callbacks.conversation("admitParticipantFailure"),
            "admitSuccess": callbacks.conversation("admitParticipantSuccess"),
        },
        "debugContent": {"causeId": cause_id},
    })
}

pub fn remove_participant_body(
    from: Value,
    target: Target<'_>,
    callbacks: &CallbackLinks,
) -> Value {
    json!({
        "participants": {"from": from, "to": [target.wire()]},
        "links": {
            "removeParticipantSuccess": callbacks.conversation("removeParticipantSuccess"),
            "removeParticipantFailure": callbacks.conversation("removeParticipantFailure"),
        },
    })
}

pub fn mute_participants_body(from: Value, mris: &[String]) -> Value {
    mute_body(from, SPECIFIED, mris)
}

/// Scope `all` answers 202 but mutes nobody live; `specified` with everyone listed works.
pub fn mute_everyone_body(from: Value, others: &[String]) -> Value {
    mute_body(from, SPECIFIED, others)
}

fn mute_body(from: Value, scope: &str, mris: &[String]) -> Value {
    json!({
        "from": from,
        "scope": scope,
        "muteParticipants": mris.iter().map(|mri| json!({"id": mri})).collect::<Vec<_>>(),
        "mediaTypes": [AUDIO],
    })
}

/// `sequence_number` is the one of the name you have now. An empty name brings the own one back.
pub fn rename_body(
    from: &Participant,
    name: &str,
    sequence_number: u64,
    status_url: &str,
    operation: &str,
) -> Value {
    json!({
        "from": {
            "id": from.mri,
            "endpointId": from.endpoint_id,
            "participantId": from.participant_id,
        },
        "to": [{
            "id": from.mri,
            "propertyBag": {
                "displayNameOverride": {
                    "sequenceNumber": sequence_number,
                    "value": {"displayNameOverrideValue": name},
                },
            },
        }],
        "links": {"updateParticipantPropertiesStatus": status_url},
        "operationId": operation,
    })
}

/// A name you gave yourself and the server has not answered yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameRequest {
    pub name: String,
    pub sent: Instant,
}

impl RenameRequest {
    pub fn is_overdue(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.sent) >= RENAME_TIMEOUT
    }
}

/// Whether the answer to a changed name says that the server did not take it.
pub fn rename_refused(answer: &Value) -> bool {
    answer["participantInfos"]
        .as_array()
        .into_iter()
        .flatten()
        .any(transaction_failed)
}

pub fn spotlight_body(from: Value, sequence_number: u32, mri: &str, own_mri: &str) -> Value {
    let mut body = json!({
        "from": from,
        "publishedState": {
            "stateType": SPOTLIGHT,
            "level": "user",
            "content": {},
            "sequenceNumber": sequence_number,
        },
    });
    if mri != own_mri {
        body["scope"] = json!(SPECIFIED);
        body["to"] = json!([{"id": mri}]);
    }
    body
}

/// Takes over the breakout rooms. Only one person controls them at a time.
pub fn manage_rooms_body(from: Value, sequence_number: u32) -> Value {
    json!({
        "from": from,
        "publishedState": {
            "stateType": MANAGE_ROOMS,
            "level": "endpoint",
            "content": "{}",
            "sequenceNumber": sequence_number,
        },
    })
}

/// Applies together mode for everyone: a state on the bot that draws it.
pub fn together_for_all_body(from: Value, sequence_number: u32, own_mri: &str) -> Value {
    json!({
        "from": from,
        "publishedState": {
            "stateType": TOGETHER_STATE,
            "level": "user",
            "content": {"pinningUserMri": own_mri},
            "sequenceNumber": sequence_number,
        },
        "scope": SPECIFIED,
        "to": [{"id": TOGETHER_BOT_MRI}],
    })
}

pub fn lock_body(from: Value, locked: bool, sequence_number: u32) -> Value {
    json!({"from": from, "meetingSettings": {"lockMeeting": locked}, "sequenceNumber": sequence_number})
}

pub fn role_body(from: Value, mri: &str, role: MeetingRole) -> Value {
    json!({
        "from": from,
        "scope": SPECIFIED,
        "to": [{"id": mri, "meetingRole": role.wire()}],
    })
}

pub fn attendee_state_body(
    from: Value,
    state_type: &str,
    sequence_number: u32,
    mri: &str,
) -> Value {
    json!({
        "from": from,
        "publishedState": {
            "stateType": state_type,
            "level": "user",
            "content": {},
            "sequenceNumber": sequence_number,
        },
        "scope": SPECIFIED,
        "to": [{"id": mri}],
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invitee {
    pub callee: Callee,
    pub participant_id: String,
    /// The other call this person is taken out of when two calls are merged.
    pub replaces: Option<Replacement>,
}

pub fn group_chat_for(thread_id: &str, meeting: bool) -> Value {
    json!({"threadId": thread_id, "messageId": if meeting { json!(MEETING_MESSAGE_ID) } else { Value::Null }})
}

pub fn add_link_name(has_thread: bool) -> &'static str {
    if has_thread {
        "addParticipantAndModality"
    } else {
        "addParticipant"
    }
}

/// How the room was found, as Teams counts it.
const FOUND_BY_BLUETOOTH: u8 = 1;

/// A room that gets the code it sends out itself takes the call without ringing.
pub fn add_participants_body(
    from: Value,
    invitees: &[Invitee],
    group_chat: Value,
    meeting: Option<&MeetingTarget>,
    room_code: Option<u16>,
    callbacks: &CallbackLinks,
) -> Value {
    let to: Vec<Value> = invitees
        .iter()
        .map(|invitee| {
            let mut person = json!({
                "id": invitee.callee.mri,
                "displayName": invitee.callee.display_name,
                "participantId": invitee.participant_id,
            });
            if let Some(replaces) = &invitee.replaces {
                person["replacementDetails"] = replaces.details();
            }
            if meeting.is_some() && room_code.is_none() {
                person["invitationPreferences"] = json!({"requestedMeetingRoles": [PRESENTER]});
            }
            person
        })
        .collect();
    let mut invitation_data = match meeting {
        Some(meeting) => {
            json!({"invitationData": {"meetingInfo": {"organizerId": meeting.organizer_id, "tenantId": meeting.tenant_id}}})
        }
        None => json!({}),
    };
    if let Some(code) = room_code {
        invitation_data["invitationData"]["proximitySource"] = json!(FOUND_BY_BLUETOOTH);
        invitation_data["invitationData"]["deviceType"] = json!("computer");
        invitation_data["invitationData"]["autoAcceptAuthorization"] = json!({"token": code});
    }
    let mut body = json!({
        "disableUnmute": false,
        "participants": {"from": from, "to": to},
        "participantInvitationData": invitation_data,
        "replacementDetails": null,
        "groupContext": null,
        "groupChat": group_chat,
        "links": {
            "addParticipantSuccess": callbacks.conversation("addParticipantSuccess"),
            "addParticipantFailure": callbacks.conversation("addParticipantFailure"),
        },
    });
    // Teams names the call to replace once: with the person, or for the whole request.
    if invitees.iter().any(|invitee| invitee.replaces.is_some())
        && let Some(fields) = body.as_object_mut()
    {
        fields.remove("replacementDetails");
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    fn callbacks() -> CallbackLinks {
        CallbackLinks::new("https://trouter.example/v4/f/x/", "call-1")
    }

    fn from() -> Value {
        json!({"id": "8:orgid:me"})
    }

    fn ana() -> Target<'static> {
        Target {
            mri: "8:orgid:ana",
            display_name: "Ana",
        }
    }

    #[test]
    fn admitting_one_names_the_person_and_both_callbacks() {
        let body = admit_body(from(), ana(), &callbacks(), "cause-1");
        assert_eq!(body["participants"]["from"]["id"], "8:orgid:me");
        assert_eq!(
            body["participants"]["to"],
            json!([{"id": "8:orgid:ana", "displayName": "Ana"}])
        );
        assert!(
            body["links"]["admitSuccess"]
                .as_str()
                .unwrap()
                .contains("/conversation/admitParticipantSuccess/")
        );
        assert!(
            body["links"]["admitFailure"]
                .as_str()
                .unwrap()
                .contains("/conversation/admitParticipantFailure/")
        );
        assert_eq!(body["debugContent"]["causeId"], "cause-1");
    }

    #[test]
    fn denying_and_removing_use_the_remove_body() {
        let body = remove_participant_body(from(), ana(), &callbacks());
        assert_eq!(body["participants"]["to"][0]["id"], "8:orgid:ana");
        assert!(
            body["links"]["removeParticipantSuccess"]
                .as_str()
                .unwrap()
                .contains("/conversation/removeParticipantSuccess/")
        );
        assert!(
            body["links"]["removeParticipantFailure"]
                .as_str()
                .unwrap()
                .contains("/conversation/removeParticipantFailure/")
        );
    }

    #[test]
    fn muting_one_or_all_names_everyone_as_specified() {
        let one = mute_participants_body(from(), &["8:orgid:ana".to_owned()]);
        assert_eq!(one["scope"], "specified");
        assert_eq!(one["muteParticipants"], json!([{"id": "8:orgid:ana"}]));
        assert_eq!(one["mediaTypes"], json!(["audio"]));
        let everyone =
            mute_everyone_body(from(), &["8:orgid:ana".to_owned(), "8:orgid:bo".to_owned()]);
        assert_eq!(everyone["scope"], "specified");
        assert_eq!(everyone["muteParticipants"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn spotlighting_someone_else_is_targeted_and_self_is_not() {
        let other = spotlight_body(from(), 4, "8:orgid:ana", "8:orgid:me");
        assert_eq!(other["publishedState"]["stateType"], "spotlight");
        assert_eq!(other["publishedState"]["level"], "user");
        assert_eq!(other["publishedState"]["sequenceNumber"], 4);
        assert_eq!(other["scope"], "specified");
        assert_eq!(other["to"], json!([{"id": "8:orgid:ana"}]));
        let own = spotlight_body(from(), 5, "8:orgid:me", "8:orgid:me");
        assert!(own.get("scope").is_none());
        assert!(own.get("to").is_none());
    }

    fn capability(mic_off: bool, camera_off: bool) -> MeetingCapability {
        MeetingCapability {
            attendee_mic_off: mic_off,
            attendee_camera_off: camera_off,
            ..MeetingCapability::default()
        }
    }

    fn limits_with(mic_blocked: bool, mic_released: bool) -> AttendeeLimits {
        let state = |id: &str| crate::roster::PublishedState {
            state_id: id.to_owned(),
            rank: 1,
        };
        AttendeeLimits {
            mic_blocked: mic_blocked.then(|| state("blocked-1")),
            mic_released: mic_released.then(|| state("released-1")),
            ..AttendeeLimits::default()
        }
    }

    #[test]
    fn locking_names_the_setting_and_the_sequence_number() {
        let body = lock_body(from(), true, 1);
        assert_eq!(body["meetingSettings"], json!({"lockMeeting": true}));
        assert_eq!(body["sequenceNumber"], 1);
        assert_eq!(body["from"]["id"], "8:orgid:me");
        assert_eq!(
            lock_body(from(), false, 2)["meetingSettings"]["lockMeeting"],
            false
        );
    }

    #[test]
    fn a_role_change_targets_one_person_with_the_wire_role() {
        let body = role_body(from(), "8:orgid:ana", MeetingRole::Presenter);
        assert_eq!(body["scope"], "specified");
        assert_eq!(
            body["to"],
            json!([{"id": "8:orgid:ana", "meetingRole": "presenter"}])
        );
        assert_eq!(
            role_body(from(), "8:orgid:ana", MeetingRole::Attendee)["to"][0]["meetingRole"],
            "attendee"
        );
    }

    #[test]
    fn restricting_one_attendee_publishes_a_user_state_for_that_person() {
        let body = attendee_state_body(from(), "attendeeAudioRestricted", 7, "8:orgid:ana");
        assert_eq!(
            body["publishedState"]["stateType"],
            "attendeeAudioRestricted"
        );
        assert_eq!(body["publishedState"]["level"], "user");
        assert_eq!(body["publishedState"]["sequenceNumber"], 7);
        assert_eq!(body["scope"], "specified");
        assert_eq!(body["to"], json!([{"id": "8:orgid:ana"}]));
    }

    #[test]
    fn inviting_into_a_meeting_names_the_organizer_and_asks_for_the_presenter_role() {
        let meeting = MeetingTarget {
            thread_id: "19:meeting_x@thread.v2".into(),
            message_id: None,
            tenant_id: "tenant-1".into(),
            organizer_id: "organizer-1".into(),
            meeting_data: None,
        };
        let invitees = [Invitee {
            callee: Callee {
                mri: "8:orgid:ana".into(),
                display_name: "Ana".into(),
            },
            participant_id: "p-1".into(),
            replaces: None,
        }];
        let body = add_participants_body(
            from(),
            &invitees,
            group_chat_for(&meeting.thread_id, true),
            Some(&meeting),
            None,
            &callbacks(),
        );
        assert_eq!(body["participants"]["to"][0]["id"], "8:orgid:ana");
        assert_eq!(body["participants"]["to"][0]["participantId"], "p-1");
        assert_eq!(
            body["participants"]["to"][0]["invitationPreferences"]["requestedMeetingRoles"],
            json!(["presenter"])
        );
        assert_eq!(
            body["participantInvitationData"]["invitationData"]["meetingInfo"],
            json!({"organizerId": "organizer-1", "tenantId": "tenant-1"})
        );
        assert_eq!(
            body["groupChat"],
            json!({"threadId": "19:meeting_x@thread.v2", "messageId": "0"})
        );
        assert!(
            body["links"]["addParticipantSuccess"]
                .as_str()
                .unwrap()
                .contains("/conversation/addParticipantSuccess/")
        );
        assert!(
            body["links"]["addParticipantFailure"]
                .as_str()
                .unwrap()
                .contains("/conversation/addParticipantFailure/")
        );
    }

    #[test]
    fn inviting_into_a_group_call_has_no_meeting_data_and_a_null_message() {
        let invitees = [Invitee {
            callee: Callee {
                mri: "8:orgid:bo".into(),
                display_name: "Bo".into(),
            },
            participant_id: "p-2".into(),
            replaces: None,
        }];
        let body = add_participants_body(
            from(),
            &invitees,
            group_chat_for("19:group@thread.v2", false),
            None,
            None,
            &callbacks(),
        );
        assert_eq!(body["participantInvitationData"], json!({}));
        assert!(
            body["participants"]["to"][0]
                .get("invitationPreferences")
                .is_none()
        );
        assert_eq!(
            body["groupChat"],
            json!({"threadId": "19:group@thread.v2", "messageId": null})
        );
        assert_eq!(add_link_name(true), "addParticipantAndModality");
        assert_eq!(add_link_name(false), "addParticipant");
    }

    #[test]
    fn the_restriction_option_combines_both_flags() {
        assert_eq!(restrictions_value(false, false), "UnRestricted");
        assert_eq!(restrictions_value(true, false), "DisableAudio");
        assert_eq!(restrictions_value(false, true), "DisableVideo");
        assert_eq!(restrictions_value(true, true), "DisableAudio,DisableVideo");
    }

    #[test]
    fn the_capability_follows_a_conversation_update() {
        let mut state = MeetingCapability::default();
        let update = json!({"meetingDetails": {"meetingCapability": {"lockMeeting": true, "attendeeRestrictions": "DisableAudio,DisableVideo"}}});
        assert!(state.apply(&update));
        assert_eq!(
            state,
            MeetingCapability {
                locked: true,
                attendee_mic_off: true,
                attendee_camera_off: true,
                ..MeetingCapability::default()
            }
        );
        assert!(!state.apply(&update));
        assert!(!state.apply(&json!({"other": 1})));
        assert!(state.apply(&json!({"meetingCapability": {"lockMeeting": false, "attendeeRestrictions": "UnRestricted"}})));
        assert_eq!(state, MeetingCapability::default());
    }

    #[test]
    fn the_capability_reads_the_sensitivity_label_and_keeps_it_until_told() {
        const LABEL: &str = "11111111-2222-3333-4444-555555555555";
        let mut state = MeetingCapability::default();
        let labelled = |id: &str| json!({"meetingCapability": {"sensitivityLabelId": id}});
        assert!(state.apply(&labelled(LABEL)));
        assert!(state.apply(&json!({"meetingCapability": {"lockMeeting": true}})));
        assert_eq!(
            state.sensitivity_label.map(|id| id.to_string()).as_deref(),
            Some(LABEL)
        );
        assert!(state.apply(&labelled("00000000-0000-0000-0000-000000000000")));
        assert_eq!(state.sensitivity_label, None);
    }

    #[test]
    fn the_capability_reads_the_recording_and_transcription_rights() {
        let mut state = MeetingCapability::default();
        assert_eq!(
            state.recorder_option,
            RecorderOption::OrganizersAndPresenters
        );
        assert_eq!(
            (state.allow_cloud_recording, state.allow_transcription),
            (None, None)
        );
        let update = json!({"meetingDetails": {"meetingCapability": {"recorderOption": "OrganizerAndCoOrganizersOnly", "allowCloudRecording": false, "allowTranscription": true}}});
        assert!(state.apply(&update));
        assert_eq!(state.recorder_option, RecorderOption::OrganizersOnly);
        assert_eq!(
            (state.allow_cloud_recording, state.allow_transcription),
            (Some(false), Some(true))
        );
        assert!(state.apply(&json!({"meetingCapability": {"recorderOption": "None"}})));
        assert_eq!(state.recorder_option, RecorderOption::Nobody);
        assert_eq!(state.allow_cloud_recording, Some(false));
        assert!(state.apply(
            &json!({"meetingCapability": {"recorderOption": "OrganizersAndPresentersOnly"}})
        ));
        assert_eq!(
            state.recorder_option,
            RecorderOption::OrganizersAndPresenters
        );
    }

    #[test]
    fn the_live_service_reports_mic_and_camera_off_as_one_value() {
        let mut state = MeetingCapability::default();
        assert!(state.apply(&json!({"meetingCapability": {"attendeeRestrictions": "DisableAv"}})));
        assert!(state.attendee_mic_off && state.attendee_camera_off);
    }

    #[test]
    fn a_mic_is_allowed_unless_blocked_or_the_meeting_blocks_everyone() {
        let none = AttendeeLimits::default();
        assert!(modality_allowed(
            Modality::Mic,
            capability(false, false),
            &none
        ));
        assert!(!modality_allowed(
            Modality::Mic,
            capability(true, false),
            &none
        ));
        assert!(modality_allowed(
            Modality::Mic,
            capability(true, false),
            &limits_with(false, true)
        ));
        assert!(!modality_allowed(
            Modality::Mic,
            capability(false, false),
            &limits_with(true, false)
        ));
        assert!(modality_allowed(
            Modality::Camera,
            capability(true, false),
            &none
        ));
    }

    #[test]
    fn disabling_one_mic_publishes_a_restriction_or_drops_the_release() {
        let open = capability(false, false);
        assert_eq!(
            modality_steps(Modality::Mic, false, open, &AttendeeLimits::default()),
            vec![StateStep::Publish("attendeeAudioRestricted")]
        );
        let closed = capability(true, false);
        assert_eq!(
            modality_steps(Modality::Mic, false, closed, &limits_with(false, true)),
            vec![StateStep::Remove("released-1".into())]
        );
        assert!(
            modality_steps(Modality::Mic, false, closed, &AttendeeLimits::default()).is_empty()
        );
        assert!(modality_steps(Modality::Mic, false, open, &limits_with(true, false)).is_empty());
    }

    #[test]
    fn allowing_one_mic_removes_the_restriction_or_publishes_a_release() {
        let open = capability(false, false);
        assert_eq!(
            modality_steps(Modality::Mic, true, open, &limits_with(true, false)),
            vec![StateStep::Remove("blocked-1".into())]
        );
        let closed = capability(true, false);
        assert_eq!(
            modality_steps(Modality::Mic, true, closed, &AttendeeLimits::default()),
            vec![StateStep::Publish("attendeeModalitiesUnrestricted")]
        );
        assert_eq!(
            modality_steps(
                Modality::Camera,
                true,
                capability(false, true),
                &AttendeeLimits::default()
            ),
            vec![StateStep::Publish("attendeeVideoUnrestricted")]
        );
        assert!(modality_steps(Modality::Mic, true, open, &AttendeeLimits::default()).is_empty());
    }

    #[test]
    fn the_meeting_says_whether_names_can_be_changed() {
        let mut capability = MeetingCapability::default();
        assert!(!capability.renaming);
        assert!(
            capability.apply(&json!({"meetingCapability": {"enableParticipantRenaming": true}}))
        );
        assert!(capability.renaming);
        capability.apply(&json!({"meetingCapability": {}}));
        assert!(capability.renaming);
    }

    #[test]
    fn a_name_without_an_answer_is_given_up_after_45_seconds() {
        let request = RenameRequest {
            name: "Annie".into(),
            sent: Instant::now(),
        };
        assert!(!request.is_overdue(request.sent + Duration::from_secs(44)));
        assert!(request.is_overdue(request.sent + Duration::from_secs(45)));
    }

    #[test]
    fn a_refused_name_is_told_from_an_accepted_one() {
        let answer = |code: i64| {
            json!({"operationId": "o", "participantInfos": [{
                "participant": {"id": "8:orgid:me", "key": "displayNameOverride"},
                "transactionEnd": {"code": code, "subCode": 0, "phrase": ""},
            }]})
        };
        assert!(!rename_refused(&answer(0)));
        assert!(!rename_refused(&answer(200)));
        assert!(rename_refused(&answer(403)));
        assert!(!rename_refused(&json!({})));
    }
}
