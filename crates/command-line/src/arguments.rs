use std::path::Path;

use chrono::{DateTime, Utc};
use clap::{CommandFactory as _, Parser, Subcommand, ValueEnum};
use serde_json::{Map, Value, json};

use crate::client::{Client, Extent};
use crate::event::EventVerb;
use crate::failure::Failure;
use crate::meeting::{
    AttendanceVerb, AvailabilityVerb, CalendarVerb, CallVerb, DeviceVerb, MeetingVerb,
    ParticipantVerb, RecordingVerb, ShareVerb, TranscriptVerb,
};
use crate::output::{Format, Printer, fields, moment, text_of};
use crate::write::{self, Review};
use crate::{save, time};

/// Reads and writes in your Teams chats and channels through the running Rusty Teams app.
///
/// It sees what is allowed in Rusty Teams Settings > MCP and CLI, and what it writes waits there for
/// your review, unless you turned that off. Without a command, the app starts.
#[derive(Debug, Parser)]
#[command(name = "teams", bin_name = "teams", version, max_term_width = 100)]
pub struct Arguments {
    /// The account the app was started with (--account).
    #[arg(long, global = true, value_name = "NAME")]
    pub account: Option<String>,
    #[arg(long, short, global = true, value_enum, default_value = "text")]
    pub output: Format,
    #[command(subcommand)]
    pub noun: Noun,
}

#[derive(Debug, Subcommand)]
pub enum Noun {
    /// The app itself.
    App {
        #[command(subcommand)]
        verb: AppVerb,
    },
    /// The organizations of your account.
    Org {
        #[command(subcommand)]
        verb: OrgVerb,
    },
    /// Notifications, sounds and the tray on this device.
    Setting {
        #[command(subcommand)]
        verb: SettingVerb,
    },
    /// The agents you set up.
    Agent {
        #[command(subcommand)]
        verb: crate::run::AgentVerb,
    },
    /// What your agents do and did.
    Run {
        #[command(subcommand)]
        verb: crate::run::RunVerb,
    },
    /// Chats, meeting chats and channels.
    Conversation {
        #[command(subcommand)]
        verb: ConversationVerb,
    },
    /// The sections of your chat list.
    Folder {
        #[command(subcommand)]
        verb: FolderVerb,
    },
    /// What you typed in a conversation and did not send.
    Draft {
        #[command(subcommand)]
        verb: DraftVerb,
    },
    /// Teams with a channel you allowed.
    Team {
        #[command(subcommand)]
        verb: TeamVerb,
    },
    /// The apps and pages at the top of a channel.
    Tab {
        #[command(subcommand)]
        verb: TabVerb,
    },
    /// Finds GIFs for message send, as the picker of the message box does.
    Gif {
        #[command(subcommand)]
        verb: GifVerb,
    },
    /// The people of a conversation.
    Member {
        #[command(subcommand)]
        verb: MemberVerb,
    },
    /// Mentions, reactions and calls: what the bell in the app shows.
    Activity {
        #[command(subcommand)]
        verb: ActivityVerb,
    },
    /// People in the chats you allowed.
    Person {
        #[command(subcommand)]
        verb: PersonVerb,
    },
    /// Whether somebody is available, busy or away.
    Presence {
        #[command(subcommand)]
        verb: PresenceVerb,
    },
    /// Your automatic replies in Teams and Outlook.
    Absence {
        #[command(subcommand)]
        verb: AbsenceVerb,
    },
    /// Messages.
    Message {
        #[command(subcommand)]
        verb: MessageVerb,
    },
    /// Your reactions to messages.
    Reaction {
        #[command(subcommand)]
        verb: ReactionVerb,
    },
    /// Pictures and files of messages.
    File {
        #[command(subcommand)]
        verb: FileVerb,
    },
    /// Calendars besides your own.
    Calendar {
        #[command(subcommand)]
        verb: CalendarVerb,
    },
    /// Your calendar.
    Meeting {
        #[command(subcommand)]
        verb: MeetingVerb,
    },
    /// When people are busy.
    Availability {
        #[command(subcommand)]
        verb: AvailabilityVerb,
    },
    /// Your calls and the one that runs now.
    Call {
        #[command(subcommand)]
        verb: CallVerb,
    },
    /// Your screen or a window in the call that runs now.
    Share {
        #[command(subcommand)]
        verb: ShareVerb,
    },
    /// People in the call that runs now.
    Participant {
        #[command(subcommand)]
        verb: ParticipantVerb,
    },
    /// Microphones, speakers and cameras on this computer.
    Device {
        #[command(subcommand)]
        verb: DeviceVerb,
    },
    /// Recordings of a meeting.
    Recording {
        #[command(subcommand)]
        verb: RecordingVerb,
    },
    /// Who was in a meeting you organized.
    Attendance {
        #[command(subcommand)]
        verb: AttendanceVerb,
    },
    /// What was said in a meeting.
    Transcript {
        #[command(subcommand)]
        verb: TranscriptVerb,
    },
    /// What happens in Teams, as it happens.
    Event {
        #[command(subcommand)]
        verb: EventVerb,
    },
}

#[derive(Debug, Clone, clap::Args)]
pub struct Extents {
    /// How many to show.
    #[arg(long, value_name = "N", default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..))]
    limit: u32,
    /// Go on where an earlier list ended.
    #[arg(long, value_name = "C")]
    cursor: Option<String>,
    /// Everything, instead of --limit.
    #[arg(long, conflicts_with = "limit")]
    all: bool,
}

impl Extents {
    /// For a list that is always given whole.
    pub fn everything() -> Extents {
        Extents {
            limit: 1,
            cursor: None,
            all: true,
        }
    }

    fn extent(&self) -> Extent {
        Extent {
            limit: (!self.all).then_some(self.limit as usize),
            cursor: self.cursor.clone(),
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum AppVerb {
    /// Whether the app runs, is connected, and what the command may see.
    Status,
    /// Shows a conversation in the app, as a click on it does. It is read then.
    Open {
        conversation: String,
        /// Goes to this message.
        message: Option<String>,
    },
    /// Writes the files for a bug report on this computer and shows where. Look through them
    /// before you send them.
    Report,
    /// Restarts the app into an update that is ready. Without one the app looks for it.
    Update,
    /// Quits the app. During a call it asks in its window first.
    Quit,
    /// The script that completes commands in your shell.
    Completion { shell: clap_complete::Shell },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Importance {
    Normal,
    Important,
    Urgent,
}

impl Importance {
    fn word(self) -> &'static str {
        match self {
            Importance::Normal => "normal",
            Importance::Important => "important",
            Importance::Urgent => "urgent",
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum Kind {
    Chat,
    Meeting,
    Channel,
}

#[derive(Debug, Subcommand)]
pub enum ConversationVerb {
    /// The newest first.
    List {
        #[arg(long)]
        kind: Option<Kind>,
        /// Only titles with this text.
        #[arg(long, value_name = "TEXT")]
        title: Option<String>,
        #[arg(long)]
        unread: bool,
        /// Only channels of this team (id).
        #[arg(long)]
        team: Option<String>,
        /// Only what is in this folder of the chat list (id).
        #[arg(long)]
        folder: Option<String>,
        #[command(flatten)]
        extents: Extents,
    },
    Get {
        conversation: String,
    },
    /// Changes it in your own list. Nobody else notices.
    #[command(group = clap::ArgGroup::new("change").required(true).multiple(true))]
    Set {
        conversation: String,
        #[arg(long, value_name = "on|off", group = "change")]
        pinned: Option<Switch>,
        /// Only chats and meeting chats.
        #[arg(long, value_name = "on|off", group = "change")]
        muted: Option<Switch>,
        #[arg(long, value_name = "on|off", group = "change")]
        hidden: Option<Switch>,
        /// On only for channels: in a chat others could see that you read it. Off only for chats.
        #[arg(long, value_name = "on|off", group = "change")]
        read: Option<Switch>,
        /// Into this section of yours, or none to take it out.
        #[arg(long, group = "change")]
        folder: Option<String>,
        /// The name of a group chat, for everybody in it. You confirm it in the app.
        #[arg(long, group = "change",
            conflicts_with_all = ["pinned", "muted", "hidden", "read", "folder"])]
        title: Option<String>,
        #[command(flatten)]
        review: Review,
    },
    /// Starts a chat with one person, or a group. You confirm it in the app.
    Create {
        /// Their ids, as in `person search`.
        #[arg(long = "member", value_name = "PERSON", required = true, num_args = 1..)]
        members: Vec<String>,
        /// The name of a group.
        #[arg(long)]
        title: Option<String>,
        #[command(flatten)]
        review: Review,
    },
    /// Removes the messages of a chat so far, for you only and for good. You confirm it in the app.
    Clear {
        conversation: String,
        #[command(flatten)]
        review: Review,
    },
    /// Leaves a group chat. You confirm it in the app.
    Leave {
        conversation: String,
        #[command(flatten)]
        review: Review,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Switch {
    On,
    Off,
}

#[derive(Debug, Subcommand)]
pub enum FolderVerb {
    /// In the order of the chat list.
    List {
        #[command(flatten)]
        extents: Extents,
    },
    Create {
        title: String,
    },
    /// Renames a section you made, or moves it in the chat list.
    #[command(group = clap::ArgGroup::new("change").required(true).multiple(true))]
    Set {
        folder: String,
        #[arg(long, group = "change")]
        title: Option<String>,
        /// The place it should stand in `folder list`, counting from 1.
        #[arg(long, group = "change", value_parser = clap::value_parser!(u32).range(1..))]
        position: Option<u32>,
    },
    /// Deletes a section you made. Its conversations stay in the chat list.
    Delete {
        folder: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum DraftVerb {
    Get {
        conversation: String,
    },
    /// Puts a text in the compose box, in place of what is there. It is not sent.
    Set {
        conversation: String,
        /// Markdown, or - to read it from the input.
        text: String,
    },
    Delete {
        conversation: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum TeamVerb {
    List {
        #[command(flatten)]
        extents: Extents,
    },
    /// Hides or shows a team in your own list. Nobody else notices.
    Set {
        team: String,
        #[arg(long, value_name = "on|off")]
        hidden: Switch,
    },
}

#[derive(Debug, Subcommand)]
pub enum SettingVerb {
    List {
        #[command(flatten)]
        extents: Extents,
    },
    Get {
        /// Its `key` in `setting list`.
        key: String,
    },
    /// Works at once.
    Set {
        /// Its `key` in `setting list`.
        key: String,
        /// on, off, or a name like the one it has now.
        value: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum OrgVerb {
    List {
        #[command(flatten)]
        extents: Extents,
    },
}

#[derive(Debug, Subcommand)]
pub enum GifVerb {
    Search {
        query: String,
        #[command(flatten)]
        extents: Extents,
    },
}

#[derive(Debug, Subcommand)]
pub enum TabVerb {
    List {
        /// A channel.
        conversation: String,
        #[command(flatten)]
        extents: Extents,
    },
}

#[derive(Debug, Subcommand)]
pub enum MemberVerb {
    /// Of a channel, the people who wrote in it.
    List {
        conversation: String,
        /// Also asks Teams whether they are available, busy or away. Only for chats.
        #[arg(long)]
        presence: bool,
        #[command(flatten)]
        extents: Extents,
    },
    /// Adds people to a group chat. They do not see earlier messages. You confirm it in the app.
    Add {
        conversation: String,
        #[arg(required = true)]
        people: Vec<String>,
        #[command(flatten)]
        review: Review,
    },
    /// Takes people out of a group chat. You confirm it in the app.
    Remove {
        conversation: String,
        #[arg(required = true)]
        people: Vec<String>,
        #[command(flatten)]
        review: Review,
    },
}

#[derive(Debug, Subcommand)]
pub enum ActivityVerb {
    /// Newest first, of the conversations you allowed.
    List {
        #[arg(long)]
        unread: bool,
        #[command(flatten)]
        extents: Extents,
    },
    /// Marks an entry as read.
    Set {
        activity: String,
        #[arg(long, value_name = "on")]
        read: On,
    },
}

/// For what cannot be taken back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum On {
    On,
}

#[derive(Debug, Subcommand)]
pub enum PersonVerb {
    /// What the profile card in the app shows.
    Get {
        /// Its id, as in `person search`, or `me`.
        person: String,
    },
    /// Changes what the app keeps about somebody. Nobody else notices.
    #[command(group = clap::ArgGroup::new("keep").required(true).multiple(true))]
    Set {
        /// Their id, as in `person search`.
        person: String,
        /// The app tells you when they are available or offline.
        #[arg(long, value_name = "on|off", group = "keep")]
        followed: Option<Switch>,
        #[arg(long, value_name = "on|off", group = "keep")]
        speed_dial: Option<Switch>,
    },
    /// By a part of the name.
    Search {
        query: String,
        #[command(flatten)]
        extents: Extents,
    },
}

#[derive(Debug, Subcommand)]
pub enum AbsenceVerb {
    Get,
    /// Turns the automatic replies on. You confirm it in the app.
    Set {
        /// What people in your organization get, or - to read it from the input.
        #[arg(long, value_name = "TEXT")]
        reply: String,
        /// What people outside get. Without it they get no reply.
        #[arg(long, value_name = "TEXT")]
        external_reply: Option<String>,
        /// From now on when it is left out.
        #[arg(long, value_name = "T", value_parser = time::parse, requires = "until")]
        since: Option<DateTime<Utc>>,
        /// Without it the replies go out until you turn them off.
        #[arg(long, value_name = "T", value_parser = time::parse)]
        until: Option<DateTime<Utc>>,
        #[command(flatten)]
        review: Review,
    },
    /// Turns the automatic replies off. You confirm it in the app.
    Clear {
        #[command(flatten)]
        review: Review,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum OwnStatus {
    Available,
    Busy,
    /// Do not disturb.
    Dnd,
    /// Be right back.
    Brb,
    Away,
    /// Appear offline.
    Offline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Place {
    Office,
    Remote,
}

#[derive(Debug, Subcommand)]
pub enum PresenceVerb {
    /// Of up to 20 people by their id, without one your own.
    Get { people: Vec<String> },
    /// Sets your own status. You confirm it in the app.
    #[command(group = clap::ArgGroup::new("part").required(true).multiple(true))]
    Set {
        #[arg(long, group = "part")]
        status: Option<OwnStatus>,
        /// The text others see with your name.
        #[arg(long, value_name = "TEXT", group = "part")]
        message: Option<String>,
        /// Where you work today.
        #[arg(long, group = "part")]
        location: Option<Place>,
        /// How long the status and the message stay (30m, 2h).
        #[arg(long = "for", value_name = "D", value_parser = time::parse_span)]
        duration: Option<std::time::Duration>,
        #[command(flatten)]
        review: Review,
    },
    /// Back to the automatic status, without a message and a place. You confirm it in the app.
    Clear {
        #[command(flatten)]
        review: Review,
    },
}

/// For what is only turned on in the app.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Off {
    Off,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum MessageState {
    Sent,
    Scheduled,
}

#[derive(Debug, Subcommand)]
pub enum MessageVerb {
    /// The newest first. Without a conversation: all allowed ones, by default the last 24 hours.
    ///
    /// Older messages of a chat are loaded from Teams. Channels end with what the app has stored.
    List {
        conversation: Option<String>,
        /// Only this thread of a channel (id of its first message).
        #[arg(long, value_name = "MESSAGE")]
        thread: Option<String>,
        /// A time, a date, or 24h and 7d for that long ago.
        #[arg(long, value_name = "T", value_parser = time::parse)]
        since: Option<DateTime<Utc>>,
        #[arg(long, value_name = "T", value_parser = time::parse)]
        until: Option<DateTime<Utc>>,
        /// Only unread ones, without a conversation.
        #[arg(long, conflicts_with = "conversation")]
        unread: bool,
        /// Only what you saved, the last saved first. Of all allowed conversations or of one.
        #[arg(long, conflicts_with_all = ["thread", "unread", "pinned"])]
        saved: bool,
        /// Only what is pinned in this conversation.
        #[arg(long, requires = "conversation", conflicts_with_all = ["thread", "unread"])]
        pinned: bool,
        /// scheduled: what you scheduled, the next one first. Its time is when it goes out.
        #[arg(long, default_value = "sent")]
        state: MessageState,
        #[command(flatten)]
        extents: Extents,
    },
    Get {
        conversation: String,
        message: String,
    },
    /// Changes only what you see, except --pinned.
    #[command(group = clap::ArgGroup::new("mark").required(true).multiple(true))]
    Set {
        conversation: String,
        message: String,
        /// Among the messages you saved for later.
        #[arg(long, value_name = "on|off", group = "mark")]
        saved: Option<Switch>,
        /// Marks the chat as unread from this message on.
        #[arg(long, value_name = "off", group = "mark")]
        read: Option<Off>,
        /// You hear of new replies to this post. Only in a channel.
        #[arg(long, value_name = "on|off", group = "mark")]
        followed: Option<Switch>,
        /// For everybody in the chat. You confirm it in the app.
        #[arg(long, value_name = "on|off", group = "mark",
            conflicts_with_all = ["saved", "read", "followed"])]
        pinned: Option<Switch>,
        #[command(flatten)]
        review: Review,
    },
    /// Sends a message, or a new post in a channel.
    Send {
        conversation: String,
        /// Markdown, or - to read it from the input. @Full Name mentions a member.
        text: Option<String>,
        /// In a channel the thread it goes into, in a chat the message it quotes.
        #[arg(long, value_name = "MESSAGE")]
        reply_to: Option<String>,
        /// The title of a new post in a channel.
        #[arg(long)]
        subject: Option<String>,
        /// Urgent notifies everyone in the chat every 2 minutes for 20 minutes.
        #[arg(long)]
        importance: Option<Importance>,
        /// A GIF by its address from teams gif search.
        #[arg(long, value_name = "URL")]
        gif: Option<String>,
        /// A picture in the message, up to 4.
        #[arg(long = "image", value_name = "PATH")]
        images: Vec<String>,
        /// An attached file, up to 4. Paths need review unless allowed in MCP and CLI settings.
        #[arg(long = "file", value_name = "PATH")]
        files: Vec<String>,
        /// Teams sends it at this time, at most 7 days ahead. Only with text.
        #[arg(long, value_name = "T", value_parser = time::parse,
            conflicts_with_all = ["images", "files", "subject", "importance", "gif"])]
        at: Option<DateTime<Utc>>,
        #[command(flatten)]
        review: Review,
    },
    /// Forwards a message to a chat, with its pictures and files.
    Forward {
        conversation: String,
        message: String,
        /// The chat it goes to.
        #[arg(long, value_name = "CONVERSATION")]
        to: String,
        /// Markdown above the forwarded message, or - to read it from the input.
        #[arg(long)]
        comment: Option<String>,
        #[command(flatten)]
        review: Review,
    },
    /// Changes the text of a message of yours.
    Edit {
        conversation: String,
        message: String,
        /// Markdown, or - to read it from the input.
        text: String,
        #[command(flatten)]
        review: Review,
    },
    /// Deletes a message of yours.
    Delete {
        conversation: String,
        message: String,
        #[command(flatten)]
        review: Review,
    },
    /// Brings back a message of yours that you deleted here in the last 24 hours.
    ///
    /// The others see it again, so you confirm it in the app.
    Restore {
        conversation: String,
        message: String,
        #[command(flatten)]
        review: Review,
    },
    /// Shows a message in another language. Only you see the translation.
    Translate {
        conversation: String,
        message: String,
        /// Such as fr or pt-BR. Without it the one from Settings.
        #[arg(long, value_name = "CODE")]
        language: Option<String>,
    },
    /// Searches what the app has stored. Every word can be the start of a word.
    Search {
        query: String,
        #[arg(long = "in", value_name = "CONVERSATION")]
        conversation: Option<String>,
        /// Name or id of who wrote it.
        #[arg(long, value_name = "PERSON")]
        from: Option<String>,
        #[arg(long, value_name = "T", value_parser = time::parse)]
        since: Option<DateTime<Utc>>,
        #[arg(long, value_name = "T", value_parser = time::parse)]
        until: Option<DateTime<Utc>>,
        #[command(flatten)]
        extents: Extents,
    },
}

#[derive(Debug, Subcommand)]
pub enum ReactionVerb {
    Add {
        conversation: String,
        message: String,
        emoji: String,
        #[command(flatten)]
        review: Review,
    },
    Remove {
        conversation: String,
        message: String,
        emoji: String,
        #[command(flatten)]
        review: Review,
    },
}

#[derive(Debug, Subcommand)]
pub enum FileVerb {
    /// The pictures and files of messages, newest first.
    List {
        conversation: String,
        /// Only those of this message.
        #[arg(long)]
        message: Option<String>,
        #[command(flatten)]
        extents: Extents,
    },
    /// Puts files into the files of a channel, up to 4. You confirm it in the app.
    Add {
        /// A channel.
        conversation: String,
        #[arg(required = true, value_name = "PATH")]
        files: Vec<String>,
        #[command(flatten)]
        review: Review,
    },
    /// Saves one as it was sent.
    Get {
        conversation: String,
        /// The id from `file list`.
        file: String,
        /// A file, a folder (ends with /) or - for the output. Nothing is overwritten.
        #[arg(long, value_name = "PATH")]
        to: String,
    },
}

/// The arguments that have a value, as the app takes them.
pub fn asked<const N: usize>(values: [(&str, Value); N]) -> Map<String, Value> {
    values
        .into_iter()
        .filter(|(_, value)| !value.is_null() && value != &json!(false))
        .map(|(name, value)| (name.to_owned(), value))
        .collect()
}

pub async fn app(verb: AppVerb, printer: &mut Printer) -> Result<(), Failure> {
    match verb {
        AppVerb::Completion { shell } => {
            // Written at once: the generator panics when the output is closed early.
            let mut script = Vec::new();
            clap_complete::generate(shell, &mut Arguments::command(), "teams", &mut script);
            std::io::Write::write_all(&mut std::io::stdout(), &script)?;
            Ok(())
        }
        AppVerb::Update => {
            let done = Client::new()?.ask("app", "update", &json!({})).await?;
            printer.single(&done, |item| text_of(item, "state"))
        }
        AppVerb::Quit => {
            let done = Client::new()?.ask("app", "quit", &json!({})).await?;
            printer.single(&done, |item| text_of(item, "state"))
        }
        AppVerb::Report => {
            let done = Client::new()?.ask("app", "report", &json!({})).await?;
            printer.single(&done, |item| text_of(item, "path"))
        }
        AppVerb::Open {
            conversation,
            message,
        } => {
            let asked = json!({"conversation": conversation, "message": message});
            let done = Client::new()?.ask("app", "open", &asked).await?;
            printer.single(&done, fields)
        }
        AppVerb::Status => {
            let status = match Client::new() {
                Ok(client) => client.ask("app", "status", &json!({})).await,
                Err(failure) => Err(failure),
            };
            match status {
                Ok(status) => {
                    printer.single(&status, status_text)?;
                    if status["signed_in"] == false {
                        return Err(Failure::new("signed_out", "not signed in to Teams"));
                    }
                    Ok(())
                }
                Err(failure) => {
                    // A script reads the state here too, not only from the exit code.
                    let state = json!({"running": false, "reason": failure.code});
                    if failure.exit_code() == 3 {
                        printer.single(&state, fields)?;
                    }
                    Err(failure)
                }
            }
        }
    }
}

fn status_text(status: &Value) -> String {
    let own = json!({
        "running": status["running"],
        "version": status["version"],
        "connected": status["connected"],
        "signed_in": status["signed_in"],
    });
    let allowed = fields(&status["allowed"]).replace('\n', "\n  ");
    format!("{}\nallowed:\n  {allowed}", fields(&own))
}

pub async fn conversation(verb: ConversationVerb, printer: &mut Printer) -> Result<(), Failure> {
    let client = Client::new()?;
    match verb {
        ConversationVerb::List {
            kind,
            title,
            unread,
            team,
            folder,
            extents,
        } => {
            let kind = kind
                .as_ref()
                .and_then(ValueEnum::to_possible_value)
                .map(|kind| kind.get_name().to_owned());
            let asked = asked([
                ("kind", json!(kind)),
                ("title", json!(title)),
                ("unread", json!(unread)),
                ("team", json!(team)),
                ("folder", json!(folder)),
            ]);
            list(
                &client,
                ["conversation", "list"],
                asked,
                &extents,
                printer,
                |item| {
                    let unread = if item["unread"] == true { "*" } else { " " };
                    let title = match item["team"].as_str() {
                        Some(_) => {
                            format!("{} / {}", text_of(item, "team"), text_of(item, "title"))
                        }
                        None => text_of(item, "title"),
                    };
                    format!(
                        "{} {unread} {:7}  {title}  {}",
                        moment(item, "last_message_at"),
                        text_of(item, "kind"),
                        text_of(item, "id"),
                    )
                },
            )
            .await
        }
        ConversationVerb::Get { conversation } => {
            let item = client
                .ask(
                    "conversation",
                    "get",
                    &json!({"conversation": conversation}),
                )
                .await?;
            printer.single(&item, fields)
        }
        ConversationVerb::Create {
            members,
            title,
            review,
        } => {
            let asked = json!({"people": members, "title": title});
            write::run(
                &client,
                ["conversation", "create"],
                &asked,
                &review,
                printer,
            )
            .await
        }
        ConversationVerb::Clear {
            conversation,
            review,
        } => {
            let asked = json!({"conversation": conversation});
            write::run(&client, ["conversation", "clear"], &asked, &review, printer).await
        }
        ConversationVerb::Leave {
            conversation,
            review,
        } => {
            let asked = json!({"conversation": conversation});
            write::run(&client, ["conversation", "leave"], &asked, &review, printer).await
        }
        ConversationVerb::Set {
            conversation,
            title: Some(title),
            review,
            ..
        } => {
            let asked = json!({"conversation": conversation, "title": title});
            let command = ["conversation", "rename"];
            write::run(&client, command, &asked, &review, printer).await
        }
        ConversationVerb::Set {
            conversation,
            pinned,
            muted,
            hidden,
            read,
            folder,
            title: None,
            review: _,
        } => {
            let on = |switch: Option<Switch>| switch.map(|switch| switch == Switch::On);
            let asked = json!({
                "conversation": conversation,
                "pinned": on(pinned),
                "muted": on(muted),
                "hidden": on(hidden),
                "read": on(read),
                "folder": folder,
            });
            let done = client.ask("conversation", "set", &asked).await?;
            printer.single(&done, fields)
        }
    }
}

pub async fn folder(verb: FolderVerb, printer: &mut Printer) -> Result<(), Failure> {
    let client = Client::new()?;
    let (verb, asked_for) = match verb {
        FolderVerb::List { extents } => return folders(&client, &extents, printer).await,
        FolderVerb::Create { title } => ("create", json!({"title": title})),
        FolderVerb::Set {
            folder,
            title,
            position,
        } => (
            "set",
            json!({"folder": folder, "title": title, "position": position}),
        ),
        FolderVerb::Delete { folder } => ("delete", json!({"folder": folder})),
    };
    let done = client.ask("folder", verb, &asked_for).await?;
    printer.single(&done, fields)
}

pub async fn draft(verb: DraftVerb, printer: &mut Printer) -> Result<(), Failure> {
    let client = Client::new()?;
    let (verb, asked_for) = match verb {
        DraftVerb::Get { conversation } => ("get", json!({"conversation": conversation})),
        DraftVerb::Set { conversation, text } => {
            let text = write::text(Some(text))?;
            ("set", json!({"conversation": conversation, "text": text}))
        }
        DraftVerb::Delete { conversation } => ("delete", json!({"conversation": conversation})),
    };
    let done = client.ask("draft", verb, &asked_for).await?;
    printer.single(&done, fields)
}

async fn folders(client: &Client, extents: &Extents, printer: &mut Printer) -> Result<(), Failure> {
    list(
        client,
        ["folder", "list"],
        asked([]),
        extents,
        printer,
        |item| format!("{}  {}", text_of(item, "title"), text_of(item, "id")),
    )
    .await
}

pub async fn team(verb: TeamVerb, printer: &mut Printer) -> Result<(), Failure> {
    let client = Client::new()?;
    match verb {
        TeamVerb::List { extents } => {
            list(
                &client,
                ["team", "list"],
                asked([]),
                &extents,
                printer,
                |item| format!("{}  {}", text_of(item, "title"), text_of(item, "id")),
            )
            .await
        }
        TeamVerb::Set { team, hidden } => {
            let asked = json!({"team": team, "hidden": hidden == Switch::On});
            let done = client.ask("team", "set", &asked).await?;
            printer.single(&done, fields)
        }
    }
}

pub async fn setting(verb: SettingVerb, printer: &mut Printer) -> Result<(), Failure> {
    let client = Client::new()?;
    let item = match verb {
        SettingVerb::List { extents } => {
            return list(
                &client,
                ["setting", "list"],
                asked([]),
                &extents,
                printer,
                |item| format!("{}: {}", text_of(item, "key"), text_of(item, "value")),
            )
            .await;
        }
        SettingVerb::Get { key } => {
            let asked = json!({"key": key});
            client.ask("setting", "get", &asked).await?
        }
        SettingVerb::Set { key, value } => {
            let asked = json!({"key": key, "value": value});
            client.ask("setting", "set", &asked).await?
        }
    };
    printer.single(&item, fields)
}

pub async fn org(verb: OrgVerb, printer: &mut Printer) -> Result<(), Failure> {
    let OrgVerb::List { extents } = verb;
    list(
        &Client::new()?,
        ["org", "list"],
        asked([]),
        &extents,
        printer,
        |item| {
            let mark = if item["shown"] == true { "*" } else { " " };
            format!("{mark} {}  {}", text_of(item, "name"), text_of(item, "id"))
        },
    )
    .await
}

pub async fn gif(verb: GifVerb, printer: &mut Printer) -> Result<(), Failure> {
    let GifVerb::Search { query, extents } = verb;
    list(
        &Client::new()?,
        ["gif", "search"],
        asked([("query", json!(query))]),
        &extents,
        printer,
        |item| format!("{}  {}", text_of(item, "title"), text_of(item, "url")),
    )
    .await
}

pub async fn tab(verb: TabVerb, printer: &mut Printer) -> Result<(), Failure> {
    let TabVerb::List {
        conversation,
        extents,
    } = verb;
    list(
        &Client::new()?,
        ["tab", "list"],
        asked([("conversation", json!(conversation))]),
        &extents,
        printer,
        |item| format!("{}  {}", text_of(item, "title"), text_of(item, "url")),
    )
    .await
}

fn person_line(item: &Value) -> String {
    let own = if item["me"] == true { " (me)" } else { "" };
    let state = match item["availability"].as_str() {
        Some(availability) => format!("  {availability}"),
        None => String::new(),
    };
    let (name, id) = (text_of(item, "name"), text_of(item, "id"));
    format!("{name}{own}{state}  {id}")
}

pub async fn activity(verb: ActivityVerb, printer: &mut Printer) -> Result<(), Failure> {
    let client = Client::new()?;
    match verb {
        ActivityVerb::List { unread, extents } => {
            let asked = asked([("unread", json!(unread))]);
            list(
                &client,
                ["activity", "list"],
                asked,
                &extents,
                printer,
                |item| {
                    let mark = if item["read"] == true { " " } else { "*" };
                    let part = |field| text_of(item, field);
                    format!(
                        "{mark} {}  {}  {}  {}: {}  {}",
                        part("time"),
                        part("kind"),
                        part("conversation"),
                        part("sender"),
                        part("snippet"),
                        part("id"),
                    )
                },
            )
            .await
        }
        ActivityVerb::Set {
            activity,
            read: On::On,
        } => {
            let done = client
                .ask("activity", "set", &json!({"activity": activity}))
                .await?;
            printer.single(&done, fields)
        }
    }
}

pub async fn person(verb: PersonVerb, printer: &mut Printer) -> Result<(), Failure> {
    let client = Client::new()?;
    let (query, extents) = match verb {
        PersonVerb::Search { query, extents } => (query, extents),
        PersonVerb::Set {
            person,
            followed,
            speed_dial,
        } => {
            let on = |switch: Option<Switch>| switch.map(|switch| switch == Switch::On);
            let asked = json!({
                "person": person,
                "followed": on(followed),
                "speed_dial": on(speed_dial),
            });
            let done = client.ask("person", "set", &asked).await?;
            return printer.single(&done, fields);
        }
        PersonVerb::Get { person } => {
            let item = (client.ask("person", "get", &json!({"person": person}))).await?;
            return printer.single(&item, fields);
        }
    };
    let asked = asked([("query", json!(query))]);
    list(
        &client,
        ["person", "search"],
        asked,
        &extents,
        printer,
        person_line,
    )
    .await
}

pub async fn absence(verb: AbsenceVerb, printer: &mut Printer) -> Result<(), Failure> {
    let client = Client::new()?;
    match verb {
        AbsenceVerb::Get => {
            let item = client.ask("absence", "get", &json!({})).await?;
            printer.single(&item, fields)
        }
        AbsenceVerb::Set {
            reply,
            external_reply,
            since,
            until,
            review,
        } => {
            let asked = json!({
                "reply": write::text(Some(reply))?,
                "external_reply": external_reply,
                "since": since,
                "until": until,
            });
            write::run(&client, ["absence", "set"], &asked, &review, printer).await
        }
        AbsenceVerb::Clear { review } => {
            write::run(&client, ["absence", "clear"], &json!({}), &review, printer).await
        }
    }
}

/// The value as it is written on the command line.
pub fn word(value: impl ValueEnum) -> Option<String> {
    Some(value.to_possible_value()?.get_name().to_owned())
}

pub async fn presence(verb: PresenceVerb, printer: &mut Printer) -> Result<(), Failure> {
    let client = Client::new()?;
    let people = match verb {
        PresenceVerb::Get { people } => people,
        PresenceVerb::Set {
            status,
            message,
            location,
            duration,
            review,
        } => {
            let asked = json!({
                "status": status.map(word),
                "message": message,
                "location": location.map(word),
                "for_seconds": duration.map(|duration| duration.as_secs()),
            });
            return write::run(&client, ["presence", "set"], &asked, &review, printer).await;
        }
        PresenceVerb::Clear { review } => {
            let command = ["presence", "clear"];
            return write::run(&client, command, &json!({}), &review, printer).await;
        }
    };
    let extents = Extents::everything();
    let asked = asked([("people", json!(people))]);
    list(
        &client,
        ["presence", "get"],
        asked,
        &extents,
        printer,
        person_line,
    )
    .await
}

pub async fn member(verb: MemberVerb, printer: &mut Printer) -> Result<(), Failure> {
    let client = Client::new()?;
    let (verb, conversation, people, review) = match verb {
        MemberVerb::List {
            conversation,
            presence,
            extents,
        } => return members(&client, conversation, presence, &extents, printer).await,
        MemberVerb::Add {
            conversation,
            people,
            review,
        } => ("add", conversation, people, review),
        MemberVerb::Remove {
            conversation,
            people,
            review,
        } => ("remove", conversation, people, review),
    };
    let asked = json!({"conversation": conversation, "people": people});
    write::run(&client, ["member", verb], &asked, &review, printer).await
}

async fn members(
    client: &Client,
    conversation: String,
    presence: bool,
    extents: &Extents,
    printer: &mut Printer,
) -> Result<(), Failure> {
    let asked = asked([
        ("conversation", json!(conversation)),
        ("presence", json!(presence)),
    ]);
    list(
        client,
        ["member", "list"],
        asked,
        extents,
        printer,
        person_line,
    )
    .await
}

pub async fn message(verb: MessageVerb, printer: &mut Printer) -> Result<(), Failure> {
    let client = Client::new()?;
    match verb {
        MessageVerb::List {
            conversation,
            thread,
            since,
            until,
            unread,
            saved,
            pinned,
            state,
            extents,
        } => {
            let asked = asked([
                ("conversation", json!(conversation)),
                ("thread", json!(thread)),
                ("since", json!(since)),
                ("until", json!(until)),
                ("unread", json!(unread)),
                ("saved", json!(saved)),
                ("pinned", json!(pinned)),
                ("scheduled", json!(state == MessageState::Scheduled)),
            ]);
            list(
                &client,
                ["message", "list"],
                asked,
                &extents,
                printer,
                message_line,
            )
            .await
        }
        MessageVerb::Get {
            conversation,
            message,
        } => {
            let asked = json!({"conversation": conversation, "message": message});
            let item = client.ask("message", "get", &asked).await?;
            printer.single(&item, fields)
        }
        MessageVerb::Set {
            conversation,
            message,
            saved,
            read,
            followed,
            pinned,
            review,
        } => {
            let asked = json!({
                "conversation": conversation,
                "message": message,
                "saved": saved.map(|saved| saved == Switch::On),
                "read": read.map(|Off::Off| false),
                "followed": followed.map(|followed| followed == Switch::On),
                "pinned": pinned.map(|pinned| pinned == Switch::On),
            });
            if pinned.is_some() {
                return write::run(&client, ["message", "set"], &asked, &review, printer).await;
            }
            let done = client.ask("message", "set", &asked).await?;
            printer.single(&done, fields)
        }
        MessageVerb::Send {
            conversation,
            text,
            reply_to,
            subject,
            importance,
            gif,
            images,
            files,
            at,
            review,
        } => {
            let asked = asked([
                ("conversation", json!(conversation)),
                ("text", json!(write::text(text)?)),
                ("reply_to", json!(reply_to)),
                ("subject", json!(subject)),
                ("importance", json!(importance.map(Importance::word))),
                ("gif", json!(gif)),
                ("images", json!(write::absolute(images)?)),
                ("files", json!(write::absolute(files)?)),
                ("at", json!(at)),
            ]);
            let asked = Value::Object(asked);
            write::run(&client, ["message", "send"], &asked, &review, printer).await
        }
        MessageVerb::Forward {
            conversation,
            message,
            to,
            comment,
            review,
        } => {
            let comment = comment.map(|text| write::text(Some(text))).transpose()?;
            let asked = json!({
                "conversation": conversation,
                "message": message,
                "to": to,
                "comment": comment.unwrap_or_default(),
            });
            write::run(&client, ["message", "forward"], &asked, &review, printer).await
        }
        MessageVerb::Edit {
            conversation,
            message,
            text,
            review,
        } => {
            let text = write::text(Some(text))?;
            let asked = json!({"conversation": conversation, "message": message, "text": text});
            write::run(&client, ["message", "edit"], &asked, &review, printer).await
        }
        MessageVerb::Delete {
            conversation,
            message,
            review,
        } => {
            let asked = json!({"conversation": conversation, "message": message});
            write::run(&client, ["message", "delete"], &asked, &review, printer).await
        }
        MessageVerb::Restore {
            conversation,
            message,
            review,
        } => {
            let asked = json!({"conversation": conversation, "message": message});
            write::run(&client, ["message", "restore"], &asked, &review, printer).await
        }
        MessageVerb::Translate {
            conversation,
            message,
            language,
        } => {
            let asked =
                json!({"conversation": conversation, "message": message, "language": language});
            let item = client.ask("message", "translate", &asked).await?;
            printer.single(&item, fields)
        }
        MessageVerb::Search {
            query,
            conversation,
            from,
            since,
            until,
            extents,
        } => {
            let asked = asked([
                ("query", json!(query)),
                ("in", json!(conversation)),
                ("from", json!(from)),
                ("since", json!(since)),
                ("until", json!(until)),
            ]);
            list(
                &client,
                ["message", "search"],
                asked,
                &extents,
                printer,
                message_line,
            )
            .await
        }
    }
}

pub async fn reaction(verb: ReactionVerb, printer: &mut Printer) -> Result<(), Failure> {
    let client = Client::new()?;
    let (verb, conversation, message, emoji, review) = match verb {
        ReactionVerb::Add {
            conversation,
            message,
            emoji,
            review,
        } => ("add", conversation, message, emoji, review),
        ReactionVerb::Remove {
            conversation,
            message,
            emoji,
            review,
        } => ("remove", conversation, message, emoji, review),
    };
    let asked = json!({"conversation": conversation, "message": message, "emoji": emoji});
    write::run(&client, ["reaction", verb], &asked, &review, printer).await
}

fn message_line(item: &Value) -> String {
    let place = match item["conversation"].as_str() {
        Some(_) => format!("[{}] ", text_of(item, "conversation")),
        None => String::new(),
    };
    let text = match item["text"].as_str() {
        Some(_) => text_of(item, "text"),
        None => text_of(item, "snippet"),
    };
    let sender = match item["sender"].as_str() {
        Some(_) => format!("{}: ", text_of(item, "sender")),
        None => String::new(),
    };
    format!(
        "{}  {place}{sender}{text}  {}",
        moment(item, "time"),
        text_of(item, "id"),
    )
}

pub async fn file(verb: FileVerb, printer: &mut Printer) -> Result<(), Failure> {
    let client = Client::new()?;
    match verb {
        FileVerb::List {
            conversation,
            message,
            extents,
        } => {
            let asked = asked([
                ("conversation", json!(conversation)),
                ("message", json!(message)),
            ]);
            list(
                &client,
                ["file", "list"],
                asked,
                &extents,
                printer,
                |item| {
                    format!(
                        "{}  {:8}  {}  {}",
                        moment(item, "time"),
                        text_of(item, "type"),
                        text_of(item, "name"),
                        text_of(item, "id"),
                    )
                },
            )
            .await
        }
        FileVerb::Add {
            conversation,
            files,
            review,
        } => {
            let asked = json!({"conversation": conversation, "files": write::absolute(files)?});
            write::run(&client, ["file", "add"], &asked, &review, printer).await
        }
        FileVerb::Get {
            conversation,
            file,
            to,
        } => {
            let asked = json!({"conversation": conversation, "file": file});
            let saved = client.ask("file", "get", &asked).await?;
            let part = |field: &str| saved[field].as_str().unwrap_or_default();
            let name = format!("{}-{}", part("message_id"), part("name"));
            match save::copy(Path::new(part("path")), &to, &name)? {
                Some(path) => {
                    let item = json!({
                        "id": saved["id"],
                        "path": path.to_string_lossy(),
                        "size": saved["size"],
                    });
                    printer.single(&item, |item| text_of(item, "path"))
                }
                None => Ok(()),
            }
        }
    }
}

pub async fn list(
    client: &Client,
    [noun, verb]: [&str; 2],
    asked: Map<String, Value>,
    extents: &Extents,
    printer: &mut Printer,
    line: fn(&Value) -> String,
) -> Result<(), Failure> {
    let next = client
        .list(noun, verb, asked, &extents.extent(), |items| {
            printer.items(items, line)
        })
        .await;
    match next {
        Ok(next) => printer.end(next),
        Err(failure) => {
            // What came before the failure counts, and `next_cursor` tells where to go on.
            printer.end_early(failure.next_cursor.clone())?;
            Err(failure)
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::{CommandFactory as _, Parser as _};

    use super::Arguments;

    #[test]
    fn the_interface_is_sound_and_every_noun_is_known() {
        Arguments::command().debug_assert();
        for noun in Arguments::command().get_subcommands() {
            assert!(crate::is_command(&[noun.get_name().to_owned()]));
        }
    }

    #[test]
    fn global_flags_work_on_both_sides() {
        for line in [
            "teams --account work -o json message list 19:x --all",
            "teams message list 19:x --all -o json --account work",
        ] {
            let arguments = Arguments::try_parse_from(line.split(' ')).unwrap();
            assert_eq!(arguments.account.as_deref(), Some("work"));
            assert_eq!(arguments.output, crate::output::Format::Json);
        }
        assert!(Arguments::try_parse_from(["teams", "message", "list", "--limit", "0"]).is_err());
    }

    #[test]
    fn pinned_messages_need_a_conversation_and_saved_ones_do_not() {
        let parses = |line: &str| Arguments::try_parse_from(line.split(' ')).is_ok();
        assert!(parses("teams message list --saved"));
        assert!(parses("teams message list 19:x --saved --since 7d"));
        assert!(parses("teams event watch --once --quiet 5 --since v1:a:b"));
        assert!(!parses("teams event watch --quiet 5"));
        assert!(!parses("teams event watch --once --quiet 51"));
        assert!(parses("teams message list 19:x --pinned"));
        assert!(!parses("teams message list --pinned"));
        assert!(!parses("teams message list 19:x --pinned --saved"));
        assert!(parses("teams message list --state scheduled --until +7d"));
        assert!(!parses("teams message list --state later"));
        assert!(parses("teams message set 19:x 1 --saved off"));
        assert!(parses("teams message set 19:x 1 --followed on"));
        assert!(parses("teams message set 19:x 1 --pinned on --no-wait"));
        assert!(!parses("teams message set 19:x 1 --pinned on --saved on"));
        assert!(parses(
            "teams conversation create --member a b --title Plan"
        ));
        assert!(!parses("teams conversation create --title Plan"));
        assert!(parses("teams conversation clear 19:x --no-wait"));
        assert!(!parses("teams message set 19:x 1"));
        assert!(parses(
            "teams message forward 19:x 1 --to 19:y --comment see"
        ));
        assert!(!parses("teams message forward 19:x 1"));
        assert!(parses("teams message restore 19:x 1 --no-wait"));
        assert!(!parses("teams message restore 19:x"));
        assert!(parses("teams message translate 19:x 1 --language fr"));
        assert!(!parses("teams message translate 19:x 1 --no-wait"));
        assert!(parses("teams recording list 19:meeting_x --limit 3"));
        assert!(parses("teams recording get 19:meeting_x 1 --to ./"));
        assert!(!parses("teams recording get 19:meeting_x 1"));
        assert!(parses("teams recording delete 19:meeting_x 1 --no-wait"));
        assert!(!parses("teams recording delete 19:meeting_x"));
        assert!(parses("teams attendance get 19:meeting_x"));
        assert!(parses("teams call list --missed"));
        assert!(parses("teams call set --mic off"));
        assert!(parses("teams call set --mic on --hand off --no-wait"));
        assert!(parses("teams call set --hold on --timeout 1m"));
        assert!(!parses("teams call set --hold off --mic on"));
        assert!(!parses("teams call set"));
        assert!(parses("teams call leave"));
        assert!(parses("teams call start 19:x --video --timeout 1m"));
        assert!(parses("teams call accept"));
        assert!(parses("teams call accept --video --no-wait"));
        assert!(!parses("teams call join"));
        assert!(parses("teams meeting respond ID no --comment later"));
        assert!(!parses("teams meeting respond ID perhaps"));
        assert!(parses("teams meeting get ID"));
        assert!(parses("teams calendar list"));
        assert!(parses("teams calendar set ID --shown off"));
        assert!(parses("teams agent list"));
        assert!(parses("teams setting list"));
        assert!(parses("teams setting get all_off"));
        assert!(parses("teams setting set all_off on"));
        assert!(!parses("teams setting set all_off"));
        assert!(parses("teams run list --running --limit 3"));
        assert!(parses("teams run get 7"));
        assert!(parses("teams run stop 7"));
        assert!(parses("teams run start answer 19:abc@thread.v2 m1"));
        assert!(!parses("teams calendar set ID"));
        assert!(parses("teams meeting list --calendar ID --until +7d"));
        assert!(parses("teams app open 19:x 1"));
        assert!(parses("teams message send 19:x hi --importance urgent"));
        assert!(!parses("teams message send 19:x hi --importance high"));
        assert!(!parses(
            "teams message send 19:x hi --importance important --at +1h"
        ));
        assert!(parses("teams app report"));
        assert!(parses("teams app update"));
        assert!(parses("teams app quit"));
        assert!(parses("teams org list"));
        assert!(parses("teams file add 19:x a.txt b.txt --no-wait"));
        assert!(!parses("teams file add 19:x"));
        assert!(!parses("teams app open"));
        assert!(parses("teams person get me"));
        assert!(parses("teams person set ID --followed on --speed-dial off"));
        assert!(!parses("teams person set ID"));
        assert!(parses("teams tab list 19:x --limit 5"));
        assert!(parses("teams gif search party --limit 5"));
        assert!(parses(
            "teams message send 19:x --gif https://media.giphy.com/a.gif"
        ));
        assert!(parses("teams meeting delete ID --no-wait"));
        assert!(parses(
            "teams meeting forward ID --to a@example.com b@example.com"
        ));
        assert!(!parses("teams meeting forward ID"));
        assert!(parses(
            "teams meeting set ID --start 2026-12-24T09:00:00Z --invite a@example.com --title Plan"
        ));
        assert!(!parses("teams meeting set ID"));
        assert!(parses("teams meeting set ID --category Blue Green"));
        assert!(parses("teams meeting set ID --option lobby=me mic=off"));
        assert!(!parses("teams meeting set ID --option lobby"));
        assert!(parses(
            "teams conversation set 19:x --title Release --no-wait"
        ));
        assert!(!parses(
            "teams conversation set 19:x --title Release --muted on"
        ));
        assert!(!parses("teams conversation set 19:x --no-wait"));
        assert!(parses("teams conversation leave 19:x"));
        assert!(parses("teams member add 19:x a b --timeout 10m"));
        assert!(!parses("teams member remove 19:x"));
        assert!(parses("teams message set 19:x 1 --read off"));
        assert!(!parses("teams message set 19:x 1 --read on"));
        assert!(parses("teams conversation set 19:x --read off"));
        assert!(parses("teams activity list --unread"));
        assert!(!parses("teams activity set 1"));
        assert!(!parses("teams activity set 1 --read off"));
        assert!(parses("teams person search ada --limit 5"));
        assert!(!parses("teams person search"));
        assert!(parses("teams presence get"));
        assert!(parses("teams absence get"));
        assert!(parses("teams absence set --reply away --until +7d"));
        assert!(!parses("teams absence set --reply away --since +1d"));
        assert!(!parses("teams absence set --until +7d"));
        assert!(parses(
            "teams presence set --status dnd --message focus --for 2h"
        ));
        assert!(!parses("teams presence set --for 2h"));
        assert!(!parses("teams presence set --status asleep"));
        assert!(parses("teams presence clear --no-wait"));
        assert!(parses("teams presence get 8:orgid:a 8:orgid:b"));
        assert!(parses("teams draft set 19:x hello"));
        assert!(!parses("teams draft set 19:x"));
        assert!(parses("teams message send 19:x hello --at +1d"));
        assert!(!parses(
            "teams message send 19:x hello --at +1d --file a.pdf"
        ));
    }

    #[test]
    fn a_change_of_the_list_names_what_changes() {
        let parses = |line: &str| Arguments::try_parse_from(line.split(' ')).is_ok();
        assert!(parses(
            "teams conversation set 19:x --muted on --pinned off"
        ));
        assert!(parses("teams conversation set 19:x --folder none"));
        assert!(parses("teams folder set work --title Projects"));
        assert!(parses("teams folder set work --position 2"));
        assert!(parses(
            "teams folder set work --title Projects --position 2"
        ));
        assert!(!parses("teams folder set work"));
        assert!(!parses("teams folder set work --position 0"));
        assert!(!parses("teams conversation set 19:x"));
        assert!(!parses("teams conversation set 19:x --muted yes"));
        assert!(parses("teams team set team-1 --hidden on"));
        assert!(parses("teams team set team-1 --hidden off"));
        assert!(!parses("teams team set team-1"));
        assert!(!parses("teams team set team-1 --hidden yes"));
    }

    #[test]
    fn parses_share_commands() {
        let parses = |line: &str| Arguments::try_parse_from(line.split(' ')).is_ok();
        assert!(parses("teams share list"));
        assert!(parses("teams share start window:42"));
        assert!(parses("teams share start window:42 --sound"));
        assert!(!parses("teams share start"));
        assert!(parses("teams share stop"));
    }

    #[test]
    fn parses_participant_commands() {
        let parses = |line: &str| Arguments::try_parse_from(line.split(' ')).is_ok();
        assert!(parses("teams participant list"));
        assert!(parses("teams participant add 8:orgid:a 8:orgid:b"));
        assert!(!parses("teams participant add"));
        assert!(parses("teams participant remove 8:orgid:a"));
        assert!(!parses("teams participant remove"));
        assert!(parses(
            "teams participant set 8:orgid:a --muted on --hand off --spotlight on --role presenter"
        ));
        assert!(parses("teams participant set --everyone --muted on"));
        assert!(!parses("teams participant set 8:orgid:a --muted off"));
        assert!(!parses("teams participant set 8:orgid:a --hand on"));
        assert!(!parses("teams participant set 8:orgid:a"));
        assert!(parses("teams participant admit --everyone"));
        assert!(parses("teams participant admit 8:orgid:g"));
        assert!(parses("teams participant deny 8:orgid:g"));
        assert!(!parses("teams participant deny"));
    }

    #[test]
    fn parses_call_transfer_react_and_device_commands() {
        let parses = |line: &str| Arguments::try_parse_from(line.split(' ')).is_ok();
        assert!(parses("teams call transfer 8:orgid:a"));
        assert!(parses("teams call transfer 8:orgid:a --no-wait"));
        assert!(!parses("teams call transfer"));
        assert!(parses("teams call react like"));
        assert!(parses("teams call react like --no-wait"));
        assert!(!parses("teams call react"));
        assert!(parses("teams device list"));
        assert!(!parses("teams device"));
    }
}
