//! The local route of the `teams` command (`/command/v1/<noun>/<verb>`, #1236). It sees what the
//! settings allow, as agents do, and answers from the same functions. Fields that an MCP tool also
//! returns have the same name here.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::http::header::CONTENT_TYPE;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use chrono::{DateTime, Utc};
use rmcp::handler::server::wrapper::Parameters;
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use store::{SavedRecording, Store};

use crate::events::{cursor_from_seq, parse_cursor};
use crate::hub::{
    AbsenceChange, AgentHub, AppRequest, CallParticipantAction, CallParticipantRole, ChosenMeeting,
    EventKind, EventName, ForwardedFrom, MeetingAnswer, MeetingEdit, MeetingForward,
    MeetingResponse, ProposalMention, ReviewedChange, StatusChange, StatusChoice,
};
use crate::meetings::{
    CreateMeetingParams, FindAvailabilityParams, MAX_ATTENDEES, MEETINGS_DISABLED,
    availability_request, check_description, check_times, clean_emails, clean_subject,
    meeting_draft,
};
use crate::policy::{Access, AgentPolicy, ConversationKind};
use crate::source::{
    ActivityInfo, DraftInfo, FolderEdit, Invitation, ListChange, MEETING_OPTIONS, SourceError,
    TeamsSource,
};
use crate::tools::{
    AddReactionParams, CALENDAR_DISABLED, DEFAULT_MEETING_DAYS, DeleteMessageParams,
    EditMessageParams, FileParams, GetFileParams, GetPresenceParams, GetTranscriptParams,
    ImageParams, ListMeetingsParams, MAX_MEETING_DAYS, MAX_PRESENCE_PEOPLE,
    MAX_PROPOSAL_CHARACTERS, NOT_ALLOWED, NOT_LOADED, REFRESH_TIMEOUT, ReadMessagesParams,
    RecentMessagesParams, RemoveReactionParams, TRANSCRIPTS_DISABLED, TeamsTools, WRITE_DISABLED,
    WriteMessageParams, allowed_chats, chat_kind, conversation_kind, is_one_on_one_chat_id,
    meeting_chat_readable, mentions_in, message_view, people_of, read_files, timestamp,
};

pub const COMMAND_ROUTE: &str = "/command/v1";
const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 200;
/// What the store ranks at most, so a page can only continue up to here.
const MAX_SEARCH_HITS: usize = 1000;
/// Before the first `/` of a file id is its message; a picture has this in front of its own id.
const PICTURE_PREFIX: &str = "picture:";
/// Names the command on the review card, where agents have their own names.
const AGENT: &str = "command-line";

const STOP_SHARE_CHECKS: usize = 25;
const STOP_SHARE_STEP: std::time::Duration = std::time::Duration::from_millis(200);
/// How the store names the folder a pinned chat is in.
const FAVORITES_KIND: &str = "favorite";
/// The kinds of the sections Teams makes itself. Every other section is the user's own.
const BUILT_IN_KINDS: [&str; 4] = [FAVORITES_KIND, "recent", "meeting", "muted"];
const MANAGE_DISABLED: &str =
    "changing chats is turned off (enable it in Rusty Teams Settings > MCP and CLI)";
const CALLS_DISABLED: &str =
    "calls are turned off for the command (enable them in Rusty Teams Settings > MCP and CLI)";
const SETTINGS_DISABLED: &str = "the app settings are turned off for the command (enable them in Rusty Teams Settings > MCP and CLI)";
const RUNS_DISABLED: &str =
    "agent runs are turned off for the command (enable them in Rusty Teams Settings > MCP and CLI)";
const STATUS_DISABLED: &str =
    "setting the status is turned off (enable it in Rusty Teams Settings > MCP and CLI)";
/// As in Teams.
const MAX_STATUS_MESSAGE: usize = 280;
const MAX_STATUS_SECONDS: u64 = 366 * 24 * 60 * 60;
/// As in Teams.
const MAX_TITLE: usize = 250;
const READ_IN_APP: &str =
    "marking a chat as read can show others that you read it, open it in the app instead";
/// Takes a conversation out of its section.
const NO_FOLDER: &str = "none";
const ORGANIZE_DISABLED: &str =
    "organizing the chat list is turned off (enable it in Rusty Teams Settings > MCP and CLI)";
const MAX_WAIT_SECONDS: u64 = 50;
/// How long a list loads the newer messages of more and more conversations.
const LOADING_LIMIT: Duration = Duration::from_secs(60);
/// Teams takes a message within a second or two. After this the command ends without its id.
const DELIVERY_WAIT: std::time::Duration = std::time::Duration::from_secs(20);

/// `code` tells a script what went wrong. The command turns it into an exit code.
#[derive(Debug)]
struct Failure {
    code: &'static str,
    message: String,
}

type Answer = Result<Value, Failure>;

impl Failure {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Failure {
            code,
            message: message.into(),
        }
    }

    fn argument(message: impl Into<String>) -> Self {
        Self::new("invalid_argument", message)
    }

    fn not_found(message: impl Into<String>) -> Self {
        Self::new("not_found", message)
    }

    fn internal(error: impl std::fmt::Display) -> Self {
        Self::new("internal", error.to_string())
    }

    fn conversation() -> Self {
        Self::not_found(
            "conversation not found or not allowed (allow it in Rusty Teams Settings > MCP and CLI)",
        )
    }

    /// The tools answer with a text for the agent; this gives the known ones their code.
    fn from_tool(message: String) -> Self {
        if message == NOT_ALLOWED {
            return Self::conversation();
        }
        let code = if message == NOT_LOADED || message.contains("not connected") {
            "unavailable"
        } else if message.starts_with("unknown ") {
            "not_found"
        } else {
            "internal"
        };
        Self::new(code, message)
    }

    /// What a write tool refuses is the caller's to fix, as far as it is not one of these.
    fn from_write(message: String) -> Self {
        if message == NOT_ALLOWED {
            return Self::conversation();
        }
        if message == WRITE_DISABLED {
            return Self::new("access_off", message);
        }
        if message.contains("message_id") || message.contains("own message") {
            return Self::not_found(message);
        }
        Self::argument(message)
    }

    /// The arguments are checked before, so what is left is a missing right or Teams itself.
    fn from_calendar(message: String) -> Self {
        if message == NOT_ALLOWED {
            return Self::conversation();
        }
        let code = if message.contains("turned off") {
            "access_off"
        } else if message.contains("recording") {
            "not_found"
        } else {
            "unavailable"
        };
        Self::new(code, message)
    }

    fn from_source(error: SourceError) -> Self {
        match error {
            SourceError::Unsupported(_) => Self::internal(error),
            SourceError::Argument(reason) => Self::argument(reason),
            SourceError::NotConnected | SourceError::Failed(_) => {
                Self::new("unavailable", error.to_string())
            }
        }
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let status = match self.code {
            "invalid_argument" => StatusCode::BAD_REQUEST,
            "not_found" | "unknown_command" => StatusCode::NOT_FOUND,
            "unavailable" => StatusCode::BAD_GATEWAY,
            "access_off" | "no_window" => StatusCode::FORBIDDEN,
            _ => StatusCode::INTERNAL_SERVER_ERROR,
        };
        let body = json!({"error": {"code": self.code, "message": self.message}});
        as_json(status, &body)
    }
}

fn as_json(status: StatusCode, body: &Value) -> Response {
    let header = [(CONTENT_TYPE, "application/json")];
    (status, header, body.to_string()).into_response()
}

/// The chat whose card asks, and the name of the channel: a channel shows no card, so its changes
/// wait among the personal ones.
fn card_place(
    store: &Store,
    kind: ConversationKind,
    conversation: &str,
) -> Result<(String, Option<String>), Failure> {
    if kind != ConversationKind::Channel {
        return Ok((conversation.to_owned(), None));
    }
    let channel = store.channel(conversation).map_err(Failure::internal)?;
    let name = channel.map(|channel| channel.name).unwrap_or_default();
    Ok((String::new(), Some(name)))
}

#[derive(Clone)]
struct Commands {
    hub: Arc<AgentHub>,
    source: Arc<dyn TeamsSource>,
    tools: TeamsTools,
}

pub(crate) fn router(hub: Arc<AgentHub>, source: Arc<dyn TeamsSource>) -> Router {
    let tools = TeamsTools::new(hub.clone(), source.clone());
    Router::new()
        .route("/{noun}/{verb}", post(answer))
        .with_state(Commands { hub, source, tools })
}

/// Runs one command directly without HTTP, for offline cache reads (#1236 step 11).
pub async fn dispatch(
    hub: Arc<AgentHub>,
    source: Arc<dyn TeamsSource>,
    noun: &str,
    verb: &str,
    body: &str,
) -> Result<Value, (&'static str, String)> {
    let tools = TeamsTools::new(hub.clone(), source.clone());
    let commands = Commands { hub, source, tools };
    run_command(&commands, noun, verb, body)
        .await
        .map_err(|failure| (failure.code, failure.message))
}

async fn answer(
    State(commands): State<Commands>,
    Path((noun, verb)): Path<(String, String)>,
    body: String,
) -> Response {
    let result = run_command(&commands, &noun, &verb, &body).await;
    match result {
        Ok(value) => as_json(StatusCode::OK, &value),
        Err(failure) => failure.into_response(),
    }
}

async fn run_command(commands: &Commands, noun: &str, verb: &str, body: &str) -> Answer {
    dispatched(commands, noun, verb, body)
        .await
        .map_err(|failure| match failure.message.as_str() {
            crate::hub::NO_WINDOW => Failure::new("no_window", failure.message),
            _ => failure,
        })
}

async fn dispatched(commands: &Commands, noun: &str, verb: &str, body: &str) -> Answer {
    match (noun, verb) {
        ("app", "status") => commands.status(),
        ("app", "quit") => commands.control_app(AppRequest::Quit).await,
        ("app", "update") => commands.control_app(AppRequest::Update).await,
        ("app", "report") => commands.ask_app(AppRequest::Report).await,
        ("org", "list") => match parse(&body) {
            Ok(asked) => commands.orgs(asked).await,
            Err(error) => Err(error),
        },
        ("setting", "list") => match parse(&body) {
            Ok(asked) => commands.settings(asked).await,
            Err(error) => Err(error),
        },
        ("setting", "get") => match parse(&body) {
            Ok(asked) => commands.setting(asked).await,
            Err(error) => Err(error),
        },
        ("setting", "set") => match parse(&body) {
            Ok(asked) => commands.change_setting(asked).await,
            Err(error) => Err(error),
        },
        ("agent", "list") => match parse(&body) {
            Ok(asked) => commands.agents(asked).await,
            Err(error) => Err(error),
        },
        ("run", "list") => match parse(&body) {
            Ok(asked) => commands.runs(asked).await,
            Err(error) => Err(error),
        },
        ("run", "get") => match parse(&body) {
            Ok(asked) => commands.run(asked).await,
            Err(error) => Err(error),
        },
        ("run", "start") => match parse(&body) {
            Ok(asked) => commands.ask_to_run(asked).await,
            Err(error) => Err(error),
        },
        ("run", "stop") => match parse(&body) {
            Ok(asked) => commands.stop_run(asked).await,
            Err(error) => Err(error),
        },
        ("app", "open") => match parse(&body) {
            Ok(asked) => commands.open(asked).await,
            Err(error) => Err(error),
        },
        ("conversation", "list") => parse(&body).and_then(|asked| commands.conversations(asked)),
        ("conversation", "get") => parse(&body).and_then(|asked| commands.conversation(asked)),
        ("conversation", "set") => match parse(&body) {
            Ok(asked) => commands.change_list(asked).await,
            Err(error) => Err(error),
        },
        ("conversation", "rename") => parse(&body).and_then(|asked| commands.rename(asked)),
        ("conversation", "create") => parse(&body).and_then(|asked| commands.create_chat(asked)),
        ("conversation", "clear") => parse(&body).and_then(|asked| commands.clear_history(asked)),
        ("conversation", "leave") => parse(&body).and_then(|asked| commands.leave(asked)),
        ("member", "add") => parse(&body).and_then(|asked| commands.add_members(asked)),
        ("member", "remove") => parse(&body).and_then(|asked| commands.remove_members(asked)),
        ("folder", "list") => parse(&body).and_then(|asked| commands.folders(asked)),
        ("folder", "create") => match parse(&body) {
            Ok(asked) => commands.create_folder(asked).await,
            Err(error) => Err(error),
        },
        ("folder", "set") => match parse(&body) {
            Ok(asked) => commands.set_folder(asked).await,
            Err(error) => Err(error),
        },
        ("folder", "delete") => match parse(&body) {
            Ok(asked) => commands.delete_folder(asked).await,
            Err(error) => Err(error),
        },
        ("draft", "get") => parse(&body).and_then(|asked| commands.draft(asked)),
        ("draft", "set") => parse(&body).and_then(|asked| commands.set_draft(asked)),
        ("draft", "delete") => parse(&body).and_then(|asked| commands.delete_draft(asked)),
        ("team", "list") => parse(&body).and_then(|asked| commands.teams(asked)),
        ("team", "set") => match parse(&body) {
            Ok(asked) => commands.set_team(asked).await,
            Err(error) => Err(error),
        },
        ("member", "list") => match parse(&body) {
            Ok(asked) => commands.members(asked).await,
            Err(error) => Err(error),
        },
        ("activity", "list") => parse(&body).and_then(|asked| commands.activities(asked)),
        ("activity", "set") => match parse(&body) {
            Ok(asked) => commands.read_activity(asked).await,
            Err(error) => Err(error),
        },
        ("gif", "search") => match parse(&body) {
            Ok(asked) => commands.gifs(asked).await,
            Err(error) => Err(error),
        },
        ("tab", "list") => parse(&body).and_then(|asked| commands.tabs(asked)),
        ("person", "get") => match parse(&body) {
            Ok(asked) => commands.person(asked).await,
            Err(error) => Err(error),
        },
        ("person", "set") => match parse(&body) {
            Ok(asked) => commands.keep_person(asked).await,
            Err(error) => Err(error),
        },
        ("person", "search") => parse(&body).and_then(|asked| commands.people(asked)),
        ("presence", "get") => match parse(&body) {
            Ok(asked) => commands.presence(asked).await,
            Err(error) => Err(error),
        },
        ("presence", "set") => parse(&body).and_then(|asked| commands.set_presence(asked)),
        ("presence", "clear") => commands.clear_presence(),
        ("absence", "get") => commands.absence().await,
        ("absence", "set") => parse(&body).and_then(|asked| commands.set_absence(asked)),
        ("absence", "clear") => commands.clear_absence(),
        ("message", "list") => match parse(&body) {
            Ok(asked) => commands.messages(asked).await,
            Err(error) => Err(error),
        },
        ("message", "get") => match parse(&body) {
            Ok(asked) => commands.message_with_link(asked).await,
            Err(error) => Err(error),
        },
        ("message", "set") => match parse(&body) {
            Ok(asked) => commands.change_message(asked).await,
            Err(error) => Err(error),
        },
        ("message", "search") => parse(&body).and_then(|asked| commands.search(asked)),
        ("file", "list") => match parse(&body) {
            Ok(asked) => commands.files(asked).await,
            Err(error) => Err(error),
        },
        ("file", "add") => parse(&body).and_then(|asked| commands.add_files(asked)),
        ("file", "get") => match parse(&body) {
            Ok(asked) => commands.file(asked).await,
            Err(error) => Err(error),
        },
        ("message", "send") => match parse(&body) {
            Ok(asked) => commands.send(asked).await,
            Err(error) => Err(error),
        },
        ("message", "forward") => parse(&body).and_then(|asked| commands.forward(asked)),
        ("message", "edit") => match parse(&body) {
            Ok(asked) => commands.edit(asked).await,
            Err(error) => Err(error),
        },
        ("message", "delete") => match parse(&body) {
            Ok(asked) => commands.delete(asked).await,
            Err(error) => Err(error),
        },
        ("message", "restore") => parse(&body).and_then(|asked| commands.restore(asked)),
        ("message", "translate") => match parse(&body) {
            Ok(asked) => commands.translate(asked).await,
            Err(error) => Err(error),
        },
        ("reaction", "add") => match parse(&body) {
            Ok(asked) => commands.react(asked, true).await,
            Err(error) => Err(error),
        },
        ("reaction", "remove") => match parse(&body) {
            Ok(asked) => commands.react(asked, false).await,
            Err(error) => Err(error),
        },
        ("calendar", "set") => match parse(&body) {
            Ok(asked) => commands.show_calendar(asked).await,
            Err(error) => Err(error),
        },
        ("calendar", "list") => parse(&body).and_then(|asked| commands.calendars(asked)),
        ("meeting", "list") => match parse(&body) {
            Ok(asked) => commands.meetings(asked).await,
            Err(error) => Err(error),
        },
        ("meeting", "create") => match parse(&body) {
            Ok(asked) => commands.create_meeting(asked).await,
            Err(error) => Err(error),
        },
        ("meeting", "get") => match parse(&body) {
            Ok(asked) => commands.meeting(asked).await,
            Err(error) => Err(error),
        },
        ("meeting", "delete") => match parse(&body) {
            Ok(asked) => commands.delete_meeting(asked).await,
            Err(error) => Err(error),
        },
        ("meeting", "forward") => match parse(&body) {
            Ok(asked) => commands.forward_meeting(asked).await,
            Err(error) => Err(error),
        },
        ("meeting", "set") => match parse(&body) {
            Ok(asked) => commands.edit_meeting(asked).await,
            Err(error) => Err(error),
        },
        ("meeting", "respond") => match parse(&body) {
            Ok(asked) => commands.respond(asked).await,
            Err(error) => Err(error),
        },
        ("availability", "list") => match parse(&body) {
            Ok(asked) => commands.availability(asked).await,
            Err(error) => Err(error),
        },
        ("call", "list") => match parse(&body) {
            Ok(asked) => commands.calls(asked).await,
            Err(error) => Err(error),
        },
        ("call", "get") => commands.call(AppRequest::Get).await,
        ("call", "leave") => commands.call(AppRequest::Leave).await,
        ("call", "end") => commands.end_meeting().await,
        ("call", "decline") => commands.call(AppRequest::Decline).await,
        ("call", "accept") => match parse(&body) {
            Ok(asked) => commands.accept_call(asked).await,
            Err(error) => Err(error),
        },
        ("call", "join") => match parse(&body) {
            Ok(asked) => commands.join_call(asked).await,
            Err(error) => Err(error),
        },
        ("call", "start") => parse(&body).and_then(|asked| commands.start_call(asked)),
        ("call", "set") => match parse(&body) {
            Ok(asked) => commands.set_call(asked).await,
            Err(error) => Err(error),
        },
        ("call", "transfer") => match parse(&body) {
            Ok(asked) => commands.transfer_call(asked).await,
            Err(error) => Err(error),
        },
        ("call", "react") => match parse(&body) {
            Ok(asked) => commands.react_call(asked).await,
            Err(error) => Err(error),
        },
        ("device", "list") => commands.devices().await,
        ("share", "list") => commands.share_list().await,
        ("share", "start") => match parse(&body) {
            Ok(asked) => commands.start_share(asked).await,
            Err(error) => Err(error),
        },
        ("share", "stop") => commands.stop_share().await,
        ("participant", "list") => commands.participants().await,
        ("participant", "add") => match parse(&body) {
            Ok(asked) => commands.add_participants(asked).await,
            Err(error) => Err(error),
        },
        ("participant", "remove") => match parse(&body) {
            Ok(asked) => commands.remove_participants(asked).await,
            Err(error) => Err(error),
        },
        ("participant", "set") => match parse(&body) {
            Ok(asked) => commands.set_participants(asked).await,
            Err(error) => Err(error),
        },
        ("participant", "admit") => match parse(&body) {
            Ok(asked) => commands.admit_participants(asked).await,
            Err(error) => Err(error),
        },
        ("participant", "deny") => match parse(&body) {
            Ok(asked) => commands.deny_participants(asked).await,
            Err(error) => Err(error),
        },
        ("recording", "list") => parse(&body).and_then(|asked| commands.recordings(asked)),
        ("recording", "get") => match parse(&body) {
            Ok(asked) => commands.recording_file(asked).await,
            Err(error) => Err(error),
        },
        ("recording", "delete") => parse(&body).and_then(|asked| commands.delete_recording(asked)),
        ("attendance", "get") => match parse(&body) {
            Ok(asked) => commands.attendance(asked).await,
            Err(error) => Err(error),
        },
        ("transcript", "get") => match parse(&body) {
            Ok(asked) => commands.transcript(asked).await,
            Err(error) => Err(error),
        },
        ("event", "wait") => match parse(&body) {
            Ok(asked) => commands.events(asked).await,
            Err(error) => Err(error),
        },
        ("proposal", "wait") => match parse(&body) {
            Ok(asked) => commands.wait(asked).await,
            Err(error) => Err(error),
        },
        _ => Err(Failure::new(
            "unknown_command",
            format!("this Rusty Teams does not know `{noun} {verb}`"),
        )),
    }
}

fn parse<T: DeserializeOwned>(body: &str) -> Result<T, Failure> {
    let body = if body.trim().is_empty() { "{}" } else { body };
    serde_json::from_str(body).map_err(|error| Failure::argument(error.to_string()))
}

#[derive(Debug, Default, Deserialize)]
struct Page {
    limit: Option<usize>,
    cursor: Option<String>,
}

impl Page {
    fn limit(&self) -> usize {
        self.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT)
    }

    /// Lists from the store are cut by position: they do not change much between two pages.
    fn start(&self) -> Result<usize, Failure> {
        self.cursor.as_deref().map_or(Ok(0), |cursor| {
            cursor
                .parse()
                .map_err(|_| Failure::argument(format!("unknown cursor {cursor}")))
        })
    }

    fn cut(&self, items: Vec<Value>) -> Answer {
        let start = self.start()?;
        let end = start.saturating_add(self.limit());
        let next = (items.len() > end).then(|| end.to_string());
        let items: Vec<Value> = items.into_iter().skip(start).take(self.limit()).collect();
        Ok(json!({"items": items, "next_cursor": next}))
    }
}

#[derive(Debug, Deserialize)]
struct ConversationsAsked {
    kind: Option<String>,
    title: Option<String>,
    #[serde(default)]
    unread: bool,
    team: Option<String>,
    folder: Option<String>,
    #[serde(flatten)]
    page: Page,
}

#[derive(Debug, Deserialize)]
struct GifsAsked {
    query: String,
    #[serde(flatten)]
    page: Page,
}

#[derive(Debug, Deserialize)]
struct ConversationAsked {
    conversation: String,
}

#[derive(Debug, Deserialize)]
struct ListChangeAsked {
    conversation: String,
    pinned: Option<bool>,
    muted: Option<bool>,
    hidden: Option<bool>,
    read: Option<bool>,
    folder: Option<String>,
}

#[derive(Debug, Deserialize)]
struct TeamSetAsked {
    team: String,
    hidden: bool,
}

#[derive(Debug, Deserialize)]
struct ActivitiesAsked {
    #[serde(default)]
    unread: bool,
    #[serde(flatten)]
    page: Page,
}

#[derive(Debug, Deserialize)]
struct ActivityAsked {
    activity: String,
}

#[derive(Debug, Deserialize)]
struct RenameAsked {
    conversation: String,
    title: String,
}

#[derive(Debug, Deserialize)]
struct LeaveAsked {
    conversation: String,
}

#[derive(Debug, Deserialize)]
struct MemberChangeAsked {
    conversation: String,
    people: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct NewFolderAsked {
    title: String,
}

#[derive(Debug, Deserialize)]
struct FolderSetAsked {
    folder: String,
    title: Option<String>,
    position: Option<usize>,
}

#[derive(Debug, Deserialize)]
struct DraftAsked {
    conversation: String,
}

#[derive(Debug, Deserialize)]
struct DraftTextAsked {
    conversation: String,
    text: String,
}

#[derive(Debug, Deserialize)]
struct FolderAsked {
    folder: String,
}

#[derive(Debug, Deserialize)]
struct MembersAsked {
    conversation: String,
    #[serde(default)]
    presence: bool,
    #[serde(flatten)]
    page: Page,
}

#[derive(Debug, Deserialize)]
struct PeopleAsked {
    query: String,
    #[serde(flatten)]
    page: Page,
}

#[derive(Debug, Deserialize)]
struct PersonAsked {
    person: String,
}

#[derive(Debug, Deserialize)]
struct KeepPersonAsked {
    person: String,
    followed: Option<bool>,
    speed_dial: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct TabsAsked {
    conversation: String,
    #[serde(flatten)]
    page: Page,
}

#[derive(Debug, Deserialize)]
struct PresenceAsked {
    #[serde(default)]
    people: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct SetPresenceAsked {
    status: Option<StatusChoice>,
    message: Option<String>,
    location: Option<Place>,
    for_seconds: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct CallsAsked {
    #[serde(default)]
    missed: bool,
    #[serde(flatten)]
    page: Page,
}

#[derive(Debug, Deserialize)]
struct JoinCallAsked {
    target: String,
}

#[derive(Debug, Deserialize)]
struct StartCallAsked {
    conversation: String,
    #[serde(default)]
    video: bool,
}

#[derive(Debug, Deserialize)]
struct StartShareAsked {
    source: String,
    #[serde(default)]
    sound: bool,
}

#[derive(Debug, Deserialize)]
struct AcceptCallAsked {
    #[serde(default)]
    video: bool,
}

#[derive(Debug, Deserialize)]
struct TransferCallAsked {
    person: String,
}

#[derive(Debug, Deserialize)]
struct ReactCallAsked {
    emoji: String,
}

#[derive(Debug, Deserialize)]
struct ParticipantPeopleAsked {
    people: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct AdmitParticipantAsked {
    #[serde(default)]
    people: Vec<String>,
    #[serde(default)]
    everyone: bool,
}

#[derive(Debug, Deserialize)]
struct SetParticipantAsked {
    #[serde(default)]
    people: Vec<String>,
    #[serde(default)]
    everyone: bool,
    muted: Option<bool>,
    hand: Option<bool>,
    spotlight: Option<bool>,
    role: Option<CallParticipantRole>,
}

/// The kinds of file that the app's own picker takes.
fn is_background_image(path: &str) -> bool {
    let extension = std::path::Path::new(path).extension();
    extension
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            ["jpg", "jpeg", "png"]
                .iter()
                .any(|known| extension.eq_ignore_ascii_case(known))
        })
}

fn call_snapshot_meta(snapshot: &Value) -> Result<(u64, String), Failure> {
    let call_id = snapshot["call_id"]
        .as_u64()
        .ok_or_else(|| Failure::internal("missing call_id in snapshot"))?;
    let title = snapshot["title"].as_str().unwrap_or_default().to_owned();
    Ok((call_id, title))
}

/// The five reactions of a call by the names Teams sends. The others in the call would not see
/// any other name.
fn call_reaction(asked: &str) -> Option<&'static str> {
    // The emoji can come with a skin tone or a variation selector.
    let plain: String = (asked.trim().to_lowercase().chars())
        .filter(|letter| !matches!(letter, '\u{fe0f}' | '\u{1f3fb}'..='\u{1f3ff}'))
        .collect();
    Some(match plain.as_str() {
        "like" | "👍" => "like",
        "heart" | "❤" => "heart",
        "applause" | "👏" => "applause",
        "laugh" | "😂" | "😆" => "laugh",
        "surprised" | "😮" => "surprised",
        _ => return None,
    })
}

#[derive(Debug, Deserialize)]
struct SetCallAsked {
    mic: Option<bool>,
    camera: Option<bool>,
    hand: Option<bool>,
    captions: Option<bool>,
    hold: Option<bool>,
    record: Option<crate::hub::RecordMode>,
    locked: Option<bool>,
    background: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AddFilesAsked {
    conversation: String,
    files: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct OpenAsked {
    conversation: String,
    message: Option<String>,
}

#[derive(Debug, Deserialize)]
struct CreateChatAsked {
    people: Vec<String>,
    title: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MeetingIdAsked {
    meeting: String,
}

#[derive(Debug, Deserialize)]
struct EditMeetingAsked {
    meeting: String,
    title: Option<String>,
    start: Option<DateTime<Utc>>,
    end: Option<DateTime<Utc>>,
    #[serde(default)]
    invite: Vec<String>,
    location: Option<String>,
    description: Option<String>,
    /// Empty takes them all away.
    categories: Option<Vec<String>>,
    #[serde(default)]
    options: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
struct SettingAsked {
    key: String,
}

#[derive(Debug, Deserialize)]
struct ChangeSettingAsked {
    key: String,
    value: String,
}

#[derive(Debug, Deserialize)]
struct RunsAsked {
    /// Only those that run now.
    #[serde(default)]
    running: bool,
    #[serde(flatten)]
    page: Page,
}

#[derive(Debug, Deserialize)]
struct RunAsked {
    run: String,
}

#[derive(Debug, Deserialize)]
struct StartRunAsked {
    action: String,
    conversation: String,
    message: String,
}

#[derive(Debug, Deserialize)]
struct ShowCalendarAsked {
    calendar: String,
    shown: bool,
}

#[derive(Debug, Deserialize)]
struct ForwardMeetingAsked {
    meeting: String,
    to: Vec<String>,
    #[serde(default)]
    comment: String,
}

#[derive(Debug, Deserialize)]
struct RespondAsked {
    meeting: String,
    answer: MeetingAnswer,
    #[serde(default)]
    comment: String,
}

#[derive(Debug, Deserialize)]
struct RecordingsAsked {
    conversation: String,
    #[serde(flatten)]
    page: Page,
}

#[derive(Debug, Deserialize)]
struct RecordingAsked {
    conversation: String,
    recording: String,
}

#[derive(Debug, Deserialize)]
struct AttendanceAsked {
    conversation: String,
}

#[derive(Debug, Deserialize)]
struct SetAbsenceAsked {
    reply: String,
    external_reply: Option<String>,
    since: Option<DateTime<Utc>>,
    until: Option<DateTime<Utc>>,
}

#[derive(Debug, PartialEq, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Place {
    Office,
    Remote,
}

/// Somebody in a chat the settings allow.
struct KnownPerson {
    name: String,
    /// The chat of just the two.
    chat_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MessagesAsked {
    conversation: Option<String>,
    thread: Option<String>,
    since: Option<DateTime<Utc>>,
    until: Option<DateTime<Utc>>,
    #[serde(default)]
    unread: bool,
    #[serde(default)]
    saved: bool,
    #[serde(default)]
    pinned: bool,
    #[serde(default)]
    scheduled: bool,
    #[serde(flatten)]
    page: Page,
}

#[derive(Debug, Deserialize)]
struct MessageAsked {
    conversation: String,
    message: String,
}

#[derive(Debug, Deserialize)]
struct TranslateAsked {
    conversation: String,
    message: String,
    language: Option<String>,
}

#[derive(Debug, Deserialize)]
struct MessageChangeAsked {
    conversation: String,
    message: String,
    saved: Option<bool>,
    read: Option<bool>,
    followed: Option<bool>,
    /// Everybody in the chat sees it, so it waits for the user and cannot be combined.
    pinned: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct SearchAsked {
    query: String,
    #[serde(rename = "in")]
    conversation: Option<String>,
    from: Option<String>,
    since: Option<DateTime<Utc>>,
    until: Option<DateTime<Utc>>,
    #[serde(flatten)]
    page: Page,
}

#[derive(Debug, Deserialize)]
struct FilesAsked {
    conversation: String,
    message: Option<String>,
    #[serde(flatten)]
    page: Page,
}

#[derive(Debug, Deserialize)]
struct FileAsked {
    conversation: String,
    file: String,
}

#[derive(Debug, Deserialize)]
struct SendAsked {
    conversation: String,
    #[serde(default)]
    text: String,
    reply_to: Option<String>,
    subject: Option<String>,
    importance: Option<String>,
    gif: Option<String>,
    #[serde(default)]
    images: Vec<String>,
    #[serde(default)]
    files: Vec<String>,
    at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
struct ForwardAsked {
    conversation: String,
    message: String,
    to: String,
    #[serde(default)]
    comment: String,
}

#[derive(Debug, Deserialize)]
struct EditAsked {
    conversation: String,
    message: String,
    text: String,
}

#[derive(Debug, Deserialize)]
struct ReactionAsked {
    conversation: String,
    message: String,
    emoji: String,
}

#[derive(Debug, Deserialize)]
struct MeetingsAsked {
    since: DateTime<Utc>,
    until: Option<DateTime<Utc>>,
    calendar: Option<String>,
    #[serde(flatten)]
    page: Page,
}

#[derive(Debug, Deserialize)]
struct MeetingAsked {
    title: String,
    start: DateTime<Utc>,
    end: DateTime<Utc>,
    #[serde(default)]
    invite: Vec<String>,
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AvailabilityAsked {
    people: Vec<String>,
    since: DateTime<Utc>,
    until: DateTime<Utc>,
    #[serde(flatten)]
    page: Page,
}

#[derive(Debug, Deserialize)]
struct TranscriptAsked {
    conversation: String,
    recording: Option<String>,
}

#[derive(Debug, Deserialize)]
struct EventsAsked {
    /// A cursor of an event or of the last answer. Without it, everything from now on.
    since: Option<String>,
    #[serde(default)]
    conversations: Vec<String>,
    #[serde(default)]
    types: Vec<String>,
    timeout_seconds: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct WaitAsked {
    proposal: String,
    since: u64,
    timeout_seconds: Option<u64>,
}

/// Stands where events are gone, because the app was restarted or too much happened.
const EVENTS_MISSING: &str = "events_missing";

fn is_own_folder(kind: &str) -> bool {
    let kind = kind.to_ascii_lowercase();
    !BUILT_IN_KINDS
        .iter()
        .any(|built_in| kind.contains(built_in))
}

fn folder_title(title: &str) -> Result<String, Failure> {
    let title = title.trim();
    if title.is_empty() {
        return Err(Failure::argument("the title is empty"));
    }
    Ok(title.to_owned())
}

fn in_window(
    time: DateTime<Utc>,
    since: Option<DateTime<Utc>>,
    until: Option<DateTime<Utc>>,
) -> bool {
    since.is_none_or(|since| time >= since) && until.is_none_or(|until| time < until)
}

fn time_of(message: &Value) -> Option<DateTime<Utc>> {
    message["time"].as_str()?.parse().ok()
}

fn renamed(mut message: Value) -> Value {
    if let Some(fields) = message.as_object_mut()
        && let Some(id) = fields.remove("message_id")
    {
        fields.insert("id".to_owned(), id);
    }
    message
}

fn access_word(access: &Access) -> &'static str {
    match access {
        Access::None => "none",
        Access::Selected(_) => "selected",
        Access::All => "all",
    }
}

fn kind_word(kind: ConversationKind) -> &'static str {
    match kind {
        ConversationKind::Chat => "chat",
        ConversationKind::Meeting => "meeting",
        ConversationKind::Channel => "channel",
    }
}

const MAX_LOCATION: usize = 255;
const MAX_CATEGORIES: usize = 25;
const MAX_PIN_PREVIEW: usize = 200;

fn chat_title(title: &str) -> Result<String, Failure> {
    let title = title.trim();
    let length = title.chars().count();
    if !(1..=MAX_TITLE).contains(&length) || title.contains([':', '\n', '\r']) {
        return Err(Failure::argument(format!(
            "the title needs 1 to {MAX_TITLE} characters on one line, without a colon"
        )));
    }
    Ok(title.to_owned())
}

const CALENDAR_DETAILS_DISABLED: &str =
    "The calendar details are turned off (enable them in rusty-teams Settings > MCP and CLI)";

fn no_such_meeting() -> Failure {
    Failure::not_found("no such meeting from yesterday on or in the next 60 days")
}

fn chosen(id: String, found: Invitation) -> ChosenMeeting {
    ChosenMeeting {
        id,
        title: found.title,
        start: found.start,
    }
}

fn short_comment(comment: &str) -> Result<String, Failure> {
    let comment = comment.trim();
    if comment.chars().count() > MAX_PROPOSAL_CHARACTERS {
        return Err(Failure::argument(format!(
            "the comment may have at most {MAX_PROPOSAL_CHARACTERS} characters"
        )));
    }
    Ok(comment.to_owned())
}

impl Commands {
    fn store(&self) -> Result<Arc<Store>, Failure> {
        self.source.store().map_err(Failure::from_source)
    }

    fn policy(&self) -> AgentPolicy {
        self.hub.policy()
    }

    fn readable(&self, store: &Store, conversation: &str) -> Result<ConversationKind, Failure> {
        conversation_kind(store, conversation)
            .map_err(Failure::internal)?
            .filter(|kind| self.policy().can_read(*kind, conversation))
            .ok_or_else(Failure::conversation)
    }

    fn status(&self) -> Answer {
        let policy = self.policy();
        Ok(json!({
            "running": true,
            "version": env!("CARGO_PKG_VERSION"),
            "connected": self.source.connected(),
            "signed_in": self.source.me_id().is_some() && !self.hub.sign_in_needed(),
            "headless": self.hub.is_headless(),
            "allowed": {
                "chats": access_word(&policy.chats),
                "channels": access_word(&policy.channels),
                "write": policy.write,
                "review": policy.review,
                "calendar": policy.calendar,
                "transcripts": policy.transcripts,
                "meetings": policy.meetings,
                "organize": policy.organize,
                "manage": policy.manage,
                "status": policy.status,
                "calls": policy.calls,
                "runs": policy.runs,
                "settings": policy.settings,
            },
        }))
    }

    async fn ask_app(&self, request: AppRequest) -> Answer {
        (self.hub.ask_app(request).await).map_err(|error| Failure::new("unavailable", error))
    }

    async fn orgs(&self, asked: Page) -> Answer {
        let orgs = self.ask_app(AppRequest::Orgs).await?;
        asked.cut(orgs.as_array().cloned().unwrap_or_default())
    }

    fn may_use_settings(&self) -> Result<(), Failure> {
        let policy = self.policy();
        if policy.enabled && policy.settings {
            Ok(())
        } else {
            Err(Failure::new("access_off", SETTINGS_DISABLED))
        }
    }

    async fn control_app(&self, request: AppRequest) -> Answer {
        self.may_use_settings()?;
        self.ask_app(request).await
    }

    async fn all_settings(&self) -> Result<Vec<Value>, Failure> {
        self.may_use_settings()?;
        let settings = self.ask_app(AppRequest::Settings).await?;
        Ok(settings.as_array().cloned().unwrap_or_default())
    }

    async fn settings(&self, asked: Page) -> Answer {
        asked.cut(self.all_settings().await?)
    }

    async fn setting(&self, asked: SettingAsked) -> Answer {
        let mut settings = self.all_settings().await?.into_iter();
        settings
            .find(|setting| setting["key"] == asked.key.as_str())
            .ok_or_else(|| Failure::not_found(format!("no setting {}", asked.key)))
    }

    async fn change_setting(&self, asked: ChangeSettingAsked) -> Answer {
        let ChangeSettingAsked { key, value } = asked;
        self.setting(SettingAsked { key: key.clone() }).await?;
        let change = AppRequest::SetSetting {
            key: key.clone(),
            value: value.clone(),
        };
        let changed = self.ask_app(change).await?;
        if changed.is_null() {
            return Err(Failure::argument(format!("{key} cannot be {value:?}")));
        }
        Ok(changed)
    }

    fn may_use_runs(&self) -> Result<(), Failure> {
        let policy = self.policy();
        if policy.enabled && policy.runs {
            Ok(())
        } else {
            Err(Failure::new("access_off", RUNS_DISABLED))
        }
    }

    async fn agents(&self, asked: Page) -> Answer {
        self.may_use_runs()?;
        let agents = self.ask_app(AppRequest::Agents).await?;
        asked.cut(agents.as_array().cloned().unwrap_or_default())
    }

    /// The runs about conversations the user allowed: an answer can quote what is in them.
    async fn allowed_runs(&self) -> Result<Vec<Value>, Failure> {
        self.may_use_runs()?;
        let runs = self.ask_app(AppRequest::Runs).await?;
        // The permission may have been revoked meanwhile.
        self.may_use_runs()?;
        let store = self.store()?;
        let readable = |run: &Value| {
            let conversation = run["conversation_id"].as_str().unwrap_or_default();
            self.readable(&store, conversation).is_ok()
        };
        let runs = runs.as_array().cloned().unwrap_or_default();
        Ok(runs.into_iter().filter(readable).collect())
    }

    async fn runs(&self, asked: RunsAsked) -> Answer {
        let mut runs = self.allowed_runs().await?;
        runs.retain(|run| !asked.running || run["state"] == "running");
        for run in &mut runs {
            if let Some(fields) = run.as_object_mut() {
                fields.remove("answer");
            }
        }
        asked.page.cut(runs)
    }

    async fn run(&self, asked: RunAsked) -> Answer {
        let mut runs = self.allowed_runs().await?.into_iter();
        runs.find(|run| run["id"] == asked.run.as_str())
            .ok_or_else(|| Failure::not_found(format!("no run {}", asked.run)))
    }

    async fn stop_run(&self, asked: RunAsked) -> Answer {
        let run = self.run(asked).await?;
        let id = run["id"].as_str().and_then(|id| id.parse().ok());
        let id = id.ok_or_else(|| Failure::argument("not the id of a run"))?;
        let stopped = self.ask_app(AppRequest::StopRun(id)).await?;
        if stopped.is_null() {
            return Err(Failure::argument("this run is over already"));
        }
        Ok(json!({"id": run["id"], "state": "stopping"}))
    }

    /// An agent runs programs on this computer, so only the user starts one, in the app.
    async fn ask_to_run(&self, asked: StartRunAsked) -> Answer {
        self.may_use_runs()?;
        self.known_message(&asked.conversation, Some(&asked.message))?;
        let ask = AppRequest::AskToRun {
            action_id: asked.action.clone(),
            conversation_id: asked.conversation,
            message_id: asked.message,
        };
        if self.ask_app(ask).await?.is_null() {
            return Err(Failure::not_found(format!("no action {}", asked.action)));
        }
        Ok(json!({"state": "opened"}))
    }

    /// A conversation the user allowed, and a message of it that is still there.
    fn known_message(&self, conversation: &str, message: Option<&String>) -> Result<(), Failure> {
        let store = self.store()?;
        self.readable(&store, conversation)?;
        if let Some(message) = message {
            store
                .messages_by_id(conversation, std::slice::from_ref(message))
                .map_err(Failure::internal)?
                .remove(message)
                .filter(|message| !message.deleted)
                .ok_or_else(|| Failure::not_found(format!("no message {message}")))?;
        }
        Ok(())
    }

    async fn open(&self, asked: OpenAsked) -> Answer {
        self.known_message(&asked.conversation, asked.message.as_ref())?;
        let show = AppRequest::Show {
            conversation_id: asked.conversation,
            message_id: asked.message,
        };
        self.ask_app(show).await?;
        Ok(json!({"state": "opened"}))
    }

    /// Every allowed conversation, newest first, with the fields to filter on.
    fn all_conversations(
        &self,
        store: &Store,
    ) -> Result<Vec<(Option<DateTime<Utc>>, Value)>, Failure> {
        self.conversations_with(store, None)
    }

    /// With a team only its channels, also those that another team shares with it.
    fn conversations_with(
        &self,
        store: &Store,
        only_team: Option<&str>,
    ) -> Result<Vec<(Option<DateTime<Utc>>, Value)>, Failure> {
        let policy = self.policy();
        let mut pinned = store.pinned_channel_ids().map_err(Failure::internal)?;
        for folder in store.folders().map_err(Failure::internal)? {
            if folder.kind.to_ascii_lowercase().contains(FAVORITES_KIND) {
                pinned.extend(folder.conversation_ids);
            }
        }
        let mut found: Vec<(Option<DateTime<Utc>>, Value)> = allowed_chats(store, &policy)
            .map_err(Failure::internal)?
            .into_iter()
            .map(|chat| {
                let item = json!({
                    "id": chat.id,
                    "kind": kind_word(chat_kind(&chat)),
                    "title": chat.display_title(),
                    "last_message_at": chat.last_message_at.map(timestamp),
                    "unread": chat.unread,
                    "muted": chat.muted,
                    "pinned": pinned.contains(&chat.id),
                });
                (chat.last_message_at, item)
            })
            .collect();
        let mut sidebar = store.sidebar().map_err(Failure::internal)?;
        if let Some(id) = only_team {
            sidebar.teams.retain(|team| team.team.id == id);
        }
        for (team, channel) in sidebar.channels_once() {
            if !policy.can_read(ConversationKind::Channel, &channel.id) {
                continue;
            }
            let item = json!({
                "id": channel.id,
                "kind": kind_word(ConversationKind::Channel),
                "title": channel.name,
                "team_id": team.team.id,
                "team": team.team.name,
                "last_message_at": channel.last_message_at.map(timestamp),
                "unread": channel.unread,
                "pinned": pinned.contains(&channel.id),
                "hidden": team.hidden || team.hidden_channel_ids.contains(&channel.id),
            });
            found.push((channel.last_message_at, item));
        }
        found.sort_by(|(left, _), (right, _)| right.cmp(left));
        Ok(found)
    }

    fn conversations(&self, asked: ConversationsAsked) -> Answer {
        let store = self.store()?;
        let in_folder: Option<Vec<String>> = match &asked.folder {
            Some(id) => Some(
                store
                    .folders()
                    .map_err(Failure::internal)?
                    .into_iter()
                    .find(|folder| &folder.id == id)
                    .ok_or_else(|| Failure::not_found(format!("no folder {id}")))?
                    .conversation_ids,
            ),
            None => None,
        };
        let title = asked.title.as_deref().map(str::to_lowercase);
        let items = self
            .conversations_with(&store, asked.team.as_deref())?
            .into_iter()
            .map(|(_, item)| item)
            .filter(|item| {
                let text = |field: &str| item[field].as_str().unwrap_or_default();
                asked
                    .kind
                    .as_deref()
                    .is_none_or(|kind| text("kind") == kind)
                    && title
                        .as_deref()
                        .is_none_or(|title| text("title").to_lowercase().contains(title))
                    && (!asked.unread || item["unread"] == true)
                    && asked
                        .team
                        .as_deref()
                        .is_none_or(|team| text("team_id") == team)
                    && in_folder
                        .as_ref()
                        .is_none_or(|ids| ids.iter().any(|id| id == text("id")))
            })
            .collect();
        asked.page.cut(items)
    }

    fn conversation(&self, asked: ConversationAsked) -> Answer {
        let store = self.store()?;
        self.readable(&store, &asked.conversation)?;
        let mut item = self
            .all_conversations(&store)?
            .into_iter()
            .map(|(_, item)| item)
            .find(|item| item["id"] == asked.conversation.as_str())
            .ok_or_else(Failure::conversation)?;
        let people = people_of(&store, &asked.conversation).map_err(Failure::internal)?;
        if people.from_members {
            item["member_count"] = json!(people.entries.len());
        }
        Ok(item)
    }

    fn may_organize(&self) -> Result<(), Failure> {
        if self.policy().organize {
            Ok(())
        } else {
            Err(Failure::new("access_off", ORGANIZE_DISABLED))
        }
    }

    /// One of the sections the user made. The others belong to Teams.
    fn own_folder(&self, id: &str) -> Result<store::FolderRecord, Failure> {
        let folder = self
            .store()?
            .folders()
            .map_err(Failure::internal)?
            .into_iter()
            .find(|folder| folder.id == id)
            .ok_or_else(|| Failure::not_found(format!("no folder {id}")))?;
        if !is_own_folder(&folder.kind) {
            return Err(Failure::argument(
                "this section belongs to Teams, only your own ones can be used here",
            ));
        }
        Ok(folder)
    }

    async fn create_folder(&self, asked: NewFolderAsked) -> Answer {
        self.may_organize()?;
        let title = folder_title(&asked.title)?;
        let store = self.store()?;
        let known: std::collections::HashSet<String> = store
            .folders()
            .map_err(Failure::internal)?
            .into_iter()
            .map(|folder| folder.id)
            .collect();
        let edit = FolderEdit::Create {
            title: title.clone(),
        };
        self.source
            .edit_folders(edit)
            .await
            .map_err(Failure::from_source)?;
        let id = store
            .folders()
            .map_err(Failure::internal)?
            .into_iter()
            .find(|folder| folder.name == title && !known.contains(&folder.id))
            .map(|folder| folder.id);
        Ok(json!({"id": id, "title": title}))
    }

    async fn set_folder(&self, asked: FolderSetAsked) -> Answer {
        self.may_organize()?;
        if asked.title.is_none() && asked.position.is_none() {
            return Err(Failure::argument(
                "name what changes: --title or --position",
            ));
        }
        let folder = self.own_folder(&asked.folder)?;
        // Everything is checked before anything changes, so a bad position
        // does not leave a rename behind.
        let title = asked.title.as_deref().map(folder_title).transpose()?;
        let target = match asked.position {
            Some(position) => {
                let folders = self.store()?.folders().map_err(Failure::internal)?;
                let target = position
                    .checked_sub(1)
                    .and_then(|index| folders.get(index))
                    .ok_or_else(|| {
                        Failure::argument(format!(
                            "there are {} sections, so --position goes from 1 to {}",
                            folders.len(),
                            folders.len()
                        ))
                    })?;
                Some(target.id.clone())
            }
            None => None,
        };
        if let Some(title) = &title {
            let edit = FolderEdit::Rename {
                folder_id: folder.id.clone(),
                title: title.clone(),
            };
            self.source
                .edit_folders(edit)
                .await
                .map_err(Failure::from_source)?;
        }
        if let Some(target_folder_id) = target
            && target_folder_id != folder.id
        {
            let edit = FolderEdit::Move {
                folder_id: folder.id.clone(),
                target_folder_id,
            };
            self.source
                .edit_folders(edit)
                .await
                .map_err(Failure::from_source)?;
        }
        let mut item = json!({"id": asked.folder, "title": title.unwrap_or(folder.name)});
        if asked.position.is_some() {
            // The target came from the stored order, which can be behind
            // Teams, so the section can land elsewhere. The move stored
            // the new order: report where it stands now.
            let folders = self.store()?.folders().map_err(Failure::internal)?;
            let index = folders.iter().position(|it| it.id == folder.id);
            item["position"] = json!(index.map(|index| index + 1));
        }
        Ok(item)
    }

    async fn delete_folder(&self, asked: FolderAsked) -> Answer {
        self.may_organize()?;
        let folder = self.own_folder(&asked.folder)?;
        let edit = FolderEdit::Delete {
            folder_id: folder.id.clone(),
        };
        self.source
            .edit_folders(edit)
            .await
            .map_err(Failure::from_source)?;
        Ok(json!({"id": folder.id, "title": folder.name}))
    }

    /// What the user typed and did not send. Reading it needs the same right as changing it: they
    /// may never have meant to show it to anyone.
    fn typed_draft(&self, conversation: &str) -> Result<DraftInfo, Failure> {
        self.may_organize()?;
        self.readable(self.store()?.as_ref(), conversation)?;
        self.source
            .draft(conversation)
            .map_err(Failure::from_source)?
            .ok_or_else(|| Failure::not_found("no draft in this conversation".to_owned()))
    }

    fn draft(&self, asked: DraftAsked) -> Answer {
        let draft = self.typed_draft(&asked.conversation)?;
        Ok(json!({
            "conversation_id": asked.conversation,
            "text": draft.text,
            "updated_at": timestamp(draft.updated_at),
            "has_more": draft.has_more,
        }))
    }

    fn set_draft(&self, asked: DraftTextAsked) -> Answer {
        self.may_organize()?;
        let store = self.store()?;
        self.readable(&store, &asked.conversation)?;
        let text = asked.text.trim();
        if text.is_empty() {
            return Err(Failure::argument(
                "the draft needs a text, use draft delete to remove it",
            ));
        }
        if text.chars().count() > MAX_PROPOSAL_CHARACTERS {
            return Err(Failure::argument(format!(
                "the draft may have at most {MAX_PROPOSAL_CHARACTERS} characters"
            )));
        }
        let known = self
            .source
            .draft(&asked.conversation)
            .map_err(Failure::from_source)?;
        if known.is_some_and(|draft| draft.has_more) {
            return Err(Failure::argument(
                "the draft there has pictures, files, a quote or a subject. Change it in the app, or remove it with draft delete first",
            ));
        }
        let (mentions, not_mentioned) =
            mentions_in(self.source.as_ref(), &store, &asked.conversation, text)
                .map_err(Failure::argument)?;
        self.source
            .replace_draft(&asked.conversation, Some((text, &mentions)))
            .map_err(Failure::from_source)?;
        self.hub.typed_draft_changed();
        let mut item = json!({"conversation_id": asked.conversation});
        if !not_mentioned.is_empty() {
            item["not_mentioned"] = json!(not_mentioned);
        }
        Ok(item)
    }

    fn delete_draft(&self, asked: DraftAsked) -> Answer {
        self.typed_draft(&asked.conversation)?;
        self.source
            .replace_draft(&asked.conversation, None)
            .map_err(Failure::from_source)?;
        self.hub.typed_draft_changed();
        Ok(json!({"conversation_id": asked.conversation}))
    }

    /// Changes only the user's own list, so there is no review.
    async fn change_list(&self, asked: ListChangeAsked) -> Answer {
        self.may_organize()?;
        if asked.folder.is_some() && asked.pinned == Some(true) {
            return Err(Failure::argument(
                "a conversation is pinned or in a section, not both",
            ));
        }
        let folder = match asked.folder.as_deref() {
            None => None,
            Some(NO_FOLDER) => Some(None),
            Some(folder) => Some(Some(self.own_folder(folder)?.id)),
        };
        let store = self.store()?;
        let id = asked.conversation.as_str();
        let stored = conversation_kind(&store, id).map_err(Failure::internal)?;
        let kind = match stored {
            Some(_) => self.readable(&store, id)?,
            // A hidden chat is no longer in the store.
            None if asked.hidden == Some(false) || is_one_on_one_chat_id(id) => {
                let kind = ConversationKind::Chat;
                if !self.policy().can_read(kind, id) {
                    return Err(Failure::conversation());
                }
                kind
            }
            None => return Err(Failure::conversation()),
        };
        let channel = kind == ConversationKind::Channel;
        if channel && asked.muted.is_some() {
            return Err(Failure::argument("a channel cannot be muted"));
        }
        if asked.hidden == Some(true) && asked.pinned == Some(true) {
            return Err(Failure::argument("a pinned conversation cannot be hidden"));
        }
        if channel && asked.hidden == Some(true) && asked.pinned.is_none() {
            let pinned = store.pinned_channel_ids().map_err(Failure::internal)?;
            if pinned.iter().any(|pinned| pinned == id) {
                return Err(Failure::argument(
                    "a pinned channel cannot be hidden, add --pinned off",
                ));
            }
        }
        if !channel && asked.read == Some(true) {
            return Err(Failure::argument(READ_IN_APP));
        }
        if channel && asked.read == Some(false) {
            return Err(Failure::argument("a channel cannot be marked as unread"));
        }
        // Shown again first and hidden last: the other two need the chat in the list.
        let changes = [
            (asked.hidden == Some(false)).then_some(ListChange::Hidden(false)),
            asked.pinned.map(ListChange::Pinned),
            folder.map(ListChange::Folder),
            asked.muted.map(ListChange::Muted),
            asked.read.map(ListChange::Read),
            (asked.hidden == Some(true)).then_some(ListChange::Hidden(true)),
        ];
        let mut done = json!({"id": id});
        for change in changes.into_iter().flatten() {
            let (field, value) = match &change {
                ListChange::Pinned(on) => ("pinned", json!(on)),
                ListChange::Muted(on) => ("muted", json!(on)),
                ListChange::Hidden(on) => ("hidden", json!(on)),
                ListChange::Read(on) => ("read", json!(on)),
                ListChange::Folder(folder) => ("folder", json!(folder)),
            };
            self.source
                .change_list(id, kind, change)
                .await
                .map_err(Failure::from_source)?;
            done[field] = value;
        }
        if done.as_object().is_some_and(|fields| fields.len() == 1) {
            return Err(Failure::argument("nothing to change"));
        }
        Ok(done)
    }

    /// The members of a group chat that may be changed here.
    fn managed(
        &self,
        conversation: &str,
    ) -> Result<std::collections::HashMap<String, String>, Failure> {
        let policy = self.policy();
        if !policy.manage {
            return Err(Failure::new("access_off", MANAGE_DISABLED));
        }
        let store = self.store()?;
        let kind = self.readable(&store, conversation)?;
        let chat = store.chat(conversation).map_err(Failure::internal)?;
        match chat {
            Some(chat)
                if kind == ConversationKind::Chat
                    && policy.can_manage(kind, conversation)
                    && chat.kind.eq_ignore_ascii_case("group") =>
            {
                Ok(chat
                    .members
                    .into_iter()
                    .filter_map(|member| Some((member.user_id?, member.display_name)))
                    .collect())
            }
            _ => Err(Failure::argument("this works for group chats only")),
        }
    }

    /// Everybody in the chat notices these, so they always wait for the user, also when the
    /// review of messages is off.
    fn propose(&self, conversation: String, change: ReviewedChange) -> Answer {
        let since = self.hub.last_seq();
        let proposal = self
            .hub
            .propose_change(conversation, change, Some(AGENT.to_owned()))
            .map_err(|error| Failure::new("unavailable", error))?;
        Ok(json!({"proposal_id": proposal.id, "state": "pending", "since": since}))
    }

    fn rename(&self, asked: RenameAsked) -> Answer {
        self.managed(&asked.conversation)?;
        let title = chat_title(&asked.title)?;
        self.propose(asked.conversation, ReviewedChange::Rename(title))
    }

    fn create_chat(&self, asked: CreateChatAsked) -> Answer {
        if !self.policy().manage {
            return Err(Failure::new("access_off", MANAGE_DISABLED));
        }
        let known = self.known_people()?;
        let people = self.named(asked.people, |id| {
            if self.is_me(id) {
                return Err(Failure::argument("you are in the chat anyway"));
            }
            Ok(known.get(id).map(|person| person.name.clone()))
        })?;
        let title = asked.title.as_deref().map(chat_title).transpose()?;
        if people.len() == 1 {
            if title.is_some() {
                return Err(Failure::argument("only a group has a title"));
            }
            if let Some(chat) = known
                .get(&people[0].user_id)
                .and_then(|one| one.chat_id.as_ref())
            {
                return Err(Failure::argument(format!(
                    "you have a chat with this person already: {chat}"
                )));
            }
        }
        self.propose(String::new(), ReviewedChange::NewChat { people, title })
    }

    fn pin_message(&self, asked: MessageChangeAsked, pinned: bool) -> Answer {
        if asked.read.is_some() || asked.saved.is_some() || asked.followed.is_some() {
            return Err(Failure::argument(
                "--pinned waits for you in the app, so change the rest in another command",
            ));
        }
        if !self.policy().manage {
            return Err(Failure::new("access_off", MANAGE_DISABLED));
        }
        let store = self.store()?;
        if self.readable(&store, &asked.conversation)? != ConversationKind::Chat {
            return Err(Failure::argument("this works for chats only"));
        }
        let message = store
            .messages_by_id(&asked.conversation, std::slice::from_ref(&asked.message))
            .map_err(Failure::internal)?
            .remove(&asked.message)
            .filter(|message| !message.deleted)
            .ok_or_else(|| Failure::not_found(format!("no message {}", asked.message)))?;
        let text = store::plain_text(&message.body_html);
        let change = ReviewedChange::PinMessage {
            message_id: asked.message,
            preview: text.chars().take(MAX_PIN_PREVIEW).collect(),
            pinned,
        };
        self.propose(asked.conversation, change)
    }

    fn leave(&self, asked: LeaveAsked) -> Answer {
        self.managed(&asked.conversation)?;
        self.propose(asked.conversation, ReviewedChange::Leave)
    }

    fn clear_history(&self, asked: LeaveAsked) -> Answer {
        if !self.policy().manage {
            return Err(Failure::new("access_off", MANAGE_DISABLED));
        }
        let store = self.store()?;
        if self.readable(&store, &asked.conversation)? != ConversationKind::Chat {
            return Err(Failure::argument("this works for chats only"));
        }
        self.propose(asked.conversation, ReviewedChange::ClearHistory)
    }

    fn add_members(&self, asked: MemberChangeAsked) -> Answer {
        let members = self.managed(&asked.conversation)?;
        let known = self.known_people()?;
        let people = self.named(asked.people, |id| {
            if members.contains_key(id) {
                return Err(Failure::argument(format!("{id} is in this chat already")));
            }
            let person = known.get(id);
            Ok(person.map(|person| person.name.clone()))
        })?;
        self.propose(asked.conversation, ReviewedChange::AddPeople(people))
    }

    fn remove_members(&self, asked: MemberChangeAsked) -> Answer {
        let members = self.managed(&asked.conversation)?;
        let people = self.named(asked.people, |id| {
            if self.is_me(id) {
                return Err(Failure::argument("use conversation leave for yourself"));
            }
            Ok(members.get(id).cloned())
        })?;
        self.propose(asked.conversation, ReviewedChange::RemovePeople(people))
    }

    fn named(
        &self,
        ids: Vec<String>,
        name_of: impl Fn(&str) -> Result<Option<String>, Failure>,
    ) -> Result<Vec<ProposalMention>, Failure> {
        if !(1..=MAX_PRESENCE_PEOPLE).contains(&ids.len()) {
            return Err(Failure::argument(format!(
                "name 1 to {MAX_PRESENCE_PEOPLE} people"
            )));
        }
        let mut seen = std::collections::HashSet::new();
        ids.into_iter()
            .filter(|id| seen.insert(id.clone()))
            .map(|id| {
                let name =
                    name_of(&id)?.ok_or_else(|| Failure::not_found(format!("no person {id}")))?;
                Ok(ProposalMention { user_id: id, name })
            })
            .collect()
    }

    /// The sections of the chat list, with how many allowed conversations are in each.
    fn folders(&self, asked: Page) -> Answer {
        let store = self.store()?;
        let allowed: std::collections::HashSet<String> = self
            .all_conversations(&store)?
            .into_iter()
            .filter_map(|(_, item)| item["id"].as_str().map(str::to_owned))
            .collect();
        let items = store
            .folders()
            .map_err(Failure::internal)?
            .into_iter()
            .map(|folder| {
                let count = folder
                    .conversation_ids
                    .iter()
                    .filter(|id| allowed.contains(*id))
                    .count();
                json!({
                    "id": folder.id,
                    "title": folder.name,
                    "conversation_count": count,
                    "own": is_own_folder(&folder.kind),
                })
            })
            .collect();
        asked.cut(items)
    }

    fn teams(&self, asked: Page) -> Answer {
        let policy = self.policy();
        let teams = self.store()?.sidebar_teams().map_err(Failure::internal)?;
        let items = teams
            .into_iter()
            .filter_map(|team| {
                let channels = team
                    .channels
                    .iter()
                    .filter(|channel| policy.can_read(ConversationKind::Channel, &channel.id))
                    .count();
                (channels > 0).then(|| {
                    json!({
                        "id": team.team.id,
                        "title": team.team.name,
                        "hidden": team.hidden,
                        "channel_count": channels,
                    })
                })
            })
            .collect();
        asked.cut(items)
    }

    /// Changes only the user's own list, so there is no review.
    async fn set_team(&self, asked: TeamSetAsked) -> Answer {
        self.may_organize()?;
        let policy = self.policy();
        let known = self
            .store()?
            .sidebar()
            .map_err(Failure::internal)?
            .teams
            .into_iter()
            .any(|team| {
                team.team.id == asked.team
                    && team
                        .channels
                        .iter()
                        .any(|channel| policy.can_read(ConversationKind::Channel, &channel.id))
            });
        if !known {
            return Err(Failure::not_found(
                "team not found or not allowed (allow one of its channels in Rusty Teams Settings > MCP and CLI)",
            ));
        }
        self.source
            .set_team_shown(&asked.team, !asked.hidden)
            .await
            .map_err(Failure::from_source)?;
        Ok(json!({"id": asked.team, "hidden": asked.hidden}))
    }

    /// Of a channel only the people who wrote in it are known here.
    async fn members(&self, asked: MembersAsked) -> Answer {
        let store = self.store()?;
        let kind = self.readable(&store, &asked.conversation)?;
        if asked.presence && kind == ConversationKind::Channel {
            return Err(Failure::argument("--presence works for chats only"));
        }
        let me = self.source.me_id();
        let items = people_of(&store, &asked.conversation)
            .map_err(Failure::internal)?
            .entries
            .into_iter()
            .map(|(id, name)| {
                let own = me.as_deref().is_some_and(|me| me.eq_ignore_ascii_case(&id));
                json!({"id": id, "name": name, "me": own})
            })
            .collect();
        let mut page = asked.page.cut(items)?;
        if asked.presence
            && let Some(items) = page["items"].as_array_mut()
        {
            for people in items.chunks_mut(MAX_PRESENCE_PEOPLE) {
                self.add_presence(&asked.conversation, people).await?;
            }
        }
        Ok(page)
    }

    async fn add_presence(&self, conversation: &str, people: &mut [Value]) -> Result<(), Failure> {
        // The list can also name people who left, and Teams is only asked about members.
        let members: std::collections::HashSet<String> = self
            .store()?
            .chat(conversation)
            .map_err(Failure::internal)?
            .into_iter()
            .flat_map(|chat| chat.members)
            .filter_map(|member| member.user_id)
            .collect();
        let ids: Vec<String> = people
            .iter()
            .filter_map(|person| person["id"].as_str())
            .filter(|id| members.contains(*id))
            .map(str::to_owned)
            .collect();
        if ids.is_empty() {
            return Ok(());
        }
        let found = self
            .tools
            .get_presence(Parameters(GetPresenceParams {
                conversation_id: conversation.to_owned(),
                people: ids,
            }))
            .await
            .map_err(Failure::from_tool)?;
        let found: Value = serde_json::from_str(&found).map_err(Failure::internal)?;
        for person in people {
            let known = found["people"]
                .as_array()
                .and_then(|found| found.iter().find(|known| known["user_id"] == person["id"]));
            person["availability"] = known.map_or(Value::Null, |it| it["availability"].clone());
            person["activity"] = known.map_or(Value::Null, |it| it["activity"].clone());
        }
        Ok(())
    }

    /// By id. The directory of the organization is not part of what the settings allow, so these
    /// are the members of allowed chats only.
    fn known_people(&self) -> Result<BTreeMap<String, KnownPerson>, Failure> {
        let store = self.store()?;
        let mut people = BTreeMap::new();
        for chat in allowed_chats(&store, &self.policy()).map_err(Failure::internal)? {
            let direct = is_one_on_one_chat_id(&chat.id);
            for member in chat.members {
                let Some(id) = member.user_id else {
                    continue;
                };
                let person = people.entry(id).or_insert_with(|| KnownPerson {
                    name: member.display_name.clone(),
                    chat_id: None,
                });
                if person.name.trim().is_empty() {
                    person.name = member.display_name;
                }
                if direct && person.chat_id.is_none() {
                    person.chat_id = Some(chat.id.clone());
                }
            }
        }
        Ok(people)
    }

    fn is_me(&self, id: &str) -> bool {
        (self.source.me_id()).is_some_and(|me| me.eq_ignore_ascii_case(id))
    }

    fn people(&self, asked: PeopleAsked) -> Answer {
        let query = asked.query.to_lowercase();
        let words: Vec<&str> = query.split_whitespace().collect();
        if words.is_empty() {
            return Err(Failure::argument("the search needs a name"));
        }
        let mut found: Vec<(String, KnownPerson)> = self
            .known_people()?
            .into_iter()
            .filter(|(_, person)| {
                let name = person.name.to_lowercase();
                words.iter().all(|word| name.contains(word))
            })
            .collect();
        found.sort_by_key(|(_, person)| person.name.to_lowercase());
        let items = found
            .into_iter()
            .map(|(id, person)| {
                let me = self.is_me(&id);
                json!({
                    "id": id,
                    "name": person.name,
                    "me": me,
                    // The user is a member of all of them.
                    "chat_id": person.chat_id.filter(|_| !me),
                })
            })
            .collect();
        asked.page.cut(items)
    }

    fn known_name(&self, id: &str) -> Result<Option<String>, Failure> {
        match self.known_people()?.remove(id) {
            Some(person) => Ok(Some(person.name)),
            None if self.is_me(id) => Ok(None),
            None => Err(Failure::not_found(format!("no person {id}"))),
        }
    }

    async fn person(&self, asked: PersonAsked) -> Answer {
        let id = match asked.person.as_str() {
            "me" => (self.source.me_id())
                .ok_or_else(|| Failure::from_source(SourceError::NotConnected))?,
            _ => asked.person,
        };
        self.known_name(&id)?;
        let details = tokio::time::timeout(REFRESH_TIMEOUT, self.source.person(&id))
            .await
            .map_err(|_| Failure::new("unavailable", "the profile lookup timed out"))?
            .map_err(Failure::from_source)?;
        // The user may have changed the settings meanwhile.
        let name = self.known_name(&id)?;
        let mut item = json!({"id": id, "name": name, "me": self.is_me(&id)});
        let details = serde_json::to_value(details).map_err(Failure::internal)?;
        if let (Some(item), Value::Object(details)) = (item.as_object_mut(), details) {
            item.extend(details);
        }
        Ok(item)
    }

    async fn keep_person(&self, asked: KeepPersonAsked) -> Answer {
        self.may_organize()?;
        if asked.followed.is_none() && asked.speed_dial.is_none() {
            return Err(Failure::argument("nothing to change"));
        }
        let person = self.known_people()?.remove(&asked.person);
        if self.is_me(&asked.person) {
            return Err(Failure::argument("this is you"));
        }
        let person =
            person.ok_or_else(|| Failure::not_found(format!("no person {}", asked.person)))?;
        let keep = AppRequest::KeepPerson {
            user_id: asked.person.clone(),
            name: person.name,
            followed: asked.followed,
            speed_dial: asked.speed_dial,
        };
        self.ask_app(keep).await?;
        Ok(json!({
            "id": asked.person,
            "followed": asked.followed,
            "speed_dial": asked.speed_dial,
        }))
    }

    fn tabs(&self, asked: TabsAsked) -> Answer {
        let store = self.store()?;
        if self.readable(&store, &asked.conversation)? != ConversationKind::Channel {
            return Err(Failure::argument("only channels have tabs"));
        }
        let tabs = (store.channel_tabs(&asked.conversation)).map_err(Failure::internal)?;
        let items = tabs
            .into_iter()
            .map(|tab| json!({"id": tab.tab_id, "title": tab.name, "url": tab.open_url}))
            .collect();
        asked.page.cut(items)
    }

    fn may_set_status(&self) -> Result<(), Failure> {
        if self.policy().status {
            Ok(())
        } else {
            Err(Failure::new("access_off", STATUS_DISABLED))
        }
    }

    fn set_presence(&self, asked: SetPresenceAsked) -> Answer {
        self.may_set_status()?;
        let message = asked.message.map(|text| text.trim().to_owned());
        if message.as_ref().is_some_and(String::is_empty) {
            return Err(Failure::argument(
                "the message is empty, use presence clear to remove it",
            ));
        }
        if (message.as_ref()).is_some_and(|text| text.chars().count() > MAX_STATUS_MESSAGE) {
            return Err(Failure::argument(format!(
                "the message may have at most {MAX_STATUS_MESSAGE} characters"
            )));
        }
        if asked.status.is_none() && message.is_none() && asked.location.is_none() {
            return Err(Failure::argument("nothing to change"));
        }
        if let Some(seconds) = asked.for_seconds {
            if asked.status.is_none() && message.is_none() {
                return Err(Failure::argument(
                    "--for is for a status or a message, a place counts for today",
                ));
            }
            if !(1..=MAX_STATUS_SECONDS).contains(&seconds) {
                return Err(Failure::argument("--for is too long"));
            }
        }
        let change = StatusChange {
            availability: asked.status,
            message,
            at_office: asked.location.map(|place| place == Place::Office),
            for_seconds: asked.for_seconds,
        };
        self.propose(String::new(), ReviewedChange::SetStatus(change))
    }

    async fn absence(&self) -> Answer {
        self.may_set_status()?;
        let absence = self.source.absence().await.map_err(Failure::from_source)?;
        Ok(json!({
            "enabled": absence.enabled,
            "reply": absence.reply,
            "external_reply": absence.external_reply,
            "since": absence.since.map(timestamp),
            "until": absence.until.map(timestamp),
        }))
    }

    fn set_absence(&self, asked: SetAbsenceAsked) -> Answer {
        self.may_set_status()?;
        let text = |text: String| {
            let text = text.trim().to_owned();
            if text.is_empty() || text.chars().count() > MAX_PROPOSAL_CHARACTERS {
                return Err(Failure::argument(format!(
                    "a reply needs 1 to {MAX_PROPOSAL_CHARACTERS} characters"
                )));
            }
            Ok(text)
        };
        let now = Utc::now();
        let window = match (asked.since, asked.until) {
            (None, None) => None,
            (Some(_), None) => return Err(Failure::argument("--since needs --until")),
            (since, Some(until)) => Some((since.unwrap_or(now), until)),
        };
        if window.is_some_and(|(since, until)| until <= since || until <= now) {
            return Err(Failure::argument(
                "--until must be in the future and after --since",
            ));
        }
        let change = AbsenceChange {
            reply: text(asked.reply)?,
            external_reply: asked.external_reply.map(text).transpose()?,
            window,
        };
        self.propose(String::new(), ReviewedChange::SetAbsence(change))
    }

    fn clear_absence(&self) -> Answer {
        self.may_set_status()?;
        self.propose(String::new(), ReviewedChange::ClearAbsence)
    }

    fn clear_presence(&self) -> Answer {
        self.may_set_status()?;
        self.propose(String::new(), ReviewedChange::ResetStatus)
    }

    /// Without people it is the user's own.
    async fn presence(&self, asked: PresenceAsked) -> Answer {
        let mut ids = asked.people;
        if ids.is_empty() {
            let me = self.source.me_id();
            ids.push(me.ok_or_else(|| Failure::from_source(SourceError::NotConnected))?);
        }
        let mut seen = std::collections::HashSet::new();
        ids.retain(|id| seen.insert(id.clone()));
        if ids.len() > MAX_PRESENCE_PEOPLE {
            return Err(Failure::argument(format!(
                "ask for at most {MAX_PRESENCE_PEOPLE} people"
            )));
        }
        let names = || {
            let known = self.known_people()?;
            ids.iter()
                .map(|id| match known.get(id) {
                    Some(person) => Ok(Some(person.name.clone())),
                    None if self.is_me(id) => Ok(None),
                    None => Err(Failure::not_found(format!("no person {id}"))),
                })
                .collect::<Result<Vec<_>, _>>()
        };
        names()?;
        let found = tokio::time::timeout(REFRESH_TIMEOUT, self.source.presences(&ids))
            .await
            .map_err(|_| Failure::new("unavailable", "presence lookup timed out"))?
            .map_err(Failure::from_source)?;
        // The user may have changed the settings meanwhile.
        let items: Vec<Value> = names()?
            .into_iter()
            .zip(&ids)
            .map(|(name, id)| {
                let known = found.iter().find(|known| known.user_id == *id);
                json!({
                    "id": id,
                    "name": name,
                    "me": self.is_me(id),
                    "availability": known.map(|known| &known.availability),
                    "activity": known.and_then(|known| known.activity.as_ref()),
                })
            })
            .collect();
        Ok(json!({"items": items, "next_cursor": null}))
    }

    async fn messages(&self, asked: MessagesAsked) -> Answer {
        let special = [asked.saved, asked.pinned, asked.scheduled];
        if special.contains(&true) {
            let several = special.iter().filter(|asked| **asked).count() > 1;
            if several || asked.thread.is_some() || asked.unread {
                return Err(Failure::argument(
                    "--saved, --pinned and --state scheduled cannot be combined with each other, --thread or --unread",
                ));
            }
            return if asked.saved {
                self.saved(asked).await
            } else if asked.pinned {
                self.pinned(asked).await
            } else {
                self.scheduled(asked).await
            };
        }
        let Some(conversation) = asked.conversation.clone() else {
            return self.recent(asked).await;
        };
        if asked.unread {
            return Err(Failure::argument(
                "--unread only works without a conversation",
            ));
        }
        let mut incomplete = false;
        if let Some(since) = asked.since
            && asked.page.cursor.is_none()
        {
            let refresh = self.tools.refresh_conversation(&conversation, since);
            incomplete = !refresh.await.map_err(Failure::from_tool)?;
        }
        let page = self
            .tools
            .read_messages(Parameters(ReadMessagesParams {
                conversation_id: conversation,
                limit: Some(asked.page.limit()),
                before_message_id: asked.page.cursor.clone(),
                thread_root_id: asked.thread.clone(),
            }))
            .await
            .map_err(Failure::from_tool)?;
        let mut page: Value = serde_json::from_str(&page).map_err(Failure::internal)?;
        let mut next = page["next_before_message_id"].take();
        let messages = match page["messages"].take() {
            Value::Array(messages) => messages,
            _ => Vec::new(),
        };
        let passed_since = asked.since.is_some_and(|since| {
            messages
                .first()
                .and_then(time_of)
                .is_some_and(|oldest| oldest < since)
        });
        if passed_since {
            next = Value::Null;
        }
        let items: Vec<Value> = messages
            .into_iter()
            .rev()
            .filter(|message| {
                time_of(message).is_none_or(|time| in_window(time, asked.since, asked.until))
            })
            .map(renamed)
            .collect();
        let mut list = json!({"items": items, "next_cursor": next});
        if incomplete {
            list["incomplete"] = json!(true);
        }
        Ok(list)
    }

    async fn saved(&self, asked: MessagesAsked) -> Answer {
        let store = self.store()?;
        if let Some(conversation) = &asked.conversation {
            self.readable(&store, conversation)?;
        }
        let saved = self
            .source
            .saved_messages()
            .await
            .map_err(Failure::from_source)?;
        let titles = self.titles(&store)?;
        let items = saved
            .into_iter()
            .filter(|message| {
                asked
                    .conversation
                    .as_ref()
                    .is_none_or(|asked| *asked == message.conversation_id)
            })
            .filter_map(|message| {
                let title = titles.get(&message.conversation_id)?;
                // Teams names a message by the milliseconds of its time.
                let time = message
                    .message_id
                    .parse()
                    .ok()
                    .and_then(DateTime::from_timestamp_millis);
                time.is_none_or(|time| in_window(time, asked.since, asked.until))
                    .then(|| {
                        json!({
                            "id": message.message_id,
                            "conversation_id": message.conversation_id,
                            "conversation": title,
                            "thread_root_id": message.root_id,
                            "sender": message.sender,
                            "sender_id": message.sender_id,
                            "time": time.map(timestamp),
                            "saved_at": timestamp(message.saved_at),
                            "snippet": message.preview,
                        })
                    })
            })
            .collect();
        asked.page.cut(items)
    }

    /// What the user scheduled, the next one first.
    async fn scheduled(&self, asked: MessagesAsked) -> Answer {
        let store = self.store()?;
        if let Some(conversation) = &asked.conversation {
            self.readable(&store, conversation)?;
        }
        let mut scheduled = self
            .source
            .scheduled_messages()
            .await
            .map_err(Failure::from_source)?;
        scheduled.sort_by_key(|message| message.send_at);
        let titles = self.titles(&store)?;
        let items = scheduled
            .into_iter()
            .filter(|message| {
                asked
                    .conversation
                    .as_ref()
                    .is_none_or(|asked| *asked == message.conversation_id)
            })
            .filter(|message| in_window(message.send_at, asked.since, asked.until))
            .filter_map(|message| {
                let title = titles.get(&message.conversation_id)?;
                Some(json!({
                    "id": message.id,
                    "conversation_id": message.conversation_id,
                    "conversation": title,
                    "thread_root_id": message.thread_root_id,
                    "time": timestamp(message.send_at),
                    "text": message.text,
                    "delivery_state": message.delivery_state,
                }))
            })
            .collect();
        asked.page.cut(items)
    }

    async fn pinned(&self, asked: MessagesAsked) -> Answer {
        let Some(conversation) = &asked.conversation else {
            return Err(Failure::argument("--pinned needs a conversation"));
        };
        let store = self.store()?;
        self.readable(&store, conversation)?;
        let ids = self
            .source
            .pinned_messages(conversation)
            .await
            .map_err(Failure::from_source)?;
        // Asked again: the access can change while Teams answers.
        let kind = self.readable(&store, conversation)?;
        let mut messages: Vec<_> = store
            .messages_by_id(conversation, &ids)
            .map_err(Failure::internal)?
            .into_values()
            .filter(|message| !message.deleted)
            .filter(|message| in_window(message.created_at, asked.since, asked.until))
            .collect();
        messages.sort_by_key(|message| std::cmp::Reverse(message.created_at));
        let me = self.source.me_id();
        let items = messages
            .into_iter()
            .map(|message| {
                let view = message_view(self.source.as_ref(), me.as_deref(), message, kind);
                serde_json::to_value(view)
                    .map(renamed)
                    .map_err(Failure::internal)
            })
            .collect::<Result<_, _>>()?;
        asked.page.cut(items)
    }

    async fn recent(&self, asked: MessagesAsked) -> Answer {
        if asked.thread.is_some() {
            return Err(Failure::argument("--thread needs a conversation"));
        }
        let deadline = tokio::time::Instant::now() + LOADING_LIMIT;
        let (mut page, refreshed) = loop {
            let params = RecentMessagesParams {
                since: asked.since,
                limit: Some(asked.page.limit()),
                unread_only: Some(asked.unread),
                kinds: None,
                cursor: asked.page.cursor.clone(),
            };
            let page = self.tools.recent_page(params).await;
            let (page, refreshed) = page.map_err(Failure::from_tool)?;
            if !refreshed.more || tokio::time::Instant::now() >= deadline {
                break (page, refreshed);
            }
        };
        let items: Vec<Value> = match page["messages"].take() {
            Value::Array(messages) => messages
                .into_iter()
                .filter(|message| {
                    time_of(message).is_none_or(|time| in_window(time, None, asked.until))
                })
                .map(renamed)
                .collect(),
            _ => Vec::new(),
        };
        let mut list = json!({"items": items, "next_cursor": page["next_cursor"].take()});
        if refreshed.incomplete() {
            list["incomplete"] = json!(true);
        }
        Ok(list)
    }

    async fn message_with_link(&self, asked: MessageAsked) -> Answer {
        let (conversation, message) = (asked.conversation.clone(), asked.message.clone());
        let mut item = self.message(asked)?;
        if let Ok(link) = self.source.message_link(&conversation, &message).await {
            item["link"] = json!(link);
        }
        Ok(item)
    }

    fn titles(&self, store: &Store) -> Result<std::collections::HashMap<String, Value>, Failure> {
        Ok(self
            .all_conversations(store)?
            .into_iter()
            .filter_map(|(_, item)| Some((item["id"].as_str()?.to_owned(), item["title"].clone())))
            .collect())
    }

    /// The user's Activity, as far as it is about allowed conversations.
    fn allowed_activity(&self) -> Result<Vec<(ActivityInfo, Value)>, Failure> {
        let store = self.store()?;
        let titles = self.titles(&store)?;
        Ok(self
            .source
            .activity()
            .map_err(Failure::from_source)?
            .into_iter()
            .filter_map(|entry| {
                let title = titles.get(&entry.conversation_id)?.clone();
                Some((entry, title))
            })
            .collect())
    }

    fn activities(&self, asked: ActivitiesAsked) -> Answer {
        let items = self
            .allowed_activity()?
            .into_iter()
            .filter(|(entry, _)| !asked.unread || !entry.read)
            .map(|(entry, title)| {
                json!({
                    "id": entry.id,
                    "kind": entry.kind,
                    "conversation_id": entry.conversation_id,
                    "conversation": title,
                    "message_id": entry.message_id,
                    "sender": entry.sender,
                    "sender_id": entry.sender_id,
                    "time": timestamp(entry.time),
                    "snippet": entry.preview,
                    "emojis": entry.emojis,
                    "count": entry.count,
                    "read": entry.read,
                })
            })
            .collect();
        asked.page.cut(items)
    }

    async fn read_activity(&self, asked: ActivityAsked) -> Answer {
        self.may_organize()?;
        let id = asked.activity.as_str();
        if !(self.allowed_activity()?.iter()).any(|(entry, _)| entry.id == id) {
            return Err(Failure::not_found(format!("no activity {id}")));
        }
        self.source
            .mark_activity_read(id)
            .await
            .map_err(Failure::from_source)?;
        Ok(json!({"id": id, "read": true}))
    }

    async fn change_message(&self, asked: MessageChangeAsked) -> Answer {
        if let Some(pinned) = asked.pinned {
            return self.pin_message(asked, pinned);
        }
        self.may_organize()?;
        if asked.read == Some(true) {
            return Err(Failure::argument(READ_IN_APP));
        }
        let mut done = json!({"id": asked.message, "conversation_id": asked.conversation});
        if asked.read == Some(false) {
            self.unread_from(&asked.conversation, &asked.message)
                .await?;
            done["read"] = json!(false);
        }
        if let Some(saved) = asked.saved {
            self.save_message(&asked, saved).await?;
            done["saved"] = json!(saved);
        }
        if let Some(followed) = asked.followed {
            self.follow_post(&asked, followed).await?;
            done["followed"] = json!(followed);
        }
        if asked.read.is_none() && asked.saved.is_none() && asked.followed.is_none() {
            return Err(Failure::argument("nothing to change"));
        }
        Ok(done)
    }

    async fn unread_from(&self, conversation: &str, message: &str) -> Result<(), Failure> {
        let store = self.store()?;
        if self.readable(&store, conversation)? == ConversationKind::Channel {
            return Err(Failure::argument("a channel cannot be marked as unread"));
        }
        let ids = [message.to_owned()];
        let time = store
            .messages_by_id(conversation, &ids)
            .map_err(Failure::internal)?
            .remove(message)
            .filter(|message| !message.deleted)
            .ok_or_else(|| Failure::not_found(format!("no message {message}")))?
            .created_at;
        self.source
            .mark_unread_from(conversation, time)
            .await
            .map_err(Failure::from_source)
    }

    async fn follow_post(&self, asked: &MessageChangeAsked, followed: bool) -> Result<(), Failure> {
        let store = self.store()?;
        if self.readable(&store, &asked.conversation)? != ConversationKind::Channel {
            return Err(Failure::argument("only posts in a channel can be followed"));
        }
        let post = store
            .messages_by_id(&asked.conversation, std::slice::from_ref(&asked.message))
            .map_err(Failure::internal)?
            .remove(&asked.message)
            .filter(|message| !message.deleted)
            .ok_or_else(|| Failure::not_found(format!("no message {}", asked.message)))?;
        if let Some(root_id) = post.reply_to_id {
            return Err(Failure::argument(format!(
                "this is a reply, follow its post {root_id}"
            )));
        }
        self.source
            .set_post_followed(&asked.conversation, &asked.message, followed)
            .await
            .map_err(Failure::from_source)
    }

    /// Saves a message for later, or takes it off that list. Only the user sees it.
    async fn save_message(&self, asked: &MessageChangeAsked, saved: bool) -> Result<(), Failure> {
        let store = self.store()?;
        let kind = self.readable(&store, &asked.conversation)?;
        let stored = store
            .messages_by_id(&asked.conversation, std::slice::from_ref(&asked.message))
            .map_err(Failure::internal)?
            .remove(&asked.message)
            .filter(|message| !message.deleted);
        let root_id = match stored {
            Some(message) => message
                .reply_to_id
                .filter(|_| kind == ConversationKind::Channel),
            None => {
                // A message saved long ago is often not stored here, but can still be removed.
                let known = self
                    .source
                    .saved_messages()
                    .await
                    .map_err(Failure::from_source)?
                    .into_iter()
                    .find(|saved| {
                        saved.conversation_id == asked.conversation
                            && saved.message_id == asked.message
                    })
                    .ok_or_else(|| Failure::not_found(format!("no message {}", asked.message)))?;
                Some(known.root_id).filter(|root| *root != asked.message)
            }
        };
        self.source
            .set_saved(
                &asked.conversation,
                &asked.message,
                root_id.as_deref(),
                saved,
            )
            .await
            .map_err(Failure::from_source)
    }

    fn message(&self, asked: MessageAsked) -> Answer {
        let store = self.store()?;
        let kind = self.readable(&store, &asked.conversation)?;
        let message = store
            .messages_by_id(&asked.conversation, std::slice::from_ref(&asked.message))
            .map_err(Failure::internal)?
            .remove(&asked.message)
            .filter(|message| !message.deleted)
            .ok_or_else(|| Failure::not_found(format!("no message {}", asked.message)))?;
        let receipt = (kind != ConversationKind::Channel && self.source.receipts_shown())
            .then(|| self.source.read_receipt(&message))
            .flatten();
        let view = message_view(
            self.source.as_ref(),
            self.source.me_id().as_deref(),
            message,
            kind,
        );
        let mut item = renamed(serde_json::to_value(view).map_err(Failure::internal)?);
        item["conversation_id"] = json!(asked.conversation);
        if let Some(receipt) = receipt {
            item["read_receipt"] = json!(receipt);
        }
        Ok(item)
    }

    fn search(&self, asked: SearchAsked) -> Answer {
        let store = self.store()?;
        let mut titles: Vec<(String, Value)> = self
            .all_conversations(&store)?
            .into_iter()
            .filter_map(|(_, item)| Some((item["id"].as_str()?.to_owned(), item["title"].clone())))
            .collect();
        if let Some(conversation) = &asked.conversation {
            titles.retain(|(id, _)| id == conversation);
            if titles.is_empty() {
                return Err(Failure::conversation());
            }
        }
        let ids: Vec<String> = titles.iter().map(|(id, _)| id.clone()).collect();
        let sender = asked.from.as_deref().map(str::to_lowercase);
        let items = store
            .search_messages_in(&asked.query, &ids, MAX_SEARCH_HITS)
            .map_err(Failure::internal)?
            .into_iter()
            .filter(|hit| in_window(hit.created_at, asked.since, asked.until))
            .filter(|hit| {
                sender.as_deref().is_none_or(|sender| {
                    hit.sender_id.as_deref() == asked.from.as_deref()
                        || hit
                            .sender_name
                            .as_deref()
                            .is_some_and(|name| name.to_lowercase().contains(sender))
                })
            })
            .map(|hit| {
                let title = titles
                    .iter()
                    .find(|(id, _)| *id == hit.conversation_id)
                    .map(|(_, title)| title.clone());
                json!({
                    "id": hit.message_id,
                    "conversation_id": hit.conversation_id,
                    "conversation": title,
                    "sender": hit.sender_name,
                    "sender_id": hit.sender_id,
                    "time": timestamp(hit.created_at),
                    "snippet": hit
                        .snippet
                        .replace([store::HIGHLIGHT_START, store::HIGHLIGHT_END], ""),
                })
            })
            .collect();
        asked.page.cut(items)
    }

    fn add_files(&self, asked: AddFilesAsked) -> Answer {
        let store = self.store()?;
        let kind = self.readable(&store, &asked.conversation)?;
        if !self.policy().write {
            return Err(Failure::new("access_off", WRITE_DISABLED));
        }
        if kind != ConversationKind::Channel {
            return Err(Failure::argument(
                "only channels have files of their own, use message send --file in a chat",
            ));
        }
        if asked.files.is_empty() {
            return Err(Failure::argument("name at least one file"));
        }
        let files = asked.files.into_iter().map(|path| FileParams {
            path: Some(path),
            name: None,
            data_base64: None,
        });
        let files = read_files(files.collect(), 0).map_err(Failure::argument)?;
        let channel = (store.channel(&asked.conversation))
            .map_err(Failure::internal)?
            .map(|channel| channel.name)
            .unwrap_or_default();
        let change = ReviewedChange::AddFiles {
            channel_id: asked.conversation,
            channel,
            files,
        };
        self.propose(String::new(), change)
    }

    /// The pictures and files of messages, newest message first. One page looks at `limit`
    /// messages, so it can have more or fewer files than that.
    async fn files(&self, asked: FilesAsked) -> Answer {
        let (messages, next) = match asked.message {
            Some(message) => {
                let item = self.message(MessageAsked {
                    conversation: asked.conversation,
                    message,
                })?;
                (vec![item], Value::Null)
            }
            None => {
                let mut page = self
                    .messages(MessagesAsked {
                        conversation: Some(asked.conversation),
                        thread: None,
                        since: None,
                        until: None,
                        unread: false,
                        saved: false,
                        pinned: false,
                        scheduled: false,
                        page: asked.page,
                    })
                    .await?;
                let messages = match page["items"].take() {
                    Value::Array(messages) => messages,
                    _ => Vec::new(),
                };
                (messages, page["next_cursor"].take())
            }
        };
        let items: Vec<Value> = messages.iter().flat_map(files_of).collect();
        Ok(json!({"items": items, "next_cursor": next}))
    }

    async fn file(&self, asked: FileAsked) -> Answer {
        let unknown = || Failure::not_found(format!("no file {}", asked.file));
        let store = self.store()?;
        self.readable(&store, &asked.conversation)?;
        let (message_id, file_id) = asked.file.split_once('/').ok_or_else(unknown)?;
        let target = GetFileParams {
            conversation_id: asked.conversation.clone(),
            message_id: message_id.to_owned(),
            file_id: file_id.to_owned(),
        };
        // Teams gives a picture no name, so it gets its number in the message.
        let mut number = None;
        let saved = match file_id.strip_prefix(PICTURE_PREFIX) {
            Some(picture) => {
                let message = self
                    .tools
                    .readable_message(&target.conversation_id, message_id)
                    .map_err(|_| unknown())?;
                let known = self.source.message_extras(&message, None).images;
                let position = known.iter().position(|image| image.image_id == picture);
                number = Some(position.ok_or_else(unknown)? + 1);
                self.source.picture_file(&message, picture).await
            }
            None => {
                let (message, _) = self.tools.attached_file(&target).map_err(|_| unknown())?;
                self.source.file(&message, file_id, 1).await
            }
        }
        .map_err(Failure::from_source)?;
        // The user may have taken the permission back while it was loading.
        if self
            .tools
            .readable_message(&target.conversation_id, message_id)
            .is_err()
        {
            let _ = std::fs::remove_file(&saved.path);
            return Err(Failure::conversation());
        }
        let name = match number {
            Some(number) => {
                let extension = saved.path.extension().unwrap_or_default();
                format!("{number}.{}", extension.to_string_lossy())
            }
            None => {
                let name = saved.path.file_name().unwrap_or_default();
                name.to_string_lossy().into_owned()
            }
        };
        Ok(json!({
            "id": asked.file,
            "message_id": message_id,
            "name": name,
            "size": saved.size,
            "path": saved.path.to_string_lossy(),
        }))
    }
}

impl Commands {
    /// Starts a write and tells how to follow it. `since` is from before, so no result is missed.
    fn started(&self, since: u64, result: Result<String, String>) -> Answer {
        let result = result.map_err(Failure::from_write)?;
        let mut answer: Value = serde_json::from_str(&result).map_err(Failure::internal)?;
        if let Some(fields) = answer.as_object_mut() {
            // Instructions for an agent.
            fields.remove("next");
            fields.insert("since".to_owned(), json!(since));
        }
        Ok(answer)
    }

    async fn gifs(&self, asked: GifsAsked) -> Answer {
        let found = self.source.gifs(asked.query).await;
        let found = found.map_err(Failure::from_source)?;
        self.hub.found_gifs(&found);
        asked.page.cut(found.iter().map(|gif| json!(gif)).collect())
    }

    async fn send(&self, asked: SendAsked) -> Answer {
        let since = self.hub.last_seq();
        let gif = match asked.gif {
            Some(url) => Some(self.hub.found_gif(&url).ok_or_else(|| {
                Failure::argument("take the address of a GIF from teams gif search".to_owned())
            })?),
            None => None,
        };
        let images = asked.images.into_iter().map(|path| ImageParams {
            path: Some(path),
            data_base64: None,
            mime_type: None,
        });
        let files = asked.files.into_iter().map(|path| FileParams {
            path: Some(path),
            name: None,
            data_base64: None,
        });
        let params = WriteMessageParams {
            conversation_id: asked.conversation,
            text: asked.text,
            messages: None,
            reply_to_message_id: asked.reply_to,
            subject: asked.subject,
            importance: asked.importance,
            gif,
            session_id: None,
            mentions: None,
            images: Some(images.collect()),
            files: Some(files.collect()),
            ask_free_writing: None,
            send_at: asked.at,
        };
        let result = self
            .tools
            .write_message_as(params, Some(AGENT.to_owned()))
            .await;
        self.started(since, result)
    }

    fn forward(&self, asked: ForwardAsked) -> Answer {
        let since = self.hub.last_seq();
        let from = ForwardedFrom {
            conversation_id: asked.conversation,
            message_id: asked.message,
        };
        let agent = Some(AGENT.to_owned());
        let result = self.tools.forward_as(from, asked.to, &asked.comment, agent);
        self.started(since, result)
    }

    async fn edit(&self, asked: EditAsked) -> Answer {
        let since = self.hub.last_seq();
        let params = EditMessageParams {
            conversation_id: asked.conversation,
            message_id: asked.message,
            text: asked.text,
            mentions: None,
            session_id: None,
        };
        let result = self
            .tools
            .edit_message_as(params, Some(AGENT.to_owned()))
            .await;
        self.started(since, result)
    }

    async fn delete(&self, asked: MessageAsked) -> Answer {
        let since = self.hub.last_seq();
        let params = DeleteMessageParams {
            conversation_id: asked.conversation,
            message_id: asked.message,
            session_id: None,
        };
        let result = self
            .tools
            .delete_message_as(params, Some(AGENT.to_owned()))
            .await;
        self.started(since, result)
    }

    /// The others see the message again, so it waits for the user like a pin.
    fn restore(&self, asked: MessageAsked) -> Answer {
        let store = self.store()?;
        let kind = self.readable(&store, &asked.conversation)?;
        if !self.policy().can_write(kind, &asked.conversation) {
            return Err(Failure::new("access_off", WRITE_DISABLED));
        }
        let message = store
            .messages_by_id(&asked.conversation, std::slice::from_ref(&asked.message))
            .map_err(Failure::internal)?
            .remove(&asked.message)
            .ok_or_else(|| Failure::not_found(format!("no message {}", asked.message)))?;
        if !message.deleted {
            return Err(Failure::argument("this message is not deleted"));
        }
        let deletes = store
            .restorable_deletes(Utc::now() - store::RESTORABLE_FOR)
            .map_err(Failure::internal)?;
        let restorable = message.sender_id.is_some_and(|id| self.is_me(&id))
            && (deletes.iter())
                .any(|(chat, id, _)| *chat == asked.conversation && *id == asked.message);
        if !restorable {
            return Err(Failure::argument(
                "only your own messages that you deleted in this app in the last 24 hours can be restored",
            ));
        }
        let (waits_in, channel) = card_place(&store, kind, &asked.conversation)?;
        let change = ReviewedChange::RestoreMessage {
            conversation_id: asked.conversation,
            message_id: asked.message,
            sent_at: message.created_at,
            channel,
        };
        self.propose(waits_in, change)
    }

    async fn translate(&self, asked: TranslateAsked) -> Answer {
        let readable = || {
            let store = self.store()?;
            self.readable(&store, &asked.conversation)?;
            store
                .messages_by_id(&asked.conversation, std::slice::from_ref(&asked.message))
                .map_err(Failure::internal)?
                .remove(&asked.message)
                .filter(|message| !message.deleted)
                .ok_or_else(|| Failure::not_found(format!("no message {}", asked.message)))
        };
        readable()?;
        let found = self
            .source
            .translate_message(
                &asked.conversation,
                &asked.message,
                asked.language.as_deref(),
            )
            .await
            .map_err(Failure::from_source)?;
        // Asked again: the access and the message can change while Teams answers.
        let message = readable()?;
        let translated = found.html.is_some();
        let shown = store::MessageRecord {
            body_html: found.html.unwrap_or_else(|| message.body_html.clone()),
            subject: found.subject.or_else(|| message.subject.clone()),
            ..message
        };
        let me = self.source.me_id();
        Ok(json!({
            "id": asked.message,
            "conversation_id": asked.conversation,
            "language": found.language,
            "translated": translated,
            "subject": shown.subject,
            "text": self.source.message_extras(&shown, me.as_deref()).text,
        }))
    }

    async fn react(&self, asked: ReactionAsked, add: bool) -> Answer {
        let since = self.hub.last_seq();
        let (conversation_id, message_id, emoji) = (asked.conversation, asked.message, asked.emoji);
        let agent = Some(AGENT.to_owned());
        let result = if add {
            let params = AddReactionParams {
                conversation_id,
                message_id,
                emoji,
                session_id: None,
            };
            self.tools.add_reaction_as(params, agent).await
        } else {
            let params = RemoveReactionParams {
                conversation_id,
                message_id,
                emoji,
                session_id: None,
            };
            self.tools.remove_reaction_as(params, agent).await
        };
        self.started(since, result)
    }

    /// Waits for what became of a write. `state` is null when it is still open.
    async fn wait(&self, asked: WaitAsked) -> Answer {
        let seconds = asked
            .timeout_seconds
            .unwrap_or(MAX_WAIT_SECONDS)
            .min(MAX_WAIT_SECONDS);
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(seconds);
        let mut since = asked.since;
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let (events, next) = self.hub.wait_events(Some(since), left).await;
            since = next;
            let decided = events.iter().find(|event| match &event.kind {
                EventKind::MeetingResolved { proposal_id, .. } => *proposal_id == asked.proposal,
                kind => kind.proposal_id() == Some(asked.proposal.as_str()),
            });
            if let Some(event) = decided {
                let event = serde_json::to_value(event).map_err(Failure::internal)?;
                let mut decided = json!({
                    "proposal_id": asked.proposal,
                    "state": event["outcome"],
                    "feedback": event["feedback"],
                });
                if !event["join_url"].is_null() {
                    decided["join_url"] = event["join_url"].clone();
                }
                match self.hub.delivery(&asked.proposal, DELIVERY_WAIT).await {
                    Some(Ok(message_id)) => decided["message_id"] = json!(message_id),
                    Some(Err(error)) => {
                        decided["state"] = json!("not_sent");
                        decided["feedback"] = json!(error);
                    }
                    None => {}
                }
                return Ok(decided);
            }
            if tokio::time::Instant::now() >= deadline {
                return Ok(json!({
                    "proposal_id": asked.proposal,
                    "state": null,
                    "since": since,
                }));
            }
        }
    }
}

impl Commands {
    fn may_read_calendar(&self) -> Result<(), Failure> {
        let policy = self.policy();
        if policy.enabled && policy.calendar {
            Ok(())
        } else {
            Err(Failure::new("access_off", CALENDAR_DISABLED))
        }
    }

    fn calendars(&self, asked: Page) -> Answer {
        self.may_read_calendar()?;
        let calendars = self.source.calendars().map_err(Failure::from_source)?;
        let items = (calendars.into_iter())
            .map(|calendar| serde_json::to_value(calendar).map_err(Failure::internal));
        asked.cut(items.collect::<Result<_, _>>()?)
    }

    /// Only on this computer, so it needs no answer of the user.
    async fn show_calendar(&self, asked: ShowCalendarAsked) -> Answer {
        self.may_organize()?;
        self.may_read_calendar()?;
        self.known_calendar(&asked.calendar)?;
        let show = AppRequest::ShowCalendar {
            calendar_id: asked.calendar.clone(),
            shown: asked.shown,
        };
        self.ask_app(show).await?;
        Ok(json!({"id": asked.calendar, "shown": asked.shown}))
    }

    fn known_calendar(&self, calendar: &str) -> Result<(), Failure> {
        let known = self.source.calendars().map_err(Failure::from_source)?;
        if known.iter().any(|known| known.id == calendar) {
            Ok(())
        } else {
            Err(Failure::not_found(format!("no calendar {calendar}")))
        }
    }

    async fn other_meetings(
        &self,
        calendar: &str,
        since: DateTime<Utc>,
        until: DateTime<Utc>,
    ) -> Result<Vec<Value>, Failure> {
        self.may_read_calendar()?;
        self.known_calendar(calendar)?;
        let meetings = self.source.other_calendar(calendar, since, until).await;
        // The permission may have been revoked while the calendar was read.
        self.may_read_calendar()?;
        (meetings.map_err(Failure::from_source)?.into_iter())
            .map(|meeting| {
                Ok(own_names(
                    serde_json::to_value(meeting).map_err(Failure::internal)?,
                ))
            })
            .collect()
    }

    async fn meetings(&self, asked: MeetingsAsked) -> Answer {
        if let Some(until) = asked.until {
            if until <= asked.since {
                return Err(Failure::argument("--until must be after --since"));
            }
            if until - asked.since > chrono::Duration::days(MAX_MEETING_DAYS) {
                return Err(Failure::argument(format!(
                    "at most {MAX_MEETING_DAYS} days at a time"
                )));
            }
        }
        if let Some(calendar) = &asked.calendar {
            let until =
                (asked.until).unwrap_or(asked.since + chrono::Duration::days(DEFAULT_MEETING_DAYS));
            let items = self.other_meetings(calendar, asked.since, until).await?;
            return asked.page.cut(items);
        }
        let params = ListMeetingsParams {
            start: Some(asked.since),
            end: asked.until,
        };
        let start = asked.page.start()?;
        let shown = start..start.saturating_add(asked.page.limit());
        let answer = self.tools.list_meetings_page(params, shown).await;
        let items = items_of(answer, "meetings")?.into_iter().map(own_names);
        asked.page.cut(items.collect())
    }

    fn may_use_calls(&self) -> Result<(), Failure> {
        let policy = self.policy();
        if policy.enabled && policy.calls {
            Ok(())
        } else {
            Err(Failure::new("access_off", CALLS_DISABLED))
        }
    }

    async fn calls(&self, asked: CallsAsked) -> Answer {
        self.may_use_calls()?;
        let calls = self.source.call_log().await.map_err(Failure::from_source)?;
        let items = calls
            .into_iter()
            .filter(|call| !asked.missed || (call.incoming && call.outcome == "missed"))
            .map(|call| {
                json!({
                    "id": call.id,
                    "time": timestamp(call.started_at),
                    "duration_seconds": call.duration_seconds,
                    "incoming": call.incoming,
                    "outcome": call.outcome,
                    "meeting": call.meeting,
                    "person": call.person,
                    "person_id": call.person_id,
                    "conversation_id": call.conversation_id,
                })
            })
            .collect();
        asked.page.cut(items)
    }

    async fn call(&self, request: AppRequest) -> Answer {
        self.may_use_calls()?;
        let call = self.ask_app(request).await?;
        if call.is_null() {
            return Err(Failure::not_found("there is no call"));
        }
        Ok(call)
    }

    /// The call can refuse to stop now, so this waits until nothing is shared any more.
    async fn stop_share(&self) -> Answer {
        let mut call = self.call(AppRequest::StopShare).await?;
        for _ in 0..STOP_SHARE_CHECKS {
            if call["sharing"] != true {
                return Ok(call);
            }
            tokio::time::sleep(STOP_SHARE_STEP).await;
            let now = self.ask_app(AppRequest::Get).await?;
            if now.is_null() {
                // The call itself has ended.
                call["sharing"] = json!(false);
                return Ok(call);
            }
            call = now;
        }
        Err(Failure::internal(
            "the call still shares: another change of the call is running, try again",
        ))
    }

    /// Nobody notices anything before the user joins on that screen.
    async fn join_call(&self, asked: JoinCallAsked) -> Answer {
        self.may_use_calls()?;
        if !asked.target.starts_with("https://") {
            let store = self.store()?;
            if self.readable(&store, &asked.target)? == ConversationKind::Channel {
                return Err(Failure::argument(
                    "use the link of the meeting, not its channel",
                ));
            }
        }
        self.ask_app(AppRequest::Join(asked.target)).await?;
        Ok(json!({"state": "opened"}))
    }

    fn start_call(&self, asked: StartCallAsked) -> Answer {
        self.may_use_calls()?;
        let store = self.store()?;
        if self.readable(&store, &asked.conversation)? != ConversationKind::Chat {
            return Err(Failure::argument(
                "only chats can be called, use call join for a meeting",
            ));
        }
        let change = ReviewedChange::Call { video: asked.video };
        self.propose(asked.conversation, change)
    }

    async fn end_meeting(&self) -> Answer {
        self.may_use_calls()?;
        let now = self.ask_app(AppRequest::CallSwitches).await?;
        if now.is_null() {
            return Err(Failure::not_found("there is no call"));
        }
        if now["can_end_meeting"] != true {
            return Err(Failure::argument(
                "you cannot end this meeting for everyone",
            ));
        }
        let (call_id, call_title) = call_snapshot_meta(&now)?;
        self.propose(
            String::new(),
            ReviewedChange::CallEnd {
                call_id,
                call_title,
            },
        )
    }

    /// What others notice waits on a card, the rest is done at once.
    async fn set_call(&self, asked: SetCallAsked) -> Answer {
        use crate::hub::{BackgroundTarget, RecordMode};

        self.may_use_calls()?;
        let has_other = asked.mic.is_some()
            || asked.camera.is_some()
            || asked.hand.is_some()
            || asked.captions.is_some()
            || asked.record.is_some()
            || asked.locked.is_some()
            || asked.background.is_some();
        if asked.hold.is_none() && !has_other {
            return Err(Failure::argument("nothing to change"));
        }
        if asked.hold.is_some() && has_other {
            return Err(Failure::argument(
                "hold the call or go on with it in a command of its own",
            ));
        }
        let background = match asked.background.as_deref() {
            None => None,
            Some("none") => Some(BackgroundTarget::None),
            Some("blur") => Some(BackgroundTarget::Blur),
            Some(path) => {
                if !std::path::Path::new(path).is_file() {
                    return Err(Failure::argument(format!(
                        "background image not found: {path}"
                    )));
                }
                if !is_background_image(path) {
                    return Err(Failure::argument(
                        "the background must be a JPG or PNG image",
                    ));
                }
                Some(BackgroundTarget::Path(path.to_owned()))
            }
        };
        let now = self.ask_app(AppRequest::CallSwitches).await?;
        if now.is_null() {
            return Err(Failure::not_found("there is no call"));
        }
        // Whether it has to be turned on. All are checked before anything changes.
        let turns_on = |asked: Option<bool>, switch: &str, name: &str| {
            if asked != Some(true) || now[switch]["on"] == true {
                return Ok(false);
            }
            match now[switch]["can_turn_on"] == true {
                true => Ok(true),
                false => Err(Failure::argument(format!(
                    "{name} cannot be turned on in this call now"
                ))),
            }
        };
        let mic = turns_on(asked.mic, "mic", "the microphone")?;
        let camera = turns_on(asked.camera, "camera", "the camera")?;
        let hand = turns_on(asked.hand, "hand", "the raised hand")?;
        turns_on(asked.captions, "captions", "captions")?;
        let hold = match asked.hold {
            Some(true) => turns_on(asked.hold, "hold", "the hold")?.then_some(true),
            Some(false) => (now["hold"]["on"] == true).then_some(false),
            None => None,
        };
        let record = match asked.record {
            None => None,
            Some(RecordMode::Off) => {
                if now["record"]["pending"] == true {
                    return Err(Failure::argument(
                        "recording is starting, wait for it before stopping",
                    ));
                }
                let recording = now["record"]["recording"] == true;
                let transcribing = now["record"]["transcribing"] == true;
                if !recording && !transcribing {
                    None
                } else {
                    let allowed = if recording {
                        now["record"]["can_stop"] == true
                    } else {
                        now["record"]["can_stop_transcription"] == true
                    };
                    if !allowed {
                        return Err(Failure::argument(
                            "recording cannot be stopped in this call now",
                        ));
                    }
                    Some(RecordMode::Off)
                }
            }
            Some(RecordMode::Video) => {
                if now["record"]["recording"] == true {
                    if now["record"]["audio_only"] == true {
                        return Err(Failure::argument(
                            "stop the active recording before switching to video",
                        ));
                    }
                    None
                } else if now["record"]["can_start_video"] == true {
                    Some(RecordMode::Video)
                } else {
                    return Err(Failure::argument(
                        "video recording cannot be started in this call now",
                    ));
                }
            }
            Some(RecordMode::Audio) => {
                if now["record"]["recording"] == true {
                    if now["record"]["audio_only"] != true {
                        return Err(Failure::argument(
                            "stop the active recording before switching to audio",
                        ));
                    }
                    None
                } else if now["record"]["can_start_audio"] == true {
                    Some(RecordMode::Audio)
                } else {
                    return Err(Failure::argument(
                        "audio recording cannot be started in this call now",
                    ));
                }
            }
            Some(RecordMode::Transcript) => {
                if now["record"]["recording"] == true {
                    return Err(Failure::argument(
                        "stop the active recording before starting transcription only",
                    ));
                } else if now["record"]["transcribing"] == true {
                    None
                } else if now["record"]["can_start_transcript"] == true {
                    Some(RecordMode::Transcript)
                } else {
                    return Err(Failure::argument(
                        "transcription cannot be started in this call now",
                    ));
                }
            }
        };
        let locked = match asked.locked {
            None => None,
            Some(wanted) => {
                if now["locked"]["on"] == wanted {
                    None
                } else if now["locked"]["can_change"] == true {
                    Some(wanted)
                } else {
                    return Err(Failure::argument(
                        "the meeting lock cannot be changed in this call now",
                    ));
                }
            }
        };
        let camera_visible = asked.camera != Some(false)
            && (now["camera"]["on"] == true || now["camera_starting"] == true || camera);
        let (quiet_background, review_background) = if camera_visible {
            (None, background)
        } else {
            (background, None)
        };
        let quiet = AppRequest::QuietCall {
            mute: asked.mic == Some(false),
            camera_off: asked.camera == Some(false),
            lower_hand: asked.hand == Some(false),
            captions: asked.captions,
            background: quiet_background,
        };
        let call = self.call(quiet).await?;
        if !(mic
            || camera
            || hand
            || hold.is_some()
            || record.is_some()
            || locked.is_some()
            || review_background.is_some())
        {
            return Ok(call);
        }
        let (call_id, call_title) = call_snapshot_meta(&now)?;
        self.propose(
            String::new(),
            ReviewedChange::CallSet {
                call_id,
                call_title,
                mic,
                camera,
                hand,
                hold,
                record,
                locked,
                background: review_background,
            },
        )
    }

    /// Answering is what the caller notices, so it waits on a card like `call start`.
    async fn accept_call(&self, asked: AcceptCallAsked) -> Answer {
        self.may_use_calls()?;
        if self.hub.is_headless() {
            return Err(Failure::new("no_window", crate::hub::NO_WINDOW));
        }
        let snapshot = self.ask_app(AppRequest::RingingCall).await?;
        if snapshot.is_null() {
            return Err(Failure::not_found("no call is ringing"));
        }
        let ring_id = snapshot["ring_id"]
            .as_u64()
            .ok_or_else(|| Failure::internal("missing ring_id in snapshot"))?;
        let call_title = snapshot["title"].as_str().unwrap_or_default().to_owned();
        let answer = self.propose(
            String::new(),
            ReviewedChange::CallAccept {
                ring_id,
                call_title,
                video: asked.video,
            },
        )?;
        // The ring may have ended between the snapshot and the card, before any event
        // could expire it. Ask again so the wait does not hang on a dead ring. Only
        // this card: the answer may be older than another command's card. A failed
        // recheck leaves the card to the ring events, and the caller still gets it.
        if let Ok(now) = self.ask_app(AppRequest::RingingCall).await
            && let Some(proposal_id) = answer["proposal_id"].as_str()
        {
            self.hub
                .expire_ring_change(proposal_id, now["ring_id"].as_u64());
        }
        Ok(answer)
    }

    async fn transfer_call(&self, asked: TransferCallAsked) -> Answer {
        self.may_use_calls()?;
        let snapshot = self.ask_app(AppRequest::CallTransferCandidates).await?;
        if snapshot.is_null() {
            return Err(Failure::not_found("there is no call"));
        }
        if snapshot["can_transfer"] != true {
            return Err(Failure::argument(
                "this call cannot be transferred right now",
            ));
        }
        let person = asked.person.trim();
        let chosen = (snapshot["candidates"].as_array().into_iter().flatten()).find(|candidate| {
            candidate["id"].as_str() == Some(person)
                || candidate["user_id"].as_str() == Some(person)
                || candidate["chat_id"].as_str() == Some(person)
        });
        let Some(chosen) = chosen else {
            return Err(Failure::not_found(format!(
                "no transfer target {}",
                asked.person
            )));
        };
        let (call_id, call_title) = call_snapshot_meta(&snapshot)?;
        let target = ProposalMention {
            user_id: chosen["id"].as_str().unwrap_or_default().to_owned(),
            name: chosen["name"].as_str().unwrap_or_default().to_owned(),
        };
        self.propose(
            String::new(),
            ReviewedChange::CallTransfer {
                call_id,
                call_title,
                target,
            },
        )
    }

    async fn react_call(&self, asked: ReactCallAsked) -> Answer {
        self.may_use_calls()?;
        let reaction = call_reaction(&asked.emoji).ok_or_else(|| {
            Failure::argument("a call has the reactions like, heart, applause, laugh and surprised")
        })?;
        let snapshot = self.ask_app(AppRequest::CallReactState).await?;
        if snapshot.is_null() {
            return Err(Failure::not_found("there is no call"));
        }
        if snapshot["can_react"] != true {
            return Err(Failure::argument(
                "reactions are not available in this call",
            ));
        }
        let (call_id, call_title) = call_snapshot_meta(&snapshot)?;
        self.propose(
            String::new(),
            ReviewedChange::CallReact {
                call_id,
                call_title,
                reaction: reaction.to_owned(),
            },
        )
    }

    async fn devices(&self) -> Answer {
        self.may_use_calls()?;
        let mut answer = self.ask_app(AppRequest::Devices).await?;
        Ok(json!({
            "items": answer["items"].take(),
            "next_cursor": null,
        }))
    }

    /// The app lists the screens and windows anew; that takes a moment and comes with the call.
    async fn share_sources(&self) -> Answer {
        let asked = self
            .call(AppRequest::ShareSources { refresh: true })
            .await?;
        if asked["portal"] == true {
            return Ok(asked);
        }
        for _ in 0..30 {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            let now = self
                .call(AppRequest::ShareSources { refresh: false })
                .await?;
            if now["listed"] != asked["listed"] || now["call_id"] != asked["call_id"] {
                return Ok(now);
            }
        }
        Err(Failure::internal(
            "the app could not list the screens and windows",
        ))
    }

    async fn share_list(&self) -> Answer {
        let mut snapshot = self.share_sources().await?;
        Ok(json!({"items": snapshot["sources"].take(), "next_cursor": null}))
    }

    async fn start_share(&self, asked: StartShareAsked) -> Answer {
        let snapshot = self.share_sources().await?;
        if snapshot["can_share"] != true {
            return Err(Failure::argument(
                "you can share once the call is connected and not on hold",
            ));
        }
        let chosen = (snapshot["sources"].as_array().into_iter().flatten())
            .find(|source| source["id"] == asked.source.as_str());
        let Some(chosen) = chosen else {
            return Err(Failure::not_found(format!(
                "no screen or window {}, see `teams share list`",
                asked.source
            )));
        };
        let (call_id, call_title) = call_snapshot_meta(&snapshot)?;
        self.propose(
            String::new(),
            ReviewedChange::CallShare {
                call_id,
                call_title,
                screen: chosen["kind"] == "screen",
                source_title: chosen["title"].as_str().unwrap_or_default().to_owned(),
                source_id: asked.source,
                sound: asked.sound,
            },
        )
    }

    async fn call_participants_snapshot(&self) -> Result<Value, Failure> {
        self.may_use_calls()?;
        let snapshot = self.ask_app(AppRequest::CallParticipants).await?;
        if snapshot.is_null() {
            return Err(Failure::not_found("there is no call"));
        }
        Ok(snapshot)
    }

    async fn participants(&self) -> Answer {
        let snapshot = self.call_participants_snapshot().await?;
        Ok(json!({
            "items": snapshot["participants"],
            "next_cursor": null,
        }))
    }

    async fn add_participants(&self, asked: ParticipantPeopleAsked) -> Answer {
        let snapshot = self.call_participants_snapshot().await?;
        if !snapshot["can_invite"].as_bool().unwrap_or(false) {
            return Err(Failure::argument("you cannot invite people to this call"));
        }
        if snapshot["direct"] == true && asked.people.len() > 1 {
            return Err(Failure::argument(
                "this is a call of two: add one person, then the others",
            ));
        }
        let current = snapshot["participants"].as_array();
        let known = self.known_people()?;
        let people = self.named(asked.people, |id| {
            let stripped = id.strip_prefix("8:orgid:").unwrap_or(id);
            let already = current.into_iter().flatten().any(|entry| {
                entry["id"].as_str() == Some(id)
                    || entry["id"]
                        .as_str()
                        .and_then(|mri| mri.strip_prefix("8:orgid:"))
                        == Some(stripped)
                    || entry["user_id"].as_str() == Some(stripped)
            });
            if already {
                return Err(Failure::argument(format!("{id} is in this call already")));
            }
            let person = known.get(stripped).or_else(|| known.get(id));
            Ok(person.map(|person| person.name.clone()))
        })?;
        let (call_id, call_title) = call_snapshot_meta(&snapshot)?;
        self.propose(
            String::new(),
            ReviewedChange::CallParticipants {
                call_id,
                call_title,
                action: CallParticipantAction::Add { people },
            },
        )
    }

    async fn remove_participants(&self, asked: ParticipantPeopleAsked) -> Answer {
        let snapshot = self.call_participants_snapshot().await?;
        if !snapshot["can_manage"].as_bool().unwrap_or(false) {
            return Err(Failure::argument(
                "only organizers and presenters can remove people",
            ));
        }
        let people = self.resolve_snapshot_people(&snapshot, asked.people, "in_call", true)?;
        let (call_id, call_title) = call_snapshot_meta(&snapshot)?;
        self.propose(
            String::new(),
            ReviewedChange::CallParticipants {
                call_id,
                call_title,
                action: CallParticipantAction::Remove { people },
            },
        )
    }

    async fn set_participants(&self, asked: SetParticipantAsked) -> Answer {
        if asked.muted == Some(false) {
            return Err(Failure::argument("nobody can unmute someone else"));
        }
        if asked.hand == Some(true) {
            return Err(Failure::argument(
                "only the person can raise their own hand",
            ));
        }
        if asked.muted.is_none()
            && asked.hand.is_none()
            && asked.spotlight.is_none()
            && asked.role.is_none()
        {
            return Err(Failure::argument("nothing to change"));
        }
        if !asked.everyone && asked.people.is_empty() {
            return Err(Failure::argument("name a person or pass --everyone"));
        }
        if asked.everyone && !asked.people.is_empty() {
            return Err(Failure::argument("pass people or --everyone, not both"));
        }
        let snapshot = self.call_participants_snapshot().await?;
        if (asked.muted.is_some() || asked.spotlight.is_some())
            && !snapshot["can_manage"].as_bool().unwrap_or(false)
        {
            return Err(Failure::argument(
                "only organizers and presenters can change participants",
            ));
        }
        if asked.hand.is_some() && !snapshot["can_lower_hands"].as_bool().unwrap_or(false) {
            return Err(Failure::argument(
                "only organizers and presenters can lower hands",
            ));
        }
        if asked.role.is_some() && !snapshot["can_change_roles"].as_bool().unwrap_or(false) {
            return Err(Failure::argument("only organizers can change roles"));
        }
        let people = if asked.everyone {
            let has_others = snapshot["participants"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|entry| {
                    entry["state"].as_str() == Some("in_call")
                        && !entry["self"].as_bool().unwrap_or(false)
                });
            if !has_others {
                return Err(Failure::not_found("there is nobody else in this call"));
            }
            Vec::new()
        } else {
            self.resolve_snapshot_people(&snapshot, asked.people, "in_call", true)?
        };
        let (call_id, call_title) = call_snapshot_meta(&snapshot)?;
        self.propose(
            String::new(),
            ReviewedChange::CallParticipants {
                call_id,
                call_title,
                action: CallParticipantAction::Set {
                    people,
                    everyone: asked.everyone,
                    muted: asked.muted,
                    hand: asked.hand,
                    spotlight: asked.spotlight,
                    role: asked.role,
                },
            },
        )
    }

    async fn admit_participants(&self, asked: AdmitParticipantAsked) -> Answer {
        if !asked.everyone && asked.people.is_empty() {
            return Err(Failure::argument("name a person or pass --everyone"));
        }
        if asked.everyone && !asked.people.is_empty() {
            return Err(Failure::argument("pass people or --everyone, not both"));
        }
        let snapshot = self.call_participants_snapshot().await?;
        if !snapshot["can_admit"].as_bool().unwrap_or(false) {
            return Err(Failure::argument(
                "only organizers and presenters can admit from the lobby",
            ));
        }
        let people = if asked.everyone {
            let any_lobby = snapshot["participants"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|entry| entry["state"].as_str() == Some("in_lobby"));
            if !any_lobby {
                return Err(Failure::not_found("nobody is waiting in the lobby"));
            }
            Vec::new()
        } else {
            self.resolve_snapshot_people(&snapshot, asked.people, "in_lobby", true)?
        };
        let (call_id, call_title) = call_snapshot_meta(&snapshot)?;
        self.propose(
            String::new(),
            ReviewedChange::CallParticipants {
                call_id,
                call_title,
                action: CallParticipantAction::Admit {
                    people,
                    everyone: asked.everyone,
                },
            },
        )
    }

    async fn deny_participants(&self, asked: ParticipantPeopleAsked) -> Answer {
        let snapshot = self.call_participants_snapshot().await?;
        if !snapshot["can_admit"].as_bool().unwrap_or(false) {
            return Err(Failure::argument(
                "only organizers and presenters can deny lobby guests",
            ));
        }
        let people = self.resolve_snapshot_people(&snapshot, asked.people, "in_lobby", true)?;
        let (call_id, call_title) = call_snapshot_meta(&snapshot)?;
        self.propose(
            String::new(),
            ReviewedChange::CallParticipants {
                call_id,
                call_title,
                action: CallParticipantAction::Deny { people },
            },
        )
    }

    fn resolve_snapshot_people(
        &self,
        snapshot: &Value,
        ids: Vec<String>,
        expected_state: &str,
        disallow_self: bool,
    ) -> Result<Vec<ProposalMention>, Failure> {
        let participants = snapshot["participants"].as_array();
        self.named(ids, |id| {
            let found = participants.into_iter().flatten().find(|entry| {
                entry["state"].as_str() == Some(expected_state)
                    && (entry["id"].as_str() == Some(id) || entry["user_id"].as_str() == Some(id))
            });
            let Some(entry) = found else {
                return Ok(None);
            };
            if disallow_self && entry["self"].as_bool().unwrap_or(false) {
                return Err(Failure::argument("this cannot target yourself"));
            }
            Ok(entry["name"].as_str().map(str::to_owned))
        })
    }

    fn may_organize_meetings(&self) -> Result<(), Failure> {
        if self.policy().can_organize_meetings() {
            Ok(())
        } else {
            Err(Failure::new("access_off", MEETINGS_DISABLED))
        }
    }

    async fn invitation(&self, meeting_id: &str) -> Result<Invitation, Failure> {
        self.source
            .invitation(meeting_id)
            .await
            .map_err(Failure::from_source)?
            .ok_or_else(no_such_meeting)
    }

    /// An invitation of somebody else that still takes place.
    async fn open_invitation(&self, meeting_id: &str) -> Result<Invitation, Failure> {
        let found = self.invitation(meeting_id).await?;
        if found.cancelled {
            return Err(Failure::argument("this meeting is cancelled"));
        }
        if found.own {
            return Err(Failure::argument("you organize this meeting yourself"));
        }
        Ok(found)
    }

    fn may_read_details(&self) -> Result<(), Failure> {
        let policy = self.policy();
        if policy.enabled && policy.calendar && policy.calendar_details {
            Ok(())
        } else {
            Err(Failure::new("access_off", CALENDAR_DETAILS_DISABLED))
        }
    }

    async fn meeting(&self, asked: MeetingIdAsked) -> Answer {
        self.may_read_details()?;
        let meeting = self.source.meeting(&asked.meeting).await;
        // The permission may have been revoked while the calendar was read.
        self.may_read_details()?;
        let meeting = meeting
            .map_err(Failure::from_source)?
            .ok_or_else(no_such_meeting)?;
        Ok(own_names(
            serde_json::to_value(meeting).map_err(Failure::internal)?,
        ))
    }

    async fn delete_meeting(&self, asked: MeetingIdAsked) -> Answer {
        self.may_organize_meetings()?;
        let found = self.invitation(&asked.meeting).await?;
        let cancels = found.own && found.meeting && !found.cancelled;
        let meeting = chosen(asked.meeting, found);
        let change = ReviewedChange::DeleteMeeting { meeting, cancels };
        self.propose(String::new(), change)
    }

    async fn set_categories(&self, meeting: &str, names: Vec<String>) -> Answer {
        let names: Vec<String> = (names.iter())
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty())
            .collect();
        let too_long = |name: &String| name.chars().count() > MAX_LOCATION;
        if names.len() > MAX_CATEGORIES || names.iter().any(too_long) {
            return Err(Failure::argument(format!(
                "at most {MAX_CATEGORIES} categories of {MAX_LOCATION} characters"
            )));
        }
        self.invitation(meeting).await?;
        self.source
            .set_categories(meeting, names.clone())
            .await
            .map_err(Failure::from_source)?;
        Ok(json!({"id": meeting, "categories": names}))
    }

    async fn set_options(&self, meeting: String, options: BTreeMap<String, String>) -> Answer {
        for (name, value) in &options {
            let known = MEETING_OPTIONS.iter().find(|(known, _)| known == name);
            let Some((_, values)) = known else {
                let names = MEETING_OPTIONS.map(|(name, _)| name).join(", ");
                return Err(Failure::argument(format!(
                    "no option {name:?}, there are {names}"
                )));
            };
            if !values.contains(&value.as_str()) {
                let values = values.join(", ");
                return Err(Failure::argument(format!("{name} takes {values}")));
            }
        }
        let found = self.own_meeting(&meeting).await?;
        if !found.online {
            return Err(Failure::argument(
                "this meeting has no Teams link, so it has no options",
            ));
        }
        let meeting = chosen(meeting, found);
        self.propose(
            String::new(),
            ReviewedChange::SetMeetingOptions { meeting, options },
        )
    }

    /// A meeting the user may change: an own one that is not cancelled.
    async fn own_meeting(&self, meeting: &str) -> Result<Invitation, Failure> {
        let found = self.invitation(meeting).await?;
        if found.cancelled {
            return Err(Failure::argument("this meeting is cancelled"));
        }
        if !found.own {
            return Err(Failure::argument("somebody else organizes this meeting"));
        }
        Ok(found)
    }

    async fn edit_meeting(&self, asked: EditMeetingAsked) -> Answer {
        self.may_organize_meetings()?;
        let title = (asked.title.as_deref().map(clean_subject))
            .transpose()
            .map_err(Failure::argument)?;
        let invite = if asked.invite.is_empty() {
            Vec::new()
        } else {
            clean_emails(&asked.invite, MAX_ATTENDEES).map_err(Failure::argument)?
        };
        let description = asked.description.map(|text| text.trim().to_owned());
        check_description(description.as_deref().unwrap_or_default()).map_err(Failure::argument)?;
        let location = asked.location.map(|place| place.trim().to_owned());
        if (location.as_ref()).is_some_and(|place| place.chars().count() > MAX_LOCATION) {
            return Err(Failure::argument(format!(
                "the location may have at most {MAX_LOCATION} characters"
            )));
        }
        let moves = asked.start.is_some() || asked.end.is_some();
        let changes = title.is_some()
            || moves
            || location.is_some()
            || description.is_some()
            || !invite.is_empty();
        if let Some(categories) = asked.categories {
            if changes || !asked.options.is_empty() {
                return Err(Failure::argument(
                    "--category is only for you and done at once, so change the rest in another command",
                ));
            }
            return self.set_categories(&asked.meeting, categories).await;
        }
        if !asked.options.is_empty() {
            if changes {
                return Err(Failure::argument(
                    "--option is saved on its own, so change the rest in another command",
                ));
            }
            return self.set_options(asked.meeting, asked.options).await;
        }
        if !changes {
            return Err(Failure::argument("nothing to change"));
        }
        let found = self.own_meeting(&asked.meeting).await?;
        let time = if moves {
            if found.all_day {
                return Err(Failure::argument(
                    "the time of an all-day event can only be changed in the app",
                ));
            }
            // A new start alone moves the meeting, it stays as long as it was.
            let start = asked.start.unwrap_or(found.start);
            let end = asked.end.unwrap_or(start + (found.end - found.start));
            check_times(start, end, Utc::now()).map_err(Failure::argument)?;
            Some((start, end))
        } else {
            None
        };
        let edit = MeetingEdit {
            meeting: chosen(asked.meeting, found),
            title,
            time,
            invite,
            location,
            description,
        };
        self.propose(String::new(), ReviewedChange::EditMeeting(edit))
    }

    async fn forward_meeting(&self, asked: ForwardMeetingAsked) -> Answer {
        self.may_organize_meetings()?;
        let comment = short_comment(&asked.comment)?;
        let to = clean_emails(&asked.to, MAX_ATTENDEES).map_err(Failure::argument)?;
        let found = self.open_invitation(&asked.meeting).await?;
        let forward = MeetingForward {
            meeting: chosen(asked.meeting, found),
            to,
            comment,
        };
        self.propose(String::new(), ReviewedChange::ForwardMeeting(forward))
    }

    async fn respond(&self, asked: RespondAsked) -> Answer {
        self.may_organize_meetings()?;
        let comment = short_comment(&asked.comment)?;
        let invitation = self.open_invitation(&asked.meeting).await?;
        let response = MeetingResponse {
            meeting_id: asked.meeting,
            title: invitation.title,
            start: invitation.start,
            answer: asked.answer,
            comment,
        };
        self.propose(String::new(), ReviewedChange::Respond(response))
    }

    async fn create_meeting(&self, asked: MeetingAsked) -> Answer {
        let since = self.hub.last_seq();
        let params = CreateMeetingParams {
            subject: asked.title,
            start: asked.start,
            end: asked.end,
            attendees: asked.invite,
            description: asked.description,
            session_id: None,
        };
        meeting_draft(&params, Utc::now()).map_err(Failure::argument)?;
        let result = self
            .tools
            .create_meeting_as(params, Some(AGENT.to_owned()))
            .await
            .map_err(Failure::from_calendar)?;
        self.started(since, Ok(result))
    }

    async fn availability(&self, asked: AvailabilityAsked) -> Answer {
        let params = FindAvailabilityParams {
            attendees: asked.people,
            start: asked.since,
            end: asked.until,
        };
        availability_request(&params).map_err(Failure::argument)?;
        let answer = self.tools.find_availability(Parameters(params)).await;
        asked.page.cut(items_of(answer, "people")?)
    }

    /// The finished ones in the messages the app has, the newest first.
    fn recordings(&self, asked: RecordingsAsked) -> Answer {
        let store = self.store()?;
        self.readable(&store, &asked.conversation)?;
        let items = store
            .saved_recordings(&asked.conversation, None)
            .map_err(Failure::internal)?
            .into_iter()
            .map(|recording| {
                json!({
                    "id": recording.message_id,
                    "name": recording.name,
                    "start": timestamp(recording.began_at.unwrap_or_else(|| recording.estimated_start())),
                    "duration_seconds": recording.duration_seconds,
                    "link": recording.url,
                })
            })
            .collect();
        asked.page.cut(items)
    }

    fn readable_recording(
        &self,
        asked: &RecordingAsked,
    ) -> Result<(ConversationKind, SavedRecording), Failure> {
        let store = self.store()?;
        let kind = self.readable(&store, &asked.conversation)?;
        let recording = store
            .saved_recording(&asked.conversation, &asked.recording)
            .map_err(Failure::internal)?
            .ok_or_else(|| Failure::not_found(format!("no recording {}", asked.recording)))?;
        Ok((kind, recording))
    }

    /// What was said is in it, so it needs the same right as the transcript.
    async fn recording_file(&self, asked: RecordingAsked) -> Answer {
        let allowed = || {
            if !self.policy().transcripts {
                return Err(Failure::new("access_off", TRANSCRIPTS_DISABLED));
            }
            self.readable_recording(&asked)
        };
        let (_, recording) = allowed()?;
        let saved = (self.source.recording_file(recording).await).map_err(Failure::from_source)?;
        // The user may have taken the permission back while it was loading.
        if let Err(failure) = allowed() {
            let _ = std::fs::remove_file(&saved.path);
            return Err(failure);
        }
        let name = saved.path.file_name().unwrap_or_default();
        Ok(json!({
            "id": asked.recording,
            "name": name.to_string_lossy(),
            "size": saved.size,
            "path": saved.path.to_string_lossy(),
        }))
    }

    fn delete_recording(&self, asked: RecordingAsked) -> Answer {
        if !self.policy().can_organize_meetings() {
            return Err(Failure::new("access_off", MEETINGS_DISABLED));
        }
        let (kind, recording) = self.readable_recording(&asked)?;
        if !(recording.organizer_id.as_deref()).is_some_and(|id| self.is_me(id)) {
            return Err(Failure::argument(
                "only the organizer of the meeting can delete its recording",
            ));
        }
        let (waits_in, channel) = card_place(&*self.store()?, kind, &asked.conversation)?;
        let change = ReviewedChange::DeleteRecording {
            conversation_id: asked.conversation,
            message_id: asked.recording,
            start: (recording.began_at).unwrap_or_else(|| recording.estimated_start()),
            url: recording.url,
            name: recording.name,
            channel,
        };
        self.propose(waits_in, change)
    }

    async fn attendance(&self, asked: AttendanceAsked) -> Answer {
        if !self.policy().transcripts {
            return Err(Failure::new("access_off", TRANSCRIPTS_DISABLED));
        }
        let store = self.store()?;
        if !meeting_chat_readable(&store, &self.policy(), &asked.conversation)
            .map_err(Failure::internal)?
        {
            return Err(Failure::conversation());
        }
        let people = self
            .source
            .attendance(&asked.conversation)
            .await
            .map_err(Failure::from_source)?
            .ok_or_else(|| {
                Failure::not_found(
                    "no attendance report, Teams gives it only to the organizer".to_owned(),
                )
            })?;
        let items: Vec<Value> = people
            .into_iter()
            .map(|person| {
                json!({
                    "name": person.name,
                    "joined_at": person.joined_at.map(timestamp),
                    "left_at": person.left_at.map(timestamp),
                    "duration_seconds": person.duration_seconds,
                })
            })
            .collect();
        Ok(json!({"items": items, "next_cursor": null}))
    }

    async fn transcript(&self, asked: TranscriptAsked) -> Answer {
        let params = GetTranscriptParams {
            meeting_chat_id: asked.conversation,
            recording_id: asked.recording,
        };
        let answer = self.tools.get_transcript(Parameters(params)).await;
        let answer = answer.map_err(Failure::from_calendar)?;
        serde_json::from_str(&answer)
            .map(own_names)
            .map_err(Failure::internal)
    }

    /// What happens in the allowed conversations. No `items` when nothing did until the timeout.
    /// When events after `since` are gone, the first item says so and the answer comes at once.
    async fn events(&self, asked: EventsAsked) -> Answer {
        if !asked.conversations.is_empty() {
            let store = self.store()?;
            for conversation in &asked.conversations {
                self.readable(&store, conversation)?;
            }
        }
        let types = EventName::parse_all(&asked.types).map_err(Failure::argument)?;
        let epoch = self.hub.events_epoch();
        let (mut since, gone) = match &asked.since {
            None => (self.hub.last_seq(), false),
            Some(cursor) => match parse_cursor(epoch, cursor) {
                Ok(Some(seq)) => (seq, self.hub.events_gone(seq)),
                // From before the app started: all that happened since then is new.
                Ok(None) => (0, true),
                Err(()) => return Err(Failure::argument("this is no cursor of event watch")),
            },
        };
        let seconds = match gone {
            true => 0,
            false => asked.timeout_seconds.unwrap_or(MAX_WAIT_SECONDS),
        };
        let deadline = tokio::time::Instant::now()
            + std::time::Duration::from_secs(seconds.min(MAX_WAIT_SECONDS));
        loop {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            let (events, next) = (self.hub).wait_events_of(Some(since), left, &types).await;
            since = next;
            let mut first = None;
            let mut items: Vec<Value> = events
                .iter()
                .filter(|event| {
                    asked.conversations.is_empty()
                        || matches!(event.kind, EventKind::ConnectionChanged { .. })
                        || asked
                            .conversations
                            .iter()
                            .any(|conversation| conversation == event.kind.conversation_id())
                })
                .filter_map(|event| {
                    let mut item = serde_json::to_value(event).ok()?;
                    item["time"] = json!(timestamp(event.at));
                    item["cursor"] = json!(cursor_from_seq(epoch, event.seq));
                    item.as_object_mut()?.remove("seq");
                    first.get_or_insert(event.seq);
                    Some(item)
                })
                .collect();
            if gone {
                // Going on from here must not find the same events missing again.
                let known = first.map_or(next, |seq| seq - 1);
                let missing = json!({
                    "type": EVENTS_MISSING,
                    "time": timestamp(Utc::now()),
                    "cursor": cursor_from_seq(epoch, known),
                });
                items.insert(0, missing);
            }
            if !items.is_empty() || tokio::time::Instant::now() >= deadline {
                return Ok(json!({"items": items, "since": cursor_from_seq(epoch, since)}));
            }
        }
    }
}

fn items_of(answer: Result<String, String>, field: &str) -> Result<Vec<Value>, Failure> {
    let answer = answer.map_err(Failure::from_calendar)?;
    let mut answer: Value = serde_json::from_str(&answer).map_err(Failure::internal)?;
    match answer[field].take() {
        Value::Array(items) => Ok(items),
        _ => Err(Failure::internal("no list")),
    }
}

/// A meeting chat is a conversation like any other here.
fn own_names(mut item: Value) -> Value {
    if let Some(fields) = item.as_object_mut()
        && let Some(id) = fields.remove("meeting_chat_id")
    {
        fields.insert("conversation_id".to_owned(), id);
    }
    item
}

fn files_of(message: &Value) -> Vec<Value> {
    let message_id = message["id"].as_str().unwrap_or_default();
    let entry = |id: String, kind: &Value, name: &Value, size: &Value| {
        json!({
            "id": id,
            "message_id": message_id,
            "type": kind,
            "name": name,
            "size": size,
            "sender": message["sender"],
            "time": message["time"],
        })
    };
    let list = |field: &str| message[field].as_array().cloned().unwrap_or_default();
    let pictures = list("images").into_iter().filter_map(|image| {
        let id = image["image_id"].as_str()?;
        Some(entry(
            format!("{message_id}/{PICTURE_PREFIX}{id}"),
            &json!("picture"),
            &image["alt"],
            &Value::Null,
        ))
    });
    let files = list("files").into_iter().filter_map(|file| {
        let id = file["file_id"].as_str()?;
        Some(entry(
            format!("{message_id}/{id}"),
            &file["type"],
            &file["name"],
            &file["size"],
        ))
    });
    pictures.chain(files).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_call_takes_only_the_reactions_of_teams() {
        for (asked, reaction) in [
            ("like", "like"),
            ("👍", "like"),
            ("👏🏽", "applause"),
            ("❤️", "heart"),
            (" Laugh ", "laugh"),
            ("😮", "surprised"),
        ] {
            assert_eq!(super::call_reaction(asked), Some(reaction), "{asked}");
        }
        for other in ["", "🚀", "hello"] {
            assert_eq!(super::call_reaction(other), None, "{other}");
        }
    }
}
