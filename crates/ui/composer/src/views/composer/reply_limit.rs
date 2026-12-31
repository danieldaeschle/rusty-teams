//! Who can answer a new post of a channel: everyone, or its author and the moderators.
use app_ui_kit::spoken::read_heading;
use gpui_kit::component::fluent::{
    MENU_ICON_LABEL_GAP, MENU_ICON_SLOT, MENU_ITEM_GAP, MENU_ITEM_HEIGHT, MENU_ITEM_PADDING_X,
    MENU_LIST_PADDING, OPTION_CHECK_SIZE,
};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use store::ChannelLock;

use super::Composer;
use crate::i18n::tr;
use crate::theme::{self, ElevatedSurface as _};
use crate::views::attachment_tray::Destination;
use crate::views::widgets::symbol;

pub const REPLY_LIMIT_MENU_TAG: &str = "reply-limit-menu";
pub const REPLY_LIMIT_TAGS: [&str; 2] = ["reply-limit/everyone", "reply-limit/moderators"];
const MENU_WIDTH: f32 = 300.;
const DISABLED_OPACITY: f32 = 0.4;

impl Composer {
    pub(super) fn offers_reply_limit(&self, cx: &App) -> bool {
        self.editing.is_none()
            && self.draft_thread.is_none()
            && self.destination(cx) == Destination::Channel
    }

    pub(super) fn limits_replies(&self, cx: &App) -> bool {
        self.limit_replies && self.offers_reply_limit(cx)
    }

    /// The channel itself leaves the answers to its moderators, so there is no choice.
    fn channel_limits_replies(&self, cx: &App) -> bool {
        let channel_id = self.conversation_id.as_deref().unwrap_or_default();
        let access = self.app.read(cx).channel_access(channel_id);
        access.reply_lock == Some(ChannelLock::Moderated)
    }

    fn choose_reply_limit(&mut self, limit: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.limit_replies = limit;
        self.reply_limit_menu = false;
        self.schedule_draft_save(cx);
        self.focus(window, cx);
        cx.notify();
    }

    pub(super) fn render_reply_limit_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.reply_limit_menu || !self.offers_reply_limit(cx) {
            return None;
        }
        let forced = self.channel_limits_replies(cx);
        let limited = forced || self.limit_replies;
        let option =
            |limit: bool, cx: &mut Context<Self>| {
                let label = tr(match limit {
                    false => "composer.plus.everyone_replies",
                    true => "composer.plus.moderators_reply",
                });
                let tag = REPLY_LIMIT_TAGS[usize::from(limit)];
                let selected = limited == limit;
                h_flex()
                    .id(tag)
                    .role(Role::MenuItemRadio)
                    .aria_label(label.clone())
                    .aria_toggled(selected.into())
                    .aria_disabled(forced)
                    .debug_selector(move || tag.into())
                    .w_full()
                    .min_h(MENU_ITEM_HEIGHT)
                    .px(MENU_ITEM_PADDING_X)
                    .gap(MENU_ICON_LABEL_GAP)
                    .items_center()
                    .rounded(px(6.))
                    .child(
                        div()
                            .size(MENU_ICON_SLOT)
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .children(selected.then(|| {
                                symbol("done", f32::from(OPTION_CHECK_SIZE), theme::text())
                            })),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(theme::text_label())
                            .text_color(theme::text())
                            .child(label),
                    )
                    .when(forced, |row| row.opacity(DISABLED_OPACITY))
                    .when(!forced, |row| {
                        row.cursor_pointer()
                            .hover(|row| row.bg(theme::popup_hover()))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.choose_reply_limit(limit, window, cx)
                            }))
                    })
            };
        let options = [option(false, cx), option(true, cx)];
        Some(
            v_flex()
                .id(REPLY_LIMIT_MENU_TAG)
                .debug_selector(|| REPLY_LIMIT_MENU_TAG.into())
                .map(|menu| self.beside_the_box(menu))
                .w(px(MENU_WIDTH))
                .max_w(relative(1.))
                .p(MENU_LIST_PADDING)
                .gap(MENU_ITEM_GAP)
                .rounded(px(10.))
                .flyout_surface()
                .occlude()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.reply_limit_menu = false;
                    cx.notify();
                }))
                .child(
                    read_heading("reply-limit-heading", tr("composer.plus.who_can_reply"))
                        .px(MENU_ITEM_PADDING_X)
                        .py(px(6.))
                        .text_size(theme::text_small())
                        .text_color(theme::text_muted()),
                )
                .children(options)
                .into_any_element(),
        )
    }
}
