//! Personal Teams Free AMS / link-proxy image download (page-fetch with `skype_token`).

use serde_json::{Value, json};
use session::{App, Session};

use super::cookie_fetch::PERSONAL_COOKIE_FETCH;
use super::presence::mri_for_user_id;
use crate::error::{Error, Result};
use crate::links::{
    LinkImage, fetch_image_view, hosted_content_image_url, is_ams_object_url, is_link_image_url,
};
use crate::messages::ensure_success;
use crate::pins::transport::skype_fetch_answer;

const PROFILE_PICTURE_BASE: &str = "https://teams.live.com/api/mt/beta/users/";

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

/// The picture address in the person's profile. `None` without a profile or picture.
async fn profile_image_uri(session: &Session, mri: &str) -> Result<Option<String>> {
    let args = json!({
        "url": format!("{}/", user_url(mri)),
        "method": "GET",
        "headers": {},
    });
    let answer = session
        .run_page_script(App::Personal, PERSONAL_COOKIE_FETCH, &args)
        .await
        .map_err(|error| Error::UnexpectedAnswer(error.to_string()))?;
    let answer = skype_fetch_answer(answer);
    if matches!(answer.status, 400 | 404) {
        return Ok(None);
    }
    ensure_success(&answer)?;
    Ok(image_uri_of(&answer.body))
}

fn image_uri_of(body: &Value) -> Option<String> {
    body.pointer("/value/imageUri")
        .and_then(Value::as_str)
        .filter(|uri| !uri.is_empty())
        .map(str::to_owned)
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
            .run_page_script(App::Personal, PERSONAL_COOKIE_FETCH, &args)
            .await
            .map_err(|error| Error::UnexpectedAnswer(error.to_string()))?;
        Ok(skype_fetch_answer(answer))
    })
    .await
}

/// Downloads an AMS or link-proxy image inside the personal tab using the page's consumer
/// SkypeToken (never returned to Rust).
pub async fn download_image(session: &Session, url: &str) -> Result<LinkImage> {
    let Some(target) = personal_image_url(url) else {
        return Err(Error::UnexpectedAnswer(format!(
            "not a personal AMS or link image url: {url}"
        )));
    };
    let args = json!({
        "url": target,
        "method": "GET",
        "headers": {},
        "binary": true,
        "authMode": "skype_token",
    });
    fetch_image_view(&target, || async {
        let answer = session
            .run_page_script(App::Personal, PERSONAL_COOKIE_FETCH, &args)
            .await
            .map_err(|error| Error::UnexpectedAnswer(error.to_string()))?;
        Ok(skype_fetch_answer(answer))
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
