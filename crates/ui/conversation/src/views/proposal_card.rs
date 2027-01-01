use std::rc::Rc;
use std::sync::Arc;

use app_ui_kit::render::elements::emoji_text;
use app_ui_kit::render::{blocks_words, hidden_addresses};
use app_ui_kit::spoken::{SpokenControl as _, joined, read_heading, read_text};
use chrono::{DateTime, Utc};
use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use store::Store;
use teams_core::OBJECT_MARK;

use crate::agent_api::{ProposalEntry, ProposalPicture, ProposalStatus, agent_label};
use crate::emoji;
use crate::i18n::{tr, tr_with};
use crate::remote_image::{RemoteImage, RemoteKind, capped, image_source};
use crate::render::{Block, render_blocks_in_full};
use crate::theme;
use crate::views::attachment_tray::{
    Classification, Destination, OutgoingImage, classify, inline_image,
};
use crate::views::composer::{Outgoing, ReplyPreview};
use crate::views::proposal_parts::{
    BUTTON_HEIGHT, BUTTON_RADIUS, CardAction, age_label, card_button, duration_label, mentions,
};
#[cfg(test)]
use crate::views::proposal_parts::{picture_files, sample_entry, sample_png};
use crate::views::scroll_edge::{EdgeTags, ScrollWithEdges, scroll_with_edges};
use crate::views::widgets::icon;

pub const CARD_MARGIN_X: f32 = 20.;
pub const CARD_MARGIN_BOTTOM: f32 = 8.;
const CARD_PADDING: f32 = 12.;
const CARD_RADIUS: f32 = 10.;
const CARD_GAP: f32 = 8.;
const SLIM_BAR_INSET: f32 = 6.;
pub const SLIM_BAR_HEIGHT: f32 = BUTTON_HEIGHT + 2. * SLIM_BAR_INSET;
const BODY_LINE_HEIGHT: f32 = 20.;
const BODY_MAX_LINES: f32 = 12.;
const BODY_MIN_LINES: f32 = 3.;
const BUTTON_GAP: f32 = 8.;
/// Rows of buttons that a long draft leaves room for; more of them scroll.
const BUTTON_ROWS_KEPT: f32 = 3.;
/// What the header, the paddings and the gaps take of the card.
const FRAME_HEIGHT: f32 = 2. * CARD_PADDING + BUTTON_HEIGHT + 2. * CARD_GAP;
const ASKED_LINE_HEIGHT: f32 = 18.;
/// Fits the asked permission in a narrow window; the end of a long reason scrolls.
const ASKED_MAX_HEIGHT: f32 = 3. * ASKED_LINE_HEIGHT;
const QUOTE_BAR_WIDTH: f32 = 2.;
const THUMBNAIL_HEIGHT: f32 = 48.;
const THUMBNAIL_MAX_WIDTH: f32 = 120.;
const THUMBNAIL_RADIUS: f32 = 6.;
const GIF_HEIGHT: f32 = 96.;
const GIF_MAX_WIDTH: f32 = 240.;
pub const PROPOSAL_CARD: &str = "shell/islands/main/proposal-card";
/// The visible part of what will be sent, and all of it.
pub const PROPOSAL_VIEW: &str = "shell/islands/main/proposal-card/view";
pub const PROPOSAL_CONTENT: &str = "shell/islands/main/proposal-card/content";
pub const PROPOSAL_MORE: &str = "shell/islands/main/proposal-card/more";
pub const PROPOSAL_BEFORE: &str = "shell/islands/main/proposal-card/before";
/// The visible part of the write permission that the agent asks for, and all of it.
pub const PROPOSAL_ASKED: &str = "shell/islands/main/proposal-card/asked";
pub const PROPOSAL_ASKED_TEXT: &str = "shell/islands/main/proposal-card/asked-text";
pub const PROPOSAL_MORE_ASKED: &str = "shell/islands/main/proposal-card/more-asked";
pub const PROPOSAL_BEFORE_ASKED: &str = "shell/islands/main/proposal-card/before-asked";
pub const PROPOSAL_MORE_BUTTONS: &str = "shell/islands/main/proposal-card/more-buttons";
pub const PROPOSAL_BEFORE_BUTTONS: &str = "shell/islands/main/proposal-card/before-buttons";
pub const PROPOSAL_THUMBNAILS: &str = "shell/islands/main/proposal-card/thumbnails";
pub const PROPOSAL_PICTURE_ROWS: &str = "shell/islands/main/proposal-card/picture-rows";
pub const PROPOSAL_BUTTON_AREA: &str = "shell/islands/main/proposal-card/button-area";
pub const PROPOSAL_BUTTONS: &str = "shell/islands/main/proposal-card/buttons";

pub type AllowAction = Rc<dyn Fn(u32, &mut Window, &mut App)>;

#[derive(Clone)]
pub struct CardActions {
    /// The home org of the account whose agent wrote the draft.
    pub store: Arc<Store>,
    pub send: CardAction,
    pub edit: CardAction,
    pub discard: CardAction,
    /// `None` where the agent could not write on its own.
    pub allow: Option<AllowAction>,
    pub request_changes: CardAction,
}

/// The open "Request changes" field under a draft.
pub struct FeedbackField {
    pub input: Entity<InputState>,
    pub submit: CardAction,
    pub cancel: CardAction,
}

pub const FREE_WRITING_CHOICES: [u32; 3] = [15, 60, 240];
pub const FREE_WRITING_BAR: &str = "shell/islands/main/free-writing-bar";
pub const REVISION_BAR: &str = "shell/islands/main/revision-bar";
const REVISION_ORIGINAL_MAX_HEIGHT: f32 = 120.;
/// Share of the window a draft card may take.
pub const MAX_HEIGHT_SHARE: f32 = 0.6;
/// What the title bar, the header, a pinned message and the composer need beside the card.
const HEIGHT_KEPT: f32 = 300.;

pub fn max_height(window_height: f32) -> f32 {
    (window_height * MAX_HEIGHT_SHARE).min((window_height - HEIGHT_KEPT).max(0.))
}

pub fn free_writing_choices(asked: u32) -> Vec<u32> {
    let mut choices: Vec<u32> = FREE_WRITING_CHOICES.to_vec();
    if !choices.contains(&asked) {
        choices.push(asked);
        choices.sort_unstable();
    }
    choices
}

struct FreeWritingOffer {
    asked: Option<Stateful<Div>>,
    chips: Div,
}

fn free_writing_offer(
    store: &Arc<Store>,
    entry: &ProposalEntry,
    allow: Option<AllowAction>,
    cx: &App,
) -> Option<FreeWritingOffer> {
    let allow = allow?;
    let ask = entry.proposal.free_writing_ask.as_ref();
    if ask.is_none() && crate::agent_api::grant_holder(store, &entry.proposal, cx).is_none() {
        return None;
    }
    let agent = agent_label(entry.proposal.agent.as_deref());
    let choices = ask.map_or(FREE_WRITING_CHOICES.to_vec(), |ask| {
        free_writing_choices(ask.minutes)
    });
    let chips = choices.into_iter().map(|minutes| {
        let allow = allow.clone();
        let duration = duration_label(minutes);
        div()
            .id(ElementId::Name(format!("proposal-allow-{minutes}").into()))
            .button_named(format!("{} {duration}", tr("proposal.send_and_allow")))
            .h(px(BUTTON_HEIGHT))
            .px(px(10.))
            .flex()
            .items_center()
            .rounded(px(BUTTON_RADIUS))
            .cursor_pointer()
            .text_size(theme::text_small())
            .bg(theme::surface_raised())
            .text_color(theme::text())
            .hover(|chip| chip.opacity(0.85))
            .child(duration)
            .on_press(move |_, window, cx| allow(minutes, window, cx))
    });
    let asked = ask.map(|ask| {
        let duration = duration_label(ask.minutes);
        let text = if ask.reason.is_empty() {
            tr_with(
                "proposal.free_writing_request",
                &[("agent", agent), ("duration", &duration)],
            )
        } else {
            tr_with(
                "proposal.free_writing_request_reason",
                &[
                    ("agent", agent),
                    ("duration", &duration),
                    ("reason", &ask.reason),
                ],
            )
        };
        read_text("proposal-asked", text)
            .w_full()
            .text_size(theme::text_small())
            .line_height(px(ASKED_LINE_HEIGHT))
            .text_color(theme::text_muted())
            .debug_selector(|| PROPOSAL_ASKED_TEXT.into())
    });
    Some(FreeWritingOffer {
        asked,
        chips: h_flex()
            .ml_auto()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(
                div()
                    .text_size(theme::text_small())
                    .text_color(theme::text_soft())
                    .child(tr("proposal.send_and_allow")),
            )
            .children(chips),
    })
}

fn slim_bar(selector: &'static str, text: String) -> Div {
    h_flex()
        .flex_none()
        .mx(px(CARD_MARGIN_X))
        .mb(px(CARD_MARGIN_BOTTOM))
        .pl(px(CARD_PADDING))
        .pr(px(SLIM_BAR_INSET))
        .h(px(SLIM_BAR_HEIGHT))
        .gap(px(CARD_GAP))
        .items_center()
        .rounded(px(CARD_RADIUS))
        .bg(theme::row_hover())
        .debug_selector(move || selector.into())
        .child(
            read_text(selector, text)
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(theme::text_small())
                .text_color(theme::text_muted()),
        )
}

pub fn free_writing_bar(agent: &str, until: DateTime<Utc>, stop: CardAction) -> Div {
    slim_bar(FREE_WRITING_BAR, free_writing_words(agent, until)).child(card_button(
        "free-writing-stop",
        tr("common.stop"),
        theme::surface_raised(),
        theme::text(),
        stop,
    ))
}

pub fn free_writing_words(agent: &str, until: DateTime<Utc>) -> String {
    let until = crate::format::clock_label(&until.with_timezone(&chrono::Local));
    tr_with(
        "proposal.free_writing",
        &[("agent", agent), ("time", &until)],
    )
}

pub fn revision_words(agent: &str, feedback: &str, reaches_agent: bool) -> String {
    let status_key = match reaches_agent {
        true => "proposal.revision_waiting",
        false => "proposal.revision_unheard",
    };
    tr_with(status_key, &[("agent", agent), ("feedback", feedback)])
}

pub fn revision_bar(
    agent: &str,
    original: &str,
    feedback: &str,
    take_over: Option<CardAction>,
    dismiss: CardAction,
) -> Div {
    let status = revision_words(agent, feedback, take_over.is_none());
    v_flex()
        .flex_none()
        .mx(px(CARD_MARGIN_X))
        .mb(px(CARD_MARGIN_BOTTOM))
        .p(px(CARD_PADDING))
        .gap(px(4.))
        .rounded(px(CARD_RADIUS))
        .bg(theme::row_hover())
        .debug_selector(|| REVISION_BAR.into())
        .child(
            h_flex()
                .w_full()
                .items_center()
                .gap(px(CARD_GAP))
                .child(
                    read_text("revision-status", status)
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted()),
                )
                .children(take_over.map(|take_over| {
                    card_button(
                        "revision-take-over",
                        tr("proposal.write_myself"),
                        theme::surface_raised(),
                        theme::text(),
                        take_over,
                    )
                }))
                .child(dismiss_button(dismiss)),
        )
        .child(
            read_text("revision-original", original.to_owned())
                .w_full()
                .max_h(px(REVISION_ORIGINAL_MAX_HEIGHT))
                .overflow_hidden()
                .text_size(theme::text_body())
                .text_color(theme::text())
                .opacity(0.6),
        )
}

fn dismiss_button(dismiss: CardAction) -> Stateful<Div> {
    div()
        .id("revision-dismiss")
        .button_named(tr("calls.model.dismiss"))
        .size(px(BUTTON_HEIGHT))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(BUTTON_RADIUS))
        .cursor_pointer()
        .hover(|button| button.bg(theme::surface_raised()))
        .child(icon(IconName::Close, 14., theme::text_muted()))
        .on_press(move |_, window, cx| dismiss(window, cx))
}

fn feedback_row(field: &FeedbackField, agent: &str) -> Div {
    h_flex()
        .w_full()
        .items_center()
        .gap(px(8.))
        .debug_selector(|| PROPOSAL_BUTTONS.into())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(Input::new(&field.input).aria_label(tr("proposal.request_changes"))),
        )
        .child(card_button(
            "proposal-feedback-send",
            tr_with("proposal.send_feedback", &[("agent", agent)]),
            theme::accent(),
            theme::on_accent(),
            field.submit.clone(),
        ))
        .child(card_button(
            "proposal-feedback-cancel",
            tr("common.cancel"),
            theme::surface_raised(),
            theme::text(),
            field.cancel.clone(),
        ))
}

fn open_session_available(session_id: &str, cx: &App) -> bool {
    crate::agents::can_open_session(session_id, cx)
}

fn open_session(session_id: &str, _window: &mut Window, cx: &mut App) {
    crate::agents::open_session(session_id, cx);
}

fn inline_flags(pictures: &[ProposalPicture], destination: Destination) -> Vec<bool> {
    let mut inline_used = 0;
    pictures
        .iter()
        .map(|picture| {
            let inline = matches!(
                classify(&picture.name, &picture.bytes, inline_used, destination),
                Classification::Inline(_)
            );
            if inline {
                inline_used += picture.bytes.len() as u64;
            }
            inline
        })
        .collect()
}

pub fn needs_upload(entry: &ProposalEntry, destination: Destination) -> bool {
    inline_flags(&entry.images, destination).contains(&false)
}

pub(crate) fn remote_gif(gif: &store::GifRecord) -> RemoteImage {
    let (width, height) = capped(gif.width, gif.height);
    RemoteImage {
        kind: RemoteKind::Gif,
        url: gif.url.clone(),
        title: gif.title.clone(),
        width,
        height,
    }
}

fn gif_preview(gif: &store::GifRecord) -> Stateful<Div> {
    let width = GIF_HEIGHT * gif.width as f32 / gif.height.max(1) as f32;
    div().id("proposal-gif").picture_named(&gif.title).child(
        img(image_source(&gif.url))
            .w(px(width.min(GIF_MAX_WIDTH)))
            .h(px(GIF_HEIGHT))
            .object_fit(ObjectFit::Contain)
            .rounded(px(THUMBNAIL_RADIUS)),
    )
}

/// Carries only the images the composer would send inline; `needs_upload` tells when others are left.
pub fn outgoing_for(
    entry: &ProposalEntry,
    reply: Option<ReplyPreview>,
    destination: Destination,
    custom_emoji: &[String],
) -> Outgoing {
    let flags = inline_flags(&entry.images, destination);
    let gif = entry.proposal.gif.as_ref().map(remote_gif);
    let images: Vec<OutgoingImage> = entry
        .images
        .iter()
        .zip(&flags)
        .filter(|(_, inline)| **inline)
        .filter_map(|(picture, _)| inline_image(picture.name.clone(), picture.bytes.to_vec()))
        .map(OutgoingImage::Inline)
        .chain(gif.map(OutgoingImage::Remote))
        .collect();
    let mut markdown = entry.proposal.text.trim().to_owned();
    for _ in &images {
        if !markdown.is_empty() {
            markdown.push_str("\n\n");
        }
        markdown.push(OBJECT_MARK);
    }
    Outgoing {
        banner: None,
        draft: emoji::draft_from_markdown(&markdown, custom_emoji),
        subject: entry.proposal.subject.clone(),
        mentions: mentions(entry),
        replies: reply.into_iter().collect(),
        edit: None,
        images,
        files: Vec::new(),
        link_preview: None,
        importance: entry.proposal.importance,
        share_in_main: false,
        limit_replies: false,
        cross_post_channels: Vec::new(),
        cards: Vec::new(),
    }
}

fn thumbnail_size(dimensions: Option<(u32, u32)>) -> (f32, f32) {
    let width = dimensions
        .filter(|(width, height)| *width > 0 && *height > 0)
        .map_or(THUMBNAIL_HEIGHT, |(width, height)| {
            THUMBNAIL_HEIGHT * width as f32 / height as f32
        });
    (
        width
            .clamp(THUMBNAIL_HEIGHT / 2., THUMBNAIL_MAX_WIDTH)
            .round(),
        THUMBNAIL_HEIGHT,
    )
}

trait NamedPicture: StatefulInteractiveElement + Sized {
    fn picture_named(self, name: &str) -> Self {
        let name = match name {
            "" => tr("attachments.kind_image"),
            name => name.to_owned(),
        };
        self.role(Role::Image).aria_label(name)
    }
}

impl NamedPicture for Stateful<Div> {}

fn thumbnail_box(picture: &ProposalPicture) -> Div {
    let thumbnail = picture.thumbnail.as_ref();
    let (width, height) = thumbnail_size(thumbnail.map(|thumbnail| thumbnail.dimensions));
    div()
        .w(px(width))
        .h(px(height))
        .flex_none()
        .overflow_hidden()
        .rounded(px(THUMBNAIL_RADIUS))
        .bg(theme::surface_raised())
        .children(thumbnail.map(|thumbnail| {
            img(ImageSource::from(thumbnail.image.clone()))
                .size_full()
                .object_fit(ObjectFit::Cover)
        }))
}

fn picture_row(index: usize, picture: &ProposalPicture, path: &str) -> Stateful<Div> {
    let file_name = path.rsplit_once(['/', '\\']).map_or(path, |(_, name)| name);
    let size = crate::format::file_size_label(picture.bytes.len() as u64);
    let tooltip = path.to_owned();
    let folder = path
        .strip_suffix(file_name)
        .filter(|folder| !folder.is_empty())
        .map(|folder| {
            div()
                .w_full()
                .truncate()
                .text_ellipsis_start()
                .text_size(theme::text_small())
                .line_height(px(16.))
                .text_color(theme::text_muted())
                .child(folder.to_owned())
        });
    h_flex()
        .id(("proposal-image-row", index))
        .text_reading(joined([path.to_owned(), size.clone()]))
        .w_full()
        .items_center()
        .gap(px(8.))
        .child(thumbnail_box(picture))
        .child(
            div()
                .id(ElementId::Name(format!("proposal-image-{index}").into()))
                .min_w_0()
                .flex_1()
                .child(
                    div()
                        .w_full()
                        .truncate()
                        .text_size(theme::text_body())
                        .line_height(px(BODY_LINE_HEIGHT))
                        .text_color(theme::text())
                        .child(file_name.to_owned()),
                )
                .children(folder)
                .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx)),
        )
        .child(
            div()
                .flex_none()
                .text_size(theme::text_small())
                .text_color(theme::text_muted())
                .child(size),
        )
}

/// Pictures read from a path of this computer. They come first in the card: nothing the agent
/// writes, such as a long subject or text, may hide them from the user who sends them.
fn picture_rows(pictures: &[ProposalPicture]) -> Option<Div> {
    let rows: Vec<Stateful<Div>> = pictures
        .iter()
        .enumerate()
        .filter_map(|(index, picture)| Some(picture_row(index, picture, picture.path.as_deref()?)))
        .collect();
    (!rows.is_empty()).then(|| {
        v_flex()
            .w_full()
            .gap(px(CARD_GAP))
            .debug_selector(|| PROPOSAL_PICTURE_ROWS.into())
            .children(rows)
    })
}

/// Pictures that came with the message itself.
fn thumbnails(pictures: &[ProposalPicture]) -> Option<Div> {
    let boxes: Vec<Stateful<Div>> = pictures
        .iter()
        .enumerate()
        .filter(|(_, picture)| picture.path.is_none())
        .map(|(index, picture)| {
            thumbnail_box(picture)
                .id(("proposal-thumbnail", index))
                .picture_named(&picture.name)
        })
        .collect();
    (!boxes.is_empty()).then(|| {
        h_flex()
            .w_full()
            .flex_wrap()
            .gap(px(CARD_GAP))
            .debug_selector(|| PROPOSAL_THUMBNAILS.into())
            .children(boxes)
    })
}

/// What the card says over its draft, without its age.
pub fn title_words(entry: &ProposalEntry) -> String {
    header_text(entry, Utc::now()).0
}

fn header_text(entry: &ProposalEntry, now: DateTime<Utc>) -> (String, Hsla, Option<String>) {
    let agent = agent_label(entry.proposal.agent.as_deref());
    match &entry.status {
        ProposalStatus::Uploading => (
            if entry.proposal.send_at.is_some() {
                tr("composer.plus.schedule_message")
            } else {
                tr("common.sending")
            },
            theme::accent_text(),
            None,
        ),
        ProposalStatus::Pending => (
            match entry.proposal.subject {
                _ if entry.proposal.forward.is_some() => {
                    tr_with("proposal.proposes_forward", &[("agent", &agent)])
                }
                _ if !entry.proposal.messages.is_empty() => tr_with(
                    "proposal.proposes_messages",
                    &[
                        ("agent", &agent),
                        ("count", &entry.proposal.messages.len().to_string()),
                    ],
                ),
                Some(_) => tr_with("proposal.proposes_post", &[("agent", &agent)]),
                None => tr_with("proposal.proposes_reply", &[("agent", &agent)]),
            },
            theme::accent_text(),
            Some(format!(" - {}", age_label(entry.proposal.created_at, now))),
        ),
        ProposalStatus::Stale { answered_at } => (
            tr_with(
                "proposal.outdated",
                &[
                    ("agent", &agent),
                    ("time", &crate::format::clock_label(answered_at)),
                ],
            ),
            theme::text_muted(),
            None,
        ),
        ProposalStatus::Failed { reason } => (
            tr_with("proposal.could_not_send", &[("reason", reason.as_str())]),
            theme::red_soft(),
            None,
        ),
    }
}

/// One message of the draft, which is read as a whole.
fn body_part(blocks: &[Block], index: usize) -> Stateful<Div> {
    let addresses = hidden_addresses(blocks);
    let lines = [vec![blocks_words(blocks)], addresses].concat();
    v_flex()
        .id(("proposal-body-part", index))
        .w_full()
        .text_reading(lines.join("\n"))
}

/// Who is really mentioned, which a mouse finds in the tooltip of the draft.
fn mentions_reading(mentioned: &str) -> Stateful<Div> {
    div()
        .id("proposal-mentions")
        .absolute()
        .size(px(1.))
        .text_reading(mentioned.to_owned())
}

/// How much of the content a card of this height shows at once.
fn view_height(card: f32) -> f32 {
    let buttons = BUTTON_ROWS_KEPT * (BUTTON_HEIGHT + BUTTON_GAP);
    (card - FRAME_HEIGHT - buttons).clamp(
        BODY_LINE_HEIGHT * BODY_MIN_LINES,
        BODY_LINE_HEIGHT * BODY_MAX_LINES,
    )
}

/// Scrolls from one edge of the card to the other, so that its lines and its scrollbar meet them.
/// The parent takes the padding of the card back with `mx(-CARD_PADDING)`.
fn edge_to_edge(id: SharedString, tags: EdgeTags, content: impl IntoElement) -> ScrollWithEdges {
    scroll_with_edges(id, tags, div().w_full().px(px(CARD_PADDING)).child(content))
}

/// A part of the card as high as its content, which scrolls beyond `max_height`.
fn scrolling_part(
    id: SharedString,
    tags: EdgeTags,
    max_height: f32,
    content: impl IntoElement,
) -> Div {
    v_flex()
        .flex_none()
        .mx(px(-CARD_PADDING))
        .max_h(px(max_height))
        .child(edge_to_edge(id, tags, content))
}

/// Everything that is sent scrolls in one area. The asked permission and the buttons stay below
/// it; the buttons scroll on their own where a small window has no room for all of them.
pub fn render(
    entry: &ProposalEntry,
    quote: Option<String>,
    actions: CardActions,
    feedback: Option<&FeedbackField>,
    now: DateTime<Utc>,
    max_height: Pixels,
    cx: &App,
) -> Div {
    let uploading = entry.status == ProposalStatus::Uploading;
    let stale = matches!(entry.status, ProposalStatus::Stale { .. });
    let failed = matches!(entry.status, ProposalStatus::Failed { .. });
    let (title, title_color, age) = header_text(entry, now);
    let close = actions.discard.clone();
    let header = h_flex()
        .w_full()
        .items_center()
        .gap(px(4.))
        .child(
            h_flex()
                .id("proposal-title")
                .heading_reading(format!("{title}{}", age.as_deref().unwrap_or_default()))
                .flex_1()
                .min_w_0()
                .items_baseline()
                .overflow_hidden()
                .text_size(theme::text_small())
                .child(
                    div()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(title_color)
                        .child(title),
                )
                .children(
                    age.map(|age| div().flex_none().text_color(theme::text_faint()).child(age)),
                ),
        )
        .child(
            div()
                .id("proposal-close")
                .button_named(tr("proposal.discard"))
                .size(px(BUTTON_HEIGHT))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(BUTTON_RADIUS))
                .cursor_pointer()
                .hover(|button| button.bg(theme::surface_raised()))
                .child(icon(IconName::Close, 14., theme::text_muted()))
                .on_press(move |_, window, cx| close(window, cx)),
        );
    let quote = quote.map(|quote| {
        div()
            .id("proposal-quote")
            .text_reading(quote.clone())
            .w_full()
            .truncate()
            .pl(px(8.))
            .border_l(px(QUOTE_BAR_WIDTH))
            .border_color(theme::border_strong())
            .text_size(theme::text_small())
            .text_color(theme::text_muted())
            .child(emoji_text(quote))
    });
    let subject = entry.proposal.subject.clone().map(|subject| {
        read_heading("proposal-subject", subject)
            .w_full()
            .text_size(theme::text_heading())
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme::text_strong())
    });
    let scheduled = entry.proposal.send_at.map(|send_at| {
        let when = crate::scheduled_rows::scheduled_label(send_at, now);
        read_text(
            "proposal-scheduled",
            tr_with("state.scheduled.row_time", &[("when", &when)]),
        )
        .w_full()
        .text_size(theme::text_small())
        .text_color(theme::text_muted())
    });
    let importance =
        super::message_row::importance_header(entry.proposal.importance, true).map(|header| {
            let label = crate::importance::importance_label(entry.proposal.importance);
            header
                .id("proposal-importance")
                .text_reading(label.unwrap_or_default())
        });
    let labels = entry.mention_labels.clone();
    let mentioned = tr_with("proposal.mentions", &[("names", &labels.join(", "))]);
    let documents = entry
        .proposal
        .files
        .iter()
        .enumerate()
        .map(|(index, file)| {
            let name = file.name.clone();
            let size = crate::format::file_size_label(file.bytes.len() as u64);
            let tooltip = file.path.as_ref().unwrap_or(&file.name).clone();
            let folder = file
                .path
                .as_ref()
                .and_then(|path| path.strip_suffix(name.as_str()))
                .map(|folder| {
                    div()
                        .w_full()
                        .truncate()
                        .text_ellipsis_start()
                        .text_size(theme::text_small())
                        .line_height(px(16.))
                        .text_color(theme::text_muted())
                        .child(folder.to_owned())
                });
            h_flex()
                .id(("proposal-file-row", index))
                .text_reading(joined([tooltip.clone(), size.clone()]))
                .w_full()
                .items_center()
                .gap(px(8.))
                .py(px(2.))
                .child(super::file_badge::file_badge(
                    teams_core::FileKind::from_name(&name),
                    22.,
                ))
                .child(
                    div()
                        .id(ElementId::Name(format!("proposal-file-{name}").into()))
                        .min_w_0()
                        .flex_1()
                        .child(
                            div()
                                .w_full()
                                .truncate()
                                .text_color(theme::text())
                                .child(name),
                        )
                        .children(folder)
                        .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx)),
                )
                .child(
                    div()
                        .flex_none()
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted())
                        .child(size),
                )
        });
    let draft = v_flex()
        .id("proposal-draft")
        .w_full()
        .gap(px(CARD_GAP))
        .text_size(theme::text_body())
        .line_height(px(BODY_LINE_HEIGHT))
        .when(stale, |draft| draft.opacity(0.6))
        .children(importance)
        .children(subject)
        .children(documents)
        .when(!entry.message_bodies.is_empty(), |draft| {
            draft.children(
                entry
                    .message_bodies
                    .iter()
                    .enumerate()
                    .map(|(index, blocks)| {
                        let id = format!("proposal-body-{index}");
                        body_part(blocks, index)
                            .when(index > 0, |part| {
                                part.pt(px(CARD_GAP))
                                    .border_t_1()
                                    .border_color(theme::border())
                            })
                            .child(render_blocks_in_full(blocks, &id, cx))
                    }),
            )
        })
        .when(
            entry.message_bodies.is_empty() && !entry.proposal.text.is_empty(),
            |draft| {
                let body = render_blocks_in_full(&entry.body, "proposal-body", cx);
                draft.child(body_part(&entry.body, 0).child(body))
            },
        )
        .children(entry.proposal.gif.as_ref().map(gif_preview))
        .when(!labels.is_empty(), |draft| {
            draft
                .child(mentions_reading(&mentioned))
                .tooltip(move |window, cx| Tooltip::new(mentioned.clone()).build(window, cx))
        });
    let images = thumbnails(&entry.images);
    let read_pictures =
        picture_rows(&entry.images).map(|rows| rows.when(stale, |rows| rows.opacity(0.6)));
    let (asked, allow_chips) = match (!stale && !failed)
        .then(|| free_writing_offer(&actions.store, entry, actions.allow.clone(), cx))
        .flatten()
    {
        Some(offer) => (offer.asked, Some(offer.chips)),
        None => (None, None),
    };
    let asked = asked.filter(|_| feedback.is_none() && !uploading);
    let asked_room = asked.as_ref().map_or(0., |_| ASKED_MAX_HEIGHT + CARD_GAP);
    let view = view_height(f32::from(max_height) - asked_room);
    let least_height = px(FRAME_HEIGHT + view + asked_room + BUTTON_HEIGHT);
    let content = v_flex()
        .w_full()
        .gap(px(CARD_GAP))
        .debug_selector(|| PROPOSAL_CONTENT.into())
        .children(read_pictures)
        .children(quote)
        .children(scheduled)
        .child(draft)
        .children(images);
    let chips_shown = allow_chips.is_some();
    let session = entry
        .proposal
        .session_id
        .clone()
        .filter(|session_id| open_session_available(session_id, cx));
    let buttons = h_flex()
        .w_full()
        .flex_wrap()
        .items_center()
        .gap(px(BUTTON_GAP))
        .debug_selector(|| PROPOSAL_BUTTONS.into())
        .when(!stale, |row| {
            row.child(card_button(
                "proposal-send",
                if failed {
                    tr("common.retry")
                } else if entry.proposal.send_at.is_some() {
                    tr("composer.plus.schedule_message")
                } else {
                    tr("common.send")
                },
                theme::accent(),
                theme::on_accent(),
                actions.send.clone(),
            ))
        })
        // The compose box would lose the time or the forwarded message.
        .when(!entry.proposal.goes_as_it_is(), |row| {
            row.child(card_button(
                "proposal-edit",
                tr("proposal.edit"),
                theme::surface_raised(),
                theme::text(),
                actions.edit.clone(),
            ))
        })
        .child(card_button(
            "proposal-discard",
            tr("proposal.discard"),
            theme::surface_raised(),
            theme::text(),
            actions.discard.clone(),
        ))
        // A draft whose time has passed can only go out with another one, which the agent sets.
        .when(
            !stale && (!failed || entry.proposal.send_at.is_some()),
            |row| {
                row.child(card_button(
                    "proposal-request-changes",
                    tr("proposal.request_changes"),
                    theme::surface_raised(),
                    theme::text(),
                    actions.request_changes.clone(),
                ))
            },
        )
        .children(allow_chips)
        .children(session.map(|session_id| {
            div()
                .id("proposal-open-session")
                .button_named(tr("agents.run.open_session"))
                .when(!chips_shown, |link| link.ml_auto())
                .cursor_pointer()
                .text_size(theme::text_small())
                .text_color(theme::accent_text())
                .child(tr("agents.run.open_session"))
                .on_press(move |_, window, cx| open_session(&session_id, window, cx))
        }));
    // A draft that replaces another one starts at its first line.
    let scroll_id = |part: &str| SharedString::from(format!("{part}-{}", entry.proposal.id));
    let button_area = v_flex()
        .min_h(px(BUTTON_HEIGHT))
        .debug_selector(|| PROPOSAL_BUTTON_AREA.into());
    let button_area = match feedback {
        // Not in a scroll area, which would cut off the focus ring of the field.
        Some(field) => button_area.child(feedback_row(
            field,
            agent_label(entry.proposal.agent.as_deref()),
        )),
        None => button_area.mx(px(-CARD_PADDING)).child(edge_to_edge(
            scroll_id("proposal-buttons"),
            EdgeTags {
                start: PROPOSAL_BEFORE_BUTTONS,
                end: PROPOSAL_MORE_BUTTONS,
            },
            buttons,
        )),
    };
    v_flex()
        .flex_none()
        .max_h(max_height.max(least_height))
        .mx(px(CARD_MARGIN_X))
        .mb(px(CARD_MARGIN_BOTTOM))
        .p(px(CARD_PADDING))
        .gap(px(CARD_GAP))
        .rounded(px(CARD_RADIUS))
        .bg(theme::row_hover())
        .debug_selector(|| PROPOSAL_CARD.into())
        .child(header.flex_none())
        .child(
            scrolling_part(
                scroll_id("proposal-content"),
                EdgeTags {
                    start: PROPOSAL_BEFORE,
                    end: PROPOSAL_MORE,
                },
                view,
                content,
            )
            .debug_selector(|| PROPOSAL_VIEW.into()),
        )
        .children(asked.map(|asked| {
            scrolling_part(
                scroll_id("proposal-asked"),
                EdgeTags {
                    start: PROPOSAL_BEFORE_ASKED,
                    end: PROPOSAL_MORE_ASKED,
                },
                ASKED_MAX_HEIGHT,
                asked,
            )
            .debug_selector(|| PROPOSAL_ASKED.into())
        }))
        .when(!uploading, |card| card.child(button_area))
}

#[cfg(test)]
mod layout_tests;

#[cfg(test)]
mod tests {
    use chrono::{Duration, Utc};
    use teams_core::MentionInput;

    use super::{
        age_label, duration_label, free_writing_choices, needs_upload, outgoing_for, picture_files,
        sample_entry, sample_png, thumbnail_size,
    };
    use crate::views::attachment_tray::{
        AttachmentTray, CHANNEL_INLINE_IMAGE_MAX_BYTES, Destination, OutgoingImage,
    };

    const TWO_MEGABYTES: usize = 2 * 1024 * 1024;

    #[test]
    fn the_asked_window_joins_the_usual_choices() {
        assert_eq!(free_writing_choices(60), [15, 60, 240]);
        assert_eq!(free_writing_choices(30), [15, 30, 60, 240]);
        assert_eq!(duration_label(15), "15 min");
        assert_eq!(duration_label(240), "4 h");
        assert_eq!(duration_label(90), "1 h 30 min");
    }

    #[test]
    fn age_labels_follow_the_elapsed_time() {
        let now = Utc::now();
        let _guard = crate::i18n::locale_test_lock();
        app_base::ui_locale::apply_locale("en");
        let label = |minutes: i64| age_label(now - Duration::minutes(minutes), now);
        assert_eq!(label(0), "just now");
        assert_eq!(label(1), "1 min ago");
        assert_eq!(label(59), "59 min ago");
        assert_eq!(label(120), "2 h ago");
        assert_eq!(label(3000), "2 d ago");
        assert_eq!(age_label(now + Duration::minutes(5), now), "just now");
    }

    #[test]
    fn thumbnails_keep_the_height_and_clamp_the_width() {
        assert_eq!(thumbnail_size(Some((100, 100))), (48., 48.));
        assert_eq!(thumbnail_size(Some((1000, 100))), (120., 48.));
        assert_eq!(thumbnail_size(Some((10, 100))), (24., 48.));
        assert_eq!(thumbnail_size(None), (48., 48.));
    }

    #[test]
    fn send_hands_images_and_mentions_to_the_outgoing_message() {
        let mut entry = sample_entry(
            "Thanks @Ada Example and @Bo",
            &[("u1", "Ada Example"), ("u2", "Bo")],
            &[sample_png(2, 0), sample_png(3, 0)],
        );
        entry.proposal.importance = store::MessageImportance::High;
        assert!(!needs_upload(&entry, Destination::Chat));
        let outgoing = outgoing_for(&entry, None, Destination::Chat, &[]);
        assert_eq!(outgoing.extras().importance, Some("high"));
        assert_eq!(
            outgoing.mentions,
            [
                MentionInput::user("u1", "Ada Example"),
                MentionInput::user("u2", "Bo")
            ]
        );
        assert_eq!(outgoing.images.len(), 2);
        assert_eq!(outgoing.extras().images.len(), 2);
        assert!(
            outgoing
                .html()
                .starts_with("<p>Thanks @Ada Example and @Bo")
        );
        assert_eq!(
            outgoing
                .html()
                .matches("<img src=\"../hostedContents/")
                .count(),
            2
        );
        assert_eq!(outgoing.text().trim(), "Thanks @Ada Example and @Bo");
    }

    #[test]
    fn a_proposal_without_extras_stays_plain_text() {
        let outgoing = outgoing_for(
            &sample_entry("hello", &[], &[]),
            None,
            Destination::Chat,
            &[],
        );
        assert!(outgoing.mentions.is_empty());
        assert!(outgoing.images.is_empty());
        assert_eq!(outgoing.html(), "<p>hello</p>");
    }

    #[test]
    fn emoji_codes_of_a_proposal_are_sent_as_emoji() {
        let entry = sample_entry("done :team-party: :smile:", &[], &[]);
        let custom = ["team-party;demo-party".to_owned()];
        let html = outgoing_for(&entry, None, Destination::Chat, &custom).html();
        assert!(html.contains("itemid=\"team-party;demo-party\""), "{html}");
        assert!(!html.contains(":smile:"), "{html}");
    }

    #[test]
    fn images_over_the_inline_limits_are_left_for_upload() {
        let big = || sample_png(2, TWO_MEGABYTES);
        let entry = sample_entry("two big ones", &[], &[big(), big()]);
        assert!(needs_upload(&entry, Destination::Channel));
        let outgoing = outgoing_for(&entry, None, Destination::Channel, &[]);
        assert!(outgoing.images.is_empty());
        assert_eq!(picture_files(&entry).len(), 2);

        let mixed = sample_entry("mixed", &[], &[sample_png(2, 0), big(), sample_png(3, 0)]);
        assert!(needs_upload(&mixed, Destination::Channel));
        assert_eq!(
            outgoing_for(&mixed, None, Destination::Channel, &[])
                .images
                .len(),
            2
        );

        let over_one = sample_entry(
            "limit",
            &[],
            &[sample_png(2, CHANNEL_INLINE_IMAGE_MAX_BYTES as usize + 1)],
        );
        assert!(needs_upload(&over_one, Destination::Channel));
        let at_limit = sample_entry(
            "limit",
            &[],
            &[sample_png(2, CHANNEL_INLINE_IMAGE_MAX_BYTES as usize)],
        );
        assert!(!needs_upload(&at_limit, Destination::Channel));
    }

    #[test]
    fn a_chat_sends_large_images_inline_without_review() {
        let big = || sample_png(2, TWO_MEGABYTES);
        let entry = sample_entry("two big ones", &[], &[big(), big()]);
        assert!(!needs_upload(&entry, Destination::Chat));
        assert_eq!(
            outgoing_for(&entry, None, Destination::Chat, &[])
                .images
                .len(),
            2
        );
    }

    #[test]
    fn the_total_inline_budget_counts_across_images() {
        let almost_one_megabyte = || sample_png(2, 1024 * 1024);
        let entry = sample_entry(
            "three",
            &[],
            &[
                almost_one_megabyte(),
                almost_one_megabyte(),
                almost_one_megabyte(),
            ],
        );
        assert!(needs_upload(&entry, Destination::Channel));
        assert_eq!(
            outgoing_for(&entry, None, Destination::Channel, &[])
                .images
                .len(),
            2
        );
    }

    #[test]
    fn inline_images_go_back_into_the_tray_in_order() {
        let entry = sample_entry("look", &[], &[sample_png(2, 0), sample_png(3, 0)]);
        let outgoing = outgoing_for(&entry, None, Destination::Chat, &[]);
        let mut tray = AttachmentTray::default();
        let ids = tray.restore(&outgoing.images, &outgoing.files);
        assert_eq!(ids.len(), 2);
        let restored = tray.images_in(&ids);
        assert_eq!(restored, outgoing.images);
        assert!(matches!(restored[0], OutgoingImage::Inline(_)));
        assert_eq!(
            outgoing
                .draft
                .text()
                .matches(teams_core::OBJECT_MARK)
                .count(),
            2
        );
    }
}
