use std::cell::Cell;
use std::rc::Rc;

use app_ui_kit::spoken::{SpokenControl as _, counted, joined, read_heading};
use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::fluent::{
    MENU_ICON_GLYPH, MENU_ICON_LABEL_GAP, MENU_ICON_SLOT, MENU_ITEM_GAP, MENU_ITEM_HEIGHT,
    MENU_ITEM_PADDING_X, MENU_LIST_PADDING,
};
use gpui_kit::component::popover::{Popover, PopoverState};
use gpui_kit::component::{Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::add_people_dialog::open_add_people;
use super::avatar::{person_avatar, with_presence};
use super::chat_menu::confirm_leave;
use super::profile_card::opens_profile_on_avatar;
use super::widgets::icon;
use crate::app_state::AppState;
use crate::chat_actions::TITLE_LIMIT;
use crate::chat_members::{MemberRow, can_leave, member_rows, participant_counts};
use crate::data::Directory;
use crate::i18n::{tr, tr_with};
use crate::notice::truncated;
use crate::theme;

pub(super) const POPUP_WIDTH: f32 = 246.;
pub(super) const LIST_MAX_HEIGHT: f32 = 300.;
pub(super) const POPUP_OFFSET: f32 = 16.;
const SECTION_HEIGHT: f32 = 24.;
const ROW_HEIGHT: f32 = 40.;
const OWN_ROW_HEIGHT: f32 = 43.;
const AVATAR_SIZE: f32 = 32.;
pub(super) const EDGE_PADDING: f32 = 12.;
const ACTION_RADIUS: f32 = 6.;
const REMOVE_BUTTON: f32 = 24.;

pub fn members_popover(
    app: &Entity<AppState>,
    chat_id: &str,
    count: usize,
    trigger: Div,
    open: &Rc<Cell<bool>>,
) -> AnyElement {
    let is_open = open.clone();
    let app = app.clone();
    let chat_id = chat_id.to_owned();
    Popover::new("chat-members")
        .accessibility_label(tr("members.view_and_add"))
        .anchor(Anchor::TopRight)
        .offset(px(POPUP_OFFSET))
        .p(px(0.))
        .trigger(
            Button::new("chat-members-button")
                .ghost()
                .compact()
                .tooltip(tr("members.view_and_add"))
                .accessibility_label(counted(&tr("members.view_and_add"), count))
                .child(trigger),
        )
        .open(open.get())
        .on_open_change(move |open, _, _| is_open.set(*open))
        .content(move |_, _, cx| members_panel(&app, &chat_id, cx))
        .into_any_element()
}

/// Says above a list of people who they are.
pub(super) fn list_heading(text: String) -> Div {
    div()
        .h(px(SECTION_HEIGHT))
        .flex_none()
        .px(px(EDGE_PADDING))
        .flex()
        .items_center()
        .text_size(theme::text_small())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_muted())
        .child(
            read_heading("list-heading", text)
                .min_w_0()
                .flex_1()
                .truncate(),
        )
}

fn members_panel(
    app: &Entity<AppState>,
    chat_id: &str,
    cx: &mut Context<PopoverState>,
) -> AnyElement {
    let popover = cx.entity();
    let state = app.read(cx);
    let Some(chat) = state.sidebar.chats.iter().find(|chat| chat.id == chat_id) else {
        return div().into_any_element();
    };
    let me = state.directory.me.as_ref();
    let rows = member_rows(chat, me);
    let leave_allowed = can_leave(chat, me);
    let is_member = me.is_some_and(|person| {
        chat.members
            .iter()
            .any(|member| member.user_id.as_deref() == Some(person.user_id.as_str()))
    });
    let title = chat.display_title();
    let member_count = chat.members.len();
    let (people, agents) = participant_counts(chat);
    let heading = if agents == 0 {
        tr_with(
            "members.participants_count",
            &[("count", &people.to_string())],
        )
    } else {
        format!(
            "{}, {}",
            tr_with("members.people_count", &[("count", &people.to_string())]),
            tr_with("members.agents_count", &[("count", &agents.to_string())]),
        )
    };
    let list =
        v_flex()
            .id("chat-members-list")
            .max_h(px(LIST_MAX_HEIGHT))
            .overflow_y_scroll()
            .py(px(4.))
            .child(list_heading(heading))
            .children(rows.iter().enumerate().map(|(index, row)| {
                member_row(app, &popover, &state.directory, chat_id, index, row)
            }))
            .debug_selector(|| "chat-members-popup/list".into());
    v_flex()
        .debug_selector(|| "chat-members-popup".into())
        .w(px(POPUP_WIDTH))
        .child(list)
        .when(is_member, |panel| {
            panel
                .child(
                    div()
                        .debug_selector(|| "chat-members-popup/divider".into())
                        .h(px(1.))
                        .w_full()
                        .bg(theme::border()),
                )
                .child(
                    v_flex()
                        .p(MENU_LIST_PADDING)
                        .gap(MENU_ITEM_GAP)
                        .child({
                            let (app, popover, chat_id) =
                                (app.clone(), popover.clone(), chat_id.to_owned());
                            action_row(
                                "chat-members-add",
                                IconName::UserPlus,
                                tr("members.add_people"),
                            )
                            .cursor_pointer()
                            .hover(|row| row.bg(theme::popup_hover()))
                            .on_press(move |_, window, cx| {
                                popover.update(cx, |state, cx| state.dismiss(window, cx));
                                open_add_people(&app, &chat_id, false, window, cx);
                            })
                        })
                        .when(leave_allowed, |actions| {
                            let (app, popover, chat_id) =
                                (app.clone(), popover.clone(), chat_id.to_owned());
                            actions.child(
                                action_row(
                                    "chat-members-leave",
                                    IconName::LogOut,
                                    tr("common.leave"),
                                )
                                .cursor_pointer()
                                .hover(|row| row.bg(theme::popup_hover()))
                                .on_press(move |_, window, cx| {
                                    popover.update(cx, |state, cx| state.dismiss(window, cx));
                                    confirm_leave(&app, &chat_id, &title, member_count, window, cx);
                                }),
                            )
                        }),
                )
        })
        .into_any_element()
}

fn member_row(
    app: &Entity<AppState>,
    popover: &Entity<PopoverState>,
    directory: &Directory,
    chat_id: &str,
    index: usize,
    row: &MemberRow,
) -> AnyElement {
    let group = SharedString::from(format!("chat-member-{index}"));
    let user_id = row.user_id.as_deref();
    let avatar = person_avatar(directory, user_id, &row.name, AVATAR_SIZE);
    // An agent has no presence to show.
    let avatar = match user_id.filter(|_| !row.is_agent) {
        Some(id) => with_presence(
            avatar,
            directory.badge_presence_of(id),
            AVATAR_SIZE,
            theme::popup(),
        )
        .into_any_element(),
        None => avatar,
    };
    let open_chat = user_id
        .filter(|_| !row.is_self && !row.is_agent)
        .map(|id| opens_chat_with(app, popover, id));
    let subtitle = if row.is_agent {
        Some(tr("members.agent"))
    } else if row.is_self {
        Some(tr("common.you"))
    } else {
        None
    };
    let words = row_words(directory, row, subtitle.as_ref());
    let row_height = if subtitle.is_some() {
        OWN_ROW_HEIGHT
    } else {
        ROW_HEIGHT
    };
    h_flex()
        .id(("chat-member", index))
        .debug_selector(move || format!("chat-members-popup/row-{index}"))
        .group(group.clone())
        .h(px(row_height))
        .flex_none()
        .px(px(EDGE_PADDING))
        .gap(px(8.))
        .items_center()
        .hover(|element| element.bg(theme::popup_hover()))
        .child(
            opens_profile_on_avatar(
                div().id(("chat-member-avatar", index)).flex_none(),
                app,
                user_id.filter(|_| !row.is_agent),
            )
            .child(avatar),
        )
        .child(
            v_flex()
                .id(("chat-member-name", index))
                .flex_1()
                .min_w_0()
                .map(|column| match open_chat.clone() {
                    // Not the whole row: macOS leaves out what is inside a button.
                    Some(open) => column
                        .button_named(words)
                        .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                            open(window, cx)
                        }),
                    None => column.text_reading(words),
                })
                .child(
                    div()
                        .truncate()
                        .text_size(theme::text_body())
                        .text_color(theme::text())
                        .child(row.name.clone()),
                )
                .when_some(subtitle, |column, subtitle| {
                    column.child(
                        div()
                            .text_size(theme::text_small())
                            .text_color(theme::text_muted())
                            .child(subtitle),
                    )
                }),
        )
        .when(row.removable, |element| {
            element.child(remove_button(app, popover, chat_id, index, row, group))
        })
        .when_some(open_chat, |element, open| {
            element
                .cursor_pointer()
                .on_click(move |_, window, cx| open(window, cx))
        })
        .into_any_element()
}

fn opens_chat_with(
    app: &Entity<AppState>,
    popover: &Entity<PopoverState>,
    user_id: &str,
) -> impl Fn(&mut Window, &mut App) + Clone + 'static {
    let (app, popover, user_id) = (app.clone(), popover.clone(), user_id.to_owned());
    move |window, cx| {
        popover.update(cx, |state, cx| state.dismiss(window, cx));
        app.update(cx, |state, cx| state.open_chat_with(&user_id, cx));
    }
}

/// The name with what the row draws around it: who it is and the presence.
fn row_words(directory: &Directory, row: &MemberRow, subtitle: Option<&String>) -> String {
    let presence = row.user_id.as_deref().filter(|_| !row.is_agent);
    let presence = presence.map(|id| directory.badge_presence_of(id).kind().label());
    joined([
        row.name.clone(),
        subtitle.cloned().unwrap_or_default(),
        presence.unwrap_or_default(),
    ])
}

fn remove_button(
    app: &Entity<AppState>,
    popover: &Entity<PopoverState>,
    chat_id: &str,
    index: usize,
    row: &MemberRow,
    group: SharedString,
) -> Div {
    let (app, popover) = (app.clone(), popover.clone());
    let chat_id = chat_id.to_owned();
    let user_id = row.user_id.clone().unwrap_or_default();
    let name = row.name.clone();
    let is_agent = row.is_agent;
    let remove = Rc::new(move |window: &mut Window, cx: &mut App| {
        popover.update(cx, |state, cx| state.dismiss(window, cx));
        confirm_remove(&app, &chat_id, &user_id, &name, is_agent, window, cx);
    });
    let pressed = remove.clone();
    div()
        .size(px(REMOVE_BUTTON))
        .flex_none()
        .opacity(0.)
        .group_hover(group, |slot| slot.opacity(1.))
        .child(
            Button::new(("chat-member-remove", index))
                .icon(IconName::X)
                .ghost()
                .xsmall()
                .size(px(REMOVE_BUTTON))
                .tooltip(tr("members.remove_from_chat"))
                .accessibility_label(tr_with("team_page.remove", &[("name", &row.name)]))
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    remove(window, cx);
                })
                // The row can be scrolled away, with something else in its place.
                .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                    pressed(window, cx)
                }),
        )
}

fn action_row(id: &'static str, icon_name: IconName, label: String) -> Stateful<Div> {
    h_flex()
        .id(id)
        .h(MENU_ITEM_HEIGHT)
        .px(MENU_ITEM_PADDING_X)
        .gap(MENU_ICON_LABEL_GAP)
        .items_center()
        .rounded(px(ACTION_RADIUS))
        .text_size(theme::text_body())
        .text_color(theme::text())
        .button_named(label.clone())
        .child(
            div()
                .size(MENU_ICON_SLOT)
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .child(icon(
                    icon_name,
                    f32::from(MENU_ICON_GLYPH),
                    theme::text_soft(),
                )),
        )
        .child(label)
}

fn confirm_remove(
    app: &Entity<AppState>,
    chat_id: &str,
    user_id: &str,
    name: &str,
    is_agent: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let (app, chat_id, user_id) = (app.clone(), chat_id.to_owned(), user_id.to_owned());
    let heading = tr_with(
        "members.remove_title",
        &[("name", &truncated(name, TITLE_LIMIT))],
    );
    window.open_alert_dialog(cx, move |alert, _, _| {
        let (app, chat_id, user_id) = (app.clone(), chat_id.clone(), user_id.clone());
        let cancel = Button::new("remove-member-cancel")
            .label(tr("common.cancel"))
            .on_click(|_, window, cx| window.close_dialog(cx));
        let remove = Button::new("remove-member-confirm")
            .label(tr("common.remove"))
            .danger()
            .on_click(move |_, window, cx| {
                app.update(cx, |state, cx| {
                    if is_agent {
                        state.remove_chat_agent(&chat_id, &user_id, cx)
                    } else {
                        state.remove_chat_member(&chat_id, &user_id, cx)
                    }
                });
                window.close_dialog(cx);
            });
        alert
            .title(heading.clone())
            .description(tr(if is_agent {
                "members.remove_agent_detail"
            } else {
                "members.remove_detail"
            }))
            .footer(DialogFooter::new().child(cancel).child(remove))
            .on_ok(|_, _, _| false)
    });
}
