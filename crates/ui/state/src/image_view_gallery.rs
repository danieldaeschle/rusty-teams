use std::path::PathBuf;
use std::rc::Rc;

use crate::channel_files::DownloadSource;
use app_base::format::Zone;
use chrono::{DateTime, NaiveDate, Utc};
use gpui_kit::{App, Window};
use teams_core::{FileCard, ImageRef};

use crate::format;
use crate::rows::{MessageRow, Row};

#[derive(Debug, Clone, PartialEq)]
pub struct GalleryItem {
    pub message_key: String,
    pub image: ImageRef,
    pub sender_id: Option<String>,
    pub author: String,
    pub time: String,
    pub caption: String,
}

#[derive(Clone)]
pub struct ViewerRequest {
    pub conversation_id: String,
    pub conversation_title: String,
    pub items: Vec<GalleryItem>,
    pub index: usize,
    /// Set when the only item is a picture file; the viewer downloads it itself.
    pub file: Option<PictureFile>,
}

/// A picture stored in OneDrive or SharePoint. Its gallery item holds the thumbnail.
#[derive(Clone)]
pub struct PictureFile {
    pub card: FileCard,
    pub source: DownloadSource,
    /// Saves the file to the Downloads folder.
    pub download: Rc<dyn Fn(&mut Window, &mut App)>,
}

/// A chat video clip that is already on disk, ready for the in-app player.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoClipRequest {
    pub path: PathBuf,
    pub thumbnail_url: Option<String>,
    pub conversation_title: String,
    pub sender_id: Option<String>,
    pub author: String,
    pub time: String,
    pub caption: String,
    pub declared_size: Option<(u32, u32)>,
}

#[derive(Clone)]
pub enum MediaViewerRequest {
    Image(ViewerRequest),
    Video(VideoClipRequest),
}

pub fn caption_of(row: &MessageRow) -> String {
    row.blocks
        .iter()
        .filter_map(|block| block.markdown())
        .collect::<Vec<_>>()
        .join(" ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn viewer_time_label(time: DateTime<Utc>, today: NaiveDate, offset: impl Into<Zone>) -> String {
    let offset = offset.into();
    let label = format::post_time_label(time, today, offset);
    if offset.at(time).date_naive() == today {
        app_base::ui_locale::tr_with("state.viewer.today_time", &[("time", &label)])
    } else {
        label
    }
}

pub fn collect_gallery(
    rows: &[Row],
    today: NaiveDate,
    offset: impl Into<Zone>,
) -> Vec<GalleryItem> {
    let offset = offset.into();
    rows.iter()
        .flat_map(Row::messages)
        .filter(|message| !message.deleted)
        .flat_map(|message| {
            let caption = caption_of(message);
            let time = viewer_time_label(message.created_at, today, offset);
            let pictures = message
                .images
                .iter()
                .filter(|image| image.video_url().is_none());
            pictures.map(move |image| GalleryItem {
                message_key: message.key.clone(),
                image: image.clone(),
                sender_id: message.sender_id.clone(),
                author: message.author.clone(),
                time: time.clone(),
                caption: caption.clone(),
            })
        })
        .collect()
}

pub fn position_of(items: &[GalleryItem], message_key: &str, url: &str) -> Option<usize> {
    items
        .iter()
        .position(|item| item.message_key == message_key && item.image.url == url)
}

/// What the video player shows around the clip `image` of message `message_key`, which is
/// downloaded to `path`. `None` once the message is gone.
pub fn video_clip_request(
    rows: &[Row],
    message_key: &str,
    image: &ImageRef,
    path: PathBuf,
    conversation_title: String,
    today: NaiveDate,
    offset: impl Into<Zone>,
) -> Option<VideoClipRequest> {
    let message = rows
        .iter()
        .flat_map(Row::messages)
        .find(|message| message.key == message_key && !message.deleted)?;
    Some(VideoClipRequest {
        path,
        thumbnail_url: Some(image.url.clone()),
        conversation_title,
        sender_id: message.sender_id.clone(),
        author: message.author.clone(),
        time: viewer_time_label(message.created_at, today, offset),
        caption: caption_of(message),
        declared_size: image.width.zip(image.height),
    })
}

#[cfg(test)]
mod tests {
    use chrono::FixedOffset;
    use std::collections::HashMap;

    use chrono::TimeZone;
    use store::MessageRecord;

    use super::*;
    use crate::rows::{MeetingInfo, RowContext, message_row};
    use crate::translation::TranslationContext;

    fn offset() -> FixedOffset {
        FixedOffset::east_opt(0).unwrap()
    }

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 10, 7).unwrap()
    }

    fn context() -> RowContext {
        RowContext {
            offset: offset().into(),
            today: today(),
            my_user_id: None,
            names: HashMap::new(),
            pending_reactions: HashMap::new(),
            card_overrides: HashMap::new(),
            translation: TranslationContext::default(),
            skin_tone: 0,
            meeting: MeetingInfo::default(),
            retention_until: None,
            restorable: Default::default(),
        }
    }

    fn record(id: &str, day: u32, body_html: &str) -> MessageRecord {
        MessageRecord {
            conversation_id: "c".into(),
            message_id: id.into(),
            reply_to_id: None,
            sender_id: Some("u".into()),
            sender_name: Some("Mara".into()),
            sender_application_id: None,
            links_json: "[]".to_owned(),
            created_at: Utc.with_ymd_and_hms(2026, 10, day, 13, 40, 0).unwrap(),
            edited_at: None,
            deleted: false,
            body_html: body_html.to_owned(),
            attachments_json: "[]".into(),
            reactions_json: "[]".into(),
            mentions_json: "[]".into(),
            subject: None,
            call_event_json: None,
            importance: Default::default(),
            shared_in_main: false,
        }
    }

    fn rows(records: &[MessageRecord]) -> Vec<Row> {
        records
            .iter()
            .map(|record| Row::Message(Box::new(message_row(record, &context()))))
            .collect()
    }

    #[test]
    fn images_come_in_message_order_and_skip_text_only_and_deleted_messages() {
        let mut deleted = record("d", 7, "<img src=\"https://x/deleted\">");
        deleted.deleted = true;
        let records = [
            record(
                "a",
                6,
                "<p>first</p><img src=\"https://x/one\"><img src=\"https://x/two\">",
            ),
            record("b", 6, "<p>no image</p>"),
            deleted,
            record("c", 7, "<img src=\"https://x/three\">"),
        ];
        let items = collect_gallery(&rows(&records), today(), offset());
        let urls: Vec<&str> = items.iter().map(|item| item.image.url.as_str()).collect();
        assert_eq!(urls, ["https://x/one", "https://x/two", "https://x/three"]);
        assert_eq!(items[0].message_key, "a");
        assert_eq!(items[2].message_key, "c");
    }

    #[test]
    fn items_carry_author_caption_and_time() {
        let records = [
            record(
                "a",
                6,
                "<p>Release   notes</p><p>second line</p><img src=\"https://x/one\">",
            ),
            record("b", 7, "<img src=\"https://x/two\">"),
        ];
        let items = collect_gallery(&rows(&records), today(), offset());
        assert_eq!(items[0].author, "Mara");
        assert_eq!(items[0].caption, "Release notes second line");
        assert_eq!(items[0].time, "Yesterday 13:40");
        assert_eq!(items[1].caption, "");
        assert_eq!(items[1].time, "Today 13:40");
    }

    #[test]
    fn teams_gateway_clips_show_in_the_message_but_stay_out_of_the_gallery() {
        let object = |id: &str, view: &str| {
            format!("https://eu-prod.asyncgw.teams.microsoft.com/v1/objects/{id}/views/{view}")
        };
        let body = format!(
            r#"<img src="{}"><video src="{}" itemtype="http://schema.skype.com/AMSVideo"></video><img src="{}"><video src="{}" itemtype="http://schema.skype.com/AMSVideo"></video>"#,
            object("p1", "imgo"),
            object("c1", "video"),
            object("p2", "imgo"),
            object("c2", "video"),
        );
        let rows = rows(&[record("a", 7, &body)]);
        let shown: Vec<&str> = rows
            .iter()
            .flat_map(Row::messages)
            .flat_map(|message| &message.images)
            .map(|image| image.url.as_str())
            .collect();
        assert_eq!(
            shown,
            [
                object("p1", "imgo"),
                object("c1", "thumbnail"),
                object("p2", "imgo"),
                object("c2", "thumbnail"),
            ]
        );
        let items = collect_gallery(&rows, today(), offset());
        let urls: Vec<&str> = items.iter().map(|item| item.image.url.as_str()).collect();
        assert_eq!(urls, [object("p1", "imgo"), object("p2", "imgo")]);
    }

    #[test]
    fn position_matches_message_and_url() {
        let records = [
            record("a", 6, "<img src=\"https://x/one\">"),
            record("b", 6, "<img src=\"https://x/one\">"),
        ];
        let items = collect_gallery(&rows(&records), today(), offset());
        assert_eq!(position_of(&items, "b", "https://x/one"), Some(1));
        assert_eq!(position_of(&items, "a", "https://x/one"), Some(0));
        assert_eq!(position_of(&items, "a", "https://x/other"), None);
    }

    #[test]
    fn a_clip_request_carries_its_message_details_and_poster() {
        let mut deleted = record("d", 7, "<p>gone</p>");
        deleted.deleted = true;
        let rows = rows(&[record("a", 6, "<p>Watch   this</p>"), deleted]);
        let clip = ImageRef {
            id: "c1".into(),
            url: "https://x/c1/thumbnail".into(),
            width: Some(720),
            height: Some(1280),
            alt: None,
        };
        let request = |key: &str| {
            video_clip_request(
                &rows,
                key,
                &clip,
                PathBuf::from("/cache/c1"),
                "Design".into(),
                today(),
                offset(),
            )
        };
        assert_eq!(
            request("a"),
            Some(VideoClipRequest {
                path: PathBuf::from("/cache/c1"),
                thumbnail_url: Some("https://x/c1/thumbnail".into()),
                conversation_title: "Design".into(),
                sender_id: Some("u".into()),
                author: "Mara".into(),
                time: "Yesterday 13:40".into(),
                caption: "Watch this".into(),
                declared_size: Some((720, 1280)),
            })
        );
        assert_eq!(request("d"), None);
        assert_eq!(request("missing"), None);
    }
}
