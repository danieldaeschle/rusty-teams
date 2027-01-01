//! A post that is in several channels: where it is and what did not reach a channel.
use app_ui_kit::spoken::{SpokenControl as _, read_text};
use gpui_kit::component::{ActiveTheme as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::CrossPostChange;

use super::widgets::symbol;
use crate::app_state::{AppHandle, AppState};
use crate::i18n::{tr, tr_with};
use crate::notice::short_error;
use crate::rows::MessageRow;
use crate::runtime;
use crate::theme::{self, ElevatedSurface as _};

pub const CROSS_POST_MARK_TAG: &str = "post/cross-post";
pub const CROSS_POST_FAILURE_TAG: &str = "post/cross-post-failure";
pub const CROSS_POST_RETRY_TAG: &str = "post/cross-post-retry";
pub const CROSS_POST_CANCEL_TAG: &str = "post/cross-post-cancel";
const CARD_WIDTH: f32 = 280.;

pub(super) fn counted(key: &str, count: usize) -> String {
    match count {
        1 => tr(&format!("{key}_one")),
        count => tr_with(key, &[("count", &count.to_string())]),
    }
}

/// Beside the time of a post. Under the mouse it says where the post is.
pub(super) fn cross_post_mark(row: &MessageRow) -> Option<Stateful<Div>> {
    row.cross_post.as_ref().filter(|_| !row.deleted)?;
    let (channel_id, message_id) = (row.conversation_id.clone(), row.key.clone());
    Some(
        div()
            .id(ElementId::Name(format!("cross-post-{}", row.key).into()))
            .debug_selector(|| CROSS_POST_MARK_TAG.into())
            .text_reading(tr("cross_post.posted"))
            .child(symbol("campaign", 14., theme::text_muted()))
            .tooltip(move |_, cx| {
                let card = cx.new(|cx| ChannelsCard::new(&channel_id, &message_id, cx));
                card.into()
            }),
    )
}

/// The same as a line, for the bubbles of a Threads channel.
pub(super) fn cross_post_line(row: &MessageRow) -> Option<Div> {
    let mark = cross_post_mark(row)?;
    Some(
        h_flex()
            .gap(px(6.))
            .text_size(theme::text_caption())
            .text_color(theme::text_muted())
            .child(mark)
            .child(tr("cross_post.posted")),
    )
}

struct ChannelsCard {
    app: Entity<AppState>,
    title: String,
    channels: Option<Vec<String>>,
}

impl ChannelsCard {
    fn new(channel_id: &str, message_id: &str, cx: &mut Context<Self>) -> Self {
        let app = cx.global::<AppHandle>().0.clone();
        let state = app.read(cx);
        let engine = state.engine.clone().filter(|_| !state.mode.demo);
        let mut card = ChannelsCard {
            app,
            title: tr("cross_post.posted_in"),
            channels: None,
        };
        let Some(engine) = engine else {
            card.channels = Some(crate::demo::CROSS_POST_CHANNELS.map(str::to_owned).to_vec());
            return card;
        };
        let (channel_id, message_id) = (channel_id.to_owned(), message_id.to_owned());
        let read =
            runtime::spawn(
                async move { engine.cross_post_channels(&channel_id, &message_id).await },
            );
        cx.spawn(async move |this, cx| {
            let channels = read.await.ok().and_then(Result::ok).unwrap_or_default();
            this.update(cx, |card, cx| {
                card.channels = Some(channels);
                cx.notify();
            })
            .ok();
        })
        .detach();
        card
    }

    fn failed(channels: Vec<String>, cx: &App) -> Self {
        ChannelsCard {
            app: cx.global::<AppHandle>().0.clone(),
            title: tr("cross_post.failed_in"),
            channels: Some(channels),
        }
    }
}

/// The teams with their channels, as far as the user is in them.
fn places(state: &AppState, channels: &[String]) -> Vec<(String, Vec<String>)> {
    (state.sidebar.teams.iter())
        .filter_map(|team| {
            let names: Vec<String> = (team.channels.iter())
                .filter(|channel| channels.contains(&channel.id))
                .map(|channel| channel.name.clone())
                .collect();
            (!names.is_empty()).then(|| (team.team.name.clone(), names))
        })
        .collect()
}

impl Render for ChannelsCard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let places = places(
            self.app.read(cx),
            self.channels.as_deref().unwrap_or_default(),
        );
        v_flex()
            .max_w(px(CARD_WIDTH))
            .p(px(10.))
            .gap(px(6.))
            .rounded(px(8.))
            .flyout_surface()
            // A tooltip does not inherit the font of the window.
            .font_family(cx.theme().font_family.clone())
            .text_size(theme::text_small())
            .text_color(theme::text())
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(self.title.clone()),
            )
            .children(places.into_iter().map(|(team, channels)| {
                v_flex()
                    .child(div().text_color(theme::text_muted()).child(team))
                    .children(channels)
            }))
    }
}

/// Which channels the last change did not reach, with a second try. Only the author knows.
pub(super) fn cross_post_failure(row: &MessageRow) -> Option<Div> {
    let mark = row
        .cross_post
        .as_ref()
        .filter(|mark| row.own && !mark.failed_channels.is_empty())?;
    let count = mark.failed_channels.len();
    let text = match mark.change {
        CrossPostChange::Post => "cross_post.failed",
        CrossPostChange::Edit => "cross_post.edit_failed",
        CrossPostChange::Delete => "cross_post.delete_failed",
    };
    let (retry, cancel) = match mark.change {
        CrossPostChange::Post => ("cross_post.retry", "cross_post.cancel"),
        _ => ("cross_post.retry_change", "cross_post.cancel_change"),
    };
    let button = |tag: &'static str, label: String, again: bool| {
        let (channel_id, message_id) = (row.conversation_id.clone(), row.key.clone());
        div()
            .id(ElementId::Name(format!("{tag}-{}", row.key).into()))
            .debug_selector(move || tag.into())
            .cursor_pointer()
            .text_color(theme::accent_text())
            .hover(|link| link.underline())
            .button_named(label.clone())
            .on_press(move |_, _, cx| {
                cx.stop_propagation();
                finish_change(&channel_id, &message_id, again, cx);
            })
            .child(label)
    };
    let failed = mark.failed_channels.clone();
    Some(
        h_flex()
            .debug_selector(|| CROSS_POST_FAILURE_TAG.into())
            .flex_wrap()
            .gap_x(px(10.))
            .text_size(theme::text_label())
            .child(
                read_text(
                    ElementId::Name(format!("cross-post-failed-{}", row.key).into()),
                    counted(text, count),
                )
                .text_color(theme::red_soft())
                .tooltip(move |_, cx| {
                    let card = ChannelsCard::failed(failed.clone(), cx);
                    cx.new(|_| card).into()
                }),
            )
            .when(mark.can_retry, |line| {
                line.child(button(CROSS_POST_RETRY_TAG, counted(retry, count), true))
            })
            .child(button(CROSS_POST_CANCEL_TAG, counted(cancel, count), false)),
    )
}

/// Tries the channels again, or leaves them as they are.
fn finish_change(channel_id: &str, message_id: &str, again: bool, cx: &mut App) {
    let app = cx.global::<AppHandle>().0.clone();
    let Some(Some(engine)) = app.update(cx, |state, cx| state.chat_action_engine(cx)) else {
        return;
    };
    let (channel_id, message_id) = (channel_id.to_owned(), message_id.to_owned());
    let change = runtime::spawn(async move {
        match again {
            true => engine.retry_cross_post(&channel_id, &message_id).await,
            false => engine.forget_failed_channels(&channel_id, &message_id),
        }
    });
    cx.spawn(async move |cx| {
        if let Ok(Err(error)) = change.await {
            app.update(cx, |state, cx| {
                state.raise_notice(short_error(&error), None, cx)
            });
        }
    })
    .detach();
}
