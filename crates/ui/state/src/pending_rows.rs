use chrono::{DateTime, Local, Utc};
use teams_core::{FileCard, QuoteInfo};

use crate::outgoing::{Outgoing, OutgoingImage};
use crate::render::{Block, layout_message_blocks};
use crate::rows::{Delivery, LocalImage, MessageRow, Receipt, Series};

fn pending_blocks(outgoing: &Outgoing) -> Vec<Block> {
    let quotes: String = outgoing
        .replies
        .iter()
        .map(|reply| {
            teams_core::quote_html(&QuoteInfo {
                message_id: reply.message_id.clone(),
                preview: reply.excerpt.clone(),
                sender_name: Some(reply.author.clone()),
            })
        })
        .collect();
    if quotes.is_empty() && outgoing.draft.is_blank() && outgoing.images.is_empty() {
        return Vec::new();
    }
    let html = quotes + &outgoing.html();
    layout_message_blocks(&teams_core::html_to_spans(&html))
}

pub fn pending_row(
    key: String,
    conversation_id: String,
    my_user_id: Option<String>,
    created_at: DateTime<Utc>,
    outgoing: &Outgoing,
    delivery: Delivery,
) -> MessageRow {
    MessageRow {
        key,
        conversation_id,
        author: app_base::ui_locale::tr("common.you"),
        sender_id: my_user_id,
        application_id: None,
        created_at,
        series: Series::default(),
        time: app_base::format::clock_label(&created_at.with_timezone(&Local)),
        day_header: None,
        group_day: None,
        blocks: pending_blocks(outgoing),
        mentions_me: false,
        jumbo: (outgoing.replies.is_empty()
            && outgoing.images.is_empty()
            && outgoing.files.is_empty())
        .then(|| teams_core::jumbo_emoji(&outgoing.html()))
        .flatten(),
        edited: false,
        deleted: false,
        expired: false,
        reactions: Vec::new(),
        images: outgoing
            .images
            .iter()
            .filter_map(|image| match image {
                OutgoingImage::Remote(remote) => Some(remote.image_ref()),
                OutgoingImage::Inline(_) => None,
            })
            .collect(),
        local_images: outgoing
            .images
            .iter()
            .filter_map(|image| match image {
                OutgoingImage::Inline(inline) => Some(LocalImage {
                    image: inline.image.clone(),
                    size: inline.dimensions,
                }),
                OutgoingImage::Remote(_) => None,
            })
            .collect(),
        sent_previews: Vec::new(),
        voice_notes: Vec::new(),
        thread: None,
        replied_in: None,
        adaptive_cards: (outgoing.cards.iter())
            .filter_map(crate::app_commands::shown_card)
            .collect(),
        link_preview: outgoing.link_preview.clone(),
        meeting_link: teams_core::meeting_link_in_html(&outgoing.html()),
        files: outgoing
            .files
            .iter()
            .map(|file| FileCard {
                name: file.name.clone(),
                kind: file.kind,
                content_type: None,
                size: Some(file.size),
                open_url: file.reference.content_url.clone(),
            })
            .collect(),
        subject: outgoing.subject.clone(),
        banner: outgoing.banner.clone(),
        importance: outgoing.importance,
        new_marker: false,
        reply_root: None,
        delivery,
        receipt: Receipt::Hidden,
        receipt_label: None,
        own: true,
        forwarded: false,
        bot_notes: None,
        policy_mark: None,
        cross_post: None,
        replies_limited: false,
        email: None,
        translation: None,
        call: None,
    }
}

#[cfg(test)]
mod tests {
    use teams_core::Draft;

    use super::*;
    use crate::outgoing::ReplyPreview;

    #[test]
    fn a_pending_reply_shows_its_quote_before_the_server_echo() {
        let outgoing = Outgoing {
            banner: None,
            draft: Draft::plain("agreed"),
            subject: None,
            mentions: Vec::new(),
            replies: ["message-1", "message-2"]
                .map(|id| ReplyPreview {
                    message_id: id.to_owned(),
                    author: "Grace".to_owned(),
                    excerpt: "earlier".to_owned(),
                })
                .to_vec(),
            edit: None,
            images: Vec::new(),
            files: Vec::new(),
            link_preview: None,
            importance: Default::default(),
            share_in_main: false,
            limit_replies: false,
            cross_post_channels: Vec::new(),
            cards: Vec::new(),
        };
        let row = pending_row(
            "key".to_owned(),
            "chat".to_owned(),
            None,
            Utc::now(),
            &outgoing,
            Delivery::Sending,
        );
        assert!(matches!(
            row.blocks[..],
            [Block::Reply { .. }, Block::Reply { .. }, _]
        ));
    }
}
