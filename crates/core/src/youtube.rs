use url::Url;

const POSTER_FILE: &str = "hqdefault.jpg";

pub fn video_id(link: &str) -> Option<String> {
    let parsed = Url::parse(link).ok()?;
    let host = parsed.host_str()?.to_ascii_lowercase();
    let host = host
        .strip_prefix("www.")
        .or_else(|| host.strip_prefix("m."))
        .unwrap_or(&host);
    let mut segments = parsed.path_segments()?;
    let candidate = match host {
        "youtu.be" => segments.next().map(str::to_owned),
        "youtube.com" | "youtube-nocookie.com" => match segments.next()? {
            "watch" => parsed
                .query_pairs()
                .find(|(key, _)| key == "v")
                .map(|(_, value)| value.into_owned()),
            "shorts" | "embed" | "live" | "v" => segments.next().map(str::to_owned),
            _ => None,
        },
        _ => None,
    }?;
    let valid = !candidate.is_empty()
        && candidate
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'));
    valid.then_some(candidate)
}

pub fn poster_url(link: &str) -> Option<String> {
    video_id(link).map(|id| format!("https://img.youtube.com/vi/{id}/{POSTER_FILE}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_video_id_from_every_link_form() {
        for link in [
            "https://www.youtube.com/watch?v=abc_DEF-123&t=42",
            "https://youtube.com/watch?feature=share&v=abc_DEF-123",
            "https://m.youtube.com/watch?v=abc_DEF-123",
            "https://youtu.be/abc_DEF-123?t=7",
            "https://www.youtube.com/shorts/abc_DEF-123",
            "https://www.youtube.com/embed/abc_DEF-123",
        ] {
            assert_eq!(video_id(link).as_deref(), Some("abc_DEF-123"), "{link}");
        }
    }

    #[test]
    fn other_links_have_no_video() {
        for link in [
            "https://example.com/watch?v=abc",
            "https://www.youtube.com/channel/xyz",
            "https://www.youtube.com/watch?v=bad%20id",
            "not a url",
        ] {
            assert_eq!(video_id(link), None, "{link}");
        }
    }

    #[test]
    fn the_poster_uses_the_available_standard_still() {
        assert_eq!(
            poster_url("https://youtu.be/abc").as_deref(),
            Some("https://img.youtube.com/vi/abc/hqdefault.jpg")
        );
    }
}
