use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::{
    WindowExt as _,
    button::{Button, ButtonVariants as _},
    dialog::DialogFooter,
    h_flex,
    menu::{DropdownMenu as _, PopupMenuItem},
    tooltip::Tooltip,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use teams_core::ChatSettingChange;

use super::call_people::call_people_button;
use super::shortcuts::{StartAudioCall, StartVideoCall};
use super::widgets::{icon, menu_icon};
use crate::app_state::{AppState, Selection};
use crate::call::{
    asks_before_ringing, has_group_room, is_echo_chat, plan_for_chat, too_big_to_ring,
    too_big_to_ring_text,
};
use crate::i18n::tr;
use crate::theme;

const BUTTON_SIZE: f32 = 32.;
const GLYPH_SIZE: f32 = 16.;
const JOIN_HEIGHT: f32 = 32.;
const OUTLINE: f32 = 1.5;
const JOIN_RADIUS: f32 = 6.;
const CHEVRON_WIDTH: f32 = 24.;
const CHEVRON_GLYPH: f32 = 12.;
pub const HEADER_CALL_TAG: &str = "header-call";
pub const HEADER_CALL_OPTIONS_TAG: &str = "header-call-options";
pub const RING_GROUP_CONFIRM_TAG: &str = "ring-group-confirm";
pub const HEADER_JOIN_CALL_TAG: &str = "header-join-call";
pub const HEADER_JOIN_TAG: &str = "header-join";
pub const HEADER_BACK_TO_MEETING_TAG: &str = "header-back-to-meeting";
pub const HEADER_CHANNEL_MEET_TAG: &str = "header-channel-meet";
const GROUP_KIND: &str = "group";
const MEETING_KIND: &str = "meeting";

pub fn header_call_controls(
    app: &Entity<AppState>,
    state: &AppState,
    selection: &Selection,
    compact: bool,
) -> Vec<AnyElement> {
    let conversation_id = selection.conversation_id().to_owned();
    let mut controls = Vec::new();
    let chat = match selection {
        Selection::Chat(chat_id) => state.sidebar.chats.iter().find(|chat| &chat.id == chat_id),
        Selection::Channel(_) => None,
    };
    let running = state.running_meeting(&conversation_id).is_some();
    let meeting_chat = chat.is_some_and(|chat| chat.kind.eq_ignore_ascii_case(MEETING_KIND));
    let in_meeting = state.is_in_meeting_of(&conversation_id);
    if in_meeting {
        controls.push(back_to_meeting_button(app, &conversation_id, compact));
    } else if running && chat.is_some_and(has_group_room) {
        controls.push(join_group_call_button(
            app,
            state,
            &conversation_id,
            compact,
        ));
        return controls;
    } else if running || meeting_chat {
        controls.push(join_button(app, &conversation_id, running, compact));
    }
    if let Selection::Channel(channel_id) = selection
        && !running
        && !in_meeting
        && state.mode.capabilities().calls()
    {
        controls.push(channel_meet_now_button(app, channel_id, compact));
    }
    let callable = chat.is_some_and(|chat| {
        is_echo_chat(chat)
            || has_group_room(chat)
            || plan_for_chat(chat, state.directory.me.as_ref()).is_some()
    });
    if let Some(chat) = chat.filter(|_| callable) {
        let meet_now = chat.kind == GROUP_KIND && !is_echo_chat(chat);
        let video_first =
            !meet_now && !is_echo_chat(chat) && state.account_chat_settings().calls_with_video;
        controls.push(call_split_button(
            app,
            &chat.id,
            meet_now,
            too_big_to_ring(chat),
            video_first,
            compact,
        ));
    }
    controls
}

fn join_button(
    app: &Entity<AppState>,
    conversation_id: &str,
    running: bool,
    compact: bool,
) -> AnyElement {
    let app = app.clone();
    let conversation_id = conversation_id.to_owned();
    let (background, foreground) = if running {
        (theme::green(), theme::white())
    } else {
        (theme::accent(), theme::on_accent())
    };
    meeting_button(HEADER_JOIN_TAG, tr("common.join"), background, foreground)
        .when(running && !compact, |button| {
            button.child(icon(IconName::Phone, 14., foreground))
        })
        .child(tr("common.join"))
        .on_press(move |_, _, cx| {
            app.update(cx, |state, cx| {
                state.join_chat_meeting(&conversation_id, cx)
            });
        })
        .into_any_element()
}

/// Takes the place of "Meet now" while a call runs in a group chat: who is in it, and Join.
fn join_group_call_button(
    app: &Entity<AppState>,
    state: &AppState,
    conversation_id: &str,
    compact: bool,
) -> AnyElement {
    let height = JOIN_HEIGHT - 2. * OUTLINE;
    let people = state
        .running_call_attendance(conversation_id)
        .filter(|attendance| !attendance.people.is_empty())
        .map(|attendance| {
            call_people_button(
                app,
                &state.directory,
                conversation_id,
                &attendance,
                height,
                compact,
            )
        });
    let alone = people.is_none();
    let app = app.clone();
    let conversation_id = conversation_id.to_owned();
    let join = h_flex()
        .id(HEADER_JOIN_CALL_TAG)
        .button_named(tr("common.join"))
        .tab_index(0)
        .debug_selector(|| HEADER_JOIN_CALL_TAG.into())
        .h_full()
        .px(px(10.))
        .gap(px(6.))
        .items_center()
        .rounded(px(JOIN_RADIUS - OUTLINE))
        .cursor_pointer()
        .hover(|button| button.bg(theme::row_hover()))
        .when(alone, |button| {
            button.child(icon(IconName::AudioLines, GLYPH_SIZE, theme::accent()))
        })
        .child(tr("common.join"))
        .on_press(move |_, _, cx| {
            app.update(cx, |state, cx| {
                state.join_chat_meeting(&conversation_id, cx)
            });
        });
    div()
        .flex_none()
        .h(px(JOIN_HEIGHT))
        .p(px(OUTLINE))
        .rounded(px(JOIN_RADIUS))
        .bg(theme::running_call_outline())
        .child(
            h_flex()
                .h_full()
                .items_center()
                .rounded(px(JOIN_RADIUS - OUTLINE))
                .bg(theme::surface())
                .text_color(theme::text())
                .text_size(theme::text_label())
                .font_weight(FontWeight::SEMIBOLD)
                .when_some(people, |pill, people| {
                    pill.child(people)
                        .child(div().h(px(GLYPH_SIZE)).w(px(1.)).bg(theme::border()))
                })
                .child(join),
        )
        .into_any_element()
}

/// Takes the place of Join while the running call is this meeting, like in the meeting banner.
fn back_to_meeting_button(
    app: &Entity<AppState>,
    conversation_id: &str,
    compact: bool,
) -> AnyElement {
    let app = app.clone();
    let conversation_id = conversation_id.to_owned();
    meeting_button(
        HEADER_BACK_TO_MEETING_TAG,
        tr("tray.back_to_meeting"),
        theme::accent(),
        theme::on_accent(),
    )
    .map(|button| {
        if compact {
            button
                .px(px(10.))
                .child(icon(IconName::Phone, 14., theme::on_accent()))
                .tooltip(|window, cx| Tooltip::new(tr("tray.back_to_meeting")).build(window, cx))
        } else {
            button.child(tr("tray.back_to_meeting"))
        }
    })
    .on_press(move |_, _, cx| {
        app.update(cx, |state, cx| {
            state.return_to_meeting_of(&conversation_id, cx);
        })
    })
    .into_any_element()
}

fn meeting_button(
    tag: &'static str,
    label: String,
    background: Hsla,
    foreground: Hsla,
) -> Stateful<Div> {
    h_flex()
        .id(tag)
        .button_named(label)
        .debug_selector(|| tag.into())
        .h(px(JOIN_HEIGHT))
        .px(px(14.))
        .gap(px(6.))
        .flex_none()
        .items_center()
        .rounded_full()
        .bg(background)
        .text_color(foreground)
        .text_size(theme::text_label())
        .font_weight(FontWeight::SEMIBOLD)
        .cursor_pointer()
        .hover(|button| button.opacity(0.85))
}

/// Teams' "Meet now" in a channel header: starts a channel meeting, whose post the calling
/// service adds to the channel once the call runs.
fn channel_meet_now_button(app: &Entity<AppState>, channel_id: &str, compact: bool) -> AnyElement {
    let app = app.clone();
    let channel_id = channel_id.to_owned();
    Button::new(HEADER_CHANNEL_MEET_TAG)
        .ghost()
        .h(px(BUTTON_SIZE))
        .map(|button| {
            if compact {
                button.p_0().w(px(BUTTON_SIZE))
            } else {
                button.px(px(8.))
            }
        })
        .tooltip(tr("calls.chrome.meet_now"))
        .debug_selector(|| HEADER_CHANNEL_MEET_TAG.into())
        .child(
            h_flex()
                .gap(px(6.))
                .items_center()
                .child(icon(IconName::Video, GLYPH_SIZE, theme::text_soft()))
                .when(!compact, |row| {
                    row.child(
                        div()
                            .text_size(theme::text_body())
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(tr("calls.chrome.meet_now")),
                    )
                }),
        )
        .on_click(move |_, _, cx| {
            app.update(cx, |state, cx| state.start_channel_meeting(&channel_id, cx));
        })
        .into_any_element()
}

/// A call picked in the menu: from then on the button beside it starts this kind.
fn choose_call(app: &Entity<AppState>, chat_id: &str, with_video: bool, cx: &mut App) {
    app.update(cx, |state, cx| {
        if state.account_chat_settings().calls_with_video != with_video {
            state.save_chat_setting(ChatSettingChange::CallsWithVideo(with_video), cx);
        }
    });
    start_call(app, chat_id, with_video, cx);
}

/// Rings the people of a chat. Teams asks first in a group.
pub fn ring_chat(
    app: &Entity<AppState>,
    chat_id: &str,
    with_video: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let ring = move |app: &Entity<AppState>, chat_id: &str, cx: &mut App| {
        app.update(cx, |state, cx| {
            state.ring_chat_call(chat_id, with_video, cx)
        });
    };
    let state = app.read(cx);
    let asks = state.call.is_none()
        && state.running_meeting(chat_id).is_none()
        && (state.sidebar.chats.iter()).any(|chat| chat.id == chat_id && asks_before_ringing(chat));
    if !asks {
        return ring(app, chat_id, cx);
    }
    let (app, chat_id) = (app.clone(), chat_id.to_owned());
    window.open_alert_dialog(cx, move |alert, _, _| {
        let (app, chat_id) = (app.clone(), chat_id.clone());
        let cancel = Button::new("ring-group-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let confirm = Button::new("ring-group-confirm")
            .debug_selector(|| RING_GROUP_CONFIRM_TAG.into())
            .primary()
            .label(tr(if with_video {
                "calls.chrome.video_call"
            } else {
                "calls.chrome.audio_call"
            }))
            .on_click(move |_, window, cx| {
                window.close_dialog(cx);
                ring(&app, &chat_id, cx);
            });
        alert
            .title(tr("calls.chrome.ring_group_question"))
            .footer(DialogFooter::new().child(cancel).child(confirm))
            .on_ok(|_, _, _| false)
    });
}

fn start_call(app: &Entity<AppState>, chat_id: &str, with_video: bool, cx: &mut App) {
    app.update(cx, |state, cx| {
        if with_video {
            state.start_chat_video_call(chat_id, cx);
        } else {
            state.start_chat_call(chat_id, cx);
        }
    });
}

/// `chat_id` is the chat this header shows. A popped-out chat's header calls its own chat,
/// not the one selected in the main window.
fn call_split_button(
    app: &Entity<AppState>,
    chat_id: &str,
    meet_now: bool,
    too_big: bool,
    video_first: bool,
    compact: bool,
) -> AnyElement {
    let primary_app = app.clone();
    let menu_app = app.clone();
    let primary_chat = chat_id.to_owned();
    let menu_chat = chat_id.to_owned();
    let labelled = meet_now && !compact;
    let (icon_name, tooltip_key) = if meet_now {
        (IconName::Video, "calls.chrome.meet_now")
    } else if video_first {
        (IconName::Video, "calls.chrome.video_call")
    } else {
        (IconName::Phone, "calls.chrome.audio_call")
    };
    h_flex()
        .flex_none()
        .items_center()
        .child(
            Button::new(HEADER_CALL_TAG)
                .ghost()
                .h(px(BUTTON_SIZE))
                .map(|button| {
                    if labelled {
                        button.px(px(8.))
                    } else {
                        button.p_0().w(px(BUTTON_SIZE))
                    }
                })
                .tooltip(tr(tooltip_key))
                .debug_selector(|| HEADER_CALL_TAG.into())
                .child(
                    h_flex()
                        .gap(px(6.))
                        .items_center()
                        .child(icon(icon_name, GLYPH_SIZE, theme::text_soft()))
                        .when(labelled, |row| {
                            row.child(
                                div()
                                    .text_size(theme::text_body())
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .child(tr("calls.chrome.meet_now")),
                            )
                        }),
                )
                .on_click(move |_, _, cx| {
                    start_call(&primary_app, &primary_chat, meet_now || video_first, cx)
                }),
        )
        .child(
            Button::new(HEADER_CALL_OPTIONS_TAG)
                .ghost()
                .p_0()
                .w(px(CHEVRON_WIDTH))
                .h(px(BUTTON_SIZE))
                .tooltip(tr("calls.chrome.call_options"))
                .debug_selector(|| HEADER_CALL_OPTIONS_TAG.into())
                .child(icon(
                    IconName::ChevronDown,
                    CHEVRON_GLYPH,
                    theme::text_soft(),
                ))
                .dropdown_menu(move |popup, _, _| {
                    let video = menu_app.clone();
                    let audio = menu_app.clone();
                    let video_chat = menu_chat.clone();
                    let audio_chat = menu_chat.clone();
                    let audio_item = PopupMenuItem::new(tr("calls.chrome.audio_call"))
                        .icon(menu_icon(IconName::Phone))
                        .action(Box::new(StartAudioCall))
                        .disabled(too_big)
                        .on_click(move |_, window, cx| {
                            if meet_now {
                                ring_chat(&audio, &audio_chat, false, window, cx)
                            } else {
                                choose_call(&audio, &audio_chat, false, cx)
                            }
                        });
                    let video_item = PopupMenuItem::new(tr("calls.chrome.video_call"))
                        .icon(menu_icon(IconName::Video))
                        .disabled(too_big)
                        // The keys start "Meet now" in a group.
                        .when(!meet_now, |item| item.action(Box::new(StartVideoCall)))
                        .on_click(move |_, window, cx| {
                            if meet_now {
                                ring_chat(&video, &video_chat, true, window, cx)
                            } else {
                                choose_call(&video, &video_chat, true, cx)
                            }
                        });
                    popup
                        .item(video_item)
                        .item(audio_item)
                        .when(too_big, |popup| popup.label(too_big_to_ring_text()))
                }),
        )
        .into_any_element()
}
