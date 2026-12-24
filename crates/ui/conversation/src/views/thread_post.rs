//! A post of a Threads channel: the message as a chat bubble, and below it what its thread holds.

use gpui_kit::component::h_flex;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::avatar::person_avatar;
use super::message_row::{AVATAR_GAP, AVATAR_SIZE, is_right_aligned, render_message_row};
use super::post_card::PostActions;
use super::toolbar_placement::record_message_bounds;
use crate::app_state::AppState;
use crate::data::Directory;
use crate::rows::{PostRow, ThreadSummary};
use crate::theme;
use app_ui_kit::layout::ROW_PADDING;

pub const THREAD_FOOTER_TAG: &str = "thread-post/footer";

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
        root,
        open_thread,
        message_bounds,
        ..
    } = actions;
    let right_aligned = is_right_aligned(post.root.own, root.compact);
    let message = render_message_row(&post.root, index, root, app, cx);
    let footer = (summary.reply_count > 0).then(|| {
        footer(
            summary,
            index,
            open_thread,
            right_aligned,
            &app.read(cx).directory,
        )
    });
    div()
        .w_full()
        .child(
            div()
                .relative()
                .child(message)
                .child(record_message_bounds(&message_bounds, &post.root.key)),
        )
        .children(footer)
        .into_any_element()
}

fn footer(
    summary: &ThreadSummary,
    index: usize,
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
        .id(ElementId::Name(format!("thread-footer-{index}").into()))
        .debug_selector(|| THREAD_FOOTER_TAG.into())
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
                .on_click(move |_, window, cx| open(window, cx))
        })
        .child(h_flex().children(avatars))
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::accent_text())
                .child(summary.count_label.clone()),
        )
        .children(
            summary
                .last_reply_label
                .clone()
                .map(|label| div().text_color(theme::text_muted()).child(label)),
        );
    h_flex()
        .w_full()
        .pb(px(4.))
        .when(right_aligned, |line| line.justify_end().pr(px(ROW_PADDING)))
        .when(!right_aligned, |line| {
            line.pl(px(ROW_PADDING + AVATAR_SIZE + AVATAR_GAP))
        })
        .child(button)
}
