use chrono::{DateTime, Local, Utc};
use teams_core::{Draft, FileKind, FileReference, ScheduledDraft, html_to_spans};

use crate::outgoing::{Outgoing, OutgoingFile, ReplyPreview};
use crate::pending_rows::pending_row;
use crate::rows::{Delivery, MessageRow, ScheduledState};
use crate::schedule_time::describe;
use crate::scheduled::{conversation_of, thread_root_of};

pub const SCHEDULED_KEY_PREFIX: &str = "scheduled-";

pub fn scheduled_key(draft_id: &str) -> String {
    format!("{SCHEDULED_KEY_PREFIX}{draft_id}")
}

pub fn draft_key(draft: &ScheduledDraft) -> &str {
    if draft.id.is_empty() {
        &draft.client_message_id
    } else {
        &draft.id
    }
}

pub fn draft_id_of(key: &str) -> Option<&str> {
    key.strip_prefix(SCHEDULED_KEY_PREFIX)
}

pub fn scheduled_outgoing(draft: &ScheduledDraft) -> Outgoing {
    let record = teams_core::scheduled_draft_record(draft);
    let replies = record
        .as_ref()
        .map(teams_core::quotes)
        .unwrap_or_default()
        .into_iter()
        .map(|quote| ReplyPreview {
            message_id: quote.message_id,
            author: quote.sender_name.unwrap_or_default(),
            excerpt: quote.preview,
        })
        .collect();
    let files = record
        .as_ref()
        .map(teams_core::attachments)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|attachment| {
            let content_url = attachment.url?;
            let name = attachment.name?;
            let attachment_id = attachment.id.filter(|id| !id.is_empty())?;
            Some(OutgoingFile {
                kind: FileKind::from_name(&name),
                size: attachment.size.unwrap_or(0),
                name: name.clone(),
                reference: FileReference {
                    attachment_id,
                    content_url,
                    name,
                },
                uploaded: None,
                access: None,
            })
        })
        .collect();
    let (draft, mentions) = record
        .map(|record| crate::rows::message_draft_with_mentions(&record))
        .unwrap_or_else(|| {
            (
                Draft::from_spans(&html_to_spans(&draft.html)).trimmed(),
                Vec::new(),
            )
        });
    Outgoing {
        banner: None,
        draft,
        subject: None,
        mentions,
        replies,
        edit: None,
        images: Vec::new(),
        files,
        link_preview: None,
        importance: Default::default(),
        share_in_main: false,
        limit_replies: false,
        cross_post_channels: Vec::new(),
        cards: Vec::new(),
    }
}

pub fn is_visible(draft: &ScheduledDraft, now: DateTime<Utc>) -> bool {
    draft.delivery_state.is_some() || draft.send_at > now
}

pub fn scheduled_label(send_at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    describe(send_at.with_timezone(&Local), now.with_timezone(&Local))
}

pub fn scheduled_rows(
    drafts: &[ScheduledDraft],
    inner_thread_id: &str,
    conversation_id: &str,
    my_user_id: Option<&str>,
    now: DateTime<Utc>,
    change_failed: impl Fn(&str) -> bool,
) -> Vec<MessageRow> {
    rows_where(
        drafts,
        |draft| draft.inner_thread_id == inner_thread_id,
        conversation_id,
        my_user_id,
        now,
        change_failed,
    )
}

pub fn scheduled_feed_rows(
    drafts: &[ScheduledDraft],
    conversation_id: &str,
    my_user_id: Option<&str>,
    now: DateTime<Utc>,
    change_failed: impl Fn(&str) -> bool,
) -> Vec<MessageRow> {
    rows_where(
        drafts,
        |draft| conversation_of(&draft.inner_thread_id) == conversation_id,
        conversation_id,
        my_user_id,
        now,
        change_failed,
    )
}

fn rows_where(
    drafts: &[ScheduledDraft],
    keep: impl Fn(&ScheduledDraft) -> bool,
    conversation_id: &str,
    my_user_id: Option<&str>,
    now: DateTime<Utc>,
    change_failed: impl Fn(&str) -> bool,
) -> Vec<MessageRow> {
    let mut shown: Vec<&ScheduledDraft> = drafts
        .iter()
        .filter(|draft| keep(draft) && is_visible(draft, now))
        .collect();
    shown.sort_by_key(|draft| draft.send_at);
    shown
        .into_iter()
        .map(|draft| {
            let state = if change_failed(draft_key(draft)) {
                ScheduledState::ChangeFailed
            } else if draft.delivery_state.is_some() {
                ScheduledState::DeliveryFailed
            } else {
                ScheduledState::Waiting
            };
            let mut row = pending_row(
                scheduled_key(draft_key(draft)),
                conversation_id.to_owned(),
                my_user_id.map(str::to_owned),
                draft.send_at,
                &scheduled_outgoing(draft),
                Delivery::Scheduled(state),
            );
            row.time = app_base::ui_locale::tr_with(
                "state.scheduled.row_time",
                &[("when", &scheduled_label(draft.send_at, now))],
            );
            if let Some(record) = teams_core::scheduled_draft_record(draft) {
                row.images = teams_core::images(&record);
                if !row.images.is_empty() {
                    let spans = teams_core::html_to_spans(&record.body_html);
                    row.blocks = crate::render::layout_message_blocks(&spans);
                    row.jumbo = None;
                }
            }
            row.reply_root = thread_root_of(&draft.inner_thread_id).map(str::to_owned);
            row
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use chrono::{Duration, TimeZone};

    use super::*;

    fn now() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 10, 9, 10, 0, 0).unwrap()
    }

    fn draft(id: &str, thread: &str, minutes_ahead: i64, failed: bool) -> ScheduledDraft {
        ScheduledDraft {
            id: id.to_owned(),
            client_message_id: format!("c{id}"),
            inner_thread_id: thread.to_owned(),
            send_at: now() + Duration::minutes(minutes_ahead),
            html: format!("<p>text {id}</p>"),
            properties: serde_json::json!({}),
            delivery_state: failed.then(|| "failed".to_owned()),
        }
    }

    fn rows(drafts: &[ScheduledDraft], thread: &str, failed: Option<&str>) -> Vec<MessageRow> {
        scheduled_rows(drafts, thread, "chat", Some("me"), now(), |id| {
            failed == Some(id)
        })
    }

    #[test]
    fn only_drafts_of_the_open_thread_show_sorted_by_time() {
        let drafts = [
            draft("late", "chat", 120, false),
            draft("other", "other-chat", 30, false),
            draft("soon", "chat", 30, false),
            draft("reply", "chan;messageid=m1", 30, false),
        ];
        let keys: Vec<_> = rows(&drafts, "chat", None)
            .into_iter()
            .map(|row| row.key)
            .collect();
        assert_eq!(keys, ["scheduled-soon", "scheduled-late"]);
        let replies = rows(&drafts, "chan;messageid=m1", None);
        assert_eq!(replies.len(), 1);
    }

    #[test]
    fn feed_rows_cover_posts_and_replies_of_the_channel_only() {
        let drafts = [
            draft("post", "chan", 60, false),
            draft("reply", "chan;messageid=m1", 30, false),
            draft("elsewhere", "other;messageid=m1", 30, false),
        ];
        let shown = scheduled_feed_rows(&drafts, "chan", Some("me"), now(), |_| false);
        let roots: Vec<_> = shown
            .iter()
            .map(|row| (row.key.as_str(), row.reply_root.as_deref()))
            .collect();
        assert_eq!(
            roots,
            [("scheduled-reply", Some("m1")), ("scheduled-post", None)]
        );
    }

    #[test]
    fn a_passed_time_hides_the_draft_unless_delivery_failed() {
        let drafts = [
            draft("gone", "chat", -1, false),
            draft("stuck", "chat", -1, true),
        ];
        let shown = rows(&drafts, "chat", None);
        assert_eq!(shown.len(), 1);
        assert_eq!(
            shown[0].delivery,
            Delivery::Scheduled(ScheduledState::DeliveryFailed)
        );
    }

    #[test]
    fn a_failed_change_marks_only_its_draft() {
        let drafts = [draft("a", "chat", 30, false), draft("b", "chat", 60, false)];
        let shown = rows(&drafts, "chat", Some("b"));
        assert_eq!(
            shown[0].delivery,
            Delivery::Scheduled(ScheduledState::Waiting)
        );
        assert_eq!(
            shown[1].delivery,
            Delivery::Scheduled(ScheduledState::ChangeFailed)
        );
    }

    #[test]
    fn the_row_is_an_own_bubble_labelled_with_the_send_time() {
        let shown = rows(&[draft("a", "chat", 30, false)], "chat", None);
        assert!(shown[0].own);
        assert!(shown[0].time.starts_with("Scheduled "), "{}", shown[0].time);
        assert!(!shown[0].blocks.is_empty());
        assert_eq!(draft_id_of(&shown[0].key), Some("a"));
    }

    #[test]
    fn the_html_of_a_draft_comes_back_as_an_editable_draft() {
        let mut item = draft("a", "chat", 30, false);
        item.html = "<p>hello <b>there</b></p>".to_owned();
        let outgoing = scheduled_outgoing(&item);
        assert_eq!(outgoing.text(), "hello there");
        assert!(outgoing.draft.to_html().contains("<b>there</b>"));
        assert!(outgoing.edit.is_none() && outgoing.mentions.is_empty());
    }

    #[test]
    fn a_draft_with_mentions_renders_and_restores_them_on_edit() {
        let mut item = draft("m", "chat", 30, false);
        item.html =
            r#"<p>hi <span itemscope="" itemtype="http://schema.skype.com/Mention" itemid="0">Ada</span></p>"#
                .to_owned();
        item.properties = serde_json::json!({
            "mentions": r#"[{"@type":"http://schema.skype.com/Mention","itemid":"0","mri":"8:orgid:ada","mentionType":"person","displayName":"Ada"}]"#
        });
        let outgoing = scheduled_outgoing(&item);
        assert_eq!(outgoing.text(), "hi @Ada");
        assert_eq!(outgoing.mentions.len(), 1);
        assert_eq!(outgoing.mentions[0].text, "Ada");
        assert_eq!(
            outgoing.mentions[0].target,
            teams_core::MentionTarget::User {
                user_id: "ada".to_owned()
            }
        );

        let shown = rows(&[item], "chat", None);
        assert_eq!(shown.len(), 1);
        assert_eq!(
            shown[0].blocks.first().and_then(|block| block.first_line()),
            Some("hi @Ada".to_owned())
        );
    }

    #[test]
    fn a_draft_with_files_restores_files_on_edit() {
        let mut item = draft("f", "chat", 30, false);
        item.html = "<p>see attached</p>".to_owned();
        item.properties = serde_json::json!({
            "files": r#"[{"@type":"http://schema.skype.com/File","version":2,"id":"f1","itemid":"f1","fileName":"plan.docx","fileType":"docx","fileInfo":{"fileUrl":"https://contoso.sharepoint.com/plan.docx"}}]"#
        });
        let outgoing = scheduled_outgoing(&item);
        assert_eq!(outgoing.text(), "see attached");
        assert_eq!(outgoing.files.len(), 1);
        assert_eq!(outgoing.files[0].name, "plan.docx");
        assert_eq!(outgoing.files[0].reference.attachment_id, "f1");
        assert_eq!(
            outgoing.files[0].reference.content_url,
            "https://contoso.sharepoint.com/plan.docx"
        );
    }

    #[test]
    fn a_scheduled_message_shows_its_picture() {
        let mut item = draft("p", "chat", 30, false);
        item.html = r#"<p>look</p><p><img itemtype="http://schema.skype.com/AMSImage" src="https://de-prod.asyncgw.teams.microsoft.com/v1/objects/0-a/views/imgpsh_fullsize" itemid="0-a" alt="image"></p>"#.to_owned();
        let rows = scheduled_rows(&[item], "chat", "chat", Some("me"), now(), |_| false);
        assert_eq!(rows[0].images.len(), 1);
        assert!(rows[0].images[0].url.contains("0-a"));
    }

    #[test]
    fn a_draft_with_a_quoted_reply_restores_replies_on_edit() {
        let mut item = draft("q", "chat", 30, false);
        item.html = r#"<blockquote itemscope="" itemtype="http://schema.skype.com/Reply" itemid="m0001"><strong itemprop="mri" itemid="8:orgid:ada">Ada</strong><p itemprop="preview">original text</p></blockquote><p>my reply</p>"#.to_owned();
        item.properties = serde_json::json!({
            "qtdMsgs": r#"[{"messageId":"m0001","sender":"8:orgid:ada","time":1700000000000}]"#
        });
        let outgoing = scheduled_outgoing(&item);
        assert_eq!(outgoing.text(), "my reply");
        assert_eq!(outgoing.replies.len(), 1);
        assert_eq!(outgoing.replies[0].message_id, "m0001");
        assert_eq!(outgoing.replies[0].author, "Ada");
        assert_eq!(outgoing.replies[0].excerpt, "original text");
    }
}
