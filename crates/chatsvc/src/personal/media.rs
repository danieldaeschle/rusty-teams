//! Personal Teams Free AMS / link-proxy image download (page-fetch with `skype_token`).

use serde_json::json;
use session::{App, Session};

use super::cookie_fetch::PERSONAL_COOKIE_FETCH;
use super::presence::mri_for_user_id;
use crate::error::{Error, Result};
use crate::links::{
    LinkImage, fetch_image_view, hosted_content_image_url, is_ams_object_url, is_link_image_url,
};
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

/// Builds the personal middle-tier profile picture URL for an MRI (`8:live:…` or legacy `8:…`).
pub fn personal_avatar_url(mri: &str) -> String {
    const MRI_SEGMENT: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'.')
        .remove(b'_')
        .remove(b'~');
    let encoded = percent_encoding::utf8_percent_encode(mri, MRI_SEGMENT);
    format!("{PROFILE_PICTURE_BASE}{encoded}/profilepicturev2?size=HR64x64&fetchSkypeAvatar=true")
}

/// Downloads a personal user's profile picture via cookie-authenticated `profilepicturev2`.
/// For bare user ids (without an MRI prefix), tries `8:live:{id}` first and falls back to
/// legacy Skype `8:{id}` when the `8:live:` lookup has no image (HTTP 400/404 or empty 204).
pub async fn download_avatar(session: &Session, user_id: &str) -> Result<LinkImage> {
    let primary = mri_for_user_id(user_id);
    match download_avatar_mri(session, &primary).await {
        Ok(image) if !image.bytes.is_empty() => Ok(image),
        Ok(_)
        | Err(Error::Session(session::Error::Api {
            status: 400 | 404, ..
        })) if !user_id.contains(':') => {
            let legacy = format!("8:{user_id}");
            download_avatar_mri(session, &legacy).await
        }
        other => other,
    }
}

async fn download_avatar_mri(session: &Session, mri: &str) -> Result<LinkImage> {
    let target = personal_avatar_url(mri);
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
            personal_avatar_url("8:live:example"),
            "https://teams.live.com/api/mt/beta/users/8%3Alive%3Aexample/profilepicturev2?size=HR64x64&fetchSkypeAvatar=true"
        );
        assert_eq!(
            personal_avatar_url("8:legacy_handle"),
            "https://teams.live.com/api/mt/beta/users/8%3Alegacy_handle/profilepicturev2?size=HR64x64&fetchSkypeAvatar=true"
        );
    }
}
