use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::component::fluent::{
    MENU_ICON_LABEL_GAP, MENU_ICON_SLOT, MENU_ITEM_GAP, MENU_ITEM_HEIGHT, MENU_ITEM_PADDING_X,
    MENU_LIST_PADDING,
};
use gpui_kit::component::tooltip::PopupTriggerTooltip as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{COMPOSER_BUTTON_SIZE, COMPOSER_ICON_SIZE, Composer};
use crate::app_state::AppState;
use crate::delivery_options::delivery_button_title;
use crate::i18n::tr;
use crate::theme::{self, ElevatedSurface as _};
use crate::views::new_chat::Pick;
use crate::views::new_meeting_dialog::open_new_meeting_with;
use crate::views::widgets::symbol;

pub const COMPOSER_PLUS_TAG: &str = "composer/actions/plus";
pub const PLUS_MENU_TAG: &str = "composer-plus-menu";
const PLUS_TITLE: &str = "composer.plus.title";
const MENU_WIDTH: f32 = 260.;
const ITEM_ICON_SIZE: f32 = 20.;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlusAction {
    RecordClip,
    ScheduleMessage,
    DeliveryOptions,
    ScheduleMeeting,
    WhoCanReply,
    SeveralChannels,
    Markdown,
    RichText,
    Apps,
}

impl PlusAction {
    pub const ALL: [PlusAction; 9] = [
        PlusAction::RecordClip,
        PlusAction::ScheduleMessage,
        PlusAction::DeliveryOptions,
        PlusAction::ScheduleMeeting,
        PlusAction::WhoCanReply,
        PlusAction::SeveralChannels,
        PlusAction::Markdown,
        PlusAction::RichText,
        PlusAction::Apps,
    ];

    pub fn label(self) -> String {
        match self {
            PlusAction::RecordClip => tr("composer.clip.title"),
            PlusAction::ScheduleMessage => tr("composer.plus.schedule_message"),
            PlusAction::DeliveryOptions => delivery_button_title(),
            PlusAction::ScheduleMeeting => tr("composer.plus.schedule_meeting"),
            PlusAction::WhoCanReply => tr("composer.plus.who_can_reply"),
            PlusAction::SeveralChannels => tr("cross_post.several_channels"),
            PlusAction::Markdown => tr("composer.plus.markdown"),
            PlusAction::RichText => tr("composer.plus.rich_text"),
            PlusAction::Apps => tr("composer.apps.title"),
        }
    }

    pub fn tag(self) -> &'static str {
        match self {
            PlusAction::RecordClip => "composer-plus/record-clip",
            PlusAction::ScheduleMessage => "composer-plus/schedule-message",
            PlusAction::DeliveryOptions => "composer-plus/delivery-options",
            PlusAction::ScheduleMeeting => "composer-plus/schedule-meeting",
            PlusAction::WhoCanReply => "composer-plus/who-can-reply",
            PlusAction::SeveralChannels => "composer-plus/several-channels",
            PlusAction::Markdown => "composer-plus/markdown",
            PlusAction::RichText => "composer-plus/rich-text",
            PlusAction::Apps => "composer-plus/apps",
        }
    }

    fn symbol(self) -> &'static str {
        match self {
            PlusAction::RecordClip => "videocam",
            PlusAction::ScheduleMessage => "schedule_send",
            PlusAction::DeliveryOptions => "priority_high",
            PlusAction::ScheduleMeeting => "calendar_add_on",
            PlusAction::WhoCanReply => "reply",
            PlusAction::SeveralChannels => "campaign",
            PlusAction::Markdown => "markdown",
            PlusAction::RichText => "text_format",
            PlusAction::Apps => "grid_view",
        }
    }
}

impl Composer {
    /// An edit offers what it can change in the message.
    fn offers_plus_menu(&self, cx: &App) -> bool {
        self.editing.is_none() || (self.can_add_attachments(cx) && !self.post_layout())
    }

    pub(super) fn render_plus_button(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        if !self.offers_plus_menu(cx) {
            return None;
        }
        let open = self.plus_menu;
        let marked = self.sendable_importance(cx).is_marked();
        Some(
            div()
                .id("composer-plus")
                .button_named(tr(PLUS_TITLE))
                .aria_expands_on_click(open)
                .debug_selector(|| COMPOSER_PLUS_TAG.into())
                .size(px(COMPOSER_BUTTON_SIZE))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(8.))
                .cursor_pointer()
                .when(open, |button| button.bg(theme::popup_hover()))
                .hover(|button| button.bg(theme::popup_hover()))
                .popup_trigger_tooltip_text(open, tr(PLUS_TITLE))
                .child(symbol(
                    "add",
                    COMPOSER_ICON_SIZE,
                    if marked {
                        theme::red()
                    } else {
                        theme::text_muted()
                    },
                ))
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(cx.listener(|this, _, _, cx| {
                    this.plus_menu = !(this.plus_menu || this.menus_at_press.plus);
                    this.delivery_menu = false;
                    this.reply_limit_menu = false;
                    this.cross_post_menu = false;
                    cx.notify();
                })),
        )
    }

    pub(super) fn render_plus_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.plus_menu || !self.offers_plus_menu(cx) {
            return None;
        }
        let editing = self.editing.is_some();
        let offers_clip = self.offers_clip(cx);
        let offers_apps = self.offers_apps(cx);
        let offers_reply_limit = self.offers_reply_limit(cx);
        let offers_cross_post = self.offers_cross_post(cx);
        let markdown = self.app.read(cx).markdown_mode;
        let rows = PlusAction::ALL
            .into_iter()
            .filter(|action| {
                use PlusAction::{DeliveryOptions, Markdown, RichText};
                !editing || matches!(action, DeliveryOptions | Markdown | RichText)
            })
            .filter(|action| *action != PlusAction::Markdown || !markdown)
            .filter(|action| *action != PlusAction::RichText || markdown)
            .filter(|action| *action != PlusAction::RecordClip || offers_clip)
            .filter(|action| *action != PlusAction::Apps || offers_apps)
            .filter(|action| *action != PlusAction::WhoCanReply || offers_reply_limit)
            .filter(|action| *action != PlusAction::SeveralChannels || offers_cross_post)
            .map(|action| self.render_plus_item(action, cx))
            .collect::<Vec<_>>();
        Some(
            v_flex()
                .id(PLUS_MENU_TAG)
                .debug_selector(|| PLUS_MENU_TAG.into())
                .map(|menu| self.beside_the_box(menu))
                .w(px(MENU_WIDTH))
                .max_w(relative(1.))
                .p(MENU_LIST_PADDING)
                .gap(MENU_ITEM_GAP)
                .rounded(px(10.))
                .flyout_surface()
                .occlude()
                .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                    this.plus_menu = false;
                    cx.notify();
                }))
                .children(rows)
                .into_any_element(),
        )
    }

    fn render_plus_item(&self, action: PlusAction, cx: &mut Context<Self>) -> Stateful<Div> {
        h_flex()
            .id(SharedString::from(action.label()))
            .role(Role::MenuItem)
            .aria_label(action.label())
            .debug_selector(move || action.tag().into())
            .w_full()
            .h(MENU_ITEM_HEIGHT)
            .px(MENU_ITEM_PADDING_X)
            .gap(MENU_ICON_LABEL_GAP)
            .items_center()
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|row| row.bg(theme::popup_hover()))
            .child(
                div()
                    .size(MENU_ICON_SLOT)
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(symbol(action.symbol(), ITEM_ICON_SIZE, theme::text_soft())),
            )
            .child(
                div()
                    .text_size(theme::text_label())
                    .text_color(theme::text())
                    .child(action.label()),
            )
            .on_click(
                cx.listener(move |this, _, window, cx| this.run_plus_action(action, window, cx)),
            )
    }

    pub(super) fn run_plus_action(
        &mut self,
        action: PlusAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.plus_menu = false;
        match action {
            PlusAction::RecordClip => self.open_clip_dialog(window, cx),
            PlusAction::ScheduleMessage => self.open_schedule_picker(cx),
            PlusAction::DeliveryOptions => self.delivery_menu = true,
            PlusAction::WhoCanReply => self.reply_limit_menu = true,
            PlusAction::SeveralChannels => self.cross_post_menu = true,
            PlusAction::Markdown => self.set_markdown_mode(true, cx),
            PlusAction::RichText => self.set_markdown_mode(false, cx),
            PlusAction::Apps => self.open_app_picker(window, cx),
            PlusAction::ScheduleMeeting => {
                let invitees = self
                    .conversation_id
                    .as_deref()
                    .map(|chat_id| chat_invitees(self.app.read(cx), chat_id))
                    .unwrap_or_default();
                open_new_meeting_with(self.app.clone(), invitees, window, cx);
            }
        }
        cx.notify();
    }
}

pub fn chat_invitees(state: &AppState, chat_id: &str) -> Vec<Pick> {
    let me = state.directory.me.as_ref().map(|me| me.user_id.as_str());
    let Some(chat) = state.sidebar.chats.iter().find(|chat| chat.id == chat_id) else {
        return Vec::new();
    };
    chat.members
        .iter()
        .filter(|member| !member.is_bot())
        .filter_map(|member| {
            let user_id = member.user_id.clone()?;
            (Some(user_id.as_str()) != me).then(|| Pick {
                user_id,
                name: member.display_name.clone(),
                mail: None,
                aliases: Vec::new(),
                organization: None,
            })
        })
        .collect()
}
