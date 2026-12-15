use gpui_kit::component::v_flex;
use gpui_kit::*;
use teams_core::{ChatSection, ChatSettingChange};

use super::account::{DENSITY, ENTER_KEY, Labeled, account_select, label_of};
use super::rows::{Choice, caption, control_row, select, toggle_row};
use crate::app_state::AppState;
use crate::chat_settings_actions::{ChannelLayout, ChannelPostOrder};
use crate::i18n::tr;
use crate::theme;

const CHANNEL_POST_ORDER: [Labeled<ChannelPostOrder>; 2] = [
    Labeled {
        label: "settings.chats.channel_newest_first",
        value: ChannelPostOrder::NewestFirst,
    },
    Labeled {
        label: "settings.chats.channel_oldest_first",
        value: ChannelPostOrder::OldestFirst,
    },
];

pub fn render(app: &Entity<AppState>, cx: &App) -> Div {
    let state = app.read(cx);
    let muted_section = state.directory.section_settings.enabled(ChatSection::Muted);
    let settings = state.account_chat_settings();
    let markdown_mode = state.markdown_mode;
    let actions_on_right_click = state.actions_on_right_click;
    let channel_post_order = state.channel_post_order;
    let channel_layout = state.channel_layout;
    let (section_app, markdown_app, receipts_app, actions_app) =
        (app.clone(), app.clone(), app.clone(), app.clone());
    let channel_order_choices = CHANNEL_POST_ORDER
        .iter()
        .map(|option| {
            let (app, value) = (app.clone(), option.value);
            Choice::new(tr(option.label), value == channel_post_order, move |cx| {
                app.update(cx, |state, cx| state.set_channel_post_order(value, cx))
            })
        })
        .collect();
    let channel_layout_choices = [
        ("Threads (Slack-style)", ChannelLayout::Threads),
        ("Posts (Teams-style)", ChannelLayout::Posts),
    ]
    .into_iter()
    .map(|(label, value)| {
        let app = app.clone();
        Choice::new(label, value == channel_layout, move |cx| {
            app.update(cx, |state, cx| state.set_channel_layout(value, cx))
        })
    })
    .collect();
    let channel_layout_label = match channel_layout {
        ChannelLayout::Threads => "Threads (Slack-style)",
        ChannelLayout::Posts => "Posts (Teams-style)",
    };
    v_flex()
        .w_full()
        .child(caption(tr("settings.caption.chat_list")))
        .child(
            toggle_row(
                "settings-muted-section",
                tr("settings.chats.muted_section"),
                tr("settings.chats.read_from_account"),
                theme::text_muted(),
                muted_section,
            )
            .on_click(move |_, _, cx| {
                section_app.update(cx, |state, cx| {
                    state.set_chat_section(ChatSection::Muted, !muted_section, cx)
                })
            }),
        )
        .child(
            div()
                .pb(px(10.))
                .text_size(px(12.))
                .text_color(theme::text_muted())
                .child("Date grouping (This month / Last 30 days), Unread first, and Favorites sorting are in the Chat pane's ... menu."),
        )
        .child(caption(tr("settings.caption.chats")))
        .child(account_select(
            app,
            (
                "settings-message-density",
                tr("settings.chats.density"),
                tr("settings.chats.density_detail"),
            ),
            &DENSITY,
            settings.message_density,
            ChatSettingChange::MessageDensity,
        ))
        .child(control_row(
            tr("settings.chats.channel_posts"),
            tr("settings.chats.channel_posts_detail"),
            select(
                "settings-channel-post-order",
                label_of(&CHANNEL_POST_ORDER, channel_post_order),
                false,
                channel_order_choices,
            ),
        ))
        .child(control_row(
            "Channel layout",
            "Threads (Slack-style) shows flat messages with a right-hand Thread pane; Posts (Teams-style) shows framed post cards",
            select(
                "settings-channel-layout",
                channel_layout_label,
                false,
                channel_layout_choices,
            ),
        ))
        .child(account_select(
            app,
            (
                "settings-enter-key",
                tr("settings.chats.enter_to"),
                tr("settings.chats.enter_detail"),
            ),
            &ENTER_KEY,
            settings.enter_key,
            ChatSettingChange::EnterKey,
        ))
        .child(
            toggle_row(
                "settings-markdown",
                tr("settings.chats.markdown"),
                tr("settings.chats.markdown_detail"),
                theme::text_muted(),
                markdown_mode,
            )
            .on_click(move |_, _, cx| {
                markdown_app.update(cx, |state, cx| state.set_markdown_mode(!markdown_mode, cx))
            }),
        )
        .child(
            toggle_row(
                "settings-actions-on-right-click",
                tr("settings.chats.message_actions"),
                tr("settings.chats.message_actions_detail"),
                theme::text_muted(),
                actions_on_right_click,
            )
            .on_click(move |_, _, cx| {
                actions_app.update(cx, |state, cx| {
                    state.set_actions_on_right_click(!actions_on_right_click, cx)
                })
            }),
        )
        .child(
            toggle_row(
                "settings-read-receipts",
                tr("settings.chats.read_receipts"),
                tr("settings.chats.read_receipts_detail"),
                theme::text_muted(),
                settings.read_receipts,
            )
            .on_click(move |_, _, cx| {
                receipts_app.update(cx, |state, cx| {
                    state.save_chat_setting(
                        ChatSettingChange::ReadReceipts(!settings.read_receipts),
                        cx,
                    )
                })
            }),
        )
}
