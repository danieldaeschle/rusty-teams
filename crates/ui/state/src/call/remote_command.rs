use std::time::Instant;

use app_base::orgs::Orgs;
use calling::{CallCommand, DeviceChoice, MuteCommand, ShareKind};
use gpui_kit::*;
use serde_json::json;
use teams_core::{MessageLinkTarget, PlaceLink};

use super::join::JoinMode;
use crate::app_state::{AppEvent, AppState, Selection};
use crate::org_actions::{OpenTarget, OrgRequest};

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
const OPEN_CONVERSATION_COMMAND: &str = "open-conversation ";
const OPEN_ACTIVITY_COMMAND: &str = "open-activity";
const OPEN_CHAT_COMMAND: &str = "open-chat ";
const OPEN_CHANNEL_COMMAND: &str = "open-channel ";
/// How long a message link or a forwarded chat waits to sync before it is dropped.
pub const LINK_WAIT: std::time::Duration = std::time::Duration::from_secs(60);
const SHOW_ACCOUNT_COMMAND: &str = "show-account ";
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
    /// A Teams link another app or a second process (`--open-link`) opens with this one: a message
    /// link opens at that message, a meeting link shows its pre-join screen.
    OpenLink(String),
    /// The chat or channel a second process was started with (`--open-conversation`).
    Open(OpenTarget),
    /// The account a second process was started for (`--account`), which this one has loaded.
    ShowAccount(String),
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
            // The command line names no message.
            RemoteCommand::Open(
                OpenTarget::Conversation(id)
                | OpenTarget::Message {
                    conversation_id: id,
                    ..
                },
            ) => {
                format!("{OPEN_CONVERSATION_COMMAND}{id}")
            }
            RemoteCommand::Open(OpenTarget::Activity) => OPEN_ACTIVITY_COMMAND.to_owned(),
            RemoteCommand::ShowAccount(name) => format!("{SHOW_ACCOUNT_COMMAND}{name}"),
            RemoteCommand::Open(OpenTarget::Chat(index)) => format!("{OPEN_CHAT_COMMAND}{index}"),
            RemoteCommand::Open(OpenTarget::Channel(index)) => {
                format!("{OPEN_CHANNEL_COMMAND}{index}")
            }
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
            OPEN_ACTIVITY_COMMAND => return Some(RemoteCommand::Open(OpenTarget::Activity)),
            _ => {}
        }
        if let Some(name) = text.strip_prefix(INPUT_COMMAND).map(str::trim) {
            return (!name.is_empty()).then(|| RemoteCommand::Input(name.to_owned()));
        }
        if let Some(link) = text.strip_prefix(OPEN_LINK_COMMAND).map(str::trim) {
            return (!link.is_empty()).then(|| RemoteCommand::OpenLink(link.to_owned()));
        }
        if let Some(name) = text.strip_prefix(SHOW_ACCOUNT_COMMAND).map(str::trim) {
            return (!name.is_empty()).then(|| RemoteCommand::ShowAccount(name.to_owned()));
        }
        if let Some(target) = decode_open_target(text) {
            return Some(RemoteCommand::Open(target));
        }
        if let Some(path) = text.strip_prefix(STATS_COMMAND).map(str::trim) {
            return (!path.is_empty()).then(|| RemoteCommand::Stats(path.to_owned()));
        }
        let link = text.strip_prefix(JOIN_COMMAND)?.trim();
        (!link.is_empty()).then(|| RemoteCommand::Join(link.to_owned()))
    }
}

fn decode_open_target(text: &str) -> Option<OpenTarget> {
    if let Some(id) = text.strip_prefix(OPEN_CONVERSATION_COMMAND).map(str::trim) {
        return (!id.is_empty()).then(|| OpenTarget::Conversation(id.to_owned()));
    }
    if let Some(index) = text.strip_prefix(OPEN_CHAT_COMMAND) {
        return index.trim().parse().ok().map(OpenTarget::Chat);
    }
    let index = text.strip_prefix(OPEN_CHANNEL_COMMAND)?;
    index.trim().parse().ok().map(OpenTarget::Channel)
}

/// A message link waiting for its conversation to sync. `link` is kept as given, so a restart passes
/// it on unchanged.
#[derive(Debug, Clone)]
pub struct PendingLink {
    pub link: String,
    pub target: MessageLinkTarget,
    pub since: Instant,
}

/// What the user sees when a message link does not open: `None` for a link that is not a Teams
/// message link, else the target whose conversation never synced. A channel link names its org; when
/// that is another org of the account, the notice says to switch there.
fn link_failure_notice(target: Option<&MessageLinkTarget>, orgs: &Orgs) -> String {
    let Some(target) = target else {
        return app_base::ui_locale::tr("conversation.notice.link_unreadable");
    };
    let other_org = target.tenant_id.as_deref().and_then(|tenant_id| {
        orgs.list
            .iter()
            .find(|org| org.id.eq_ignore_ascii_case(tenant_id) && !orgs.is_active(org))
    });
    match other_org {
        Some(org) => app_base::ui_locale::tr_with(
            "conversation.notice.link_other_org",
            &[("name", org.name.as_str())],
        ),
        None => app_base::ui_locale::tr("conversation.notice.message_not_found"),
    }
}

impl AppState {
    /// Commands a second `teams` process forwards: a message link or a chat to open, and the call
    /// end-to-end test.
    pub fn run_remote_command(&mut self, text: &str, cx: &mut Context<Self>) {
        match RemoteCommand::decode(text) {
            Some(RemoteCommand::Join(link)) => {
                self.join_link(&link, None, JoinMode::Direct, cx);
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
            Some(RemoteCommand::OpenLink(link)) => {
                if teams_core::opened_meeting_link(&link).is_some() {
                    self.open_teams_link(&link, cx);
                } else {
                    self.open_message_link(&link, cx);
                }
            }
            Some(RemoteCommand::Open(target)) => {
                cx.emit(AppEvent::Org(OrgRequest::Open(target)));
            }
            Some(RemoteCommand::ShowAccount(name)) => {
                cx.emit(AppEvent::Org(OrgRequest::Account(Some(name))));
            }
            Some(RemoteCommand::Stats(path)) => {
                write_stats(std::path::Path::new(&path), &self.call_stats().to_string());
            }
            None => {}
        }
    }

    /// Opens a Teams link the user clicked in the app, as Teams does: a meeting, a message, a chat,
    /// a channel or a team. False for every other link and for a place this org's lists do not
    /// have; those go to the browser.
    pub fn open_clicked_link(&mut self, link: &str, cx: &mut Context<Self>) -> bool {
        let find = |state: &Self, id: &str| {
            crate::app_state::selection_for_or_store(&state.sidebar, &state.store, id)
        };
        if let Some(target) = teams_core::parse_message_link(link) {
            let known = find(self, &target.conversation_id).is_some();
            if !known {
                return self.load_linked_chat(link, &target.conversation_id, cx);
            }
            self.open_message_link(link, cx);
            return true;
        }
        if let Some(place) = teams_core::parse_place_link(link) {
            let selection = match place {
                PlaceLink::Conversation(id) => match find(self, &id) {
                    Some(selection) => Some(selection),
                    None => return self.load_linked_chat(link, &id, cx),
                },
                PlaceLink::Team {
                    thread_id,
                    group_id,
                } => find(self, &thread_id).or_else(|| {
                    let teams = &self.sidebar.teams;
                    let team = teams
                        .iter()
                        .find(|team| Some(&team.team.id) == group_id.as_ref())?;
                    Some(Selection::Channel(team.channels.first()?.id.clone()))
                }),
                PlaceLink::NewChat {
                    addresses,
                    name,
                    text,
                } => return self.open_new_chat_link(link, addresses, name, text, cx),
            };
            let Some(selection) = selection else {
                return false;
            };
            self.show_conversation(selection, cx);
            return true;
        }
        let Some(link) = teams_core::opened_meeting_link(link) else {
            return false;
        };
        self.join_meeting_link(&link, cx);
        true
    }

    /// Fetches the chat of a clicked link that the list does not have, then opens the link again.
    /// The browser gets it when the user is not in the chat.
    fn load_linked_chat(&mut self, link: &str, chat_id: &str, cx: &mut Context<Self>) -> bool {
        let channel = chat_id.ends_with("@thread.tacv2") || chat_id.ends_with("@thread.skype");
        let Some(engine) = self
            .engine
            .clone()
            .filter(|_| chat_id.starts_with("19:") && !channel)
        else {
            return false;
        };
        let (link, chat_id) = (link.to_owned(), chat_id.to_owned());
        let before = self.place();
        let lookup = app_base::runtime::spawn(async move { engine.load_chat(&chat_id).await });
        cx.spawn(async move |this, cx| {
            let loaded = matches!(lookup.await, Ok(Ok(true)));
            this.update(cx, |state, cx| {
                // The user went somewhere else meanwhile.
                if state.place() != before {
                    return;
                }
                if !loaded || !state.open_clicked_link(&link, cx) {
                    crate::external_browser::open_url(cx, &state.store.clone(), &link);
                }
            })
            .ok();
        })
        .detach();
        true
    }

    /// Opens the chat or channel of a Teams message link at that message. A conversation the sidebar does
    /// not hold yet waits in `pending_link`; the shell retries it on every sidebar update, and a timer
    /// drops it after `LINK_WAIT` even when no update comes.
    pub fn open_message_link(&mut self, link: &str, cx: &mut Context<Self>) {
        let Some(target) = teams_core::parse_message_link(link) else {
            self.raise_notice(link_failure_notice(None, &self.orgs), None, cx);
            return;
        };
        let since = Instant::now();
        self.pending_link = Some(PendingLink {
            link: link.trim().to_owned(),
            target,
            since,
        });
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LINK_WAIT).await;
            this.update(cx, |state, cx| {
                // Only the link this timer was started for; a newer one has its own timer.
                if state
                    .pending_link
                    .as_ref()
                    .is_some_and(|pending| pending.since == since)
                {
                    state.drop_pending_link(cx);
                }
            })
            .ok();
        })
        .detach();
        self.open_pending_link(cx);
    }

    /// Jumps to the pending link once its conversation is in the sidebar. A link that waited longer than
    /// `LINK_WAIT` is dropped, so a late sync never pulls the user away from what they opened since.
    /// After the first finished sync a missing conversation is given up at once: a hidden chat or one
    /// beyond the chat list never arrives.
    /// A channel reply that is not in the cache opens at its root post: the post fetch loads root posts
    /// by id, not replies.
    pub fn open_pending_link(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = &self.pending_link else {
            return;
        };
        if pending.since.elapsed() >= LINK_WAIT {
            self.drop_pending_link(cx);
            return;
        }
        let Some(selection) = crate::app_state::selection_for_or_store(
            &self.sidebar,
            &self.store,
            &pending.target.conversation_id,
        ) else {
            if self.last_sync.is_some() {
                self.drop_pending_link(cx);
            }
            return;
        };
        let Some(PendingLink { target, .. }) = self.pending_link.take() else {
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

    /// The link still waiting for its chat or for calls, for the next process of a restart (org switch, update).
    pub fn pending_link_to_keep(&self) -> Option<&str> {
        self.pending_link
            .as_ref()
            .filter(|pending| pending.since.elapsed() < LINK_WAIT)
            .map(|pending| pending.link.as_str())
            .or_else(|| self.waiting_link())
    }

    /// The conversation never showed up: the window stays where it is and says so.
    /// Something newer was asked for: the link that waits opens nothing any more.
    pub fn forget_pending_link(&mut self) {
        self.pending_link = None;
    }

    fn drop_pending_link(&mut self, cx: &mut Context<Self>) {
        if let Some(pending) = self.pending_link.take() {
            let text = link_failure_notice(Some(&pending.target), &self.orgs);
            self.raise_notice(text, None, cx);
        }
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

/// The call test scripts hand over an empty `.json` file they created; any other path, such as
/// an existing file of the user, is never written.
fn write_stats(path: &std::path::Path, stats: &str) {
    let empty_json_file = path
        .extension()
        .is_some_and(|extension| extension == "json")
        && std::fs::symlink_metadata(path)
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() == 0);
    if empty_json_file {
        let _ = std::fs::write(path, stats);
    }
}

#[cfg(test)]
mod tests {
    use app_base::orgs::{Org, Orgs};

    #[test]
    fn stats_go_only_into_an_empty_json_file() {
        let directory = tempfile::tempdir().unwrap();
        let prepared = directory.path().join("app-stats.json");
        std::fs::write(&prepared, "").unwrap();
        super::write_stats(&prepared, "{}");
        assert_eq!(std::fs::read_to_string(&prepared).unwrap(), "{}");
        let existing = directory.path().join("notes.json");
        std::fs::write(&existing, "keep").unwrap();
        super::write_stats(&existing, "{}");
        assert_eq!(std::fs::read_to_string(&existing).unwrap(), "keep");
        let profile = directory.path().join(".profile");
        std::fs::write(&profile, "").unwrap();
        super::write_stats(&profile, "{}");
        assert_eq!(std::fs::read_to_string(&profile).unwrap(), "");
        let missing = directory.path().join("new.json");
        super::write_stats(&missing, "{}");
        assert!(!missing.exists());
    }
    use teams_core::MessageLinkTarget;

    use super::{RemoteCommand, link_failure_notice};
    use crate::org_actions::OpenTarget;

    #[gpui_kit::test]
    fn a_clicked_teams_link_opens_what_the_app_has(cx: &mut gpui_kit::TestAppContext) {
        use crate::app_state::{AppState, Mode, Selection};
        use gpui_kit::AppContext as _;
        cx.update(gpui_kit::init);
        let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
        let mode = Mode {
            demo: true,
            ..Default::default()
        };
        let app = cx.update(|cx| cx.new(|_| AppState::new(store, mode)));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.sidebar.chats = vec![store::ChatRecord {
                    id: "19:crew@thread.v2".into(),
                    kind: "group".into(),
                    ..Default::default()
                }];
                let mut open = |path: &str| {
                    let link = format!("https://teams.microsoft.com/l/{path}");
                    let opened = state.open_clicked_link(&link, cx);
                    (opened, state.selection.take())
                };
                let crew = Some(Selection::Chat("19:crew@thread.v2".into()));
                assert_eq!(
                    open("chat/19%3Acrew%40thread.v2/conversations"),
                    (true, crew)
                );
                // Unknown places stay with the browser, without a notice.
                for path in [
                    "chat/19%3Aother%40thread.v2/0",
                    "message/19%3Aother%40thread.v2/1791368000000",
                    "team/19%3Ateam%40thread.tacv2/conversations?groupId=g",
                    "chat/0/0?users=nobody@example.com",
                ] {
                    assert_eq!(open(path), (false, None), "{path}");
                }
                assert!(!state.open_clicked_link("https://example.com", cx));
                assert!(state.notice.is_none());
            })
        });
    }

    #[gpui_kit::test]
    fn a_clicked_app_meeting_link_joins_its_normalized_web_url(cx: &mut gpui_kit::TestAppContext) {
        use crate::app_state::{AppState, Mode};
        use gpui_kit::AppContext as _;

        cx.update(gpui_kit::init);
        for link in ["web+msteams:/meet/123?p=abc", "msteams:/meet/123?p=abc"] {
            let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
            let app = cx.update(|cx| {
                cx.new(|_| {
                    AppState::new(
                        store,
                        Mode {
                            demo: true,
                            ..Default::default()
                        },
                    )
                })
            });
            cx.update(|cx| {
                app.update(cx, |state, cx| {
                    assert!(state.open_clicked_link(link, cx));
                    let pending = state.prejoin.as_ref().expect("prejoin");
                    assert_eq!(
                        pending.join.join_url.as_deref(),
                        Some("https://teams.microsoft.com/meet/123?p=abc")
                    );
                    assert!(state.notice.is_none());
                })
            });
        }
    }

    /// A link that is still looked up then opens nothing.
    #[gpui_kit::test]
    fn the_place_changes_with_every_way_to_go_somewhere_else(cx: &mut gpui_kit::TestAppContext) {
        use crate::app_state::{AppState, Mode, Selection};
        use gpui_kit::{AppContext as _, Context};
        type Step = fn(&mut AppState, &mut Context<AppState>);

        cx.update(gpui_kit::init);
        let store = std::sync::Arc::new(store::Store::open_in_memory().unwrap());
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        let ways: [(&str, Step); 3] = [
            ("another chat", |state, cx| {
                state.select(Selection::Chat("ada".into()), cx)
            }),
            ("a new chat", |state, cx| state.start_new_chat(cx)),
            ("another org and back", |state, cx| {
                state.set_shown(false, cx);
                state.set_shown(true, cx);
            }),
        ];
        app.update(cx, |state, cx| {
            for (way, go) in ways {
                let before = state.place();
                go(state, cx);
                assert!(state.place() != before, "{way}");
            }
            let before = state.place();
            state.set_shown(true, cx);
            assert!(state.place() == before, "the shown org stays");
        });
    }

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
            RemoteCommand::Open(OpenTarget::Chat(0)),
            RemoteCommand::Open(OpenTarget::Channel(12)),
        ] {
            assert_eq!(RemoteCommand::decode(&command.encode()), Some(command));
        }
        assert_eq!(RemoteCommand::decode("join  "), None);
        assert_eq!(RemoteCommand::decode("reboot"), None);
        assert_eq!(RemoteCommand::decode("open-link  "), None);
        for text in [
            "open-conversation  ",
            "open-chat ",
            "open-chat -1",
            "open-channel two",
        ] {
            assert_eq!(RemoteCommand::decode(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_conversation_id_never_becomes_another_command() {
        for id in [
            "19:abc@thread.v2",
            "19:a_b@unq.gbl.spaces",
            "48:notes",
            "hang-up",
            "join https://teams.microsoft.com/l/meetup-join/x",
            "19:a b\nhang-up",
            "activation-token x\nhang-up",
        ] {
            let command = RemoteCommand::Open(OpenTarget::Conversation(id.to_owned()));
            assert_eq!(RemoteCommand::decode(&command.encode()), Some(command));
        }
    }

    const HOME: &str = "aaaa-01";
    const GUEST: &str = "bbbb-02";

    fn orgs(active: Option<&str>) -> Orgs {
        Orgs {
            active: active.map(str::to_owned),
            list: vec![
                Org {
                    id: HOME.into(),
                    name: "Contoso".into(),
                    guest: false,
                    member: false,
                },
                Org {
                    id: GUEST.into(),
                    name: "Fabrikam".into(),
                    guest: true,
                    member: false,
                },
            ],
            ..Default::default()
        }
    }

    fn target(tenant_id: Option<&str>) -> MessageLinkTarget {
        MessageLinkTarget {
            conversation_id: "19:ch@thread.tacv2".into(),
            message_id: "1791368000000".into(),
            parent_message_id: None,
            tenant_id: tenant_id.map(str::to_owned),
        }
    }

    #[test]
    fn a_link_that_is_not_a_message_link_says_so() {
        assert_eq!(
            link_failure_notice(None, &orgs(None)),
            app_base::ui_locale::tr("conversation.notice.link_unreadable")
        );
    }

    #[test]
    fn a_link_whose_chat_never_synced_is_not_found() {
        // A chat link names no org; a channel link of the open org or of a tenant outside the account
        // gives no better hint.
        for tenant_id in [None, Some(HOME), Some("cccc-03")] {
            assert_eq!(
                link_failure_notice(Some(&target(tenant_id)), &orgs(None)),
                app_base::ui_locale::tr("conversation.notice.message_not_found"),
                "{tenant_id:?}"
            );
        }
        assert_eq!(
            link_failure_notice(Some(&target(Some(GUEST))), &orgs(Some(GUEST))),
            app_base::ui_locale::tr("conversation.notice.message_not_found")
        );
    }

    #[test]
    fn a_link_into_another_org_of_the_account_names_it() {
        assert_eq!(
            link_failure_notice(Some(&target(Some("BBBB-02"))), &orgs(None)),
            app_base::ui_locale::tr_with(
                "conversation.notice.link_other_org",
                &[("name", "Fabrikam")],
            )
        );
        assert_eq!(
            link_failure_notice(Some(&target(Some(HOME))), &orgs(Some(GUEST))),
            app_base::ui_locale::tr_with(
                "conversation.notice.link_other_org",
                &[("name", "Contoso")],
            )
        );
    }
}
