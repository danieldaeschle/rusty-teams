//! The running call in plain words, for the `teams` command.

use app_base::ui_locale::tr;
use calling::camera::CameraDevice;
use calling::devices::DeviceLists;
use calling::{
    AcceptMode, CallCommand, CallState, DeviceChoice, HoldState, MeetingRole, MuteCommand,
    Reaction, RecordingKind, ShareKind, ShareSource, StopScope,
};
use gpui_kit::Context;

use super::background::BackgroundPick;
use super::features::TransferCandidate;
use super::model::TileState;
use super::recording_menu::RecordAction;
use crate::app_state::AppState;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareSummary {
    pub id: String,
    /// "screen" or "window".
    pub kind: &'static str,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareSnapshot {
    pub call_id: u64,
    pub title: String,
    pub can_share: bool,
    /// The system asks which screen or window, so the app has no list.
    pub portal: bool,
    /// Counts the lists the call has sent.
    pub listed: u64,
    pub sources: Vec<ShareSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShareTarget {
    Listed(ShareSource),
    Portal(ShareKind),
}

fn share_id(source: &ShareSource) -> String {
    format!("{}:{}", share_word(source.kind), source.id)
}

fn share_word(kind: ShareKind) -> &'static str {
    match kind {
        ShareKind::Screen => "screen",
        ShareKind::Window => "window",
        ShareKind::Camera => "camera",
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallParticipantSummary {
    pub id: String,
    pub user_id: Option<String>,
    pub name: String,
    /// "in_call", "in_lobby", or "invited".
    pub state: &'static str,
    pub role: Option<&'static str>,
    pub muted: bool,
    pub hand_raised: bool,
    pub spotlighted: bool,
    pub is_self: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallParticipantsSnapshot {
    pub call_id: u64,
    pub title: String,
    pub can_invite: bool,
    /// A call of two, which becomes a group call with the first person added.
    pub direct: bool,
    pub can_manage: bool,
    pub can_lower_hands: bool,
    pub can_admit: bool,
    pub can_change_roles: bool,
    pub participants: Vec<CallParticipantSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallTransferSnapshot {
    pub call_id: u64,
    pub title: String,
    pub can_transfer: bool,
    pub candidates: Vec<TransferCandidate>,
}

/// How answering a ring from a card went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RingAnswer {
    /// Answered, or queued behind holding the running call.
    Answered,
    /// It no longer rings.
    Gone,
    /// It still rings, but cannot be answered now.
    CannotNow,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RingingSnapshot {
    pub ring_id: u64,
    pub title: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallReactSnapshot {
    pub call_id: u64,
    pub title: String,
    pub can_react: bool,
}

/// What the user can turn on and off for themselves in a call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CallSwitch {
    pub on: bool,
    pub can_turn_on: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RecordSwitches {
    pub recording: bool,
    pub audio_only: bool,
    pub transcribing: bool,
    pub pending: bool,
    pub can_start_video: bool,
    pub can_start_audio: bool,
    pub can_start_transcript: bool,
    pub can_stop: bool,
    pub can_stop_transcription: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LockSwitch {
    pub on: bool,
    pub can_change: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallSwitches {
    pub call_id: u64,
    pub title: String,
    pub mic: CallSwitch,
    pub camera: CallSwitch,
    pub camera_starting: bool,
    pub hand: CallSwitch,
    pub captions: CallSwitch,
    /// On when the user holds the call, not when the other side does.
    pub hold: CallSwitch,
    pub record: RecordSwitches,
    pub locked: LockSwitch,
    pub can_end_meeting: bool,
}

/// What a card turns on. `hold` is false to go on with a held call.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TurnOn {
    pub mic: bool,
    pub camera: bool,
    pub hand: bool,
    pub hold: Option<bool>,
    pub record: Option<RecordAction>,
    pub locked: Option<bool>,
    pub background: Option<BackgroundPick>,
}

/// What nobody else notices, or what makes the user less visible.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct QuietChange {
    pub mute: bool,
    pub camera_off: bool,
    pub lower_hand: bool,
    pub captions: Option<bool>,
    pub background: Option<BackgroundPick>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceSummary {
    pub id: String,
    /// "microphone", "speaker", or "camera".
    pub kind: &'static str,
    pub name: String,
    pub default: bool,
    pub selected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallSummary {
    pub title: String,
    /// ringing, connecting, connected or reconnecting.
    pub state: &'static str,
    pub conversation_id: Option<String>,
    pub incoming: bool,
    pub muted: bool,
    pub camera_on: bool,
    pub sharing: bool,
    pub on_hold: bool,
    pub recording: bool,
    pub hand_raised: bool,
    pub captions: bool,
}

fn role_word(role: MeetingRole) -> &'static str {
    match role {
        MeetingRole::Organizer => "organizer",
        MeetingRole::Presenter => "presenter",
        MeetingRole::Attendee => "attendee",
    }
}

impl AppState {
    pub fn call_summary(&self) -> Option<CallSummary> {
        let call = self.call.as_ref()?;
        let model = &call.model;
        let state = match model.state {
            CallState::Idle | CallState::Connecting => "connecting",
            CallState::Connected { .. } => "connected",
            CallState::Reconnecting { .. } => "reconnecting",
            CallState::Ended { .. } => return None,
        };
        Some(CallSummary {
            title: model.title.clone(),
            state,
            conversation_id: call.conversation_id.clone(),
            incoming: model.incoming,
            muted: model.muted,
            camera_on: model.camera_on,
            sharing: model.local_share_source.is_some(),
            on_hold: model.hold != HoldState::Active,
            recording: model.recording,
            hand_raised: model.own_hand.is_some(),
            captions: model.captions_on(),
        })
    }

    pub fn active_call_id(&self) -> Option<u64> {
        let call = self.call.as_ref()?;
        (!matches!(call.model.state, CallState::Ended { .. })).then_some(call.id)
    }

    pub fn share_snapshot(&self) -> Option<ShareSnapshot> {
        self.active_call_id()?;
        let call = self.call.as_ref()?;
        let model = &call.model;
        let portal = model.uses_portal_picker();
        let sources = if portal {
            let portal = |kind, label| ShareSummary {
                id: share_word(kind).to_owned(),
                kind: share_word(kind),
                title: tr(label),
            };
            vec![
                portal(ShareKind::Screen, "calls.chrome.share_entire_screen"),
                portal(ShareKind::Window, "calls.chrome.share_window"),
            ]
        } else {
            let listed = model.share_sources.iter().map(|source| ShareSummary {
                id: share_id(source),
                kind: share_word(source.kind),
                title: source.label(),
            });
            listed.collect()
        };
        Some(ShareSnapshot {
            call_id: call.id,
            title: model.title.clone(),
            can_share: self.can_share_now(),
            portal,
            listed: model.share_lists,
            sources,
        })
    }

    fn can_share_now(&self) -> bool {
        self.call.as_ref().is_some_and(|call| {
            call.model.is_live() && !call.model.lobby && call.model.hold == HoldState::Active
        })
    }

    /// What a card asked to share, None when it cannot be shared now or the id is of another
    /// window: the system gives the number of a closed one away again.
    pub fn share_target(&self, id: &str, title: &str) -> Option<ShareTarget> {
        if !self.can_share_now() {
            return None;
        }
        let model = &self.call.as_ref()?.model;
        if model.uses_portal_picker() {
            return [ShareKind::Screen, ShareKind::Window]
                .into_iter()
                .find(|kind| share_word(*kind) == id)
                .map(ShareTarget::Portal);
        }
        (model.share_sources.iter())
            .find(|source| share_id(source) == id && source.label() == title)
            .cloned()
            .map(ShareTarget::Listed)
    }

    pub fn call_participants_snapshot(&self) -> Option<CallParticipantsSnapshot> {
        let call = self.call.as_ref()?;
        if matches!(call.model.state, CallState::Ended { .. }) {
            return None;
        }
        let model = &call.model;
        // The model keeps the own entry apart from the tiles of the others.
        let own = CallParticipantSummary {
            id: model.own_mri.clone().unwrap_or_default(),
            user_id: self.directory.me.as_ref().map(|me| me.user_id.clone()),
            name: (model.own_renamed.clone())
                .or_else(|| Some(self.directory.me.as_ref()?.display_name.clone()))
                .unwrap_or_default(),
            state: if model.lobby { "in_lobby" } else { "in_call" },
            role: model.own_role.map(role_word),
            muted: model.muted,
            hand_raised: model.own_hand.is_some(),
            spotlighted: model.own_spotlight.is_some(),
            is_self: true,
        };
        let others = model
            .tiles
            .iter()
            .filter(|tile| {
                tile.state != TileState::Left && Some(&tile.mri) != model.own_mri.as_ref()
            })
            .map(|tile| CallParticipantSummary {
                id: tile.mri.clone(),
                user_id: tile.user_id.clone(),
                name: tile.name.clone(),
                state: match tile.state {
                    TileState::Present => "in_call",
                    TileState::InLobby => "in_lobby",
                    TileState::Invited => "invited",
                    TileState::Left => "left",
                },
                role: tile.role.map(role_word),
                muted: tile.muted,
                hand_raised: tile.hand.is_some(),
                spotlighted: tile.spotlight.is_some(),
                is_self: false,
            });
        let participants = std::iter::once(own).chain(others).collect();
        Some(CallParticipantsSnapshot {
            call_id: call.id,
            title: model.title.clone(),
            can_invite: self.can_invite_to(model),
            direct: call.model.kind == super::model::CallKind::Direct,
            can_manage: model.can_manage(),
            can_lower_hands: model.can_lower_hands(),
            can_admit: model.can_admit(),
            can_change_roles: model.organizes_meeting(),
            participants,
        })
    }

    pub fn call_transfer_snapshot(&self) -> Option<CallTransferSnapshot> {
        let call = self.call.as_ref()?;
        if matches!(call.model.state, CallState::Ended { .. }) {
            return None;
        }
        Some(CallTransferSnapshot {
            call_id: call.id,
            title: call.model.title.clone(),
            can_transfer: self.can_transfer_call(),
            candidates: self.transfer_candidates(),
        })
    }

    pub fn transfer_call_by_mri(
        &mut self,
        call_id: u64,
        mri: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let reachable = (self.call.as_ref())
            .is_some_and(|call| call.id == call_id && !call.commands.is_closed());
        if !reachable || !self.can_transfer_call() {
            return false;
        }
        let Some(target) = self
            .transfer_candidates()
            .into_iter()
            .find(|candidate| candidate.mri == mri)
        else {
            return false;
        };
        self.transfer_call_blind(target, cx);
        true
    }

    pub fn call_react_snapshot(&self) -> Option<CallReactSnapshot> {
        let call = self.call.as_ref()?;
        if matches!(call.model.state, CallState::Ended { .. }) {
            return None;
        }
        Some(CallReactSnapshot {
            call_id: call.id,
            title: call.model.title.clone(),
            can_react: call.model.can_react() && call.model.has_reaction_controls(),
        })
    }

    pub fn send_call_reaction_for_call(
        &mut self,
        call_id: u64,
        reaction: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(call) = self.call.as_ref() else {
            return false;
        };
        if call.id != call_id
            || call.commands.is_closed()
            || !call.model.can_react()
            || !call.model.has_reaction_controls()
        {
            return false;
        }
        let Some(reaction) = Reaction::from_name(reaction) else {
            return false;
        };
        self.send_call_reaction(reaction, cx);
        true
    }

    pub fn call_switches(&self) -> Option<CallSwitches> {
        self.active_call_id()?;
        let call = self.call.as_ref()?;
        let model = &call.model;
        let talking = model.is_live() && model.hold == HoldState::Active;
        // Before the consent to a recording the call refuses both.
        let may_send = talking && !model.consent_required;
        Some(CallSwitches {
            call_id: call.id,
            title: model.title.clone(),
            mic: CallSwitch {
                on: !model.muted,
                can_turn_on: may_send && model.can_unmute(),
            },
            camera: CallSwitch {
                on: model.camera_on,
                can_turn_on: may_send && model.can_use_camera(),
            },
            camera_starting: self.live_camera_starting(),
            hand: CallSwitch {
                on: model.own_hand.is_some(),
                can_turn_on: model.can_react() && model.has_reaction_controls(),
            },
            captions: CallSwitch {
                on: model.captions_on(),
                can_turn_on: model.captions_allowed(),
            },
            hold: CallSwitch {
                on: model.hold == HoldState::Local,
                can_turn_on: talking && model.can_hold(),
            },
            record: RecordSwitches {
                recording: model.recording,
                audio_only: model.recording_audio_only,
                transcribing: model.transcribing,
                pending: model.record_pending,
                can_start_video: model.action_allowed(RecordAction::Start(RecordingKind::Video)),
                can_start_audio: model
                    .action_allowed(RecordAction::Start(RecordingKind::AudioOnly)),
                can_start_transcript: model
                    .action_allowed(RecordAction::Start(RecordingKind::TranscriptOnly)),
                can_stop: model.action_allowed(RecordAction::Stop(StopScope::Both)),
                can_stop_transcription: model
                    .action_allowed(RecordAction::Stop(StopScope::TranscriptionOnly)),
            },
            locked: LockSwitch {
                on: model.capability.locked,
                can_change: model.organizes_meeting() && model.is_live() && !model.lobby,
            },
            can_end_meeting: model.can_end_meeting && model.is_live() && !model.lobby,
        })
    }

    pub fn end_meeting_for_call(&mut self, call_id: u64, cx: &mut Context<Self>) -> bool {
        let allowed = self.call.as_ref().is_some_and(|call| {
            call.id == call_id
                && !call.commands.is_closed()
                && call.model.can_end_meeting
                && call.model.is_live()
                && !call.model.lobby
        });
        if !allowed {
            return false;
        }
        self.end_meeting_for_all(cx);
        true
    }

    /// Does all of it or, when the call is another one or cannot do a part of it now, nothing.
    pub fn turn_on_in_call(&mut self, call_id: u64, asked: TurnOn, cx: &mut Context<Self>) -> bool {
        let reachable = (self.call.as_ref()).is_some_and(|call| !call.commands.is_closed());
        let Some(now) = self
            .call_switches()
            .filter(|now| reachable && now.call_id == call_id)
        else {
            return false;
        };
        let wanted = [
            (asked.mic, now.mic),
            (asked.camera, now.camera),
            (asked.hand, now.hand),
            (asked.hold == Some(true), now.hold),
        ];
        if (wanted.iter()).any(|(asked, switch)| *asked && !switch.on && !switch.can_turn_on) {
            return false;
        }
        // A call that is being joined keeps this one on hold.
        if asked.hold == Some(false) && now.hold.on && self.call_switch_in_flight() {
            return false;
        }
        if let Some(action) = asked.record {
            let allowed = match action {
                RecordAction::Start(RecordingKind::Video) => now.record.can_start_video,
                RecordAction::Start(RecordingKind::AudioOnly) => now.record.can_start_audio,
                RecordAction::Start(RecordingKind::TranscriptOnly) => {
                    now.record.can_start_transcript
                }
                RecordAction::Stop(StopScope::TranscriptionOnly) => {
                    !now.record.pending && now.record.can_stop_transcription
                }
                RecordAction::Stop(_) => !now.record.pending && now.record.can_stop,
            };
            // Somebody may have started another kind of recording since the command asked.
            let other_kind = match action {
                RecordAction::Start(RecordingKind::Video) => now.record.audio_only,
                RecordAction::Start(RecordingKind::AudioOnly) => !now.record.audio_only,
                RecordAction::Start(RecordingKind::TranscriptOnly) => true,
                RecordAction::Stop(_) => false,
            };
            if !allowed || now.record.recording && other_kind {
                return false;
            }
        }
        if asked.locked.is_some() && !now.locked.can_change {
            return false;
        }
        if let Some(BackgroundPick::Custom(path)) = &asked.background
            && !path.is_file()
        {
            return false;
        }
        // Apply background before turning the camera on so unblurred frames are not sent.
        if let Some(background) = asked.background {
            self.set_call_background(background, cx);
        }
        if asked.mic && !now.mic.on {
            self.send_call_command(CallCommand::Mute(MuteCommand::Unmute));
        }
        if asked.camera && !now.camera.on {
            self.send_call_command(CallCommand::SetCamera(true));
        }
        if asked.hand && !now.hand.on {
            self.toggle_call_hand(cx);
        }
        if asked.hold.is_some_and(|hold| hold != now.hold.on) {
            self.toggle_call_hold(cx);
        }
        if let Some(action) = asked.record {
            let already = match action {
                RecordAction::Start(RecordingKind::Video) => {
                    now.record.recording && !now.record.audio_only
                }
                RecordAction::Start(RecordingKind::AudioOnly) => {
                    now.record.recording && now.record.audio_only
                }
                RecordAction::Start(RecordingKind::TranscriptOnly) => now.record.transcribing,
                RecordAction::Stop(_) => !now.record.recording && !now.record.transcribing,
            };
            if !already {
                self.run_call_record_action(action, cx);
            }
        }
        if let Some(locked) = asked.locked.filter(|locked| *locked != now.locked.on) {
            self.set_call_lock(locked, cx);
        }
        cx.notify();
        true
    }

    pub fn devices_snapshot(
        &self,
        audio: DeviceLists,
        cameras: Vec<CameraDevice>,
    ) -> Vec<DeviceSummary> {
        let input = calling::devices::in_use(&audio.inputs, &self.call_input);
        let output = calling::devices::in_use(&audio.outputs, &self.call_output);
        let camera_in_use = calling::camera::listed_choice(&cameras, &self.call_camera);
        let mut items = Vec::new();
        for entry in audio.input_entries() {
            let selected = entry.choice == input;
            let (id, default) = match entry.choice {
                DeviceChoice::SystemDefault => ("default".to_owned(), true),
                DeviceChoice::Device(key) => (key, false),
            };
            items.push(DeviceSummary {
                id,
                kind: "microphone",
                name: entry.label,
                default,
                selected,
            });
        }
        for entry in audio.output_entries() {
            let selected = entry.choice == output;
            let (id, default) = match entry.choice {
                DeviceChoice::SystemDefault => ("default".to_owned(), true),
                DeviceChoice::Device(key) => (key, false),
            };
            items.push(DeviceSummary {
                id,
                kind: "speaker",
                name: entry.label,
                default,
                selected,
            });
        }
        items.push(DeviceSummary {
            id: "default".to_owned(),
            kind: "camera",
            name: calling::devices::DEFAULT_DEVICE_LABEL.to_owned(),
            default: true,
            selected: camera_in_use == DeviceChoice::SystemDefault,
        });
        for camera in cameras {
            let selected = camera_in_use == DeviceChoice::Device(camera.key.clone());
            items.push(DeviceSummary {
                id: camera.key,
                kind: "camera",
                name: camera.name,
                default: false,
                selected,
            });
        }
        items
    }

    /// The call that rings, None without one.
    pub fn ringing_summary(&self) -> Option<CallSummary> {
        let entry = self.rings.get(self.rings.first_ringing_id()?)?;
        let (conversation_id, model) = self.incoming_call_model(entry);
        Some(CallSummary {
            title: model.title,
            state: "ringing",
            conversation_id,
            incoming: true,
            muted: false,
            camera_on: false,
            sharing: false,
            on_hold: false,
            recording: false,
            hand_raised: false,
            captions: false,
        })
    }

    /// The call that rings first, as a card names it.
    pub fn ringing_snapshot(&self) -> Option<RingingSnapshot> {
        let ring_id = self.rings.first_ringing_id()?;
        let title = self.ringing_summary()?.title;
        Some(RingingSnapshot { ring_id, title })
    }

    pub fn ringing_call_id(&self) -> Option<u64> {
        self.rings.first_ringing_id()
    }

    /// Answers that ring, and only that one. When the running call cannot make room
    /// for it, the ring keeps ringing.
    pub fn accept_ringing_call_by_id(
        &mut self,
        ring_id: u64,
        video: bool,
        cx: &mut Context<Self>,
    ) -> RingAnswer {
        let ringing = (self.rings.get(ring_id)).is_some_and(|entry| entry.state.is_ringing());
        if !ringing {
            return RingAnswer::Gone;
        }
        // A second card for a ring whose answer is already queued: that answer stands,
        // and asking again would only refuse it. Another switch blocks this one.
        match &self.meeting_switch {
            Some(super::meeting_switch::MeetingSwitch::Incoming(pending))
                if pending.ring_id == ring_id =>
            {
                return RingAnswer::Answered;
            }
            Some(_) => return RingAnswer::CannotNow,
            None => {}
        }
        let mode = if video {
            AcceptMode::Video
        } else {
            AcceptMode::Audio
        };
        self.accept_ring(ring_id, mode, cx);
        // Answered at once, or queued behind holding the running call. Anything else
        // (no room, calls unavailable, another switch) leaves the ring ringing; a switch
        // for something else must not count as this answer.
        let queued = matches!(
            &self.meeting_switch,
            Some(super::meeting_switch::MeetingSwitch::Incoming(pending))
                if pending.ring_id == ring_id
        );
        if self.rings.get(ring_id).is_none() || queued {
            RingAnswer::Answered
        } else {
            RingAnswer::CannotNow
        }
    }

    /// Calls the chat with the microphone and the camera off, unless `video` asks for the
    /// camera. False when no call started; a notice says why.
    pub fn call_chat_quietly(
        &mut self,
        conversation_id: &str,
        video: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if video {
            self.start_chat_video_call(conversation_id, cx);
        } else {
            self.start_chat_call(conversation_id, cx);
        }
        let started = self
            .call
            .as_ref()
            .is_some_and(|call| call.conversation_id.as_deref() == Some(conversation_id));
        if started {
            let mute = QuietChange {
                mute: true,
                ..QuietChange::default()
            };
            self.quiet_call(mute, cx);
        }
        started
    }

    /// Also while the camera starts.
    pub fn is_own_camera_seen(&self) -> bool {
        self.live_camera_starting() || self.call_summary().is_some_and(|call| call.camera_on)
    }

    /// Never turns anything on that others notice. The summary already shows what was asked for: the call itself
    /// follows a moment later.
    pub fn quiet_call(
        &mut self,
        asked: QuietChange,
        cx: &mut Context<Self>,
    ) -> Option<CallSummary> {
        let mut summary = self.call_summary()?;
        // The model shows the microphone and the camera only once they are on. Off must also stop
        // one that is starting, or a microphone that waits for the consent to a recording.
        if asked.mute {
            self.send_call_command(CallCommand::Mute(MuteCommand::Mute));
            summary.muted = true;
        }
        if asked.camera_off && (summary.camera_on || self.live_camera_starting()) {
            self.send_call_command(CallCommand::SetCamera(false));
            summary.camera_on = false;
        }
        if asked.lower_hand && summary.hand_raised {
            self.toggle_call_hand(cx);
            summary.hand_raised = false;
        }
        if let Some(captions) = asked.captions.filter(|on| *on != summary.captions) {
            self.toggle_call_captions(cx);
            summary.captions = captions;
        }
        if let Some(background) = asked.background {
            self.set_call_background(background, cx);
        }
        cx.notify();
        Some(summary)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use calling::{CallUpdate, SharePicker, call_channel};
    use gpui_kit::{AppContext as _, TestAppContext};

    use super::*;
    use crate::app_state::Mode;
    use crate::call::{ActiveCall, CallModel};

    #[gpui_kit::test]
    fn a_share_from_a_command_needs_the_same_window_and_keeps_the_saved_sound(
        cx: &mut TestAppContext,
    ) {
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        let (handle, mut control) = call_channel();
        let mut model = CallModel::meeting("Standup", false);
        model.apply(CallUpdate::SharePicker(SharePicker::List));
        model.apply(CallUpdate::State(CallState::Connected {
            since: std::time::Instant::now(),
        }));
        let source = ShareSource {
            id: 77,
            kind: ShareKind::Window,
            title: "Editor".to_owned(),
            camera: None,
        };
        app.update(cx, |state, cx| {
            state.call = Some(ActiveCall::new(
                10,
                model,
                handle.commands,
                None,
                handle.video,
            ));
            let before = state.share_snapshot().unwrap().listed;
            state.apply_call_update(10, CallUpdate::ShareSources(vec![source.clone()]), cx);
            let snapshot = state.share_snapshot().unwrap();
            assert_ne!(snapshot.listed, before);
            assert_eq!(snapshot.sources[0].id, "window:77");

            assert_eq!(state.share_target("screen:77", "Editor"), None);
            assert_eq!(state.share_target("window:77", "Bank"), None);
            state.call.as_mut().unwrap().model.hold = HoldState::Local;
            assert_eq!(state.share_target("window:77", "Editor"), None);
            state.call.as_mut().unwrap().model.hold = HoldState::Active;

            let target = state.share_target("window:77", "Editor").unwrap();
            state.start_share_once(target, true, cx);
            assert!(!state.call_share_sound, "not before the share runs");
            state.apply_call_update(10, CallUpdate::LocalShare(Some(source.clone())), cx);
            assert!(state.call_share_sound);
            state.apply_call_update(10, CallUpdate::LocalShare(None), cx);
            assert!(!state.call_share_sound);
            state.start_call_share(source.clone(), cx);
            state.start_call_share(source.clone(), cx);
        });
        let start = || CallCommand::StartShare(source.clone());
        let expected = [
            CallCommand::SetShareSound(true),
            start(),
            CallCommand::SetShareSound(false),
            start(),
            start(),
        ];
        for command in expected {
            assert_eq!(control.try_recv_command(), Some(command));
        }
    }

    #[gpui_kit::test]
    fn where_the_system_asks_the_command_names_only_the_kind(cx: &mut TestAppContext) {
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        let (handle, _control) = call_channel();
        let mut model = CallModel::meeting("Standup", false);
        model.apply(CallUpdate::SharePicker(SharePicker::Portal));
        model.apply(CallUpdate::State(CallState::Connected {
            since: std::time::Instant::now(),
        }));
        app.update(cx, |state, _| {
            state.call = Some(ActiveCall::new(
                10,
                model,
                handle.commands,
                None,
                handle.video,
            ));
            let ids: Vec<String> = (state.share_snapshot().unwrap().sources.into_iter())
                .map(|source| source.id)
                .collect();
            assert_eq!(ids, ["screen", "window"]);
            assert_eq!(
                state.share_target("window", ""),
                Some(ShareTarget::Portal(ShareKind::Window))
            );
        });
    }

    #[gpui_kit::test]
    fn a_reaction_needs_a_call_that_is_past_the_lobby(cx: &mut TestAppContext) {
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        let (handle, control) = call_channel();
        app.update(cx, |state, cx| {
            state.call = Some(ActiveCall::new(
                10,
                CallModel::meeting("Standup", true),
                handle.commands,
                None,
                handle.video,
            ));
            let mut may_react = |state: &mut AppState, update| {
                state.call.as_mut().unwrap().model.apply(update);
                let may = state.call_react_snapshot().unwrap().can_react;
                assert_eq!(state.send_call_reaction_for_call(10, "like", cx), may);
                may
            };
            assert!(!may_react(state, CallUpdate::State(CallState::Connecting)));
            let since = std::time::Instant::now();
            let connected = CallUpdate::State(CallState::Connected { since });
            assert!(may_react(state, connected));
            assert!(!may_react(state, CallUpdate::Lobby(true)));
            assert!(may_react(state, CallUpdate::Lobby(false)));
            drop(control);
            let sent = state.send_call_reaction_for_call(10, "like", cx);
            assert!(!sent, "the call is over, only its last update is missing");
        });
    }

    #[gpui_kit::test]
    fn a_card_turns_on_everything_it_names_or_nothing(cx: &mut TestAppContext) {
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        let (handle, mut control) = call_channel();
        let since = std::time::Instant::now();
        let mut model = CallModel::meeting("Standup", false);
        model.apply(CallUpdate::State(CallState::Connected { since }));
        model.apply(CallUpdate::Muted(true));
        app.update(cx, |state, cx| {
            let (commands, video) = (handle.commands, handle.video);
            state.call = Some(ActiveCall::new(10, model, commands, None, video));
            let mic_and_hand = TurnOn {
                mic: true,
                hand: true,
                ..TurnOn::default()
            };
            assert!(
                !state.turn_on_in_call(9, mic_and_hand.clone(), cx),
                "another call"
            );
            // A meeting cannot be held, and there is no camera.
            for asked in [
                TurnOn {
                    hold: Some(true),
                    ..TurnOn::default()
                },
                TurnOn {
                    camera: true,
                    ..mic_and_hand.clone()
                },
            ] {
                assert!(!state.turn_on_in_call(10, asked, cx));
            }
            assert!(control.try_recv_command().is_none());

            assert!(state.turn_on_in_call(10, mic_and_hand, cx));
            assert_eq!(
                control.try_recv_command(),
                Some(CallCommand::Mute(MuteCommand::Unmute))
            );
            let raised = control.try_recv_command();
            assert!(matches!(raised, Some(CallCommand::RaiseHand(_))));

            // It is up already, so a second card must not lower it.
            let hand = TurnOn {
                hand: true,
                ..TurnOn::default()
            };
            assert!(state.turn_on_in_call(10, hand, cx));
            assert!(control.try_recv_command().is_none());

            let lower = QuietChange {
                lower_hand: true,
                ..QuietChange::default()
            };
            assert!(!state.quiet_call(lower.clone(), cx).unwrap().hand_raised);
            assert_eq!(control.try_recv_command(), Some(CallCommand::LowerOwnHand));
            state.quiet_call(lower, cx);
            assert!(control.try_recv_command().is_none(), "it is down already");
        });
    }

    #[gpui_kit::test]
    fn off_also_stops_what_is_only_starting(cx: &mut TestAppContext) {
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        let (handle, mut control) = call_channel();
        let since = std::time::Instant::now();
        let mut model = CallModel::meeting("Standup", false);
        model.apply(CallUpdate::State(CallState::Connected { since }));
        model.apply(CallUpdate::Muted(true));
        app.update(cx, |state, cx| {
            let (commands, video) = (handle.commands, handle.video);
            state.call = Some(ActiveCall::new(10, model, commands, None, video));
            assert!(!state.is_own_camera_seen());
            state.send_call_command(CallCommand::SetCamera(true));
            assert!(state.is_own_camera_seen());
            control.try_recv_command();
            let off = QuietChange {
                mute: true,
                camera_off: true,
                ..QuietChange::default()
            };
            state.quiet_call(off, cx);
            assert_eq!(
                control.try_recv_command(),
                Some(CallCommand::Mute(MuteCommand::Mute))
            );
            assert_eq!(
                control.try_recv_command(),
                Some(CallCommand::SetCamera(false))
            );

            let mic = TurnOn {
                mic: true,
                ..TurnOn::default()
            };
            let model = &mut state.call.as_mut().unwrap().model;
            model.apply(CallUpdate::ConsentRequired(true));
            assert!(!state.turn_on_in_call(10, mic.clone(), cx), "consent first");
            let model = &mut state.call.as_mut().unwrap().model;
            model.apply(CallUpdate::ConsentRequired(false));
            assert!(state.turn_on_in_call(10, mic, cx));
        });
    }

    #[gpui_kit::test]
    fn the_command_holds_a_call_of_two_and_goes_on_with_it(cx: &mut TestAppContext) {
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        let (handle, mut control) = call_channel();
        let since = std::time::Instant::now();
        let mut model = CallModel::people("Ada", &[("8:orgid:ada".into(), "Ada".into())]);
        model.apply(CallUpdate::State(CallState::Connected { since }));
        model.apply(CallUpdate::Muted(true));
        app.update(cx, |state, cx| {
            let (commands, video) = (handle.commands, handle.video);
            state.call = Some(ActiveCall::new(10, model, commands, None, video));
            let hold = |on| TurnOn {
                hold: Some(on),
                ..TurnOn::default()
            };
            assert!(state.turn_on_in_call(10, hold(false), cx));
            assert!(control.try_recv_command().is_none(), "nobody holds it");
            assert!(state.turn_on_in_call(10, hold(true), cx));
            assert_eq!(control.try_recv_command(), Some(CallCommand::Hold(true)));

            let model = &mut state.call.as_mut().unwrap().model;
            model.apply(CallUpdate::Hold(HoldState::Local));
            assert!(!state.call_switches().unwrap().mic.can_turn_on);
            assert!(state.turn_on_in_call(10, hold(false), cx));
            assert_eq!(control.try_recv_command(), Some(CallCommand::Hold(false)));

            let model = &mut state.call.as_mut().unwrap().model;
            model.apply(CallUpdate::Hold(HoldState::Remote));
            assert!(!state.turn_on_in_call(10, hold(true), cx));
            assert!(control.try_recv_command().is_none());
        });
    }

    #[gpui_kit::test]
    fn a_card_answers_only_the_ring_it_names(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        app.update(cx, |state, cx| {
            assert!(state.ringing_snapshot().is_none());
            assert_eq!(
                state.accept_ringing_call_by_id(5, false, cx),
                RingAnswer::Gone
            );
            let ring = calling::IncomingRing {
                ring_id: 5,
                ..crate::call::demo::demo_ring()
            };
            state.push_ring(ring, true, cx);
            let snapshot = state.ringing_snapshot().unwrap();
            assert_eq!(snapshot.ring_id, 5);
            assert!(!snapshot.title.is_empty());
            assert_eq!(
                state.accept_ringing_call_by_id(6, false, cx),
                RingAnswer::Gone,
                "another ring"
            );
            assert!(state.rings.get(5).is_some(), "still ringing");
            assert_eq!(
                state.accept_ringing_call_by_id(5, false, cx),
                RingAnswer::Answered
            );
            assert!(state.rings.get(5).is_none());
            assert_eq!(
                state.accept_ringing_call_by_id(5, false, cx),
                RingAnswer::Gone,
                "answered already"
            );
        });
    }

    #[gpui_kit::test]
    fn an_unplugged_device_leaves_the_default_selected(cx: &mut TestAppContext) {
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        app.update(cx, |state, _| {
            let gone = DeviceChoice::Device("gone".to_owned());
            state.call_input = gone.clone();
            state.call_output = gone.clone();
            state.call_camera = gone;
            let camera = CameraDevice {
                key: "cam".to_owned(),
                name: "Desk camera".to_owned(),
                dshow_alias: Some("old-cam".to_owned()),
            };
            let desk = calling::AudioDevice {
                index: 0,
                guid: "desk".to_owned(),
                name: "Desk".to_owned(),
            };
            let audio = DeviceLists {
                inputs: vec![desk.clone()],
                outputs: vec![desk],
            };
            let devices = state.devices_snapshot(audio.clone(), vec![camera.clone()]);
            let selected: Vec<_> = (devices.iter().filter(|device| device.selected))
                .map(|device| (device.kind, device.id.as_str()))
                .collect();
            let kinds = ["microphone", "speaker", "camera"];
            assert_eq!(selected, kinds.map(|kind| (kind, "default")));

            state.call_camera = DeviceChoice::Device("old-cam".to_owned());
            let devices = state.devices_snapshot(audio, vec![camera]);
            let camera = devices.iter().find(|device| device.id == "cam").unwrap();
            assert!(camera.selected, "saved under its earlier key");
        });
    }

    #[gpui_kit::test]
    fn turn_on_in_call_validates_record_locked_and_background(cx: &mut TestAppContext) {
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        let (handle, mut control) = call_channel();
        let since = std::time::Instant::now();
        let mut model = CallModel::meeting("Standup", false);
        model.apply(CallUpdate::State(CallState::Connected { since }));
        model.apply(CallUpdate::Capability(calling::MeetingCapability {
            allow_cloud_recording: Some(true),
            allow_transcription: Some(true),
            recorder_option: calling::RecorderOption::OrganizersAndPresenters,
            ..Default::default()
        }));
        app.update(cx, |state, cx| {
            let (commands, video) = (handle.commands, handle.video);
            state.call = Some(ActiveCall::new(10, model, commands, None, video));

            // Non-organizer cannot lock the meeting; card becomes stale.
            let lock = TurnOn {
                locked: Some(true),
                ..TurnOn::default()
            };
            assert!(!state.turn_on_in_call(10, lock.clone(), cx));
            assert!(control.try_recv_command().is_none());

            // Organizer can lock, start recording, and change background.
            state.call.as_mut().unwrap().model.organizer = true;
            assert!(state.turn_on_in_call(10, lock, cx));
            assert_eq!(control.try_recv_command(), Some(CallCommand::SetLock(true)));

            let rec = TurnOn {
                record: Some(RecordAction::Start(RecordingKind::Video)),
                background: Some(BackgroundPick::Blur),
                ..TurnOn::default()
            };
            assert!(state.turn_on_in_call(10, rec, cx));
            assert_eq!(
                control.try_recv_command(),
                Some(CallCommand::SetBackground(calling::BackgroundChoice::Blur))
            );
            assert!(matches!(
                control.try_recv_command(),
                Some(CallCommand::StartRecording {
                    kind: RecordingKind::Video,
                    ..
                })
            ));

            // Somebody started an audio recording before the card was accepted.
            let model = &mut state.call.as_mut().unwrap().model;
            (model.recording, model.recording_audio_only) = (true, true);
            for kind in [RecordingKind::Video, RecordingKind::TranscriptOnly] {
                let other = TurnOn {
                    mic: true,
                    record: Some(RecordAction::Start(kind)),
                    ..TurnOn::default()
                };
                assert!(!state.turn_on_in_call(10, other, cx));
                assert!(control.try_recv_command().is_none());
            }
        });
    }

    #[gpui_kit::test]
    fn end_meeting_for_call_requires_matching_call_and_permission(cx: &mut TestAppContext) {
        let store = Arc::new(store::Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        let (handle, mut control) = call_channel();
        let since = std::time::Instant::now();
        let mut model = CallModel::meeting("Standup", false);
        model.apply(CallUpdate::State(CallState::Connected { since }));
        app.update(cx, |state, cx| {
            let (commands, video) = (handle.commands, handle.video);
            state.call = Some(ActiveCall::new(10, model, commands, None, video));

            assert!(!state.end_meeting_for_call(10, cx));
            assert!(control.try_recv_command().is_none());

            state.call.as_mut().unwrap().model.can_end_meeting = true;
            assert!(!state.end_meeting_for_call(99, cx));
            assert!(control.try_recv_command().is_none());

            assert!(state.end_meeting_for_call(10, cx));
            assert_eq!(control.try_recv_command(), Some(CallCommand::EndMeeting));
        });
    }
}
