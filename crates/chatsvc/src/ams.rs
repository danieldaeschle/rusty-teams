use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use session::{App, Method, Request, Scope, Session};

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

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct UploadKind {
    pub object: &'static str,
    pub content: &'static str,
}

pub(crate) const IMAGE_UPLOAD: UploadKind = UploadKind {
    object: "pish/image",
    content: "imgpsh",
};

pub(crate) const VOICE_UPLOAD: UploadKind = UploadKind {
    object: "sharing/audio",
    content: "audio",
};

fn uploaded_on(base: &str, kind: UploadKind, body: &Value) -> Result<AmsImage> {
    let object_id = uploaded_object_id(body)?;
    let url = if kind == VOICE_UPLOAD {
        format!("{base}v1/objects/{object_id}/views/audio")
    } else {
        full_size_url_on(base, &object_id)
    };
    Ok(AmsImage { url, object_id })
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
    uploaded_on(AMS_BASE, IMAGE_UPLOAD, body)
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
        self.upload(IMAGE_UPLOAD, conversation_id, bytes, filename)
            .await
    }

    /// The recording of a voice message, for the members of `conversation_id`.
    pub async fn upload_voice(
        &self,
        conversation_id: &str,
        bytes: &[u8],
        filename: &str,
    ) -> Result<AmsImage> {
        self.upload(VOICE_UPLOAD, conversation_id, bytes, filename)
            .await
    }

    async fn upload(
        &self,
        kind: UploadKind,
        conversation_id: &str,
        bytes: &[u8],
        filename: &str,
    ) -> Result<AmsImage> {
        let endpoints = crate::endpoints::resolve(&self.session).await;
        let base = endpoints.ams_base();
        if self.session.is_native()
            && let Some(authz_urls) = endpoints.authz_urls()
        {
            let object_id = self
                .upload_native(
                    &base,
                    &authz_urls,
                    json!({
                        "type": kind.object,
                        "permissions": { conversation_id: ["read"] },
                        "sharingMode": "Inline",
                        "filename": filename,
                    }),
                    kind.content,
                    bytes,
                )
                .await?;
            return uploaded_on(&base, kind, &json!({ "id": object_id }));
        }
        let arguments = json!({
            "base": base,
            "object": kind.object,
            "content": kind.content,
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
                true,
            )
        };
        let mut answer = skype_fetch_answer(upload().await?);
        // The script dropped the refused skype token, so one more attempt runs with a fresh one.
        if answer.status == UNAUTHORIZED {
            answer = skype_fetch_answer(upload().await?);
        }
        ensure_success(&answer)?;
        uploaded_on(&base, kind, &answer.body)
    }

    /// Teams' group chat picture: one `avatar/group` object readable by the chat's members, the picture
    /// uploaded as its `avatar` content; AMS makes the views from it (`avatar_fullsize` and
    /// `avatar_fullsize_transparent`; those two take no upload). Answers the `avatar_fullsize` view the
    /// chat's `picture` property is set to.
    pub async fn upload_group_picture(&self, thread_id: &str, jpeg: &[u8]) -> Result<AmsImage> {
        let endpoints = crate::endpoints::resolve(&self.session).await;
        let base = endpoints.ams_base();
        if self.session.is_native()
            && let Some(authz_urls) = endpoints.authz_urls()
        {
            let object_id = self
                .upload_native(
                    &base,
                    &authz_urls,
                    json!({
                        "type": "avatar/group",
                        "permissions": { thread_id: ["read"] },
                    }),
                    "avatar",
                    jpeg,
                )
                .await?;
            return uploaded_group_picture_on(&base, &json!({ "id": object_id }));
        }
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
                true,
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
        if self.session.is_native()
            && let Some(authz_urls) = crate::endpoints::resolve(&self.session).await.authz_urls()
        {
            return fetch_image_view(url.as_str(), || async {
                self.download_native(url.as_str(), &scope, &authz_urls)
                    .await
            })
            .await;
        }
        let args = json!({ "url": url.as_str() });
        fetch_image_view(url.as_str(), || async {
            let result = self
                .session
                .run_with_token(App::Teams, &scope, DOWNLOAD_BODY, &args, false, false)
                .await?;
            Ok(skype_fetch_answer(result))
        })
        .await
    }

    async fn download_native(
        &self,
        url: &str,
        scope: &Scope,
        authz_urls: &[String],
    ) -> Result<session::ApiResponse> {
        // Keep the same CSA sign-in gate as the page path (hits NativeHttp's RAM cache while signed in).
        let _ = self.session.access_token(App::Teams, scope, false).await?;
        for attempt in 0..2 {
            let (skype_token, _) = crate::authz::skype_token(&self.session, authz_urls).await?;
            let req = Request::anonymous_binary_get(
                url,
                vec![
                    (
                        "Authorization".to_owned(),
                        format!("skype_token {skype_token}"),
                    ),
                    (
                        "x-ms-client-version".to_owned(),
                        "1415/1.0.0.2018090100".to_owned(),
                    ),
                ],
            );
            let answer = self.session.batch(&[req], scope).await?.remove(0);
            if answer.status == 401 {
                crate::authz::invalidate(&self.session, &skype_token).await;
                if attempt == 0 {
                    continue;
                }
            }
            return Ok(answer);
        }
        unreachable!("loop returns on attempt 1")
    }

    async fn upload_native(
        &self,
        base: &str,
        authz_urls: &[String],
        create_body: Value,
        content_slot: &str,
        bytes: &[u8],
    ) -> Result<String> {
        let scope = Scope::new(CSA_RESOURCE, CSA_SCOPE);
        // Keep the same CSA sign-in gate as the page path (hits NativeHttp's RAM cache while signed in).
        let _ = self.session.access_token(App::Teams, &scope, false).await?;
        let objects = format!("{base}v1/objects/");
        let mut created = None;
        let mut created_with = None;
        for attempt in 0..2 {
            let (skype_token, _) = crate::authz::skype_token(&self.session, authz_urls).await?;
            let mut create_req = Request::get(&objects);
            create_req.method = Method::Post;
            create_req.body = Some(create_body.clone());
            create_req.anonymous = true;
            create_req.headers.push((
                "Authorization".to_owned(),
                format!("skype_token {skype_token}"),
            ));
            create_req.headers.push((
                "x-ms-client-version".to_owned(),
                "1415/1.0.0.2018090100".to_owned(),
            ));
            create_req
                .headers
                .push(("Accept".to_owned(), "application/json".to_owned()));
            let answer = self.session.batch(&[create_req], &scope).await?.remove(0);
            if answer.status == 401 {
                crate::authz::invalidate(&self.session, &skype_token).await;
                if attempt == 0 {
                    continue;
                }
            }
            created = Some(answer);
            created_with = Some(skype_token);
            break;
        }
        let created = created.expect("loop ran at least once");
        ensure_success(&created)?;
        let object_id = uploaded_object_id(&created.body)?;
        // Reuse the credential that created the object. A second authz lookup can fail after
        // AMS already accepted the object, and a token with no reusable expiry would force that lookup.
        let mut skype_token = created_with.expect("create stored its skype token");

        let put_url = format!("{objects}{object_id}/content/{content_slot}");
        let encoded = STANDARD.encode(bytes);
        let mut stored = None;
        for attempt in 0..2 {
            if attempt > 0 {
                // The page path's image retry runs the CSA token lookup again before a new
                // create. Reuse of the object is fine; a content PUT after 401 still needs
                // that same sign-in gate, including after reconnect advanced the Skype cache.
                let _ = self.session.access_token(App::Teams, &scope, false).await?;
                let (fresh, _) = crate::authz::skype_token(&self.session, authz_urls).await?;
                skype_token = fresh;
            }
            let mut put_headers = vec![
                (
                    "Authorization".to_owned(),
                    format!("skype_token {skype_token}"),
                ),
                (
                    "x-ms-client-version".to_owned(),
                    "1415/1.0.0.2018090100".to_owned(),
                ),
                (
                    "Content-Type".to_owned(),
                    "application/octet-stream".to_owned(),
                ),
            ];
            if !bytes.is_empty() {
                put_headers.push((
                    "Content-Range".to_owned(),
                    format!("bytes 0-{}/{}", bytes.len() - 1, bytes.len()),
                ));
            }
            let put_req = Request::anonymous_bytes(
                Method::Put,
                put_url.clone(),
                put_headers,
                encoded.clone(),
            );
            let answer = self.session.batch(&[put_req], &scope).await?.remove(0);
            if answer.status == 401 {
                crate::authz::invalidate(&self.session, &skype_token).await;
                if attempt == 0 {
                    continue;
                }
            }
            stored = Some(answer);
            break;
        }
        let stored = stored.expect("loop ran at least once");
        ensure_success(&stored)?;
        Ok(object_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_recording_is_heard_through_its_audio_view() {
        let body = json!({"id": "0-weu-d4-abc123"});
        let voice = uploaded_on(AMS_BASE, VOICE_UPLOAD, &body).unwrap();
        assert!(
            voice
                .url
                .ends_with("/v1/objects/0-weu-d4-abc123/views/audio")
        );
        assert!(crate::is_ams_object_url(&voice.url), "{}", voice.url);
    }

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
