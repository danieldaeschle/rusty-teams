use std::collections::BTreeMap;

use chrono::{DateTime, Local, NaiveTime, Utc};
use clap::{Subcommand, ValueEnum};
use serde_json::{Value, json};

use crate::arguments::{Extents, Off, Switch, asked, list, word};
use crate::client::Client;
use crate::failure::Failure;
use crate::output::{Printer, fields, moment, text_of};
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
    /// Hangs up.
    Leave,
    /// Refuses the call that rings.
    Decline,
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
    /// Turns the microphone or the camera off. On is only possible in the app.
    #[command(group = clap::ArgGroup::new("part").required(true).multiple(true))]
    Set {
        #[arg(long, value_name = "off", group = "part")]
        mic: Option<Off>,
        #[arg(long, value_name = "off", group = "part")]
        camera: Option<Off>,
    },
    /// Transfers the running call to somebody else. You confirm it in the app.
    Transfer {
        /// Person id.
        person: String,
        #[command(flatten)]
        review: Review,
    },
    /// Sends a reaction in the running call. You confirm it in the app.
    React {
        /// Reaction name (like, heart, applause, laugh, surprised) or emoji.
        emoji: String,
        #[command(flatten)]
        review: Review,
    },
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum On {
    On,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
pub enum ParticipantRole {
    Presenter,
    Attendee,
}

#[derive(Debug, Subcommand)]
pub enum ParticipantVerb {
    /// People in the running call, including lobby guests.
    List {
        #[command(flatten)]
        extents: Extents,
    },
    /// Invites people into the running call. You confirm it in the app.
    Add {
        #[arg(required = true)]
        people: Vec<String>,
        #[command(flatten)]
        review: Review,
    },
    /// Removes people from the running call. You confirm it in the app.
    Remove {
        #[arg(required = true)]
        people: Vec<String>,
        #[command(flatten)]
        review: Review,
    },
    /// Mutes, lowers hands, spotlights or changes roles in the running call.
    #[command(group = clap::ArgGroup::new("change").required(true).multiple(true))]
    Set {
        #[arg(conflicts_with = "everyone")]
        people: Vec<String>,
        #[arg(long)]
        everyone: bool,
        #[arg(long, value_name = "on", group = "change")]
        muted: Option<On>,
        #[arg(long, value_name = "off", group = "change")]
        hand: Option<Off>,
        #[arg(long, value_name = "on|off", group = "change")]
        spotlight: Option<Switch>,
        #[arg(long, value_name = "presenter|attendee", group = "change")]
        role: Option<ParticipantRole>,
        #[command(flatten)]
        review: Review,
    },
    /// Admits waiting guests from the lobby. You confirm it in the app.
    Admit {
        #[arg(conflicts_with = "everyone")]
        people: Vec<String>,
        #[arg(long)]
        everyone: bool,
        #[command(flatten)]
        review: Review,
    },
    /// Denies waiting guests from the lobby. You confirm it in the app.
    Deny {
        #[arg(required = true)]
        people: Vec<String>,
        #[command(flatten)]
        review: Review,
    },
}

#[derive(Debug, Subcommand)]
pub enum ShareVerb {
    /// Screens and windows available to share.
    List {
        #[command(flatten)]
        extents: Extents,
    },
    /// Starts sharing a screen or window. You confirm it in the app.
    Start {
        /// Source id or exact name, from `share list`.
        source: String,
        /// Also share computer sound.
        #[arg(long)]
        sound: bool,
        #[command(flatten)]
        review: Review,
    },
    /// Stops sharing your screen or window.
    Stop,
}

#[derive(Debug, Subcommand)]
pub enum DeviceVerb {
    /// Microphones, speakers and cameras on this machine.
    List {
        #[command(flatten)]
        extents: Extents,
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
        CallVerb::Leave => ("leave", json!({})),
        CallVerb::Decline => ("decline", json!({})),
        CallVerb::Join { target } => ("join", json!({"target": target})),
        CallVerb::Start {
            conversation,
            video,
            review,
        } => {
            let asked = json!({"conversation": conversation, "video": video});
            return write::run(&client, ["call", "start"], &asked, &review, printer).await;
        }
        CallVerb::Set { mic, camera } => {
            let off = |part: Option<Off>| part.map(|Off::Off| false);
            ("set", json!({"mic": off(mic), "camera": off(camera)}))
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

pub async fn participant(verb: ParticipantVerb, printer: &mut Printer) -> Result<(), Failure> {
    let client = Client::new()?;
    match verb {
        ParticipantVerb::List { extents } => {
            list(
                &client,
                ["participant", "list"],
                serde_json::Map::new(),
                &extents,
                printer,
                |item| {
                    let role = text_of(item, "role");
                    let state = text_of(item, "state");
                    let muted = if item["muted"] == true { "  muted" } else { "" };
                    format!(
                        "{}\t{}\t{role}\t{state}{muted}",
                        text_of(item, "id"),
                        text_of(item, "name")
                    )
                },
            )
            .await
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
            let asked = json!({
                "people": people,
                "everyone": everyone,
                "muted": muted.is_some(),
                "hand_off": hand.is_some(),
                "spotlight": spotlight.map(|value| matches!(value, Switch::On)),
                "role": role.map(|value| match value {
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
            let asked = json!({"people": people, "everyone": everyone});
            write::run(&client, ["participant", "admit"], &asked, &review, printer).await
        }
        ParticipantVerb::Deny { people, review } => {
            let asked = json!({"people": people});
            write::run(&client, ["participant", "deny"], &asked, &review, printer).await
        }
    }
}

pub async fn share(verb: ShareVerb, printer: &mut Printer) -> Result<(), Failure> {
    let client = Client::new()?;
    match verb {
        ShareVerb::List { extents } => {
            list(
                &client,
                ["share", "list"],
                serde_json::Map::new(),
                &extents,
                printer,
                |item| {
                    format!(
                        "{}\t{}\t{}",
                        text_of(item, "id"),
                        text_of(item, "kind"),
                        text_of(item, "name")
                    )
                },
            )
            .await
        }
        ShareVerb::Start {
            source,
            sound,
            review,
        } => {
            let asked = json!({"source": source, "sound": sound.then_some(true)});
            write::run(&client, ["share", "start"], &asked, &review, printer).await
        }
        ShareVerb::Stop => {
            let call = client.ask("share", "stop", &json!({})).await?;
            printer.single(&call, fields)
        }
    }
}

pub async fn device(verb: DeviceVerb, printer: &mut Printer) -> Result<(), Failure> {
    let client = Client::new()?;
    match verb {
        DeviceVerb::List { extents } => {
            list(
                &client,
                ["device", "list"],
                serde_json::Map::new(),
                &extents,
                printer,
                |item| {
                    let mark = if item["selected"] == true { "*" } else { " " };
                    format!(
                        "{mark}\t{}\t{}\t{}",
                        text_of(item, "kind"),
                        text_of(item, "id"),
                        text_of(item, "name")
                    )
                },
            )
            .await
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
    let RecordingVerb::List {
        conversation,
        extents,
    } = verb;
    let client = Client::new()?;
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
