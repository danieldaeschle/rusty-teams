use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use session::{App, Method, Request, SPACES, Scope, Session};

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
const AUTHZ_SCOPE: &str = "authorization.readwrite";
const CLIENT_VERSION: &str = "1415/1.0.0.2018090100";
/// a skype token that the answer gave no lifetime for
const DEFAULT_SKYPE_LIFETIME: Duration = Duration::from_secs(10 * 60);
const SKYPE_MARGIN: Duration = Duration::from_secs(60);
// a picture waits not the full minute on a page that does not answer (a page with frozen fetches),
// native loads it in stead
const PAGE_IMAGE_WAIT: Duration = Duration::from_secs(6);
/// the upload gets more: a page that works answers the create and put in time
const PAGE_UPLOAD_WAIT: Duration = Duration::from_secs(20);
/// the native fallback, token fetch included (that can wait on the page to)
const NATIVE_UPLOAD_WAIT: Duration = Duration::from_secs(45);

/// The last page upload that failed. Shortly after it the next images go native at once.
static PAGE_UPLOAD_FAILED: Mutex<Option<Instant>> = Mutex::new(None);
const PAGE_FAILED_SKIP: Duration = Duration::from_secs(120);

fn page_failed_recently(now: Instant) -> bool {
    PAGE_UPLOAD_FAILED
        .lock()
        .expect("page upload state")
        .is_some_and(|at| now.saturating_duration_since(at) < PAGE_FAILED_SKIP)
}

/// Skype tokens fetched from here, per browser connection and tenant ("" is the home org).
static SKYPE_TOKENS: LazyLock<Mutex<HashMap<String, (String, Instant)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// The app needs a new sign-in, that can be another user: the old user's tokens go, they
/// live up to a day and would still work.
pub fn forget_skype_tokens() {
    let mut tokens = SKYPE_TOKENS.lock().expect("skype tokens");
    SKYPE_GENERATION.fetch_add(1, Ordering::SeqCst);
    tokens.clear();
}

/// Goes up with every forget: a authz call that started before it belongs to the old sign-in
static SKYPE_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Stores the token of a authz call that started in `started`, only when no forget came in
/// between. Called with the lock held, so a forget can not slip in after the check
fn keep_skype_token(
    tokens: &mut HashMap<String, (String, Instant)>,
    started: u64,
    key: String,
    token: &str,
    until: Instant,
) -> bool {
    if SKYPE_GENERATION.load(Ordering::SeqCst) != started {
        return false;
    }
    tokens.insert(key, (token.to_owned(), until));
    true
}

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
        let uplink = Duration::from_secs(bytes.len() as u64 / SLOW_UPLINK_BYTES_PER_SECOND);
        // the page failed just now (more images in one send): not again 20 s waiting on it
        if page_failed_recently(Instant::now()) {
            log::info!("ams: page upload failed shortly before, image goes native");
            return self
                .upload_native_in_time(&base, conversation_id, bytes, filename, uplink)
                .await;
        }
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
                uplink,
            )
        };
        let in_page = async {
            let mut answer = skype_fetch_answer(upload().await?);
            // The script dropped the refused skype token, so one more attempt runs with a fresh one.
            if answer.status == UNAUTHORIZED {
                answer = skype_fetch_answer(upload().await?);
            }
            Ok::<_, session::Error>(answer)
        };
        let ran = tokio::time::timeout(PAGE_UPLOAD_WAIT + uplink, in_page).await;
        // a page with frozen fetches (hidden, timers stopped) never answered, the message stayed
        // on the clock with no error. Native sends the same two calls
        let page_error = match ran {
            Ok(Ok(answer)) => {
                if answer.status != 0 {
                    ensure_success(&answer)?;
                    return uploaded_image_on(&base, &answer.body);
                }
                answer.body.to_string()
            }
            Ok(Err(error)) => error.to_string(),
            Err(_) => format!(
                "no answer within {} s",
                (PAGE_UPLOAD_WAIT + uplink).as_secs()
            ),
        };
        log::info!("ams: image not uploaded in the page ({page_error}), trying native");
        *PAGE_UPLOAD_FAILED.lock().expect("page upload state") = Some(Instant::now());
        self.upload_native_in_time(&base, conversation_id, bytes, filename, uplink)
            .await
    }

    /// upload_native with a end: the token for native can come from the same frozen page,
    /// a error lets the send show failed in stead of the clock forever
    async fn upload_native_in_time(
        &self,
        base: &str,
        conversation_id: &str,
        bytes: &[u8],
        filename: &str,
        uplink: Duration,
    ) -> Result<AmsImage> {
        // twice the uplink: native sends on half the speed the page assumes
        let wait = NATIVE_UPLOAD_WAIT + uplink * 2;
        match tokio::time::timeout(
            wait,
            self.upload_native(base, conversation_id, bytes, filename),
        )
        .await
        {
            Ok(uploaded) => uploaded,
            Err(_) => Err(Error::UnexpectedAnswer(format!(
                "ams: image not uploaded natively within {} s",
                wait.as_secs()
            ))),
        }
    }

    /// The same create and put as ams_upload.js, sent from here with a skype token.
    async fn upload_native(
        &self,
        base: &str,
        conversation_id: &str,
        bytes: &[u8],
        filename: &str,
    ) -> Result<AmsImage> {
        let create = upload_create_body(conversation_id, filename);
        let mut created = self.native_create(base, &create, false).await?;
        if created.status == 401 {
            created = self.native_create(base, &create, true).await?;
        }
        ensure_success(&created)?;
        let object_id = uploaded_object_id(&created.body)?;
        let encoded = STANDARD.encode(bytes);
        let mut stored = self
            .native_put(base, &object_id, bytes.len(), &encoded, false)
            .await?;
        if stored.status == 401 {
            stored = self
                .native_put(base, &object_id, bytes.len(), &encoded, true)
                .await?;
        }
        ensure_success(&stored)?;
        Ok(AmsImage {
            url: full_size_url_on(base, &object_id),
            object_id,
        })
    }

    async fn native_put(
        &self,
        base: &str,
        object_id: &str,
        len: usize,
        encoded: &str,
        refresh: bool,
    ) -> Result<session::ApiResponse> {
        let token = self.skype_token(refresh).await?;
        let mut headers = skype_headers(&token);
        headers.push(("Content-Type".into(), "application/octet-stream".into()));
        headers.push((
            "Content-Range".into(),
            format!("bytes 0-{}/{}", len.saturating_sub(1), len),
        ));
        let put = Request::anonymous_bytes(
            Method::Put,
            format!("{base}v1/objects/{object_id}/content/imgpsh"),
            headers,
            encoded.to_owned(),
        );
        self.native_send(put).await
    }

    async fn native_create(
        &self,
        base: &str,
        body: &Value,
        refresh: bool,
    ) -> Result<session::ApiResponse> {
        let token = self.skype_token(refresh).await?;
        let mut headers = skype_headers(&token);
        headers.push(("Accept".into(), "application/json".into()));
        let mut request =
            Request::with_body(Method::Post, format!("{base}v1/objects/"), body.clone());
        request.anonymous = true;
        request.headers = headers;
        self.native_send(request).await
    }

    async fn native_send(&self, request: Request) -> Result<session::ApiResponse> {
        let scope = Scope::new(CSA_RESOURCE, CSA_SCOPE);
        let mut answers = self.session.batch(&[request], &scope).await?;
        if answers.is_empty() {
            return Err(Error::UnexpectedAnswer("ams: no answer".into()));
        }
        Ok(answers.remove(0))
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
        // status 0 or no answer: the page could not fetch. A hidden page in a
        // background browser can have its timers and fetches frozen, native does work
        let page_failed = AtomicBool::new(false);
        let loaded = fetch_image_view(url.as_str(), || async {
            let ran = tokio::time::timeout(
                PAGE_IMAGE_WAIT,
                self.session
                    .run_with_token(App::Teams, &scope, DOWNLOAD_BODY, &args, false),
            )
            .await;
            let answer = match ran {
                Ok(Ok(answer)) => skype_fetch_answer(answer),
                Ok(Err(error)) => {
                    page_failed.store(true, Ordering::Relaxed);
                    return Err(error.into());
                }
                Err(_) => {
                    page_failed.store(true, Ordering::Relaxed);
                    return Err(Error::UnexpectedAnswer(format!(
                        "no answer within {} s",
                        PAGE_IMAGE_WAIT.as_secs()
                    )));
                }
            };
            if answer.status == 0 {
                page_failed.store(true, Ordering::Relaxed);
                return Err(Error::UnexpectedAnswer(answer.body.to_string()));
            }
            Ok(answer)
        })
        .await;
        match loaded {
            Err(error) if page_failed.load(Ordering::Relaxed) => {
                log::info!("ams: image not loaded in the page ({error}), trying native");
                self.download_native(url.as_str()).await
            }
            other => other,
        }
    }

    async fn download_native(&self, url: &str) -> Result<LinkImage> {
        // the same waits as the page path: a inline view of a new message can be not there yet
        fetch_image_view(url, || self.native_get_signed_in(url)).await
    }

    async fn native_get_signed_in(&self, url: &str) -> Result<session::ApiResponse> {
        let answer = self.native_get(url, false).await?;
        if answer.status == 401 {
            return self.native_get(url, true).await;
        }
        Ok(answer)
    }

    async fn native_get(&self, url: &str, refresh: bool) -> Result<session::ApiResponse> {
        let token = self.skype_token(refresh).await?;
        let request = Request::anonymous_binary_get(url, skype_headers(&token));
        self.native_send(request).await
    }

    /// A skype token from authsvc, the same call skype_token.js makes in the page.
    async fn skype_token(&self, refresh: bool) -> Result<String> {
        // per browser connection to: after a sign out or other account the old user's
        // token must not be used (a skype token lives up to a day)
        let key = skype_token_key(
            self.session.browser_id(),
            self.session.tenant().unwrap_or_default(),
        );
        if !refresh
            && let Some((token, until)) = SKYPE_TOKENS.lock().expect("skype tokens").get(&key)
            && Instant::now() + SKYPE_MARGIN < *until
        {
            return Ok(token.clone());
        }
        // only on a cloud discovery found: a guess would send a bearer of a goverment cloud to
        // the commercial host
        let authz = crate::endpoints::discovered_authz_url(&self.session)
            .await
            .ok_or_else(|| {
                Error::UnexpectedAnswer("ams: cloud of the tenant unknown, no skype token".into())
            })?;
        let scope = Scope::new(SPACES, AUTHZ_SCOPE);
        // a forget can come from a other org (a guest that needs a sign-in), so one more try
        // with the actual login before the upload fails
        for _ in 0..2 {
            let started = SKYPE_GENERATION.load(Ordering::SeqCst);
            // a held bearer can be still of the login before the forget, the page gives the actual
            // one. Once per skype token, so not often
            self.session.forget_token(&scope);
            let answer = self
                .session
                .request(Method::Post, &authz, &scope, None)
                .await?;
            let (token, lifetime) = skype_token_of(&answer.body)?;
            let now = Instant::now();
            let mut tokens = SKYPE_TOKENS.lock().expect("skype tokens");
            // tokens of old connections go when they ran out, the map does not grow
            tokens.retain(|_, (_, until)| *until > now);
            // a sign-in ended while authz ran: that token can be of the old user
            if keep_skype_token(&mut tokens, started, key.clone(), &token, now + lifetime) {
                return Ok(token);
            }
        }
        Err(Error::UnexpectedAnswer(
            "ams: sign-in changed while the skype token was asked".into(),
        ))
    }
}

fn skype_token_key(browser: usize, tenant: &str) -> String {
    format!("{browser}|{tenant}")
}

/// The object ams_upload.js creates: an inline image readable by the chat's members.
fn upload_create_body(conversation_id: &str, filename: &str) -> Value {
    json!({
        "type": "pish/image",
        "permissions": { conversation_id: ["read"] },
        "sharingMode": "Inline",
        "filename": filename,
    })
}

fn skype_headers(token: &str) -> Vec<(String, String)> {
    vec![
        ("Authorization".into(), format!("skype_token {token}")),
        ("x-ms-client-version".into(), CLIENT_VERSION.into()),
    ]
}

fn skype_token_of(body: &Value) -> Result<(String, Duration)> {
    let tokens = body.get("tokens");
    let token = tokens
        .and_then(|t| t.get("skypeToken"))
        .and_then(Value::as_str)
        .filter(|t| !t.is_empty())
        .ok_or_else(|| Error::UnexpectedAnswer("authz has no skype token".into()))?;
    let lifetime = tokens
        .and_then(|t| t.get("expiresIn"))
        .and_then(Value::as_u64)
        .filter(|seconds| *seconds > 0)
        .map_or(DEFAULT_SKYPE_LIFETIME, Duration::from_secs);
    Ok((token.to_owned(), lifetime))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_skype_token_asked_before_a_forget_is_not_kept() {
        let mut tokens = HashMap::new();
        let until = Instant::now() + Duration::from_secs(60);
        let started = SKYPE_GENERATION.load(Ordering::SeqCst);
        forget_skype_tokens();
        assert!(!keep_skype_token(
            &mut tokens,
            started,
            "1|t".into(),
            "old",
            until
        ));
        assert!(tokens.is_empty());
        let now = SKYPE_GENERATION.load(Ordering::SeqCst);
        assert!(keep_skype_token(
            &mut tokens,
            now,
            "1|t".into(),
            "new",
            until
        ));
        assert_eq!(tokens["1|t"].0, "new");
    }

    #[test]
    fn the_skype_token_and_its_lifetime_come_from_authz() {
        let (token, lifetime) =
            skype_token_of(&json!({"tokens": {"skypeToken": "abc", "expiresIn": 86399}})).unwrap();
        assert_eq!(token, "abc");
        assert_eq!(lifetime, Duration::from_secs(86399));
        let (_, lifetime) = skype_token_of(&json!({"tokens": {"skypeToken": "abc"}})).unwrap();
        assert_eq!(lifetime, DEFAULT_SKYPE_LIFETIME);
        assert!(skype_token_of(&json!({"tokens": {"skypeToken": ""}})).is_err());
        assert!(skype_token_of(&json!({})).is_err());
    }

    #[test]
    fn a_skype_token_is_kept_per_browser_and_tenant() {
        assert_ne!(skype_token_key(1, ""), skype_token_key(2, ""));
        assert_ne!(skype_token_key(1, ""), skype_token_key(1, "guest-tenant"));
        assert_eq!(skype_token_key(7, "t"), skype_token_key(7, "t"));
    }

    #[test]
    fn the_native_upload_creates_the_same_object_as_the_page() {
        let body = upload_create_body("19:chat@thread.v2", "shot.png");
        assert_eq!(body["type"], "pish/image");
        assert_eq!(body["permissions"]["19:chat@thread.v2"], json!(["read"]));
        assert_eq!(body["sharingMode"], "Inline");
        assert_eq!(body["filename"], "shot.png");
        let script = include_str!("../assets/ams_upload.js");
        for field in [
            "'pish/image'",
            "sharingMode: 'Inline'",
            "permissions: {[args.conversationId]: ['read']}",
        ] {
            assert!(script.contains(field), "page upload changed: {field}");
        }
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
