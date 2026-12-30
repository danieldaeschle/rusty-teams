use std::collections::{BTreeSet, HashMap, HashSet};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chrono::{DateTime, Utc};
use serde_json::Value;
use session::{Method, Request, Scope, Session};

use crate::graph_events::graph_event_page;
use crate::messages::encode;
use crate::transcripts::{
    TranscriptError, TranscriptTurn, Transcripts, chatsvc_failure, newest_transcript,
    parse_transcript_list, parse_turns, share_id, site_origin,
};

const RECORDING_EVENT: &str = "#microsoft.graph.callRecordingEventMessageDetail";
const RECORDING_SUCCESS: &str = "success";
const SITE_SCOPE: &str = ".default";
const ATTENDANCE_SCOPE: &str = "OnlineMeetingArtifact.Read.All";
const REQUEST_PENDING: &str = "pending";
const RECORDING_MESSAGE: &str = "RichText/Media_CallRecording";
const AUDIO_ONLY_MARKER: &str = "videoContent=\"CurtainOnly\"";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Occurrence {
    pub message_id: String,
    pub started_at: Option<DateTime<Utc>>,
    pub recording_url: String,
    pub recording_name: Option<String>,
    pub duration_seconds: Option<u64>,
    pub organizer_id: Option<String>,
    pub audio_only: bool,
    pub file: Option<RecordingFile>,
}

/// Where the message of a recording says the file is. Known to who may not open it, too.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingFile {
    pub drive_id: String,
    pub item_id: String,
}

impl RecordingFile {
    fn url(&self, site: &str, action: &str) -> String {
        format!(
            "{site}/_api/v2.1/drives/{}/items/{}/{action}",
            encode(&self.drive_id),
            encode(&self.item_id)
        )
    }

    pub fn access_request(&self, site: &str, message: &str) -> Request {
        Request {
            method: Method::Post,
            body: Some(serde_json::json!({"message": message})),
            ..Request::get(self.url(site, "requestAccess"))
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordingDetails {
    pub item_url: String,
    /// Where SharePoint takes a new expiry date for the file.
    pub expiry_url: Option<String>,
    pub audio_only: bool,
    pub transcript_only: bool,
    pub duration_seconds: Option<u64>,
    pub expires_at: Option<DateTime<Utc>>,
    pub transcript_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TranscriptFormat {
    Vtt,
    Docx,
}

impl TranscriptFormat {
    pub fn query(self) -> &'static str {
        match self {
            TranscriptFormat::Vtt => "vtt",
            TranscriptFormat::Docx => "docx",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttendanceRecord {
    pub name: String,
    pub email: String,
    /// As the service names it: `Organizer`, `Presenter` or `Attendee`.
    pub role: String,
    pub joined_at: Option<DateTime<Utc>>,
    pub left_at: Option<DateTime<Utc>>,
    pub duration_seconds: u64,
    /// Oldest first: one for each time the person joined.
    pub visits: Vec<AttendanceVisit>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttendanceVisit {
    pub joined_at: Option<DateTime<Utc>>,
    pub left_at: Option<DateTime<Utc>>,
    pub duration_seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AttendanceReport {
    pub started_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
    pub people: Vec<AttendanceRecord>,
}

impl AttendanceReport {
    pub fn meeting_seconds(&self) -> u64 {
        match (self.started_at, self.ended_at) {
            (Some(start), Some(end)) => (end - start).num_seconds().max(0) as u64,
            _ => 0,
        }
    }

    pub fn average_seconds(&self) -> u64 {
        let total: u64 = self
            .people
            .iter()
            .map(|person| person.duration_seconds)
            .sum();
        total / (self.people.len() as u64).max(1)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Attendance {
    TurnedOff,
    Report(AttendanceReport),
}

pub struct Recap<'a> {
    session: &'a Session,
    transcripts: Transcripts<'a>,
}

impl<'a> Recap<'a> {
    pub fn new(session: &'a Session) -> Self {
        Recap {
            session,
            transcripts: Transcripts::new(session),
        }
    }

    pub async fn occurrences(&self, thread_id: &str) -> Result<Vec<Occurrence>, TranscriptError> {
        let mut found = Vec::new();
        let mut audio_only_names = HashSet::new();
        let mut files = HashMap::new();
        self.transcripts
            .visit_message_pages(thread_id, |page| {
                found.extend(parse_occurrences(&graph_event_page(thread_id, page)));
                audio_only_names.extend(parse_audio_only_names(page));
                files.extend(parse_recording_files(page));
                false
            })
            .await?;
        for occurrence in &mut found {
            occurrence.file = files.remove(&occurrence.message_id);
        }
        let occurrences = sorted_occurrences(with_audio_only(found, &audio_only_names));
        let deleted = self.deleted_recordings(&occurrences).await;
        Ok(without_deleted(occurrences, &deleted))
    }

    async fn deleted_recordings(&self, occurrences: &[Occurrence]) -> HashSet<String> {
        let mut deleted = HashSet::new();
        let sites: BTreeSet<String> = occurrences
            .iter()
            .map(|occurrence| site_origin(&occurrence.recording_url))
            .collect();
        for site in sites {
            let urls: Vec<&str> = occurrences
                .iter()
                .map(|occurrence| occurrence.recording_url.as_str())
                .filter(|url| site_origin(url) == site)
                .collect();
            let requests: Vec<Request> = urls
                .iter()
                .map(|url| {
                    Request::get(format!(
                        "{site}/_api/v2.1/shares/{}/driveItem?$select=id",
                        share_id(url)
                    ))
                })
                .collect();
            let Ok(answers) = self
                .session
                .batch(&requests, &Scope::new(site.clone(), SITE_SCOPE))
                .await
            else {
                continue;
            };
            deleted.extend(
                urls.iter()
                    .zip(answers)
                    .filter(|(_, answer)| answer.status == 404)
                    .map(|(url, _)| (*url).to_owned()),
            );
        }
        deleted
    }

    pub async fn details(
        &self,
        occurrence: &Occurrence,
    ) -> Result<RecordingDetails, TranscriptError> {
        let site = site_origin(&occurrence.recording_url);
        let site_scope = Scope::new(site.clone(), SITE_SCOPE);
        let item = self
            .transcripts
            .get(
                &format!(
                    "{site}/_api/v2.1/shares/{}/driveItem?$select=id,parentReference,video,file,media,webUrl,sharepointIds",
                    share_id(&occurrence.recording_url)
                ),
                &site_scope,
                TranscriptError::NoRecording,
            )
            .await?;
        let item_url = item_url(&site, &item).ok_or(TranscriptError::NoRecording)?;
        let expiration = self
            .transcripts
            .get(
                &format!("{item_url}/listItem?$expand=fields($select=_ExpirationDate)"),
                &site_scope,
                TranscriptError::NoRecording,
            )
            .await
            .ok();
        let listing = self
            .transcripts
            .get(
                &format!("{item_url}/media/transcripts"),
                &site_scope,
                TranscriptError::NoTranscript,
            )
            .await
            .ok();
        Ok(RecordingDetails {
            audio_only: occurrence.audio_only || is_audio_only(&item),
            transcript_only: is_transcript_only(&item),
            duration_seconds: item_duration_seconds(&item).or(occurrence.duration_seconds),
            expires_at: expiration.as_ref().and_then(parse_expiration),
            transcript_id: listing
                .as_ref()
                .and_then(|listing| newest_transcript(parse_transcript_list(listing)))
                .map(|transcript| transcript.id),
            expiry_url: expiry_url(&item),
            item_url,
        })
    }

    pub async fn transcript(
        &self,
        details: &RecordingDetails,
    ) -> Result<Vec<TranscriptTurn>, TranscriptError> {
        let transcript_id = details
            .transcript_id
            .as_deref()
            .ok_or(TranscriptError::NoTranscript)?;
        let site_scope = Scope::new(site_origin(&details.item_url), SITE_SCOPE);
        let content = self
            .transcripts
            .get(
                &transcript_url(&details.item_url, transcript_id, "json"),
                &site_scope,
                TranscriptError::NoTranscript,
            )
            .await?;
        Ok(parse_turns(&content))
    }

    pub async fn transcript_file(
        &self,
        details: &RecordingDetails,
        format: TranscriptFormat,
    ) -> Result<Vec<u8>, TranscriptError> {
        let transcript_id = details
            .transcript_id
            .as_deref()
            .ok_or(TranscriptError::NoTranscript)?;
        let site_scope = Scope::new(site_origin(&details.item_url), SITE_SCOPE);
        let request = Request::binary_get(transcript_url(
            &details.item_url,
            transcript_id,
            format.query(),
        ));
        let answer = self
            .session
            .send(request, &site_scope)
            .await
            .map_err(request_failure)?;
        decode_binary(&answer.body).ok_or(TranscriptError::NoTranscript)
    }

    pub async fn delete_recording(
        &self,
        details: &RecordingDetails,
    ) -> Result<(), TranscriptError> {
        let site_scope = Scope::new(site_origin(&details.item_url), SITE_SCOPE);
        self.session
            .request(Method::Delete, &details.item_url, &site_scope, None)
            .await
            .map(|_| ())
            .map_err(request_failure)
    }

    /// Asks the owner of the recording for access. They get a mail from SharePoint.
    pub async fn request_access(
        &self,
        occurrence: &Occurrence,
        message: &str,
    ) -> Result<(), TranscriptError> {
        let file = occurrence
            .file
            .as_ref()
            .ok_or(TranscriptError::NoRecording)?;
        let site = site_origin(&occurrence.recording_url);
        let request = file.access_request(&site, message);
        self.session
            .send(request, &Scope::new(site, SITE_SCOPE))
            .await
            .map(|_| ())
            .map_err(request_failure)
    }

    /// Whether an earlier request for access still waits for its answer.
    pub async fn waits_for_access(&self, occurrence: &Occurrence) -> bool {
        let Some(file) = &occurrence.file else {
            return false;
        };
        let site = site_origin(&occurrence.recording_url);
        let url = file.url(&site, "viewpoint/accessRequest");
        self.session
            .request(Method::Get, &url, &Scope::new(site, SITE_SCOPE), None)
            .await
            .is_ok_and(|answer| answer.body["requestStatus"].as_str() == Some(REQUEST_PENDING))
    }

    /// The recording stays until somebody deletes it.
    pub async fn remove_expiration(
        &self,
        details: &RecordingDetails,
    ) -> Result<(), TranscriptError> {
        let url = details
            .expiry_url
            .as_deref()
            .ok_or(TranscriptError::NoRecording)?;
        let site_scope = Scope::new(site_origin(url), SITE_SCOPE);
        let body = serde_json::json!({"expirationDate": null});
        self.session
            .request(Method::Post, url, &site_scope, Some(body))
            .await
            .map(|_| ())
            .map_err(request_failure)
    }

    /// The report of the meeting that ran at `held_at`, or the one Graph lists first. Every
    /// meeting of a series has its own.
    pub async fn attendance(
        &self,
        thread_id: &str,
        held_at: Option<DateTime<Utc>>,
    ) -> Result<Attendance, TranscriptError> {
        let chat = match crate::chat_listing::aggregator_chat(self.session, thread_id).await {
            Ok(chat) => chat,
            Err(error) => match chatsvc_failure(error) {
                TranscriptError::NoRecording | TranscriptError::AccessDenied => {
                    return Ok(Attendance::TurnedOff);
                }
                error => return Err(error),
            },
        };
        let Some(join_url) = chat
            .pointer("/meetingInformation/meetingJoinUrl")
            .and_then(Value::as_str)
        else {
            return Ok(Attendance::TurnedOff);
        };
        let scope = Scope::graph(ATTENDANCE_SCOPE);
        let lookup = format!(
            "{}/v1.0/me/onlineMeetings?$filter={}&$select=id",
            session::GRAPH,
            encode(&format!("JoinWebUrl eq '{}'", join_url.replace('\'', "''")))
        );
        let meeting_id = match self
            .transcripts
            .get(&lookup, &scope, TranscriptError::NoRecording)
            .await
        {
            Ok(found) => found
                .pointer("/value/0/id")
                .and_then(Value::as_str)
                .map(str::to_owned),
            Err(TranscriptError::NoRecording | TranscriptError::AccessDenied) => None,
            Err(error) => return Err(error),
        };
        let Some(meeting_id) = meeting_id else {
            return Ok(Attendance::TurnedOff);
        };
        let reports_url = format!(
            "{}/v1.0/me/onlineMeetings/{}/attendanceReports",
            session::GRAPH,
            encode(&meeting_id)
        );
        let reports = match self
            .transcripts
            .get(&reports_url, &scope, TranscriptError::NoRecording)
            .await
        {
            Ok(reports) => reports,
            Err(TranscriptError::NoRecording | TranscriptError::AccessDenied) => {
                return Ok(Attendance::TurnedOff);
            }
            Err(error) => return Err(error),
        };
        let Some(report_id) = report_id(&reports, held_at) else {
            return Ok(Attendance::TurnedOff);
        };
        let report = self
            .transcripts
            .get(
                &format!(
                    "{reports_url}/{}?$expand=attendanceRecords",
                    encode(report_id)
                ),
                &scope,
                TranscriptError::NoRecording,
            )
            .await?;
        Ok(Attendance::Report(parse_attendance(&report)))
    }
}

fn request_failure(error: session::Error) -> TranscriptError {
    match error {
        session::Error::Api {
            status: 403 | 401, ..
        } => TranscriptError::AccessDenied,
        error => TranscriptError::Request(error),
    }
}

fn transcript_url(item_url: &str, transcript_id: &str, format: &str) -> String {
    format!(
        "{item_url}/media/transcripts/{}/streamContent?format={format}",
        encode(transcript_id)
    )
}

fn item_url(site: &str, item: &Value) -> Option<String> {
    let drive_id = item
        .pointer("/parentReference/driveId")
        .and_then(Value::as_str)?;
    let item_id = item.get("id").and_then(Value::as_str)?;
    Some(format!(
        "{site}/_api/v2.1/drives/{drive_id}/items/{item_id}"
    ))
}

/// As Teams web builds it: the decoded path of the file with doubled quotes, encoded once.
fn expiry_url(item: &Value) -> Option<String> {
    let site = item.pointer("/sharepointIds/siteUrl")?.as_str()?;
    let web_url = item["webUrl"].as_str()?;
    let origin = site_origin(web_url);
    if origin != site_origin(site) {
        return None;
    }
    let path = web_url[origin.len()..].split(['?', '#']).next()?;
    let path = percent_encoding::percent_decode_str(path)
        .decode_utf8()
        .ok()?;
    if path.contains("/_layouts/") {
        return None;
    }
    Some(format!(
        "{}/_api/web/GetFileByServerRelativePath(DecodedUrl=@url)/SetExpirationDate?@url=%27{}%27",
        site.trim_end_matches('/'),
        encode(&path.replace('\'', "''")).replace('\'', "%27")
    ))
}

fn decode_binary(body: &Value) -> Option<Vec<u8>> {
    STANDARD.decode(body.get("base64")?.as_str()?).ok()
}

pub fn parse_occurrences(messages_json: &Value) -> Vec<Occurrence> {
    messages_json
        .get("value")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|message| {
            let detail = message.get("eventDetail")?;
            let finished = detail.get("@odata.type").and_then(Value::as_str)
                == Some(RECORDING_EVENT)
                && detail.get("callRecordingStatus").and_then(Value::as_str)
                    == Some(RECORDING_SUCCESS);
            let url = detail.get("callRecordingUrl").and_then(Value::as_str)?;
            if !finished || !url.starts_with("https://") {
                return None;
            }
            Some(Occurrence {
                message_id: message.get("id").and_then(Value::as_str)?.to_owned(),
                started_at: message
                    .get("createdDateTime")
                    .and_then(Value::as_str)
                    .and_then(|stamp| DateTime::parse_from_rfc3339(stamp).ok())
                    .map(|stamp| stamp.with_timezone(&Utc)),
                recording_url: url.to_owned(),
                recording_name: detail
                    .get("callRecordingDisplayName")
                    .and_then(Value::as_str)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned),
                duration_seconds: detail
                    .get("callRecordingDuration")
                    .and_then(Value::as_str)
                    .and_then(parse_iso_duration),
                organizer_id: detail
                    .pointer("/meetingOrganizer/user/id")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                audio_only: false,
                file: None,
            })
        })
        .collect()
}

pub fn parse_audio_only_names(chatsvc_messages_json: &Value) -> HashSet<String> {
    chatsvc_messages_json
        .get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|message| {
            message.get("messagetype").and_then(Value::as_str) == Some(RECORDING_MESSAGE)
        })
        .filter_map(|message| message.get("content").and_then(Value::as_str))
        .filter(|content| content.contains(AUDIO_ONLY_MARKER))
        // Unescaped like the recording's own name (`recording_detail`). Not its `Title`: that is
        // the meeting subject, which every recording of a series shares.
        .filter_map(crate::graph_events::original_name)
        .collect()
}

/// By message id.
fn parse_recording_files(chatsvc_messages_json: &Value) -> HashMap<String, RecordingFile> {
    chatsvc_messages_json["messages"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|message| message["messagetype"].as_str() == Some(RECORDING_MESSAGE))
        .filter_map(|message| {
            let (drive_id, item_id) =
                crate::graph_events::recording_storage(message["content"].as_str()?)?;
            let id = crate::json_id::id_text(&message["id"])?;
            Some((id, RecordingFile { drive_id, item_id }))
        })
        .collect()
}

pub fn with_audio_only(
    occurrences: Vec<Occurrence>,
    audio_only_names: &HashSet<String>,
) -> Vec<Occurrence> {
    occurrences
        .into_iter()
        .map(|occurrence| Occurrence {
            audio_only: occurrence
                .recording_name
                .as_ref()
                .is_some_and(|name| audio_only_names.contains(name)),
            ..occurrence
        })
        .collect()
}

pub fn sorted_occurrences(mut occurrences: Vec<Occurrence>) -> Vec<Occurrence> {
    occurrences.sort_by_key(|occurrence| std::cmp::Reverse(occurrence.started_at));
    occurrences.dedup_by(|left, right| left.recording_url == right.recording_url);
    occurrences
}

pub fn without_deleted(occurrences: Vec<Occurrence>, deleted: &HashSet<String>) -> Vec<Occurrence> {
    occurrences
        .into_iter()
        .filter(|occurrence| !deleted.contains(&occurrence.recording_url))
        .collect()
}

pub fn parse_iso_duration(text: &str) -> Option<u64> {
    let time = text.strip_prefix("PT")?;
    let mut total = 0.0;
    let mut number = String::new();
    for character in time.chars() {
        let unit = match character {
            'H' => 3600.0,
            'M' => 60.0,
            'S' => 1.0,
            digit => {
                number.push(digit);
                continue;
            }
        };
        total += number.parse::<f64>().ok()? * unit;
        number.clear();
    }
    number.is_empty().then_some(total as u64)
}

pub fn parse_expiration(listing_json: &Value) -> Option<DateTime<Utc>> {
    let stamp = listing_json.pointer("/fields/_ExpirationDate")?.as_str()?;
    DateTime::parse_from_rfc3339(stamp)
        .ok()
        .map(|stamp| stamp.with_timezone(&Utc))
}

pub fn is_audio_only(item_json: &Value) -> bool {
    item_json
        .get("video")
        .and_then(|video| video.get("width"))
        .and_then(Value::as_u64)
        .is_none_or(|width| width == 0)
}

pub fn is_transcript_only(item_json: &Value) -> bool {
    item_json
        .pointer("/media/mediaSource/contentType")
        .and_then(Value::as_str)
        == Some("Transcript")
}

pub fn item_duration_seconds(item_json: &Value) -> Option<u64> {
    item_json
        .pointer("/video/duration")
        .and_then(Value::as_u64)
        .map(|milliseconds| milliseconds / 1000)
}

pub fn days_until_expiry(expires_at: DateTime<Utc>, now: DateTime<Utc>) -> i64 {
    let remaining = expires_at - now;
    (remaining.num_seconds() + 86_399).div_euclid(86_400).max(0)
}

fn stamp_at(value: &Value, key: &str) -> Option<DateTime<Utc>> {
    let stamp = DateTime::parse_from_rfc3339(value.get(key)?.as_str()?).ok()?;
    Some(stamp.with_timezone(&Utc))
}

fn report_id(reports: &Value, held_at: Option<DateTime<Utc>>) -> Option<&str> {
    let reports = reports["value"].as_array()?;
    let report = match held_at {
        Some(held_at) => reports
            .iter()
            .filter_map(|report| Some((stamp_at(report, "meetingStartDateTime")?, report)))
            .filter(|(start, _)| *start <= held_at)
            .max_by_key(|(start, _)| *start)
            .map(|(_, report)| report),
        None => reports.first(),
    };
    report?["id"].as_str()
}

pub fn parse_attendance(report_json: &Value) -> AttendanceReport {
    let parse_stamp = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .and_then(|stamp| DateTime::parse_from_rfc3339(stamp).ok())
            .map(|stamp| stamp.with_timezone(&Utc))
    };
    let people: Vec<AttendanceRecord> = report_json
        .get("attendanceRecords")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|record| {
            let mut visits: Vec<AttendanceVisit> = record
                .get("attendanceIntervals")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .map(|interval| AttendanceVisit {
                    joined_at: parse_stamp(interval.get("joinDateTime")),
                    left_at: parse_stamp(interval.get("leaveDateTime")),
                    duration_seconds: interval
                        .get("durationInSeconds")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                })
                .collect();
            visits.sort_by_key(|visit| visit.joined_at);
            let text = |key: &str| record.get(key).and_then(Value::as_str).unwrap_or_default();
            let name = record
                .pointer("/identity/displayName")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty())
                .or_else(|| record.get("emailAddress").and_then(Value::as_str))
                .unwrap_or("?");
            AttendanceRecord {
                name: name.to_owned(),
                email: text("emailAddress").to_owned(),
                role: text("role").to_owned(),
                joined_at: visits.iter().filter_map(|visit| visit.joined_at).min(),
                left_at: visits.iter().filter_map(|visit| visit.left_at).max(),
                duration_seconds: record
                    .get("totalAttendanceInSeconds")
                    .and_then(Value::as_u64)
                    .unwrap_or(0),
                visits,
            }
        })
        .collect();
    let first_join = people.iter().filter_map(|person| person.joined_at).min();
    let last_leave = people.iter().filter_map(|person| person.left_at).max();
    AttendanceReport {
        started_at: parse_stamp(report_json.get("meetingStartDateTime")).or(first_join),
        ended_at: parse_stamp(report_json.get("meetingEndDateTime")).or(last_leave),
        people,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(name: &str) -> Value {
        let path = format!("{}/tests/fixtures/recap/{name}", env!("CARGO_MANIFEST_DIR"));
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    }

    #[test]
    fn occurrences_keep_finished_recordings_newest_first() {
        let occurrences = sorted_occurrences(parse_occurrences(&fixture("messages.json")));
        assert_eq!(occurrences.len(), 2);
        assert_eq!(occurrences[0].message_id, "2002");
        assert_eq!(occurrences[0].duration_seconds, Some(1832));
        assert_eq!(
            occurrences[0].organizer_id.as_deref(),
            Some("user-organizer")
        );
        assert_eq!(occurrences[1].message_id, "2001");
        assert_eq!(occurrences[1].duration_seconds, None);
    }

    #[test]
    fn deleted_recordings_drop_out_of_the_occurrences() {
        let occurrences = sorted_occurrences(parse_occurrences(&fixture("messages.json")));
        let deleted: HashSet<String> = [occurrences[0].recording_url.clone()].into();
        let remaining = without_deleted(occurrences, &deleted);
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].message_id, "2001");
    }

    #[test]
    fn iso_durations_parse_to_seconds() {
        assert_eq!(parse_iso_duration("PT1H2M3S"), Some(3723));
        assert_eq!(parse_iso_duration("PT45M"), Some(2700));
        assert_eq!(parse_iso_duration("PT12.5S"), Some(12));
        assert_eq!(parse_iso_duration("1H"), None);
        assert_eq!(parse_iso_duration("PT5"), None);
    }

    #[test]
    fn the_expiry_is_changed_on_the_file_of_the_site() {
        let item = |web_url: &str| {
            serde_json::json!({
                "webUrl": web_url,
                "sharepointIds": {"siteUrl": "https://contoso-my.sharepoint.example/personal/ada"}
            })
        };
        let site = "https://contoso-my.sharepoint.example/personal/ada";
        assert_eq!(
            expiry_url(&item(&format!(
                "{site}/Documents/Recordings/Ada%27s%20call.mp4?web=1"
            )))
            .as_deref(),
            Some(
                "https://contoso-my.sharepoint.example/personal/ada/_api/web/GetFileByServerRelativePath(DecodedUrl=@url)/SetExpirationDate?@url=%27%2Fpersonal%2Fada%2FDocuments%2FRecordings%2FAda%27%27s%20call.mp4%27"
            )
        );
        assert_eq!(
            expiry_url(&item(&format!("{site}/_layouts/15/stream.aspx?id=x"))),
            None
        );
        assert_eq!(expiry_url(&item("https://elsewhere.example/a.mp4")), None);
    }

    #[test]
    fn expiration_reads_the_list_item_field() {
        let expires_at = parse_expiration(&fixture("expiration.json")).unwrap();
        assert_eq!(expires_at.to_rfc3339(), "2026-05-01T08:00:00+00:00");
        assert_eq!(parse_expiration(&serde_json::json!({"fields": {}})), None);
    }

    #[test]
    fn days_until_expiry_rounds_up_and_floors_at_zero() {
        let now = DateTime::parse_from_rfc3339("2026-04-24T08:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let in_hours = |hours| now + chrono::Duration::hours(hours);
        assert_eq!(days_until_expiry(in_hours(7 * 24), now), 7);
        assert_eq!(days_until_expiry(in_hours(36), now), 2);
        assert_eq!(days_until_expiry(in_hours(-5), now), 0);
    }

    #[test]
    fn audio_only_when_the_item_has_no_video_size() {
        assert!(is_audio_only(&serde_json::json!({"file": {}})));
        assert!(!is_audio_only(
            &serde_json::json!({"video": {"width": 1280, "duration": 90000}})
        ));
        assert_eq!(
            item_duration_seconds(&serde_json::json!({"video": {"duration": 90000}})),
            Some(90)
        );
    }

    #[test]
    fn audio_only_recordings_are_found_by_the_curtain_marker_in_the_chat_event() {
        let names = parse_audio_only_names(&fixture("chatsvc_messages.json"));
        assert_eq!(
            names,
            HashSet::from(["Weekly sync-20260309_100000-Meeting Recording.mp4".to_owned()])
        );
        let occurrences = with_audio_only(
            sorted_occurrences(parse_occurrences(&fixture("messages.json"))),
            &names,
        );
        assert!(occurrences[0].audio_only);
        assert!(!occurrences[1].audio_only);
    }

    #[test]
    fn an_audio_only_recording_with_an_escaped_name_is_audio_only() {
        let recording = |name: &str, curtain: &str| {
            format!(
                r#"<URIObject type="Video.2/CallRecording.1"><RecordingStatus status="Success" code="200"></RecordingStatus><a href="https://contoso.sharepoint.com/:v:/rec">Play</a>{name}<RecordingContent duration="0:30:32.00"><item type="video" uri=""{curtain} /></RecordingContent><Identifiers><Id type="callId" value="call-1" /></Identifiers></URIObject>"#
            )
        };
        let curtain = r#" videoContent="CurtainOnly""#;
        let page = serde_json::json!({"messages": [
            {"id": "1", "messagetype": "RichText/Media_CallRecording", "originalarrivaltime": "2026-03-09T10:30:00.000Z",
             "content": recording(r#"<OriginalName v="R&amp;D&#39;s sync-20260309_100000-Meeting Recording.mp4" />"#, curtain)},
            // Named by the meeting subject only, which a video recording of the series shares.
            {"id": "2", "messagetype": "RichText/Media_CallRecording", "originalarrivaltime": "2026-03-10T10:30:00.000Z",
             "content": recording("<Title>Q&amp;A</Title>", "")},
            {"id": "4", "messagetype": "RichText/Media_CallRecording", "originalarrivaltime": "2026-03-17T10:30:00.000Z",
             "content": recording("<Title>Q&amp;A</Title>", curtain)},
            {"id": "3", "messagetype": "RichText/Media_CallRecording", "originalarrivaltime": "2026-03-11T10:30:00.000Z",
             "content": recording(r#"<OriginalName v="R&amp;D video.mp4" />"#, "")}
        ]});
        let occurrences = with_audio_only(
            parse_occurrences(&crate::graph_events::graph_event_page("19:x", &page)),
            &parse_audio_only_names(&page),
        );
        let audio_only: Vec<(&str, bool)> = occurrences
            .iter()
            .map(|occurrence| (occurrence.message_id.as_str(), occurrence.audio_only))
            .collect();
        // A recording named only by its subject is not matched, so the video one is not marked.
        assert_eq!(
            audio_only,
            [("1", true), ("2", false), ("4", false), ("3", false)]
        );
    }

    #[test]
    fn the_file_of_a_recording_is_read_from_its_message() {
        let content = r#"<URIObject><RecordingStatus status="Success" code="200"></RecordingStatus><RecordingStorage type="MeetingOrganizerOneDrive" driveId="b!drive-1" driveItemId="01ITEM"></RecordingStorage></URIObject>"#;
        let page = serde_json::json!({"messages": [
            {"id": "1", "messagetype": "RichText/Media_CallRecording", "content": content},
            {"id": "2", "messagetype": "RichText/Media_CallRecording", "content": "<URIObject></URIObject>"},
            {"id": "3", "messagetype": "RichText/Html", "content": content},
        ]});
        let file = RecordingFile {
            drive_id: "b!drive-1".into(),
            item_id: "01ITEM".into(),
        };
        assert_eq!(
            parse_recording_files(&page),
            HashMap::from([("1".to_owned(), file)])
        );
    }

    #[test]
    fn transcript_only_items_are_told_apart_by_their_media_source() {
        assert!(is_transcript_only(&fixture("drive_item_transcript.json")));
        assert!(!is_transcript_only(&fixture("drive_item.json")));
        assert!(!is_transcript_only(&fixture("drive_item_recording.json")));
    }

    #[test]
    fn recording_item_gives_url_duration_and_video() {
        let item = fixture("drive_item.json");
        assert_eq!(
            item_url("https://contoso-my.sharepoint.com", &item).as_deref(),
            Some("https://contoso-my.sharepoint.com/_api/v2.1/drives/drive-1/items/item-1")
        );
        assert!(!is_audio_only(&item));
        assert_eq!(item_duration_seconds(&item), Some(53));
    }

    #[test]
    fn transcript_urls_request_the_wanted_format() {
        assert_eq!(
            transcript_url("https://a.example/_api/v2.1/drives/d/items/i", "t 1", "vtt"),
            "https://a.example/_api/v2.1/drives/d/items/i/media/transcripts/t%201/streamContent?format=vtt"
        );
        assert_eq!(TranscriptFormat::Docx.query(), "docx");
    }

    #[test]
    fn binary_answers_decode_from_base64() {
        let body = serde_json::json!({"base64": "V0VCVlRU", "contentType": "text/vtt"});
        assert_eq!(decode_binary(&body), Some(b"WEBVTT".to_vec()));
        assert_eq!(decode_binary(&serde_json::json!({})), None);
    }

    #[test]
    fn each_meeting_of_a_series_gets_its_own_report() {
        let reports = serde_json::json!({"value": [
            {"id": "tuesday", "meetingStartDateTime": "2026-03-03T09:00:00Z"},
            {"id": "monday", "meetingStartDateTime": "2026-03-02T09:00:00Z"},
        ]});
        let at = |stamp: &str| Some(stamp.parse::<DateTime<Utc>>().unwrap());
        assert_eq!(
            report_id(&reports, at("2026-03-02T09:20:00Z")),
            Some("monday")
        );
        assert_eq!(
            report_id(&reports, at("2026-03-03T09:20:00Z")),
            Some("tuesday")
        );
        assert_eq!(report_id(&reports, at("2026-03-01T09:20:00Z")), None);
        assert_eq!(report_id(&reports, None), Some("tuesday"));
    }

    #[test]
    fn attendance_spans_first_join_to_last_leave() {
        let report = parse_attendance(&fixture("attendance.json"));
        assert_eq!(report.meeting_seconds(), 1800);
        assert_eq!(report.average_seconds(), 1050);
        let records = report.people;
        assert_eq!(records[0].role, "Organizer");
        assert_eq!(records[0].email, "alex@example.com");
        let visits: Vec<u64> = records[0]
            .visits
            .iter()
            .map(|visit| visit.duration_seconds)
            .collect();
        assert_eq!(visits, [300, 1200]);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].name, "Alex Example");
        assert_eq!(records[0].duration_seconds, 1500);
        assert_eq!(
            records[0].joined_at.unwrap().to_rfc3339(),
            "2026-03-02T10:00:00+00:00"
        );
        assert_eq!(
            records[0].left_at.unwrap().to_rfc3339(),
            "2026-03-02T10:30:00+00:00"
        );
        assert_eq!(records[1].name, "sam@example.com");
    }
}
