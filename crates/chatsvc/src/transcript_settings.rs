use serde_json::{Value, json};
use session::{Method, Request, Session};

use crate::cards::{CardTransport, DEFAULT_MT_REGION, SessionCardTransport, spaces_scope};
use crate::error::{Error, Result};
use crate::messages::encode;

const EMPTY_STATUS: u16 = 204;

/// User-level speaker attribution preference for live captions and transcripts, synced via the
/// Teams Middle Tier transcript settings store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TranscriptMeetingSettings {
    /// Explicit user preference (`attributionSettings.enableSpeakerAttribution`), or `None` when
    /// the account has no saved override yet (`204 No Content` or unset field), in which case
    /// Teams applies the tenant `speakerAttributionMode` default.
    pub enable_speaker_attribution: Option<bool>,
}

pub struct TranscriptSettingsClient<T: CardTransport = SessionCardTransport> {
    transport: T,
    mt_base: String,
}

impl TranscriptSettingsClient<SessionCardTransport> {
    pub fn new(session: &Session) -> Self {
        Self::with_transport(SessionCardTransport::new(session), DEFAULT_MT_REGION)
    }
}

impl<T: CardTransport> TranscriptSettingsClient<T> {
    pub fn with_transport(transport: T, mt_region: &str) -> Self {
        Self {
            transport,
            mt_base: format!("https://teams.cloud.microsoft/api/mt/{mt_region}/beta"),
        }
    }

    pub fn get_url(&self, tenant_id: &str, user_id: &str) -> Result<String> {
        let (tenant_id, user_id) = validate_identity(tenant_id, user_id)?;
        Ok(format!(
            "{}/users/getUserTranscriptMeetingSettings/tenant/{}/user/{}",
            self.mt_base,
            encode(tenant_id),
            encode(user_id)
        ))
    }

    pub fn update_url(&self, tenant_id: &str, user_id: &str) -> Result<String> {
        let (tenant_id, user_id) = validate_identity(tenant_id, user_id)?;
        Ok(format!(
            "{}/users/updateUserTranscriptMeetingSettings/tenant/{}/user/{}",
            self.mt_base,
            encode(tenant_id),
            encode(user_id)
        ))
    }

    pub async fn read(&self, tenant_id: &str, user_id: &str) -> Result<TranscriptMeetingSettings> {
        let url = self.get_url(tenant_id, user_id)?;
        let answer = self
            .transport
            .send(Request::get(url), spaces_scope())
            .await?;
        if !answer.is_success() {
            return Err(Error::Session(session::Error::api(
                answer.status,
                "getUserTranscriptMeetingSettings",
                answer.body,
            )));
        }
        parse_transcript_meeting_settings(answer.status, &answer.body)
    }

    pub async fn write(
        &self,
        tenant_id: &str,
        user_id: &str,
        enable_speaker_attribution: bool,
    ) -> Result<()> {
        let url = self.update_url(tenant_id, user_id)?;
        let body = json!({
            "attributionSettings": {
                "enableSpeakerAttribution": enable_speaker_attribution,
            }
        });
        let request = Request::with_body(Method::Put, url, body);
        let answer = self.transport.send(request, spaces_scope()).await?;
        if !answer.is_success() {
            return Err(Error::Session(session::Error::api(
                answer.status,
                "updateUserTranscriptMeetingSettings",
                answer.body,
            )));
        }
        Ok(())
    }
}

fn validate_identity<'a>(tenant_id: &'a str, user_id: &'a str) -> Result<(&'a str, &'a str)> {
    let tenant_id = tenant_id.trim();
    let user_id = user_id.trim();
    let user_id = user_id.strip_prefix("8:orgid:").unwrap_or(user_id).trim();
    if tenant_id.is_empty() || user_id.is_empty() {
        return Err(Error::UnexpectedAnswer(
            "transcript meeting settings require tenant and user ids".into(),
        ));
    }
    Ok((tenant_id, user_id))
}

pub fn parse_transcript_meeting_settings(
    status: u16,
    body: &Value,
) -> Result<TranscriptMeetingSettings> {
    if status == EMPTY_STATUS {
        return Ok(TranscriptMeetingSettings {
            enable_speaker_attribution: None,
        });
    }
    let Some(object) = body.as_object() else {
        return Err(Error::UnexpectedAnswer(
            "getUserTranscriptMeetingSettings: expected JSON object".into(),
        ));
    };
    let attribution = match object.get("attributionSettings") {
        None | Some(Value::Null) => {
            return Ok(TranscriptMeetingSettings {
                enable_speaker_attribution: None,
            });
        }
        Some(Value::Object(map)) => map,
        Some(_) => {
            return Err(Error::UnexpectedAnswer(
                "getUserTranscriptMeetingSettings: attributionSettings was not an object".into(),
            ));
        }
    };
    let enable_speaker_attribution = match attribution.get("enableSpeakerAttribution") {
        Some(Value::Bool(value)) => Some(*value),
        None | Some(Value::Null) => None,
        Some(_) => {
            return Err(Error::UnexpectedAnswer(
                "getUserTranscriptMeetingSettings: enableSpeakerAttribution was not a boolean"
                    .into(),
            ));
        }
    };
    Ok(TranscriptMeetingSettings {
        enable_speaker_attribution,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use session::{ApiResponse, Scope};

    use super::*;

    struct FakeTransport {
        reply: Mutex<Option<Result<ApiResponse>>>,
        sent: Mutex<Vec<(Request, Scope)>>,
    }

    impl FakeTransport {
        fn returning(status: u16, body: Value) -> Self {
            Self {
                reply: Mutex::new(Some(Ok(ApiResponse {
                    status,
                    body,
                    retry_after: None,
                }))),
                sent: Mutex::new(Vec::new()),
            }
        }
    }

    impl CardTransport for &FakeTransport {
        async fn send(&self, request: Request, scope: Scope) -> Result<ApiResponse> {
            self.sent.lock().unwrap().push((request, scope));
            self.reply.lock().unwrap().take().unwrap()
        }
    }

    #[tokio::test]
    async fn read_parses_explicit_speaker_attribution_and_uses_spaces_scope() {
        let transport = FakeTransport::returning(
            200,
            json!({
                "attributionSettings": {
                    "enableSpeakerAttribution": false
                }
            }),
        );
        let client = TranscriptSettingsClient::with_transport(&transport, "emea");

        let settings = client
            .read("tenant-1", "8:orgid:user-1")
            .await
            .expect("settings");

        assert_eq!(
            settings,
            TranscriptMeetingSettings {
                enable_speaker_attribution: Some(false),
            }
        );
        let sent = transport.sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0.method, Method::Get);
        assert_eq!(
            sent[0].0.url,
            "https://teams.cloud.microsoft/api/mt/emea/beta/users/getUserTranscriptMeetingSettings/tenant/tenant-1/user/user-1"
        );
        assert_eq!(sent[0].1, spaces_scope());
    }

    #[tokio::test]
    async fn read_treats_204_and_missing_field_as_unset_override() {
        let empty = FakeTransport::returning(204, Value::Null);
        let settings = TranscriptSettingsClient::with_transport(&empty, "noam")
            .read("tenant-1", "user-1")
            .await
            .expect("204 unset");
        assert_eq!(settings.enable_speaker_attribution, None);

        let bare = FakeTransport::returning(200, json!({}));
        let settings = TranscriptSettingsClient::with_transport(&bare, "noam")
            .read("tenant-1", "user-1")
            .await
            .expect("empty object unset");
        assert_eq!(settings.enable_speaker_attribution, None);
    }

    #[tokio::test]
    async fn read_rejects_errors_empty_200_and_malformed_answers_without_guessing() {
        let failed = FakeTransport::returning(500, json!({"message": "boom"}));
        assert!(
            TranscriptSettingsClient::with_transport(&failed, "emea")
                .read("tenant-1", "user-1")
                .await
                .is_err()
        );

        let empty_ok = FakeTransport::returning(200, Value::Null);
        assert!(
            TranscriptSettingsClient::with_transport(&empty_ok, "emea")
                .read("tenant-1", "user-1")
                .await
                .is_err()
        );

        let non_object = FakeTransport::returning(200, json!("unexpected"));
        assert!(
            TranscriptSettingsClient::with_transport(&non_object, "emea")
                .read("tenant-1", "user-1")
                .await
                .is_err()
        );

        let non_bool = FakeTransport::returning(
            200,
            json!({"attributionSettings": {"enableSpeakerAttribution": "no"}}),
        );
        assert!(
            TranscriptSettingsClient::with_transport(&non_bool, "emea")
                .read("tenant-1", "user-1")
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn write_sends_put_with_attribution_settings_body() {
        let transport = FakeTransport::returning(200, json!({}));
        let client = TranscriptSettingsClient::with_transport(&transport, "emea");

        client
            .write("tenant-1", "user-1", false)
            .await
            .expect("write");

        let sent = transport.sent.lock().unwrap();
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].0.method, Method::Put);
        assert_eq!(
            sent[0].0.url,
            "https://teams.cloud.microsoft/api/mt/emea/beta/users/updateUserTranscriptMeetingSettings/tenant/tenant-1/user/user-1"
        );
        assert_eq!(
            sent[0].0.body,
            Some(json!({
                "attributionSettings": {
                    "enableSpeakerAttribution": false
                }
            }))
        );
        assert_eq!(sent[0].1, spaces_scope());
    }

    #[tokio::test]
    async fn empty_tenant_or_user_id_is_rejected_and_reserved_chars_are_encoded() {
        let transport = FakeTransport::returning(200, json!({}));
        let client = TranscriptSettingsClient::with_transport(&transport, "emea");
        assert!(client.read("", "user-1").await.is_err());
        assert!(client.read("tenant-1", "   ").await.is_err());
        assert!(client.write("tenant-1", "8:orgid:  ", false).await.is_err());
        assert!(transport.sent.lock().unwrap().is_empty());

        let url = client
            .get_url("tenant/a?b", "8:orgid: user+1#x ")
            .expect("encoded url");
        assert_eq!(
            url,
            "https://teams.cloud.microsoft/api/mt/emea/beta/users/getUserTranscriptMeetingSettings/tenant/tenant%2Fa%3Fb/user/user%2B1%23x"
        );
    }
}
