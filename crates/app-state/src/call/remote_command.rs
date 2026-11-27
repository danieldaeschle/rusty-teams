use calling::{CallCommand, DeviceChoice, MuteCommand, ShareKind};
use gpui_kit::*;
use serde_json::json;

use super::join::JoinMode;
use crate::app_state::AppState;

pub use app_base::start_flags::{ADMIT_ALL_FLAG, CALL_FLAG, HANG_UP_FLAG, JOIN_FLAG, UNMUTE_FLAG};
const JOIN_COMMAND: &str = "join ";
const HANG_UP_COMMAND: &str = "hang-up";
const ADMIT_ALL_COMMAND: &str = "admit-all";
const UNMUTE_COMMAND: &str = "unmute";
const MUTE_COMMAND: &str = "mute";
const CAMERA_ON_COMMAND: &str = "camera on";
const CAMERA_OFF_COMMAND: &str = "camera off";
const SHARE_SOURCES_COMMAND: &str = "share-sources";
const SHARE_COMMAND: &str = "share";
const STOP_SHARE_COMMAND: &str = "stop-share";
const STATS_COMMAND: &str = "stats ";
const INPUT_COMMAND: &str = "input ";
const ECHO_COMMAND: &str = "echo";
const HOLD_COMMAND: &str = "hold";
const RESUME_COMMAND: &str = "resume";
const OPEN_LINK_COMMAND: &str = "open-link ";
/// How long a message link waits for its conversation to sync before it is dropped.
const LINK_WAIT: std::time::Duration = std::time::Duration::from_secs(60);
const DEFAULT_DEVICE: &str = "default";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoteCommand {
    Join(String),
    HangUp,
    AdmitAll,
    Unmute,
    Mute,
    Camera(bool),
    RefreshShareSources,
    ShareScreen,
    StopShare,
    Stats(String),
    Input(String),
    EchoCall,
    Hold(bool),
    /// A Teams message link to open at that message (`--open-link` of a second process).
    OpenLink(String),
}

impl RemoteCommand {
    pub fn encode(&self) -> String {
        match self {
            RemoteCommand::Join(link) => format!("{JOIN_COMMAND}{link}"),
            RemoteCommand::HangUp => HANG_UP_COMMAND.to_owned(),
            RemoteCommand::AdmitAll => ADMIT_ALL_COMMAND.to_owned(),
            RemoteCommand::Unmute => UNMUTE_COMMAND.to_owned(),
            RemoteCommand::Mute => MUTE_COMMAND.to_owned(),
            RemoteCommand::Camera(true) => CAMERA_ON_COMMAND.to_owned(),
            RemoteCommand::Camera(false) => CAMERA_OFF_COMMAND.to_owned(),
            RemoteCommand::RefreshShareSources => SHARE_SOURCES_COMMAND.to_owned(),
            RemoteCommand::ShareScreen => SHARE_COMMAND.to_owned(),
            RemoteCommand::StopShare => STOP_SHARE_COMMAND.to_owned(),
            RemoteCommand::Stats(path) => format!("{STATS_COMMAND}{path}"),
            RemoteCommand::Input(name) => format!("{INPUT_COMMAND}{name}"),
            RemoteCommand::EchoCall => ECHO_COMMAND.to_owned(),
            RemoteCommand::Hold(true) => HOLD_COMMAND.to_owned(),
            RemoteCommand::Hold(false) => RESUME_COMMAND.to_owned(),
            RemoteCommand::OpenLink(link) => format!("{OPEN_LINK_COMMAND}{link}"),
        }
    }

    pub fn decode(text: &str) -> Option<RemoteCommand> {
        match text {
            HANG_UP_COMMAND => return Some(RemoteCommand::HangUp),
            ADMIT_ALL_COMMAND => return Some(RemoteCommand::AdmitAll),
            UNMUTE_COMMAND => return Some(RemoteCommand::Unmute),
            MUTE_COMMAND => return Some(RemoteCommand::Mute),
            CAMERA_ON_COMMAND => return Some(RemoteCommand::Camera(true)),
            CAMERA_OFF_COMMAND => return Some(RemoteCommand::Camera(false)),
            SHARE_SOURCES_COMMAND => return Some(RemoteCommand::RefreshShareSources),
            SHARE_COMMAND => return Some(RemoteCommand::ShareScreen),
            STOP_SHARE_COMMAND => return Some(RemoteCommand::StopShare),
            ECHO_COMMAND => return Some(RemoteCommand::EchoCall),
            HOLD_COMMAND => return Some(RemoteCommand::Hold(true)),
            RESUME_COMMAND => return Some(RemoteCommand::Hold(false)),
            _ => {}
        }
        if let Some(name) = text.strip_prefix(INPUT_COMMAND).map(str::trim) {
            return (!name.is_empty()).then(|| RemoteCommand::Input(name.to_owned()));
        }
        if let Some(link) = text.strip_prefix(OPEN_LINK_COMMAND).map(str::trim) {
            return (!link.is_empty()).then(|| RemoteCommand::OpenLink(link.to_owned()));
        }
        if let Some(path) = text.strip_prefix(STATS_COMMAND).map(str::trim) {
            return (!path.is_empty()).then(|| RemoteCommand::Stats(path.to_owned()));
        }
        let link = text.strip_prefix(JOIN_COMMAND)?.trim();
        (!link.is_empty()).then(|| RemoteCommand::Join(link.to_owned()))
    }
}

impl AppState {
    /// Commands a second `teams` process forwards: a message link to open, and the call end-to-end test.
    pub fn run_remote_command(&mut self, text: &str, cx: &mut Context<Self>) {
        match RemoteCommand::decode(text) {
            Some(RemoteCommand::Join(link)) => {
                self.join_link(&link, JoinMode::Direct, cx);
            }
            Some(RemoteCommand::HangUp) => self.leave_call(cx),
            Some(RemoteCommand::AdmitAll) => self.admit_all_call_guests(cx),
            Some(RemoteCommand::Unmute) => {
                self.send_call_command(CallCommand::Mute(MuteCommand::Unmute))
            }
            Some(RemoteCommand::Mute) => {
                self.send_call_command(CallCommand::Mute(MuteCommand::Mute))
            }
            Some(RemoteCommand::Camera(on)) => self.send_call_command(CallCommand::SetCamera(on)),
            Some(RemoteCommand::RefreshShareSources) => {
                self.send_call_command(CallCommand::RefreshShareSources)
            }
            Some(RemoteCommand::ShareScreen) => self.share_first_screen(),
            Some(RemoteCommand::StopShare) => self.send_call_command(CallCommand::StopShare),
            Some(RemoteCommand::Input(name)) => self.switch_input_for_test(&name),
            Some(RemoteCommand::EchoCall) => self.start_test_call(cx),
            Some(RemoteCommand::Hold(hold)) => self.send_call_command(CallCommand::Hold(hold)),
            Some(RemoteCommand::OpenLink(link)) => self.open_message_link(&link, cx),
            Some(RemoteCommand::Stats(path)) => {
                let _ = std::fs::write(path, self.call_stats().to_string());
            }
            None => {}
        }
    }

    /// Opens the chat or channel of a Teams message link at that message. A conversation the sidebar does
    /// not hold yet waits in `pending_link`; the shell retries it on every sidebar update.
    pub fn open_message_link(&mut self, link: &str, cx: &mut Context<Self>) {
        self.pending_link =
            teams_core::parse_message_link(link).map(|target| (target, std::time::Instant::now()));
        self.open_pending_link(cx);
    }

    /// Jumps to the pending link once its conversation is in the sidebar. A link that waited longer than
    /// `LINK_WAIT` is dropped, so a late sync never pulls the user away from what they opened since.
    /// A channel reply that is not in the cache opens at its root post: the post fetch loads root posts
    /// by id, not replies.
    pub fn open_pending_link(&mut self, cx: &mut Context<Self>) {
        let Some((target, since)) = &self.pending_link else {
            return;
        };
        if since.elapsed() > LINK_WAIT {
            self.pending_link = None;
            return;
        }
        let Some(selection) =
            crate::app_state::selection_for(&self.sidebar, &target.conversation_id)
        else {
            return;
        };
        let Some((target, _)) = self.pending_link.take() else {
            return;
        };
        let cached = self
            .store
            .messages_by_id(
                &target.conversation_id,
                std::slice::from_ref(&target.message_id),
            )
            .is_ok_and(|found| found.contains_key(&target.message_id));
        let message_id = match target.parent_message_id {
            Some(parent) if !cached => parent,
            _ => target.message_id,
        };
        self.jump_to_message(selection, message_id, cx);
    }

    fn share_first_screen(&self) {
        let screen = self.call.as_ref().and_then(|call| {
            call.model
                .share_sources
                .iter()
                .find(|source| source.kind == ShareKind::Screen)
                .cloned()
        });
        if let Some(screen) = screen {
            self.send_call_command(CallCommand::StartShare(screen));
        }
    }

    /// Switches the call's microphone without saving it as the user's choice.
    fn switch_input_for_test(&self, name: &str) {
        if name == DEFAULT_DEVICE {
            self.send_call_command(CallCommand::SelectInput(DeviceChoice::SystemDefault));
            return;
        }
        let wanted = name.to_lowercase();
        let device = self.call.as_ref().and_then(|call| {
            call.model
                .devices
                .inputs
                .iter()
                .find(|device| device.name.to_lowercase().contains(&wanted))
                .map(|device| device.key())
        });
        if let Some(key) = device {
            self.send_call_command(CallCommand::SelectInput(DeviceChoice::Device(key)));
        }
    }

    fn call_stats(&self) -> serde_json::Value {
        let Some(call) = self.call.as_ref() else {
            return json!({ "inCall": false });
        };
        let model = &call.model;
        let sample = model.last_sample.clone().unwrap_or_default();
        json!({
            "inCall": true,
            "state": format!("{:?}", model.state),
            "muted": model.muted,
            "input": format!("{:?}", model.input),
            "hold": format!("{:?}", model.hold),
            "cameraOn": model.camera_on,
            "localShare": model.local_share_source.as_ref().map(|source| source.label()),
            "screenSharer": model.screen_sharer,
            "shareSources": model.share_sources.len(),
            "tiles": model.tiles.len(),
            "audioInPackets": sample.audio_in_packets,
            "audioOutPackets": sample.audio_out_packets,
            "audioInLevel": sample.audio_in_level,
            "audioOutLevel": sample.audio_out_level,
            "videoInPackets": sample.video.inbound_packets,
            "videoInFramesDecoded": sample.video.inbound_frames_decoded,
            "videoInSize": [sample.video.inbound_width, sample.video.inbound_height],
            "videoFramesReceived": sample.video.frames_received,
            "videoFramesPublished": sample.video.frames_published,
            "videoOutPackets": sample.video.outbound_packets,
            "videoOutFramesEncoded": sample.video.outbound_frames_encoded,
            "videoOutSize": [sample.video.outbound_width, sample.video.outbound_height],
            "shareInPackets": sample.share_in_packets,
            "shareOutPackets": sample.share_out_packets,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::RemoteCommand;

    #[test]
    fn commands_survive_the_trip_through_the_pipe() {
        for command in [
            RemoteCommand::Join("https://teams.microsoft.com/l/meetup-join/x".to_owned()),
            RemoteCommand::HangUp,
            RemoteCommand::AdmitAll,
            RemoteCommand::Unmute,
            RemoteCommand::Mute,
            RemoteCommand::Camera(true),
            RemoteCommand::Camera(false),
            RemoteCommand::RefreshShareSources,
            RemoteCommand::ShareScreen,
            RemoteCommand::StopShare,
            RemoteCommand::Stats("C:\\temp\\stats.json".to_owned()),
            RemoteCommand::Input("cable output".to_owned()),
            RemoteCommand::EchoCall,
            RemoteCommand::Hold(true),
            RemoteCommand::Hold(false),
            RemoteCommand::OpenLink(
                "msteams:/l/message/19%3Aa%40thread.v2/1?context=%7B%7D".to_owned(),
            ),
        ] {
            assert_eq!(RemoteCommand::decode(&command.encode()), Some(command));
        }
        assert_eq!(RemoteCommand::decode("join  "), None);
        assert_eq!(RemoteCommand::decode("reboot"), None);
        assert_eq!(RemoteCommand::decode("open-link  "), None);
    }
}
