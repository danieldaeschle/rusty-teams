use std::collections::BTreeMap;
use std::path::Path;

use chrono::{DateTime, Local, NaiveTime, Utc};
use clap::{Subcommand, ValueEnum};
use serde_json::{Value, json};

use crate::arguments::{Extents, Off, Switch, asked, list, word};
use crate::client::{Client, Extent};
use crate::failure::Failure;
use crate::output::{Printer, fields, moment, text_of};
use crate::save;
use crate::time;
use crate::write::{self, Review};

#[derive(Debug, Subcommand)]
pub enum CalendarVerb {
    /// Those of your mailbox besides your own, shared ones and those of your groups.
    List {
        #[command(flatten)]
        extents: Extents,
    },
    /// Ticks a calendar in the app or unticks it. Only you see it.
    Set {
        /// Its `id` in `calendar list -o json`.
        calendar: String,
        #[arg(long, value_name = "on|off")]
        shown: Switch,
    },
}

#[derive(Debug, Subcommand)]
pub enum MeetingVerb {
    /// The earliest first. By default today and the next 7 days.
    List {
        /// A time, a date, or 24h and 7d for that long ago.
        #[arg(long, value_name = "T", value_parser = time::parse)]
        since: Option<DateTime<Utc>>,
        /// At most 62 days after --since. +7d is in 7 days.
        #[arg(long, value_name = "T", value_parser = time::parse)]
        until: Option<DateTime<Utc>>,
        /// Of this calendar, as in `calendar list`, and not of your own.
        #[arg(long)]
        calendar: Option<String>,
        #[command(flatten)]
        extents: Extents,
    },
    /// One meeting with its people and its text. Needs the Calendar details setting.
    Get {
        /// Its `id` in `meeting list -o json`.
        meeting: String,
    },
    /// Removes a meeting from your calendar. One you organize is cancelled for everybody. You
    /// confirm it in the app.
    Delete {
        /// Its `id` in `meeting list -o json`, which needs the Calendar details setting.
        meeting: String,
        #[command(flatten)]
        review: Review,
    },
    /// Changes a meeting you organize, of a series only this one. Everybody invited hears of it.
    /// You confirm it in the app. Categories are only yours, so they work for every meeting and
    /// at once.
    #[command(group = clap::ArgGroup::new("change").required(true).multiple(true))]
    Set {
        /// Its `id` in `meeting list -o json`, which needs the Calendar details setting.
        meeting: String,
        #[arg(long, value_name = "TEXT", group = "change")]
        title: Option<String>,
        /// Without --end the meeting stays as long as it was.
        #[arg(long, value_name = "T", value_parser = time::parse, group = "change")]
        start: Option<DateTime<Utc>>,
        #[arg(long, value_name = "T", value_parser = time::parse, group = "change")]
        end: Option<DateTime<Utc>>,
        /// Invites more people, whoever is invited stays.
        #[arg(long, value_name = "EMAIL", num_args = 1.., group = "change")]
        invite: Vec<String>,
        #[arg(long, value_name = "TEXT", group = "change")]
        location: Option<String>,
        /// Replaces the text of the invitation, or - to read it from the input.
        #[arg(long, value_name = "TEXT", group = "change")]
        description: Option<String>,
        /// Exactly these categories. "" takes them all away.
        #[arg(long, value_name = "NAME", num_args = 1.., group = "change")]
        category: Option<Vec<String>>,
        /// Teams options of the meeting, of a series for all of them: lobby=me, mic=off.
        /// `meeting get` shows the names and values. Several at once, but nothing else with them.
        #[arg(long, value_name = "NAME=VALUE", num_args = 1.., group = "change", value_parser = option)]
        option: Vec<(String, String)>,
        #[command(flatten)]
        review: Review,
    },
    /// Sends an invitation on to more people. They get a mail. You confirm it in the app.
    Forward {
        /// Its `id` in `meeting list -o json`, which needs the Calendar details setting.
        meeting: String,
        #[arg(long, value_name = "EMAIL", required = true, num_args = 1..)]
        to: Vec<String>,
        /// A message for them.
        #[arg(long, value_name = "TEXT")]
        comment: Option<String>,
        #[command(flatten)]
        review: Review,
    },
    /// Creates a Teams meeting in your calendar and invites people.
    Create {
        title: String,
        /// 2026-12-24T09:00:00+01:00
        #[arg(long, value_name = "T", value_parser = time::parse)]
        start: DateTime<Utc>,
        #[arg(long, value_name = "T", value_parser = time::parse)]
        end: DateTime<Utc>,
        /// Can be there several times.
        #[arg(long, value_name = "EMAIL")]
        invite: Vec<String>,
        /// Plain text, or - to read it from the input.
        #[arg(long, value_name = "TEXT")]
        description: Option<String>,
        #[command(flatten)]
        review: Review,
    },
    /// Answers an invitation. The organizer gets a mail. You confirm it in the app.
    Respond {
        /// Its `id` in `meeting list -o json`, which needs the Calendar details setting.
        meeting: String,
        answer: MeetingAnswer,
        /// A message for the organizer.
        #[arg(long, value_name = "TEXT")]
        comment: Option<String>,
        #[command(flatten)]
        review: Review,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum MeetingAnswer {
    Yes,
    No,
    Maybe,
}

#[derive(Debug, Subcommand)]
pub enum AvailabilityVerb {
    /// The times people are busy. Everything else is free.
    List {
        #[arg(required = true, value_name = "EMAIL")]
        people: Vec<String>,
        #[arg(long, value_name = "T", value_parser = time::parse)]
        since: DateTime<Utc>,
        /// At most 14 days after --since.
        #[arg(long, value_name = "T", value_parser = time::parse)]
        until: DateTime<Utc>,
    },
}

#[derive(Debug, Subcommand)]
pub enum CallVerb {
    /// The newest first.
    List {
        #[arg(long)]
        missed: bool,
        #[command(flatten)]
        extents: Extents,
    },
    /// The call that runs now.
    Get,
    /// Hangs up. With --for-everyone, ends the meeting for all participants.
    Leave {
        /// End the meeting for everyone (organizers only). You confirm it in the app.
        #[arg(long)]
        for_everyone: bool,
        #[command(flatten)]
        review: Review,
    },
    /// Refuses the call that rings.
    Decline,
    /// Answers the call that rings. You confirm it in the app.
    Accept {
        /// Also with your camera.
        #[arg(long)]
        video: bool,
        #[command(flatten)]
        review: Review,
    },
    /// Opens the screen before a meeting in the app, where you join.
    Join {
        /// The link of a meeting, or a meeting chat.
        target: String,
    },
    /// Calls the people of a chat, with your microphone off. You confirm it in the app.
    Start {
        conversation: String,
        /// Also with your camera.
        #[arg(long)]
        video: bool,
        #[command(flatten)]
        review: Review,
    },
    /// Changes what you do in the call. You confirm in the app what the others notice.
    #[command(group = clap::ArgGroup::new("part").required(true).multiple(true))]
    Set {
        #[arg(
            long,
            value_name = "on|off",
            hide_possible_values = true,
            group = "part"
        )]
        mic: Option<Switch>,
        #[arg(
            long,
            value_name = "on|off",
            hide_possible_values = true,
            group = "part"
        )]
        camera: Option<Switch>,
        /// Raises or lowers your hand.
        #[arg(
            long,
            value_name = "on|off",
            hide_possible_values = true,
            group = "part"
        )]
        hand: Option<Switch>,
        /// Live captions, for you only.
        #[arg(
            long,
            value_name = "on|off",
            hide_possible_values = true,
            group = "part"
        )]
        captions: Option<Switch>,
        /// Holds a call of two or goes on with it.
        #[arg(long, value_name = "on|off", hide_possible_values = true, group = "part",
              conflicts_with_all = ["mic", "camera", "hand", "captions", "record", "locked", "background"])]
        hold: Option<Switch>,
        /// Starts or stops recording or transcription. You confirm it in the app.
        #[arg(long, value_name = "off|audio|video|transcript", group = "part")]
        record: Option<RecordChoice>,
        /// Locks or unlocks the meeting for new participants. You confirm it in the app.
        #[arg(
            long,
            value_name = "on|off",
            hide_possible_values = true,
            group = "part"
        )]
        locked: Option<Switch>,
        /// Camera background: none, blur, or a path to an image file.
        #[arg(long, value_name = "none|blur|PATH", group = "part")]
        background: Option<String>,
        #[command(flatten)]
        review: Review,
    },
    /// Transfers the active call to another person. You confirm it in the app.
    Transfer {
        person: String,
        #[command(flatten)]
        review: Review,
    },
    /// Sends a reaction in the active call. You confirm it in the app.
    React {
        /// like, heart, applause, laugh or surprised, or the emoji of it.
        emoji: String,
        #[command(flatten)]
        review: Review,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum RecordChoice {
    Off,
    Audio,
    Video,
    Transcript,
}

impl RecordChoice {
    fn word(self) -> &'static str {
        match self {
            RecordChoice::Off => "off",
            RecordChoice::Audio => "audio",
            RecordChoice::Video => "video",
            RecordChoice::Transcript => "transcript",
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum DeviceVerb {
    /// Microphones, speakers and cameras on this computer.
    List,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum On {
    On,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ParticipantRole {
    Presenter,
    Attendee,
}

#[derive(Debug, Subcommand)]
pub enum ShareVerb {
    /// The screens and windows you can share in the call.
    List,
    /// Shares one of them. You confirm it in the app.
    Start {
        /// Its `id` in `share list`.
        source: String,
        /// With the sound of the computer, only for this share.
        #[arg(long)]
        sound: bool,
        #[command(flatten)]
        review: Review,
    },
    /// Stops sharing.
    Stop,
}

#[derive(Debug, Subcommand)]
pub enum ParticipantVerb {
    /// People in the call that runs now, or waiting in its lobby.
    List,
    /// Invites people into the active call. You confirm it in the app.
    Add {
        #[arg(required = true)]
        people: Vec<String>,
        #[command(flatten)]
        review: Review,
    },
    /// Removes people from the active call. You confirm it in the app.
    Remove {
        #[arg(required = true)]
        people: Vec<String>,
        #[command(flatten)]
        review: Review,
    },
    /// Changes participants in the active call. You confirm it in the app.
    #[command(group = clap::ArgGroup::new("change").required(true).multiple(true))]
    Set {
        people: Vec<String>,
        /// Apply to everybody else in the call.
        #[arg(long)]
        everyone: bool,
        /// Mute participants; unmuting is only possible by each person themselves.
        #[arg(long, value_name = "on", group = "change")]
        muted: Option<On>,
        /// Lower raised hands.
        #[arg(long, value_name = "off", group = "change")]
        hand: Option<Off>,
        #[arg(long, value_name = "on|off", group = "change")]
        spotlight: Option<Switch>,
        #[arg(long, value_name = "presenter|attendee", group = "change")]
        role: Option<ParticipantRole>,
        #[command(flatten)]
        review: Review,
    },
    /// Admits people waiting in the lobby. You confirm it in the app.
    Admit {
        people: Vec<String>,
        /// Admit everyone waiting in the lobby.
        #[arg(long)]
        everyone: bool,
        #[command(flatten)]
        review: Review,
    },
    /// Denies people waiting in the lobby. You confirm it in the app.
    Deny {
        #[arg(required = true)]
        people: Vec<String>,
        #[command(flatten)]
        review: Review,
    },
}

#[derive(Debug, Subcommand)]
pub enum RecordingVerb {
    /// The newest first, as far as the app has the messages of the chat.
    List {
        /// The meeting chat, as in `meeting list`.
        conversation: String,
        #[command(flatten)]
        extents: Extents,
    },
    /// Saves the video of one.
    Get {
        conversation: String,
        /// The id from `recording list`.
        recording: String,
        /// A file, a folder (ends with /) or - for the output. Nothing is overwritten.
        #[arg(long, value_name = "PATH")]
        to: String,
    },
    /// Deletes one of a meeting you organized, for everybody. You confirm it in the app.
    Delete {
        conversation: String,
        /// The id from `recording list`.
        recording: String,
        #[command(flatten)]
        review: Review,
    },
}

#[derive(Debug, Subcommand)]
pub enum AttendanceVerb {
    /// Of the newest meeting in this chat.
    Get {
        /// The meeting chat, as in `meeting list`.
        conversation: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum TranscriptVerb {
    /// Of the newest recording, or live captions while you are in the meeting.
    Get {
        /// The meeting chat, as in `meeting list`.
        conversation: String,
        /// One occurrence of a recurring meeting (`recording_id` in `meeting list`).
        #[arg(long)]
        recording: Option<String>,
    },
}

pub async fn meeting(verb: MeetingVerb, printer: &mut Printer) -> Result<(), Failure> {
    let client = Client::new()?;
    match verb {
        MeetingVerb::List {
            since,
            until,
            calendar,
            extents,
        } => {
            let asked = asked([
                ("since", json!(since.unwrap_or_else(today))),
                ("until", json!(until)),
                ("calendar", json!(calendar)),
            ]);
            list(
                &client,
                ["meeting", "list"],
                asked,
                &extents,
                printer,
                |item| {
                    format!(
                        "{} - {}  {}  {}",
                        moment(item, "start"),
                        moment(item, "end"),
                        text_of(item, "title"),
                        text_of(item, "conversation_id"),
                    )
                },
            )
            .await
        }
        MeetingVerb::Create {
            title,
            start,
            end,
            invite,
            description,
            review,
        } => {
            let description = description
                .map(|text| write::text(Some(text)))
                .transpose()?;
            let asked = asked([
                ("title", json!(title)),
                ("start", json!(start)),
                ("end", json!(end)),
                ("invite", json!(invite)),
                ("description", json!(description)),
            ]);
            let asked = Value::Object(asked);
            write::run(&client, ["meeting", "create"], &asked, &review, printer).await
        }
        MeetingVerb::Get { meeting } => {
            let asked = json!({"meeting": meeting});
            let item = client.ask("meeting", "get", &asked).await?;
            printer.single(&item, fields)
        }
        MeetingVerb::Delete { meeting, review } => {
            let asked = json!({"meeting": meeting});
            write::run(&client, ["meeting", "delete"], &asked, &review, printer).await
        }
        MeetingVerb::Set {
            meeting,
            title,
            start,
            end,
            invite,
            location,
            description,
            category,
            option,
            review,
        } => {
            let description = description
                .map(|text| write::text(Some(text)))
                .transpose()?;
            let private = category.is_some();
            let asked = json!({
                "meeting": meeting,
                "title": title,
                "start": start,
                "end": end,
                "invite": invite,
                "location": location,
                "description": description,
                "categories": category,
                "options": option.into_iter().collect::<BTreeMap<_, _>>(),
            });
            if private {
                let done = client.ask("meeting", "set", &asked).await?;
                return printer.single(&done, fields);
            }
            write::run(&client, ["meeting", "set"], &asked, &review, printer).await
        }
        MeetingVerb::Forward {
            meeting,
            to,
            comment,
            review,
        } => {
            let asked = json!({
                "meeting": meeting,
                "to": to,
                "comment": comment.unwrap_or_default(),
            });
            write::run(&client, ["meeting", "forward"], &asked, &review, printer).await
        }
        MeetingVerb::Respond {
            meeting,
            answer,
            comment,
            review,
        } => {
            let asked = json!({
                "meeting": meeting,
                "answer": word(answer),
                "comment": comment.unwrap_or_default(),
            });
            write::run(&client, ["meeting", "respond"], &asked, &review, printer).await
        }
    }
}

fn option(text: &str) -> Result<(String, String), String> {
    let (name, value) = text
        .split_once('=')
        .ok_or("an option is written NAME=VALUE, for example lobby=me")?;
    Ok((name.trim().to_owned(), value.trim().to_owned()))
}

pub async fn calendar(verb: CalendarVerb, printer: &mut Printer) -> Result<(), Failure> {
    let client = Client::new()?;
    let extents = match verb {
        CalendarVerb::List { extents } => extents,
        CalendarVerb::Set { calendar, shown } => {
            let asked = json!({"calendar": calendar, "shown": shown == Switch::On});
            let done = client.ask("calendar", "set", &asked).await?;
            return printer.single(&done, fields);
        }
    };
    list(
        &client,
        ["calendar", "list"],
        asked([]),
        &extents,
        printer,
        |item| {
            let part = |field| text_of(item, field);
            format!("{}  {}  {}", part("title"), part("kind"), part("id"))
        },
    )
    .await
}

fn today() -> DateTime<Utc> {
    let now = Local::now();
    let midnight = now.date_naive().and_time(NaiveTime::MIN);
    midnight
        .and_local_timezone(Local)
        .earliest()
        .unwrap_or(now)
        .to_utc()
}

pub async fn availability(verb: AvailabilityVerb, printer: &mut Printer) -> Result<(), Failure> {
    let AvailabilityVerb::List {
        people,
        since,
        until,
    } = verb;
    let client = Client::new()?;
    let asked = json!({"people": people, "since": since, "until": until});
    let mut answer = client.ask("availability", "list", &asked).await?;
    let Value::Array(items) = answer["items"].take() else {
        return Err(Failure::internal("the app answered without a list"));
    };
    printer.items(items, |item| {
        let mut lines = vec![text_of(item, "email")];
        if !item["error"].is_null() {
            lines.push(format!("  {}", text_of(item, "error")));
        }
        for slot in item["busy"].as_array().into_iter().flatten() {
            lines.push(format!(
                "  {} - {}  {}",
                moment(slot, "start"),
                moment(slot, "end"),
                text_of(slot, "status"),
            ));
        }
        lines.join("\n")
    })?;
    printer.end(None)
}

pub async fn call(verb: CallVerb, printer: &mut Printer) -> Result<(), Failure> {
    let client = Client::new()?;
    let (verb, request) = match verb {
        CallVerb::List { missed, extents } => {
            return calls(&client, missed, &extents, printer).await;
        }
        CallVerb::Get => ("get", json!({})),
        CallVerb::Leave {
            for_everyone,
            review,
        } => {
            if for_everyone {
                return write::run(&client, ["call", "end"], &json!({}), &review, printer).await;
            }
            ("leave", json!({}))
        }
        CallVerb::Decline => ("decline", json!({})),
        CallVerb::Accept { video, review } => {
            let asked = json!({"video": video});
            return write::run(&client, ["call", "accept"], &asked, &review, printer).await;
        }
        CallVerb::Join { target } => ("join", json!({"target": target})),
        CallVerb::Start {
            conversation,
            video,
            review,
        } => {
            let asked = json!({"conversation": conversation, "video": video});
            return write::run(&client, ["call", "start"], &asked, &review, printer).await;
        }
        CallVerb::Set {
            mic,
            camera,
            hand,
            captions,
            hold,
            record,
            locked,
            background,
            review,
        } => {
            let on = |part: Option<Switch>| part.map(|part| part == Switch::On);
            let background = background.map(|value| match value.as_str() {
                "none" | "blur" => value,
                _ => {
                    let path = Path::new(&value);
                    if path.is_relative()
                        && let Ok(cwd) = std::env::current_dir()
                    {
                        cwd.join(path).display().to_string()
                    } else {
                        value
                    }
                }
            });
            let asked = json!({
                "mic": on(mic),
                "camera": on(camera),
                "hand": on(hand),
                "captions": on(captions),
                "hold": on(hold),
                "record": record.map(RecordChoice::word),
                "locked": on(locked),
                "background": background,
            });
            return write::run(&client, ["call", "set"], &asked, &review, printer).await;
        }
        CallVerb::Transfer { person, review } => {
            let asked = json!({"person": person});
            return write::run(&client, ["call", "transfer"], &asked, &review, printer).await;
        }
        CallVerb::React { emoji, review } => {
            let asked = json!({"emoji": emoji});
            return write::run(&client, ["call", "react"], &asked, &review, printer).await;
        }
    };
    let call = client.ask("call", verb, &request).await?;
    printer.single(&call, fields)
}

pub async fn device(verb: DeviceVerb, printer: &mut Printer) -> Result<(), Failure> {
    let client = Client::new()?;
    match verb {
        DeviceVerb::List => {
            let mut answer = client.ask("device", "list", &json!({})).await?;
            let Value::Array(items) = answer["items"].take() else {
                return Err(Failure::internal("the app answered without a list"));
            };
            printer.items(items, |item| {
                let selected = if item["selected"] == true {
                    " (selected)"
                } else {
                    ""
                };
                format!(
                    "{}  {}  {}{selected}",
                    text_of(item, "id"),
                    text_of(item, "kind"),
                    text_of(item, "name"),
                )
            })?;
            printer.end(None)
        }
    }
}

pub async fn share(verb: ShareVerb, printer: &mut Printer) -> Result<(), Failure> {
    let client = Client::new()?;
    match verb {
        ShareVerb::List => {
            let mut answer = client.ask("share", "list", &json!({})).await?;
            let Value::Array(items) = answer["items"].take() else {
                return Err(Failure::internal("the app answered without a list"));
            };
            printer.items(items, |item| {
                format!("{}  {}", text_of(item, "id"), text_of(item, "title"))
            })?;
            printer.end(None)
        }
        ShareVerb::Start {
            source,
            sound,
            review,
        } => {
            let asked = json!({"source": source, "sound": sound});
            write::run(&client, ["share", "start"], &asked, &review, printer).await
        }
        ShareVerb::Stop => {
            let answer = client.ask("share", "stop", &json!({})).await?;
            printer.single(&answer, fields)
        }
    }
}

pub async fn participant(verb: ParticipantVerb, printer: &mut Printer) -> Result<(), Failure> {
    let client = Client::new()?;
    match verb {
        ParticipantVerb::List => {
            let mut answer = client.ask("participant", "list", &json!({})).await?;
            let Value::Array(items) = answer["items"].take() else {
                return Err(Failure::internal("the app answered without a list"));
            };
            printer.items(items, |item| {
                let mut tags = Vec::new();
                if item["self"] == true {
                    tags.push("you".to_owned());
                }
                if let Some(role) = item["role"].as_str() {
                    tags.push(role.to_owned());
                }
                if item["muted"] == true {
                    tags.push("muted".to_owned());
                }
                if item["hand_raised"] == true {
                    tags.push("hand".to_owned());
                }
                if item["spotlighted"] == true {
                    tags.push("spotlight".to_owned());
                }
                let details = if tags.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", tags.join(", "))
                };
                format!(
                    "{}  {}  {}{details}",
                    text_of(item, "id"),
                    text_of(item, "state"),
                    text_of(item, "name")
                )
            })?;
            printer.end(None)
        }
        ParticipantVerb::Add { people, review } => {
            let asked = json!({"people": people});
            write::run(&client, ["participant", "add"], &asked, &review, printer).await
        }
        ParticipantVerb::Remove { people, review } => {
            let asked = json!({"people": people});
            write::run(&client, ["participant", "remove"], &asked, &review, printer).await
        }
        ParticipantVerb::Set {
            people,
            everyone,
            muted,
            hand,
            spotlight,
            role,
            review,
        } => {
            if !everyone && people.is_empty() {
                return Err(Failure::argument("name a person or pass --everyone"));
            }
            if everyone && !people.is_empty() {
                return Err(Failure::argument("pass people or --everyone, not both"));
            }
            let asked = json!({
                "people": people,
                "everyone": everyone,
                "muted": muted.map(|On::On| true),
                "hand": hand.map(|Off::Off| false),
                "spotlight": spotlight.map(|switch| matches!(switch, Switch::On)),
                "role": role.map(|role| match role {
                    ParticipantRole::Presenter => "presenter",
                    ParticipantRole::Attendee => "attendee",
                }),
            });
            write::run(&client, ["participant", "set"], &asked, &review, printer).await
        }
        ParticipantVerb::Admit {
            people,
            everyone,
            review,
        } => {
            if !everyone && people.is_empty() {
                return Err(Failure::argument("name a person or pass --everyone"));
            }
            if everyone && !people.is_empty() {
                return Err(Failure::argument("pass people or --everyone, not both"));
            }
            let asked = json!({
                "people": people,
                "everyone": everyone,
            });
            write::run(&client, ["participant", "admit"], &asked, &review, printer).await
        }
        ParticipantVerb::Deny { people, review } => {
            let asked = json!({"people": people});
            write::run(&client, ["participant", "deny"], &asked, &review, printer).await
        }
    }
}

async fn calls(
    client: &Client,
    missed: bool,
    extents: &Extents,
    printer: &mut Printer,
) -> Result<(), Failure> {
    let asked = asked([("missed", json!(missed))]);
    list(client, ["call", "list"], asked, extents, printer, |item| {
        let part = |field| text_of(item, field);
        let way = if item["incoming"] == true {
            "in"
        } else {
            "out"
        };
        format!(
            "{}  {way}  {}  {}",
            part("time"),
            part("outcome"),
            part("person")
        )
    })
    .await
}

pub async fn recording(verb: RecordingVerb, printer: &mut Printer) -> Result<(), Failure> {
    let client = Client::new()?;
    let (conversation, extents) = match verb {
        RecordingVerb::List {
            conversation,
            extents,
        } => (conversation, extents),
        RecordingVerb::Get {
            conversation,
            recording,
            to,
        } => {
            // A recording loads for minutes, so a target that is taken is said first.
            let named = asked([("conversation", json!(conversation))]);
            let mut name = None;
            client
                .list("recording", "list", named, &Extent::default(), |items| {
                    let found = items.iter().find(|item| item["id"] == json!(recording));
                    name = name
                        .take()
                        .or_else(|| found?["name"].as_str().map(str::to_owned));
                    Ok(())
                })
                .await?;
            if let Some(name) = name {
                save::prepare(&to, &name)?;
            }
            let asked = json!({"conversation": conversation, "recording": recording});
            let saved = client.ask("recording", "get", &asked).await?;
            let part = |field: &str| saved[field].as_str().unwrap_or_default();
            return match save::take(Path::new(part("path")), &to, part("name"))? {
                Some(path) => {
                    let item = json!({
                        "id": saved["id"],
                        "path": path.to_string_lossy(),
                        "size": saved["size"],
                    });
                    printer.single(&item, |item| text_of(item, "path"))
                }
                None => Ok(()),
            };
        }
        RecordingVerb::Delete {
            conversation,
            recording,
            review,
        } => {
            let asked = json!({"conversation": conversation, "recording": recording});
            return write::run(&client, ["recording", "delete"], &asked, &review, printer).await;
        }
    };
    let asked = asked([("conversation", json!(conversation))]);
    list(
        &client,
        ["recording", "list"],
        asked,
        &extents,
        printer,
        |item| {
            let part = |field| text_of(item, field);
            format!("{}  {}  {}", part("start"), part("name"), part("id"))
        },
    )
    .await
}

pub async fn attendance(verb: AttendanceVerb, printer: &mut Printer) -> Result<(), Failure> {
    let AttendanceVerb::Get { conversation } = verb;
    let client = Client::new()?;
    let everybody = Extents::everything();
    let asked = asked([("conversation", json!(conversation))]);
    list(
        &client,
        ["attendance", "get"],
        asked,
        &everybody,
        printer,
        |item| {
            let part = |field| text_of(item, field);
            let minutes = item["duration_seconds"].as_u64().unwrap_or_default() / 60;
            format!("{}  {minutes} min  {}", part("joined_at"), part("name"))
        },
    )
    .await
}

pub async fn transcript(verb: TranscriptVerb, printer: &mut Printer) -> Result<(), Failure> {
    let TranscriptVerb::Get {
        conversation,
        recording,
    } = verb;
    let client = Client::new()?;
    let asked = json!({"conversation": conversation, "recording": recording});
    let item = client.ask("transcript", "get", &asked).await?;
    printer.single(&item, transcript_text)
}

fn transcript_text(item: &Value) -> String {
    let head = json!({
        "recording_name": item["recording_name"],
        "created_at": item["created_at"],
    });
    let mut lines = vec![fields(&head)];
    for turn in item["turns"].as_array().into_iter().flatten() {
        let seconds = turn["start_seconds"].as_f64().unwrap_or_default() as u64;
        let (hours, minutes) = (seconds / 3600, seconds / 60 % 60);
        lines.push(format!(
            "{hours:02}:{minutes:02}:{:02}  {}: {}",
            seconds % 60,
            text_of(turn, "speaker"),
            text_of(turn, "text"),
        ));
    }
    for caption in item["live_captions"].as_array().into_iter().flatten() {
        lines.push(format!(
            "{}  {}: {}",
            moment(caption, "at"),
            text_of(caption, "speaker"),
            text_of(caption, "text"),
        ));
    }
    lines.retain(|line| !line.is_empty());
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::transcript_text;

    #[test]
    fn a_transcript_reads_line_by_line() {
        let shown = transcript_text(&json!({
            "recording_name": "Sprint review",
            "created_at": null,
            "turns": [{"speaker": "Mara", "start_seconds": 3723.4, "text": "Done"}],
            "live_captions": [],
        }));
        assert_eq!(shown, "recording_name: Sprint review\n01:02:03  Mara: Done");
    }
}
