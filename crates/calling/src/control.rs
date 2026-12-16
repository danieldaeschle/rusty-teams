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
use crate::urgent::{Hold, Queued, Urgent};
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

/// Whether the others can hear the microphone of a user who is not muted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MicStatus {
    #[default]
    Ready,
    Starting,
    Failed,
    /// Computer sound is shared without a microphone. Another device helps, an unmute does not.
    FailedWhileSharing,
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
    Microphone(MicStatus),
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
    commands: Commands,
    command_sender: UnboundedSender<CallCommand>,
    updates: UnboundedSender<CallUpdate>,
    /// Commands the call loop put off itself. They run first.
    deferred: Vec<Queued>,
    /// Commands already taken out of the channel, in the order they came.
    seen: Vec<Queued>,
    urgent: Arc<Urgent>,
    /// What the command the call loop works on right now keeps silent or stopped.
    holds: Vec<Hold>,
    pub video: Arc<VideoHub>,
}

enum Commands {
    Direct(UnboundedReceiver<CallCommand>),
    Watched(UnboundedReceiver<Queued>),
}

impl Commands {
    async fn recv(&mut self) -> Option<Queued> {
        match self {
            Commands::Direct(commands) => commands.recv().await.map(Queued::from),
            Commands::Watched(commands) => commands.recv().await,
        }
    }

    fn try_recv(&mut self) -> Option<Queued> {
        match self {
            Commands::Direct(commands) => commands.try_recv().ok().map(Queued::from),
            Commands::Watched(commands) => commands.try_recv().ok(),
        }
    }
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
            commands: Commands::Direct(command_receiver),
            command_sender,
            urgent: Urgent::new(update_sender.clone()),
            updates: update_sender,
            deferred: Vec::new(),
            seen: Vec::new(),
            holds: Vec::new(),
            video,
        },
    )
}

impl CallControl {
    pub fn send(&self, update: CallUpdate) {
        self.urgent.report(update);
    }

    /// From here on mute, camera off and hanging up act before the call loop reads them.
    /// `muted` is how the call starts.
    pub(crate) fn watch_urgent(&mut self, muted: bool) {
        if matches!(self.commands, Commands::Direct(_)) {
            self.take_waiting();
        }
        let Commands::Direct(commands) = &mut self.commands else {
            return;
        };
        let commands = std::mem::replace(commands, unbounded_channel().1);
        self.urgent.start(muted);
        // Commands from before count too: a toggle after them means what the user saw.
        for waiting in [&mut self.deferred, &mut self.seen] {
            *waiting = std::mem::take(waiting)
                .into_iter()
                .map(|queued| self.urgent.take(queued.command))
                .collect();
        }
        self.urgent.show_expected_mute();
        match self.urgent.watch(commands) {
            Ok(queued) => self.commands = Commands::Watched(queued),
            Err(error) => eprintln!("calls: no command thread, the call ends: {error}"),
        }
    }

    pub(crate) fn urgent(&self) -> Arc<Urgent> {
        self.urgent.clone()
    }

    /// The command the call loop read last is carried out.
    pub(crate) fn command_done(&mut self) {
        self.holds.clear();
    }

    /// The call loop has ended: nothing still waiting may keep the microphone of another call
    /// silent.
    pub(crate) fn finish(&mut self) {
        self.holds.clear();
        self.deferred.clear();
        self.seen.clear();
        self.commands = Commands::Direct(unbounded_channel().1);
    }

    pub fn updates(&self) -> UnboundedSender<CallUpdate> {
        self.updates.clone()
    }

    pub fn command_sender(&self) -> UnboundedSender<CallCommand> {
        self.command_sender.clone()
    }

    pub fn defer(&mut self, command: CallCommand) {
        self.deferred.push(command.into());
    }

    /// Capture can start before the command loop. Apply only the latest background
    /// now, keeping the other setup commands in their original order.
    pub(crate) fn take_background(&mut self) -> Result<Option<BackgroundChoice>> {
        self.take_waiting();
        // `silence_waits` and `until_hangup` may already have taken a hangup out of the channel.
        let hung_up = |queued: &Queued| queued.command == CallCommand::Hangup;
        if self.seen.iter().any(hung_up) {
            return Err(Error::Cancelled);
        }
        let mut choice = None;
        let mut take = |queued: &Queued| match &queued.command {
            CallCommand::SetBackground(background) => {
                choice = Some(background.clone());
                false
            }
            _ => true,
        };
        // Same order as `recv`: the deferred commands run first, then the ones already seen.
        self.deferred.retain(&mut take);
        self.seen.retain(&mut take);
        Ok(choice)
    }

    /// Whether the commands that wait for the call loop unmute a call that starts muted.
    pub fn unmute_waits(&self) -> bool {
        let mut muted = true;
        for queued in self.deferred.iter().chain(&self.seen) {
            match &queued.command {
                CallCommand::Mute(mute) => muted = mute.target(muted),
                CallCommand::DisableAudio => return false,
                _ => {}
            }
        }
        !muted
    }

    fn take_waiting(&mut self) {
        while let Some(queued) = self.commands.try_recv() {
            self.seen.push(queued);
        }
    }

    /// Whether a command that still waits for the call loop silences the microphone. `muted` is
    /// the state before those commands.
    pub fn silence_waits(&mut self, mut muted: bool) -> bool {
        self.take_waiting();
        for queued in self.deferred.iter().chain(&self.seen) {
            match &queued.command {
                CallCommand::Mute(mute) => muted = mute.target(muted),
                CallCommand::DisableAudio
                | CallCommand::Hold(true)
                | CallCommand::Hangup
                | CallCommand::EndMeeting => return true,
                _ => {}
            }
        }
        muted
    }

    pub fn try_recv_command(&mut self) -> Option<CallCommand> {
        let queued = match self.take_first() {
            Some(queued) => Some(queued),
            None => self.commands.try_recv(),
        };
        self.begin(queued)
    }

    pub async fn recv(&mut self) -> Option<CallCommand> {
        let queued = match self.take_first() {
            Some(queued) => Some(queued),
            None => self.commands.recv().await,
        };
        self.begin(queued)
    }

    fn take_first(&mut self) -> Option<Queued> {
        [&mut self.deferred, &mut self.seen]
            .into_iter()
            .find(|waiting| !waiting.is_empty())
            .map(|waiting| waiting.remove(0))
    }

    fn begin(&mut self, queued: Option<Queued>) -> Option<CallCommand> {
        let queued = queued?;
        self.holds.extend(queued.hold);
        Some(queued.command)
    }

    /// Runs a setup step; a hangup while it is pending cancels it, other commands wait for the call loop.
    pub async fn until_hangup<T>(&mut self, step: impl Future<Output = T>) -> Result<T> {
        let CallControl {
            commands,
            deferred,
            seen,
            holds,
            ..
        } = self;
        // `silence_waits` may already have taken it out of the channel.
        if deferred
            .iter()
            .chain(seen.iter())
            .any(|queued| queued.command == CallCommand::Hangup)
        {
            return Err(Error::Cancelled);
        }
        let hangup = async {
            loop {
                match commands.recv().await {
                    None => return,
                    Some(queued) if queued.command == CallCommand::Hangup => {
                        holds.extend(queued.hold);
                        return;
                    }
                    Some(other) => seen.push(other),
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

    #[tokio::test]
    async fn a_mute_click_while_joining_with_the_microphone_on_mutes() {
        let (handle, mut control) = call_channel();
        let _ = handle.commands.send(CallCommand::Mute(MuteCommand::Unmute));
        // The engine still starts, so the command waits here before the call watches.
        assert!(!control.silence_waits(true));
        control.watch_urgent(true);
        let _ = handle.commands.send(CallCommand::Mute(MuteCommand::Toggle));
        assert_eq!(
            control.recv().await,
            Some(CallCommand::Mute(MuteCommand::Unmute))
        );
        assert_eq!(
            control.recv().await,
            Some(CallCommand::Mute(MuteCommand::Mute))
        );
    }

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

    #[test]
    fn a_background_or_hangup_already_seen_still_counts_and_keeps_its_order() {
        let (handle, mut control) = call_channel();
        handle.commands.send(CallCommand::SetCamera(true)).unwrap();
        handle
            .commands
            .send(CallCommand::SetBackground(BackgroundChoice::Blur))
            .unwrap();
        assert!(!control.silence_waits(false));
        handle
            .commands
            .send(CallCommand::Mute(MuteCommand::Mute))
            .unwrap();
        assert_eq!(
            control.take_background().unwrap(),
            Some(BackgroundChoice::Blur)
        );
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::SetCamera(true))
        );
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::Mute(MuteCommand::Mute))
        );
        handle.commands.send(CallCommand::Hangup).unwrap();
        assert!(control.silence_waits(false));
        assert!(matches!(control.take_background(), Err(Error::Cancelled)));
    }

    #[test]
    fn an_unmute_before_the_call_loop_is_seen_but_not_after_audio_was_switched_off() {
        let (_handle, mut control) = call_channel();
        assert!(!control.unmute_waits());
        control.defer(CallCommand::Mute(crate::mute::MuteCommand::Unmute));
        assert!(control.unmute_waits());
        control.defer(CallCommand::DisableAudio);
        assert!(!control.unmute_waits());
    }

    #[tokio::test]
    async fn a_waiting_mute_hold_or_hangup_silences_before_the_call_loop_sees_it() {
        use crate::mute::MuteCommand;
        let (handle, mut control) = call_channel();
        assert!(!control.silence_waits(false));
        assert!(control.silence_waits(true));
        let _ = handle.commands.send(CallCommand::Mute(MuteCommand::Mute));
        assert!(control.silence_waits(false));
        let _ = handle.commands.send(CallCommand::Mute(MuteCommand::Unmute));
        assert!(!control.silence_waits(false));
        let _ = handle.commands.send(CallCommand::Hold(true));
        assert!(control.silence_waits(false));
        // What the call loop puts off itself still runs before the commands that were looked at.
        control.defer(CallCommand::SetCamera(true));
        assert!(matches!(
            control.try_recv_command(),
            Some(CallCommand::SetCamera(true))
        ));
        assert!(matches!(
            control.try_recv_command(),
            Some(CallCommand::Mute(MuteCommand::Mute))
        ));
        let (handle, mut control) = call_channel();
        let _ = handle.commands.send(CallCommand::Hangup);
        assert!(control.silence_waits(false));
        // Looking at the hangup must not hide it from a step that a hangup cancels.
        let step = control.until_hangup(std::future::pending::<()>()).await;
        assert!(matches!(step, Err(Error::Cancelled)));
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
