use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::h_flex;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use teams_core::is_notes_chat;

use super::{ConversationView, HEADER_COMPACT_GAP, HEADER_GAP, ViewMode};
use crate::app_state::{AppState, Selection};
use crate::call::has_group_room;
use crate::data::Directory;
use crate::i18n::tr;
use crate::theme;
use crate::views::avatar::status_glyph;
use crate::views::call_people::call_faces;
use crate::views::channel_menu::channel_menu;
use crate::views::chat_menu::{ChatMenuTarget, MenuContext, chat_menu};
use crate::views::composer::plus_menu::chat_invitees;
use crate::views::new_meeting_dialog::open_new_meeting_with;
use crate::views::widgets::{icon, menu_icon, symbol};

pub const CHAT_HEADER_MORE_TAG: &str = "chat-header-more";
pub const CHAT_HEADER_TITLE_TAG: &str = "chat-header/title";
pub const CHAT_HEADER_FIND_TAG: &str = "chat-header/find";
pub const CHAT_HEADER_COPILOT_TAG: &str = "chat-header/copilot";
pub const CHANNEL_HEADER_MORE_TAG: &str = "channel-header-more";
const SCHEDULE_MEETING_LABEL: &str = "conversation.header.schedule_meeting";
const BUTTON_SIZE: f32 = 32.;
const HEADER_COMPACT_WIDTH: f32 = 480.;
/// "Back to meeting" is up to about 90 px longer than "Join" (German).
const CALL_LABELS_MIN_WIDTH: f32 = 560.;
const COUNT_GLYPH: f32 = 16.;

impl ConversationView {
    fn header_chat_id(&self) -> Option<&str> {
        match &self.current.as_ref()?.selection {
            Selection::Chat(chat_id) if !self.draft_active => Some(chat_id),
            _ => None,
        }
    }

    pub(super) fn chat_find_button(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.header_chat_id().filter(|_| !self.pinned)?;
        Some(
            Button::new("chat-find")
                .debug_selector(|| CHAT_HEADER_FIND_TAG.into())
                .icon(IconName::Search)
                .ghost()
                .size(px(BUTTON_SIZE))
                .rounded(px(8.))
                .tooltip(self.find_label(cx))
                .on_click(cx.listener(|this, _, window, cx| this.open_find(window, cx)))
                .into_any_element(),
        )
    }

    pub(super) fn channel_more_button(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let Selection::Channel(channel_id) = &self.current.as_ref()?.selection else {
            return None;
        };
        if self.pinned || self.popped_out {
            return None;
        }
        let notifications = self
            .app
            .read(cx)
            .sidebar
            .teams
            .iter()
            .find(|entry| {
                entry
                    .channels
                    .iter()
                    .any(|channel| &channel.id == channel_id)
            })?
            .channel_notifications(channel_id);
        let (state, channel_id) = (self.app.clone(), channel_id.clone());
        let view = cx.entity().downgrade();
        let details_label = self.channel_details_in_menu().then(|| self.details_label());
        Some(
            Button::new(CHANNEL_HEADER_MORE_TAG)
                .icon(IconName::Ellipsis)
                .ghost()
                .size(px(BUTTON_SIZE))
                .rounded(px(8.))
                .tooltip(tr("conversation.header.more_channel"))
                .debug_selector(|| CHANNEL_HEADER_MORE_TAG.into())
                .dropdown_menu(move |popup, window, cx| {
                    let popup = popup.when_some(details_label.clone(), |popup, label| {
                        popup.item(details_item(view.clone(), label)).separator()
                    });
                    channel_menu(popup, window, cx, state.clone(), &channel_id, notifications)
                })
                .into_any_element(),
        )
    }

    /// The chat whose header can fold its buttons into the More menu.
    pub(super) fn foldable_chat_id(&self) -> Option<&str> {
        self.header_chat_id()
            .filter(|_| !self.popped_out && !self.pinned)
    }

    /// Join and "Back to meeting" take different room, texts are as long as their language makes
    /// them, and Copilot is not always there, so the header is measured with each.
    pub(super) fn header_layout_id(&self, chat_id: &str) -> String {
        let meeting = if self.header_in_meeting.get() {
            "back".to_owned()
        } else {
            let (faces, digits) = self.header_call_faces.get();
            format!("join{faces}+{digits}")
        };
        let copilot = if self.header_has_copilot.get() {
            "copilot"
        } else {
            "plain"
        };
        let language = app_base::ui_locale::active_language();
        format!("{language}/{meeting}/{copilot}/{chat_id}")
    }

    pub(super) fn is_in_meeting(&self, state: &AppState) -> bool {
        let current = self.current.as_ref();
        current.is_some_and(|current| state.is_in_meeting_of(current.selection.conversation_id()))
    }

    /// Only while the header shows the call: a chat that is left, covered or hidden is not followed.
    pub(super) fn follow_chat_call(&mut self, cx: &mut Context<Self>) {
        let chat_id = self
            .header_chat_id()
            .filter(|_| !self.is_out_of_sight(cx) && (!self.pinned || self.popped_out))
            .filter(|chat_id| self.app.read(cx).running_meeting(chat_id).is_some())
            .map(str::to_owned);
        let followed = self.chat_call.take();
        self.chat_call = chat_id.and_then(|chat_id| {
            self.app.update(cx, |state, cx| {
                state.follow_chat_call(&chat_id, followed, cx)
            })
        });
    }

    pub(super) fn call_faces(&self, state: &AppState) -> (usize, usize) {
        let mut chats = state.sidebar.chats.iter();
        self.header_chat_id()
            .filter(|chat_id| chats.any(|chat| chat.id == *chat_id && has_group_room(chat)))
            .and_then(|chat_id| state.running_call_attendance(chat_id))
            .map_or((0, 0), |attendance| {
                let (faces, more) = call_faces(&attendance);
                (
                    faces,
                    more.checked_ilog10().map_or(0, |tens| tens as usize + 1),
                )
            })
    }

    pub(super) fn refresh_join_button(&self, cx: &mut Context<Self>) {
        if self.is_in_meeting(self.app.read(cx)) != self.header_in_meeting.get() {
            cx.notify();
        }
    }

    /// The user's own agent for "Write with" was chosen or removed.
    pub(super) fn refresh_copilot_button(&self, cx: &mut Context<Self>) {
        if self.copilot_offered(cx) != self.header_has_copilot.get() {
            cx.notify();
        }
    }

    /// A channel or popped-out chat can't fold its buttons into a More menu, so they lose their
    /// labels.
    pub(super) fn call_labels_overflow(&self) -> bool {
        let width = self.header_width.get();
        self.foldable_chat_id().is_none() && width > 0. && width < CALL_LABELS_MIN_WIDTH
    }

    /// Too narrow for wide gaps: they would take the room of the title.
    pub(super) fn header_is_narrow(&self) -> bool {
        let width = self.header_width.get();
        width > 0. && width < HEADER_COMPACT_WIDTH
    }

    pub(super) fn header_gap(&self) -> f32 {
        if self.header_overflows() || (self.channel_id().is_some() && self.header_is_narrow()) {
            HEADER_COMPACT_GAP
        } else {
            HEADER_GAP
        }
    }

    /// The narrow header of a conversation has no room for the details button.
    pub(super) fn channel_details_in_menu(&self) -> bool {
        self.channel_id().is_some() && self.in_thread() && self.header_is_narrow()
    }

    pub(super) fn in_thread(&self) -> bool {
        let current = self.current.as_ref();
        current.is_some_and(|current| matches!(current.mode, ViewMode::Thread(_)))
    }

    pub(super) fn header_overflows(&self) -> bool {
        let width = self.header_width.get();
        let Some(chat_id) = self.foldable_chat_id() else {
            return false;
        };
        width > 0.
            && (self.header_is_narrow()
                || self
                    .header_fit
                    .needed_width(
                        &self.header_layout_id(chat_id),
                        self.header_title_width.get(),
                    )
                    .is_some_and(|needed| width < needed))
    }

    pub(super) fn chat_more_button(
        &self,
        overflow: bool,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let chat_id = self
            .header_chat_id()
            .filter(|_| !self.popped_out && !self.pinned)?;
        let target = ChatMenuTarget::for_chat(self.app.read(cx), chat_id)?;
        let context = MenuContext::new(&self.app, cx);
        let view = cx.entity().downgrade();
        let details_label = self.details_label();
        let find_label = self.find_label(cx);
        let copilot_label = self.copilot_offered(cx).then(|| self.copilot_label(cx));
        Some(
            Button::new(CHAT_HEADER_MORE_TAG)
                .icon(IconName::Ellipsis)
                .ghost()
                .size(px(BUTTON_SIZE))
                .rounded(px(8.))
                .tooltip(tr("conversation.header.more_chat"))
                .debug_selector(|| CHAT_HEADER_MORE_TAG.into())
                .dropdown_menu(move |popup, window, cx| {
                    let popup = if overflow {
                        overflow_items(
                            popup,
                            view.clone(),
                            copilot_label.clone(),
                            details_label.clone(),
                            find_label.clone(),
                        )
                    } else {
                        popup
                    };
                    let popup = if is_notes_chat(&target.id) {
                        popup
                    } else {
                        schedule_meeting_item(popup, &context, &target.id)
                    };
                    chat_menu(popup, window, cx, &context, &target)
                })
                .into_any_element(),
        )
    }
}

fn overflow_items(
    popup: PopupMenu,
    view: WeakEntity<ConversationView>,
    copilot_label: Option<String>,
    details_label: String,
    find_label: String,
) -> PopupMenu {
    let (find_view, details_view) = (view.clone(), view.clone());
    popup
        .item(
            PopupMenuItem::new(find_label)
                .icon(menu_icon(IconName::Search))
                .on_click(move |_, window, cx| {
                    find_view
                        .update(cx, |this, cx| this.open_find(window, cx))
                        .ok();
                }),
        )
        .when_some(copilot_label, |popup, label| {
            popup.item(
                PopupMenuItem::new(label)
                    .icon(menu_icon(IconName::Bot))
                    .on_click(move |_, window, cx| {
                        view.update(cx, |this, cx| this.toggle_copilot(window, cx))
                            .ok();
                    }),
            )
        })
        .item(details_item(details_view, details_label))
        .separator()
}

fn details_item(view: WeakEntity<ConversationView>, label: String) -> PopupMenuItem {
    PopupMenuItem::new(label)
        .icon(menu_icon(IconName::PanelRight))
        .on_click(move |_, _, cx| {
            view.update(cx, |this, cx| this.toggle_details(cx)).ok();
        })
}

fn schedule_meeting_item(popup: PopupMenu, context: &MenuContext, chat_id: &str) -> PopupMenu {
    let (state, chat_id) = (context.state.clone(), chat_id.to_owned());
    popup
        .item(
            PopupMenuItem::new(tr(SCHEDULE_MEETING_LABEL))
                .icon(menu_icon(IconName::Calendar))
                .on_click(move |_, window, cx| {
                    let invitees = chat_invitees(state.read(cx), &chat_id);
                    open_new_meeting_with(state.clone(), invitees, window, cx);
                }),
        )
        .separator()
}

pub fn member_count(count: usize) -> Div {
    h_flex()
        .gap(px(4.))
        .items_center()
        .text_size(theme::text_label())
        .text_color(theme::text_soft())
        .child(icon(IconName::Users, COUNT_GLYPH, theme::text_soft()))
        .child(count.to_string())
}

pub fn external_badge(group: bool) -> Stateful<Div> {
    let color = theme::text_soft();
    let fill = theme::background();
    let badge = div()
        .id("chat-external-badge")
        .debug_selector(|| EXTERNAL_BADGE.into())
        .flex_none()
        .ml(px(6.))
        .px(px(6.))
        .py(px(2.))
        .rounded(px(4.))
        .bg(fill)
        .flex()
        .items_center()
        .gap(px(4.))
        .text_size(theme::text_label())
        .line_height(px(20.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(color)
        .child(
            div()
                .relative()
                .size(px(16.))
                .flex_none()
                .child(symbol("group_fill", 16., color))
                .child(
                    div()
                        .absolute()
                        .left(px(0.))
                        .bottom(px(0.))
                        .size(px(10.))
                        .rounded_full()
                        .bg(fill)
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(symbol("info", 10., color)),
                ),
        )
        .child(tr("conversation.header.external"));
    if group {
        let label = tr("conversation.header.external_group_tooltip");
        badge.tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
    } else {
        badge
    }
}

pub const EXTERNAL_BADGE: &str = "chat-header/external";

const TITLE_NAMES: usize = 3;
const NAME_DOT: f32 = 10.;

pub fn group_title(directory: &Directory, faces: &[(Option<String>, String)]) -> Div {
    let hidden = faces.len().saturating_sub(TITLE_NAMES);
    h_flex()
        .min_w_0()
        .gap(px(6.))
        .items_center()
        .children(faces.iter().take(TITLE_NAMES).map(|(user_id, name)| {
            let first = name.split_whitespace().next().unwrap_or(name).to_owned();
            let dot = user_id
                .as_deref()
                .and_then(|id| status_glyph(directory.badge_presence_of(id).kind()))
                .map(|(glyph, color)| symbol(glyph, NAME_DOT, color));
            h_flex()
                .flex_none()
                .gap(px(3.))
                .items_center()
                .child(first)
                .children(dot)
        }))
        .when(hidden > 0, |row| row.child(format!("+{hidden}")))
}
