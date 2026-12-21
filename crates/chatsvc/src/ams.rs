use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use session::{App, Scope, Session};

use crate::error::{Error, Result};
use crate::links::{LinkImage, fetch_image_view, trusted_ams_image_url};
use crate::messages::ensure_success;
use crate::pins::transport::{CSA_RESOURCE, CSA_SCOPE, skype_fetch_answer};

const AMS_BASE: &str = "https://de-prod.asyncgw.teams.microsoft.com/";
const UPLOAD_BODY: &str = concat!(
    include_str!("../assets/skype_token.js"),
    include_str!("../assets/ams_upload.js")
);
const GROUP_PICTURE_BODY: &str = concat!(
    include_str!("../assets/skype_token.js"),
    include_str!("../assets/ams_group_picture.js")
);
const DOWNLOAD_BODY: &str = concat!(
    include_str!("../assets/skype_token.js"),
    include_str!("../assets/ams_download.js")
);
const FULL_SIZE_VIEW: &str = "/views/imgpsh_fullsize";
const GROUP_PICTURE_VIEW: &str = "/views/avatar_fullsize";
/// An image goes up in one request, so a slow uplink needs time beyond the evaluate timeout.
const SLOW_UPLINK_BYTES_PER_SECOND: u64 = 128 * 1024;
const UNAUTHORIZED: u16 = 401;

pub(crate) fn upload_allowance(bytes: &[u8]) -> Duration {
    Duration::from_secs(bytes.len() as u64 / SLOW_UPLINK_BYTES_PER_SECOND)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AmsImage {
    pub object_id: String,
    pub url: String,
}

pub fn full_size_url(object_id: &str) -> String {
    full_size_url_on(AMS_BASE, object_id)
}

fn full_size_url_on(base: &str, object_id: &str) -> String {
    format!("{base}v1/objects/{object_id}{FULL_SIZE_VIEW}")
}

/// The view a group chat's `picture` thread property points at.
pub fn group_picture_url(object_id: &str) -> String {
    group_picture_url_on(AMS_BASE, object_id)
}

fn group_picture_url_on(base: &str, object_id: &str) -> String {
    format!("{base}v1/objects/{object_id}{GROUP_PICTURE_VIEW}")
}

pub(crate) fn uploaded_object_id(body: &Value) -> Result<String> {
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
    Ok(object_id.to_owned())
}

fn uploaded_image_on(base: &str, body: &Value) -> Result<AmsImage> {
    let object_id = uploaded_object_id(body)?;
    Ok(AmsImage {
        url: full_size_url_on(base, &object_id),
        object_id,
    })
}

fn uploaded_group_picture_on(base: &str, body: &Value) -> Result<AmsImage> {
    let object_id = uploaded_object_id(body)?;
    Ok(AmsImage {
        url: group_picture_url_on(base, &object_id),
        object_id,
    })
}

#[cfg(test)]
fn uploaded_image(body: &Value) -> Result<AmsImage> {
    uploaded_image_on(AMS_BASE, body)
}

#[cfg(test)]
fn uploaded_group_picture(body: &Value) -> Result<AmsImage> {
    uploaded_group_picture_on(AMS_BASE, body)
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
        let base = crate::endpoints::resolve(&self.session).await.ams_base();
        let arguments = json!({
            "base": base,
            "conversationId": conversation_id,
            "filename": filename,
            "base64": STANDARD.encode(bytes),
        });
        // A large upload can take minutes; on the shared queue it would hold up sync and token refreshes.
        let session = self.session.with_independent_page_queue();
        let scope = Scope::new(CSA_RESOURCE, CSA_SCOPE);
        let upload = || {
            session.run_with_token_allowing(
                App::Teams,
                &scope,
                UPLOAD_BODY,
                &arguments,
                false,
                upload_allowance(bytes),
            )
        };
        let mut answer = skype_fetch_answer(upload().await?);
        // The script dropped the refused skype token, so one more attempt runs with a fresh one.
        if answer.status == UNAUTHORIZED {
            answer = skype_fetch_answer(upload().await?);
        }
        ensure_success(&answer)?;
        uploaded_image_on(&base, &answer.body)
    }

    /// Teams' group chat picture: one `avatar/group` object readable by the chat's members, the picture
    /// uploaded as its `avatar` content; AMS makes the views from it (`avatar_fullsize` and
    /// `avatar_fullsize_transparent`; those two take no upload). Answers the `avatar_fullsize` view the
    /// chat's `picture` property is set to.
    pub async fn upload_group_picture(&self, thread_id: &str, jpeg: &[u8]) -> Result<AmsImage> {
        let base = crate::endpoints::resolve(&self.session).await.ams_base();
        let arguments = json!({
            "base": base,
            "conversationId": thread_id,
            "jpeg": STANDARD.encode(jpeg),
        });
        let answer = self
            .session
            .run_with_token(
                App::Teams,
                &Scope::new(CSA_RESOURCE, CSA_SCOPE),
                GROUP_PICTURE_BODY,
                &arguments,
                false,
            )
            .await?;
        let answer = skype_fetch_answer(answer);
        ensure_success(&answer)?;
        uploaded_group_picture_on(&base, &answer.body)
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
        fetch_image_view(url.as_str(), || async {
            let result = self
                .session
                .run_with_token(App::Teams, &scope, DOWNLOAD_BODY, &args, false)
                .await?;
            Ok(skype_fetch_answer(result))
        })
        .await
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

    #[test]
    fn an_uploaded_group_picture_becomes_its_avatar_view() {
        let picture = uploaded_group_picture(&json!({"id": "0-weu-d4-abc123"})).unwrap();
        assert_eq!(
            picture.url,
            "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/0-weu-d4-abc123/views/avatar_fullsize"
        );
        assert!(crate::is_ams_object_url(&picture.url));
        assert!(uploaded_group_picture(&json!({"id": "a/b"})).is_err());
    }

    #[test]
    fn the_group_picture_upload_creates_an_avatar_object_with_its_avatar_content() {
        assert!(GROUP_PICTURE_BODY.contains("type: 'avatar/group'"));
        assert!(GROUP_PICTURE_BODY.contains("permissions: {[args.conversationId]: ['read']}"));
        assert!(GROUP_PICTURE_BODY.contains("'/content/avatar'"));
        assert!(GROUP_PICTURE_BODY.contains("atob(args.jpeg)"));
    }
}
