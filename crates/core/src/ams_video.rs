//! Teams video clips: an AMS `<video src=".../views/video">`, shown through the object's thumbnail view.

const OBJECTS_PREFIX: &str = "/v1/objects/";
const VIDEO_VIEW: &str = "/views/video";
const THUMBNAIL_VIEW: &str = "/views/thumbnail";

/// The thumbnail view of the AMS video clip at `src`.
pub fn video_thumbnail_url(src: &str) -> Option<String> {
    swap_view(src, VIDEO_VIEW, THUMBNAIL_VIEW)
}

/// The clip behind a thumbnail from [`video_thumbnail_url`].
pub fn thumbnail_video_url(url: &str) -> Option<String> {
    swap_view(url, THUMBNAIL_VIEW, VIDEO_VIEW)
}

fn swap_view(url: &str, from: &str, to: &str) -> Option<String> {
    if url.contains(['?', '#']) || url.trim() != url || !chatsvc::is_ams_object_url(url) {
        return None;
    }
    let parsed = url::Url::parse(url).ok()?;
    let id = parsed
        .path()
        .strip_prefix(OBJECTS_PREFIX)?
        .strip_suffix(from)?;
    let object = parsed.as_str().strip_suffix(from)?;
    (!id.is_empty() && !id.contains('/')).then(|| format!("{object}{to}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const CLIP: &str = "https://eu-api.asm.skype.com/v1/objects/0-weu-d19-abc/views/video";

    #[test]
    fn an_ams_clip_is_shown_by_its_thumbnail_and_played_from_it() {
        let thumbnail = video_thumbnail_url(CLIP).unwrap();
        assert_eq!(
            thumbnail,
            "https://eu-api.asm.skype.com/v1/objects/0-weu-d19-abc/views/thumbnail"
        );
        assert_eq!(thumbnail_video_url(&thumbnail).as_deref(), Some(CLIP));
        assert_eq!(
            video_thumbnail_url("https://x.example/v1/objects/a/views/video"),
            None
        );
        assert_eq!(
            thumbnail_video_url("https://eu-api.asm.skype.com/v1/objects/a/views/imgo"),
            None
        );
    }

    const GATEWAY_CLIP: &str =
        "https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/0-weu-d1-clip/views/video";
    const GATEWAY_THUMBNAIL: &str =
        "https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/0-weu-d1-clip/views/thumbnail";

    #[test]
    fn a_teams_gateway_clip_is_shown_by_its_thumbnail_and_played_from_it() {
        assert_eq!(
            video_thumbnail_url(GATEWAY_CLIP).as_deref(),
            Some(GATEWAY_THUMBNAIL)
        );
        assert_eq!(
            thumbnail_video_url(GATEWAY_THUMBNAIL).as_deref(),
            Some(GATEWAY_CLIP)
        );
    }

    #[test]
    fn a_view_name_in_a_query_or_fragment_is_not_a_clip() {
        for src in [
            "https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/a?x=/views/video",
            "https://eu-api.asm.skype.com/v1/objects/a?x=/views/video",
            "https://eu-api.asm.skype.com/v1/objects/a#/views/video",
        ] {
            assert_eq!(video_thumbnail_url(src), None, "{src}");
        }
        for url in [
            "https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/a#/views/thumbnail",
            "https://eu-api.asm.skype.com/v1/objects/a?x=/views/thumbnail",
            "https://eu-api.asm.skype.com/v1/objects/a#/views/thumbnail",
        ] {
            assert_eq!(thumbnail_video_url(url), None, "{url}");
        }
    }

    #[test]
    fn malformed_object_paths_and_padded_urls_are_rejected() {
        for src in [
            "https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/views/video",
            "https://eu-prod.asyncgw.teams.microsoft.com/v1/objects//views/video",
            "https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/a/b/views/video",
            " https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/a/views/video",
        ] {
            assert_eq!(video_thumbnail_url(src), None, "{src}");
        }
        for url in [
            "https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/views/thumbnail",
            "https://eu-prod.asyncgw.teams.microsoft.com/v1/objects//views/thumbnail",
            "https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/a/b/views/thumbnail",
            " https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/a/views/thumbnail",
        ] {
            assert_eq!(thumbnail_video_url(url), None, "{url}");
        }
    }
}
