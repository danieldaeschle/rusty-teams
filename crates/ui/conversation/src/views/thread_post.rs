//! A post of a Threads channel: the message as a chat bubble, and below it what its thread holds.

use app_ui_kit::key_stops::with_key_stops;
use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::h_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::avatar::person_avatar;
use super::message_keys::{InsideKeys, Part, below_with_keys};
use super::message_row::{AVATAR_GAP, AVATAR_SIZE, is_right_aligned, render_message_row};
use super::post_card::{PostActions, pinned_marker};
use super::spoken::{replied_label, thread_label};
use super::toolbar_placement::record_message_bounds;
use super::widgets::icon;
use crate::app_state::AppState;
use crate::data::Directory;
use crate::i18n::tr;
use crate::rows::{MessageRow, PostRow, RepliedIn, ThreadSummary};
use crate::theme;
use app_ui_kit::layout::ROW_PADDING;

pub const THREAD_MARKS_TAG: &str = "thread-post/marks";
pub const THREAD_FOOTER_TAG: &str = "thread-post/footer";
pub const THREAD_NEW_TAG: &str = "thread-post/new";
pub const THREAD_REPLIED_IN_TAG: &str = "thread-post/replied-in";

const FOOTER_AVATAR: f32 = 20.;
const FOOTER_AVATAR_RING: f32 = 2.;
const FOOTER_AVATAR_OVERLAP: f32 = 6.;
const FOOTER_AVATARS: usize = 3;
const FOOTER_TEXT_SIZE: f32 = 12.;
const FOOTER_PADDING_X: f32 = 6.;
const FOOTER_PADDING_Y: f32 = 3.;

pub fn render_thread_post(
    post: &PostRow,
    summary: &ThreadSummary,
    index: usize,
    actions: PostActions,
    app: &Entity<AppState>,
    cx: &App,
) -> AnyElement {
    let PostActions {
        mut root,
        open_thread,
        message_bounds,
        ..
    } = actions;
    let right_aligned = is_right_aligned(post.root.own, root.compact);
    let marks =
        (root.pinned || post.is_new).then(|| marks(root.pinned, post.is_new, right_aligned));
    // A reply that is also a post of the channel names its thread under the name of its author;
    // its own footer has nothing to count, so the thread opens from that line.
    let (footer_open, replied_open) = match post.replied_in {
        Some(_) => (None, open_thread),
        None => (open_thread, None),
    };
    let inside = root.keys.inside.clone();
    // Under the name of the author, like Teams, so it belongs to this reply and not to the post above.
    root.under_author = with_key_stops(inside.is_some(), || {
        let replied = post.replied_in.as_ref()?;
        Some(replied_in(replied, replied_open).into_any_element())
    });
    let message = render_message_row(&post.root, index, root, app, cx);
    let footer = (summary.reply_count > 0).then(|| {
        below_with_keys(inside, Part::Thread, || {
            footer(
                summary,
                &post.root.key,
                footer_open,
                right_aligned,
                &app.read(cx).directory,
            )
        })
    });
    div()
        .w_full()
        .children(marks)
        .child(
            div()
                .relative()
                .child(message)
                .child(record_message_bounds(&message_bounds, &post.root.key)),
        )
        .children(footer)
        .into_any_element()
}

/// A chat message with the replies of its thread below.
pub fn with_thread_footer(
    row: AnyElement,
    message: &MessageRow,
    inside: Option<InsideKeys>,
    thread: &ThreadSummary,
    open: super::post_card::PostAction,
    compact: bool,
    directory: &Directory,
) -> AnyElement {
    let right_aligned = is_right_aligned(message.own, compact);
    div()
        .w_full()
        .child(row)
        .child(below_with_keys(inside, Part::Thread, || {
            footer(thread, &message.key, Some(open), right_aligned, directory)
        }))
        .into_any_element()
}

/// Above the bubble, as a chat message shows neither.
fn marks(pinned: bool, new: bool, right_aligned: bool) -> Div {
    beside_the_bubble(right_aligned)
        .debug_selector(|| THREAD_MARKS_TAG.into())
        .gap(px(8.))
        .pt(px(6.))
        .items_center()
        .when(pinned, |line| line.child(pinned_marker()))
        .when(new, |line| {
            line.child(
                div()
                    .text_size(theme::text_caption())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::accent_text())
                    .child(tr("message_row.new")),
            )
        })
}

fn beside_the_bubble(right_aligned: bool) -> Div {
    h_flex()
        .w_full()
        .when(right_aligned, |line| line.justify_end().pr(px(ROW_PADDING)))
        .when(!right_aligned, |line| {
            line.pl(px(ROW_PADDING + AVATAR_SIZE + AVATAR_GAP))
        })
}

/// "Replied in thread: <post>", as Teams shows a reply that was also sent to the channel or chat.
pub fn replied_in(
    replied: &RepliedIn,
    open: Option<super::post_card::PostAction>,
) -> Stateful<Div> {
    h_flex()
        .id("thread-replied-in")
        .debug_selector(|| THREAD_REPLIED_IN_TAG.into())
        .min_w_0()
        // A long preview ends in "…" at the edge of the column instead of running past it.
        .max_w_full()
        .gap(px(6.))
        .py(px(FOOTER_PADDING_Y))
        .items_center()
        .text_size(px(FOOTER_TEXT_SIZE))
        .when_some(open, |line, open| {
            line.cursor_pointer()
                .button_named(replied_label(replied))
                .on_press(move |_, window, cx| open(window, cx))
        })
        .child(icon(IconName::MessageSquare, 12., theme::text_muted()))
        .child(
            div()
                .flex_none()
                .text_color(theme::text_muted())
                .child(tr("state.replies.replied_in_thread")),
        )
        .when(!replied.preview.is_empty(), |line| {
            line.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(theme::accent_text())
                    .child(replied.preview.clone()),
            )
        })
}

fn footer(
    summary: &ThreadSummary,
    root_key: &str,
    open: Option<super::post_card::PostAction>,
    right_aligned: bool,
    directory: &Directory,
) -> Div {
    let shown = summary.repliers.len().min(FOOTER_AVATARS);
    let avatars = summary
        .repliers
        .iter()
        .take(FOOTER_AVATARS)
        .enumerate()
        .map(|(position, replier)| {
            // A slot narrower than its avatar lets the next one overlap it without a negative
            // margin, which the width of the stack would not count.
            let slot = FOOTER_AVATAR + 2. * FOOTER_AVATAR_RING;
            div()
                .flex_none()
                .w(px(if position + 1 < shown {
                    slot - FOOTER_AVATAR_OVERLAP
                } else {
                    slot
                }))
                .child(
                    div()
                        .size(px(slot))
                        .rounded_full()
                        .p(px(FOOTER_AVATAR_RING))
                        .bg(theme::surface())
                        .child(person_avatar(
                            directory,
                            replier.sender_id.as_deref(),
                            &replier.name,
                            FOOTER_AVATAR,
                        )),
                )
        });
    let button = h_flex()
        .id(ElementId::Name(format!("thread-footer-{root_key}").into()))
        .debug_selector(|| THREAD_FOOTER_TAG.into())
        .min_w_0()
        .gap(px(8.))
        .px(px(FOOTER_PADDING_X))
        .py(px(FOOTER_PADDING_Y))
        .items_center()
        .rounded(px(6.))
        .text_size(px(FOOTER_TEXT_SIZE))
        .when_some(open, |button, open| {
            button
                .cursor_pointer()
                .hover(|button| button.bg(theme::row_hover()))
                .button_named(thread_label(summary))
                .on_press(move |_, window, cx| open(window, cx))
        })
        .child(h_flex().flex_none().children(avatars))
        .child(
            div()
                .flex_none()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::accent_text())
                .child(summary.count_label.clone()),
        )
        .when(summary.is_new, |button| {
            button.child(
                div()
                    .debug_selector(|| THREAD_NEW_TAG.into())
                    .flex_none()
                    .px(px(6.))
                    .rounded_full()
                    .bg(theme::mention_background(false))
                    .text_color(theme::accent_text())
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(tr("message_row.new")),
            )
        })
        .children(summary.last_reply_label.clone().map(|label| {
            div()
                .min_w_0()
                .truncate()
                .text_color(theme::text_muted())
                .child(label)
        }));
    beside_the_bubble(right_aligned).pb(px(4.)).child(button)
}
