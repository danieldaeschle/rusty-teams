use serde_json::Value;
use session::{Method, Request, SPACES, Scope, Session};
use url::Url;

use crate::error::{Error, Result};
use crate::signaling::{CHATSVC_REGION, MeetingTarget};
use crate::trouter_events::find_key;

const WHITEBOARD_HOST: &str = "whiteboard.microsoft.com";
const BOARD_SCOPE: &str = "user_impersonation";
const SHARE_URL_KEYS: [&str; 6] = [
    "url",
    "shareUrl",
    "webUrl",
    "documentUrl",
    "contentUrl",
    "presentationUrl",
];
const SHARE_SUBJECT_KEYS: [&str; 3] = ["title", "fileName", "documentName"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentShare {
    pub session_id: String,
    pub presenter: Option<String>,
    pub subject: String,
    pub url: Option<String>,
    pub whiteboard: bool,
}

impl ContentShare {
    pub fn has_share_url(&self) -> bool {
        self.url.as_deref().is_some_and(is_web_url)
    }

    /// Whiteboard shares always surface (even before a link arrives); other content shares
    /// (such as PowerPoint Live or shared documents) surface when they carry a web link.
    pub fn is_supported(&self) -> bool {
        self.whiteboard || self.has_share_url()
    }
}

fn is_web_url(raw: &str) -> bool {
    Url::parse(raw.trim()).ok().is_some_and(|url| {
        matches!(url.scheme(), "https" | "http")
            && url.host_str().is_some_and(|host| !host.is_empty())
    })
}

/// A whiteboard share is told apart by the board host in the share URL or by its name.
fn is_whiteboard(identifier: &str, subject: &str, url: Option<&str>) -> bool {
    let named = |text: &str| text.to_ascii_lowercase().contains("whiteboard");
    let board_host = url.is_some_and(|raw| {
        Url::parse(raw.trim()).ok().is_some_and(|parsed| {
            parsed.host_str().is_some_and(|host| {
                host.eq_ignore_ascii_case(WHITEBOARD_HOST)
                    || host
                        .to_ascii_lowercase()
                        .ends_with(&format!(".{WHITEBOARD_HOST}"))
            })
        })
    });
    board_host || named(identifier) || named(subject)
}

fn first_web_url(root: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        find_key(root, key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| is_web_url(value))
            .map(str::to_owned)
    })
}

fn first_non_empty(root: &Value, keys: &[&str]) -> Option<String> {
    keys.iter().find_map(|key| {
        find_key(root, key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    })
}

pub fn content_share(body: &Value) -> Option<ContentShare> {
    let raw_state = find_key(body, "sessionState")?;
    let parsed_state = raw_state
        .as_str()
        .and_then(|text| serde_json::from_str::<Value>(text).ok());
    let state = parsed_state.as_ref().unwrap_or(raw_state);
    let text = |key: &str| {
        find_key(body, key)
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default()
            .to_owned()
    };
    let url = first_web_url(state, &SHARE_URL_KEYS).or_else(|| {
        first_web_url(
            body,
            &["shareUrl", "webUrl", "documentUrl", "presentationUrl"],
        )
    });
    let presenter = find_key(body, "presenter").and_then(|presenter| match presenter {
        Value::String(mri) => Some(mri.clone()),
        other => other["id"]
            .as_str()
            .or_else(|| other["mri"].as_str())
            .map(str::to_owned),
    });
    let identifier = text("identifier");
    let explicit_subject = text("subject");
    let whiteboard = is_whiteboard(&identifier, &explicit_subject, url.as_deref());
    let subject = if explicit_subject.is_empty() {
        first_non_empty(state, &SHARE_SUBJECT_KEYS).unwrap_or_default()
    } else {
        explicit_subject
    };
    Some(ContentShare {
        session_id: text("sessionId"),
        presenter,
        subject,
        url,
        whiteboard,
    })
}

/// Applies a `contentSharingUpdate` to the active share, merging same-session deltas
/// and clearing stale shares when a new unsupported session replaces them.
/// Returns `true` when `current` changed and should be emitted to the UI.
pub fn apply_content_share_update(current: &mut Option<ContentShare>, body: &Value) -> bool {
    let Some(next) = content_share(body) else {
        return false;
    };
    let same_session = current
        .as_ref()
        .is_some_and(|prev| !prev.session_id.is_empty() && prev.session_id == next.session_id);
    let updated = if same_session {
        let prev = current.as_ref().expect("checked above");
        let merged = ContentShare {
            session_id: prev.session_id.clone(),
            presenter: next.presenter.or_else(|| prev.presenter.clone()),
            subject: if next.subject.is_empty() {
                prev.subject.clone()
            } else {
                next.subject
            },
            url: next.url.or_else(|| prev.url.clone()),
            whiteboard: prev.whiteboard || next.whiteboard,
        };
        merged.is_supported().then_some(merged)
    } else if next.is_supported() {
        Some(next)
    } else {
        None
    };
    if *current == updated {
        return false;
    }
    *current = updated;
    true
}

/// Applies a `contentSharingEnd` to the active share. Ignores end notifications
/// whose `sessionId` belongs to a different session. Returns `true` when cleared.
pub fn apply_content_share_end(current: &mut Option<ContentShare>, body: &Value) -> bool {
    let Some(prev) = current.as_ref() else {
        return false;
    };
    let ended_session = find_key(body, "sessionId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let matches_active =
        ended_session.is_none_or(|id| prev.session_id.is_empty() || prev.session_id == id);
    if !matches_active {
        return false;
    }
    *current = None;
    true
}

pub(crate) fn encoded(component: &str) -> String {
    component
        .bytes()
        .map(|byte| match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (byte as char).to_string()
            }
            other => format!("%{other:02X}"),
        })
        .collect()
}

pub fn board_url(target: &MeetingTarget, meeting_title: &str) -> String {
    format!(
        "https://teams.cloud.microsoft/api/mt/{CHATSVC_REGION}/beta/meetings/fluidboard?threadId={}&messageId=0&organizerId={}&tenantId={}&meetingTitle={}",
        encoded(&target.thread_id),
        encoded(&target.organizer_id),
        encoded(&target.tenant_id),
        encoded(meeting_title),
    )
}

pub async fn fetch_board(
    session: &Session,
    target: &MeetingTarget,
    meeting_title: &str,
) -> Result<String> {
    let url = chatsvc::endpoints::resolve(session)
        .await
        .rewrite_url(&board_url(target, meeting_title));
    let request = Request {
        method: Method::Get,
        ..Request::get(url)
    };
    let response = session
        .send(request, &Scope::new(SPACES, BOARD_SCOPE))
        .await?;
    if !response.is_success() {
        return Err(Error::Signaling(format!(
            "whiteboard answered HTTP {}",
            response.status
        )));
    }
    response.body["url"]
        .as_str()
        .or_else(|| response.body["shareUrl"].as_str())
        .map(str::to_owned)
        .ok_or_else(|| Error::Signaling("whiteboard answer without a url".into()))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn share(url: &str, subject: &str) -> Value {
        json!({"contentSharingUpdate": {
            "sessionId": "s-1",
            "identifier": "app-id",
            "presenter": {"id": "8:orgid:ana", "displayName": "Ana"},
            "subject": subject,
            "sequenceNumber": 2,
            "sessionState": {"url": url, "passThrough": "x"},
            "links": {"contentSharingController": "https://css.skype.com/contentshare/1"},
        }})
    }

    #[test]
    fn a_board_url_marks_the_share_as_a_whiteboard() {
        let parsed = content_share(&share(
            "https://app.whiteboard.microsoft.com/me/whiteboards/x?encodedShareLink=1",
            "Meeting",
        ))
        .unwrap();
        assert!(parsed.whiteboard);
        assert_eq!(parsed.presenter.as_deref(), Some("8:orgid:ana"));
        assert_eq!(parsed.session_id, "s-1");
        assert!(parsed.url.as_deref().unwrap().contains("encodedShareLink"));
    }

    #[test]
    fn the_name_marks_a_whiteboard_when_the_url_does_not() {
        assert!(
            content_share(&share("https://example.com/board", "Microsoft Whiteboard"))
                .unwrap()
                .whiteboard
        );
        assert!(
            !content_share(&share("https://example.com/deck", "Quarterly slides"))
                .unwrap()
                .whiteboard
        );
    }

    #[test]
    fn a_string_presenter_and_a_missing_url_still_parse() {
        let body = json!({"sessionId": "s", "presenter": "8:orgid:bo", "identifier": "whiteboard", "sessionState": {}});
        let parsed = content_share(&body).unwrap();
        assert_eq!(parsed.presenter.as_deref(), Some("8:orgid:bo"));
        assert!(parsed.url.is_none());
        assert!(parsed.whiteboard);
        assert!(content_share(&json!({"sessionId": "s"})).is_none());
    }

    #[test]
    fn a_document_share_with_a_web_url_is_supported_and_non_web_shares_are_ignored() {
        let deck = content_share(&share(
            "https://contoso.sharepoint.com/sites/eng/Q3-slides.pptx",
            "Q3 slides.pptx",
        ))
        .unwrap();
        assert!(!deck.whiteboard);
        assert!(deck.is_supported());
        assert_eq!(deck.subject, "Q3 slides.pptx");

        let alt_keys = json!({
            "sessionId": "s-2",
            "presenter": "8:orgid:bo",
            "identifier": "powerpoint-live",
            "sessionState": {
                "shareUrl": "https://contoso.sharepoint.com/decks/review",
                "fileName": "Architecture.pptx"
            }
        });
        let parsed = content_share(&alt_keys).unwrap();
        assert!(!parsed.whiteboard);
        assert!(parsed.is_supported());
        assert_eq!(parsed.subject, "Architecture.pptx");
        assert_eq!(
            parsed.url.as_deref(),
            Some("https://contoso.sharepoint.com/decks/review")
        );

        let encoded_state = json!({
            "sessionId": "s-3",
            "presenter": "8:orgid:bo",
            "identifier": "powerpoint-live",
            "sessionState": "{\"webUrl\":\"https://contoso.sharepoint.com/decks/q4\",\"title\":\"Q4 Plan\"}"
        });
        let parsed = content_share(&encoded_state).unwrap();
        assert!(parsed.is_supported());
        assert_eq!(parsed.subject, "Q4 Plan");

        for rejected in [
            json!({"sessionId": "s", "identifier": "app", "sessionState": {}}),
            json!({"sessionId": "s", "identifier": "app", "sessionState": {"url": "javascript:alert(1)"}}),
            json!({"sessionId": "s", "identifier": "app", "sessionState": {"url": "file:///etc/passwd"}}),
            json!({"sessionId": "s", "identifier": "app", "sessionState": {"url": "ms-word:ofe|u|https://attacker.example/a.docx"}}),
            json!({"sessionId": "s", "identifier": "app", "sessionState": {"url": "not-a-url"}}),
        ] {
            let parsed = content_share(&rejected).unwrap();
            assert!(!parsed.whiteboard);
            assert!(!parsed.is_supported(), "should reject {rejected}");
            assert!(
                parsed.url.is_none(),
                "non-web url should be dropped for {rejected}"
            );
        }
    }

    #[test]
    fn non_web_url_never_shadows_web_url_or_bypasses_whiteboard_safety() {
        let shadowed = json!({
            "sessionId": "s-4",
            "presenter": "8:orgid:ana",
            "identifier": "powerpoint-live",
            "sessionState": {
                "url": "ms-powerpoint:ofe|u|https://contoso.sharepoint.com/deck.pptx",
                "presentation": {
                    "webUrl": "https://contoso.sharepoint.com/decks/q4",
                    "fileName": "Nested.pptx"
                }
            }
        });
        let parsed = content_share(&shadowed).unwrap();
        assert!(!parsed.whiteboard);
        assert_eq!(
            parsed.url.as_deref(),
            Some("https://contoso.sharepoint.com/decks/q4")
        );
        assert_eq!(parsed.subject, "Nested.pptx");

        let spoofed_host = share("https://evil.example/whiteboard.microsoft.com/x", "Slides");
        let parsed = content_share(&spoofed_host).unwrap();
        assert!(!parsed.whiteboard);

        let unsafe_wb = share(
            "ms-word:ofe|u|https://attacker.example/x.docx",
            "Whiteboard",
        );
        let parsed = content_share(&unsafe_wb).unwrap();
        assert!(parsed.whiteboard);
        assert!(parsed.url.is_none());
    }

    #[test]
    fn share_updates_merge_same_session_deltas_clear_stale_shares_and_match_end_session() {
        let mut active = None;
        assert!(apply_content_share_update(
            &mut active,
            &share("https://contoso.sharepoint.com/deck.pptx", "Deck.pptx"),
        ));
        assert_eq!(active.as_ref().unwrap().subject, "Deck.pptx");

        // Same-session slide change omitting url & subject preserves both.
        let delta = json!({
            "sessionId": "s-1",
            "identifier": "app-id",
            "sessionState": {"slide": 3}
        });
        assert!(!apply_content_share_update(&mut active, &delta));
        assert_eq!(
            active.as_ref().unwrap().url.as_deref(),
            Some("https://contoso.sharepoint.com/deck.pptx")
        );
        assert_eq!(active.as_ref().unwrap().subject, "Deck.pptx");

        // Out-of-order end for a different session does not clear the active share.
        assert!(!apply_content_share_end(
            &mut active,
            &json!({"sessionId": "s-old"}),
        ));
        assert!(active.is_some());

        // A new unsupported session clears the previous stale share.
        assert!(apply_content_share_update(
            &mut active,
            &json!({"sessionId": "s-2", "identifier": "app", "sessionState": {}}),
        ));
        assert!(active.is_none());

        // Matching end clears an active share, and empty end also clears it.
        assert!(apply_content_share_update(
            &mut active,
            &share("https://contoso.sharepoint.com/deck.pptx", "Deck.pptx"),
        ));
        assert!(apply_content_share_end(
            &mut active,
            &json!({"sessionId": "s-1"}),
        ));
        assert!(active.is_none());
        assert!(!apply_content_share_end(&mut active, &Value::Null));
    }

    #[test]
    fn fallback_filename_mentioning_whiteboard_is_not_classified_as_a_whiteboard() {
        let body = json!({
            "sessionId": "s-wb-doc",
            "identifier": "com.microsoft.teamspace.tab.powerpoint",
            "sessionState": {
                "fileName": "Whiteboard training.pptx",
                "webUrl": "https://contoso.sharepoint.com/sites/eng/Whiteboard%20training.pptx"
            }
        });
        let share = content_share(&body).expect("document share");
        assert!(!share.whiteboard);
        assert_eq!(share.subject, "Whiteboard training.pptx");
    }

    #[test]
    fn the_board_request_names_the_meeting() {
        let target = MeetingTarget {
            thread_id: "19:meeting_x@thread.v2".into(),
            message_id: None,
            tenant_id: "t-1".into(),
            organizer_id: "o-1".into(),
            meeting_data: None,
        };
        let url = board_url(&target, "Q3 plan");
        assert!(
            url.starts_with("https://teams.cloud.microsoft/api/mt/emea/beta/meetings/fluidboard?")
        );
        assert!(url.contains("threadId=19%3Ameeting_x%40thread.v2"));
        assert!(url.contains("messageId=0&organizerId=o-1&tenantId=t-1&meetingTitle=Q3%20plan"));
    }
}
