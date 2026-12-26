use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use session::trusted_url::{HostRule, trusted_https_url};
use session::{ApiResponse, Method, Request};
use url::Url;

use crate::error::{Error, Result};
use crate::messages::{ConversationRef, MessageTransport, Messages, encode, ensure_success};

const URLP_BASE: &str = "https://de-prod.asyncgw.teams.microsoft.com/urlp/v1/url";
const LIST_VIEW: &str = "msnp24Equivalent";
const HOSTED_CONTENTS_SEGMENT: &str = "/hostedContents/";
const HOSTED_URL_KEY: &str = ",url=";
pub(crate) const LINK_PROXY_HOSTS: [HostRule; 2] = [
    HostRule::Domain("asyncgw.teams.microsoft.com"),
    HostRule::Domain("asyncgw.teams.microsoft.us"),
];
const AMS_HOSTS: [HostRule; 7] = [
    HostRule::Domain("asm.skype.com"),
    HostRule::Domain("asm.skype.us"),
    HostRule::Domain("ams.gcc.teams.microsoft.com"),
    HostRule::Domain("ams.teams.microsoft.com"),
    HostRule::Domain("ams.teams.microsoft.us"),
    HostRule::Domain("ams.gov.teams.microsoft.us"),
    HostRule::Domain("ams.dod.teams.microsoft.us"),
];
pub(crate) const AMS_OBJECT_HOSTS: [HostRule; 9] = [
    AMS_HOSTS[0],
    AMS_HOSTS[1],
    AMS_HOSTS[2],
    AMS_HOSTS[3],
    AMS_HOSTS[4],
    AMS_HOSTS[5],
    AMS_HOSTS[6],
    LINK_PROXY_HOSTS[0],
    LINK_PROXY_HOSTS[1],
];
const OBJECTS_PATH: &str = "/v1/objects/";
const VIEWS_SEGMENT: &str = "/views/";
/// The views an org emoji's picture comes in: its animated thumbnail, or the compressed copy that
/// inline images already fetch on arrival.
const ARRIVAL_EMOJI_VIEWS: [&str; 2] = ["imgt2_anim", "imgo"];
const FULL_SIZE_VIEW_PREFIX: &str = "imgpsh_fullsize";
/// The view Teams opens in its image viewer; `_anim` keeps animated GIFs moving.
const FULL_SIZE_VIEW: &str = "imgpsh_fullsize_anim";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MessageLinks {
    pub message_id: String,
    pub links_json: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LinkInfo {
    pub url: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub site: Option<String>,
    pub thumbnail: Option<String>,
    pub thumbnail_width: Option<u32>,
    pub thumbnail_height: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkImage {
    pub bytes: Vec<u8>,
    pub content_type: String,
}

pub fn is_link_image_url(url: &str) -> bool {
    trusted_https_url(url, &LINK_PROXY_HOSTS).is_some()
}

/// The AMS image behind a Graph chat `hostedContents/{id}/$value` link: the id encodes `id=..,type=..,url=<AMS url>`.
pub fn hosted_content_image_url(graph_url: &str) -> Option<String> {
    let after = graph_url.split(HOSTED_CONTENTS_SEGMENT).nth(1)?;
    let encoded = after.split('/').next()?;
    let bytes = STANDARD
        .decode(encoded)
        .or_else(|_| URL_SAFE_NO_PAD.decode(encoded))
        .ok()?;
    let decoded = String::from_utf8(bytes).ok()?;
    let (_, url) = decoded.split_once(HOSTED_URL_KEY)?;
    (is_link_image_url(url) || is_ams_image_url(url))
        .then(|| Url::parse(url).ok())
        .flatten()
        .map(String::from)
}

/// Teams web fetches an image pasted from another site through this proxy, then uploads it.
pub fn image_proxy_url(url: &str) -> String {
    format!("{URLP_BASE}/image/original?url={}", encode(url))
}

/// What Teams makes of a card's picture on another host, so the host never sees the reader.
pub fn card_image_proxy_url(url: &str) -> String {
    format!("{URLP_BASE}/content?url={}&v=1", encode(url))
}

/// An AMS object view (`https://*.asm.skype.com/v1/objects/...`), the inline images of chat service messages.
pub fn is_ams_image_url(url: &str) -> bool {
    trusted_ams_image_url(url).is_some()
}

/// An AMS object view on the chat service hosts (`*.asm.skype.com` or `*.asyncgw.teams.microsoft.com`), such as a group chat's picture.
pub fn is_ams_object_url(url: &str) -> bool {
    trusted_https_url(url, &AMS_OBJECT_HOSTS)
        .is_some_and(|parsed| parsed.path().starts_with(OBJECTS_PATH))
}

/// A preview that can be fetched on arrival without opening the full-size image or an external URL.
pub fn is_inline_image_preview(source: &str) -> bool {
    let decoded = source
        .strip_prefix("https://graph.microsoft.com/")
        .or_else(|| source.strip_prefix("https://graph.microsoft.us/"))
        .or_else(|| source.strip_prefix("https://dod-graph.microsoft.us/"))
        .and_then(hosted_content_image_url);
    trusted_https_url(decoded.as_deref().unwrap_or(source), &AMS_OBJECT_HOSTS).is_some_and(|url| {
        url.path()
            .strip_prefix(OBJECTS_PATH)
            .and_then(|path| path.strip_suffix("/views/imgo"))
            .is_some_and(|id| !id.is_empty() && !id.contains('/'))
    })
}

/// An org emoji's picture that can be fetched on arrival: one view of a Teams media object, given
/// directly or inside the id of Graph's hosted copy. Only that media object is ever requested
/// then: Graph itself, a link proxy or another site a sender could name stay out until the chat
/// is opened. An opaque hosted content id keeps the emoji's name.
pub fn org_emoji_arrival_url(source: &str) -> Option<String> {
    let source = Url::parse(source).ok()?;
    let decoded = if is_graph_hosted_content_value(source.as_str()) {
        Some(hosted_content_image_url(source.as_str())?)
    } else {
        None
    };
    media_object_view(decoded.as_deref().unwrap_or(source.as_str())).map(String::from)
}

/// A Graph `.../hostedContents/{id}/$value` link, nothing after it.
fn is_graph_hosted_content_value(url: &str) -> bool {
    Url::parse(url).is_ok_and(|parsed| {
        parsed.scheme() == "https"
            && parsed.host_str() == Some("graph.microsoft.com")
            && parsed.query().is_none()
            && parsed.fragment().is_none()
            && parsed.path().contains(HOSTED_CONTENTS_SEGMENT)
            && parsed.path().ends_with("/$value")
    })
}

/// Exactly one small view of one media object (`/v1/objects/{id}/views/{view}`), nothing after
/// it. The downloader fetches every URL on the link proxy host as it stands, so this is all it may
/// send, and never a full-size view the sender picked.
fn media_object_view(url: &str) -> Option<Url> {
    let parsed = trusted_https_url(url, &AMS_OBJECT_HOSTS)?;
    let (id, view) = parsed
        .path()
        .strip_prefix(OBJECTS_PATH)?
        .split_once(VIEWS_SEGMENT)?;
    let valid = parsed.query().is_none()
        && parsed.fragment().is_none()
        // An object id is letters, digits and dashes; nothing a host could decode to '/'.
        && !id.is_empty()
        && id.chars().all(|character| character.is_ascii_alphanumeric() || character == '-')
        && ARRIVAL_EMOJI_VIEWS.contains(&view);
    valid.then_some(parsed)
}

pub fn trusted_ams_image_url(url: &str) -> Option<Url> {
    trusted_https_url(url, &AMS_HOSTS).filter(|parsed| parsed.path().starts_with(OBJECTS_PATH))
}

/// The full-resolution view of the AMS image at `url` (a plain AMS view or a Graph `hostedContents` link to one).
/// Messages carry the compressed `imgo` view; Teams swaps to this view when the image is opened.
/// `None` for other images, video clips and thumbnails, and views that already are full size.
pub fn ams_full_size_url(url: &str) -> Option<String> {
    let decoded = hosted_content_image_url(url);
    let url = decoded.as_deref().unwrap_or(url);
    let parsed = trusted_https_url(url, &AMS_OBJECT_HOSTS)
        .filter(|parsed| parsed.path().starts_with(OBJECTS_PATH))?;
    let (object, view) = parsed.as_str().rsplit_once(VIEWS_SEGMENT)?;
    let still_picture = view.starts_with("img") && !view.contains(['/', '?', '#']);
    (still_picture && !view.starts_with(FULL_SIZE_VIEW_PREFIX))
        .then(|| format!("{object}{VIEWS_SEGMENT}{FULL_SIZE_VIEW}"))
}

pub fn parse_message_links(body: &Value) -> Vec<MessageLinks> {
    body.get("messages")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|message| {
            let message_id = message.get("id")?.as_str()?.to_owned();
            let links_json = match message.pointer("/properties/links")? {
                Value::String(text) => text.clone(),
                array @ Value::Array(_) => array.to_string(),
                _ => return None,
            };
            Some(MessageLinks {
                message_id,
                links_json,
            })
        })
        .collect()
}

pub fn parse_link_info(body: &Value) -> LinkInfo {
    let text = |key: &str| {
        body.get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let size = |key: &str| {
        body.pointer(&format!("/thumbnail_meta/{key}"))
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .filter(|value| *value > 0)
    };
    LinkInfo {
        url: text("target_url")
            .or_else(|| text("url"))
            .unwrap_or_default(),
        title: text("title"),
        description: text("description"),
        site: text("site"),
        thumbnail: text("thumbnail"),
        thumbnail_width: size("width"),
        thumbnail_height: size("height"),
    }
}

impl<T: MessageTransport> Messages<T> {
    pub async fn list_message_links(
        &self,
        conversation: &ConversationRef,
        page_size: usize,
    ) -> Result<Vec<MessageLinks>> {
        let url = format!(
            "{}/{}/messages?view={LIST_VIEW}&pageSize={page_size}",
            self.base_url,
            encode(&conversation.conversation_id())
        );
        let answer = self.transport.send(Request::get(&url)).await?;
        ensure_success(&answer)?;
        Ok(parse_message_links(&answer.body))
    }

    pub async fn set_links(
        &self,
        conversation: &ConversationRef,
        message_id: &str,
        links_json: &str,
    ) -> Result<()> {
        let url = format!(
            "{}/properties?name=links",
            self.message_url(conversation, message_id)
        );
        let body = json!({"links": links_json});
        let answer = self
            .transport
            .send(Request::with_body(Method::Put, url, body))
            .await?;
        ensure_success(&answer)
    }

    pub async fn link_info(&self, url: &str) -> Result<LinkInfo> {
        let request_url = format!("{URLP_BASE}/info?url={}", encode(url));
        let answer = self.transport.send(Request::get(&request_url)).await?;
        ensure_success(&answer)?;
        Ok(parse_link_info(&answer.body))
    }

    pub async fn link_image(&self, url: &str) -> Result<LinkImage> {
        let Some(url) = trusted_https_url(url, &LINK_PROXY_HOSTS) else {
            return Err(Error::UnexpectedAnswer(format!(
                "not a link preview image url: {url}"
            )));
        };
        fetch_image_view(url.as_str(), || {
            self.transport.send(Request::binary_get(url.as_str()))
        })
        .await
    }
}

/// A new message can arrive before its inline view has been published on either media host.
pub(crate) async fn fetch_image_view<F, Fut>(url: &str, mut fetch: F) -> Result<LinkImage>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<ApiResponse>>,
{
    let delays = [Duration::from_millis(500), Duration::from_secs(2)];
    let mut retries = delays.into_iter();
    let inline = is_inline_image_preview(url);
    loop {
        let answer = fetch().await?;
        if inline
            && matches!(answer.status, 404 | 502 | 503 | 504)
            && answer.retry_after.is_none()
            && let Some(delay) = retries.next()
        {
            tokio::time::sleep(delay).await;
            continue;
        }
        ensure_success(&answer)?;
        return decoded_image(&answer.body);
    }
}

/// An image answer shaped `{base64, contentType}`.
pub(crate) fn decoded_image(body: &Value) -> Result<LinkImage> {
    let encoded = body
        .get("base64")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let bytes = STANDARD
        .decode(encoded.as_bytes())
        .map_err(|error| Error::UnexpectedAnswer(error.to_string()))?;
    let content_type = body
        .get("contentType")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    Ok(LinkImage {
        bytes,
        content_type,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn org_emoji_images_come_from_teams_storage_only() {
        let is_org_emoji_image = |source: &str| org_emoji_arrival_url(source).is_some();
        let hosted = |url: &str| {
            let id = STANDARD.encode(format!("id=,type=1,url={url}"));
            format!(
                "https://graph.microsoft.com/v1.0/chats/c/messages/1/hostedContents/{id}/$value"
            )
        };
        let object =
            "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/0-demo-d2-abc/views/imgt2_anim";
        let proxy = "https://de-prod.asyncgw.teams.microsoft.com/urlp/v1/url/image/original?url=https%3A%2F%2Fexample.com";
        assert!(is_org_emoji_image(object));
        assert_eq!(
            org_emoji_arrival_url(&hosted(object)).as_deref(),
            Some(object)
        );
        let with_dot_segment = object.replace("/v1/", "/unused/../v1/");
        assert_eq!(
            org_emoji_arrival_url(&with_dot_segment).as_deref(),
            Some(object)
        );
        assert!(is_org_emoji_image(
            "https://eu.asm.skype.com/v1/objects/0-demo-d2-abc/views/imgo"
        ));
        let opaque =
            "https://graph.microsoft.com/v1.0/chats/c/messages/1/hostedContents/opaque/$value";
        assert!(!is_org_emoji_image(opaque));
        assert!(!is_org_emoji_image(&format!("{}?a=b", hosted(object))));
        assert!(!is_org_emoji_image(
            &hosted(object).replace("/$value", "/$value/more")
        ));
        assert!(!is_org_emoji_image(proxy));
        assert!(!is_org_emoji_image(&hosted(proxy)));
        assert!(!is_org_emoji_image("https://graph.microsoft.com/v1.0/me"));
        assert!(!is_org_emoji_image(
            "https://media.giphy.com/media/a/giphy.gif"
        ));
        assert!(!is_org_emoji_image("https://example.com/v1/objects/a"));
        for beyond_the_view in [
            "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/a",
            "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/a/views/",
            "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/a/views/imgo/more",
            "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/a/b/views/imgo",
            "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/a/views/imgo?url=https%3A%2F%2Fexample.com",
            "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/x/../../../urlp/v1/url/image/original/views/imgo",
            "https://eu.asm.skype.com/v1/objects/a/views/imgpsh_fullsize",
            "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/a%2F..%2F..%2Furlp%2Fv1%2Furl%2Fimage/views/imgo",
            "https://eu.asm.skype.com/v1/objects/a/views/original",
        ] {
            assert!(!is_org_emoji_image(beyond_the_view), "{beyond_the_view}");
            assert!(
                !is_org_emoji_image(&hosted(beyond_the_view)),
                "{beyond_the_view}"
            );
        }
    }

    #[test]
    fn hosted_content_ids_carry_the_ams_url() {
        let ams = "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/0-weu-d1-abc/views/imgo";
        let id = STANDARD.encode(format!("id=x_0-weu-d1-abc,type=1,url={ams}"));
        let graph = format!(
            "https://graph.microsoft.com/v1.0/chats/19:a/messages/1/hostedContents/{id}/$value"
        );
        assert_eq!(hosted_content_image_url(&graph).as_deref(), Some(ams));
        let foreign = STANDARD.encode("id=x,type=1,url=https://evil.example/a");
        assert_eq!(
            hosted_content_image_url(&format!(
                "https://graph.microsoft.com/v1.0/chats/c/messages/1/hostedContents/{foreign}/$value"
            )),
            None
        );
    }

    #[test]
    fn ams_object_views_are_recognized_inside_hosted_content_ids() {
        let ams = "https://eu-api.asm.skype.com/v1/objects/0-frca-d14-abc/views/imgo";
        assert!(is_ams_image_url(ams));
        let gcc_ams = "https://api.ams.gcc.teams.microsoft.com/v1/objects/0-usg-d1-abc/views/imgo";
        assert!(is_ams_image_url(gcc_ams));
        assert!(is_ams_object_url(gcc_ams));
        assert!(is_inline_image_preview(gcc_ams));
        assert_eq!(
            ams_full_size_url(gcc_ams).as_deref(),
            Some(
                "https://api.ams.gcc.teams.microsoft.com/v1/objects/0-usg-d1-abc/views/imgpsh_fullsize_anim"
            )
        );
        let id = STANDARD.encode(format!("id=x_0-frca-d14-abc,type=1,url={ams}"));
        assert_eq!(
            hosted_content_image_url(&format!(
                "https://graph.microsoft.com/v1.0/teams/t/channels/c/messages/1/hostedContents/{id}/$value"
            ))
            .as_deref(),
            Some(ams)
        );
        assert!(!is_ams_image_url(
            "https://evil.example/v1/objects/a/views/imgo"
        ));
        assert!(!is_ams_image_url(
            "https://eu-api.asm.skype.com/v1/users/me"
        ));
    }

    #[test]
    fn background_previews_accept_only_teams_object_previews() {
        let preview = "https://eu-api.asm.skype.com/v1/objects/0-example/views/imgo";
        assert!(is_inline_image_preview(preview));
        let id = STANDARD.encode(format!("id=x,type=1,url={preview}"));
        assert!(is_inline_image_preview(&format!(
            "https://graph.microsoft.com/v1.0/chats/example/messages/1/hostedContents/{id}/$value"
        )));
        for url in [
            "https://example.org/v1/objects/0-example/views/imgo",
            "https://eu-api.asm.skype.com@other.example/v1/objects/0-example/views/imgo",
            "https://eu-api.asm.skype.com/v1/objects/0-example/views/imgpsh_fullsize",
            "https://de-prod.asyncgw.teams.microsoft.com/urlp/v1/url/content",
        ] {
            assert!(!is_inline_image_preview(url));
        }
    }

    #[test]
    fn an_inline_ams_image_opens_in_its_full_size_view() {
        assert_eq!(
            ams_full_size_url("https://eu-api.asm.skype.com/v1/objects/0-weu-d1-abc/views/imgo")
                .as_deref(),
            Some("https://eu-api.asm.skype.com/v1/objects/0-weu-d1-abc/views/imgpsh_fullsize_anim")
        );
        assert_eq!(
            ams_full_size_url(
                "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/0-weu-d4-abc/views/imgo"
            )
            .as_deref(),
            Some(
                "https://de-prod.asyncgw.teams.microsoft.com/v1/objects/0-weu-d4-abc/views/imgpsh_fullsize_anim"
            )
        );
        let ams = "https://eu-api.asm.skype.com/v1/objects/0-frca-d14-abc/views/imgo";
        let id = STANDARD.encode(format!("id=x_0-frca-d14-abc,type=1,url={ams}"));
        assert_eq!(
            ams_full_size_url(&format!(
                "https://graph.microsoft.com/v1.0/chats/19:a/messages/1/hostedContents/{id}/$value"
            ))
            .as_deref(),
            Some(
                "https://eu-api.asm.skype.com/v1/objects/0-frca-d14-abc/views/imgpsh_fullsize_anim"
            )
        );
    }

    #[test]
    fn full_size_and_non_picture_views_have_no_separate_full_size() {
        for url in [
            "https://eu-api.asm.skype.com/v1/objects/a/views/imgpsh_fullsize",
            "https://eu-api.asm.skype.com/v1/objects/a/views/imgpsh_fullsize_anim",
            "https://eu-api.asm.skype.com/v1/objects/a/views/video",
            "https://eu-api.asm.skype.com/v1/objects/a/views/thumbnail",
            "https://eu-api.asm.skype.com/v1/objects/a",
            "https://evil.example/v1/objects/a/views/imgo",
            "https://de-prod.asyncgw.teams.microsoft.com/urlp/v1/url/content?url=x/views/imgo",
            "https://graph.microsoft.com/v1.0/chats/c/messages/1/hostedContents/aGk=/$value",
        ] {
            assert_eq!(ams_full_size_url(url), None, "{url}");
        }
    }

    #[test]
    fn parses_link_info_with_target_url_and_thumbnail_size() {
        let info = parse_link_info(&json!({
            "title": " Rust ",
            "description": "",
            "site": "GitHub",
            "thumbnail": "https://de-prod.asyncgw.teams.microsoft.com/urlp/v1/url/image/Thumbnail?url=x",
            "thumbnail_meta": {"height": 160, "width": 320},
            "url": "https://github.com/a",
            "target_url": "https://github.com/rust-lang/rust",
        }));
        assert_eq!(info.url, "https://github.com/rust-lang/rust");
        assert_eq!(info.title.as_deref(), Some("Rust"));
        assert_eq!(info.description, None);
        assert_eq!(info.site.as_deref(), Some("GitHub"));
        assert_eq!(
            (info.thumbnail_width, info.thumbnail_height),
            (Some(320), Some(160))
        );
    }

    #[test]
    fn link_info_tolerates_missing_fields() {
        let info = parse_link_info(&json!({"url": "https://a.example", "thumbnail_meta": null}));
        assert_eq!(info.url, "https://a.example");
        assert_eq!(info.title, None);
        assert_eq!(info.thumbnail, None);
        assert_eq!(info.thumbnail_width, None);
    }

    #[test]
    fn reads_links_as_string_or_array_and_skips_messages_without() {
        let links = parse_message_links(&json!({"messages": [
            {"id": "1", "properties": {"links": "[{\"url\":\"https://a\"}]"}},
            {"id": "2", "properties": {"links": [{"url": "https://b"}]}},
            {"id": "3", "properties": {}},
            {"id": "4"},
            {"properties": {"links": "[]"}},
        ]}));
        assert_eq!(
            links,
            vec![
                MessageLinks {
                    message_id: "1".into(),
                    links_json: "[{\"url\":\"https://a\"}]".into()
                },
                MessageLinks {
                    message_id: "2".into(),
                    links_json: "[{\"url\":\"https://b\"}]".into()
                },
            ]
        );
    }

    #[test]
    fn only_asyncgw_hosts_receive_the_token() {
        assert!(is_link_image_url(
            "https://de-prod.asyncgw.teams.microsoft.com/urlp/v1/url/image/Thumbnail?url=x"
        ));
        assert!(!is_link_image_url(
            "https://evil.example/?a=.asyncgw.teams.microsoft.com"
        ));
        assert!(!is_link_image_url(
            "http://de-prod.asyncgw.teams.microsoft.com/x"
        ));
        for bypass in [
            "https://evil.example\\.asyncgw.teams.microsoft.com/x",
            "https://de-prod.asyncgw.teams.microsoft.com:x@evil.example/",
        ] {
            assert!(!is_link_image_url(bypass), "{bypass}");
        }
    }

    #[test]
    fn a_card_image_behind_the_url_proxy_is_a_link_image() {
        // A Forms poll result card points its percentage bars at the Teams URL proxy.
        assert!(is_link_image_url(
            "https://eu-prod.asyncgw.teams.microsoft.com/urlp/v1/url/content?url=https%3A%2F%2Fforms.office.com%2Fimages%2Fpercentagebar.png&v=1"
        ));
    }

    #[test]
    fn ams_checks_see_the_host_the_request_goes_to() {
        for bypass in [
            "https://evil.example#.asm.skype.com/v1/objects/a",
            "https://evil.example?.asm.skype.com/v1/objects/a",
            "https://evil.example\\.asm.skype.com/v1/objects/a",
            "https://eu-api.asm.skype.com@evil.example/v1/objects/a",
        ] {
            assert!(!is_ams_image_url(bypass), "{bypass}");
            assert_eq!(ams_full_size_url(&format!("{bypass}/views/imgo")), None);
        }
    }
}
