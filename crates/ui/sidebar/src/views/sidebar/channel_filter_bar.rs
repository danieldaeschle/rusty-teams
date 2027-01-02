use app_ui_kit::list_cursor::TabStop as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Escape, Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{
    NEW_CHAT_BUTTON_SIZE, SidebarEvent, SidebarView, filter_button, new_storyline_post_item,
};
use crate::active_locale::localized_input;
use crate::app_state::Selection;
use crate::channel_filter::{channel_filter_placeholder, channel_unread_pill};
use crate::chat_filter::{filter_close_box, filter_show_box};
use crate::i18n::tr;
use crate::theme;
use crate::views::create_channel_dialog::open_create_channel_dialog;
use crate::views::create_team_dialog::open_create_team_dialog;
use crate::views::widgets::{icon, menu_icon};

pub const CHANNEL_FILTER_TAG: &str = "shell/islands/sidebar/channel-filter";
const INPUT_HEIGHT: f32 = 32.;
const PILL_HEIGHT: f32 = 24.;
const SIDE_INSET: f32 = 16.;

impl SidebarView {
    fn toggle_channel_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.channel_filter_open {
            self.close_channel_filter(window, cx);
            return;
        }
        self.channel_filter_open = true;
        let input = self.channel_filter_input(window, cx);
        input.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    fn close_channel_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.channel_filter_open = false;
        self.channel_filter.text.clear();
        if let Some(input) = &self.channel_filter_input {
            input.update(cx, |input, cx| input.set_value("", window, cx));
        }
        cx.emit(SidebarEvent::RestoreFocus);
        cx.notify();
    }

    fn channel_filter_input(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        if let Some(input) = &self.channel_filter_input {
            return input.clone();
        }
        let input = localized_input(channel_filter_placeholder, window, cx);
        let subscription = cx.subscribe_in(&input, window, |this, input, event, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.channel_filter.text = input.read(cx).value().to_string();
                cx.notify();
            }
        });
        self.channel_filter_subscription = Some(subscription);
        self.channel_filter_input = Some(input.clone());
        input
    }

    pub(super) fn channel_filter_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let open = self.channel_filter_open;
        let label = if open {
            filter_close_box()
        } else {
            filter_show_box()
        };
        filter_button(
            "channel-filter-toggle",
            IconName::Search,
            open,
            label.clone(),
        )
        .tooltip(label)
        .on_click(cx.listener(|this, _, window, cx| this.toggle_channel_filter(window, cx)))
    }

    pub(super) fn new_channel_items_button(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let state = self.state.clone();
        let sidebar = cx.entity().downgrade();
        let app = self.state.read(cx);
        let channel_selected = matches!(app.selection, Some(Selection::Channel(_)));
        let read_only = app.mode.read_only;
        let can_create_teams = app.can_create_teams();
        let team_id = match &app.selection {
            Some(Selection::Channel(channel_id)) => app
                .channel_team(channel_id)
                .filter(|entry| entry.rights.add_channel && !app.mode.read_only)
                .map(|entry| entry.team.id.clone()),
            _ => None,
        };
        Button::new("channel-list-new")
            .icon(IconName::Pencil)
            .ghost()
            .size(px(NEW_CHAT_BUTTON_SIZE))
            .rounded(px(8.))
            .accessibility_label(tr("sidebar.new_items"))
            .tooltip(tr("sidebar.new_items"))
            .dropdown_menu(move |menu, _, cx| {
                let (state, team_id, sidebar) = (state.clone(), team_id.clone(), sidebar.clone());
                let (join_state, team_state) = (state.clone(), state.clone());
                let show_storyline = state.read(cx).can_post_storyline();
                let storyline_state = state.clone();
                menu.item(
                    PopupMenuItem::new(tr("sidebar.new_message"))
                        .icon(menu_icon(IconName::MessageSquare))
                        .disabled(!channel_selected)
                        .on_click(move |_, _, cx| {
                            sidebar
                                .update(cx, |_, cx| cx.emit(SidebarEvent::NewChannelPost))
                                .ok();
                        }),
                )
                .item(
                    PopupMenuItem::new(tr("sidebar.new_channel"))
                        .icon(menu_icon(IconName::Hash))
                        .disabled(team_id.is_none())
                        .on_click(move |_, window, cx| {
                            if let Some(team_id) = &team_id {
                                open_create_channel_dialog(state.clone(), team_id, window, cx);
                            }
                        }),
                )
                .when(show_storyline, |menu| {
                    menu.item(new_storyline_post_item(&storyline_state))
                })
                .when(can_create_teams, |menu| {
                    menu.item(
                        PopupMenuItem::new(tr("sidebar.create_team"))
                            .icon(menu_icon(IconName::Users))
                            .on_click(move |_, window, cx| {
                                open_create_team_dialog(team_state.clone(), window, cx)
                            }),
                    )
                })
                .item(
                    PopupMenuItem::new(tr("sidebar.join_team"))
                        .icon(menu_icon(IconName::UserPlus))
                        .disabled(read_only)
                        .on_click(move |_, _, cx| {
                            join_state.update(cx, |state, cx| state.open_join_teams(cx));
                        }),
                )
            })
    }

    pub(super) fn channel_filter_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let input_row = self
            .channel_filter_input
            .clone()
            .filter(|_| self.channel_filter_open)
            .map(|input| self.channel_filter_input_row(&input, cx));
        let selected = self.channel_filter.unread_only;
        v_flex()
            .debug_selector(|| CHANNEL_FILTER_TAG.into())
            .flex_none()
            .w_full()
            .pb(px(8.))
            .gap(px(8.))
            .children(input_row)
            .child(
                h_flex().px(px(SIDE_INSET)).child(
                    div()
                        .id("channel-filter-unread")
                        .role(Role::Button)
                        .aria_label(channel_unread_pill())
                        .aria_toggled(Toggled::from(selected))
                        .h(px(PILL_HEIGHT))
                        .px(px(10.))
                        .tab_stop_with_ring()
                        .flex()
                        .flex_none()
                        .items_center()
                        .rounded_full()
                        .text_size(theme::text_small())
                        .cursor_pointer()
                        .when(selected, |chip| {
                            chip.bg(theme::accent())
                                .text_color(theme::on_accent())
                                .ring_on_accent()
                        })
                        .when(!selected, |chip| {
                            chip.bg(theme::surface_raised())
                                .text_color(theme::text_soft())
                                .hover(|chip| chip.bg(theme::border_strong()))
                        })
                        .child(channel_unread_pill())
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.channel_filter.unread_only = !this.channel_filter.unread_only;
                            cx.notify();
                        })),
                ),
            )
    }

    fn channel_filter_input_row(&self, input: &Entity<InputState>, cx: &mut Context<Self>) -> Div {
        h_flex()
            .mx(px(SIDE_INSET))
            .h(px(INPUT_HEIGHT))
            .flex_none()
            .pl(px(10.))
            .pr(px(4.))
            .gap(px(8.))
            .items_center()
            .rounded(px(6.))
            .bg(theme::surface_raised())
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                this.close_channel_filter(window, cx);
                cx.stop_propagation();
            }))
            .child(icon(IconName::Search, 14., theme::text_muted()))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(Input::new(input).appearance(false).bordered(false)),
            )
    }
}
