use serde_json::{Value, json};
use session::{Method, Request, SPACES, Scope, Session};

use crate::co_organizers::{
    CO_ORGANIZERS, CoOrganizers, OptionPerson, PEOPLE, SPECIFIED_PRESENTERS, people_in,
};
use crate::error::{Error, Result};
use crate::interpreters::{INTERPRETATION, Interpreters};
use crate::organizer::restrictions_value;
use crate::signaling::{CHATSVC_REGION, MeetingTarget};
use crate::whiteboard::encoded;

const OPTIONS_SCOPE: &str = "user_impersonation";
const READ_HOST: &str = "https://teams.microsoft.com";
const LIVE_HOST: &str = "https://teams.cloud.microsoft";
const AUTO_ADMITTED: &str = "AutoAdmittedUsers";
const PRESENTER: &str = "PresenterOption";
const GREEN_ROOM: &str = "StagingRoomEnabled";
const RESTRICTIONS: &str = "AttendeeRestrictions";
const MEETING_CHAT: &str = "AllowMeetingChat";
const REACTIONS: &str = "AllowTeamsMeetingReactions";
const AUTO_RECORD: &str = "AutoRecordAndTranscribeMode";
const RECORD_ON: &str = "AutoRecordingAndTranscription";
const RECORD_OFF: &str = "Off";
const ADMIT_FROM_LOBBY: &str = "UsersCanAdmitFromLobby";
const PHONE_BYPASS: &str = "AllowPstnUsersToBypassLobby";
const ANNOUNCE_PHONE: &str = "EntryExitAnnouncementsEnabled";
const RECORDING_ACCESS: &str = "WhoCanAccessTranscriptAndRecording";
const QUESTIONS: &str = "YammerQNAEnabled";
const ATTENDANCE_REPORT: &str = "AttendanceReportEnabled";
const FACILITATOR: &str = "IsGroupCopilotEnabled";
const SENSITIVITY_LABEL: &str = "SelectedSensitivityLabel";
const SENSITIVITY_LABELS: &str = "SensitivityLabelList";
const LIST: &str = "List";
const BOOLEAN: &str = "Boolean";
const BIT_MASK: &str = "BitMask";

pub const BYPASS_CHOICES: [(&str, &str); 6] = [
    ("Everyone", "Everyone"),
    (
        "EveryoneInSameAndFederatedCompany",
        "People in my org and trusted orgs",
    ),
    ("EveryoneInCompany", "People in my org"),
    (
        "EveryoneInCompanyExcludingGuests",
        "People in my org, no guests",
    ),
    ("InvitedUsers", "People I invite"),
    ("OrganizerOnly", "Only me"),
];
pub const PRESENTER_CHOICES: [(&str, &str); 3] = [
    ("Everyone", "Everyone"),
    ("EveryoneInCompany", "People in my org"),
    ("OrganizerOnly", "Only me"),
];
pub const CHAT_CHOICES: [(&str, &str); 3] = [
    ("Enabled", "On"),
    ("InMeeting", "In-meeting only"),
    ("Disabled", "Off"),
];
pub const ADMIT_CHOICES: [(&str, &str); 2] = [
    (
        "OrganizersAndPresentersOnly",
        "Organizers, co-organizers, and presenters",
    ),
    (
        "OrganizerAndCoOrganizersOnly",
        "Organizers and co-organizers",
    ),
];
pub const RECORDING_ACCESS_CHOICES: [(&str, &str); 2] = [
    ("Default", "Everyone"),
    ("OrganizersAndCoOrganizers", "Organizers and co-organizers"),
];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LabelChoice {
    /// Empty for no label.
    pub id: String,
    pub name: String,
    pub parent: Option<String>,
    /// The higher, the more sensitive.
    pub priority: i64,
}

impl LabelChoice {
    /// Teams writes the group in front of a label in it.
    pub fn title(&self) -> String {
        match &self.parent {
            Some(parent) => format!("{parent} \\ {}", self.name),
            None => self.name.clone(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelOption {
    pub current: LabelChoice,
    pub choices: Vec<LabelChoice>,
    /// Why the user picked a less sensitive label, when the organization asks for it.
    pub lowering_reason: Option<String>,
}

/// The label picked before the meeting exists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelPick {
    pub label: LabelChoice,
    pub lowering_reason: Option<String>,
    /// The organization's default, which the user left as it was.
    pub preset: bool,
}

/// Teams stands for "no label" with an empty id or with zeros.
fn no_label(id: &str) -> bool {
    id.chars().all(|letter| matches!(letter, '0' | '-'))
}

impl LabelOption {
    fn from_option(option: &Value) -> Option<LabelOption> {
        let choice = |label: &Value, parent: Option<&str>| {
            Some(LabelChoice {
                id: label["id"].as_str().unwrap_or_default().to_owned(),
                name: label["name"].as_str()?.to_owned(),
                parent: parent.map(str::to_owned),
                priority: label["priority"].as_i64().unwrap_or_default(),
            })
        };
        let mut choices = Vec::new();
        for label in option["values"].as_array()? {
            match label["subLabels"].as_array().filter(|sub| !sub.is_empty()) {
                Some(sub) => choices.extend(
                    sub.iter()
                        .filter_map(|child| choice(child, label["name"].as_str())),
                ),
                None => choices.extend(choice(label, None)),
            }
        }
        let current = &option["currentValue"];
        let id = current["id"].as_str().unwrap_or_default();
        let current = choices
            .iter()
            .find(|choice| choice.id == id)
            .cloned()
            .unwrap_or_else(|| LabelChoice {
                id: id.to_owned(),
                name: current["name"].as_str().unwrap_or_default().to_owned(),
                parent: None,
                priority: current["priority"].as_i64().unwrap_or_default(),
            });
        Some(LabelOption {
            current,
            choices,
            lowering_reason: None,
        })
    }

    fn pick(&mut self, pick: &LabelPick) {
        let same = |choice: &&LabelChoice| {
            choice.id.eq_ignore_ascii_case(&pick.label.id)
                || (no_label(&choice.id) && no_label(&pick.label.id))
        };
        if same(&&self.current) {
            return;
        }
        self.current = self
            .choices
            .iter()
            .find(same)
            .unwrap_or(&pick.label)
            .clone();
        self.lowering_reason = pick.lowering_reason.clone();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MeetingOptions {
    pub bypass_lobby: String,
    pub presenters: String,
    pub attendee_mic: bool,
    pub attendee_camera: bool,
    pub meeting_chat: String,
    pub reactions: bool,
    pub record_automatically: bool,
    /// The options from here on are `None` when Teams does not offer them for this meeting.
    pub admit_from_lobby: Option<String>,
    pub phone_bypasses_lobby: Option<bool>,
    pub announce_phone: Option<bool>,
    pub recording_access: Option<String>,
    pub questions: Option<bool>,
    pub attendance_report: Option<bool>,
    /// Presenters meet first and one of them starts the meeting for the attendees.
    pub green_room: Option<bool>,
    pub facilitator: Option<bool>,
    pub sensitivity_label: Option<LabelOption>,
    pub co_organizers: Option<CoOrganizers>,
    /// Who is a co-organizer, also when the user cannot change that.
    pub current_co_organizers: Vec<OptionPerson>,
    /// The presenters, when the organizer picked them one by one.
    pub specified_presenters: Vec<OptionPerson>,
    pub interpreters: Option<Interpreters>,
    record_mode: String,
}

/// What the organizer picked before the meeting exists. `None` keeps what Teams gives a new
/// meeting, which depends on the policies of the organization and cannot be read in advance.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OptionPicks {
    pub sensitivity_label: Option<LabelPick>,
    pub bypass_lobby: Option<&'static str>,
    pub presenters: Option<&'static str>,
    pub attendee_mic: Option<bool>,
    pub attendee_camera: Option<bool>,
    pub meeting_chat: Option<&'static str>,
    pub reactions: Option<bool>,
    pub record_automatically: Option<bool>,
    pub facilitator: Option<bool>,
}

impl OptionPicks {
    pub fn is_empty(&self) -> bool {
        *self == OptionPicks::default()
    }

    /// The requests that turn the options of the new meeting into the picked ones.
    pub fn writes(&self, current: &MeetingOptions) -> Vec<OptionWrite> {
        let mut edited = current.clone();
        if let (Some(option), Some(pick)) = (&mut edited.sensitivity_label, &self.sensitivity_label)
        {
            option.pick(pick);
        }
        let set = |field: &mut String, pick: Option<&str>| {
            if let Some(pick) = pick {
                *field = pick.to_owned();
            }
        };
        set(&mut edited.bypass_lobby, self.bypass_lobby);
        set(&mut edited.presenters, self.presenters);
        set(&mut edited.meeting_chat, self.meeting_chat);
        let switch = |field: &mut bool, pick: Option<bool>| *field = pick.unwrap_or(*field);
        switch(&mut edited.attendee_mic, self.attendee_mic);
        switch(&mut edited.attendee_camera, self.attendee_camera);
        switch(&mut edited.reactions, self.reactions);
        switch(&mut edited.record_automatically, self.record_automatically);
        if let (Some(field), Some(pick)) = (&mut edited.facilitator, self.facilitator) {
            *field = pick;
        }
        current.changes(&edited)
    }

    /// The user picked a label, and Teams does not offer labels for this meeting.
    fn label_is_lost(&self, current: &MeetingOptions) -> bool {
        current.sensitivity_label.is_none()
            && (self.sensitivity_label.as_ref())
                .is_some_and(|pick| !pick.preset && !no_label(&pick.label.id))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OptionWrite {
    pub name: &'static str,
    pub kind: &'static str,
    pub value: Value,
}

impl OptionWrite {
    pub fn restrictions(mic_off: bool, camera_off: bool) -> OptionWrite {
        OptionWrite {
            name: RESTRICTIONS,
            kind: BIT_MASK,
            value: json!(restrictions_value(mic_off, camera_off)),
        }
    }

    pub fn body(&self) -> Value {
        let mut option = json!({"name": self.name, "type": self.kind, "isRecommended": null});
        let fields: &[&str] = match self.kind {
            PEOPLE => &["selectedPeople", "maxPeopleSelectionAllowed"],
            INTERPRETATION => &["currentValue", "interpreters"],
            _ => &[],
        };
        for name in fields {
            if let Some(value) = self.value.get(name) {
                option[name] = value.clone();
            }
        }
        if fields.is_empty() {
            option["currentValue"] = self.value.clone();
        }
        json!({"options": [option]})
    }
}

fn parse_bool(value: &Value) -> Option<bool> {
    value
        .as_bool()
        .or_else(|| value.as_str().map(|text| text.eq_ignore_ascii_case("true")))
}

impl MeetingOptions {
    pub fn from_response(body: &Value) -> Option<MeetingOptions> {
        let options = body["options"].as_array()?;
        let current = |name: &str| {
            options
                .iter()
                .find(|option| option["name"].as_str() == Some(name))
                .map(|option| &option["currentValue"])
        };
        let text = |name: &str| current(name).and_then(Value::as_str).map(str::to_owned);
        let flag = |name: &str| current(name).and_then(parse_bool);
        let offered = |name: &&str| {
            options.iter().any(|option| {
                option["name"].as_str() == Some(*name)
                    && ["isDisabled", "isLocked"]
                        .iter()
                        .all(|key| parse_bool(&option[*key]) != Some(true))
            })
        };
        let offered_text = |name| Some(name).filter(offered).and_then(text);
        let offered_flag = |name| Some(name).filter(offered).and_then(flag);
        let selected = |name: &str| {
            let option = options.iter().find(|option| option["name"] == name);
            option.map_or_else(Vec::new, |option| {
                people_in(&option["selectedPeople"]).collect()
            })
        };
        let restrictions = text(RESTRICTIONS).unwrap_or_default();
        let record_mode = text(AUTO_RECORD).unwrap_or_else(|| RECORD_OFF.to_owned());
        Some(MeetingOptions {
            bypass_lobby: text(AUTO_ADMITTED)?,
            presenters: text(PRESENTER)?,
            attendee_mic: !restrictions.contains("DisableAudio"),
            attendee_camera: !restrictions.contains("DisableVideo"),
            meeting_chat: text(MEETING_CHAT)?,
            reactions: flag(REACTIONS).unwrap_or(true),
            record_automatically: record_mode == RECORD_ON,
            admit_from_lobby: offered_text(ADMIT_FROM_LOBBY),
            phone_bypasses_lobby: offered_flag(PHONE_BYPASS),
            announce_phone: offered_flag(ANNOUNCE_PHONE),
            recording_access: offered_text(RECORDING_ACCESS),
            questions: offered_flag(QUESTIONS),
            attendance_report: offered_flag(ATTENDANCE_REPORT),
            green_room: offered_flag(GREEN_ROOM),
            facilitator: offered_flag(FACILITATOR),
            sensitivity_label: options
                .iter()
                .find(|option| option["name"] == SENSITIVITY_LABEL)
                .filter(|option| option["isDisabled"] != true && option["isLocked"] != true)
                .and_then(LabelOption::from_option),
            co_organizers: CoOrganizers::from_response(body),
            current_co_organizers: selected(CO_ORGANIZERS),
            specified_presenters: selected(SPECIFIED_PRESENTERS),
            interpreters: Interpreters::from_response(body),
            record_mode,
        })
    }

    pub fn changes(&self, edited: &MeetingOptions) -> Vec<OptionWrite> {
        let mut writes = Vec::new();
        // The label first: it can lock or set the other options.
        if let (Some(before), Some(after)) = (&self.sensitivity_label, &edited.sensitivity_label)
            && before.current.id != after.current.id
        {
            let mut value = json!({"name": after.current.name, "id": after.current.id});
            if let Some(reason) = &after.lowering_reason {
                value["downgradeLabelJustification"] = json!(reason);
            }
            writes.push(OptionWrite {
                name: SENSITIVITY_LABEL,
                kind: SENSITIVITY_LABELS,
                value,
            });
        }
        // Teams refuses a green room while everybody may present, so it goes off before the
        // presenters change and on after that.
        let green_room = (edited.has_green_room())
            .filter(|on| self.has_green_room().is_some_and(|before| before != *on))
            .map(|on| OptionWrite {
                name: GREEN_ROOM,
                kind: BOOLEAN,
                value: json!(on),
            });
        let goes_on = edited.has_green_room() == Some(true);
        if !goes_on {
            writes.extend(green_room.clone());
        }
        let mut list = |name: &'static str, before: &str, after: &str| {
            if before != after {
                writes.push(OptionWrite {
                    name,
                    kind: LIST,
                    value: json!(after),
                });
            }
        };
        list(AUTO_ADMITTED, &self.bypass_lobby, &edited.bypass_lobby);
        list(PRESENTER, &self.presenters, &edited.presenters);
        list(MEETING_CHAT, &self.meeting_chat, &edited.meeting_chat);
        for (name, before, after) in [
            (
                ADMIT_FROM_LOBBY,
                &self.admit_from_lobby,
                &edited.admit_from_lobby,
            ),
            (
                RECORDING_ACCESS,
                &self.recording_access,
                &edited.recording_access,
            ),
        ] {
            if let (Some(before), Some(after)) = (before, after) {
                list(name, before, after);
            }
        }
        if self.record_automatically != edited.record_automatically {
            let mode = if edited.record_automatically {
                RECORD_ON
            } else {
                RECORD_OFF
            };
            writes.push(OptionWrite {
                name: AUTO_RECORD,
                kind: LIST,
                value: json!(mode),
            });
        }
        for (name, before, after) in [
            (REACTIONS, Some(self.reactions), Some(edited.reactions)),
            (
                PHONE_BYPASS,
                self.phone_bypasses_lobby,
                edited.phone_bypasses_lobby,
            ),
            (ANNOUNCE_PHONE, self.announce_phone, edited.announce_phone),
            (QUESTIONS, self.questions, edited.questions),
            (
                ATTENDANCE_REPORT,
                self.attendance_report,
                edited.attendance_report,
            ),
            (FACILITATOR, self.facilitator, edited.facilitator),
        ] {
            if let (Some(before), Some(after)) = (before, after)
                && before != after
            {
                writes.push(OptionWrite {
                    name,
                    kind: BOOLEAN,
                    value: json!(after),
                });
            }
        }
        if (self.attendee_mic, self.attendee_camera)
            != (edited.attendee_mic, edited.attendee_camera)
        {
            writes.push(OptionWrite::restrictions(
                !edited.attendee_mic,
                !edited.attendee_camera,
            ));
        }
        if goes_on {
            writes.extend(green_room);
        }
        let co_organizers = match (&self.co_organizers, &edited.co_organizers) {
            (Some(before), Some(after)) => after.write(before),
            _ => None,
        };
        let interpreters = match (&self.interpreters, &edited.interpreters) {
            (Some(before), Some(after)) => after.write(before),
            _ => None,
        };
        // Nobody has two roles, so an interpreter gives up that one before getting the other.
        let interpreted = (&self.interpreters, &edited.co_organizers);
        if matches!(interpreted, (Some(before), Some(after)) if before.has_one_of(&after.chosen)) {
            writes.extend(interpreters.into_iter().chain(co_organizers));
        } else {
            writes.extend(co_organizers.into_iter().chain(interpreters));
        }
        writes
    }

    /// A green room needs a known group of presenters.
    pub fn allows_green_room(&self) -> bool {
        matches!(
            self.presenters.as_str(),
            "SpecifiedPeople" | "OrganizerOnly"
        )
    }

    /// Whether the green room is on. What the user picked counts only with fitting presenters.
    pub fn has_green_room(&self) -> Option<bool> {
        self.green_room.map(|on| on && self.allows_green_room())
    }

    /// Somebody who becomes a co-organizer does not interpret any more.
    pub fn choose_co_organizers(&mut self, people: CoOrganizers) {
        if let Some(interpreters) = &mut self.interpreters {
            interpreters.take_out(&people.chosen);
        }
        self.co_organizers = Some(people);
    }

    /// Whether nothing is half filled in compared to `before`.
    pub fn is_ready(&self, before: &MeetingOptions) -> bool {
        match (&before.interpreters, &self.interpreters) {
            (Some(before), Some(after)) => after.is_ready(before),
            _ => true,
        }
    }

    /// The label is less sensitive than in `before`, and the user gave no reason yet.
    pub fn lowers_label_without_reason(&self, before: &MeetingOptions) -> bool {
        match (&before.sensitivity_label, &self.sensitivity_label) {
            (Some(before), Some(after)) => {
                after.current.priority < before.current.priority && after.lowering_reason.is_none()
            }
            _ => false,
        }
    }

    pub fn attendees_off(&self) -> (bool, bool) {
        (!self.attendee_mic, !self.attendee_camera)
    }

    pub fn record_mode(&self) -> &str {
        &self.record_mode
    }
}

fn coordinates(target: &MeetingTarget) -> String {
    format!(
        "{}/{}/{}",
        encoded(&target.tenant_id),
        encoded(&target.organizer_id),
        encoded(&target.thread_id)
    )
}

pub fn read_url(target: &MeetingTarget) -> String {
    format!(
        "{READ_HOST}/api/mt/{CHATSVC_REGION}//beta/meetings/v1/options/{}/0?monarch=true",
        coordinates(target)
    )
}

pub fn write_url(target: &MeetingTarget) -> String {
    format!(
        "{LIVE_HOST}/api/mt/{CHATSVC_REGION}/beta/meetings/v1/options/{}/0/0?monarch=true",
        coordinates(target)
    )
}

pub fn facilitator_url(user_id: &str, thread_id: &str) -> String {
    format!(
        "{LIVE_HOST}/api/mt/{CHATSVC_REGION}/beta/meetings/v1/facilitator/options/{}/{}/0?monarch=true",
        encoded(user_id),
        encoded(thread_id)
    )
}

pub fn facilitator_body(enabled: bool) -> Value {
    json!({
        "options": [{
            "name": FACILITATOR,
            "type": BOOLEAN,
            "currentValue": enabled,
        }]
    })
}

fn with_headers(mut request: Request, caller: &str) -> Request {
    request.headers.extend([
        ("X-Ms-Migration".to_owned(), "True".to_owned()),
        ("x-ms-client-caller".to_owned(), caller.to_owned()),
        (
            "X-MS-Request-Id".to_owned(),
            uuid::Uuid::new_v4().to_string(),
        ),
    ]);
    request
}

fn scope() -> Scope {
    Scope::new(SPACES, OPTIONS_SCOPE)
}

pub async fn fetch(session: &Session, target: &MeetingTarget) -> Result<MeetingOptions> {
    let url = chatsvc::endpoints::resolve(session)
        .await
        .rewrite_url(&read_url(target));
    let request = with_headers(Request::get(url), "meeting-options-dialog");
    let response = session.send(request, &scope()).await?;
    MeetingOptions::from_response(&response.body).ok_or_else(|| {
        Error::Signaling("meeting options answer without the expected options".into())
    })
}

/// One request for each change, then the options as the service has them now.
pub async fn save(
    session: &Session,
    target: &MeetingTarget,
    changes: &[OptionWrite],
) -> Result<MeetingOptions> {
    for change in changes {
        write(session, target, change).await?;
    }
    fetch(session, target).await
}

/// Tries every pick, also when the service refuses one: a policy can lock a single option.
pub async fn save_picks(
    session: &Session,
    target: &MeetingTarget,
    current: &MeetingOptions,
    picks: &OptionPicks,
) -> Result<()> {
    let mut outcome = match picks.label_is_lost(current) {
        true => Err(Error::Signaling(
            "this meeting takes no sensitivity label".into(),
        )),
        false => Ok(()),
    };
    for change in picks.writes(current) {
        let written = write(session, target, &change).await;
        outcome = outcome.and(written);
    }
    outcome
}

pub fn write_failed(body: &Value) -> bool {
    body["success"].as_bool() == Some(false)
        || body["options"].as_array().is_some_and(|options| {
            options
                .iter()
                .any(|option| option["success"].as_bool() == Some(false))
        })
}

async fn post(session: &Session, raw_url: String, body: Value, name: &str) -> Result<Value> {
    let url = chatsvc::endpoints::resolve(session)
        .await
        .rewrite_url(&raw_url);
    let mut request = with_headers(
        Request::with_body(Method::Post, url, body),
        "meeting-options-dialog",
    );
    request
        .headers
        .push(("x-ms-test-user".to_owned(), "False".to_owned()));
    let response = session.send(request, &scope()).await?;
    if write_failed(&response.body) {
        return Err(Error::Signaling(format!("the service refused {name}")));
    }
    Ok(response.body)
}

pub async fn write(session: &Session, target: &MeetingTarget, change: &OptionWrite) -> Result<()> {
    post(session, write_url(target), change.body(), change.name).await?;
    Ok(())
}

pub async fn set_facilitator(
    session: &Session,
    target: &MeetingTarget,
    enabled: bool,
) -> Result<bool> {
    let body = post(
        session,
        facilitator_url(&target.organizer_id, &target.thread_id),
        facilitator_body(enabled),
        FACILITATOR,
    )
    .await?;
    let current = body["options"]
        .as_array()
        .and_then(|options| {
            options
                .iter()
                .find(|option| option["name"].as_str() == Some(FACILITATOR))
        })
        .and_then(|option| parse_bool(&option["currentValue"]));
    Ok(current.unwrap_or(enabled))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> MeetingTarget {
        MeetingTarget {
            thread_id: "19:meeting_abc@thread.v2".into(),
            message_id: None,
            tenant_id: "00000000-0000-0000-0000-000000000001".into(),
            organizer_id: "00000000-0000-0000-0000-000000000002".into(),
            meeting_data: None,
        }
    }

    fn option(name: &str, kind: &str, value: Value) -> Value {
        json!({"name": name, "type": kind, "currentValue": value, "category": "x", "isDisabled": false})
    }

    fn response() -> Value {
        json!({"options": [
            option("AutoAdmittedUsers", "List", json!("EveryoneInCompany")),
            option("PresenterOption", "List", json!("Everyone")),
            option("AttendeeRestrictions", "BitMask", json!("DisableAudio")),
            option("AllowMeetingChat", "List", json!("InMeeting")),
            option("AllowTeamsMeetingReactions", "Boolean", json!(true)),
            option("AutoRecordAndTranscribeMode", "List", json!("AutoTranscriptionOnly")),
        ], "meetingDetails": {"title": "Standup"}})
    }

    #[test]
    fn the_read_url_keeps_the_double_slash_and_the_write_url_adds_a_zero() {
        assert_eq!(
            read_url(&target()),
            "https://teams.microsoft.com/api/mt/emea//beta/meetings/v1/options/00000000-0000-0000-0000-000000000001/00000000-0000-0000-0000-000000000002/19%3Ameeting_abc%40thread.v2/0?monarch=true"
        );
        assert_eq!(
            write_url(&target()),
            "https://teams.cloud.microsoft/api/mt/emea/beta/meetings/v1/options/00000000-0000-0000-0000-000000000001/00000000-0000-0000-0000-000000000002/19%3Ameeting_abc%40thread.v2/0/0?monarch=true"
        );
    }

    #[test]
    fn the_read_answer_becomes_the_dialog_fields() {
        let options = MeetingOptions::from_response(&response()).unwrap();
        assert_eq!(options.bypass_lobby, "EveryoneInCompany");
        assert_eq!(options.presenters, "Everyone");
        assert!(!options.attendee_mic);
        assert!(options.attendee_camera);
        assert_eq!(options.meeting_chat, "InMeeting");
        assert!(options.reactions);
        assert!(!options.record_automatically);
        assert_eq!(options.record_mode(), "AutoTranscriptionOnly");
        assert!(MeetingOptions::from_response(&json!({"options": []})).is_none());
    }

    #[test]
    fn a_new_meeting_gets_only_the_picks_it_does_not_have_yet() {
        let current = MeetingOptions::from_response(&response()).unwrap();
        assert!(OptionPicks::default().is_empty());
        assert!(OptionPicks::default().writes(&current).is_empty());
        let picks = OptionPicks {
            bypass_lobby: Some("OrganizerOnly"),
            presenters: Some("Everyone"),
            attendee_camera: Some(false),
            ..Default::default()
        };
        assert!(!picks.is_empty());
        let writes: Vec<_> = picks
            .writes(&current)
            .into_iter()
            .map(|write| (write.name, write.value))
            .collect();
        // The mic of attendees was off already and stays off, and both share one value.
        assert_eq!(
            writes,
            [
                ("AutoAdmittedUsers", json!("OrganizerOnly")),
                (
                    "AttendeeRestrictions",
                    json!(restrictions_value(true, true))
                ),
            ]
        );
    }

    #[test]
    fn only_changed_options_are_written() {
        let before = MeetingOptions::from_response(&response()).unwrap();
        assert!(before.changes(&before.clone()).is_empty());
        let edited = MeetingOptions {
            bypass_lobby: "OrganizerOnly".into(),
            meeting_chat: "Disabled".into(),
            record_automatically: true,
            reactions: false,
            attendee_mic: true,
            attendee_camera: false,
            ..before.clone()
        };
        let writes = before.changes(&edited);
        let names: Vec<&str> = writes.iter().map(|write| write.name).collect();
        assert_eq!(
            names,
            [
                "AutoAdmittedUsers",
                "AllowMeetingChat",
                "AutoRecordAndTranscribeMode",
                "AllowTeamsMeetingReactions",
                "AttendeeRestrictions"
            ]
        );
        assert_eq!(writes[2].value, json!("AutoRecordingAndTranscription"));
        assert_eq!(writes[4].value, json!("DisableVideo"));
    }

    #[test]
    fn an_option_teams_does_not_offer_is_neither_shown_nor_written() {
        let mut body = response();
        let without = MeetingOptions::from_response(&body).unwrap();
        assert_eq!(without.admit_from_lobby, None);
        assert_eq!(without.questions, None);

        let mut disabled = option("AttendanceReportEnabled", "Boolean", json!(true));
        disabled["isDisabled"] = json!(true);
        let mut locked = option("StagingRoomEnabled", "Boolean", json!(true));
        locked["isLocked"] = json!(true);
        body["options"].as_array_mut().unwrap().extend([
            option(
                "UsersCanAdmitFromLobby",
                "List",
                json!("OrganizersAndPresentersOnly"),
            ),
            option("YammerQNAEnabled", "Boolean", json!(false)),
            disabled,
            locked,
        ]);
        let options = MeetingOptions::from_response(&body).unwrap();
        assert_eq!(options.questions, Some(false));
        assert_eq!(options.attendance_report, None);
        assert_eq!(options.green_room, None);
        let edited = MeetingOptions {
            admit_from_lobby: Some("OrganizerAndCoOrganizersOnly".into()),
            questions: Some(true),
            ..options.clone()
        };
        let written: Vec<_> = options
            .changes(&edited)
            .into_iter()
            .map(|write| (write.name, write.kind, write.value))
            .collect();
        assert_eq!(
            written,
            [
                (
                    "UsersCanAdmitFromLobby",
                    "List",
                    json!("OrganizerAndCoOrganizersOnly")
                ),
                ("YammerQNAEnabled", "Boolean", json!(true)),
            ]
        );
    }

    #[test]
    fn the_green_room_is_never_on_while_everybody_may_present() {
        let mut body = response();
        assert_eq!(
            MeetingOptions::from_response(&body).unwrap().green_room,
            None
        );
        (body["options"].as_array_mut().unwrap()).push(option(
            "StagingRoomEnabled",
            "Boolean",
            json!(false),
        ));
        let open = MeetingOptions::from_response(&body).unwrap();
        assert!(!open.allows_green_room());
        let mut closed = open.clone();
        closed.presenters = "OrganizerOnly".into();
        assert!(closed.allows_green_room());
        closed.green_room = Some(true);
        let written = |before: &MeetingOptions, after: &MeetingOptions| -> Vec<_> {
            (before.changes(after).into_iter())
                .map(|write| (write.name, write.value))
                .collect()
        };
        assert_eq!(
            written(&open, &closed),
            [
                ("PresenterOption", json!("OrganizerOnly")),
                ("StagingRoomEnabled", json!(true)),
            ]
        );
        let picks = OptionPicks {
            presenters: Some("Everyone"),
            ..Default::default()
        };
        let writes: Vec<_> = picks.writes(&closed).iter().map(|w| w.name).collect();
        assert_eq!(writes, ["StagingRoomEnabled", "PresenterOption"]);
        let mut there_and_back = closed.clone();
        there_and_back.presenters = "Everyone".into();
        assert_eq!(there_and_back.has_green_room(), Some(false));
        there_and_back.presenters = "SpecifiedPeople".into();
        assert_eq!(there_and_back.has_green_room(), Some(true));
    }

    #[test]
    fn a_sensitivity_label_is_picked_from_the_labels_of_the_organization() {
        let label = |id: &str, name: &str| json!({"id": id, "name": name});
        let mut group = label("g", "Internal");
        group["subLabels"] = json!([label("s", "Staff only")]);
        let mut offered = option(
            "SelectedSensitivityLabel",
            "SensitivityLabelList",
            label("p", "Public"),
        );
        offered["values"] = json!([label("p", "Public"), group]);
        let read = |offered: &Value| {
            let mut body = response();
            body["options"]
                .as_array_mut()
                .unwrap()
                .push(offered.clone());
            MeetingOptions::from_response(&body).unwrap()
        };
        let options = read(&offered);
        let mut edited = options.clone();
        let picked = edited.sensitivity_label.as_mut().unwrap();
        let titles: Vec<_> = picked.choices.iter().map(LabelChoice::title).collect();
        assert_eq!(titles, ["Public", "Internal \\ Staff only"]);
        picked.current = picked.choices[1].clone();
        assert_eq!(
            options.changes(&edited),
            [OptionWrite {
                name: "SelectedSensitivityLabel",
                kind: "SensitivityLabelList",
                value: json!({"name": "Staff only", "id": "s"}),
            }]
        );
        let pick = |id: &str, preset| OptionPicks {
            sensitivity_label: Some(LabelPick {
                label: LabelChoice {
                    id: id.into(),
                    ..Default::default()
                },
                lowering_reason: Some("Not needed".into()),
                preset,
            }),
            ..Default::default()
        };
        assert_eq!(pick("P", false).writes(&options), [], "it has the label");
        assert_eq!(
            pick("s", false).writes(&options)[0].value,
            json!({"name": "Staff only", "id": "s", "downgradeLabelJustification": "Not needed"})
        );
        let unlabelled = MeetingOptions::from_response(&response()).unwrap();
        assert!(pick("s", false).label_is_lost(&unlabelled));
        assert!(!pick("s", true).label_is_lost(&unlabelled), "not picked");
        assert!(!pick("", false).label_is_lost(&unlabelled));
        assert!(!pick("s", false).label_is_lost(&options));
        offered["currentValue"] = Value::Null;
        assert_eq!(read(&offered).sensitivity_label.unwrap().current.id, "");
        offered["isLocked"] = json!(true);
        assert_eq!(read(&offered).sensitivity_label, None);
    }

    #[test]
    fn a_write_sends_one_option_in_the_captured_shape() {
        let write = OptionWrite {
            name: "AllowMeetingChat",
            kind: "List",
            value: json!("Disabled"),
        };
        assert_eq!(
            write.body(),
            json!({"options": [{"name": "AllowMeetingChat", "type": "List", "currentValue": "Disabled", "isRecommended": null}]})
        );
        assert_eq!(
            OptionWrite::restrictions(true, true).body()["options"][0]["currentValue"],
            "DisableAudio,DisableVideo"
        );
        assert_eq!(
            OptionWrite::restrictions(false, false).value,
            json!("UnRestricted")
        );
    }

    #[test]
    fn a_refused_write_is_told_apart_from_an_accepted_one() {
        assert!(!write_failed(
            &json!({"success": true, "options": [{"success": true}]})
        ));
        assert!(write_failed(&json!({"success": false})));
        assert!(write_failed(
            &json!({"success": true, "options": [{"success": false}]})
        ));
    }

    #[test]
    fn facilitator_is_present_only_when_exposed_and_enabled_and_writes_boolean() {
        let unlicensed = MeetingOptions::from_response(&response()).unwrap();
        assert_eq!(unlicensed.facilitator, None);
        // Picking facilitator on an unlicensed meeting produces no write.
        let pick = OptionPicks {
            facilitator: Some(true),
            ..Default::default()
        };
        assert!(pick.writes(&unlicensed).is_empty());

        // Disabled by tenant policy (JSON bool or string) -> hidden (None).
        for disabled_val in [json!(true), json!("true")] {
            let mut disabled_body = response();
            disabled_body["options"]
                .as_array_mut()
                .unwrap()
                .push(json!({
                    "name": "IsGroupCopilotEnabled",
                    "type": "Boolean",
                    "currentValue": false,
                    "category": "RecordAndTranscript",
                    "isDisabled": disabled_val
                }));
            let disabled = MeetingOptions::from_response(&disabled_body).unwrap();
            assert_eq!(disabled.facilitator, None);
        }

        // Null currentValue -> hidden (None); string "true"/"false" -> parsed as bool.
        for (raw, expected) in [
            (Value::Null, None),
            (json!("true"), Some(true)),
            (json!("false"), Some(false)),
        ] {
            let mut body = response();
            body["options"].as_array_mut().unwrap().push(option(
                "IsGroupCopilotEnabled",
                "Boolean",
                raw,
            ));
            let parsed = MeetingOptions::from_response(&body).unwrap();
            assert_eq!(parsed.facilitator, expected);
        }

        // Exposed and enabled -> parsed, diffed, and writable via OptionPicks and changes.
        let mut licensed_body = response();
        licensed_body["options"]
            .as_array_mut()
            .unwrap()
            .push(option("IsGroupCopilotEnabled", "Boolean", json!(false)));
        let licensed = MeetingOptions::from_response(&licensed_body).unwrap();
        assert_eq!(licensed.facilitator, Some(false));

        let pick_writes = pick.writes(&licensed);
        assert_eq!(pick_writes.len(), 1);
        assert_eq!(pick_writes[0].name, "IsGroupCopilotEnabled");
        assert_eq!(pick_writes[0].kind, "Boolean");
        assert_eq!(pick_writes[0].value, json!(true));
        assert_eq!(
            pick_writes[0].body(),
            json!({"options": [{"name": "IsGroupCopilotEnabled", "type": "Boolean", "currentValue": true, "isRecommended": null}]})
        );

        let mut edited = licensed.clone();
        edited.facilitator = Some(true);
        assert_eq!(licensed.changes(&edited), pick_writes);
        // No-op when unchanged.
        assert!(edited.changes(&edited.clone()).is_empty());
    }

    #[test]
    fn facilitator_in_call_url_and_body_match_teams() {
        let target = target();
        assert_eq!(
            facilitator_url(&target.organizer_id, &target.thread_id),
            "https://teams.cloud.microsoft/api/mt/emea/beta/meetings/v1/facilitator/options/00000000-0000-0000-0000-000000000002/19%3Ameeting_abc%40thread.v2/0?monarch=true"
        );
        let on = facilitator_body(true);
        let off = facilitator_body(false);
        assert_eq!(on.to_string().len(), 83);
        assert_eq!(off.to_string().len(), 84);
        assert_eq!(
            on,
            json!({"options": [{"name": "IsGroupCopilotEnabled", "type": "Boolean", "currentValue": true}]})
        );
        assert_eq!(
            off,
            json!({"options": [{"name": "IsGroupCopilotEnabled", "type": "Boolean", "currentValue": false}]})
        );
    }
}
