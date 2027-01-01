use std::collections::BTreeMap;

use crate::together::{
    Compositions, PANORAMA_LABEL, TOGETHER_BOT_MRI, TOGETHER_PANORAMA, TOGETHER_STATE,
};
use serde_json::{Value, json};

use crate::recording::CONSENT_STATE;
use crate::transfer::Replacement;

const ACTIVE: &str = "active";
const AUDIO: &str = "audio";
const VIDEO: &str = "video";
const SCREEN: &str = "applicationsharing-video";
const X_SCREEN: &str = "xapplicationsharing-video";
const RECVONLY: &str = "recvonly";
const SENDING_DIRECTIONS: [&str; 2] = ["sendonly", "sendrecv"];
const RAISE_HANDS: &str = "raiseHands";
const SPOTLIGHT: &str = "spotlight";
const MANAGE_ROOMS: &str = "manageBreakoutRooms";
const ROLE_KEYS: [&str; 2] = ["meetingRole", "role"];
/// Most peers the call report describes one by one. With more, only the count
/// is written: a meeting with hundreds of members would otherwise write one huge
/// line on every join, mute and hand raise.
const DIAGNOSTIC_PEERS: usize = 3;
const MIC_BLOCKED: &str = "attendeeAudioRestricted";
const MIC_RELEASED: &str = "attendeeModalitiesUnrestricted";
const CAMERA_BLOCKED: &str = "attendeeVideoRestricted";
const CAMERA_RELEASED: &str = "attendeeVideoUnrestricted";
const BOT_PREFIX: &str = "28:";

fn active_participants(snapshot: &Value) -> Vec<&Value> {
    snapshot["participants"]
        .as_object()
        .map(|participants| {
            participants
                .values()
                .filter(|participant| participant["state"].as_str() == Some(ACTIVE))
                .collect()
        })
        .unwrap_or_default()
}

/// Active people an answer lists, and how many the meeting has by its own count.
pub(crate) fn snapshot_counts(snapshot: &Value) -> (usize, Option<u64>) {
    let listed = active_participants(snapshot).len();
    let total = snapshot["participantCounts"]["totalParticipants"].as_u64();
    (listed, total)
}

/// The answer leaves people out: it lists at most the joiner while the meeting counts more
/// (seen in channel meetings, docs/decisions/0062), or it was given to someone waiting in the lobby, who sees
/// nobody in the call. What `totalParticipants` counts is not documented: it may include
/// people a roster never lists (phone, overflow, streaming). So a total above the listed
/// count does not make an answer partial when it lists other people. With only the joiner
/// listed it does, even if the others are such people: then the answer sets no floor for
/// people it leaves out, and someone who left before it can come back from a queued older
/// update until their departure arrives or a complete answer comes in.
/// A `MultiPartyEndpoint` push covers the entire list (docs/decisions/0047) and carries no
/// membership state to count, so it is never partial.
pub(crate) fn snapshot_is_partial(snapshot: &Value) -> bool {
    if snapshot["type"] == "MultiPartyEndpoint" {
        return false;
    }
    let active = active_participants(snapshot);
    let listed = active.len();
    let total = snapshot["participantCounts"]["totalParticipants"].as_u64();
    let lists_only_the_joiner = listed <= 1 && total.is_some_and(|total| (listed as u64) < total);
    let any_endpoint = |kind: &str| {
        active.iter().any(|participant| {
            participant["endpoints"]
                .as_object()
                .is_some_and(|endpoints| {
                    endpoints
                        .values()
                        .any(|endpoint| endpoint.get(kind).is_some())
                })
        })
    };
    let from_lobby = any_endpoint("lobby") && !any_endpoint("call");
    lists_only_the_joiner || from_lobby
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedState {
    pub state_id: String,
    pub rank: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MeetingRole {
    Organizer,
    Presenter,
    Attendee,
}

impl MeetingRole {
    pub fn parse(text: &str) -> Option<MeetingRole> {
        match text.to_ascii_lowercase().as_str() {
            "organizer" | "coorganizer" => Some(MeetingRole::Organizer),
            "presenter" => Some(MeetingRole::Presenter),
            "attendee" => Some(MeetingRole::Attendee),
            _ => None,
        }
    }

    pub fn wire(self) -> &'static str {
        match self {
            MeetingRole::Organizer => "organizer",
            MeetingRole::Presenter => "presenter",
            MeetingRole::Attendee => "attendee",
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AttendeeLimits {
    pub mic_blocked: Option<PublishedState>,
    pub mic_released: Option<PublishedState>,
    pub camera_blocked: Option<PublishedState>,
    pub camera_released: Option<PublishedState>,
}

pub type RaisedHand = PublishedState;
pub type Spotlight = PublishedState;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptionBot {
    pub mri: String,
    pub command_url: Option<String>,
    pub active: bool,
    pub recording: bool,
    pub audio_only: bool,
    pub spoken_language: Option<String>,
    /// Who started the recording and the transcript.
    pub recording_by: Option<String>,
    pub transcript_by: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenStream {
    pub endpoint_id: String,
    pub participant_id: Option<String>,
    pub direction: String,
    pub source_id: Option<u32>,
    pub md_request_id: Option<u32>,
}

/// Content somebody presents (a PowerPoint Live deck, a whiteboard, an app). Teams names it at
/// the endpoint of the presenter and tells more only to those who join its session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AnnouncedShare {
    pub(crate) correlation_id: String,
    pub(crate) session_id: String,
    pub(crate) presenter: String,
    pub(crate) participant_id: String,
    pub(crate) controller: String,
    pub(crate) identifier: Value,
    subject: Value,
    session_state: Value,
}

impl AnnouncedShare {
    /// The share in the form of a `contentSharingUpdate`.
    pub(crate) fn update(&self) -> Value {
        json!({
            "sessionId": self.session_id,
            "identifier": self.identifier,
            "presenter": {"id": self.presenter},
            "subject": self.subject,
            "sessionState": self.session_state,
        })
    }
}

/// Identifies a specific active screen-sharing endpoint in the roster.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ActivePresenter {
    pub mri: String,
    pub endpoint_id: String,
    pub source_id: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnShareState {
    Absent,
    Sending,
    Downgraded,
}

/// A name somebody gave themselves for this meeting only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NameOverride {
    pub name: String,
    pub sequence_number: u64,
}

impl NameOverride {
    fn parse(details: &Value) -> Option<Self> {
        let property = &details["propertyBag"]["displayNameOverride"];
        Some(Self {
            name: property["value"]["displayNameOverrideValue"]
                .as_str()?
                .trim()
                .to_owned(),
            sequence_number: property["sequenceNumber"].as_u64().unwrap_or_default(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
    pub mri: String,
    /// The own name of the person, see `renamed`.
    pub display_name: String,
    pub name_override: Option<NameOverride>,
    pub muted: bool,
    pub on_hold: bool,
    pub server_muted: bool,
    pub in_lobby: bool,
    pub(crate) joined: bool,
    /// Unlike `joined`, this requires explicit call evidence from a preview roster.
    pub(crate) joined_elsewhere: bool,
    pub(crate) membership_since: u64,
    /// Last roster sequence confirming this membership, independent of the
    /// participant's version. A name edit confirms presence without a new join.
    pub(crate) confirmed_at: u64,
    pub audio_sources: Vec<u32>,
    pub video_source: Option<u32>,
    /// The wide picture of the together mode bot.
    pub panorama_source: Option<u32>,
    pub compositions: Compositions,
    pub screen_source: Option<u32>,
    pub screen_streams: Vec<ScreenStream>,
    pub(crate) content_shares: Vec<AnnouncedShare>,
    pub streams: Vec<String>,
    pub hand: Option<RaisedHand>,
    pub spotlight: Option<Spotlight>,
    /// Set while this person controls the breakout rooms.
    pub manages_rooms: Option<PublishedState>,
    pub consented_to_recording: bool,
    pub organizer: bool,
    pub role: Option<MeetingRole>,
    pub limits: AttendeeLimits,
    pub captions: Option<CaptionBot>,
    /// Where the together mode bot takes its commands on the data channel.
    pub data_source: Option<u32>,
    pub together_for_all: Option<String>,
    pub replacement: Option<Replacement>,
    version: u64,
}

impl Member {
    /// The changed name, when it is another one than the own.
    pub fn renamed(&self) -> Option<&str> {
        let name = self.name_override.as_ref()?.name.as_str();
        (!name.is_empty() && name != self.display_name).then_some(name)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RosterEntry {
    pub mri: String,
    pub display_name: String,
    /// The name to show instead, when the person changed it for this meeting.
    pub renamed: Option<String>,
    pub muted: bool,
    pub on_hold: bool,
    pub in_lobby: bool,
    pub has_video: bool,
    pub sharing: bool,
    pub hand: Option<RaisedHand>,
    pub spotlight: Option<Spotlight>,
    /// Set while this person controls the breakout rooms.
    pub manages_rooms: Option<PublishedState>,
    pub organizer: bool,
    pub role: Option<MeetingRole>,
    pub limits: AttendeeLimits,
    /// On the together mode bot: who applied together mode for everyone.
    pub together_for_all: Option<String>,
    /// The together mode bot also sends the wide picture.
    pub has_panorama: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Roster {
    members: Vec<Member>,
    snapshot_sequence: Option<u64>,
    own_mri: Option<String>,
    waiting_sequence: Option<u64>,
    /// Below this, a delta does not bring back someone a snapshot left out.
    absence_floor: Option<u64>,
    /// The part of `absence_floor` that comes from snapshots taken while you
    /// were in the meeting.
    meeting_floor: Option<u64>,
    departed_versions: BTreeMap<String, u64>,
    preview: bool,
    preview_endpoint: Option<String>,
    // A count drop invalidates names without proving anyone specific left.
    // A full list at that same sequence can still confirm them.
    preview_cutoffs: BTreeMap<String, u64>,
    /// After a count-only drop, hold the candidates until a departure
    /// identifies the survivors. Queued name edits cannot identify them.
    pub(crate) preview_name_floor: Option<u64>,
    /// Present people a partial answer listed: updates at or below its sequence number are
    /// older than the answer's state for them.
    listed_floors: BTreeMap<String, u64>,
    pub lobby_count: u32,
}

impl Roster {
    pub fn for_self(own_mri: impl Into<String>) -> Self {
        Self {
            own_mri: Some(own_mri.into()),
            ..Self::default()
        }
    }

    pub fn members(&self) -> &[Member] {
        &self.members
    }

    pub fn entries(&self) -> Vec<RosterEntry> {
        self.members
            .iter()
            .map(|member| RosterEntry {
                mri: member.mri.clone(),
                display_name: member.display_name.clone(),
                renamed: member.renamed().map(str::to_owned),
                muted: member.muted,
                on_hold: member.on_hold,
                in_lobby: member.in_lobby,
                has_video: member.video_source.is_some(),
                sharing: member.screen_source.is_some(),
                hand: member.hand.clone(),
                spotlight: member.spotlight.clone(),
                manages_rooms: member.manages_rooms.clone(),
                organizer: member.organizer,
                role: member.role,
                limits: member.limits.clone(),
                together_for_all: member.together_for_all.clone(),
                has_panorama: member.panorama_source.is_some(),
            })
            .collect()
    }

    pub fn apply(&mut self, body: &Value) -> bool {
        if body["type"] == "MultiPartyEndpoint" {
            return self.apply_snapshot(body);
        }
        self.apply_update(body, false, None, false)
    }

    fn apply_update(
        &mut self,
        body: &Value,
        infer_active: bool,
        full_sequence: Option<u64>,
        complete_before_delta: bool,
    ) -> bool {
        let before = self.members.clone();
        let old_lobby_count = self.lobby_count;
        if let Some(count) = body["participantCounts"]["lobbyParticipants"].as_u64() {
            self.lobby_count = u32::try_from(count).unwrap_or(u32::MAX);
        }
        let Some(participants) = body["participants"].as_object() else {
            return self.lobby_count != old_lobby_count;
        };
        // Your own entry goes first: admitting you clears the floor before the
        // people already in the meeting are read.
        let mut ordered: Vec<(&String, &Value)> = participants.iter().collect();
        ordered.sort_by_key(|(mri, _)| self.own_mri.as_deref() != Some(mri.as_str()));
        for (mri, participant) in ordered {
            let state = participant["state"].as_str().or_else(|| {
                let endpoints = participant["endpoints"].as_object()?;
                if infer_active {
                    return Some(ACTIVE);
                }
                // Full endpoint rosters need not carry the Delta membership
                // state. Do not turn preview subscribers into live tiles.
                if body["type"] != "MultiPartyEndpoint" {
                    return None;
                }
                Some(
                    if endpoints
                        .values()
                        .any(|ep| ep["lobby"].is_object() || live_endpoint(ep))
                    {
                        ACTIVE
                    } else {
                        "inactive"
                    },
                )
            });
            let departed = participant.is_null() || state == Some("inactive");
            if state.is_none() && !departed {
                continue;
            }
            let version = participant["version"]
                .as_u64()
                .or_else(|| {
                    body["sequenceNumber"]
                        .as_u64()
                        .filter(|_| departed || state == Some(ACTIVE))
                })
                .unwrap_or_default();
            // Confirmation supersedes the count, but never changes a member's
            // own version. A later list may advance it by just one.
            let cutoff = self.preview_cutoffs.get(mri).copied();
            let confirmed = full_sequence.filter(|seq| cutoff.is_some_and(|floor| *seq >= floor));
            if confirmed.is_none() && cutoff.is_some_and(|floor| version <= floor) {
                continue;
            }
            if self
                .departed_versions
                .get(mri)
                .is_some_and(|left| version <= *left)
            {
                continue;
            }
            let known = self.members.iter().position(|member| &member.mri == mri);
            // An omitted participant was absent at the full snapshot, even if a
            // queued delta naming them only arrives after the conversation answer.
            if known.is_none()
                && confirmed.is_none()
                && self.absence_floor.is_some_and(|seq| version <= seq)
            {
                continue;
            }
            if known.is_none()
                && waits_in_lobby(participant)
                && self.waiting_sequence.is_some_and(|seq| version <= seq)
            {
                continue;
            }
            let sequence = body["sequenceNumber"].as_u64().unwrap_or(version);
            if !departed
                && full_sequence.is_none()
                && self
                    .preview_name_floor
                    .is_some_and(|floor| sequence <= floor)
                && participant.get("endpoints").is_none()
            {
                continue;
            }
            if known.is_some_and(|index| {
                let member = &self.members[index];
                member.version > version
                    || (self.preview
                        && body["sequenceNumber"]
                            .as_u64()
                            .is_some_and(|seq| seq < member.confirmed_at))
            }) {
                continue;
            }
            if self
                .listed_floors
                .get(mri)
                .is_some_and(|floor| (if self.preview { sequence } else { version }) <= *floor)
            {
                continue;
            }
            if state != Some(ACTIVE) {
                if departed && version > 0 {
                    self.departed_versions.insert(mri.clone(), version);
                }
                if let Some(index) = known {
                    self.members.remove(index);
                }
                continue;
            }
            self.preview_cutoffs.remove(mri);
            self.departed_versions.remove(mri);
            self.listed_floors.remove(mri);
            if let Some(sequence) = confirmed {
                self.listed_floors.insert(mri.clone(), sequence);
            }
            let mut member = member_from(
                mri,
                participant,
                version,
                known.map(|index| &self.members[index]),
            );
            if self.preview {
                if let Some(local) = &self.preview_endpoint
                    && let Some(endpoints) = participant.get("endpoints")
                {
                    member.joined_elsewhere = endpoints.as_object().is_some_and(|entries| {
                        entries
                            .iter()
                            .any(|(id, ep)| !id.eq_ignore_ascii_case(local) && live_endpoint(ep))
                    });
                }
                member.confirmed_at = member.confirmed_at.max(sequence);
                // Only a complete roster makes a first sighting a known join.
                let was_joined = known.is_some_and(|index| self.members[index].joined);
                if complete_before_delta && member.joined && !was_joined {
                    member.membership_since = sequence;
                }
            }
            // Snapshots from before admission did not see the meeting; people
            // already in it now arrive with older versions.
            if self.own_mri.as_deref() == Some(mri.as_str())
                && known.is_some_and(|index| self.members[index].in_lobby)
                && !member.in_lobby
            {
                self.absence_floor = self.meeting_floor;
            }
            match known {
                Some(index) => self.members[index] = member,
                None => self.members.push(member),
            }
        }
        self.members != before || self.lobby_count != old_lobby_count
    }

    /// Partial answers (seen in channel meetings) can omit people who are still present.
    /// Keep accepting updates for them until a full snapshot or a departure arrives.
    pub fn apply_snapshot(&mut self, snapshot: &Value) -> bool {
        self.apply_full(snapshot, false)
    }

    pub(crate) fn for_preview(endpoint: &str) -> Self {
        Self {
            preview_endpoint: Some(endpoint.to_owned()),
            ..Self::default()
        }
    }

    pub(crate) fn apply_preview_delta(&mut self, body: &Value, complete: bool) -> bool {
        self.preview = true;
        self.apply_update(body, false, None, complete)
    }

    pub(crate) fn apply_preview_snapshot(&mut self, snapshot: &Value) {
        self.preview = true;
        // The preview also tracks subscribers for headcount exclusions.
        self.apply_full(snapshot, snapshot["type"] == "MultiPartyEndpoint");
    }

    pub(crate) fn retain_preview_members(
        &mut self,
        sequence: Option<u64>,
        keep: impl Fn(&Member) -> bool,
    ) {
        self.members.retain(|member| {
            if keep(member) {
                return true;
            }
            // A delayed delta must not restore a name invalidated by a headcount.
            let floor = member.version.max(sequence.unwrap_or_default());
            if floor > 0 {
                self.preview_cutoffs.insert(member.mri.clone(), floor);
            }
            false
        });
    }

    pub(crate) fn stale_snapshot(&self, snapshot: &Value) -> bool {
        snapshot["sequenceNumber"]
            .as_u64()
            .zip(self.snapshot_sequence.max(self.waiting_sequence))
            .is_some_and(|(seq, floor)| seq < floor)
    }

    pub(crate) fn advances_snapshot(&self, snapshot: &Value) -> bool {
        snapshot["sequenceNumber"]
            .as_u64()
            .is_some_and(|seq| self.snapshot_sequence.is_none_or(|floor| seq > floor))
    }

    /// While you wait in the lobby, Teams lists only the lobby, not the people in
    /// the meeting. They arrive after admission with versions older than that
    /// roster, so it must neither set the floor nor drop them.
    fn waiting_in(&self, snapshot: &Value) -> bool {
        let Some(own_mri) = &self.own_mri else {
            return false;
        };
        waits_in_lobby(&snapshot["participants"][own_mri])
    }

    /// A roster that shows you in the lobby with an entry no newer than your
    /// admission is out of date: it cannot stand in for the meeting roster
    /// recovery asked for. A newer entry means you were sent back.
    pub(crate) fn outdated_lobby_view(&self, snapshot: &Value) -> bool {
        let Some(own_mri) = self.own_mri.as_deref() else {
            return false;
        };
        // Read as `apply_update` reads it: without a version, the roster's sequence.
        let listed_version = snapshot["participants"][own_mri]["version"]
            .as_u64()
            .or_else(|| snapshot["sequenceNumber"].as_u64())
            .unwrap_or_default();
        self.waiting_in(snapshot)
            && self.members.iter().any(|member| {
                member.mri == own_mri && !member.in_lobby && member.version >= listed_version
            })
    }

    fn in_meeting(&self, snapshot: &Value) -> bool {
        let Some(own_mri) = &self.own_mri else {
            return true;
        };
        snapshot["participants"][own_mri]["endpoints"]
            .as_object()
            .is_some_and(|endpoints| endpoints.values().any(|ep| ep.get("call").is_some()))
    }

    fn apply_full(&mut self, snapshot: &Value, infer_active: bool) -> bool {
        if self.stale_snapshot(snapshot) {
            return false;
        }
        let before = self.members.clone();
        let old_lobby_count = self.lobby_count;
        let waiting = self.waiting_in(snapshot);
        let in_meeting = self.in_meeting(snapshot);
        let partial = snapshot_is_partial(snapshot);
        let refloored = if waiting {
            Vec::new()
        } else {
            self.lift_listed_floors(snapshot)
        };
        let full_sequence = snapshot["sequenceNumber"]
            .as_u64()
            .filter(|_| !partial && !waiting);
        self.apply_update(snapshot, infer_active, full_sequence, false);
        if partial && !waiting {
            self.floor_listed(snapshot);
            return self.members != before || self.lobby_count != old_lobby_count;
        }
        if let Some(sequence) = snapshot["sequenceNumber"].as_u64() {
            for mri in refloored {
                if self.members.iter().any(|member| member.mri == mri) {
                    self.listed_floors.insert(mri, sequence);
                }
            }
        }
        if let (Some(sequence), Some(listed)) = (
            snapshot["sequenceNumber"].as_u64(),
            snapshot["participants"].as_object(),
        ) {
            let departed = &mut self.departed_versions;
            let listed_floors = &self.listed_floors;
            self.members.retain(|member| {
                let keep = listed.contains_key(&member.mri)
                    || member.version > sequence
                    || listed_floors
                        .get(&member.mri)
                        .is_some_and(|floor| sequence <= *floor)
                    || (waiting && !member.in_lobby);
                // A lobby roster sets no floor, so keep the order of a guest it
                // drops: an older update of theirs must not bring them back.
                if !keep && waiting && member.version > 0 {
                    let left = departed.entry(member.mri.clone()).or_default();
                    *left = (*left).max(member.version);
                }
                keep
            });
            self.listed_floors
                .retain(|id, _| self.members.iter().any(|member| member.mri == *id));
            if waiting {
                self.waiting_sequence =
                    Some(self.waiting_sequence.unwrap_or_default().max(sequence));
                return self.members != before || self.lobby_count != old_lobby_count;
            }
            self.snapshot_sequence = Some(self.snapshot_sequence.unwrap_or_default().max(sequence));
            self.absence_floor = Some(self.absence_floor.unwrap_or_default().max(sequence));
            self.preview_cutoffs.retain(|_, floor| *floor > sequence);
            // Departures below the meeting floor stay covered after admission
            // lowers the absence floor to it.
            if in_meeting {
                let meeting_floor = self.meeting_floor.unwrap_or_default().max(sequence);
                self.meeting_floor = Some(meeting_floor);
                self.departed_versions
                    .retain(|_, version| *version > meeting_floor);
            }
        }
        self.members != before || self.lobby_count != old_lobby_count
    }

    /// A partial answer is still current for everyone it lists: an update for them from
    /// before its sequence number cannot replace the answer's state. Someone it lists who is
    /// not present (left, or listed without being active) stays out until an update newer
    /// than the answer. A partial answer removes nobody it leaves out: they may be present.
    fn floor_listed(&mut self, snapshot: &Value) {
        let (Some(sequence), Some(listed)) = (
            snapshot["sequenceNumber"].as_u64(),
            snapshot["participants"].as_object(),
        ) else {
            return;
        };
        for mri in listed.keys() {
            match self.members.iter().find(|member| &member.mri == mri) {
                Some(_) => {
                    let listed = self.listed_floors.entry(mri.clone()).or_default();
                    *listed = (*listed).max(sequence);
                }
                None => {
                    let left = self.departed_versions.entry(mri.clone()).or_default();
                    *left = (*left).max(sequence);
                }
            }
        }
    }

    /// An answer newer than an earlier partial one is the current state of everyone it
    /// lists, even when their own version is not above that answer's floor (the listed
    /// floor of someone present, or the departure floor of someone it showed as gone).
    /// Lift those floors so the answer applies. A partial answer then sets its own floors
    /// (`floor_listed`); after a complete one the caller puts the listed floor back at the
    /// answer's sequence number for those present, and the absence floor covers the rest,
    /// so older updates stay out.
    fn lift_listed_floors(&mut self, snapshot: &Value) -> Vec<String> {
        let (Some(sequence), Some(listed)) = (
            snapshot["sequenceNumber"].as_u64(),
            snapshot["participants"].as_object(),
        ) else {
            return Vec::new();
        };
        let below = |floor: Option<&u64>| floor.is_some_and(|floor| *floor < sequence);
        let lifted: Vec<String> = listed
            .keys()
            .filter(|mri| {
                below(self.listed_floors.get(*mri)) || below(self.departed_versions.get(*mri))
            })
            .cloned()
            .collect();
        for mri in &lifted {
            if below(self.listed_floors.get(mri)) {
                self.listed_floors.remove(mri);
            }
            if below(self.departed_versions.get(mri)) {
                self.departed_versions.remove(mri);
            }
        }
        lifted
    }

    pub fn transfer_replacement(&self, own_mri: &str) -> Option<Replacement> {
        self.members
            .iter()
            .filter(|member| {
                member.mri != own_mri && !member.mri.starts_with(BOT_PREFIX) && !member.in_lobby
            })
            .find_map(|member| member.replacement.clone())
    }

    pub fn hand_of(&self, mri: &str) -> Option<&RaisedHand> {
        self.members
            .iter()
            .find(|member| member.mri == mri)?
            .hand
            .as_ref()
    }

    pub fn consented_to_recording(&self, mri: &str) -> bool {
        self.members
            .iter()
            .any(|member| member.mri == mri && member.consented_to_recording)
    }

    pub fn spotlight_of(&self, mri: &str) -> Option<&Spotlight> {
        self.members
            .iter()
            .find(|member| member.mri == mri)?
            .spotlight
            .as_ref()
    }

    pub fn together_bot(&self) -> Option<&Member> {
        self.members
            .iter()
            .find(|member| member.mri == TOGETHER_BOT_MRI)
    }

    pub fn caption_bot(&self) -> Option<&CaptionBot> {
        self.members
            .iter()
            .find_map(|member| member.captions.as_ref())
    }

    pub fn name_of(&self, user_id: &str) -> Option<&str> {
        let suffix = format!(":{user_id}");
        self.members
            .iter()
            .find(|member| member.mri == user_id || member.mri.ends_with(&suffix))
            .map(|member| member.renamed().unwrap_or(&member.display_name))
            .filter(|name| !name.is_empty())
    }

    /// What Teams sends along with a new name: the number of the current one, or 1.
    pub fn name_sequence(&self, mri: &str) -> u64 {
        self.members
            .iter()
            .find(|member| member.mri == mri)
            .and_then(|member| member.name_override.as_ref())
            .map_or(1, |name| name.sequence_number.max(1))
    }

    /// The name the person took for this meeting, empty for the own one.
    pub fn chosen_name(&self, mri: &str) -> &str {
        self.members
            .iter()
            .find(|member| member.mri == mri)
            .and_then(|member| member.name_override.as_ref())
            .map_or("", |name| name.name.as_str())
    }

    pub fn is_organizer(&self, mri: &str) -> bool {
        self.members
            .iter()
            .any(|member| member.mri == mri && member.organizer)
    }

    /// Teams web admits everyone by listing them: the server's `admitAll` leaves anonymous guests waiting.
    pub fn lobby_mris(&self) -> Vec<String> {
        self.members
            .iter()
            .filter(|member| member.in_lobby)
            .map(|member| member.mri.clone())
            .collect()
    }

    pub fn is_in_lobby(&self, mri: &str) -> Option<bool> {
        self.members
            .iter()
            .find(|member| member.mri == mri)
            .map(|member| member.in_lobby)
    }

    /// Mute, lobby and stream directions per member for the call report: own entry
    /// first, the others by position. No names, MRIs or source ids. With more than
    /// `DIAGNOSTIC_PEERS` peers only the own entry and aggregate counts are written.
    pub fn diagnostic_summary(&self, own_mri: &str) -> String {
        let peers = self
            .members
            .iter()
            .filter(|member| member.mri != own_mri)
            .count();
        let detailed = peers <= DIAGNOSTIC_PEERS;
        let mut muted_peers = 0;
        let mut parts: Vec<String> = Vec::new();
        let mut position = 0;
        for member in &self.members {
            let own = member.mri == own_mri;
            let tag = if own {
                "self".to_owned()
            } else if detailed {
                position += 1;
                format!("peer {position}")
            } else {
                muted_peers += usize::from(member.muted);
                continue;
            };
            // Stream summaries read "<type> source <id> <direction> request <id>".
            let streams: Vec<String> = member
                .streams
                .iter()
                .filter_map(|stream| {
                    let words: Vec<&str> = stream.split_whitespace().collect();
                    Some(format!("{} {}", words.first()?, words.get(3)?))
                })
                .collect();
            let part = format!(
                "{tag}: role={} muted={} server_muted={} lobby={} streams=[{}]",
                member.role.map_or("-", MeetingRole::wire),
                member.muted,
                member.server_muted,
                member.in_lobby,
                streams.join(", ")
            );
            if own {
                parts.insert(0, part);
            } else {
                parts.push(part);
            }
        }
        if !detailed {
            parts.push(format!("{peers} peers, {muted_peers} muted"));
        }
        parts.join("; ")
    }

    pub fn stream_summaries(&self, mri: &str) -> Vec<String> {
        self.members
            .iter()
            .find(|member| member.mri == mri)
            .map(|member| member.streams.clone())
            .unwrap_or_default()
    }

    pub fn screen_source_of(&self, mri: &str) -> Option<u32> {
        self.members
            .iter()
            .find(|member| member.mri == mri)?
            .screen_source
    }

    pub fn video_candidates(&self, own_mri: &str) -> Vec<(String, u32)> {
        self.members
            .iter()
            .filter(|member| member.mri != own_mri && !member.in_lobby)
            .flat_map(|member| {
                let panorama = member.panorama_source;
                (member
                    .video_source
                    .map(|source| (member.mri.clone(), source)))
                .into_iter()
                .chain(panorama.map(|source| (TOGETHER_PANORAMA.to_owned(), source)))
            })
            .collect()
    }

    pub fn screen_share(&self, own_mri: &str) -> Option<(String, u32)> {
        self.members
            .iter()
            .filter(|member| member.mri != own_mri && !member.in_lobby)
            .find_map(|member| Some((member.mri.clone(), member.screen_source?)))
    }

    /// Returns the first active screen share from any endpoint other than our
    /// own local endpoint, including companion devices signed in under `own_mri`.
    pub fn screen_share_for(
        &self,
        own_mri: &str,
        own_endpoint_id: &str,
        own_participant_id: &str,
    ) -> Option<(String, u32)> {
        self.members
            .iter()
            .filter(|member| !member.in_lobby && !member.on_hold)
            .find_map(|member| {
                let source = member
                    .screen_streams
                    .iter()
                    .filter(|stream| {
                        SENDING_DIRECTIONS.contains(&stream.direction.as_str())
                            && !is_own_screen_stream(
                                &member.mri,
                                stream,
                                own_mri,
                                own_endpoint_id,
                                own_participant_id,
                            )
                    })
                    .find_map(|stream| stream.source_id)?;
                Some((member.mri.clone(), source))
            })
    }

    /// Content presented by everyone but this device.
    pub(crate) fn announced_shares(&self, own_participant_id: &str) -> Vec<AnnouncedShare> {
        self.members
            .iter()
            .flat_map(|member| &member.content_shares)
            .filter(|share| share.participant_id != own_participant_id)
            .cloned()
            .collect()
    }

    pub(crate) fn presents_content(&self, participant_id: &str, correlation_id: &str) -> bool {
        (self.members.iter())
            .flat_map(|member| &member.content_shares)
            .any(|share| {
                share.participant_id == participant_id
                    && share.correlation_id.eq_ignore_ascii_case(correlation_id)
            })
    }

    /// All active screen-sharing endpoints other than our own local endpoint,
    /// including companion devices signed in under `own_mri`.
    pub fn other_screen_sharers(
        &self,
        own_mri: &str,
        own_endpoint_id: &str,
        own_participant_id: &str,
    ) -> std::collections::BTreeSet<ActivePresenter> {
        let mut sharers = std::collections::BTreeSet::new();
        for member in &self.members {
            if member.in_lobby || member.on_hold {
                continue;
            }
            for stream in &member.screen_streams {
                if !SENDING_DIRECTIONS.contains(&stream.direction.as_str()) {
                    continue;
                }
                if !is_own_screen_stream(
                    &member.mri,
                    stream,
                    own_mri,
                    own_endpoint_id,
                    own_participant_id,
                ) {
                    sharers.insert(ActivePresenter {
                        mri: member.mri.clone(),
                        endpoint_id: stream.endpoint_id.clone(),
                        source_id: stream.source_id,
                    });
                }
            }
        }
        sharers
    }

    /// `mdRequestId` values currently echoed as sending on our own local
    /// endpoint's screen-sharing streams.
    pub fn own_sending_share_request_ids(
        &self,
        own_mri: &str,
        own_endpoint_id: &str,
        own_participant_id: &str,
    ) -> Vec<u32> {
        let Some(member) = self.members.iter().find(|member| member.mri == own_mri) else {
            return Vec::new();
        };
        if member.on_hold || member.in_lobby {
            return Vec::new();
        }
        member
            .screen_streams
            .iter()
            .filter(|stream| {
                is_own_screen_stream(
                    &member.mri,
                    stream,
                    own_mri,
                    own_endpoint_id,
                    own_participant_id,
                ) && SENDING_DIRECTIONS.contains(&stream.direction.as_str())
            })
            .filter_map(|stream| stream.md_request_id)
            .collect()
    }

    /// Checks whether our own endpoint's sharing stream in the roster confirms
    /// our latest `UpdateMediaDescriptions` request or was downgraded to
    /// `recvonly` without any sending stream (matching Teams'
    /// `checkOwnSharingStreamTakenOverViaRoster`).
    pub fn own_share_state(
        &self,
        own_mri: &str,
        own_endpoint_id: &str,
        own_participant_id: &str,
        request_id: u32,
        confirmed: bool,
    ) -> OwnShareState {
        let Some(member) = self.members.iter().find(|member| member.mri == own_mri) else {
            return OwnShareState::Absent;
        };
        if member.on_hold || member.in_lobby {
            return OwnShareState::Absent;
        }
        let own_streams: Vec<&ScreenStream> = member
            .screen_streams
            .iter()
            .filter(|stream| {
                is_own_screen_stream(
                    &member.mri,
                    stream,
                    own_mri,
                    own_endpoint_id,
                    own_participant_id,
                )
            })
            .collect();
        let is_sending =
            |stream: &&ScreenStream| SENDING_DIRECTIONS.contains(&stream.direction.as_str());
        let matching_request: Vec<&ScreenStream> = own_streams
            .iter()
            .copied()
            .filter(|stream| stream.md_request_id == Some(request_id))
            .collect();
        if !matching_request.is_empty() {
            if matching_request.iter().any(is_sending) {
                return OwnShareState::Sending;
            }
            if matching_request
                .iter()
                .any(|stream| stream.direction == RECVONLY)
            {
                return OwnShareState::Downgraded;
            }
            return OwnShareState::Absent;
        }
        if confirmed
            && !own_streams.iter().any(is_sending)
            && own_streams
                .iter()
                .any(|stream| stream.md_request_id.is_none() && stream.direction == RECVONLY)
        {
            return OwnShareState::Downgraded;
        }
        OwnShareState::Absent
    }

    pub fn mris_for_sources(&self, sources: &[u32]) -> Vec<String> {
        self.members
            .iter()
            .filter(|member| {
                member
                    .audio_sources
                    .iter()
                    .any(|source| sources.contains(source))
            })
            .map(|member| member.mri.clone())
            .collect()
    }
}

/// The roster line of the call report. Teams sends roster updates for changes
/// the line does not show (versions, hands), so it skips a line that repeats
/// the last one.
#[derive(Debug, Default)]
pub struct RosterReport {
    last: Option<String>,
}

impl RosterReport {
    /// The line to record for this roster, or `None` when it equals the last one.
    pub fn line(&mut self, roster: &Roster, own_mri: &str) -> Option<String> {
        let line = format!(
            "{} participant(s): {}",
            roster.members.len(),
            roster.diagnostic_summary(own_mri)
        );
        if self.last.as_deref() == Some(line.as_str()) {
            return None;
        }
        self.last = Some(line.clone());
        Some(line)
    }
}

/// Teams builds the roster of a direct call from `acceptedBy` because no mixer reports one; later mixer updates replace it.
pub fn direct_roster(members: &[(&str, &str)]) -> Value {
    let participants: serde_json::Map<String, Value> = members
        .iter()
        .map(|(mri, name)| {
            let participant = serde_json::json!({
                "version": 0,
                "state": ACTIVE,
                "details": {"id": mri, "displayName": name},
                "endpoints": {"direct": {"call": {"mediaStreams": []}}},
            });
            ((*mri).to_owned(), participant)
        })
        .collect();
    serde_json::json!({"participants": participants})
}

fn waits_in_lobby(participant: &Value) -> bool {
    participant["endpoints"]
        .as_object()
        .is_some_and(|endpoints| {
            endpoints.values().any(|ep| ep.get("lobby").is_some())
                && !endpoints.values().any(|ep| ep.get("call").is_some())
        })
}

fn live_endpoint(endpoint: &Value) -> bool {
    endpoint["call"].is_object()
        && endpoint["endpointState"]["endpointProperties"]["preheatProperties"] != 1
}

fn member_from(mri: &str, participant: &Value, version: u64, previous: Option<&Member>) -> Member {
    let display_name = participant["details"]["displayName"]
        .as_str()
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .or_else(|| previous.map(|member| member.display_name.clone()))
        .unwrap_or_default();
    let endpoint_entries: Vec<(&str, &Value)> = participant["endpoints"]
        .as_object()
        .map(|endpoints| {
            endpoints
                .iter()
                .map(|(id, endpoint)| (id.as_str(), endpoint))
                .collect()
        })
        .unwrap_or_default();
    let endpoints: Vec<&Value> = endpoint_entries
        .iter()
        .map(|(_, endpoint)| *endpoint)
        .collect();
    let in_call_entries: Vec<(&str, &Value)> = endpoint_entries
        .iter()
        .copied()
        .filter(|(_, endpoint)| endpoint.get("call").is_some())
        .collect();
    let in_call: Vec<&&Value> = endpoints
        .iter()
        .filter(|endpoint| endpoint.get("call").is_some())
        .collect();
    let has_endpoints = participant.get("endpoints").is_some();
    let in_lobby = if !has_endpoints {
        previous.is_some_and(|member| member.in_lobby)
    } else {
        in_call.is_empty()
            && endpoints
                .iter()
                .any(|endpoint| endpoint.get("lobby").is_some())
    };
    // A roster-only subscriber can have an endpoint without a call. A reduced
    // roster can also omit endpoint information altogether.
    let joined = if !has_endpoints {
        previous.is_none_or(|member| member.joined)
    } else {
        in_call.iter().any(|endpoint| live_endpoint(endpoint))
    };
    let muted = if !has_endpoints {
        previous.is_some_and(|member| member.muted)
    } else {
        !in_call.is_empty() && in_call.iter().all(|endpoint| endpoint_muted(endpoint))
    };
    let server_muted = if !has_endpoints {
        previous.is_some_and(|member| member.server_muted)
    } else {
        in_call
            .iter()
            .any(|endpoint| endpoint_server_muted(endpoint))
    };
    // Teams checks the first unmapped endpoint, not the mute flag or the
    // participant's membership state. Reduced updates can omit endpoints.
    let on_hold = if !has_endpoints {
        previous.is_some_and(|member| member.on_hold)
    } else {
        !in_lobby
            && endpoints
                .iter()
                .find(|endpoint| endpoint["mappedTo"].is_null())
                .and_then(|endpoint| {
                    let media = endpoint
                        .get("mappedParticipant")
                        .unwrap_or(&endpoint["call"]);
                    media["mediaStreams"].as_array()
                })
                .is_some_and(|streams| {
                    !streams.is_empty()
                        && streams
                            .iter()
                            .all(|stream| stream["direction"] == "inactive")
                })
    };
    let audio_sources = if !has_endpoints {
        previous
            .map(|member| member.audio_sources.clone())
            .unwrap_or_default()
    } else {
        in_call
            .iter()
            .flat_map(|endpoint| audio_streams(endpoint))
            .filter_map(|stream| source_id(&stream["sourceId"]))
            .collect()
    };
    // Reduced updates can omit the role too.
    let role = if ROLE_KEYS.iter().all(|key| participant.get(*key).is_none()) {
        previous.and_then(|member| member.role)
    } else {
        ROLE_KEYS
            .iter()
            .filter_map(|key| participant[*key].as_str())
            .find_map(MeetingRole::parse)
    };
    // Reduced updates can omit the details, or only the properties in them.
    let details = &participant["details"];
    let omits_name = participant.get("details").is_none()
        || !has_endpoints && details.get("propertyBag").is_none();
    let name_override = if omits_name {
        previous.and_then(|member| member.name_override.clone())
    } else {
        NameOverride::parse(details)
    };
    let omits_states = !has_endpoints && participant.get("publishedStates").is_none();
    Member {
        mri: mri.to_owned(),
        display_name,
        name_override,
        muted,
        on_hold,
        server_muted,
        in_lobby,
        joined,
        joined_elsewhere: previous.is_some_and(|member| member.joined_elsewhere),
        // Metadata changes do not start a new stay, but lobby admission does.
        membership_since: previous
            .filter(|member| member.joined == joined)
            .map_or(version, |member| member.membership_since),
        confirmed_at: previous
            .filter(|member| member.joined == joined)
            .map_or(0, |member| member.confirmed_at),
        audio_sources,
        video_source: if !has_endpoints {
            (!on_hold)
                .then(|| previous.and_then(|member| member.video_source))
                .flatten()
        } else {
            (!on_hold)
                .then(|| sending_source(&in_call, VIDEO))
                .flatten()
        },
        panorama_source: if has_endpoints {
            (mri == TOGETHER_BOT_MRI)
                .then(|| sending_source(&in_call, PANORAMA_LABEL))
                .flatten()
        } else {
            previous.and_then(|member| member.panorama_source)
        },
        compositions: if has_endpoints {
            Compositions::parse(&endpoints)
        } else {
            previous
                .map(|member| member.compositions)
                .unwrap_or_default()
        },
        screen_source: if !has_endpoints {
            (!on_hold)
                .then(|| previous.and_then(|member| member.screen_source))
                .flatten()
        } else {
            (!on_hold)
                .then(|| sending_source(&in_call, SCREEN))
                .flatten()
        },
        screen_streams: if !has_endpoints {
            previous
                .map(|member| member.screen_streams.clone())
                .unwrap_or_default()
        } else {
            screen_streams(&in_call_entries)
        },
        content_shares: if !has_endpoints {
            previous
                .map(|member| member.content_shares.clone())
                .unwrap_or_default()
        } else {
            endpoints
                .iter()
                .filter_map(|endpoint| announced_share(mri, endpoint))
                .collect()
        },
        streams: if !has_endpoints {
            previous
                .map(|member| member.streams.clone())
                .unwrap_or_default()
        } else {
            stream_summaries(&in_call)
        },
        hand: published_state(participant, &endpoints, RAISE_HANDS),
        spotlight: if omits_states {
            previous.and_then(|member| member.spotlight.clone())
        } else {
            published_state(participant, &endpoints, SPOTLIGHT)
        },
        // This state is on an endpoint, so only an update with endpoints can end it.
        manages_rooms: if has_endpoints {
            published_state(participant, &endpoints, MANAGE_ROOMS)
        } else {
            previous.and_then(|member| member.manages_rooms.clone())
        },
        consented_to_recording: if omits_states {
            previous.is_some_and(|member| member.consented_to_recording)
        } else {
            published_state(participant, &endpoints, CONSENT_STATE).is_some()
        },
        organizer: role == Some(MeetingRole::Organizer),
        role,
        limits: AttendeeLimits {
            mic_blocked: published_state(participant, &endpoints, MIC_BLOCKED),
            mic_released: published_state(participant, &endpoints, MIC_RELEASED),
            camera_blocked: published_state(participant, &endpoints, CAMERA_BLOCKED),
            camera_released: published_state(participant, &endpoints, CAMERA_RELEASED),
        },
        captions: mri
            .starts_with(BOT_PREFIX)
            .then(|| caption_bot(mri, &endpoints))
            .flatten(),
        data_source: if has_endpoints {
            in_call
                .iter()
                .flat_map(|endpoint| endpoint["call"]["mediaStreams"].as_array())
                .flatten()
                .find(|stream| stream["type"] == "data")
                .and_then(|stream| source_id(&stream["sourceId"]))
        } else {
            previous.and_then(|member| member.data_source)
        },
        together_for_all: if omits_states {
            previous.and_then(|member| member.together_for_all.clone())
        } else {
            together_for_all(participant, &endpoints)
        },
        replacement: in_call
            .iter()
            .copied()
            .chain(&endpoints)
            .find_map(|endpoint| leg_replacement(endpoint)),
        version,
    }
}

fn announced_share(mri: &str, endpoint: &Value) -> Option<AnnouncedShare> {
    let session = &endpoint["contentSharing"]["sessionInformation"];
    if session["role"] != "presenter" {
        return None;
    }
    let text = |value: &Value| value.as_str().unwrap_or_default().to_owned();
    Some(AnnouncedShare {
        correlation_id: session["contentSharingCorrelationId"].as_str()?.to_owned(),
        session_id: text(&session["contentSharingSessionId"]),
        presenter: mri.to_owned(),
        participant_id: text(&endpoint["participantId"]),
        controller: text(&session["contentSharingController"]),
        identifier: session["identifier"].clone(),
        subject: session["subject"].clone(),
        session_state: session["sessionState"].clone(),
    })
}

fn leg_replacement(endpoint: &Value) -> Option<Replacement> {
    let link = endpoint["callLinks"]["replacement"]
        .as_str()
        .filter(|link| !link.is_empty())?;
    Some(Replacement {
        link: link.to_owned(),
        participant_id: endpoint["participantId"].as_str().map(str::to_owned),
    })
}

fn caption_bot(mri: &str, endpoints: &[&Value]) -> Option<CaptionBot> {
    let metadata: Vec<&Value> = endpoints
        .iter()
        .map(|endpoint| &endpoint["endpointMetadata"])
        .filter(|metadata| metadata.is_object())
        .collect();
    let command_url = metadata
        .iter()
        .find_map(|metadata| metadata["commandUrl"].as_str())
        .map(str::to_owned);
    let known = command_url.is_some()
        || metadata
            .iter()
            .any(|metadata| metadata["processingModes"].is_object());
    let active = metadata.iter().any(|metadata| {
        metadata["processingModes"]["closedCaptions"]["state"].as_str() == Some("Active")
    });
    let recording = metadata.iter().any(|metadata| {
        metadata["processingModes"]["recording"]["state"].as_str() == Some("Active")
    });
    let audio_only = metadata.iter().any(|metadata| {
        metadata["processingModes"]["recording"]["properties"]["recordVideo"].as_str()
            == Some("False")
    });
    let spoken_language = metadata
        .iter()
        .find_map(|metadata| metadata["spokenLanguage"].as_str())
        .filter(|language| !language.is_empty())
        .map(str::to_owned);
    let started_by = |mode: &str| {
        metadata
            .iter()
            .map(|metadata| &metadata["processingModes"][mode])
            .filter(|mode| mode["state"].as_str() == Some("Active"))
            .find_map(|mode| mode["userId"].as_str())
            .filter(|user| !user.is_empty())
            .map(str::to_owned)
    };
    known.then(|| CaptionBot {
        mri: mri.to_owned(),
        command_url,
        active,
        recording,
        audio_only,
        spoken_language,
        recording_by: started_by("recording"),
        transcript_by: started_by("realTimeTranscript"),
    })
}

/// Who applied together mode for everyone. With several, the first one counts.
fn together_for_all(participant: &Value, endpoints: &[&Value]) -> Option<String> {
    std::iter::once(participant)
        .chain(endpoints.iter().copied())
        .flat_map(|holder| holder["publishedStates"].as_array().into_iter().flatten())
        .filter(|state| state["stateType"] == TOGETHER_STATE)
        .min_by_key(|state| state["typeRank"].as_u64().unwrap_or(u64::MAX))
        .map(|state| {
            let by = &state["content"]["pinningUserMri"];
            by.as_str().unwrap_or_default().to_owned()
        })
}

fn published_state(
    participant: &Value,
    endpoints: &[&Value],
    state_type: &str,
) -> Option<PublishedState> {
    std::iter::once(participant)
        .chain(endpoints.iter().copied())
        .flat_map(|holder| holder["publishedStates"].as_array().into_iter().flatten())
        .filter(|state| state["stateType"].as_str() == Some(state_type))
        .find_map(|state| {
            let state_id = match &state["stateId"] {
                Value::String(text) => text.clone(),
                Value::Null => return None,
                other => other.to_string(),
            };
            Some(PublishedState {
                state_id,
                rank: state["typeRank"].as_u64().unwrap_or(u64::MAX),
            })
        })
}

fn stream_summaries(in_call: &[&&Value]) -> Vec<String> {
    in_call
        .iter()
        .flat_map(|endpoint| {
            endpoint["call"]["mediaStreams"]
                .as_array()
                .into_iter()
                .flatten()
        })
        .map(|stream| {
            format!(
                "{} source {} {} request {}",
                stream["type"].as_str().unwrap_or("?"),
                stream["sourceId"],
                stream["direction"].as_str().unwrap_or("?"),
                stream["mdRequestId"]
            )
        })
        .collect()
}

fn is_own_screen_stream(
    member_mri: &str,
    stream: &ScreenStream,
    own_mri: &str,
    own_endpoint_id: &str,
    own_participant_id: &str,
) -> bool {
    member_mri == own_mri
        && ((!own_endpoint_id.is_empty()
            && stream.endpoint_id.eq_ignore_ascii_case(own_endpoint_id))
            || (!own_participant_id.is_empty()
                && stream
                    .participant_id
                    .as_deref()
                    .is_some_and(|id| id.eq_ignore_ascii_case(own_participant_id))))
}

fn is_screen_type(kind: &str) -> bool {
    kind == SCREEN || kind == X_SCREEN
}

fn is_screen_stream(stream: &Value) -> bool {
    match stream["type"].as_str() {
        Some(kind) if is_screen_type(kind) => true,
        Some(VIDEO) => stream["label"].as_str().is_some_and(is_screen_type),
        _ => false,
    }
}

fn screen_streams(in_call: &[(&str, &Value)]) -> Vec<ScreenStream> {
    in_call
        .iter()
        .flat_map(|(key, endpoint)| {
            let endpoint_id = endpoint["endpointId"]
                .as_str()
                .filter(|id| !id.is_empty())
                .unwrap_or(key);
            let participant_id = endpoint["participantId"]
                .as_str()
                .filter(|id| !id.is_empty())
                .map(str::to_owned);
            endpoint["call"]["mediaStreams"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|stream| is_screen_stream(stream))
                .map(move |stream| ScreenStream {
                    endpoint_id: endpoint_id.to_owned(),
                    participant_id: participant_id.clone(),
                    direction: stream["direction"]
                        .as_str()
                        .unwrap_or_default()
                        .to_ascii_lowercase(),
                    source_id: source_id(&stream["sourceId"]),
                    md_request_id: source_id(&stream["mdRequestId"]),
                })
        })
        .collect()
}

fn sending_source(in_call: &[&&Value], stream_type: &str) -> Option<u32> {
    in_call
        .iter()
        .flat_map(|endpoint| {
            endpoint["call"]["mediaStreams"]
                .as_array()
                .into_iter()
                .flatten()
        })
        .filter(|stream| {
            let kind = match stream["type"].as_str() {
                _ if stream["label"] == PANORAMA_LABEL => Some(PANORAMA_LABEL),
                Some(VIDEO) if stream["label"].as_str().is_some_and(is_screen_type) => Some(SCREEN),
                Some(kind) if is_screen_type(kind) => Some(SCREEN),
                kind => kind,
            };
            kind == Some(stream_type)
        })
        .filter(|stream| {
            stream["direction"]
                .as_str()
                .is_some_and(|direction| SENDING_DIRECTIONS.contains(&direction))
        })
        .find_map(|stream| source_id(&stream["sourceId"]))
}

fn audio_streams(endpoint: &Value) -> impl Iterator<Item = &Value> {
    endpoint["call"]["mediaStreams"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|stream| stream["type"].as_str() == Some(AUDIO))
}

fn endpoint_muted(endpoint: &Value) -> bool {
    endpoint["endpointState"]["state"]["isMuted"].as_bool() == Some(true)
        || endpoint_server_muted(endpoint)
}

fn endpoint_server_muted(endpoint: &Value) -> bool {
    audio_streams(endpoint).any(|stream| stream["serverMuted"].as_bool() == Some(true))
}

fn source_id(value: &Value) -> Option<u32> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.parse().ok())
        .and_then(|id| u32::try_from(id).ok())
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_direct_call_lists_both_people_until_the_mixer_reports() {
        let mut roster = Roster::default();
        assert!(roster.apply(&direct_roster(&[
            ("8:orgid:me", "Me"),
            ("8:orgid:bea", "Bea")
        ])));
        assert_eq!(roster.members().len(), 2);
        assert!(!roster.apply(&direct_roster(&[
            ("8:orgid:me", "Me"),
            ("8:orgid:bea", "Bea")
        ])));
    }

    use serde_json::json;

    use super::*;

    fn delta(participants: Value) -> Value {
        json!({"type": "Delta", "sequenceNumber": 1, "participants": participants})
    }

    fn participant(name: &str, version: u64, state: &str, muted: bool, source: u32) -> Value {
        json!({
            "version": version,
            "state": state,
            "details": {"displayName": name},
            "endpoints": {"ep": {
                "call": {"mediaStreams": [{"type": "audio", "sourceId": source, "serverMuted": false},
                                           {"type": "video", "sourceId": source + 1}]},
                "endpointState": {"state": {"isMuted": muted}},
            }},
        })
    }

    #[test]
    fn active_participants_join_and_inactive_ones_leave() {
        let mut roster = Roster::default();
        assert!(roster.apply(&delta(json!({
            "8:orgid:a": participant("Ana", 1, "active", false, 201),
            "8:orgid:b": participant("Bo", 1, "active", true, 301),
        }))));
        assert_eq!(roster.members().len(), 2);
        assert!(
            roster
                .members()
                .iter()
                .any(|member| member.display_name == "Bo" && member.muted)
        );
        assert!(roster.apply(&delta(
            json!({"8:orgid:b": participant("Bo", 2, "inactive", true, 301)})
        )));
        assert_eq!(roster.members().len(), 1);
        assert_eq!(roster.members()[0].mri, "8:orgid:a");
    }

    #[test]
    fn hold_requires_every_stream_inactive_and_resume_keeps_the_participant() {
        let mut roster = Roster::default();
        let mut person = participant("Ana", 1, ACTIVE, true, 201);
        person["endpoints"]["ep"]["call"]["mediaStreams"] = json!([
            {"type": "audio", "direction": "recvonly"},
            {"type": "video", "direction": "inactive"},
            {"type": "data", "direction": "inactive"}
        ]);
        roster.apply(&delta(json!({"ana": person})));
        assert!(roster.entries()[0].muted);
        assert!(!roster.entries()[0].on_hold);

        person["version"] = json!(2);
        person["endpoints"]["ep"]["call"]["mediaStreams"][0]["direction"] = json!("inactive");
        person["endpoints"]["companion"] = json!({
            "mappedTo": "ep", "call": {"mediaStreams": [{"type": "video", "direction": "sendrecv", "sourceId": 5}]}
        });
        assert!(roster.apply(&delta(json!({"ana": person}))));
        assert!(roster.entries()[0].on_hold);
        assert!(!roster.entries()[0].has_video);
        assert_eq!(roster.members()[0].mri, "ana");
        assert!(roster.members()[0].joined);
        roster.apply(&delta(json!({"ana": {"version": 3, "state": "active"}})));
        assert!(roster.entries()[0].on_hold);

        person["version"] = json!(4);
        person["endpoints"]["ep"]["call"]["mediaStreams"][0]["direction"] = json!("sendrecv");
        assert!(roster.apply(&delta(json!({"ana": person}))));
        assert_eq!(roster.entries().len(), 1);
        assert!(!roster.entries()[0].on_hold);
    }

    #[test]
    fn a_role_stays_until_an_update_names_another_one() {
        let mut roster = Roster::default();
        let mut person = participant("Ana", 1, ACTIVE, false, 201);
        person["meetingRole"] = json!("attendee");
        roster.apply(&delta(json!({"ana": person})));
        let mut role_after = |version: u64, change: Value| {
            let mut update = json!({"version": version, "state": "active"});
            update
                .as_object_mut()
                .unwrap()
                .extend(change.as_object().unwrap().clone());
            roster.apply(&delta(json!({"ana": update})));
            roster.entries()[0].role
        };
        assert_eq!(role_after(2, json!({})), Some(MeetingRole::Attendee));
        assert_eq!(
            role_after(3, json!({"role": "presenter"})),
            Some(MeetingRole::Presenter)
        );
        assert_eq!(role_after(4, json!({"meetingRole": null})), None);
    }

    #[test]
    fn empty_incomplete_or_partly_active_streams_are_not_hold() {
        for streams in [
            json!([]),
            json!([{"type":"audio"}]),
            json!([{"type":"audio","direction":"inactive"}, {"type":"data","direction":"sendrecv"}]),
        ] {
            let mut roster = Roster::default();
            let mut person = participant("Ana", 1, ACTIVE, false, 201);
            person["endpoints"]["ep"]["call"]["mediaStreams"] = streams;
            roster.apply(&delta(json!({"ana": person})));
            assert!(!roster.entries()[0].on_hold);
        }
    }

    #[test]
    fn older_versions_are_ignored() {
        let mut roster = Roster::default();
        roster.apply(&delta(
            json!({"8:orgid:a": participant("Ana", 5, "active", false, 201)}),
        ));
        let changed = roster.apply(&delta(
            json!({"8:orgid:a": participant("Old", 4, "active", true, 201)}),
        ));
        assert!(!changed);
        assert_eq!(roster.members()[0].display_name, "Ana");
        assert!(!roster.members()[0].muted);
    }

    #[test]
    fn a_delayed_update_cannot_restore_a_departed_guest_but_a_new_join_can() {
        let mut roster = Roster::default();
        let joined = delta(json!({"guest": participant("Guest", 4, "active", false, 201)}));
        roster.apply(&joined);
        assert!(!roster.apply(&delta(json!({"guest": {"version": 5}}))));
        assert_eq!(roster.members().len(), 1);
        roster
            .apply(&json!({"sequenceNumber": 5, "participants": {"guest": {"state": "inactive"}}}));
        assert!(roster.entries().is_empty());
        assert!(!roster.apply(&joined));
        assert!(roster.apply(&delta(
            json!({"guest": participant("Guest", 6, "active", false, 201)})
        )));
        assert_eq!(roster.entries().len(), 1);
    }

    #[test]
    fn queued_deltas_cannot_restore_someone_absent_from_the_join_answer() {
        let mut roster = Roster::default();
        roster.apply_snapshot(&json!({"sequenceNumber": 9, "participants": {}}));
        for version in [7, 9, 10] {
            let update = delta(json!({"guest": participant("Guest", version, ACTIVE, false, 201)}));
            assert_eq!(roster.apply(&update), version > 9);
        }
        assert_eq!(roster.members().len(), 1);
    }

    #[test]
    fn a_partial_join_answer_lets_people_it_left_out_come_in() {
        let mut roster = Roster::default();
        let me = participant("Me", 3, ACTIVE, false, 101);
        roster.apply_snapshot(&json!({
            "sequenceNumber": 9,
            "participantCounts": {"totalParticipants": 3},
            "participants": {"me": me},
        }));
        assert_eq!(roster.members().len(), 1);
        for (mri, version) in [("ana", 4), ("bob", 7)] {
            let update = delta(json!({mri: participant(mri, version, ACTIVE, false, 201)}));
            assert!(roster.apply(&update));
        }
        assert_eq!(roster.members().len(), 3);
    }

    #[test]
    fn an_answer_given_in_the_lobby_lets_the_people_in_the_call_come_in() {
        let mut roster = Roster::default();
        let waiting = json!({"version": 3, "state": ACTIVE, "details": {"displayName": "Me"}, "endpoints": {"ep": {"lobby": {"mediaStreams": []}}}});
        roster.apply_snapshot(&json!({"sequenceNumber": 9, "participants": {"me": waiting}}));
        let update = delta(json!({"ana": participant("Ana", 4, ACTIVE, false, 201)}));
        assert!(roster.apply(&update));
        assert_eq!(roster.members().len(), 2);
    }

    #[test]
    fn the_join_answer_fixture_is_complete_and_keeps_stale_deltas_out() {
        let answer: Value = serde_json::from_str(JOIN_ANSWER).unwrap();
        assert!(!snapshot_is_partial(&answer["roster"]));
        let mut roster = Roster::default();
        roster.apply_snapshot(&answer["roster"]);
        let stale = delta(json!({"8:orgid:gone": participant("Gone", 2, ACTIVE, false, 901)}));
        assert!(!roster.apply(&stale));
    }

    #[test]
    fn a_partial_answer_keeps_old_updates_out_for_the_people_it_lists() {
        let mut roster = Roster::default();
        let waiting = json!({"version": 3, "state": ACTIVE, "details": {"displayName": "Me"}, "endpoints": {"ep": {"lobby": {"mediaStreams": []}}}});
        roster.apply_snapshot(&json!({
            "sequenceNumber": 9,
            "participantCounts": {"totalParticipants": 3},
            "participants": {"me": waiting, "ana": {"version": 5, "state": "inactive"}},
        }));
        assert_eq!(roster.members().len(), 1);
        // Ana left before the answer: a queued older delta must not bring her back.
        let old = delta(json!({"ana": participant("Ana", 7, ACTIVE, false, 201)}));
        assert!(!roster.apply(&old));
        // My own older state cannot replace the answer's either.
        let old_me = delta(json!({"me": participant("Me", 8, ACTIVE, false, 101)}));
        assert!(!roster.apply(&old_me));
        // Nor one at the answer's own sequence number.
        let same_me = delta(json!({"me": participant("Me", 9, ACTIVE, false, 101)}));
        assert!(!roster.apply(&same_me));
        assert!(roster.members()[0].in_lobby);
        // A newer update of mine still counts.
        let new_me = delta(json!({"me": participant("Me", 10, ACTIVE, false, 101)}));
        assert!(roster.apply(&new_me));
        assert!(!roster.members()[0].in_lobby);
        // Someone the answer left out still comes in, and newer updates still count.
        let bob = delta(json!({"bob": participant("Bob", 6, ACTIVE, false, 301)}));
        assert!(roster.apply(&bob));
        let back = delta(json!({"ana": participant("Ana", 10, ACTIVE, false, 201)}));
        assert!(roster.apply(&back));
        assert_eq!(roster.members().len(), 3);
    }

    #[test]
    fn a_full_roster_does_not_override_a_newer_listed_participant() {
        let mut roster = Roster::default();
        let me = participant("Me", 3, ACTIVE, false, 101);
        roster.apply_snapshot(&json!({
            "sequenceNumber": 9,
            "participantCounts": {"totalParticipants": 3},
            "participants": {"me": me.clone()},
        }));
        roster.apply_snapshot(&json!({
            "type": "MultiPartyEndpoint",
            "sequenceNumber": 5,
            "participants": {},
        }));
        assert_eq!(roster.members()[0].mri, "me");
        roster.apply_snapshot(&json!({
            "type": "MultiPartyEndpoint",
            "sequenceNumber": 10,
            "participants": {"me": me},
        }));
        assert!(!roster.apply(&delta(json!({
            "me": {"version": 9, "state": "inactive"},
        }))));
        assert_eq!(roster.members()[0].mri, "me");
    }

    #[test]
    fn a_newer_complete_answer_updates_someone_a_partial_answer_listed() {
        let mut roster = Roster::default();
        roster.apply_snapshot(&json!({
            "sequenceNumber": 9,
            "participantCounts": {"totalParticipants": 3},
            "participants": {"ana": participant("Ana", 3, ACTIVE, false, 201)},
        }));
        assert!(!roster.members()[0].muted);
        roster.apply_snapshot(&json!({
            "sequenceNumber": 10,
            "participants": {"ana": participant("Ana", 4, ACTIVE, true, 201)},
        }));
        assert!(roster.members()[0].muted);
        // Older updates still cannot replace the complete answer.
        let old = delta(json!({"ana": participant("Ana", 9, ACTIVE, false, 201)}));
        assert!(!roster.apply(&old));
        assert!(roster.members()[0].muted);
    }

    #[test]
    fn a_newer_partial_answer_updates_someone_an_older_answer_listed() {
        let mut roster = Roster::default();
        let partial = |sequence: u64, ana: Value| {
            json!({
                "sequenceNumber": sequence,
                "participantCounts": {"totalParticipants": 3},
                "participants": {"ana": ana},
            })
        };
        roster.apply_snapshot(&partial(9, participant("Ana", 3, ACTIVE, false, 201)));
        roster.apply_snapshot(&json!({
            "sequenceNumber": 10,
            "participants": {"ana": participant("Ana", 4, ACTIVE, false, 201)},
        }));
        roster.apply_snapshot(&partial(11, participant("Ana", 10, ACTIVE, true, 201)));
        assert!(roster.members()[0].muted);
        let old = delta(json!({"ana": participant("Ana", 11, ACTIVE, false, 201)}));
        assert!(!roster.apply(&old));
        assert!(roster.members()[0].muted);
    }

    #[test]
    fn a_newer_complete_answer_brings_back_someone_a_partial_answer_showed_gone() {
        let mut roster = Roster::default();
        roster.apply_snapshot(&json!({
            "sequenceNumber": 9,
            "participantCounts": {"totalParticipants": 3},
            "participants": {
                "me": participant("Me", 2, ACTIVE, false, 101),
                "ana": {"version": 3, "state": "inactive"},
            },
        }));
        assert_eq!(roster.members().len(), 1);
        roster.apply_snapshot(&json!({
            "sequenceNumber": 10,
            "participants": {
                "me": participant("Me", 2, ACTIVE, false, 101),
                "ana": participant("Ana", 4, ACTIVE, false, 201),
            },
        }));
        assert_eq!(roster.members().len(), 2);
        let old = delta(json!({"ana": {"version": 9, "state": "inactive"}}));
        assert!(!roster.apply(&old));
        assert_eq!(roster.members().len(), 2);
    }

    #[test]
    fn after_a_partial_answer_someone_seen_leaving_stays_out() {
        let mut roster = Roster::default();
        roster.apply_snapshot(&json!({
            "sequenceNumber": 9,
            "participantCounts": {"totalParticipants": 3},
            "participants": {"me": participant("Me", 3, ACTIVE, false, 101)},
        }));
        let joined = delta(json!({"ana": participant("Ana", 4, ACTIVE, false, 201)}));
        let left = delta(json!({"ana": {"version": 6, "state": "inactive"}}));
        // Older than the answer, but the answer left Ana out: her join counts.
        assert!(roster.apply(&joined));
        assert!(roster.apply(&left));
        // Delivered again after her departure, the older join cannot bring her back.
        assert!(!roster.apply(&joined));
        assert_eq!(roster.members().len(), 1);
    }

    #[test]
    fn a_full_endpoint_push_with_counts_is_complete_and_removes_who_left() {
        let mut roster = Roster::default();
        roster.apply(&delta(json!({
            "ana": participant("Ana", 1, ACTIVE, false, 201),
            "gone": participant("Bo", 1, ACTIVE, false, 301),
        })));
        let mut ana = participant("Ana", 4, ACTIVE, false, 201);
        ana.as_object_mut().unwrap().remove("state");
        let full = json!({"type": "MultiPartyEndpoint", "sequenceNumber": 5,
            "participantCounts": {"totalParticipants": 2},
            "participants": {"ana": ana}});
        assert!(!snapshot_is_partial(&full));
        assert!(roster.apply(&full));
        assert_eq!(roster.entries().len(), 1);
        assert_eq!(roster.entries()[0].mri, "ana");
    }

    #[test]
    fn a_total_above_an_answer_that_lists_others_is_no_partial_answer() {
        let mut participants = serde_json::Map::new();
        for (index, mri) in ["me", "ana", "bob"].into_iter().enumerate() {
            let version = u64::try_from(index).unwrap() + 2;
            participants.insert(mri.into(), participant(mri, version, ACTIVE, false, 101));
        }
        assert!(!snapshot_is_partial(&json!({
            "sequenceNumber": 9,
            "participantCounts": {"totalParticipants": 40},
            "participants": participants,
        })));
    }

    #[test]
    fn a_host_whose_call_leg_is_not_up_yet_is_no_lobby_answer() {
        let host = json!({"version": 3, "state": ACTIVE, "details": {"displayName": "Host"}, "endpoints": {"ep": {"endpointState": {}}}});
        assert!(!snapshot_is_partial(
            &json!({"sequenceNumber": 9, "participants": {"host": host}})
        ));
    }

    #[test]
    fn a_complete_join_answer_still_keeps_stale_deltas_out() {
        let mut roster = Roster::default();
        roster.apply_snapshot(&json!({
            "sequenceNumber": 9,
            "participantCounts": {"totalParticipants": 1},
            "participants": {"me": participant("Me", 3, ACTIVE, false, 101)},
        }));
        let stale = delta(json!({"gone": participant("Gone", 7, ACTIVE, false, 201)}));
        assert!(!roster.apply(&stale));
        assert_eq!(roster.members().len(), 1);
    }

    #[test]
    fn a_repeated_delta_changes_nothing() {
        let mut roster = Roster::default();
        let body = delta(json!({"8:orgid:a": participant("Ana", 1, "active", false, 201)}));
        assert!(roster.apply(&body));
        assert!(!roster.apply(&body));
    }

    #[test]
    fn server_mute_counts_as_muted() {
        let mut roster = Roster::default();
        let mut forced = participant("Ana", 1, "active", false, 201);
        forced["endpoints"]["ep"]["call"]["mediaStreams"][0]["serverMuted"] = json!(true);
        roster.apply(&delta(json!({"8:orgid:a": forced})));
        assert!(roster.members()[0].muted);
        assert!(roster.members()[0].server_muted);
        let mut local = participant("Ana", 2, "active", true, 201);
        local["endpoints"]["ep"]["call"]["mediaStreams"][0]["serverMuted"] = json!(false);
        roster.apply(&delta(json!({"8:orgid:a": local})));
        assert!(roster.members()[0].muted);
        assert!(!roster.members()[0].server_muted);
    }

    #[test]
    fn full_endpoint_push_repairs_a_missed_mute_and_departure_without_losing_newer_changes() {
        let mut roster = Roster::default();
        roster.apply(&delta(json!({
            "ana":participant("Ana", 1, ACTIVE, false, 201),
            "gone":participant("Bo", 1, ACTIVE, false, 301),
            "subscriber":participant("Dee", 1, ACTIVE, false, 501),
            "later":participant("Cai", 6, ACTIVE, false, 401)
        })));
        let mut muted = participant("Ana", 4, ACTIVE, true, 201);
        muted.as_object_mut().unwrap().remove("state");
        let mut full = json!({"type":"MultiPartyEndpoint","sequenceNumber":5,
            "participants":{"ana":muted,"subscriber":{"endpoints":{"ep":{}}}}});
        assert!(roster.apply(&full));
        assert_eq!(roster.entries().len(), 2);
        assert!(roster.entries()[0].muted);
        assert_eq!(roster.entries()[1].mri, "later");
        full["sequenceNumber"] = json!(4);
        full["participants"] = json!({});
        assert!(!roster.apply(&full));
        roster.apply(&json!({"sequenceNumber":7,"participants":{"ana":{"state":"active"}}}));
        assert!(roster.entries()[0].muted);
        roster.apply(&delta(
            json!({"ana":participant("Ana", 8, ACTIVE, false, 201)}),
        ));
        assert!(!roster.entries()[0].muted);
    }

    #[test]
    fn live_rosters_do_not_infer_membership_from_preview_endpoints() {
        let body = json!({"type":"MultiPartyEndpoint", "sequenceNumber":5, "participants":{
            "subscriber":{"endpoints":{"ep":{}}},
            "preheated":{"endpoints":{"ep":{"call":{}, "endpointState":{"endpointProperties":{"preheatProperties":1}}}}},
            "waiting":{"state":"active", "endpoints":{"ep":{"lobby":{}}}}
        }});
        let mut roster = Roster::default();
        roster.apply_snapshot(&body);
        roster.apply(&body);
        assert_eq!(roster.entries().len(), 1);
        assert_eq!(roster.lobby_mris(), ["waiting"]);
    }

    #[test]
    fn lobby_endpoints_are_marked_and_admission_clears_it() {
        let mut roster = Roster::default();
        roster.apply(&delta(json!({"8:orgid:me": {
            "version": 1, "state": "active", "details": {"displayName": "Me"},
            "endpoints": {"ep": {"lobby": {"mediaStreams": []}}},
        }})));
        assert_eq!(roster.is_in_lobby("8:orgid:me"), Some(true));
        roster.apply(&delta(
            json!({"8:orgid:me": participant("Me", 2, "active", true, 201)}),
        ));
        assert_eq!(roster.is_in_lobby("8:orgid:me"), Some(false));
        assert_eq!(roster.is_in_lobby("8:orgid:nobody"), None);
    }

    #[test]
    fn lobby_mris_lists_only_people_waiting() {
        let mut roster = Roster::default();
        let waiting = |name: &str| json!({"version": 1, "state": "active", "details": {"displayName": name}, "endpoints": {"ep": {"lobby": {"mediaStreams": []}}}});
        roster.apply(&delta(json!({
            "8:teamsvisitor:one": waiting("One"),
            "8:orgid:me": participant("Me", 1, "active", true, 201),
            "8:teamsvisitor:two": waiting("Two"),
        })));
        let mut waiting_mris = roster.lobby_mris();
        waiting_mris.sort();
        assert_eq!(
            waiting_mris,
            vec![
                "8:teamsvisitor:one".to_owned(),
                "8:teamsvisitor:two".to_owned()
            ]
        );
    }

    #[test]
    fn lobby_counts_come_from_participant_counts() {
        let mut roster = Roster::default();
        roster
            .apply(&json!({"participantCounts": {"lobbyParticipants": 3, "totalParticipants": 5}}));
        assert_eq!(roster.lobby_count, 3);
    }

    #[test]
    fn speaking_sources_map_to_participants() {
        let mut roster = Roster::default();
        roster.apply(&delta(json!({
            "8:orgid:a": participant("Ana", 1, "active", false, 201),
            "8:orgid:b": participant("Bo", 1, "active", false, 301),
        })));
        assert_eq!(
            roster.mris_for_sources(&[301]),
            vec!["8:orgid:b".to_owned()]
        );
        assert!(roster.mris_for_sources(&[999]).is_empty());
    }

    fn sending(mut person: Value, video: Option<u32>, screen: Option<u32>) -> Value {
        let streams = person["endpoints"]["ep"]["call"]["mediaStreams"]
            .as_array_mut()
            .unwrap();
        streams.clear();
        streams.push(json!({"type": "audio", "label": "main-audio", "sourceId": 201, "direction": "sendrecv"}));
        streams.push(json!({"type": "video", "label": "main-video", "sourceId": video.unwrap_or(202), "direction": if video.is_some() { "sendonly" } else { "inactive" }}));
        streams.push(json!({"type": "applicationsharing-video", "label": "applicationsharing-video", "sourceId": screen.unwrap_or(212), "direction": if screen.is_some() { "sendrecv" } else { "recvonly" }}));
        person
    }

    #[test]
    fn the_diagnostic_summary_names_nobody() {
        let mut roster = Roster::default();
        let mut me = sending(participant("Me", 1, "active", false, 201), Some(250), None);
        me["meetingRole"] = json!("presenter");
        roster.apply(&delta(json!({
            "8:orgid:me": me,
            "8:orgid:a": sending(participant("Ana", 1, "active", true, 301), None, Some(311)),
        })));
        let summary = roster.diagnostic_summary("8:orgid:me");
        assert_eq!(
            summary,
            "self: role=presenter muted=false server_muted=false lobby=false streams=[audio sendrecv, video sendonly, applicationsharing-video recvonly]; \
             peer 1: role=- muted=true server_muted=false lobby=false streams=[audio sendrecv, video inactive, applicationsharing-video sendrecv]"
        );
        for private in ["orgid", "Me", "Ana", "201", "250", "301", "311"] {
            assert!(!summary.contains(private), "{private} in {summary}");
        }
    }

    fn roster_with_peers(peers: u32, self_last: bool) -> Roster {
        let mut roster = Roster::default();
        let me = || json!({"8:orgid:me": participant("Me", 1, "active", false, 201)});
        if !self_last {
            roster.apply(&delta(me()));
        }
        let mut people = serde_json::Map::new();
        for index in 0..peers {
            people.insert(
                format!("8:orgid:p{index}"),
                participant("Peer", 1, "active", false, 1000 + index * 10),
            );
        }
        roster.apply(&delta(Value::Object(people)));
        if self_last {
            roster.apply(&delta(me()));
        }
        roster
    }

    #[test]
    fn the_diagnostic_summary_lists_no_peer_in_a_large_meeting() {
        let summary = roster_with_peers(300, false).diagnostic_summary("8:orgid:me");
        assert_eq!(
            summary,
            "self: role=- muted=false server_muted=false lobby=false streams=[audio ?, video ?]; 300 peers, 0 muted"
        );
    }

    #[test]
    fn three_peers_keep_the_full_summary() {
        let summary = roster_with_peers(3, false).diagnostic_summary("8:orgid:me");
        assert!(summary.starts_with("self: "), "{summary}");
        assert_eq!(summary.matches("peer ").count(), 3, "{summary}");
        assert!(summary.contains("peer 3: role=- muted=false"), "{summary}");
        assert!(!summary.contains("peers"), "{summary}");
    }

    #[test]
    fn a_remote_mute_changes_the_large_meeting_report_without_identifying_the_peer() {
        let mut roster = roster_with_peers(4, false);
        let mut report = RosterReport::default();
        let own = "8:orgid:me";
        roster.apply(&delta(
            json!({own: participant("Me", 2, ACTIVE, true, 201)}),
        ));
        assert!(
            report
                .line(&roster, own)
                .unwrap()
                .ends_with("4 peers, 0 muted")
        );
        roster.apply(&delta(
            json!({"8:orgid:p1": participant("Peer", 2, ACTIVE, true, 1010)}),
        ));
        let summary = report.line(&roster, own).unwrap();
        assert!(!summary.contains("orgid") && !summary.contains("Peer"));
        assert_eq!(summary.matches("peer ").count(), 0, "{summary}");
        assert!(summary.ends_with("; 4 peers, 1 muted"), "{summary}");
        assert!(report.line(&roster, own).is_none());
    }

    #[test]
    fn self_comes_first_when_it_joins_after_the_peers() {
        for peers in [2, 4, 300] {
            let summary = roster_with_peers(peers, true).diagnostic_summary("8:orgid:me");
            assert!(summary.starts_with("self: "), "{peers}: {summary}");
            assert_eq!(summary.matches("self: ").count(), 1, "{peers}: {summary}");
        }
    }

    #[test]
    fn identical_roster_updates_write_one_line() {
        let roster = roster_with_peers(2, false);
        let mut report = RosterReport::default();
        let first = report.line(&roster, "8:orgid:me");
        assert!(
            first
                .as_deref()
                .is_some_and(|line| line.starts_with("3 participant(s): self: ")),
            "{first:?}"
        );
        assert_eq!(report.line(&roster, "8:orgid:me"), None);
        assert_eq!(report.line(&roster, "8:orgid:me"), None);
        let grown = roster_with_peers(3, false);
        assert!(report.line(&grown, "8:orgid:me").is_some());
        assert_eq!(report.line(&grown, "8:orgid:me"), None);
        assert!(report.line(&roster, "8:orgid:me").is_some());
    }

    #[test]
    fn a_rejoined_presenters_labeled_video_is_selected_as_the_new_screen() {
        let mut roster = Roster::default();
        let update = |person| delta(json!({"presenter": person}));
        roster.apply(&update(sending(
            participant("Presenter", 1, ACTIVE, false, 1),
            None,
            Some(12),
        )));
        assert_eq!(roster.screen_source_of("presenter"), Some(12));
        roster.apply(&update(json!({"version": 2, "state": "inactive"})));
        assert_eq!(roster.screen_share("viewer"), None);

        let mut rejoined = sending(
            participant("Presenter", 3, ACTIVE, false, 1),
            Some(21),
            None,
        );
        let streams = rejoined["endpoints"]["ep"]["call"]["mediaStreams"]
            .as_array_mut()
            .unwrap();
        streams.swap(1, 2);
        streams[1]["type"] = json!(VIDEO);
        streams[1]["sourceId"] = json!(22);
        roster.apply(&update(rejoined.clone()));
        assert_eq!(roster.screen_share("viewer"), None);
        rejoined["version"] = json!(4);
        rejoined["endpoints"]["ep"]["call"]["mediaStreams"][1]["direction"] = json!("sendonly");
        roster.apply(&update(rejoined));
        assert_eq!(
            roster.screen_share("viewer"),
            Some(("presenter".into(), 22))
        );
        assert_eq!(
            roster.video_candidates("viewer"),
            vec![("presenter".into(), 21)]
        );
    }

    #[test]
    fn only_sending_video_streams_are_candidates() {
        let mut roster = Roster::default();
        roster.apply(&delta(json!({
            "8:orgid:me": sending(participant("Me", 1, "active", false, 201), Some(250), None),
            "8:orgid:a": sending(participant("Ana", 1, "active", false, 301), Some(302), None),
            "8:orgid:b": sending(participant("Bo", 1, "active", false, 401), None, None),
            "8:orgid:c": sending(participant("Cy", 1, "active", false, 501), None, Some(512)),
        })));
        assert_eq!(
            roster.video_candidates("8:orgid:me"),
            vec![("8:orgid:a".to_owned(), 302)]
        );
        assert_eq!(
            roster.screen_share("8:orgid:me"),
            Some(("8:orgid:c".to_owned(), 512))
        );
        assert_eq!(roster.screen_share("8:orgid:c"), None);
        let entries = roster.entries();
        assert!(
            entries
                .iter()
                .find(|entry| entry.display_name == "Ana")
                .unwrap()
                .has_video
        );
        assert!(
            !entries
                .iter()
                .find(|entry| entry.display_name == "Bo")
                .unwrap()
                .has_video
        );
        assert!(
            entries
                .iter()
                .find(|entry| entry.display_name == "Cy")
                .unwrap()
                .sharing
        );
    }

    fn with_hand(mut person: Value, state_id: &str, rank: u64) -> Value {
        person["publishedStates"] = json!([
            {"stateType": "spotlight", "stateId": "x", "typeRank": 1},
            {"stateType": "raiseHands", "content": {"skinTone": 2}, "stateId": state_id, "typeRank": rank},
        ]);
        person
    }

    #[test]
    fn published_states_carry_the_raised_hand_and_its_queue_rank() {
        let mut roster = Roster::default();
        roster.apply(&delta(json!({
            "8:orgid:a": with_hand(participant("Ana", 1, "active", false, 201), "s-1", 2),
            "8:orgid:b": with_hand(participant("Bo", 1, "active", false, 301), "s-2", 1),
            "8:orgid:c": participant("Cy", 1, "active", false, 401),
        })));
        assert_eq!(
            roster.hand_of("8:orgid:a"),
            Some(&RaisedHand {
                state_id: "s-1".into(),
                rank: 2
            })
        );
        assert_eq!(roster.hand_of("8:orgid:b").map(|hand| hand.rank), Some(1));
        assert_eq!(roster.hand_of("8:orgid:c"), None);
        let entries = roster.entries();
        assert!(
            entries
                .iter()
                .find(|entry| entry.display_name == "Bo")
                .unwrap()
                .hand
                .is_some()
        );
    }

    #[test]
    fn the_roster_knows_who_consented_to_the_recording() {
        let mut consented = participant("Ana", 1, "active", false, 201);
        consented["publishedStates"] =
            json!([{"stateType": "consentToRecording", "content": {}, "stateId": "s-1"}]);
        let mut denied = participant("Bo", 1, "active", false, 301);
        denied["publishedStates"] =
            json!([{"stateType": "denyConsentToRecording", "content": {}, "stateId": "s-2"}]);
        let mut roster = Roster::default();
        roster.apply(&delta(json!({"8:orgid:a": consented, "8:orgid:b": denied})));
        assert!(roster.consented_to_recording("8:orgid:a"));
        assert!(!roster.consented_to_recording("8:orgid:b"));
        assert!(!roster.consented_to_recording("8:orgid:c"));

        let reduced = json!({"version": 2, "state": "active", "details": {"displayName": "Ana"}});
        roster.apply(&delta(json!({"8:orgid:a": reduced})));
        assert!(roster.consented_to_recording("8:orgid:a"));
        roster.apply(&delta(
            json!({"8:orgid:a": participant("Ana", 3, "active", false, 201)}),
        ));
        assert!(!roster.consented_to_recording("8:orgid:a"));
    }

    #[test]
    fn lowering_removes_the_key_and_the_hand() {
        let mut roster = Roster::default();
        roster.apply(&delta(
            json!({"8:orgid:a": with_hand(participant("Ana", 1, "active", false, 201), "s-1", 1)}),
        ));
        assert!(roster.apply(&delta(
            json!({"8:orgid:a": participant("Ana", 2, "active", false, 201)})
        )));
        assert_eq!(roster.hand_of("8:orgid:a"), None);
    }

    #[test]
    fn endpoint_level_published_states_count_too() {
        let mut roster = Roster::default();
        let mut person = participant("Ana", 1, "active", false, 201);
        person["endpoints"]["ep"]["publishedStates"] =
            json!([{"stateType": "raiseHands", "stateId": 7, "typeRank": 3}]);
        roster.apply(&delta(json!({"8:orgid:a": person})));
        assert_eq!(
            roster.hand_of("8:orgid:a"),
            Some(&RaisedHand {
                state_id: "7".into(),
                rank: 3
            })
        );
    }

    #[test]
    fn missing_name_keeps_the_known_one() {
        let mut roster = Roster::default();
        roster.apply(&delta(
            json!({"8:orgid:a": participant("Ana", 1, "active", false, 201)}),
        ));
        roster.apply(&delta(json!({"8:orgid:a": {"version": 2, "state": "active", "endpoints": {"ep": {"call": {}}}}})));
        assert_eq!(roster.members()[0].display_name, "Ana");
    }

    fn lobby_guest(name: &str, version: u64) -> Value {
        json!({"version": version, "state": "active", "details": {"displayName": name}, "endpoints": {"ep": {"lobby": {"mediaStreams": []}}}})
    }

    #[test]
    fn people_in_the_lobby_are_listed_with_their_names_and_counted() {
        let mut roster = Roster::default();
        let mut body = delta(json!({
            "8:orgid:me": participant("Me", 1, "active", false, 201),
            "8:orgid:g1": lobby_guest("Gast Eins", 1),
            "8:orgid:g2": lobby_guest("Gast Zwei", 1),
        }));
        body["participantCounts"] = json!({"lobbyParticipants": 2});
        roster.apply(&body);
        assert_eq!(roster.lobby_count, 2);
        let waiting: Vec<String> = roster
            .entries()
            .into_iter()
            .filter(|entry| entry.in_lobby)
            .map(|entry| entry.display_name)
            .collect();
        assert_eq!(
            waiting,
            vec!["Gast Eins".to_owned(), "Gast Zwei".to_owned()]
        );
        assert!(roster.video_candidates("8:orgid:me").is_empty());
        roster.apply(&delta(
            json!({"8:orgid:g1": participant("Gast Eins", 2, "active", true, 301)}),
        ));
        assert_eq!(roster.is_in_lobby("8:orgid:g1"), Some(false));
        roster.apply(&delta(
            json!({"8:orgid:g2": participant("Gast Zwei", 2, "inactive", true, 401)}),
        ));
        assert_eq!(roster.is_in_lobby("8:orgid:g2"), None);
    }

    fn with_spotlight(mut person: Value, state_id: &str, rank: u64) -> Value {
        person["publishedStates"] = json!([{"stateType": "spotlight", "content": {}, "stateId": state_id, "typeRank": rank}]);
        person
    }

    #[test]
    fn a_spotlight_state_marks_the_participant_and_vanishes_when_removed() {
        let mut roster = Roster::default();
        roster.apply(&delta(json!({
            "8:orgid:a": with_spotlight(participant("Ana", 1, "active", false, 201), "sp-1", 1),
            "8:orgid:b": participant("Bo", 1, "active", false, 301),
        })));
        assert_eq!(
            roster.spotlight_of("8:orgid:a"),
            Some(&Spotlight {
                state_id: "sp-1".into(),
                rank: 1
            })
        );
        assert_eq!(roster.spotlight_of("8:orgid:b"), None);
        assert_eq!(roster.hand_of("8:orgid:a"), None);
        assert!(
            roster
                .entries()
                .iter()
                .find(|entry| entry.display_name == "Ana")
                .unwrap()
                .spotlight
                .is_some()
        );
        roster.apply(&delta(
            json!({"8:orgid:a": participant("Ana", 2, "active", false, 201)}),
        ));
        assert_eq!(roster.spotlight_of("8:orgid:a"), None);
    }

    #[test]
    fn the_together_bot_brings_its_data_source_and_who_applied_it_for_everyone() {
        let mut roster = Roster::default();
        let mut bot = participant("", 1, "active", false, 426);
        let endpoint = bot["endpoints"]
            .as_object_mut()
            .unwrap()
            .values_mut()
            .next()
            .unwrap();
        let streams = endpoint["call"]["mediaStreams"].as_array_mut().unwrap();
        streams[1]["direction"] = json!("sendonly");
        streams.push(json!({"type": "data", "label": "data", "sourceId": 429}));
        bot["endpoints"]["wide"] = json!({
            "call": {"mediaStreams": [{
                "type": "xvideo", "label": "panoramic-video", "sourceId": 428, "direction": "sendonly",
            }]},
            "endpointMetadata": {"mediaCompositionBot": {"compositions": [
                {"compositionType": "Audience", "label": "main-video", "id": 7},
                {"compositionType": "Audience", "label": "panoramic-video", "id": 8},
            ]}},
        });
        bot["publishedStates"] = json!([{
            "stateType": "togetherMode", "stateId": "t-1", "typeRank": 1,
            "content": {"pinningUserMri": "8:orgid:ana"},
        }]);
        roster.apply(&delta(json!({TOGETHER_BOT_MRI: bot})));
        let bot = roster.together_bot().unwrap();
        assert_eq!(bot.data_source, Some(429));
        assert_eq!(bot.together_for_all.as_deref(), Some("8:orgid:ana"));
        assert_eq!(
            (bot.video_source, bot.panorama_source),
            (Some(427), Some(428))
        );
        assert_eq!(
            (bot.compositions.scene, bot.compositions.panorama),
            (Some(7), Some(8))
        );
        assert_eq!(
            roster.video_candidates("8:orgid:me"),
            [
                (TOGETHER_BOT_MRI.to_owned(), 427),
                (TOGETHER_PANORAMA.to_owned(), 428)
            ]
        );

        let reduced = json!({"version": 2, "state": "active", "details": {"displayName": ""}});
        roster.apply(&delta(json!({TOGETHER_BOT_MRI: reduced})));
        let bot = roster.together_bot().unwrap();
        assert_eq!(bot.data_source, Some(429));
        assert!(bot.together_for_all.is_some());

        let without = participant("", 3, "active", false, 426);
        roster.apply(&delta(json!({TOGETHER_BOT_MRI: without})));
        assert_eq!(roster.together_bot().unwrap().together_for_all, None);
    }

    #[test]
    fn who_controls_the_breakout_rooms_is_read_from_the_endpoint() {
        let mut roster = Roster::for_self("8:orgid:me");
        let mut person = participant("Ana", 1, "active", false, 201);
        person["endpoints"]["ep"]["publishedStates"] =
            json!([{"stateType": "manageBreakoutRooms", "stateId": "rooms-1", "typeRank": 1}]);
        let controls = |roster: &Roster| roster.entries()[0].manages_rooms.is_some();
        roster.apply(&delta(json!({"8:orgid:a": person})));
        assert!(controls(&roster));
        roster.apply(&delta(
            json!({"8:orgid:a": {"version": 2, "state": "active"}}),
        ));
        assert!(controls(&roster));
        let released = participant("Ana", 3, "active", false, 201);
        roster.apply(&delta(json!({"8:orgid:a": released})));
        assert!(!controls(&roster));
    }

    #[test]
    fn a_reduced_update_keeps_the_spotlight() {
        let mut roster = Roster::default();
        let spotlit = with_spotlight(participant("Ana", 1, "active", false, 201), "sp-1", 1);
        roster.apply(&delta(json!({"8:orgid:a": spotlit})));
        let reduced = json!({"version": 2, "state": "active", "details": {"displayName": "Ana"}});
        roster.apply(&delta(json!({"8:orgid:a": reduced})));
        assert!(roster.spotlight_of("8:orgid:a").is_some());
    }

    #[test]
    fn the_organizer_role_comes_from_the_meeting_role() {
        let mut roster = Roster::default();
        let mut host = participant("Me", 1, "active", false, 201);
        host["meetingRole"] = json!("organizer");
        let mut presenter = participant("Ana", 1, "active", false, 301);
        presenter["meetingRole"] = json!("presenter");
        presenter["role"] = json!("admin");
        let mut co_organizer = participant("Bo", 1, "active", false, 401);
        co_organizer["meetingRole"] = json!("coorganizer");
        roster.apply(&delta(
            json!({"8:orgid:me": host, "8:orgid:a": presenter, "8:orgid:b": co_organizer}),
        ));
        assert!(roster.is_organizer("8:orgid:me"));
        assert!(!roster.is_organizer("8:orgid:a"));
        assert!(roster.is_organizer("8:orgid:b"));
    }

    #[test]
    fn roles_and_attendee_limits_reach_the_entries() {
        let mut roster = Roster::default();
        let mut presenter = participant("Ana", 1, "active", false, 201);
        presenter["meetingRole"] = json!("presenter");
        let mut limited = participant("Bo", 1, "active", false, 301);
        limited["meetingRole"] = json!("attendee");
        limited["publishedStates"] = json!([
            {"stateType": "attendeeAudioRestricted", "stateId": "s-1", "typeRank": 1},
            {"stateType": "attendeeVideoUnrestricted", "stateId": "s-2", "typeRank": 2},
        ]);
        roster.apply(&delta(
            json!({"8:orgid:a": presenter, "8:orgid:b": limited}),
        ));
        let entries = roster.entries();
        assert_eq!(entries[0].role, Some(MeetingRole::Presenter));
        assert_eq!(entries[1].role, Some(MeetingRole::Attendee));
        assert_eq!(
            entries[1]
                .limits
                .mic_blocked
                .as_ref()
                .map(|state| state.state_id.as_str()),
            Some("s-1")
        );
        assert_eq!(
            entries[1]
                .limits
                .camera_released
                .as_ref()
                .map(|state| state.state_id.as_str()),
            Some("s-2")
        );
        assert_eq!(entries[1].limits.camera_blocked, None);
        assert_eq!(entries[0].limits, AttendeeLimits::default());
    }

    fn recorder_bot(version: u64, active: bool) -> Value {
        json!({"version": version, "state": "active", "details": {"displayName": "Recorder"}, "meetingRole": "presenter", "endpoints": {"ep": {
            "call": {"mediaStreams": []},
            "endpointMetadata": {
                "commandUrl": "https://api.flightproxy.teams.microsoft.com/api/v2/ep/recorder/v2/oncommand/1",
                "processingModes": {"closedCaptions": {"state": if active { "Active" } else { "Inactive" }}},
            },
        }}})
    }

    #[test]
    fn the_caption_bot_is_found_by_its_command_url_and_state() {
        let mut roster = Roster::default();
        roster.apply(&delta(
            json!({"8:orgid:a": participant("Ana", 1, "active", false, 201)}),
        ));
        assert_eq!(roster.caption_bot(), None);
        roster.apply(&delta(json!({"28:bot": recorder_bot(1, false)})));
        let bot = roster.caption_bot().unwrap();
        assert_eq!(bot.mri, "28:bot");
        assert!(
            bot.command_url
                .as_deref()
                .unwrap()
                .ends_with("/v2/oncommand/1")
        );
        assert!(!bot.active);
        roster.apply(&delta(json!({"28:bot": recorder_bot(2, true)})));
        assert!(roster.caption_bot().unwrap().active);
        roster.apply(&delta(
            json!({"28:bot": {"version": 3, "state": "inactive"}}),
        ));
        assert_eq!(roster.caption_bot(), None);
    }

    #[test]
    fn an_audio_only_recording_shows_in_the_bot_properties() {
        let mut bot = recorder_bot(1, false);
        bot["endpoints"]["ep"]["endpointMetadata"]["processingModes"]["recording"] = json!({"state": "Active", "userId": "8:orgid:ann", "properties": {"recordVideo": "False", "exportFormatType": "Mp4"}});
        bot["endpoints"]["ep"]["endpointMetadata"]["spokenLanguage"] = json!("pt-br");
        let mut roster = Roster::default();
        roster.apply(&delta(json!({"28:bot": bot})));
        let found = roster.caption_bot().unwrap();
        assert!(found.recording && found.audio_only);
        assert_eq!(found.spoken_language.as_deref(), Some("pt-br"));
        assert_eq!(found.recording_by.as_deref(), Some("8:orgid:ann"));
        assert_eq!(found.transcript_by, None);
        roster.apply(&delta(json!({"28:bot": recorder_bot(2, false)})));
        assert!(!roster.caption_bot().unwrap().audio_only);
    }

    const JOIN_ANSWER: &str = include_str!("../tests/fixtures/meeting_join_answer.json");

    #[test]
    fn a_late_joiner_sees_everyone_from_the_join_answer() {
        let answer: Value = serde_json::from_str(JOIN_ANSWER).unwrap();
        let mut roster = Roster::default();
        assert!(roster.apply_snapshot(&answer["roster"]));
        let mut names: Vec<String> = roster
            .entries()
            .into_iter()
            .map(|entry| entry.display_name)
            .collect();
        names.sort();
        assert_eq!(
            names,
            ["Organizer", "Test Guest 1", "Test Guest 2", "Test Guest 3"]
        );
        assert_eq!(
            roster
                .video_candidates("8:orgid:00000000-0000-0000-0000-00000000000a")
                .len(),
            3
        );
        let own_delta = delta(
            json!({"8:orgid:00000000-0000-0000-0000-00000000000a": participant("Organizer", 10, "active", true, 840)}),
        );
        roster.apply(&own_delta);
        assert_eq!(roster.members().len(), 4);
    }

    #[test]
    fn a_snapshot_drops_people_it_no_longer_lists_unless_a_newer_delta_added_them() {
        let mut roster = Roster::default();
        roster.apply(&delta(json!({
            "8:orgid:gone": participant("Gone", 3, "active", false, 201),
            "8:orgid:new": participant("New", 12, "active", false, 301),
        })));
        let snapshot = json!({"type": "Delta", "sequenceNumber": 9, "participants": {"8:orgid:a": participant("Ana", 4, "active", false, 401)}});
        assert!(roster.apply_snapshot(&snapshot));
        let mut mris: Vec<&str> = roster
            .members()
            .iter()
            .map(|member| member.mri.as_str())
            .collect();
        mris.sort();
        assert_eq!(mris, ["8:orgid:a", "8:orgid:new"]);
        assert!(!roster.apply(&delta(json!({
            "8:orgid:gone": participant("Gone", 3, "active", false, 201)
        }))));
    }

    fn waiting(name: &str, version: u64) -> Value {
        json!({"version": version, "state": "active", "details": {"displayName": name},
               "endpoints": {"ep": {"lobby": {"mediaStreams": []}}}})
    }

    fn lobby_snapshot(sequence: u64, participants: Value) -> Value {
        json!({"type": "MultiPartyEndpoint", "sequenceNumber": sequence, "participants": participants})
    }

    fn mris(roster: &Roster) -> Vec<&str> {
        let mut mris: Vec<&str> = roster.members().iter().map(|m| m.mri.as_str()).collect();
        mris.sort();
        mris
    }

    #[test]
    fn people_already_in_the_meeting_show_after_the_lobby_admits_you() {
        let mut roster = Roster::for_self("8:orgid:me");
        roster.apply(&lobby_snapshot(9, json!({"8:orgid:me": waiting("Me", 8)})));
        assert_eq!(roster.is_in_lobby("8:orgid:me"), Some(true));
        roster.apply(
            &json!({"type": "Delta", "sequenceNumber": 12, "participants": {
                "8:orgid:me": participant("Me", 12, "active", false, 201),
                "8:orgid:ana": participant("Ana", 4, "active", false, 301),
            }}),
        );
        assert_eq!(roster.is_in_lobby("8:orgid:me"), Some(false));
        assert_eq!(roster.name_of("8:orgid:ana"), Some("Ana"));
    }

    #[test]
    fn a_floor_set_before_the_lobby_is_cleared_on_admission() {
        let mut roster = Roster::for_self("8:orgid:me");
        roster.apply(&lobby_snapshot(
            9,
            json!({"8:orgid:me": {"version": 8, "state": "active", "details": {"displayName": "Me"}}}),
        ));
        roster.apply(&json!({"type": "Delta", "sequenceNumber": 10, "participants": {"8:orgid:me": waiting("Me", 10)}}));
        assert_eq!(roster.is_in_lobby("8:orgid:me"), Some(true));
        roster.apply(
            &json!({"type": "Delta", "sequenceNumber": 12, "participants": {
                "8:orgid:me": participant("Me", 12, "active", false, 201),
                "8:orgid:ana": participant("Ana", 4, "active", false, 301),
            }}),
        );
        assert_eq!(roster.name_of("8:orgid:ana"), Some("Ana"));
    }

    #[test]
    fn a_late_lobby_roster_does_not_drop_people_after_admission() {
        let mut roster = Roster::for_self("8:orgid:me");
        roster.apply(
            &json!({"type": "Delta", "sequenceNumber": 12, "participants": {
                "8:orgid:me": participant("Me", 12, "active", false, 201),
                "8:orgid:ana": participant("Ana", 4, "active", false, 301),
            }}),
        );
        roster.apply(&lobby_snapshot(9, json!({"8:orgid:me": waiting("Me", 8)})));
        assert_eq!(mris(&roster), ["8:orgid:ana", "8:orgid:me"]);
        assert_eq!(roster.is_in_lobby("8:orgid:me"), Some(false));
        assert!(roster.apply(&delta(
            json!({"8:orgid:ana": participant("Ana", 5, "active", true, 301)})
        )));
    }

    #[test]
    fn a_lobby_roster_drops_lobby_guests_who_left() {
        let mut roster = Roster::for_self("8:orgid:me");
        roster.apply(&lobby_snapshot(
            9,
            json!({
                "8:orgid:me": waiting("Me", 8),
                "8:orgid:bob": waiting("Bob", 7),
            }),
        ));
        roster.apply(&lobby_snapshot(11, json!({"8:orgid:me": waiting("Me", 8)})));
        assert_eq!(mris(&roster), ["8:orgid:me"]);
    }

    #[test]
    fn an_older_lobby_roster_does_not_bring_back_a_guest_who_left() {
        let mut roster = Roster::for_self("8:orgid:me");
        roster.apply(&lobby_snapshot(11, json!({"8:orgid:me": waiting("Me", 8)})));
        assert!(!roster.apply(&lobby_snapshot(
            9,
            json!({"8:orgid:me": waiting("Me", 8), "8:orgid:bob": waiting("Bob", 7)}),
        )));
        assert_eq!(mris(&roster), ["8:orgid:me"]);
    }

    #[test]
    fn a_queued_lobby_delta_does_not_bring_back_a_guest_who_left() {
        let mut roster = Roster::for_self("8:orgid:me");
        roster.apply(&lobby_snapshot(
            9,
            json!({"8:orgid:me": waiting("Me", 8), "8:orgid:bob": waiting("Bob", 7)}),
        ));
        roster.apply(&lobby_snapshot(11, json!({"8:orgid:me": waiting("Me", 8)})));
        assert!(!roster.apply(&delta(json!({"8:orgid:bob": waiting("Bob", 7)}))));
        assert_eq!(mris(&roster), ["8:orgid:me"]);
    }

    #[test]
    fn admission_keeps_rejecting_older_snapshots() {
        let mut roster = Roster::for_self("8:orgid:me");
        roster.apply(&lobby_snapshot(
            9,
            json!({"8:orgid:me": participant("Me", 8, "active", false, 201)}),
        ));
        roster.apply(&delta(json!({"8:orgid:me": waiting("Me", 10)})));
        roster.apply(&delta(
            json!({"8:orgid:me": participant("Me", 12, "active", false, 201)}),
        ));
        assert!(!roster.apply(&lobby_snapshot(
            8,
            json!({"8:orgid:me": participant("Me", 8, "active", false, 201),
                   "8:orgid:bob": participant("Bob", 4, "active", false, 301)}),
        )));
        assert_eq!(mris(&roster), ["8:orgid:me"]);
    }

    #[test]
    fn readmission_keeps_the_floor_of_the_meeting_roster() {
        let mut roster = Roster::for_self("8:orgid:me");
        roster.apply(&lobby_snapshot(
            9,
            json!({"8:orgid:me": participant("Me", 8, "active", false, 201)}),
        ));
        roster.apply(&delta(json!({"8:orgid:me": waiting("Me", 10)})));
        roster.apply(&delta(json!({
            "8:orgid:me": participant("Me", 12, "active", false, 201),
            "8:orgid:gone": participant("Gone", 5, "active", false, 301),
        })));
        assert_eq!(mris(&roster), ["8:orgid:me"]);
    }

    #[test]
    fn a_lobby_roster_after_admission_is_out_of_date() {
        let mut roster = Roster::for_self("8:orgid:me");
        let lobby_view = lobby_snapshot(9, json!({"8:orgid:me": waiting("Me", 8)}));
        roster.apply(&lobby_view);
        assert!(!roster.outdated_lobby_view(&lobby_view));
        roster.apply(&delta(
            json!({"8:orgid:me": participant("Me", 12, "active", false, 201)}),
        ));
        assert!(
            roster
                .outdated_lobby_view(&lobby_snapshot(13, json!({"8:orgid:me": waiting("Me", 8)})))
        );
        assert!(!roster.outdated_lobby_view(&lobby_snapshot(
            14,
            json!({"8:orgid:me": waiting("Me", 14)})
        )));
    }

    #[test]
    fn a_versionless_lobby_roster_is_read_at_its_sequence() {
        let mut roster = Roster::for_self("8:orgid:me");
        roster.apply(&lobby_snapshot(9, json!({"8:orgid:me": waiting("Me", 8)})));
        roster.apply(&delta(
            json!({"8:orgid:me": participant("Me", 12, "active", false, 201)}),
        ));
        let versionless = |sequence| {
            let mut me = waiting("Me", 0);
            me.as_object_mut().unwrap().remove("version");
            lobby_snapshot(sequence, json!({"8:orgid:me": me}))
        };
        assert!(roster.outdated_lobby_view(&versionless(11)));
        assert!(!roster.outdated_lobby_view(&versionless(14)));
    }

    #[test]
    fn a_bot_kept_across_a_lobby_roster_still_takes_stop_commands() {
        let mut roster = Roster::for_self("8:orgid:me");
        roster.apply(&lobby_snapshot(
            9,
            json!({"8:orgid:me": participant("Me", 8, "active", false, 201),
                   "28:bot": recorder_bot(5, true)}),
        ));
        assert!(roster.caption_bot().is_some());
        roster.apply(&delta(json!({"8:orgid:me": waiting("Me", 10)})));
        roster.apply(&lobby_snapshot(
            11,
            json!({"8:orgid:me": waiting("Me", 10)}),
        ));
        // A lobby roster cannot see the bot, so it stays the target: hiding it
        // would drop a stop for a recorder that is still running.
        assert_eq!(mris(&roster), ["28:bot", "8:orgid:me"]);
        assert_eq!(
            roster.caption_bot().map(|bot| bot.mri.as_str()),
            Some("28:bot")
        );
    }

    #[test]
    fn a_guest_dropped_by_a_lobby_roster_keeps_their_order() {
        let mut roster = Roster::for_self("8:orgid:me");
        roster.apply(&lobby_snapshot(9, json!({"8:orgid:me": waiting("Me", 8)})));
        roster.apply(&delta(json!({"8:orgid:bob": waiting("Bob", 10)})));
        roster.apply(&lobby_snapshot(11, json!({"8:orgid:me": waiting("Me", 8)})));
        assert_eq!(mris(&roster), ["8:orgid:me"]);
        assert!(!roster.apply(&delta(
            json!({"8:orgid:bob": participant("Bob", 7, "active", false, 301)})
        )));
        assert_eq!(mris(&roster), ["8:orgid:me"]);
        assert!(roster.apply(&delta(
            json!({"8:orgid:bob": participant("Bob", 12, "active", false, 301)})
        )));
    }

    #[test]
    fn an_admitted_organizer_with_only_lobby_guests_listed_keeps_the_floor() {
        let mut roster = Roster::for_self("8:orgid:me");
        roster.apply(&lobby_snapshot(
            9,
            json!({
                "8:orgid:me": participant("Me", 8, "active", false, 201),
                "8:orgid:bob": waiting("Bob", 7),
            }),
        ));
        assert!(!roster.apply(&delta(
            json!({"8:orgid:gone": participant("Gone", 3, "active", false, 401)})
        )));
    }

    #[test]
    fn caption_speakers_resolve_by_mri_or_object_id() {
        let mut roster = Roster::default();
        roster.apply(&delta(
            json!({"8:orgid:abc-123": participant("Ana", 1, "active", false, 201)}),
        ));
        assert_eq!(roster.name_of("8:orgid:abc-123"), Some("Ana"));
        assert_eq!(roster.name_of("abc-123"), Some("Ana"));
        assert_eq!(roster.name_of("zzz"), None);
    }

    #[test]
    fn the_transfer_replacement_is_the_other_persons_call_leg() {
        let mut roster = Roster::default();
        let leg = |participant_id: &str, link: &str| {
            json!({
                "version": 1,
                "state": "active",
                "endpoints": {"ep": {"participantId": participant_id, "callLinks": {"replacement": link}, "call": {}}},
            })
        };
        roster.apply(&delta(json!({
            "8:orgid:me": leg("leg-me", "https://cc/me/replacement"),
            "28:bot": leg("leg-bot", "https://cc/bot/replacement"),
            "8:orgid:ana": leg("leg-ana", "https://cc/ana/replacement"),
        })));
        assert_eq!(
            roster.transfer_replacement("8:orgid:me"),
            Some(Replacement {
                link: "https://cc/ana/replacement".into(),
                participant_id: Some("leg-ana".into())
            })
        );
        assert_eq!(
            roster
                .transfer_replacement("8:orgid:ana")
                .map(|replacement| replacement.participant_id),
            Some(Some("leg-me".into()))
        );
        let mut without_links = Roster::default();
        without_links.apply(&delta(
            json!({"8:orgid:ana": participant("Ana", 1, "active", false, 10)}),
        ));
        assert_eq!(without_links.transfer_replacement("8:orgid:me"), None);
    }

    #[test]
    fn own_share_state_tracks_matching_endpoint_md_request_id_and_downgrades() {
        let mut roster = Roster::for_self("8:orgid:me");
        let self_with = |version: u64, streams: Value, other_streams: Option<Value>| {
            let mut endpoints = json!({
                "ep-pc": {
                    "participantId": "leg-pc",
                    "call": {"mediaStreams": streams},
                }
            });
            if let Some(other) = other_streams {
                endpoints["ep-phone"] = json!({
                    "participantId": "leg-phone",
                    "call": {"mediaStreams": other},
                });
            }
            delta(json!({
                "8:orgid:me": {
                    "version": version,
                    "state": ACTIVE,
                    "endpoints": endpoints,
                }
            }))
        };

        // Older mdRequestId=1 recvonly does not count as a downgrade of request 2.
        roster.apply(&self_with(
            1,
            json!([{"type": "applicationsharing-video", "direction": "recvonly", "mdRequestId": 1}]),
            Some(json!([{"type": "applicationsharing-video", "direction": "recvonly", "mdRequestId": 2}])),
        ));
        assert_eq!(
            roster.own_share_state("8:orgid:me", "ep-pc", "leg-pc", 2, false),
            OwnShareState::Absent
        );

        // Request 2 echoed as sendonly confirms our share (including string mdRequestId and xapplicationsharing-video).
        roster.apply(&self_with(
            2,
            json!([{"type": "xapplicationsharing-video", "direction": "sendonly", "mdRequestId": "2"}]),
            None,
        ));
        assert_eq!(
            roster.own_share_state("8:orgid:me", "ep-pc", "leg-pc", 2, false),
            OwnShareState::Sending
        );

        // Mixer downgrades our stream to recvonly while still echoing mdRequestId=2,
        // even if a stale stream with an older mdRequestId is still marked sendonly.
        roster.apply(&self_with(
            3,
            json!([
                {"type": "applicationsharing-video", "direction": "sendonly", "mdRequestId": 1},
                {"type": "applicationsharing-video", "direction": "recvonly", "mdRequestId": 2}
            ]),
            None,
        ));
        assert_eq!(
            roster.own_share_state("8:orgid:me", "ep-pc", "leg-pc", 2, false),
            OwnShareState::Downgraded
        );
        // Also matches by participant_id when endpoint key differs.
        assert_eq!(
            roster.own_share_state("8:orgid:me", "other-key", "leg-pc", 2, false),
            OwnShareState::Downgraded
        );

        // Server clears mdRequestId on downgrade: only treated as Downgraded once confirmed.
        roster.apply(&self_with(
            4,
            json!([{"type": "applicationsharing-video", "direction": "recvonly"}]),
            None,
        ));
        assert_eq!(
            roster.own_share_state("8:orgid:me", "ep-pc", "leg-pc", 2, false),
            OwnShareState::Absent
        );
        assert_eq!(
            roster.own_share_state("8:orgid:me", "ep-pc", "leg-pc", 2, true),
            OwnShareState::Downgraded
        );

        // On hold or reduced delta while on hold never reports Downgraded.
        roster.apply(&self_with(
            5,
            json!([
                {"type": "audio", "direction": "inactive"},
                {"type": "applicationsharing-video", "direction": "inactive", "mdRequestId": 2}
            ]),
            None,
        ));
        assert_eq!(
            roster.own_share_state("8:orgid:me", "ep-pc", "leg-pc", 2, true),
            OwnShareState::Absent
        );
        roster.apply(&delta(json!({
            "8:orgid:me": {"version": 6, "state": ACTIVE}
        })));
        assert_eq!(
            roster.own_share_state("8:orgid:me", "ep-pc", "leg-pc", 2, true),
            OwnShareState::Absent
        );
    }

    #[test]
    fn screen_share_recognizes_xapplicationsharing_video_companion_endpoints_and_reduced_deltas() {
        let mut roster = Roster::for_self("8:orgid:me");
        roster.apply(&delta(json!({
            "8:orgid:me": {
                "version": 1,
                "state": ACTIVE,
                "endpoints": {
                    "ep-pc": {"participantId": "leg-pc", "call": {"mediaStreams": [{
                        "type": "applicationsharing-video", "direction": "recvonly", "sourceId": 100
                    }]}},
                    "ep-phone": {"participantId": "leg-phone", "call": {"mediaStreams": [{
                        "type": "xapplicationsharing-video", "direction": "sendonly", "sourceId": 101
                    }]}}
                }
            },
            "8:orgid:ana": {
                "version": 1,
                "state": ACTIVE,
                "endpoints": {"ep-ana": {"call": {"mediaStreams": [{
                    "type": "xapplicationsharing-video",
                    "direction": "sendonly",
                    "sourceId": 412,
                }]}}}
            }
        })));
        assert_eq!(
            roster.screen_share("8:orgid:me"),
            Some(("8:orgid:ana".into(), 412))
        );
        let others = roster.other_screen_sharers("8:orgid:me", "ep-pc", "leg-pc");
        assert_eq!(others.len(), 2);
        assert!(others.contains(&ActivePresenter {
            mri: "8:orgid:me".into(),
            endpoint_id: "ep-phone".into(),
            source_id: Some(101),
        }));
        assert!(others.contains(&ActivePresenter {
            mri: "8:orgid:ana".into(),
            endpoint_id: "ep-ana".into(),
            source_id: Some(412),
        }));
        assert_eq!(
            roster.screen_share_for("8:orgid:me", "ep-pc", "leg-pc"),
            Some(("8:orgid:me".into(), 101))
        );
        assert_eq!(
            roster.screen_share_for("8:orgid:me", "ep-phone", "leg-phone"),
            Some(("8:orgid:ana".into(), 412))
        );

        // A reduced delta omitting `endpoints` preserves screen_source and screen_streams.
        roster.apply(&delta(json!({
            "8:orgid:ana": {"version": 2, "state": ACTIVE, "meetingRole": "presenter"}
        })));
        assert_eq!(
            roster.screen_share("8:orgid:me"),
            Some(("8:orgid:ana".into(), 412))
        );
        assert!(
            roster
                .other_screen_sharers("8:orgid:me", "ep-pc", "leg-pc")
                .contains(&ActivePresenter {
                    mri: "8:orgid:ana".into(),
                    endpoint_id: "ep-ana".into(),
                    source_id: Some(412),
                })
        );
    }

    #[test]
    fn a_name_changed_for_the_meeting_shows_until_it_is_taken_back() {
        let ana = |version: u64, bag: Value| {
            delta(json!({"8:orgid:ana": {
                "version": version,
                "state": ACTIVE,
                "details": {"displayName": "Ana", "propertyBag": bag},
                "endpoints": {"ep": {"call": {"mediaStreams": []}}},
            }}))
        };
        let named = |name: &str| {
            json!({"displayNameOverride": {
                "sequenceNumber": 4, "value": {"displayNameOverrideValue": name},
            }})
        };
        let mut roster = Roster::default();
        roster.apply(&ana(1, json!({})));
        assert_eq!(roster.entries()[0].renamed, None);
        assert_eq!(roster.name_sequence("8:orgid:ana"), 1);
        assert_eq!(roster.chosen_name("8:orgid:ana"), "");

        roster.apply(&ana(2, named("Annie")));
        let entry = &roster.entries()[0];
        assert_eq!(entry.renamed.as_deref(), Some("Annie"));
        assert_eq!(entry.display_name, "Ana");
        assert_eq!(roster.name_of("8:orgid:ana"), Some("Annie"));
        assert_eq!(roster.name_sequence("8:orgid:ana"), 4);
        assert_eq!(roster.chosen_name("8:orgid:ana"), "Annie");

        // A reduced update says nothing about the name.
        let endpoints = json!({"ep": {"call": {"mediaStreams": []}}});
        for update in [
            json!({"version": 3, "state": ACTIVE}),
            json!({"version": 4, "state": ACTIVE, "endpoints": endpoints}),
        ] {
            roster.apply(&delta(json!({ "8:orgid:ana": update })));
            assert_eq!(roster.entries()[0].renamed.as_deref(), Some("Annie"));
        }

        for (version, bag) in [(5, named("Ana")), (6, named("")), (7, json!({}))] {
            roster.apply(&ana(version, bag));
            assert_eq!(roster.entries()[0].renamed, None);
        }
    }
}
