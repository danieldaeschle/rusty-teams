use std::net::Ipv4Addr;
use std::sync::LazyLock;

use chatsvc::{LinkInfo, is_link_image_url};
use scraper::{Html, Selector};
use serde_json::{Value, json};
use store::MessageRecord;

use crate::stored::{AttachmentInfo, ImageRef, attachments};

pub const EMPTY_LINKS: &str = "[]";

const HYPERLINK_TYPE: &str = "http://schema.skype.com/HyperLink";
const INTERNAL_HOSTS: [&str; 8] = [
    "sharepoint.com",
    "onedrive.com",
    "1drv.ms",
    "teams.microsoft.com",
    "teams.cloud.microsoft",
    "teams.live.com",
    "office.com",
    "microsoft365.com",
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkPreview {
    pub url: String,
    pub title: Option<String>,
    pub description: Option<String>,
    pub image_url: Option<String>,
    pub image_width: Option<u32>,
    pub image_height: Option<u32>,
}

impl LinkPreview {
    pub fn from_info(url: &str, info: &LinkInfo) -> Option<LinkPreview> {
        let preview = LinkPreview {
            url: url.to_owned(),
            title: info.title.clone(),
            description: info.description.clone(),
            image_url: info
                .thumbnail
                .clone()
                .filter(|thumbnail| is_link_image_url(thumbnail)),
            image_width: info.thumbnail_width,
            image_height: info.thumbnail_height,
        };
        preview.is_showable().then_some(preview)
    }

    pub fn domain(&self) -> String {
        let host = link_host(&self.url).unwrap_or_default();
        host.strip_prefix("www.").unwrap_or(&host).to_owned()
    }

    pub fn image(&self) -> Option<ImageRef> {
        Some(ImageRef {
            id: String::new(),
            url: self.image_url.clone()?,
            width: self.image_width,
            height: self.image_height,
            alt: None,
        })
    }

    pub fn links_json(&self) -> String {
        let mut preview = serde_json::Map::new();
        if let Some(image_url) = &self.image_url {
            preview.insert("previewurl".into(), json!(image_url));
        }
        if let Some((width, height)) = self.image_width.zip(self.image_height) {
            preview.insert(
                "previewmeta".into(),
                json!({"height": height, "width": width}),
            );
        }
        if let Some(title) = &self.title {
            preview.insert("title".into(), json!(title));
        }
        if let Some(description) = &self.description {
            preview.insert("description".into(), json!(description));
        }
        json!([{
            "@type": HYPERLINK_TYPE,
            "itemid": "0",
            "url": self.url,
            "preview": preview,
            "previewenabled": true,
        }])
        .to_string()
    }

    fn is_showable(&self) -> bool {
        let parts = [
            self.image_url.is_some(),
            self.title.is_some(),
            self.description.is_some(),
        ];
        parts.into_iter().filter(|present| *present).count() >= 2
    }
}

pub fn has_links_markup(record: &MessageRecord) -> bool {
    !record.deleted && record.body_html.contains("<a ")
}

pub fn has_stored_links(links_json: &str) -> bool {
    !matches!(links_json, "" | EMPTY_LINKS)
}

static ANCHOR_SELECTOR: LazyLock<Selector> =
    LazyLock::new(|| Selector::parse("a[href]").expect("anchor selector"));

pub fn link_preview(record: &MessageRecord) -> Option<LinkPreview> {
    link_preview_with_attachments(record, &attachments(record))
}

pub fn link_preview_with_attachments(
    record: &MessageRecord,
    parsed_attachments: &[AttachmentInfo],
) -> Option<LinkPreview> {
    if record.deleted
        || !has_stored_links(&record.links_json)
        || parsed_attachments
            .iter()
            .any(AttachmentInfo::is_link_unfurl_card)
    {
        return None;
    }
    let first_link = first_link(&record.body_html)?;
    select_preview_where(&record.links_json, |preview| {
        same_link(&preview.url, &first_link)
    })
}

#[cfg(test)]
fn select_preview(links_json: &str) -> Option<LinkPreview> {
    select_preview_where(links_json, |_| true)
}

fn select_preview_where(
    links_json: &str,
    predicate: impl Fn(&LinkPreview) -> bool,
) -> Option<LinkPreview> {
    let entries: Vec<Value> = serde_json::from_str(links_json).ok()?;
    entries
        .iter()
        .filter_map(entry_preview)
        .find(|preview| predicate(preview))
}

fn first_link(html: &str) -> Option<String> {
    if !html
        .as_bytes()
        .windows(2)
        .any(|window| window.eq_ignore_ascii_case(b"<a"))
    {
        return None;
    }
    Html::parse_fragment(html)
        .select(&ANCHOR_SELECTOR)
        .find_map(|anchor| anchor.value().attr("href"))
        .map(str::to_owned)
}

fn same_link(first: &str, second: &str) -> bool {
    let normalize = |url: &str| url.trim().trim_end_matches('/').to_ascii_lowercase();
    normalize(first) == normalize(second)
}

fn entry_preview(entry: &Value) -> Option<LinkPreview> {
    if entry.get("previewenabled").and_then(Value::as_bool) != Some(true) {
        return None;
    }
    let url = entry.get("url")?.as_str()?;
    if !is_public_link(url) {
        return None;
    }
    let preview = entry.get("preview").filter(|preview| preview.is_object())?;
    let text = |key: &str| {
        preview
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    };
    let meta = ["previewmeta", "previewMetadata"]
        .into_iter()
        .find_map(|key| preview.get(key).filter(|meta| meta.is_object()));
    let size = |key: &str| {
        meta.and_then(|meta| meta.get(key))
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok())
            .filter(|value| *value > 0)
    };
    let candidate = LinkPreview {
        url: url.to_owned(),
        title: text("title"),
        description: text("description"),
        image_url: text("previewurl").filter(|image_url| is_link_image_url(image_url)),
        image_width: size("width"),
        image_height: size("height"),
    };
    candidate.is_showable().then_some(candidate)
}

/// The link a message being written gets a preview for: a set link, else a typed address. Code is
/// left out.
pub fn first_draft_link(html: &str) -> Option<String> {
    links_where(html, is_public_link).into_iter().next()
}

pub fn sharepoint_links(html: &str) -> Vec<String> {
    links_where(html, |link| graph::sharepoint_origin(link).is_some())
}

/// Set links come before typed addresses. The text of a set link is none.
fn links_where(html: &str, wanted: impl Fn(&str) -> bool) -> Vec<String> {
    let document = Html::parse_fragment(html);
    let outside = |node: scraper::ElementRef<'_>, names: &[&str]| {
        !std::iter::once(node)
            .chain(node.ancestors().filter_map(scraper::ElementRef::wrap))
            .any(|element| names.contains(&element.value().name()))
    };
    let Ok(selector) = Selector::parse("a[href]") else {
        return Vec::new();
    };
    let set_links = document
        .select(&selector)
        .filter(|anchor| outside(*anchor, &["pre", "code"]))
        .filter_map(|anchor| anchor.value().attr("href"));
    let typed = document
        .tree
        .nodes()
        .filter(|node| {
            node.parent()
                .and_then(scraper::ElementRef::wrap)
                .is_none_or(|parent| outside(parent, &["pre", "code", "a"]))
        })
        .filter_map(|node| node.value().as_text())
        .flat_map(|text| text.split_whitespace())
        .map(|word| word.trim_end_matches(['.', ',', ';', ':', '!', '?', ')']))
        .filter(|word| {
            let lower = word.to_ascii_lowercase();
            lower.starts_with("http://") || lower.starts_with("https://")
        });
    let mut links: Vec<String> = Vec::new();
    for link in set_links.chain(typed).filter(|link| wanted(link)) {
        if !links.iter().any(|known| known == link) {
            links.push(link.to_owned());
        }
    }
    links
}

pub fn public_links(record: &MessageRecord) -> Vec<String> {
    let Ok(selector) = Selector::parse("a[href]") else {
        return Vec::new();
    };
    if record.deleted {
        return Vec::new();
    }
    let mut links: Vec<String> = Vec::new();
    for anchor in Html::parse_fragment(&record.body_html).select(&selector) {
        let Some(href) = anchor
            .value()
            .attr("href")
            .filter(|href| is_public_link(href))
        else {
            continue;
        };
        if !links.iter().any(|known| known == href) {
            links.push(href.to_owned());
        }
    }
    links
}

/// A file in SharePoint or OneDrive, over https.
pub fn is_cloud_file_link(url: &str) -> bool {
    const FILE_HOSTS: [&str; 3] = ["sharepoint.com", "onedrive.com", "1drv.ms"];
    url.to_ascii_lowercase().starts_with("https://")
        && link_host(url).is_some_and(|host| {
            FILE_HOSTS
                .iter()
                .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
        })
}

pub fn is_public_link(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return false;
    }
    let Some(host) = link_host(url) else {
        return false;
    };
    if host.starts_with('[') || host == "localhost" || !host.contains('.') {
        return false;
    }
    if INTERNAL_HOSTS
        .iter()
        .any(|internal| host == *internal || host.ends_with(&format!(".{internal}")))
    {
        return false;
    }
    host.parse::<Ipv4Addr>().map_or(true, |address| {
        !(address.is_private()
            || address.is_loopback()
            || address.is_link_local()
            || address.is_unspecified())
    })
}

/// The host the link opens, read by the same WHATWG parser as `open_link`, so `\\` and `@` tricks
/// cannot show one domain and open another.
fn link_host(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed
        .host_str()?
        .trim_end_matches('.')
        .to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

#[cfg(test)]
mod tests {
    use super::*;

    const THUMBNAIL: &str =
        "https://de-prod.asyncgw.teams.microsoft.com/urlp/v1/url/image/Thumbnail?url=x";

    fn links(entries: Value) -> String {
        entries.to_string()
    }

    #[test]
    fn a_sharepoint_link_is_found_behind_other_links_but_not_in_code() {
        const LINK: &str = "https://contoso.sharepoint.com/:w:/s/team/plan";
        for (html, found) in [
            (format!("<p>https://example.com and {LINK}.</p>"), true),
            (format!("<p><a href=\"{LINK}\">Plan</a></p>"), true),
            (format!("<pre><code>{LINK}</code></pre>"), false),
            ("<p>https://example.com</p>".to_owned(), false),
        ] {
            assert_eq!(
                super::sharepoint_links(&html),
                Vec::from_iter(found.then_some(LINK)),
                "{html}"
            );
        }
        let other = format!("{LINK}-2");
        let html = format!("<p>{other} <a href=\"{LINK}\">{LINK}</a> {other}</p>");
        assert_eq!(super::sharepoint_links(&html), [LINK, &other]);
    }

    #[test]
    fn public_links_lists_each_external_link_once() {
        let record = MessageRecord {
            body_html: "<p><a href=\"https://a.example/x\">x</a> <a href=\"https://contoso.sharepoint.com/f\">f</a> <a href=\"https://a.example/x\">again</a> <a href=\"https://b.example\">b</a></p>".to_owned(),
            ..demo_record()
        };
        assert_eq!(
            public_links(&record),
            ["https://a.example/x", "https://b.example"]
        );
    }

    fn demo_record() -> MessageRecord {
        MessageRecord {
            conversation_id: "c".to_owned(),
            message_id: "m".to_owned(),
            reply_to_id: None,
            sender_id: None,
            sender_name: None,
            created_at: chrono::Utc::now(),
            edited_at: None,
            deleted: false,
            body_html: String::new(),
            attachments_json: "[]".to_owned(),
            reactions_json: "[]".to_owned(),
            mentions_json: "[]".to_owned(),
            sender_application_id: None,
            links_json: "[]".to_owned(),
            subject: None,
            call_event_json: None,
            importance: Default::default(),
            shared_in_main: false,
        }
    }

    #[test]
    fn picks_the_first_enabled_public_link_with_two_parts() {
        let preview = select_preview(&links(json!([
            {"url": "https://contoso.sharepoint.com/f", "preview": {"title": "File", "description": "F"}, "previewenabled": true},
            {"url": "https://a.example/x", "preview": {}, "previewenabled": true},
            {"url": "https://n.example/x", "preview": {"title": "N", "description": "No flag"}},
            {"url": "https://t.example/x", "preview": {"title": "Title only"}, "previewenabled": true},
            {"url": "https://b.example/y", "preview": {"title": " B ", "description": "About B"}, "previewenabled": true},
        ])))
        .unwrap();
        assert_eq!(preview.url, "https://b.example/y");
        assert_eq!(preview.title.as_deref(), Some("B"));
        assert_eq!(preview.description.as_deref(), Some("About B"));
        assert_eq!(preview.domain(), "b.example");
    }

    #[test]
    fn an_image_needs_a_title_or_description() {
        assert_eq!(
            select_preview(&links(json!([
                {"url": "https://a.example", "preview": {"previewurl": THUMBNAIL}, "previewenabled": true},
            ]))),
            None
        );
        let preview = select_preview(&links(json!([
            {"url": "https://a.example", "preview": {"description": "D", "previewurl": THUMBNAIL, "previewmeta": {"height": 160, "width": 320}}, "previewenabled": true},
        ])))
        .unwrap();
        assert_eq!(preview.title, None);
        assert_eq!(preview.image_url.as_deref(), Some(THUMBNAIL));
        assert_eq!(
            (preview.image_width, preview.image_height),
            (Some(320), Some(160))
        );
    }

    #[test]
    fn reads_the_camel_case_meta_and_null_meta() {
        let preview = select_preview(&links(json!([
            {"url": "https://a.example", "preview": {"title": "A", "previewurl": THUMBNAIL, "previewMetadata": {"height": 10, "width": 20}}, "previewenabled": true},
        ])))
        .unwrap();
        assert_eq!(
            (preview.image_width, preview.image_height),
            (Some(20), Some(10))
        );
        let second = select_preview(&links(json!([
            {"url": "https://b.example", "preview": {"title": "B", "description": "D", "previewmeta": null}, "previewenabled": true},
        ])))
        .unwrap();
        assert_eq!(second.image_width, None);
    }

    fn linked_record(body_html: &str, links_json: Value, attachments_json: Value) -> MessageRecord {
        MessageRecord {
            body_html: body_html.to_owned(),
            links_json: links(links_json),
            attachments_json: attachments_json.to_string(),
            ..demo_record()
        }
    }

    fn video_link_entry(previewenabled: Value) -> Value {
        json!([{
            "@type": HYPERLINK_TYPE,
            "itemid": "0",
            "url": "https://www.youtube.com/watch?v=video_id_01",
            "preview": {"title": "Sample video", "description": "1K views", "previewurl": THUMBNAIL},
            "previewenabled": previewenabled,
        }])
    }

    fn unfurl_card(id: &str, teams_app_id: Option<&str>) -> Value {
        let content = json!({
            "type": "AdaptiveCard",
            "version": "1.5",
            "body": [
                {"type": "Media", "sources": [{"mimeType": "video/mp4", "url": "https://www.youtube.com/watch?v=video_id_01"}]},
                {"type": "TextBlock", "text": "Sample video"},
                {"type": "TextBlock", "text": "Sample channel"},
            ],
            "actions": [{"type": "Action.OpenUrl", "title": "Open", "url": "https://www.youtube.com/watch?v=video_id_01"}],
        });
        json!([{
            "content_type": "application/vnd.microsoft.card.adaptive",
            "name": null,
            "url": null,
            "text": null,
            "id": id,
            "content": content.to_string(),
            "teams_app_id": teams_app_id,
        }])
    }

    const VIDEO_BODY: &str = "<p><a href=\"https://www.youtube.com/watch?v=video_id_01\">https://www.youtube.com/watch?v=video_id_01</a></p>";

    #[test]
    fn a_video_link_with_its_unfurl_card_shows_only_the_card() {
        let teams_sent = linked_record(
            VIDEO_BODY,
            video_link_entry(json!(false)),
            unfurl_card("app-preview-card-1", None),
        );
        assert_eq!(link_preview(&teams_sent), None);
        let flagged_on = linked_record(
            VIDEO_BODY,
            video_link_entry(json!(true)),
            unfurl_card(
                "74d20c7f34aa4a7f",
                Some("4623dd0c-d55c-4c95-9290-ad31619b577a"),
            ),
        );
        assert_eq!(link_preview(&flagged_on), None);
        let by_card_id = linked_record(
            VIDEO_BODY,
            video_link_entry(json!(true)),
            unfurl_card("app-preview-card-2", None),
        );
        assert_eq!(link_preview(&by_card_id), None);
        let cards = crate::stored::adaptive_cards(&flagged_on);
        assert_eq!(cards.len(), 1);
    }

    #[test]
    fn a_video_link_without_a_card_keeps_its_preview() {
        let record = linked_record(VIDEO_BODY, video_link_entry(json!(true)), json!([]));
        let preview = link_preview(&record).unwrap();
        assert_eq!(preview.domain(), "youtube.com");
        let missing_flag = linked_record(VIDEO_BODY, video_link_entry(Value::Null), json!([]));
        assert_eq!(link_preview(&missing_flag), None);
    }

    #[test]
    fn preview_matching_skips_entries_for_other_urls() {
        let preview = |url: &str, title: &str| {
            json!({
                "url": url,
                "preview": {"title": title, "description": "Preview"},
                "previewenabled": true,
            })
        };
        let body = "<p><a href=\"https://a.example/Reports/Q1\">report</a></p>";
        let multiple = linked_record(
            body,
            json!([
                preview("https://other.example/Unrelated", "Wrong"),
                preview("https://a.example/Reports/Q1", "Right"),
            ]),
            json!([]),
        );
        assert_eq!(
            link_preview(&multiple).unwrap().title.as_deref(),
            Some("Right")
        );

        let mismatched = linked_record(
            body,
            json!([preview("https://other.example/Unrelated", "Wrong")]),
            json!([]),
        );
        assert_eq!(link_preview(&mismatched), None);

        let matching = linked_record(
            body,
            json!([preview("https://a.example/Reports/Q1", "Right")]),
            json!([]),
        );
        assert!(link_preview(&matching).is_some());
    }

    #[test]
    fn only_the_first_link_of_the_message_gets_a_preview() {
        let body = "<p><a href=\"https://other.example/\">other</a> <a href=\"https://www.youtube.com/watch?v=video_id_01\">video</a></p>";
        let record = linked_record(body, video_link_entry(json!(true)), json!([]));
        assert_eq!(link_preview(&record), None);
        assert!(same_link("https://A.example/x/", "https://a.example/x"));
    }

    #[test]
    fn a_removed_preview_is_not_shown() {
        assert_eq!(
            select_preview(&links(json!([
                {"url": "https://a.example", "preview": {"title": "A"}, "previewenabled": false},
            ]))),
            None
        );
    }

    #[test]
    fn images_outside_the_preview_service_are_dropped() {
        assert_eq!(
            select_preview(&links(json!([
                {"url": "https://a.example", "preview": {"previewurl": "https://evil.example/i.png"}},
            ]))),
            None
        );
    }

    #[test]
    fn garbage_and_empty_lists_have_no_preview() {
        assert_eq!(select_preview("[]"), None);
        assert_eq!(select_preview(""), None);
        assert_eq!(select_preview("{}"), None);
        assert_eq!(select_preview("[{\"url\": 3}]"), None);
    }

    #[test]
    fn the_domain_shown_is_the_one_the_link_opens() {
        let preview = |url: &str| LinkPreview {
            url: url.to_owned(),
            title: None,
            description: None,
            image_url: None,
            image_width: None,
            image_height: None,
        };
        assert_eq!(
            preview("https://evil.example\\@login.microsoftonline.com/").domain(),
            "evil.example"
        );
        assert_eq!(
            preview("https://user@www.contoso.com:8443/a").domain(),
            "contoso.com"
        );
        assert!(!is_public_link("https://0x7f.1/"));
    }

    #[test]
    fn internal_and_private_hosts_are_skipped() {
        for url in [
            "https://contoso.sharepoint.com/a",
            "https://contoso-my.sharepoint.com/a",
            "https://onedrive.com/a",
            "https://1drv.ms/a",
            "https://teams.microsoft.com/l/x",
            "https://teams.cloud.microsoft/x",
            "https://teams.live.com/x",
            "https://www.office.com/x",
            "https://m365.microsoft365.com/x",
            "https://localhost/x",
            "https://intranet/x",
            "http://192.168.1.2/x",
            "http://127.0.0.1:8080/x",
            "ftp://a.example/x",
            "mailto:a@b.example",
        ] {
            assert!(!is_public_link(url), "{url}");
        }
        for url in [
            "https://github.com/rust-lang/rust",
            "http://a.example:8080/x",
            "https://notsharepoint.com/x",
            "https://user@example.org/x",
        ] {
            assert!(is_public_link(url), "{url}");
        }
    }

    #[test]
    fn finds_the_first_public_anchor_in_html() {
        let html = "<p><a href=\"https://contoso.sharepoint.com/x\">f</a> \
                    <a href=\"https://a.example/?q=1&amp;r=2\">a</a> <a href=\"https://b.example\">b</a></p>";
        assert_eq!(
            first_draft_link(html).as_deref(),
            Some("https://a.example/?q=1&r=2")
        );
        assert_eq!(first_draft_link("<p>no link</p>"), None);
        assert_eq!(
            first_draft_link(
                "<pre><code>curl https://a.example</code></pre><p><code>https://b.example</code></p>"
            ),
            None
        );
        assert_eq!(
            first_draft_link("<p><code>https://a.example</code> see https://b.example.</p>")
                .as_deref(),
            Some("https://b.example")
        );
    }

    #[test]
    fn outgoing_json_reads_back_as_the_same_preview() {
        let preview = LinkPreview {
            url: "https://github.com/rust-lang/rust".into(),
            title: Some("Rust".into()),
            description: Some("Empowering".into()),
            image_url: Some(THUMBNAIL.into()),
            image_width: Some(320),
            image_height: Some(160),
        };
        let json: Value = serde_json::from_str(&preview.links_json()).unwrap();
        assert_eq!(json[0]["@type"], HYPERLINK_TYPE);
        assert_eq!(json[0]["itemid"], "0");
        assert_eq!(json[0]["previewenabled"], true);
        assert_eq!(json[0]["preview"]["previewurl"], THUMBNAIL);
        assert_eq!(select_preview(&preview.links_json()), Some(preview));
    }

    #[test]
    fn info_without_title_or_usable_image_makes_no_preview() {
        let info = LinkInfo {
            url: "https://a.example".into(),
            description: Some("only text".into()),
            thumbnail: Some("https://evil.example/i.png".into()),
            ..LinkInfo::default()
        };
        assert_eq!(LinkPreview::from_info("https://a.example", &info), None);
    }

    #[test]
    fn deleted_messages_show_no_preview() {
        let record = MessageRecord {
            deleted: true,
            body_html: "<p><a href=\"https://a.example\">a</a></p>".to_owned(),
            links_json: links(
                json!([{"url": "https://a.example", "preview": {"title": "A", "description": "D"}, "previewenabled": true}]),
            ),
            ..MessageRecord::default()
        };
        assert_eq!(link_preview(&record), None);
    }
}
