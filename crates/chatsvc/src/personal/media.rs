//! Personal Teams Free AMS image upload and AMS / link-proxy image download (page-fetch with
//! `skype_token`).

use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use session::{App, Session};

use super::cookie_fetch::PERSONAL_COOKIE_FETCH;
use super::presence::mri_for_user_id;
use super::protocol::{PersonalOperation, PersonalProtocol};
use crate::ams::{
    AmsImage, Aside, CLIP_UPLOAD, ClipUpload, IMAGE_UPLOAD, UploadKind, VOICE_UPLOAD,
    aside_arguments, create_body, parts, upload_allowance, uploaded_object_id,
};
use crate::error::{Error, Result};
use crate::links::{
    LinkImage, fetch_image_view, hosted_content_image_url, is_ams_object_url, is_link_image_url,
    trusted_ams_image_url,
};
use crate::messages::ensure_success;
use crate::pins::transport::skype_fetch_answer;

const PROFILE_PICTURE_BASE: &str = "https://teams.live.com/api/mt/beta/users/";
/// Extra allowance for personal file downloads over the default page-script timeout.
const FILE_DOWNLOAD_ALLOWANCE: Duration = Duration::from_secs(120);
/// Upper bound for page-fetched binary attachments buffered over CDP.
const FILE_DOWNLOAD_MAX_BYTES: usize = 50 * 1024 * 1024;

fn is_safe_ams_segment(segment: &str) -> bool {
    if segment.is_empty() || matches!(segment, "." | "..") {
        return false;
    }
    let lower = segment.to_ascii_lowercase();
    !lower.contains("%2f") && !lower.contains("%5c") && !lower.contains("%2e")
}

/// Resolves a personal file attachment URL to a canonical, trusted AMS object URL that accepts
/// `Authorization: skype_token …` in the personal tab. A bare `/v1/objects/{id}` URL is
/// normalized to its `/views/original` view; otherwise only `/v1/objects/{id}/{views,content}/{name}`
/// paths are accepted.
pub fn personal_file_url(url: &str) -> Option<String> {
    if !is_ams_object_url(url) {
        return None;
    }
    let raw_lower = url.to_ascii_lowercase();
    if raw_lower.contains("%2e") || raw_lower.contains("%2f") || raw_lower.contains("%5c") {
        return None;
    }
    let mut parsed = url::Url::parse(url).ok()?;
    let rest = parsed.path().strip_prefix("/v1/objects/")?;
    let segments: Vec<&str> = rest.split('/').collect();
    match segments.as_slice() {
        [id] | [id, ""] if is_safe_ams_segment(id) => {
            parsed.set_path(&format!("/v1/objects/{id}/views/original"));
            Some(parsed.into())
        }
        [id, "views" | "content", name] if is_safe_ams_segment(id) && is_safe_ams_segment(name) => {
            Some(parsed.into())
        }
        _ => None,
    }
}

/// Resolves an inline or group-picture URL to a canonical, trusted AMS/link-proxy URL that accepts
/// `Authorization: skype_token …` in the personal tab.
pub fn personal_image_url(url: &str) -> Option<String> {
    let decoded = hosted_content_image_url(url);
    let candidate = decoded.as_deref().unwrap_or(url);
    if !is_ams_object_url(candidate) && !is_link_image_url(candidate) {
        return None;
    }
    url::Url::parse(candidate).ok().map(String::from)
}

const MRI_SEGMENT: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

fn user_url(mri: &str) -> String {
    let encoded = percent_encoding::utf8_percent_encode(mri, MRI_SEGMENT);
    format!("{PROFILE_PICTURE_BASE}{encoded}")
}

/// Builds the personal middle-tier profile picture URL for an MRI (`8:live:…` or legacy `8:…`).
/// `image_uri` comes from the person's profile; without it the service answers 404 for most
/// people, also when they have a picture.
pub fn personal_avatar_url(mri: &str, image_uri: Option<&str>) -> String {
    let picture = format!("{}/profilepicturev2?size=HR64x64", user_url(mri));
    match image_uri {
        Some(uri) => {
            let uri = percent_encoding::utf8_percent_encode(uri, MRI_SEGMENT);
            format!("{picture}&imageUri={uri}")
        }
        None => format!("{picture}&fetchSkypeAvatar=true"),
    }
}

/// Downloads a personal user's profile picture via cookie-authenticated `profilepicturev2`.
/// For bare user ids (without an MRI prefix), tries `8:live:{id}` first and falls back to
/// legacy Skype `8:{id}`: only the right one has a profile with a picture address.
pub async fn download_avatar(session: &Session, user_id: &str) -> Result<LinkImage> {
    let primary = mri_for_user_id(user_id);
    let legacy = (!user_id.contains(':'))
        .then(|| format!("8:{user_id}"))
        .filter(|legacy| *legacy != primary);
    let mut first_refusal = None;
    let mut profile_error = None;
    for mri in std::iter::once(primary).chain(legacy) {
        // Without the profile the picture may still load. If it does not, the profile's error is
        // returned: a passing failure must not be saved as "no picture".
        let image_uri = match profile_image_uri(session, &mri).await {
            Ok(image_uri) => image_uri,
            Err(error) => {
                profile_error.get_or_insert(error);
                None
            }
        };
        match download_avatar_mri(session, &mri, image_uri.as_deref()).await {
            Ok(image) if !image.bytes.is_empty() => return Ok(image),
            Ok(image) => {
                first_refusal.get_or_insert(Ok(image));
            }
            Err(
                error @ Error::Session(session::Error::Api {
                    status: 400 | 404, ..
                }),
            ) => {
                first_refusal.get_or_insert(Err(error));
            }
            Err(error) => return Err(error),
        }
    }
    match profile_error {
        Some(error) => Err(error),
        None => first_refusal.expect("at least one address was tried"),
    }
}

/// Fetches a personal user's display name from the middle-tier user profile endpoint.
/// For bare user ids (without an MRI prefix), tries `8:live:{id}` first and falls back to
/// legacy Skype `8:{id}`. Returns `Ok(None)` only when no profile or display name exists;
/// transient errors propagate so callers can retry later.
pub async fn fetch_display_name(session: &Session, user_id: &str) -> Result<Option<String>> {
    let primary = mri_for_user_id(user_id);
    let legacy = (!user_id.contains(':'))
        .then(|| format!("8:{user_id}"))
        .filter(|legacy| *legacy != primary);
    let mut profile_error = None;
    for mri in std::iter::once(primary).chain(legacy) {
        match profile_body(session, &mri).await {
            Ok(Some(body)) => {
                if let Some(name) = display_name_of(&body)
                    .filter(|name| !name.eq_ignore_ascii_case("Unknown User") && name != "?")
                {
                    return Ok(Some(name));
                }
            }
            Ok(None) => {}
            Err(error) => {
                profile_error.get_or_insert(error);
            }
        }
    }
    match profile_error {
        Some(error) => Err(error),
        None => Ok(None),
    }
}

/// The picture address in the person's profile. `None` without a profile or picture.
async fn profile_image_uri(session: &Session, mri: &str) -> Result<Option<String>> {
    Ok(profile_body(session, mri)
        .await?
        .as_ref()
        .and_then(image_uri_of))
}

async fn profile_body(session: &Session, mri: &str) -> Result<Option<Value>> {
    let args = json!({
        "url": format!("{}/", user_url(mri)),
        "method": "GET",
        "headers": {},
    });
    let answer = session
        .run_page_script(App::Personal, &PERSONAL_COOKIE_FETCH, &args, false)
        .await?;
    let answer = skype_fetch_answer(answer);
    if matches!(answer.status, 400 | 404) {
        return Ok(None);
    }
    ensure_success(&answer)?;
    Ok(Some(answer.body))
}

fn image_uri_of(body: &Value) -> Option<String> {
    body.pointer("/value/imageUri")
        .and_then(Value::as_str)
        .filter(|uri| !uri.is_empty())
        .map(str::to_owned)
}

fn display_name_of(body: &Value) -> Option<String> {
    [
        "/value/displayName",
        "/value/profile/displayName",
        "/displayName",
    ]
    .iter()
    .find_map(|pointer| {
        body.pointer(pointer)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            .map(str::to_owned)
    })
}

async fn download_avatar_mri(
    session: &Session,
    mri: &str,
    image_uri: Option<&str>,
) -> Result<LinkImage> {
    let target = personal_avatar_url(mri, image_uri);
    let args = json!({
        "url": target,
        "method": "GET",
        "headers": {},
        "binary": true,
        "authMode": "cookie",
    });
    fetch_image_view(&target, || async {
        let answer = session
            .run_page_script(App::Personal, &PERSONAL_COOKIE_FETCH, &args, false)
            .await?;
        Ok(skype_fetch_answer(answer))
    })
    .await
}

/// Upper bound for page-fetched image previews buffered over CDP (matches `MAX_PERSONAL_IMAGE_BYTES`).
const IMAGE_DOWNLOAD_MAX_BYTES: usize = 20 * 1024 * 1024;

/// Downloads an AMS, link-proxy, or personal OneDrive (`download.aspx`) image inside the
/// personal tab using the page's token (never returned to Rust).
pub async fn download_image(session: &Session, url: &str) -> Result<LinkImage> {
    if let Some(target) = personal_image_url(url) {
        let args = json!({
            "url": target,
            "method": "GET",
            "headers": {},
            "binary": true,
            "authMode": "skype_token",
        });
        return fetch_image_view(&target, || async {
            let answer = session
                .run_page_script(App::Personal, &PERSONAL_COOKIE_FETCH, &args, false)
                .await?;
            Ok(skype_fetch_answer(answer))
        })
        .await;
    }
    if let Some(target) = personal_content_download_url(url) {
        let args = json!({
            "url": target,
            "method": "POST",
            "headers": {},
            "binary": true,
            "authMode": "personal_content",
            "maxBytes": IMAGE_DOWNLOAD_MAX_BYTES,
            "timeoutMs": FILE_DOWNLOAD_ALLOWANCE.as_millis().saturating_sub(5_000),
        });
        return fetch_image_view(&target, || async {
            let answer = session
                .with_independent_page_queue()
                .run_page_script_allowing(
                    App::Personal,
                    &PERSONAL_COOKIE_FETCH,
                    &args,
                    FILE_DOWNLOAD_ALLOWANCE,
                    false,
                )
                .await?;
            Ok(skype_fetch_answer(answer))
        })
        .await;
    }
    Err(Error::UnexpectedAnswer(
        "not a personal AMS, link, or OneDrive image url".into(),
    ))
}

/// Resolves a personal OneDrive (`my.microsoftpersonalcontent.com`) URL to a canonical,
/// trusted `download.aspx` URL that accepts a `my.microsoftpersonalcontent.com` bearer in the
/// form body (`access_token=…`). Accepts either a direct `download.aspx?UniqueId=…` URL or
/// a file URL carrying `#itemid=<id>` in the fragment (kept on `open_url` so "Open in browser"
/// opens the file page rather than a tokenless `download.aspx`).
pub fn personal_content_download_url(url: &str) -> Option<String> {
    let raw_lower = url.to_ascii_lowercase();
    if raw_lower.contains("%2e") || raw_lower.contains("%2f") || raw_lower.contains("%5c") {
        return None;
    }
    let mut parsed = url::Url::parse(url).ok()?;
    if parsed.scheme() != "https" || parsed.port().is_some() {
        return None;
    }
    if !parsed
        .host_str()
        .is_some_and(|host| host.eq_ignore_ascii_case("my.microsoftpersonalcontent.com"))
    {
        return None;
    }
    let rest = parsed.path().strip_prefix("/personal/")?;
    let segments: Vec<&str> = rest.split('/').collect();
    if let [drive_id, "_layouts", "15", "download.aspx"] = segments.as_slice() {
        if !is_safe_ams_segment(drive_id) {
            return None;
        }
        let has_unique_id = parsed
            .query_pairs()
            .any(|(key, value)| key.eq_ignore_ascii_case("UniqueId") && !value.trim().is_empty());
        if !has_unique_id {
            return None;
        }
        parsed.set_fragment(None);
        return Some(parsed.into());
    }
    let drive_id = *segments.first()?;
    if !is_safe_ams_segment(drive_id) {
        return None;
    }
    let item_id = parsed.fragment().and_then(|fragment| {
        fragment.split('&').find_map(|pair| {
            let (key, value) = pair.split_once('=')?;
            (key == "itemid" && !value.trim().is_empty()).then_some(value.trim().to_owned())
        })
    })?;
    if item_id.contains(['/', '\\', '?', '#']) {
        return None;
    }
    parsed.set_path(&format!("/personal/{drive_id}/_layouts/15/download.aspx"));
    parsed.set_fragment(None);
    parsed
        .query_pairs_mut()
        .clear()
        .append_pair("UniqueId", &unique_id(&item_id))
        .append_pair("Translate", "false")
        .append_pair("ApiVersion", "2.0");
    Some(parsed.into())
}

/// `download.aspx` wants a GUID. Some files carry a OneDrive item id instead,
/// `<drive id>!s<GUID without dashes>`.
pub(super) fn unique_id(item_id: &str) -> String {
    let guid = item_id.rsplit_once("!s").map(|(_, guid)| guid);
    match guid.filter(|guid| guid.len() == 32 && guid.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        Some(guid) => format!(
            "{}-{}-{}-{}-{}",
            &guid[..8],
            &guid[8..12],
            &guid[12..16],
            &guid[16..20],
            &guid[20..]
        ),
        None => item_id.to_owned(),
    }
}

/// Downloads a personal AMS or OneDrive (`my.microsoftpersonalcontent.com`) file attachment inside
/// the personal tab using the page's token (never returned to Rust). Runs on an independent page
/// queue so a large download does not hold up sync.
pub async fn download_file(session: &Session, url: &str) -> Result<Vec<u8>> {
    let args = if let Some(target) = personal_file_url(url) {
        json!({
            "url": target,
            "method": "GET",
            "headers": {},
            "binary": true,
            "authMode": "skype_token",
            "maxBytes": FILE_DOWNLOAD_MAX_BYTES,
            "timeoutMs": FILE_DOWNLOAD_ALLOWANCE.as_millis().saturating_sub(5_000),
        })
    } else if let Some(target) = personal_content_download_url(url) {
        json!({
            "url": target,
            "method": "POST",
            "headers": {},
            "binary": true,
            "authMode": "personal_content",
            "maxBytes": FILE_DOWNLOAD_MAX_BYTES,
            "timeoutMs": FILE_DOWNLOAD_ALLOWANCE.as_millis().saturating_sub(5_000),
        })
    } else {
        return Err(Error::UnexpectedAnswer(
            "personal account file download is only supported for Teams/AMS or OneDrive download.aspx file links".into(),
        ));
    };
    let answer = session
        .with_independent_page_queue()
        .run_page_script_allowing(
            App::Personal,
            &PERSONAL_COOKIE_FETCH,
            &args,
            FILE_DOWNLOAD_ALLOWANCE,
            false,
        )
        .await?;
    let answer = skype_fetch_answer(answer);
    ensure_success(&answer)?;
    decode_file_bytes(&answer.body)
}

fn decode_file_bytes(body: &Value) -> Result<Vec<u8>> {
    let encoded = body
        .get("base64")
        .and_then(Value::as_str)
        .ok_or_else(|| Error::UnexpectedAnswer("missing file payload".into()))?;
    STANDARD
        .decode(encoded.as_bytes())
        .map_err(|error| Error::UnexpectedAnswer(error.to_string()))
}

/// Uploads an inline image that the members of `conversation_id` can read.
pub async fn upload_image(
    session: &Session,
    conversation_id: &str,
    bytes: &[u8],
    filename: &str,
) -> Result<AmsImage> {
    upload(
        session,
        IMAGE_UPLOAD,
        conversation_id,
        bytes,
        Some(filename),
        &[],
    )
    .await
}

/// The recording of a voice message, for the members of `conversation_id`.
pub async fn upload_voice(
    session: &Session,
    conversation_id: &str,
    bytes: &[u8],
    filename: &str,
) -> Result<AmsImage> {
    upload(
        session,
        VOICE_UPLOAD,
        conversation_id,
        bytes,
        Some(filename),
        &[],
    )
    .await
}

/// A recorded video clip, for the members of `conversation_id`. Answers its `video` view.
pub async fn upload_clip(
    session: &Session,
    conversation_id: &str,
    clip: &ClipUpload,
) -> Result<AmsImage> {
    let asides = clip.asides();
    upload(
        session,
        CLIP_UPLOAD,
        conversation_id,
        &clip.video,
        None,
        &asides,
    )
    .await
}

/// The page script takes the AMS host from the account's authz answer and keeps the SkypeToken in
/// the page.
async fn upload(
    session: &Session,
    kind: UploadKind,
    conversation_id: &str,
    bytes: &[u8],
    filename: Option<&str>,
    asides: &[Aside<'_>],
) -> Result<AmsImage> {
    PersonalProtocol::new().ensure_researched(PersonalOperation::UploadChatMedia)?;
    let args = json!({
        "upload": {
            "create": create_body(kind, conversation_id, filename),
            "content": kind.content,
            "asides": aside_arguments(asides),
            "parts": parts(kind.content, bytes.len()),
            "base64": STANDARD.encode(bytes),
        },
        // A little less than the caller below waits, so the page's own answer arrives.
        "timeoutMs": (Duration::from_secs(55) + upload_allowance(bytes)).as_millis() as u64,
    });
    // A large upload can take minutes; on the shared queue it would hold up sync.
    let answer = session
        .with_independent_page_queue()
        .run_page_script_allowing(
            App::Personal,
            &PERSONAL_COOKIE_FETCH,
            &args,
            upload_allowance(bytes),
            true,
        )
        .await?;
    let answer = skype_fetch_answer(answer);
    ensure_success(&answer)?;
    uploaded(kind, &answer.body)
}

/// Personal messages point at a view on the account's own AMS host.
fn uploaded(kind: UploadKind, body: &Value) -> Result<AmsImage> {
    let object_id = uploaded_object_id(body)?;
    let base = body.get("base").and_then(Value::as_str).unwrap_or_default();
    let view = if kind == IMAGE_UPLOAD {
        "imgo"
    } else {
        kind.view
    };
    let url = format!("{base}/v1/objects/{object_id}/views/{view}");
    let url = trusted_ams_image_url(&url)
        .ok_or_else(|| Error::UnexpectedAnswer("ams upload has no trusted host".into()))?;
    Ok(AmsImage {
        object_id,
        url: url.into(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_name_of_checks_pointers_and_trims() {
        assert_eq!(
            display_name_of(&json!({ "value": { "displayName": "  Peer One  " } })).as_deref(),
            Some("Peer One")
        );
        assert_eq!(
            display_name_of(&json!({ "value": { "profile": { "displayName": "Peer Two" } } }))
                .as_deref(),
            Some("Peer Two")
        );
        assert_eq!(
            display_name_of(&json!({ "displayName": "Peer Three" })).as_deref(),
            Some("Peer Three")
        );
        assert_eq!(
            display_name_of(&json!({ "value": { "displayName": "   " } })),
            None
        );
        assert_eq!(display_name_of(&json!({})), None);
    }

    #[test]
    fn the_profile_names_the_picture_to_load() {
        let body =
            json!({"value": {"imageUri": "https://pictures.example/cid:1/$value?hashKey=''"}});
        let uri = image_uri_of(&body).unwrap();
        assert_eq!(
            personal_avatar_url("8:live:example", Some(&uri)),
            "https://teams.live.com/api/mt/beta/users/8%3Alive%3Aexample/profilepicturev2?size=HR64x64&imageUri=https%3A%2F%2Fpictures.example%2Fcid%3A1%2F%24value%3FhashKey%3D%27%27"
        );
        assert_eq!(image_uri_of(&json!({"value": {"imageUri": ""}})), None);
        assert_eq!(image_uri_of(&json!({"value": null})), None);
    }

    #[test]
    fn an_uploaded_image_points_at_the_accounts_own_ams_host() {
        let image = uploaded(
            IMAGE_UPLOAD,
            &json!({
                "id": "0-weu-d1-abc",
                "base": "https://us-api.asm.skype.com",
            }),
        )
        .unwrap();
        assert_eq!(image.object_id, "0-weu-d1-abc");
        assert_eq!(
            image.url,
            "https://us-api.asm.skype.com/v1/objects/0-weu-d1-abc/views/imgo"
        );
        assert_eq!(
            personal_image_url(&image.url).as_deref(),
            Some(image.url.as_str())
        );
    }

    #[test]
    fn an_uploaded_image_needs_a_trusted_host_and_a_plain_id() {
        for body in [
            json!({"id": "0-a"}),
            json!({"id": "0-a", "base": "https://evil.example"}),
            json!({"id": "0-a", "base": "http://us-api.asm.skype.com"}),
            json!({"id": "../x", "base": "https://us-api.asm.skype.com"}),
        ] {
            assert!(uploaded(IMAGE_UPLOAD, &body).is_err(), "{body}");
        }
    }

    #[test]
    fn the_upload_stays_readable_by_the_conversation_only() {
        assert!(PERSONAL_COOKIE_FETCH.contains("body: JSON.stringify(args.upload.create)"));
        let body = create_body(IMAGE_UPLOAD, "19:chat@thread.v2", Some("image.png"));
        assert_eq!(body["permissions"], json!({"19:chat@thread.v2": ["read"]}));
        assert_eq!(body["filename"], "image.png");
        assert!(PERSONAL_COOKIE_FETCH.contains(r#"endsWith(".asm.skype.com")"#));
    }

    #[test]
    fn personal_image_url_accepts_ams_and_rejects_untrusted_hosts() {
        let ams = "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-abc/views/imgo";
        assert_eq!(personal_image_url(ams).as_deref(), Some(ams));
        let asyncgw = "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/0-weu-d1-abc/views/avatar_fullsize";
        assert_eq!(personal_image_url(asyncgw).as_deref(), Some(asyncgw));
        assert_eq!(
            personal_image_url("https://evil.example/v1/objects/x/views/imgo"),
            None
        );
        assert_eq!(
            personal_image_url("http://eu-api.asm.skype.com/v1/objects/x/views/imgo"),
            None
        );
    }

    #[test]
    fn personal_avatar_url_encodes_mri() {
        assert_eq!(
            personal_avatar_url("8:live:example", None),
            "https://teams.live.com/api/mt/beta/users/8%3Alive%3Aexample/profilepicturev2?size=HR64x64&fetchSkypeAvatar=true"
        );
        assert_eq!(
            personal_avatar_url("8:legacy_handle", None),
            "https://teams.live.com/api/mt/beta/users/8%3Alegacy_handle/profilepicturev2?size=HR64x64&fetchSkypeAvatar=true"
        );
    }

    #[test]
    fn personal_file_url_normalizes_bare_ams_objects_and_rejects_untrusted_links() {
        let view = "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-abc/views/original";
        assert_eq!(personal_file_url(view).as_deref(), Some(view));
        let content = "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-abc/content/original";
        assert_eq!(personal_file_url(content).as_deref(), Some(content));
        let asyncgw =
            "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/0-weu-d1-abc/views/original";
        assert_eq!(personal_file_url(asyncgw).as_deref(), Some(asyncgw));
        assert_eq!(
            personal_file_url("https://eu-api.asm.skype.com/v1/objects/0-weu-d1-abc").as_deref(),
            Some(view)
        );
        assert_eq!(
            personal_file_url("https://eu-api.asm.skype.com/v1/objects/0-weu-d1-abc/").as_deref(),
            Some(view)
        );
        for rejected in [
            "https://eu-api.asm.skype.com/v1/objects/",
            "http://eu-api.asm.skype.com/v1/objects/0-weu-d1-abc/views/original",
            "https://evil.example/v1/objects/0-weu-d1-abc/views/original",
            "https://1drv.ms/b/s!example",
            "https://contoso.sharepoint.com/sites/demo/plan.pdf",
        ] {
            assert_eq!(personal_file_url(rejected), None, "{rejected}");
        }
    }

    #[test]
    fn decode_file_bytes_requires_base64_and_allows_empty_files() {
        assert_eq!(
            decode_file_bytes(&json!({"base64": "aGVsbG8=", "contentType": "text/plain"})).unwrap(),
            b"hello"
        );
        assert_eq!(decode_file_bytes(&json!({"base64": ""})).unwrap(), b"");
        assert!(decode_file_bytes(&json!({})).is_err());
        assert!(decode_file_bytes(&json!({"base64": "not valid base64!!!"})).is_err());
    }

    #[tokio::test]
    async fn download_file_fetches_binary_through_personal_tab() {
        use std::sync::{Arc, Mutex};

        use session::{BoxFuture, Diagnosis, OpenedTab, SessionConfig, TabChannel, Transport};

        struct PersonalTab {
            seen_expression: Arc<Mutex<Option<String>>>,
            reply: Value,
        }

        impl Transport for PersonalTab {
            fn check(&self) -> BoxFuture<'_, session::Result<()>> {
                Box::pin(async { Ok(()) })
            }

            fn open(
                &self,
                app: App,
                events: bool,
            ) -> BoxFuture<'_, session::Result<Option<OpenedTab>>> {
                assert_eq!(app, App::Personal);
                let mut tab = TabChannel::new(events);
                let seen = self.seen_expression.clone();
                let reply = self.reply.clone();
                Box::pin(async move {
                    tokio::spawn(async move {
                        while let Some(call) = tab.commands.recv().await {
                            *seen.lock().unwrap() =
                                call.params["expression"].as_str().map(str::to_owned);
                            call.respond(Ok(json!({"result": {"value": reply}})));
                        }
                    });
                    Ok(Some((tab.control, tab.events)))
                })
            }

            fn wake(&self, _: App) -> BoxFuture<'_, session::Result<()>> {
                Box::pin(async { Ok(()) })
            }

            fn diagnose(&self, _: &'static [App]) -> BoxFuture<'_, session::Result<Diagnosis>> {
                Box::pin(async { Ok(Diagnosis::default()) })
            }
        }

        let seen = Arc::new(Mutex::new(None));
        let session = Session::with_transport(
            Arc::new(PersonalTab {
                seen_expression: seen.clone(),
                reply: json!({
                    "status": 200,
                    "body": {
                        "base64": STANDARD.encode(b"pdf-bytes"),
                        "contentType": "application/pdf",
                    }
                }),
            }),
            SessionConfig::for_personal(),
        )
        .await
        .unwrap();

        let bytes = download_file(
            &session,
            "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-abc",
        )
        .await
        .unwrap();
        assert_eq!(bytes, b"pdf-bytes");
        let expression = seen.lock().unwrap().clone().unwrap();
        assert!(expression.contains("/v1/objects/0-weu-d1-abc/views/original"));
        assert!(expression.contains(r#""authMode":"skype_token""#));
        assert!(expression.contains(r#""binary":true"#));
        assert!(expression.contains(&format!(r#""maxBytes":{FILE_DOWNLOAD_MAX_BYTES}"#)));

        let unsupported = download_file(&session, "https://1drv.ms/b/s!example")
            .await
            .unwrap_err();
        assert!(unsupported.to_string().contains("personal account"));
    }

    #[test]
    fn personal_file_url_rejects_malformed_and_non_media_subpaths() {
        for rejected in [
            "https://eu-api.asm.skype.com/v1/objects//views/original",
            "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-abc/views/",
            "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-abc/permissions",
            "https://eu-api.asm.skype.com/v1/objects/%2e%2e/views/original",
            "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-abc/views/original/extra",
            "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-abc/views/%2e%2e",
        ] {
            assert_eq!(personal_file_url(rejected), None, "{rejected}");
        }
        assert!(PERSONAL_COOKIE_FETCH.contains("args.maxBytes"));
    }

    #[tokio::test]
    async fn download_file_propagates_non_2xx_http_status() {
        use std::sync::Arc;

        use session::{BoxFuture, Diagnosis, OpenedTab, SessionConfig, TabChannel, Transport};

        struct FailingTab;

        impl Transport for FailingTab {
            fn check(&self) -> BoxFuture<'_, session::Result<()>> {
                Box::pin(async { Ok(()) })
            }

            fn open(
                &self,
                app: App,
                events: bool,
            ) -> BoxFuture<'_, session::Result<Option<OpenedTab>>> {
                assert_eq!(app, App::Personal);
                let mut tab = TabChannel::new(events);
                Box::pin(async move {
                    tokio::spawn(async move {
                        while let Some(call) = tab.commands.recv().await {
                            call.respond(Ok(json!({
                                "result": {
                                    "value": {
                                        "status": 404,
                                        "body": "not found",
                                    }
                                }
                            })));
                        }
                    });
                    Ok(Some((tab.control, tab.events)))
                })
            }

            fn wake(&self, _: App) -> BoxFuture<'_, session::Result<()>> {
                Box::pin(async { Ok(()) })
            }

            fn diagnose(&self, _: &'static [App]) -> BoxFuture<'_, session::Result<Diagnosis>> {
                Box::pin(async { Ok(Diagnosis::default()) })
            }
        }

        let session = Session::with_transport(Arc::new(FailingTab), SessionConfig::for_personal())
            .await
            .unwrap();
        let error = download_file(
            &session,
            "https://eu-api.asm.skype.com/v1/objects/0-weu-d1-abc/views/original",
        )
        .await
        .unwrap_err();
        assert!(matches!(
            error,
            Error::Session(session::Error::Api { status: 404, .. })
        ));
    }

    #[test]
    fn personal_content_download_url_accepts_only_trusted_download_aspx() {
        let valid = "https://my.microsoftpersonalcontent.com/personal/0123456789abcdef/_layouts/15/download.aspx?UniqueId=11111111-2222-3333-4444-555555555555&Translate=false&ApiVersion=2.0";
        assert_eq!(personal_content_download_url(valid).as_deref(), Some(valid));
        let with_fragment = "https://my.microsoftpersonalcontent.com/personal/0123456789abcdef/Documents/Microsoft%20Teams%20Chat%20Files/notes.txt#itemid=11111111-2222-3333-4444-555555555555";
        assert_eq!(
            personal_content_download_url(with_fragment).as_deref(),
            Some(valid)
        );
        let with_item_id = "https://my.microsoftpersonalcontent.com/personal/0123456789abcdef/Documents/notes.txt#itemid=0123456789ABCDEF!s11111111222233334444555555555555";
        assert_eq!(
            personal_content_download_url(with_item_id).as_deref(),
            Some(valid)
        );

        for rejected in [
            "http://my.microsoftpersonalcontent.com/personal/0123456789abcdef/_layouts/15/download.aspx?UniqueId=11111111-2222-3333-4444-555555555555",
            "https://my.microsoftpersonalcontent.com:444/personal/0123456789abcdef/_layouts/15/download.aspx?UniqueId=11111111-2222-3333-4444-555555555555",
            "https://evil.example/personal/0123456789abcdef/_layouts/15/download.aspx?UniqueId=11111111-2222-3333-4444-555555555555",
            "https://my.microsoftpersonalcontent.com/personal/0123456789abcdef/_layouts/15/download.aspx",
            "https://my.microsoftpersonalcontent.com/personal/0123456789abcdef/_layouts/15/download.aspx?UniqueId=",
            "https://my.microsoftpersonalcontent.com/personal/..%2fadmin/_layouts/15/download.aspx?UniqueId=11111111-2222-3333-4444-555555555555",
            "https://my.microsoftpersonalcontent.com/personal/0123456789abcdef/Documents/file.txt",
        ] {
            assert_eq!(personal_content_download_url(rejected), None, "{rejected}");
        }
    }
}
