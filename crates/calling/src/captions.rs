use std::collections::HashSet;

use serde_json::{Value, json};

use crate::roster::CaptionBot;
use crate::trouter_events::CallbackLinks;

pub const CAPTIONS_DATA_ID: u8 = 3;
pub const RECORDING_BOT_MRI: &str = "28:bdd75849-e0a6-4cce-8fc1-d7c0d4da43e5";
pub const RECORDER_RESOURCE: &str = "4580fd1d-e5a3-4f56-9ad1-aab0e3bf8f76";
pub const RECORDER_SCOPE: &str = "access_recorder_service";
pub const INITIATOR_TOKEN_PLACEHOLDER: &str = "@@recorder-token@@";
pub const COMMAND_SCRIPT: &str = include_str!("../assets/caption_command.js");
const BOT_MODE: &str = "RecordingAndTranscription";
const COMMAND_MODE: &str = "transcription";
const CLOSED_CAPTIONS: &str = "closedCaptions";
const RECOGNITION_RESULTS: &str = "recognitionResults";
const TEXT_TRACKS: &str = "textTracks";
const LANGUAGE_MISMATCH: &str = "LanguageMismatch";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CaptionIdSource {
    Utterance,
    Result,
    Speaker,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct CaptionEntry {
    pub id: String,
    pub id_source: CaptionIdSource,
    pub user_id: String,
    pub display_name: String,
    /// The words as Teams filtered them, with asterisks in place of the profane ones.
    pub text: String,
    /// The words as they were said, when they differ from `text`.
    pub raw_text: Option<String>,
    /// Missing finality does not establish that this is a partial result.
    pub is_final: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptionState {
    Off,
    Starting,
    On,
    Failed(String),
}

pub fn parse_caption_message(payload: &[u8]) -> Vec<CaptionEntry> {
    let Ok(message) = serde_json::from_slice::<Value>(payload) else {
        return Vec::new();
    };
    let mut seen = HashSet::new();
    [RECOGNITION_RESULTS, TEXT_TRACKS]
        .into_iter()
        .filter_map(|key| message[key].as_array())
        .flatten()
        .filter_map(entry_from)
        // A speaker ID is only a fallback. Repeated words without an utterance
        // ID could be separate captions.
        .filter(|entry| entry.id_source == CaptionIdSource::Speaker || seen.insert(entry.clone()))
        .collect()
}

fn entry_from(item: &Value) -> Option<CaptionEntry> {
    let text = item["text"]
        .as_str()
        .or_else(|| item["rawText"].as_str())?
        .trim();
    if text.is_empty() {
        return None;
    }
    let raw_text = item["rawText"]
        .as_str()
        .map(str::trim)
        .filter(|raw| !raw.is_empty() && *raw != text)
        .map(str::to_owned);
    let user_id = item["userId"].as_str().unwrap_or_default().to_owned();
    let identifier = |value: &Value| match value {
        Value::String(id) if !id.trim().is_empty() => Some(id.clone()),
        Value::Number(id) => Some(id.to_string()),
        _ => None,
    };
    let (id, id_source) = if let Some(id) = identifier(&item["utteranceId"]) {
        (id, CaptionIdSource::Utterance)
    } else if let Some(id) = identifier(&item["id"]) {
        (id, CaptionIdSource::Result)
    } else {
        (user_id.clone(), CaptionIdSource::Speaker)
    };
    Some(CaptionEntry {
        id,
        id_source,
        user_id,
        display_name: item["displayName"].as_str().unwrap_or_default().to_owned(),
        text: text.to_owned(),
        raw_text,
        is_final: item["isFinal"].as_bool(),
    })
}

pub fn recorder_features() -> Value {
    json!({
        "enablePPTSharing": true,
        "intermediateLiveCaptions": false,
        "actionItemsEnabled": false,
        "enableEmailAndMeetingLanguageModel": true,
        "ceoSummit": false,
        "useUnmixedAudio": true,
        "enableTranscriptMeetingChaptering": false,
    })
}

pub fn add_bot_body(
    from: Value,
    thread_id: &str,
    call_id: &str,
    organizer_name: &str,
    callbacks: &CallbackLinks,
    threadless: bool,
) -> Value {
    let group_chat = if threadless {
        Value::Null
    } else {
        json!({"threadId": thread_id, "messageId": null})
    };
    json!({
        "disableUnmute": false,
        "participants": {
            "from": from,
            "to": [{"id": RECORDING_BOT_MRI, "participantId": uuid::Uuid::new_v4().to_string()}],
        },
        "participantInvitationData": {"botData": {
            "meetingTitle": "",
            "clientInfo": "Teams-R4",
            "callId": call_id,
            "threadId": thread_id,
            "recorderFeatures": recorder_features(),
            "mode": BOT_MODE,
            "iCalUid": null,
            "consumerType": "Teams",
            "spokenLanguage": "",
            "initiatorUserToken": INITIATOR_TOKEN_PLACEHOLDER,
            "exchangeId": null,
            "meetingOrganizer": organizer_name,
        }},
        "replacementDetails": null,
        "groupContext": null,
        "groupChat": group_chat,
        "links": {
            "addParticipantSuccess": callbacks.conversation("addParticipantSuccess"),
            "addParticipantFailure": callbacks.conversation("addParticipantFailure"),
        },
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BotAction {
    Start,
    Stop,
}

impl BotAction {
    fn name(self) -> &'static str {
        match self {
            BotAction::Start => "start",
            BotAction::Stop => "stop",
        }
    }
}

/// The skype token is added inside the page, so the body travels without it.
pub fn command_body(
    action: BotAction,
    own_mri: &str,
    participant_leg_id: &str,
    timestamp: &str,
) -> Value {
    json!({
        "timestamp": timestamp,
        "participantMri": own_mri,
        "participantLegId": participant_leg_id,
        "action": action.name(),
        "mode": COMMAND_MODE,
        "processingModes": [CLOSED_CAPTIONS],
    })
}

/// `spokenLanguages` of Teams web: tag, name in that language, name in English. The first entry of a language stands for it without a region.
pub const SPOKEN_LANGUAGES: [(&str, &str, &str); 57] = [
    ("en-US", "English (US)", "English (US)"),
    ("en-GB", "English (UK)", "English (UK)"),
    ("en-AU", "English (Australia)", "English (Australia)"),
    ("en-CA", "English (Canada)", "English (Canada)"),
    ("en-IN", "English (India)", "English (India)"),
    ("en-NZ", "English (New Zealand)", "English (New Zealand)"),
    ("sq-AL", "Shqip", "Albanian"),
    ("ar-SA", "العربية (السعودية)", "Arabic (Saudi Arabia)"),
    (
        "ar-AE",
        "العربية (الإمارات)",
        "Arabic (United Arab Emirates)",
    ),
    ("bg-BG", "Български", "Bulgarian"),
    ("ca-ES", "Català", "Catalan"),
    ("zh-CN", "中文 (简体)", "Chinese (Simplified)"),
    ("zh-TW", "中文 (台灣)", "Chinese (Traditional, Taiwan)"),
    ("zh-HK", "中文 (香港)", "Chinese (Cantonese, Hong Kong)"),
    ("hr-HR", "Hrvatski", "Croatian"),
    ("cs-CZ", "Čeština", "Czech"),
    ("da-DK", "Dansk", "Danish"),
    ("nl-NL", "Nederlands", "Dutch"),
    ("nl-BE", "Nederlands (België)", "Dutch (Belgium)"),
    ("et-EE", "Eesti", "Estonian"),
    ("fil-PH", "Filipino", "Filipino"),
    ("fi-FI", "Suomi", "Finnish"),
    ("fr-FR", "Français", "French"),
    ("fr-CA", "Français (Canada)", "French (Canada)"),
    ("de-DE", "Deutsch", "German"),
    ("de-CH", "Deutsch (Schweiz)", "German (Switzerland)"),
    ("el-GR", "Ελληνικά", "Greek"),
    ("he-IL", "עברית", "Hebrew"),
    ("hi-IN", "हिन्दी", "Hindi"),
    ("hu-HU", "Magyar", "Hungarian"),
    ("is-IS", "Íslenska", "Icelandic"),
    ("id-ID", "Bahasa Indonesia", "Indonesian"),
    ("it-IT", "Italiano", "Italian"),
    ("ja-JP", "日本語", "Japanese"),
    ("kk-KZ", "Қазақ тілі", "Kazakh"),
    ("ko-KR", "한국어", "Korean"),
    ("lv-LV", "Latviešu", "Latvian"),
    ("lt-LT", "Lietuvių", "Lithuanian"),
    ("ms-MY", "Bahasa Melayu", "Malay"),
    ("mt-MT", "Malti", "Maltese"),
    ("nb-NO", "Norsk bokmål", "Norwegian"),
    ("pl-PL", "Polski", "Polish"),
    ("pt-BR", "Português (Brasil)", "Portuguese (Brazil)"),
    ("pt-PT", "Português (Portugal)", "Portuguese (Portugal)"),
    ("ro-RO", "Română", "Romanian"),
    ("ru-RU", "Русский", "Russian"),
    ("sr-RS", "Српски", "Serbian"),
    ("sk-SK", "Slovenčina", "Slovak"),
    ("sl-SI", "Slovenščina", "Slovenian"),
    ("es-ES", "Español", "Spanish"),
    ("es-MX", "Español (México)", "Spanish (Mexico)"),
    ("sv-SE", "Svenska", "Swedish"),
    ("th-TH", "ไทย", "Thai"),
    ("tr-TR", "Türkçe", "Turkish"),
    ("uk-UA", "Українська", "Ukrainian"),
    ("vi-VN", "Tiếng Việt", "Vietnamese"),
    ("cy-GB", "Cymraeg", "Welsh"),
];

/// The listed tag for a language tag in any case, by its language alone when the region is not
/// listed.
pub fn spoken_language(tag: &str) -> Option<&'static str> {
    let tags = || SPOKEN_LANGUAGES.iter().map(|(listed, ..)| *listed);
    let language = |tag: &str| tag.split(['-', '_']).next().map(str::to_ascii_lowercase);
    tags()
        .find(|listed| listed.eq_ignore_ascii_case(&tag.replace('_', "-")))
        .or_else(|| tags().find(|listed| language(listed) == language(tag)))
}

/// The recorder heard another language than the one it transcribes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LanguageDetection {
    /// A language without its region, as the recorder names it: "de".
    pub detected: String,
    pub current: String,
}

pub fn parse_language_detections(payload: &[u8]) -> Vec<LanguageDetection> {
    let Ok(message) = serde_json::from_slice::<Value>(payload) else {
        return Vec::new();
    };
    message["events"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|event| event["type"].as_str() == Some(LANGUAGE_MISMATCH))
        .filter_map(|event| {
            Some(LanguageDetection {
                detected: event["detectedLanguage"].as_str()?.to_owned(),
                current: event["currentLanguage"].as_str()?.to_owned(),
            })
        })
        .collect()
}

/// `languageLocaleMappings` of Teams web: Cantonese has a name of its own there.
const CANTONESE: &str = "zhh";
const CANTONESE_TAG: &str = "zh-HK";

/// `codeSwitchSupportedLanguages` of Teams web: English words are normal in these.
const MIXED_WITH_ENGLISH: [&str; 4] = ["ja-JP", "zh-CN", "zh-TW", "zh-HK"];

fn language_part(tag: &str) -> String {
    let language = tag.split(['-', '_']).next().unwrap_or_default();
    language.to_ascii_lowercase()
}

impl LanguageDetection {
    fn tags(&self) -> impl Iterator<Item = &'static str> {
        let detected = self.detected.to_ascii_lowercase();
        SPOKEN_LANGUAGES
            .iter()
            .map(|(tag, ..)| *tag)
            .filter(move |tag| match *tag {
                CANTONESE_TAG => detected == CANTONESE,
                _ => language_part(tag) == detected,
            })
    }

    pub fn differs(&self) -> bool {
        self.tags().next().is_some()
            && !self.current.eq_ignore_ascii_case(&self.detected)
            && !self
                .tags()
                .any(|tag| tag.eq_ignore_ascii_case(&self.current))
    }

    /// The language to change to. Like Teams, only one the user is `known` to speak: picked before,
    /// or the one of the app.
    pub fn offered(&self, known: &[String]) -> Option<&'static str> {
        let detected = self.detected.to_ascii_lowercase();
        let mixed = detected == "en"
            && MIXED_WITH_ENGLISH
                .iter()
                .any(|tag| tag.eq_ignore_ascii_case(&self.current));
        if mixed || !self.differs() {
            return None;
        }
        let language = if detected == CANTONESE {
            "zh"
        } else {
            &detected
        };
        known.iter().find(|tag| language_part(tag) == language)?;
        known
            .iter()
            .find_map(|known| self.tags().find(|tag| tag.eq_ignore_ascii_case(known)))
            .or_else(|| self.tags().next())
    }
}

pub fn language_body(
    own_mri: &str,
    participant_leg_id: &str,
    timestamp: &str,
    language_tag: &str,
) -> Value {
    json!({
        "timestamp": timestamp,
        "participantMri": own_mri,
        "participantLegId": participant_leg_id,
        "action": "setLanguage",
        "mode": COMMAND_MODE,
        "processingModes": [CLOSED_CAPTIONS],
        "actionParameters": {"spokenLanguage": language_tag.to_ascii_lowercase(), "type": "setLanguage"},
    })
}

pub fn endpoint_metadata(captions: bool) -> Value {
    json!({"holographicCapabilities": 3, "transcriptionPrefs": {"closedCaptions": captions}})
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptionStep {
    AddBot,
    Start,
    Stop,
    ReportOn,
    Wait,
}

#[derive(Default)]
pub struct CaptionFlow {
    wanted: bool,
    bot_requested: bool,
    started: bool,
    reported: bool,
}

impl CaptionFlow {
    pub fn want(&mut self, wanted: bool) {
        self.wanted = wanted;
        if !wanted {
            self.reported = false;
        }
    }

    /// Also when an earlier start of this client still runs, such as the transcription a recording
    /// is added to.
    pub fn start_anew(&mut self) {
        self.started = false;
        self.reported = false;
        self.wanted = true;
    }

    pub fn stop(&mut self) {
        self.wanted = false;
        self.started = true;
        self.reported = false;
    }

    pub fn wanted(&self) -> bool {
        self.wanted
    }

    pub fn on(&self) -> bool {
        self.reported
    }

    pub fn text_arrived(&mut self) -> bool {
        self.wanted && self.started && !std::mem::replace(&mut self.reported, true)
    }

    pub fn failed(&mut self) {
        *self = CaptionFlow::default();
    }

    pub fn next(&mut self, bot: Option<&CaptionBot>) -> CaptionStep {
        self.next_for(bot, |bot| bot.active)
    }

    pub fn next_for(
        &mut self,
        bot: Option<&CaptionBot>,
        is_active: fn(&CaptionBot) -> bool,
    ) -> CaptionStep {
        if !self.wanted {
            return if std::mem::take(&mut self.started) {
                CaptionStep::Stop
            } else {
                CaptionStep::Wait
            };
        }
        let Some(bot) = bot else {
            return if std::mem::replace(&mut self.bot_requested, true) {
                CaptionStep::Wait
            } else {
                CaptionStep::AddBot
            };
        };
        if bot.command_url.is_some() && !std::mem::replace(&mut self.started, true) {
            return CaptionStep::Start;
        }
        if self.started && is_active(bot) && !std::mem::replace(&mut self.reported, true) {
            return CaptionStep::ReportOn;
        }
        CaptionStep::Wait
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bot(command_url: bool, active: bool) -> CaptionBot {
        CaptionBot {
            mri: RECORDING_BOT_MRI.into(),
            command_url: command_url.then(|| "https://x/v2/oncommand/1".into()),
            active,
            recording: false,
            audio_only: false,
            spoken_language: None,
            recording_by: None,
            transcript_by: None,
        }
    }

    #[test]
    fn a_recording_starts_beside_a_transcription_of_this_client() {
        let mut flow = CaptionFlow::default();
        let active: fn(&CaptionBot) -> bool = |bot| bot.recording;
        flow.start_anew();
        let present = bot(true, true);
        assert_eq!(
            flow.next_for(Some(&present), active),
            CaptionStep::Start,
            "the transcription"
        );
        assert_eq!(flow.next_for(Some(&present), active), CaptionStep::Wait);
        flow.start_anew();
        assert_eq!(
            flow.next_for(Some(&present), active),
            CaptionStep::Start,
            "the recording"
        );
        flow.stop();
        assert_eq!(flow.next_for(Some(&present), active), CaptionStep::Stop);
    }

    #[test]
    fn recognition_results_become_entries_with_speaker_and_finality() {
        let message = json!({"recognitionResults": [
            {"id": "u1", "text": " Hello there ", "isFinal": false, "userId": "8:orgid:ana", "displayName": "Ana"},
            {"id": "u2", "text": "", "userId": "8:orgid:bo"},
            {"utteranceId": "u3", "rawText": "raw", "isFinal": true, "userId": "8:orgid:bo"},
        ]});
        let entries = parse_caption_message(message.to_string().as_bytes());
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries[0],
            CaptionEntry {
                id: "u1".into(),
                id_source: CaptionIdSource::Result,
                user_id: "8:orgid:ana".into(),
                display_name: "Ana".into(),
                text: "Hello there".into(),
                raw_text: None,
                is_final: Some(false)
            }
        );
        assert_eq!(entries[1].id, "u3");
        assert_eq!(entries[1].is_final, Some(true));
        assert_eq!(entries[1].display_name, "");
    }

    #[test]
    fn the_unfiltered_words_are_kept_only_when_they_differ() {
        let message = json!({"recognitionResults": [
            {"id": "a", "text": "That is **** good", "rawText": "That is darn good"},
            {"id": "b", "text": "Hello", "rawText": " Hello "},
        ]});
        let entries = parse_caption_message(message.to_string().as_bytes());
        assert_eq!(entries[0].text, "That is **** good");
        assert_eq!(entries[0].raw_text.as_deref(), Some("That is darn good"));
        assert_eq!(entries[1].raw_text, None);
    }

    #[test]
    fn caption_updates_prefer_a_numeric_utterance_over_changing_result_ids() {
        let entries = parse_caption_message(
            br#"{"textTracks":[
            {"id":"a","utteranceId":42,"text":"Hello"},
            {"id":"b","utteranceId":42,"text":"Hello there"},
            {"id":43,"utteranceId":"","text":"Next"}
        ]}"#,
        );
        assert_eq!(entries[0].id_source, CaptionIdSource::Utterance);
        assert_eq!(entries[0].id, "42");
        assert_eq!(entries[1].id, entries[0].id);
        assert_eq!(entries[2].id, "43");
        assert_eq!(entries[2].id_source, CaptionIdSource::Result);
    }

    #[test]
    fn repeated_caption_entries_in_one_message_are_emitted_once() {
        let first = json!({"utteranceId": "first", "text": "Hello", "userId": "test-speaker"});
        let final_result = json!({"utteranceId": "first", "text": "Hello there", "userId": "test-speaker", "isFinal": true});
        let second = json!({"utteranceId": "second", "text": "Hello", "userId": "test-speaker"});
        let message = json!({
            "recognitionResults": [first, second],
            "textTracks": [first, final_result],
        });
        let entries = parse_caption_message(message.to_string().as_bytes());
        assert_eq!(
            entries
                .iter()
                .map(|entry| entry.id.as_str())
                .collect::<Vec<_>>(),
            ["first", "second", "first"]
        );
        assert_eq!(entries[2].is_final, Some(true));
    }

    #[test]
    fn repeated_words_without_an_utterance_id_are_preserved() {
        let words = json!({"text": "Yes", "userId": "test-speaker"});
        let message = json!({"recognitionResults": [words], "textTracks": [words]});
        assert_eq!(
            parse_caption_message(message.to_string().as_bytes()).len(),
            2
        );
    }

    #[test]
    fn text_tracks_count_and_other_messages_and_bad_json_do_not() {
        let tracks = json!({"textTracks": [{"id": "t", "text": "from a track", "userId": "x", "isFinal": true}]});
        assert_eq!(
            parse_caption_message(tracks.to_string().as_bytes()).len(),
            1
        );
        assert!(parse_caption_message(br#"{"events": [{"type": "x"}]}"#).is_empty());
        assert!(parse_caption_message(b"not json").is_empty());
        assert!(parse_caption_message(&[]).is_empty());
    }

    #[test]
    fn the_bot_invitation_carries_the_meeting_and_a_token_placeholder() {
        let callbacks = CallbackLinks::new("https://trouter.example/v4/f/x/", "call-1");
        let body = add_bot_body(
            json!({"id": "8:orgid:me"}),
            "19:meeting_x@thread.v2",
            "call-1",
            "Me",
            &callbacks,
            false,
        );
        let direct = add_bot_body(
            json!({"id": "8:orgid:me"}),
            "19:a_b@unq.gbl.spaces",
            "call-1",
            "Me",
            &callbacks,
            true,
        );
        assert_eq!(direct["groupChat"], Value::Null);
        assert_eq!(
            direct["participantInvitationData"]["botData"]["threadId"],
            "19:a_b@unq.gbl.spaces"
        );
        let bot_data = &body["participantInvitationData"]["botData"];
        assert_eq!(body["participants"]["to"][0]["id"], RECORDING_BOT_MRI);
        assert_eq!(bot_data["mode"], "RecordingAndTranscription");
        assert_eq!(bot_data["threadId"], "19:meeting_x@thread.v2");
        assert_eq!(bot_data["callId"], "call-1");
        assert_eq!(bot_data["initiatorUserToken"], INITIATOR_TOKEN_PLACEHOLDER);
        assert_eq!(body["groupChat"]["threadId"], "19:meeting_x@thread.v2");
        assert!(
            body["links"]["addParticipantFailure"]
                .as_str()
                .unwrap()
                .contains("/conversation/addParticipantFailure/")
        );
    }

    #[test]
    fn start_and_stop_commands_differ_only_in_the_action() {
        let start = command_body(
            BotAction::Start,
            "8:orgid:me",
            "leg-1",
            "2026-10-10T08:44:12.705Z",
        );
        let stop = command_body(
            BotAction::Stop,
            "8:orgid:me",
            "leg-1",
            "2026-10-10T08:44:12.705Z",
        );
        assert_eq!(start["action"], "start");
        assert_eq!(stop["action"], "stop");
        assert_eq!(start["mode"], "transcription");
        assert_eq!(start["processingModes"], json!(["closedCaptions"]));
        assert_eq!(start["participantLegId"], "leg-1");
        assert!(start.get("participantSkypeToken").is_none());
        assert_eq!(start["timestamp"], stop["timestamp"]);
    }

    fn heard(detected: &str, current: &str) -> super::LanguageDetection {
        let message = json!({"events": [
            {"type": "ParticipantJoined", "userId": "8:orgid:a"},
            {"type": "LanguageMismatch", "userId": "8:orgid:a", "detectedLanguage": detected, "currentLanguage": current},
        ]});
        let mut found = super::parse_language_detections(message.to_string().as_bytes());
        assert_eq!(found.len(), 1);
        found.remove(0)
    }

    #[test]
    fn another_language_than_the_transcript_is_offered_to_who_speaks_it() {
        let known = |tags: &[&str]| tags.iter().map(|tag| tag.to_string()).collect::<Vec<_>>();
        let offered =
            |detected, current, tags: &[&str]| heard(detected, current).offered(&known(tags));
        assert_eq!(offered("de", "en-us", &["de"]), Some("de-DE"));
        assert_eq!(
            offered("de", "en-us", &["fr-FR", "de-CH", "de"]),
            Some("de-CH")
        );
        assert_eq!(offered("de", "en-us", &["en"]), None);
        assert_eq!(offered("de", "de-ch", &["de"]), None);
        assert_eq!(offered("xx", "en-us", &["xx"]), None);
        assert_eq!(offered("en", "ja-jp", &["en"]), None);
        assert_eq!(offered("zhh", "zh-cn", &["zh-TW"]), Some("zh-HK"));
        assert!(!heard("de", "de-DE").differs());
        assert!(!heard("de", "de").differs());
        assert!(heard("zh", "zh-hk").differs());
    }

    #[test]
    fn the_language_command_sets_a_lower_case_spoken_language() {
        let body = language_body("8:orgid:me", "leg-1", "2026-10-10T08:44:12.705Z", "de-DE");
        assert_eq!(body["action"], "setLanguage");
        assert_eq!(body["mode"], "transcription");
        assert_eq!(body["processingModes"], json!(["closedCaptions"]));
        assert_eq!(
            body["actionParameters"],
            json!({"spokenLanguage": "de-de", "type": "setLanguage"})
        );
        assert_eq!(body["participantLegId"], "leg-1");
        assert!(body.get("participantSkypeToken").is_none());
    }

    #[test]
    fn every_listed_language_is_a_region_tag_with_a_label() {
        assert!(
            SPOKEN_LANGUAGES
                .iter()
                .all(|(tag, name, english)| tag.contains('-')
                    && !name.is_empty()
                    && !english.is_empty())
        );
        assert!(SPOKEN_LANGUAGES.iter().any(|(tag, ..)| *tag == "en-US"));
    }

    #[test]
    fn a_language_tag_finds_its_listed_language() {
        for (tag, listed) in [
            ("pt-br", Some("pt-BR")),
            ("de_CH", Some("de-CH")),
            ("de", Some("de-DE")),
            ("en-IE", Some("en-US")),
            ("eo", None),
            ("", None),
        ] {
            assert_eq!(super::spoken_language(tag), listed, "{tag}");
        }
    }

    #[test]
    fn a_forced_stop_reaches_the_bot_even_when_this_session_did_not_start_it() {
        let mut flow = CaptionFlow::default();
        flow.stop();
        assert_eq!(flow.next(Some(&bot(true, true))), CaptionStep::Stop);
        assert_eq!(flow.next(Some(&bot(true, true))), CaptionStep::Wait);
    }

    #[test]
    fn the_endpoint_metadata_switches_the_caption_preference() {
        assert_eq!(
            endpoint_metadata(true)["transcriptionPrefs"]["closedCaptions"],
            true
        );
        assert_eq!(
            endpoint_metadata(false)["transcriptionPrefs"]["closedCaptions"],
            false
        );
        assert_eq!(endpoint_metadata(true)["holographicCapabilities"], 3);
    }

    #[test]
    fn the_flow_adds_the_bot_once_then_starts_then_reports_then_stops() {
        let mut flow = CaptionFlow::default();
        assert_eq!(flow.next(None), CaptionStep::Wait);
        flow.want(true);
        assert_eq!(flow.next(None), CaptionStep::AddBot);
        assert_eq!(flow.next(None), CaptionStep::Wait);
        assert_eq!(flow.next(Some(&bot(false, false))), CaptionStep::Wait);
        assert_eq!(flow.next(Some(&bot(true, false))), CaptionStep::Start);
        assert_eq!(flow.next(Some(&bot(true, false))), CaptionStep::Wait);
        assert_eq!(flow.next(Some(&bot(true, true))), CaptionStep::ReportOn);
        assert_eq!(flow.next(Some(&bot(true, true))), CaptionStep::Wait);
        flow.want(false);
        assert_eq!(flow.next(Some(&bot(true, true))), CaptionStep::Stop);
        assert_eq!(flow.next(Some(&bot(true, true))), CaptionStep::Wait);
    }

    #[test]
    fn turning_captions_on_again_reuses_the_bot_in_the_roster() {
        let mut flow = CaptionFlow::default();
        flow.want(true);
        assert_eq!(flow.next(Some(&bot(true, false))), CaptionStep::Start);
        flow.want(false);
        assert_eq!(flow.next(Some(&bot(true, true))), CaptionStep::Stop);
        flow.want(true);
        assert_eq!(flow.next(Some(&bot(true, true))), CaptionStep::Start);
        assert_eq!(flow.next(Some(&bot(true, true))), CaptionStep::ReportOn);
    }

    #[test]
    fn caption_text_proves_the_captions_are_on_even_before_the_roster_says_so() {
        let mut flow = CaptionFlow::default();
        assert!(!flow.text_arrived());
        flow.want(true);
        assert_eq!(flow.next(Some(&bot(true, false))), CaptionStep::Start);
        assert!(flow.text_arrived());
        assert!(!flow.text_arrived());
        assert_eq!(flow.next(Some(&bot(true, true))), CaptionStep::Wait);
        flow.want(false);
        assert!(!flow.text_arrived());
    }

    #[test]
    fn a_failed_invitation_allows_another_try() {
        let mut flow = CaptionFlow::default();
        flow.want(true);
        assert_eq!(flow.next(None), CaptionStep::AddBot);
        flow.failed();
        assert!(!flow.wanted());
        flow.want(true);
        assert_eq!(flow.next(None), CaptionStep::AddBot);
    }
}
