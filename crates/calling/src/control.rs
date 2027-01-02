use std::future::Future;
use std::sync::Arc;

use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::background::BackgroundChoice;
use crate::breakout::BreakoutMove;
use crate::breakout_rooms::{MeetingRooms, RoomsRequest};
use crate::camera::CameraDevice;
use crate::captions::{CaptionEntry, CaptionState};
use crate::devices::{DeviceChoice, DeviceLists};
use crate::diagnostics::{CallDiagnostics, StatsSample};
use crate::effects::CameraEffects;
use crate::error::{Error, Result};
use crate::green_room::GreenRoom;
use crate::health::CallHealth;
use crate::hold::HoldState;
use crate::interpretation::Interpretation;
use crate::meeting_options::{MeetingOptions, OptionWrite};
use crate::meeting_timer::{MeetingTimerAction, MeetingTimerState};
use crate::mic_processing::MicSettings;
use crate::mute::MuteCommand;
use crate::organizer::{MeetingCapability, Modality};
use crate::presenter_mode::PresenterMode;
use crate::reaction::Reaction;
use crate::recording::{CaptureStart, RecordingKind, StopScope};
use crate::roster::{MeetingRole, RosterEntry};
use crate::screen::{ShareKind, SharePicker, ShareSource};
use crate::signaling::{Callee, MeetingTarget};
use crate::state::CallState;
use crate::together::{Seats, TogetherNews};
use crate::transfer::Replacement;
use crate::urgent::{Hold, Queued, Urgent};
use crate::video_frame::{VideoHub, VideoKey, VideoPicture};
use crate::video_layout::VideoWant;
use crate::whiteboard::{BoardAddress, ContentShare, StageApp};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CallCommand {
    Mute(MuteCommand),
    DisableAudio,
    SelectInput(DeviceChoice),
    SelectOutput(DeviceChoice),
    /// In percent; 0 mutes everybody else on this computer only.
    SetSpeakerVolume(u8),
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
    AbandonPortalShare {
        generation: u64,
    },
    StopShare,
    /// The capture of this generation ended by itself. Unlike `StopShare` it cannot be asked to
    /// try again later.
    ShareLost(u64),
    SetShareSound(bool),
    /// The others keep the last picture of the share and no computer sound.
    PauseShare(bool),
    SetShareMotion(bool),
    SetPresenterMode(PresenterMode),
    /// Lists the screens and windows and takes a thumbnail of each.
    RefreshShareSources,
    /// Lists the screens and windows without capturing them.
    ListShareSources,
    /// With the skin tone the user chose (1 to 5), if any.
    RaiseHand(Option<u8>),
    LowerOwnHand,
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
    /// Lets the attendees in, from the green room.
    StartMeeting,
    /// The name this meeting shows for you. Empty brings the own one back.
    RenameSelf(String),
    /// The address of a scene for together mode, for everyone.
    ChooseTogetherScene(String),
    TogetherForAll(bool),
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
        /// The code of a room close by.
        room_code: Option<u16>,
    },
    /// Takes a person out of another call and into this one.
    Merge {
        callee: Callee,
        replaces: Replacement,
        group_thread: Option<String>,
    },
    BreakoutRooms(RoomsRequest),
    /// Takes over the breakout rooms from whoever manages them now.
    ManageBreakoutRooms,
    LoadMeetingOptions,
    SaveMeetingOptions(Vec<OptionWrite>),
    SetFacilitator {
        enabled: bool,
        title: String,
        language: Option<String>,
    },
    SetCaptions(bool),
    SetBackground(BackgroundChoice),
    SetIncomingVideo(bool),
    SetVideoWants(Vec<VideoWant>),
    SetCameraEffects(CameraEffects),
    SendReaction(Reaction, Option<u8>),
    StartRecording {
        kind: RecordingKind,
        title: String,
        /// A tag of `SPOKEN_LANGUAGES`.
        language: String,
    },
    StopRecording {
        scope: StopScope,
    },
    SetCaptionLanguage(String),
    ConsentToRecording,
    Hold(bool),
    HoldForSwitch,
    Transfer {
        target: Callee,
        replaces: Option<Replacement>,
    },
    OpenWhiteboard {
        title: String,
    },
    /// Shares the board of the meeting with everybody.
    ShareBoard {
        title: String,
    },
    /// Shows the page of an app to everybody, with the same session as a board.
    ShareApp(StageApp),
    /// The page of our shared board has a new address.
    BoardAddress(BoardAddress),
    StopBoard,
    MeetingTimer(MeetingTimerAction),
    /// The language group to listen to, None for the original sound.
    ListenTo(Option<String>),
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
    /// The apps of the listed windows, by window.
    ShareApps(Vec<(u64, crate::share_app::ShareApp)>),
    ShareThumbnail {
        source: ShareSource,
        picture: Arc<VideoPicture>,
    },
    ShareSound(bool),
    SharePaused(bool),
    OwnHand(Option<u64>),
    Reaction {
        mri: String,
        reaction: Reaction,
    },
    TogetherScene(TogetherNews),
    TogetherSeats(Seats),
    Captions(CaptionState),
    Caption(CaptionEntry),
    BlurTiming(f32),
    Health(CallHealth),
    IncomingVideo(bool),
    Recording(bool),
    RecordingPending(bool),
    /// Somebody started to record or to transcribe, or already did when we joined.
    CaptureStarted(CaptureStart),
    RecordingAudioOnly(bool),
    Transcribing(bool),
    /// The spoken language the recorder works with, for captions and the transcript alike.
    SpokenLanguage(String),
    LanguageDetected {
        detection: crate::captions::LanguageDetection,
        transcript_is_mine: bool,
    },
    ConsentRequired(bool),
    Hold(HoldState),
    /// Sent after the local hold update, only in response to HoldForSwitch.
    HeldForSwitch,
    Whiteboard(Option<ContentShare>),
    WhiteboardUrl(String),
    /// The board or app that we share.
    OwnBoard(Option<ContentShare>),
    /// The app did not get on the stage.
    AppNotShared(StageApp),
    BreakoutMove(BreakoutMove),
    BreakoutRoom {
        main: MeetingTarget,
    },
    /// The people who manage the rooms beside the organizer.
    BreakoutManagers(Vec<String>),
    /// What the service has after a request about the rooms.
    BreakoutRooms(std::result::Result<MeetingRooms, String>),
    /// The threads of the rooms that are open now.
    OpenBreakoutRooms(Vec<String>),
    ReplacementLink(Replacement),
    TransferResult {
        succeeded: bool,
    },
    MergeResult {
        succeeded: bool,
    },
    Capability(MeetingCapability),
    MeetingOptions(std::result::Result<MeetingOptions, String>),
    MeetingOptionsSaved(std::result::Result<MeetingOptions, String>),
    Facilitator(bool),
    Organizer {
        action: String,
        outcome: std::result::Result<u16, String>,
    },
    MeetingChat(String),
    /// Nobody was called: these people are not on their way.
    InviteFailed(Vec<String>),
    /// Channel post anchor paired with its conversation thread from `activeModalities.groupChat`.
    MeetingChatPost {
        thread_id: String,
        message_id: String,
    },
    MeetingTenant(String),
    MeetingTimer(MeetingTimerState),
    Interpretation(Interpretation),
    GreenRoom(GreenRoom),
    Notice(String),
}

pub struct CallHandle {
    pub commands: UnboundedSender<CallCommand>,
    pub updates: UnboundedReceiver<CallUpdate>,
    pub video: Arc<VideoHub>,
}

pub struct CallControl {
    pub(crate) preview_camera: Option<crate::camera::CameraBinding>,
    pub(crate) running_camera: Option<crate::running_camera::RunningCamera>,
    /// Set for a join that waits for the click, see `PreparedCall`.
    pub(crate) clicked: Option<crate::call::ClickWait>,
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
            preview_camera: None,
            running_camera: None,
            clicked: None,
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
    /// Bind this outgoing call before it is queued, without changing the
    /// default camera for other calls sharing the engine.
    pub fn bind_preview_camera(&mut self, camera: crate::camera::CameraBinding) {
        self.preview_camera = Some(camera);
    }

    /// The call owns the camera from here on: a call that ends before it uses the camera
    /// switches it off.
    pub fn hand_over_camera(&mut self, camera: crate::running_camera::RunningCamera) {
        self.running_camera = Some(camera);
    }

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

    /// Drops a share the call loop queued for itself. What the user asked for since stays.
    pub(crate) fn forget_deferred_share(&mut self) {
        self.deferred.retain(|queued| {
            !matches!(
                queued.command,
                CallCommand::StartShare(_) | CallCommand::StartPortalShare(_)
            )
        });
    }

    /// Whether the call loop still has commands to run.
    pub(crate) fn has_waiting(&mut self) -> bool {
        self.take_waiting();
        !self.deferred.is_empty() || !self.seen.is_empty()
    }

    pub(crate) fn camera_start_waits(&mut self) -> bool {
        self.take_waiting();
        let mut waiting = self.deferred.iter().chain(&self.seen);
        waiting.any(|queued| queued.command == CallCommand::SetCamera(true))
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

    /// The camera opens before the command loop runs. Opening it in the wanted quality at once
    /// saves a second open. The command stays, the received video needs it too.
    pub(crate) fn waiting_video_quality(&mut self) -> Option<crate::VideoQuality> {
        self.take_waiting();
        let waiting = self.deferred.iter().chain(&self.seen);
        waiting
            .filter_map(|queued| match &queued.command {
                CallCommand::SetVideoQuality(quality) => Some(*quality),
                _ => None,
            })
            .next_back()
    }

    /// Whether the commands that wait for the call loop unmute a call that starts muted.
    pub fn unmute_waits(&mut self) -> bool {
        self.take_waiting();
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

    /// Looks at the commands still in the channel without losing their order.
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
                | CallCommand::HoldForSwitch
                | CallCommand::Hangup
                | CallCommand::EndMeeting => return true,
                _ => {}
            }
        }
        muted
    }

    /// The user has clicked Hold or switched calls, but the call loop is still busy.
    pub(crate) fn hold_waits(&mut self) -> bool {
        self.take_waiting();
        let mut waiting = self.deferred.iter().chain(&self.seen);
        waiting.any(|queued| {
            matches!(
                queued.command,
                CallCommand::Hold(true) | CallCommand::HoldForSwitch
            )
        })
    }

    /// A Resume answer can win the select against an already queued switch.
    pub(crate) fn switch_hold_waits(&mut self) -> bool {
        self.take_waiting();
        self.deferred
            .iter()
            .chain(&self.seen)
            .any(|queued| queued.command == CallCommand::HoldForSwitch)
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
        queued.hold.iter().for_each(Hold::begin);
        self.holds.extend(queued.hold);
        Some(queued.command)
    }

    /// EndMeeting needs the call loop's end-for-all handler and report. Give it
    /// priority over any media commands buffered while the POST was running.
    pub(crate) fn end_meeting_next(&self) -> bool {
        self.deferred
            .first()
            .is_some_and(|queued| queued.command == CallCommand::EndMeeting)
    }

    pub(crate) async fn until_meeting_terminal<T>(
        &mut self,
        post: impl Future<Output = T>,
    ) -> Result<T> {
        self.until_terminal(post, true).await
    }

    /// Runs a setup step; a hangup while it is pending cancels it, other commands wait for the call loop.
    pub async fn until_hangup<T>(&mut self, step: impl Future<Output = T>) -> Result<T> {
        self.until_terminal(step, false).await
    }

    async fn until_terminal<T>(
        &mut self,
        step: impl Future<Output = T>,
        meeting: bool,
    ) -> Result<T> {
        let Self {
            commands,
            deferred,
            seen,
            holds,
            ..
        } = self;
        let terminal = |queued: &Queued| {
            queued.command == CallCommand::Hangup
                || meeting && queued.command == CallCommand::EndMeeting
        };
        // The meeting's end if that came, nothing for a hangup or a closed channel.
        let wait = async {
            // `silence_waits` may already have taken it out of the channel.
            for queue in [&mut *deferred, &mut *seen] {
                if let Some(index) = queue.iter().position(terminal) {
                    if queue[index].command == CallCommand::Hangup {
                        return None;
                    }
                    return Some(queue.remove(index));
                }
            }
            while let Some(queued) = commands.recv().await {
                if !terminal(&queued) {
                    seen.push(queued);
                } else if queued.command == CallCommand::EndMeeting {
                    return Some(queued);
                } else {
                    queued.hold.iter().for_each(Hold::begin);
                    holds.extend(queued.hold);
                    return None;
                }
            }
            None
        };
        let end_meeting = tokio::select! {
            biased;
            end_meeting = wait => end_meeting,
            output = step => return Ok(output),
        };
        if let Some(queued) = end_meeting {
            deferred.insert(0, queued);
        }
        Err(Error::Cancelled)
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
    fn a_hold_that_waits_counts_but_a_mute_or_resume_does_not() {
        let (handle, mut control) = call_channel();
        let send = |command| handle.commands.send(command).unwrap();
        send(CallCommand::Mute(MuteCommand::Mute));
        send(CallCommand::Hold(false));
        assert!(!control.hold_waits());
        send(CallCommand::Hold(true));
        assert!(control.hold_waits());
        for _ in 0..3 {
            assert!(control.hold_waits(), "looking does not take it");
            control.try_recv_command().unwrap();
        }
        assert!(!control.hold_waits());
        send(CallCommand::HoldForSwitch);
        assert!(control.hold_waits());
        control.try_recv_command().unwrap();
        assert!(!control.hold_waits());
    }

    #[tokio::test]
    async fn a_dropped_share_leaves_what_the_user_asks_for_next() {
        let source = |id| ShareSource {
            id,
            kind: crate::screen::ShareKind::Screen,
            title: String::new(),
            camera: None,
        };
        let (handle, mut control) = call_channel();
        control.defer(CallCommand::StartShare(source(1)));
        control.defer(CallCommand::SetCamera(true));
        handle
            .commands
            .send(CallCommand::StartShare(source(2)))
            .unwrap();
        control.forget_deferred_share();
        assert_eq!(
            control.recv().await,
            Some(CallCommand::SetCamera(true)),
            "only the share goes"
        );
        assert_eq!(
            control.recv().await,
            Some(CallCommand::StartShare(source(2)))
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
    fn a_call_that_never_starts_switches_the_handed_over_camera_off() {
        let (closed, signal) = std::sync::mpsc::channel();
        let (_device, camera) =
            crate::running_camera::FakeCamera::open(move || closed.send(()).unwrap(), |_| {});
        let (_handle, mut control) = call_channel();
        control.hand_over_camera(camera);
        assert!(signal.try_recv().is_err());
        drop(control);
        assert_eq!(signal.try_recv(), Ok(()));
    }

    #[test]
    fn setup_sees_the_latest_video_quality_and_the_command_loop_still_gets_it() {
        use crate::VideoQuality;
        let (handle, mut control) = call_channel();
        assert_eq!(control.waiting_video_quality(), None);
        for quality in [VideoQuality::Auto, VideoQuality::P1080] {
            handle
                .commands
                .send(CallCommand::SetVideoQuality(quality))
                .unwrap();
        }
        assert_eq!(control.waiting_video_quality(), Some(VideoQuality::P1080));
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::SetVideoQuality(VideoQuality::Auto))
        );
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
        let unmute = || CallCommand::Mute(crate::mute::MuteCommand::Unmute);
        let (handle, mut control) = call_channel();
        assert!(!control.unmute_waits());
        // The join dialog sends it right after the call starts, so it can still be in the channel.
        let _ = handle.commands.send(unmute());
        assert!(control.unmute_waits());
        assert_eq!(control.try_recv_command(), Some(unmute()));
        control.defer(unmute());
        assert!(control.unmute_waits());
        let _ = handle
            .commands
            .send(CallCommand::Mute(crate::mute::MuteCommand::Mute));
        assert!(!control.unmute_waits(), "muted again before the call loop");
        let _ = handle.commands.send(unmute());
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

    #[test]
    fn a_queued_camera_start_is_detected_without_reordering_the_commands() {
        let (_handle, mut control) = call_channel();
        let sender = control.command_sender();
        sender.send(CallCommand::SetCamera(false)).unwrap();
        sender.send(CallCommand::SetCamera(true)).unwrap();
        assert!(control.camera_start_waits());
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::SetCamera(false))
        );
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::SetCamera(true))
        );
        assert!(!control.camera_start_waits());
    }

    #[test]
    fn a_switch_blocks_resume_even_before_its_command_runs() {
        let (handle, mut control) = call_channel();
        handle.commands.send(CallCommand::Hold(false)).unwrap();
        handle.commands.send(CallCommand::HoldForSwitch).unwrap();
        assert!(control.switch_hold_waits());
        assert!(control.silence_waits(false));
        assert_eq!(control.try_recv_command(), Some(CallCommand::Hold(false)));
        assert!(control.switch_hold_waits());
        assert_eq!(control.try_recv_command(), Some(CallCommand::HoldForSwitch));
        assert!(!control.switch_hold_waits());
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
    async fn buffered_end_meeting_preempts_dispatch_and_runs_before_media_commands() {
        let (handle, mut control) = call_channel();
        control.defer(CallCommand::SetCamera(true));
        handle.commands.send(CallCommand::HoldForSwitch).unwrap();
        handle.commands.send(CallCommand::EndMeeting).unwrap();
        assert!(control.silence_waits(false));
        let outcome = control
            .until_meeting_terminal(async { panic!("POST started") })
            .await;
        assert!(matches!(outcome, Err(Error::Cancelled)));
        assert!(control.end_meeting_next());
        assert_eq!(control.try_recv_command(), Some(CallCommand::EndMeeting));
        assert_eq!(
            control.try_recv_command(),
            Some(CallCommand::SetCamera(true))
        );
        assert_eq!(control.try_recv_command(), Some(CallCommand::HoldForSwitch));
        assert_eq!(control.try_recv_command(), None);
    }

    #[tokio::test]
    async fn a_finished_step_returns_its_value() {
        let (_handle, mut control) = call_channel();
        assert_eq!(control.until_hangup(async { 7 }).await.unwrap(), 7);
    }
}
