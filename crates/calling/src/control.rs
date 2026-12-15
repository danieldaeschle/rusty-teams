use std::future::Future;
use std::sync::Arc;

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::background::BackgroundChoice;
use crate::breakout::BreakoutMove;
use crate::camera::CameraDevice;
use crate::captions::{CaptionEntry, CaptionState};
use crate::devices::{DeviceChoice, DeviceLists};
use crate::diagnostics::{CallDiagnostics, StatsSample};
use crate::effects::CameraEffects;
use crate::error::{Error, Result};
use crate::health::CallHealth;
use crate::hold::HoldState;
use crate::meeting_options::{MeetingOptions, OptionWrite};
use crate::mic_processing::MicSettings;
use crate::mute::MuteCommand;
use crate::organizer::{MeetingCapability, Modality};
use crate::reaction::Reaction;
use crate::recording::{RecordingKind, StopScope};
use crate::roster::{MeetingRole, RosterEntry};
use crate::screen::{ShareKind, SharePicker, ShareSource};
use crate::signaling::{Callee, MeetingTarget};
use crate::state::CallState;
use crate::transfer::Replacement;
use crate::video_frame::{VideoHub, VideoKey, VideoPicture};
use crate::video_layout::VideoWant;
use crate::whiteboard::ContentShare;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallCommand {
    Mute(MuteCommand),
    DisableAudio,
    SelectInput(DeviceChoice),
    SelectOutput(DeviceChoice),
    SetMicSettings(MicSettings),
    SetVideoQuality(crate::video_quality::VideoQuality),
    RefreshDevices,
    SetCamera(bool),
    SelectCamera(DeviceChoice),
    StartShare(ShareSource),
    StartPortalShare(ShareKind),
    FinishPortalShare {
        source: ShareSource,
        generation: u64,
    },
    AbandonPortalShare,
    StopShare,
    SetShareSound(bool),
    SetShareMotion(bool),
    SetShareStandout(bool),
    /// Lists the screens and windows and takes a thumbnail of each.
    RefreshShareSources,
    /// Lists the screens and windows without capturing them.
    ListShareSources,
    SetHand(bool),
    LowerHand {
        mri: String,
    },
    LowerAllHands,
    Admit {
        mri: String,
    },
    AdmitAll,
    Deny {
        mri: String,
    },
    MuteParticipant {
        mri: String,
    },
    MuteAll,
    Spotlight {
        mri: String,
    },
    StopSpotlight {
        mri: String,
    },
    RemoveParticipant {
        mri: String,
    },
    SetLock(bool),
    SetRole {
        mri: String,
        role: MeetingRole,
    },
    SetAttendeeModality {
        mri: String,
        modality: Modality,
        allowed: bool,
    },
    SetAttendeeRestrictions {
        mic_off: bool,
        camera_off: bool,
    },
    Invite {
        callees: Vec<Callee>,
        group_thread: Option<String>,
    },
    LoadMeetingOptions,
    SaveMeetingOptions(Vec<OptionWrite>),
    SetCaptions(bool),
    SetBackground(BackgroundChoice),
    SetIncomingVideo(bool),
    SetVideoWants(Vec<VideoWant>),
    SetCameraEffects(CameraEffects),
    SendReaction(Reaction),
    StartRecording {
        kind: RecordingKind,
        title: String,
    },
    StopRecording {
        scope: StopScope,
    },
    SetCaptionLanguage(String),
    ConsentToRecording,
    Hold(bool),
    Transfer {
        target: Callee,
        replaces: Option<Replacement>,
    },
    OpenWhiteboard {
        title: String,
    },
    Hangup,
    EndMeeting,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    Calling,
    Ringing,
}

#[derive(Debug, Clone, PartialEq)]
pub enum CallUpdate {
    State(CallState),
    Muted(bool),
    Levels {
        local: f32,
        remote: f32,
    },
    Devices(DeviceLists),
    Selected {
        input: DeviceChoice,
        output: DeviceChoice,
    },
    ListenOnly(bool),
    Stats {
        inbound_packets: u64,
        outbound_packets: u64,
    },
    Sample(StatsSample),
    Diagnostics(Box<CallDiagnostics>),
    Progress(Progress),
    Roster(Vec<RosterEntry>),
    Speakers(Vec<String>),
    Lobby(bool),
    OwnIdentity {
        mri: String,
    },
    VideoReady,
    VideoStopped(VideoKey),
    ScreenShare(Option<String>),
    Camera(bool),
    Cameras(Vec<CameraDevice>),
    LocalShare(Option<ShareSource>),
    SharePicker(SharePicker),
    ShareSources(Vec<ShareSource>),
    ShareThumbnail {
        source: ShareSource,
        picture: Arc<VideoPicture>,
    },
    ShareSound(bool),
    OwnHand(Option<u64>),
    Reaction {
        mri: String,
        reaction: Reaction,
    },
    Captions(CaptionState),
    Caption(CaptionEntry),
    BlurTiming(f32),
    Health(CallHealth),
    IncomingVideo(bool),
    Recording(bool),
    RecordingPending(bool),
    RecordingAudioOnly(bool),
    Transcribing(bool),
    ConsentRequired(bool),
    Hold(HoldState),
    Whiteboard(Option<ContentShare>),
    WhiteboardUrl(String),
    BreakoutMove(BreakoutMove),
    BreakoutRoom {
        main: MeetingTarget,
    },
    ReplacementLink(Replacement),
    TransferResult {
        succeeded: bool,
    },
    Capability(MeetingCapability),
    MeetingOptions(std::result::Result<MeetingOptions, String>),
    MeetingOptionsSaved(std::result::Result<MeetingOptions, String>),
    Organizer {
        action: String,
        outcome: std::result::Result<u16, String>,
    },
    MeetingChat(String),
    MeetingTenant(String),
    Notice(String),
}

pub struct CallHandle {
    pub commands: UnboundedSender<CallCommand>,
    pub updates: UnboundedReceiver<CallUpdate>,
    pub video: Arc<VideoHub>,
}

pub struct CallControl {
    commands: UnboundedReceiver<CallCommand>,
    command_sender: UnboundedSender<CallCommand>,
    updates: UnboundedSender<CallUpdate>,
    deferred: Vec<CallCommand>,
    pub video: Arc<VideoHub>,
}

pub fn call_channel() -> (CallHandle, CallControl) {
    let (command_sender, command_receiver) = unbounded_channel();
    let (update_sender, update_receiver) = unbounded_channel();
    let video = VideoHub::new(update_sender.clone());
    (
        CallHandle {
            commands: command_sender.clone(),
            updates: update_receiver,
            video: video.clone(),
        },
        CallControl {
            commands: command_receiver,
            command_sender,
            updates: update_sender,
            deferred: Vec::new(),
            video,
        },
    )
}

impl CallControl {
    pub fn send(&self, update: CallUpdate) {
        let _ = self.updates.send(update);
    }

    pub fn updates(&self) -> UnboundedSender<CallUpdate> {
        self.updates.clone()
    }

    pub fn command_sender(&self) -> UnboundedSender<CallCommand> {
        self.command_sender.clone()
    }

    pub fn defer(&mut self, command: CallCommand) {
        self.deferred.push(command);
    }

    /// Capture can start before the command loop. Apply only the latest background
    /// now, keeping the other setup commands in their original order.
    pub(crate) fn take_background(&mut self) -> Result<Option<BackgroundChoice>> {
        while let Ok(command) = self.commands.try_recv() {
            if command == CallCommand::Hangup {
                return Err(Error::Cancelled);
            }
            self.deferred.push(command);
        }
        let mut choice = None;
        self.deferred.retain(|command| match command {
            CallCommand::SetBackground(background) => {
                choice = Some(background.clone());
                false
            }
            _ => true,
        });
        Ok(choice)
    }

    pub fn try_recv_command(&mut self) -> Option<CallCommand> {
        if !self.deferred.is_empty() {
            return Some(self.deferred.remove(0));
        }
        self.commands.try_recv().ok()
    }

    pub async fn recv(&mut self) -> Option<CallCommand> {
        if !self.deferred.is_empty() {
            return Some(self.deferred.remove(0));
        }
        self.commands.recv().await
    }

    /// Runs a setup step; a hangup while it is pending cancels it, other commands wait for the call loop.
    pub async fn until_hangup<T>(&mut self, step: impl Future<Output = T>) -> Result<T> {
        let CallControl {
            commands, deferred, ..
        } = self;
        let hangup = async {
            loop {
                match commands.recv().await {
                    Some(CallCommand::Hangup) | None => return,
                    Some(other) => deferred.push(other),
                }
            }
        };
        tokio::select! {
            output = step => Ok(output),
            _ = hangup => Err(Error::Cancelled),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_takes_the_latest_background_without_reordering_other_commands() {
        let (handle, mut control) = call_channel();
        assert_eq!(control.take_background().unwrap(), None);
        control.defer(CallCommand::Mute(MuteCommand::Mute));
        control.defer(CallCommand::SetBackground(BackgroundChoice::None));
        handle.commands.send(CallCommand::SetCamera(true)).unwrap();
        handle
            .commands
            .send(CallCommand::SetBackground(BackgroundChoice::Blur))
            .unwrap();
        assert_eq!(
            control.take_background().unwrap(),
            Some(BackgroundChoice::Blur)
        );
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::Mute(MuteCommand::Mute))
        );
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::SetCamera(true))
        );
        assert_eq!(control.try_recv_command(), None);
    }

    #[test]
    fn accepting_video_picks_up_changes_since_preview_but_never_resets_the_choice() {
        let (handle, mut control) = call_channel();
        control.defer(CallCommand::SetBackground(BackgroundChoice::None));
        assert_eq!(
            control.take_background().unwrap(),
            Some(BackgroundChoice::None)
        );
        assert_eq!(control.take_background().unwrap(), None);

        control.defer(CallCommand::SetBackground(BackgroundChoice::Blur));
        handle
            .commands
            .send(CallCommand::SetBackground(BackgroundChoice::Pending))
            .unwrap();
        assert_eq!(
            control.take_background().unwrap(),
            Some(BackgroundChoice::Pending)
        );
        assert_eq!(control.take_background().unwrap(), None);
        handle.commands.send(CallCommand::Hangup).unwrap();
        assert!(matches!(control.take_background(), Err(Error::Cancelled)));
    }

    #[tokio::test]
    async fn hangup_cancels_a_pending_step_and_keeps_other_commands() {
        let (handle, mut control) = call_channel();
        handle
            .commands
            .send(CallCommand::Mute(MuteCommand::Mute))
            .unwrap();
        handle.commands.send(CallCommand::Hangup).unwrap();
        let outcome = control.until_hangup(std::future::pending::<()>()).await;
        assert!(matches!(outcome, Err(Error::Cancelled)));
        assert_eq!(
            control.recv().await,
            Some(CallCommand::Mute(MuteCommand::Mute))
        );
    }

    #[tokio::test]
    async fn a_finished_step_returns_its_value() {
        let (_handle, mut control) = call_channel();
        assert_eq!(control.until_hangup(async { 7 }).await.unwrap(), 7);
    }
}
