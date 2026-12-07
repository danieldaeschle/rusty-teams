use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use session::{App, Scope, Session};

use crate::error::{Error, Result};
use crate::links::{LinkImage, decoded_image, trusted_ams_image_url};
use crate::messages::ensure_success;
use crate::pins::transport::{CSA_RESOURCE, CSA_SCOPE, skype_fetch_answer};

const AMS_BASE: &str = "https://de-prod.asyncgw.teams.microsoft.com/";
const UPLOAD_BODY: &str = concat!(
    include_str!("../assets/skype_token.js"),
    include_str!("../assets/ams_upload.js")
);
const DOWNLOAD_BODY: &str = concat!(
    include_str!("../assets/skype_token.js"),
    include_str!("../assets/ams_download.js")
);
const FULL_SIZE_VIEW: &str = "/views/imgpsh_fullsize";
const IMAGE_RETRY_DELAYS: [Duration; 2] = [Duration::from_millis(500), Duration::from_secs(2)];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmsImage {
    pub object_id: String,
    pub url: String,
}

pub fn full_size_url(object_id: &str) -> String {
    format!("{AMS_BASE}v1/objects/{object_id}{FULL_SIZE_VIEW}")
}

fn uploaded_image(body: &Value) -> Result<AmsImage> {
    let object_id = body
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| {
            !id.is_empty()
                && id
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || character == '-')
        })
        .ok_or_else(|| Error::UnexpectedAnswer("ams upload has no object id".into()))?;
    Ok(AmsImage {
        object_id: object_id.to_owned(),
        url: full_size_url(object_id),
    })
}

pub struct Ams {
    session: Session,
}

impl Ams {
    pub fn new(session: &Session) -> Self {
        Ams {
            session: session.clone(),
        }
    }

    /// The image is readable by members of `conversation_id` only.
    pub async fn upload_image(
        &self,
        conversation_id: &str,
        bytes: &[u8],
        filename: &str,
    ) -> Result<AmsImage> {
        let arguments = json!({
            "base": AMS_BASE,
            "conversationId": conversation_id,
            "filename": filename,
            "base64": STANDARD.encode(bytes),
        });
        let answer = self
            .session
            .run_with_token(
                App::Teams,
                &Scope::new(CSA_RESOURCE, CSA_SCOPE),
                UPLOAD_BODY,
                &arguments,
                false,
            )
            .await?;
        let answer = skype_fetch_answer(answer);
        ensure_success(&answer)?;
        uploaded_image(&answer.body)
    }

    /// Reads an AMS image view such as `.../v1/objects/{id}/views/imgo` with the Skype token.
    pub async fn download_image(&self, url: &str) -> Result<LinkImage> {
        let Some(url) = trusted_ams_image_url(url) else {
            return Err(Error::UnexpectedAnswer(format!(
                "not an AMS image url: {url}"
            )));
        };
        let scope = Scope::new(CSA_RESOURCE, CSA_SCOPE);
        let args = json!({ "url": url.as_str() });
        let mut delays = IMAGE_RETRY_DELAYS.into_iter();
        loop {
            let result = self
                .session
                .run_with_token(App::Teams, &scope, DOWNLOAD_BODY, &args, false)
                .await?;
            let answer = skype_fetch_answer(result);
            // A new message can arrive before AMS has published its image view.
            if matches!(answer.status, 404 | 502 | 503 | 504)
                && answer.retry_after.is_none()
                && let Some(delay) = delays.next()
            {
                tokio::time::sleep(delay).await;
                continue;
            }
            ensure_success(&answer)?;
            return decoded_image(&answer.body);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_uploaded_object_becomes_its_full_size_view() {
        let image = uploaded_image(&json!({"id": "0-weu-d4-abc123"})).unwrap();
        assert_eq!(image.object_id, "0-weu-d4-abc123");
        assert_eq!(
            image.url,
            "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/0-weu-d4-abc123/views/imgpsh_fullsize"
        );
        assert!(uploaded_image(&json!({"id": "../x"})).is_err());
        assert!(uploaded_image(&json!({})).is_err());
    }
}
