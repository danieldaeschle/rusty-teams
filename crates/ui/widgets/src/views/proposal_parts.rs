//! What message and meeting proposals share.

use std::rc::Rc;

use app_ui_kit::spoken::SpokenControl as _;
use chrono::{DateTime, Utc};
use gpui_kit::*;
use teams_core::MentionInput;

use crate::agent_api::ProposalEntry;
#[cfg(any(test, feature = "test-support"))]
use crate::agent_api::{ProposalPicture, body::body_blocks};
use crate::i18n::{tr, tr_with};
use crate::theme;

pub const BUTTON_HEIGHT: f32 = 28.;

pub const BUTTON_RADIUS: f32 = 7.;

pub type CardAction = Rc<dyn Fn(&mut Window, &mut App)>;

pub fn duration_label(minutes: u32) -> String {
    let (hours, rest) = ((minutes / 60).to_string(), (minutes % 60).to_string());
    match (minutes / 60, minutes % 60) {
        (0, _) => tr_with("proposal.duration_minutes", &[("minutes", &rest)]),
        (_, 0) => tr_with("proposal.duration_hours", &[("hours", &hours)]),
        _ => tr_with(
            "proposal.duration_hours_minutes",
            &[("hours", &hours), ("minutes", &rest)],
        ),
    }
}

pub fn age_label(created_at: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let minutes = (now - created_at).num_minutes().max(0);
    match minutes {
        0 => tr("proposal.just_now"),
        1..=59 => tr_with("proposal.minutes_ago", &[("count", &minutes.to_string())]),
        60..=1439 => tr_with(
            "proposal.hours_ago",
            &[("count", &(minutes / 60).to_string())],
        ),
        _ => tr_with(
            "proposal.days_ago",
            &[("count", &(minutes / 1440).to_string())],
        ),
    }
}

pub fn card_button(
    id: &'static str,
    label: impl Into<SharedString>,
    background: Hsla,
    color: Hsla,
    action: CardAction,
) -> Stateful<Div> {
    let label = label.into();
    div()
        .id(id)
        .button_named(label.clone())
        .h(px(BUTTON_HEIGHT))
        .px(px(12.))
        .flex()
        .items_center()
        .rounded(px(BUTTON_RADIUS))
        .cursor_pointer()
        .text_size(theme::text_small())
        .font_weight(FontWeight::SEMIBOLD)
        .bg(background)
        .text_color(color)
        .hover(|button| button.opacity(0.85))
        .child(label)
        .on_press(move |_, window, cx| action(window, cx))
}

pub fn picture_files(entry: &ProposalEntry) -> Vec<(String, Vec<u8>)> {
    entry
        .images
        .iter()
        .map(|picture| (picture.name.clone(), picture.bytes.to_vec()))
        .collect()
}

pub fn mentions(entry: &ProposalEntry) -> Vec<MentionInput> {
    entry
        .proposal
        .mentions
        .iter()
        .map(|mention| MentionInput::user(&mention.user_id, &mention.name))
        .collect()
}

#[cfg(any(test, feature = "test-support"))]
pub fn sample_png(side: u32, padded_to: usize) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::RgbaImage::new(side, side)
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    if bytes.len() < padded_to {
        bytes.resize(padded_to, 0);
    }
    bytes
}

#[cfg(any(test, feature = "test-support"))]
pub fn sample_entry(text: &str, mentions: &[(&str, &str)], images: &[Vec<u8>]) -> ProposalEntry {
    ProposalEntry {
        body: std::sync::Arc::new(body_blocks(text, &[])),
        message_bodies: Vec::new(),
        mention_labels: Vec::new(),
        proposal: mcp::Proposal {
            id: "p1".to_owned(),
            conversation_id: "c1".to_owned(),
            reply_to_message_id: None,
            subject: None,
            text: text.to_owned(),
            send_at: None,
            forward: None,
            messages: Vec::new(),
            importance: Default::default(),
            gif: None,
            mentions: mentions
                .iter()
                .map(|(user_id, name)| mcp::ProposalMention {
                    user_id: (*user_id).to_owned(),
                    name: (*name).to_owned(),
                })
                .collect(),
            images: Vec::new(),
            files: Vec::new(),
            free_writing_ask: None,
            agent: None,
            writer: None,
            session_id: None,
            created_at: Utc::now(),
            direct: false,
        },
        images: images
            .iter()
            .enumerate()
            .map(|(index, bytes)| ProposalPicture {
                name: format!("image-{index}.png"),
                path: None,
                bytes: std::sync::Arc::new(bytes.clone()),
                thumbnail: None,
            })
            .collect(),
        status: crate::agent_api::ProposalStatus::Pending,
    }
}
