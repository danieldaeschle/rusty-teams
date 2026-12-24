use super::*;

use super::super::avatar::{bot_tile, person_avatar, spec_avatar, team_avatar, with_presence};
use super::super::call_controls::header_call_controls;
use super::super::channel_tabs::HEADER_TITLE_MAX_WIDTH;
use super::super::chat_members::members_popover;
use super::super::chat_pop_out;
use super::super::find_panel::{FindPanel, FindPanelEvent};
use super::super::group_name::group_name_button;
use super::super::group_picture::{
    BUTTON_TOOLTIP as PICTURE_TOOLTIP, GROUP_PICTURE_BUTTON, open_group_picture_dialog,
};
use super::super::profile_card::opens_profile_on_avatar;
use super::super::widgets::icon;
use super::header_fit::{HeaderFit, TITLE_EXTRAS_GAP};
use crate::app_state::Selection;
use crate::data::{is_one_on_one, one_on_one_bot, others};
use crate::sidebar_model::{AvatarSpec, Face, group_picture};
use crate::theme;
use app_ui_kit::layout::{ISLAND_GAP, rail_space};
use gpui_kit::assets::IconName;
use gpui_kit::component::{button::Button, h_flex, v_flex};
use teams_core::is_notes_chat;

impl ConversationView {
    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pinned || self.draft_active {
            return;
        }
        let Some(selection) = self
            .current
            .as_ref()
            .map(|current| current.selection.clone())
        else {
            return;
        };
        self.channel_details_open = false;
        self.close_copilot();
        self.close_agents_chat();
        if let Some(panel) = &self.find_panel {
            panel.update(cx, |panel, cx| panel.focus(window, cx));
            return;
        }
        let app = self.app.clone();
        let panel = cx.new(|cx| FindPanel::new(app, selection, window, cx));
        let subscription = cx.subscribe_in(
            &panel,
            window,
            move |this, _, event: &FindPanelEvent, window, cx| match event {
                FindPanelEvent::Close => this.close_find(window, cx),
                FindPanelEvent::Jump(jump) => {
                    this.app
                        .update(cx, |state, cx| state.jump_to(jump.clone(), cx));
                }
            },
        );
        panel.update(cx, |panel, cx| panel.focus(window, cx));
        self.find_panel = Some(panel);
        self.find_subscription = Some(subscription);
        cx.notify();
    }
    pub(super) fn close_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.find_panel = None;
        self.find_subscription = None;
        self.composer
            .update(cx, |composer, cx| composer.focus(window, cx));
        cx.notify();
    }
    pub(super) fn header_width(&self, window: &Window, cx: &App) -> f32 {
        match self.header_width.get() {
            width if width > 0. => width,
            _ => {
                let window_width = f32::from(window.viewport_size().width);
                let list_width = self.app.read(cx).chat_list_width.shown(window_width);
                window_width - rail_space(window_width) - list_width - 2. * ISLAND_GAP
            }
        }
    }
    pub(super) fn tabs_below_title(&self, window: &Window, cx: &App) -> bool {
        self.header_width(window, cx) < TABS_INLINE_MIN_WIDTH
    }
    /// The list asks for a group's picture only for rows it draws, and not for a muted chat's row.
    fn request_group_picture(&self, current: &Current, cx: &mut Context<Self>) {
        let Selection::Chat(chat_id) = &current.selection else {
            return;
        };
        let app = self.app.read(cx);
        let Some(key) = app
            .sidebar
            .chats
            .iter()
            .find(|chat| &chat.id == chat_id)
            .and_then(group_picture)
            .and_then(|picture| picture.user_id)
            .filter(|key| app.directory.avatar(key).is_none())
        else {
            return;
        };
        let app = self.app.clone();
        cx.defer(move |cx| {
            app.update(cx, |state, cx| state.request_avatars(vec![key], cx));
        });
    }

    pub(super) fn render_header(
        &self,
        current: &Current,
        tabs: Option<AnyElement>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        self.request_group_picture(current, cx);
        let app = self.app.read(cx);
        let directory = &app.directory;
        let me = directory.me.as_ref();
        let mut lead: Option<AnyElement> = None;
        let mut subline = String::new();
        let mut subline_device_icon: Option<&'static str> = None;
        let mut stack: Option<AnyElement> = None;
        let mut rename: Option<AnyElement> = None;
        let mut names_title: Option<Div> = None;
        let mut external: Option<Div> = None;
        let mut header_title = current.title.clone();
        match &current.selection {
            Selection::Chat(chat_id) => {
                if let Some(chat) = app.sidebar.chats.iter().find(|chat| &chat.id == chat_id) {
                    let faces = others(chat, me);
                    let face = |(user_id, name): (Option<String>, String)| Face { user_id, name };
                    let first = faces.first().cloned().map(face);
                    if let Some(bot) = one_on_one_bot(chat, me) {
                        lead = Some(bot_tile(directory, &face(bot), 36.));
                    } else if is_one_on_one(chat)
                        || (faces.len() < 2 && group_picture(chat).is_none())
                    {
                        let name = first
                            .as_ref()
                            .map(|face| face.name.as_str())
                            .filter(|name| {
                                !name.trim().is_empty()
                                    && !name.trim().eq_ignore_ascii_case(store::UNKNOWN_USER_NAME)
                            })
                            .unwrap_or(current.title.as_str());
                        let is_self_chat = is_notes_chat(chat_id);
                        let user_id = first.as_ref().and_then(|face| face.user_id.as_deref()).or(
                            if is_self_chat {
                                me.map(|person| person.user_id.as_str())
                            } else {
                                None
                            },
                        );
                        let avatar = person_avatar(directory, user_id, name, 36.);
                        let presence = if is_self_chat {
                            None
                        } else {
                            user_id.map(|id| directory.presence_of(id))
                        };
                        let badge = if is_self_chat {
                            None
                        } else {
                            user_id.map(|id| directory.badge_presence_of(id))
                        };
                        let avatar = match badge {
                            Some(kind) => with_presence(avatar, kind, 36., theme::surface())
                                .into_any_element(),
                            None => avatar,
                        };
                        lead = Some(
                            opens_profile_on_avatar(
                                div().id("header-avatar").flex_none(),
                                &self.app,
                                user_id,
                            )
                            .child(avatar)
                            .into_any_element(),
                        );
                        subline = match (user_id, presence) {
                            (Some(id), Some(presence)) => {
                                subline_device_icon = match directory.device_type(id) {
                                    Some("Web") => Some("icons/app-window.svg"),
                                    Some("Desktop") => Some("icons/monitor.svg"),
                                    Some("Mobile") => Some("icons/smartphone.svg"),
                                    _ => None,
                                };
                                directory.status_label(id, presence).to_owned()
                            }
                            _ => String::new(),
                        };
                        if is_one_on_one(chat) && !is_notes_chat(chat_id) {
                            stack = Some(add_people_button(&self.app, chat_id));
                        }
                        if user_id.is_some_and(|id| directory.is_external(id)) {
                            external = Some(chat_header_actions::external_badge());
                        }
                    } else {
                        let editable = chat.kind == GROUP_KIND
                            && me.is_some_and(|me| {
                                chat.members
                                    .iter()
                                    .any(|member| member.user_id.as_deref() == Some(&me.user_id))
                            });
                        if editable {
                            rename = Some(group_name_button(
                                &self.app,
                                &self.group_name,
                                chat_id,
                                &chat.title,
                            ));
                        }
                        if chat.title.trim().is_empty() {
                            names_title = Some(chat_header_actions::group_title(directory, &faces));
                        }
                        let spec = match group_picture(chat) {
                            Some(picture) => AvatarSpec::Single(picture),
                            None => {
                                AvatarSpec::Pair(face(faces[0].clone()), face(faces[1].clone()))
                            }
                        };
                        let avatar = spec_avatar(directory, &spec, 36., theme::surface());
                        lead = Some(if editable {
                            let (app, chat_id) = (self.app.clone(), chat_id.clone());
                            div()
                                .id("group-picture-button")
                                .debug_selector(|| GROUP_PICTURE_BUTTON.into())
                                .flex_none()
                                .rounded_full()
                                .cursor_pointer()
                                .tooltip(|window, cx| {
                                    Tooltip::new(tr(PICTURE_TOOLTIP)).build(window, cx)
                                })
                                .on_click(move |_, window, cx| {
                                    open_group_picture_dialog(
                                        app.clone(),
                                        chat_id.clone(),
                                        window,
                                        cx,
                                    )
                                })
                                .child(avatar)
                                .into_any_element()
                        } else {
                            avatar
                        });
                        stack = Some(members_popover(
                            &self.app,
                            chat_id,
                            chat_header_actions::member_count(chat.members.len())
                                .debug_selector(|| MEMBERS_BUTTON.into()),
                        ));
                    }
                }
            }
            Selection::Channel(channel_id) => {
                let team = app.sidebar.teams.iter().find(|entry| {
                    entry
                        .channels
                        .iter()
                        .any(|channel| &channel.id == channel_id)
                });
                let (name, key) = team
                    .map_or((current.title.as_str(), current.title.as_str()), |entry| {
                        (entry.team.name.as_str(), entry.team.id.as_str())
                    });
                let photo = team.and_then(|entry| {
                    app.directory
                        .avatar(&teams_core::team_avatar_key(&entry.team.id))
                });
                lead = Some(team_avatar(photo, name, key, 36., 9.));
                if let Some(channel) = team.and_then(|entry| {
                    entry
                        .channels
                        .iter()
                        .find(|channel| &channel.id == channel_id)
                }) {
                    header_title = channel.name.clone();
                }
            }
        }
        let mut header = h_flex()
            .w_full()
            .h(px(HEADER_HEIGHT))
            .flex_none()
            .px(px(HEADER_PADDING))
            .gap(px(HEADER_GAP))
            .items_center();
        if matches!(current.mode, ViewMode::Thread(_)) {
            header = header.child(
                h_flex()
                    .id("back-to-channel")
                    .flex_none()
                    .gap(px(2.))
                    .pl(px(4.))
                    .pr(px(8.))
                    .py(px(4.))
                    .items_center()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .text_size(theme::text_label())
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme::accent_text())
                    .hover(|button| button.bg(theme::row_hover()))
                    .on_click(cx.listener(|this, _, _, cx| this.back_to_threads(cx)))
                    .child(icon(IconName::ChevronLeft, 16., theme::accent_text()))
                    .child(tr("conversation.header.back_to_channel")),
            );
        }
        let channel_note = match current.mode {
            ViewMode::Flat => None,
            ViewMode::ThreadList => Some(tr("conversation.tab.posts")),
            ViewMode::Thread(_) => Some(tr("conversation.header.conversation")),
        };
        if let Some(note) = channel_note {
            subline = note;
            subline_device_icon = None;
        }
        self.header_in_meeting.set(self.is_in_meeting(app));
        self.header_has_copilot.set(self.copilot_offered(cx));
        let call_controls = if self.pinned && !self.popped_out {
            Vec::new()
        } else {
            let compact = self.header_overflows() || self.call_labels_overflow();
            header_call_controls(&self.app, app, &current.selection, compact)
        };
        let sync = &current.sync;
        let loading_window = current.window_request.is_some();
        if sync.failed {
            subline = tr("conversation.header.not_up_to_date");
            subline_device_icon = None;
        } else if loading_window {
            subline = tr("conversation.header.loading_message");
            subline_device_icon = None;
        } else if sync.shown_at.is_some() {
            subline = if sync.slow {
                tr("conversation.header.taking_longer")
            } else {
                tr("conversation.header.loading_messages")
            };
            subline_device_icon = None;
        }
        let draggable = self.popped_out && cfg!(target_os = "linux");
        let overflow = self.header_overflows();
        // Measured only while every button shows, see `HeaderFit`.
        let fit = self
            .foldable_chat_id()
            .filter(|_| !overflow)
            .map(|chat_id| {
                if self.header_fit.measure(&self.header_layout_id(chat_id)) {
                    window.request_animation_frame();
                }
                &self.header_fit
            });
        let has_title_extras = external.is_some() || rename.is_some();
        if let Some(fit) = fit {
            fit.drawing(tabs.is_some(), has_title_extras);
        }
        let title_extras = has_title_extras.then(|| {
            h_flex()
                .relative()
                .flex_none()
                .gap(px(TITLE_EXTRAS_GAP))
                .items_center()
                .children(external)
                .children(rename)
                .children(fit.map(HeaderFit::record_title_extras))
        });
        let inline_tabs = tabs.map(|tabs| {
            let tabs = match fit {
                Some(fit) => h_flex()
                    .relative()
                    .h_full()
                    .flex_none()
                    .child(tabs)
                    .child(fit.record_tabs())
                    .into_any_element(),
                None => tabs,
            };
            h_flex()
                .relative()
                .h_full()
                .flex_1()
                .child(tabs)
                .when(draggable, |row| row.child(drag_area(div().flex_1())))
                .children(fit.map(HeaderFit::record_tabs_slot))
        });
        let divided = !overflow
            && matches!(current.selection, Selection::Chat(_))
            && (!call_controls.is_empty() || stack.is_some());
        header
            .relative()
            .child(record_width(&self.header_width))
            .children(fit.map(HeaderFit::record_header))
            .when(sync.shown_at.is_some() || loading_window, |header| {
                header.child(progress_bar())
            })
            .when(overflow, |header| header.gap(px(HEADER_COMPACT_GAP)))
            .when(!overflow, |header| header.children(lead))
            .child(
                v_flex()
                    .map(|column| match inline_tabs {
                        Some(_) => column.flex_shrink(1.).max_w(px(HEADER_TITLE_MAX_WIDTH)),
                        None => column.flex_1(),
                    })
                    .when(draggable, |column| drag_area(column.justify_center()))
                    .relative()
                    .debug_selector(|| chat_header_actions::CHAT_HEADER_TITLE_TAG.into())
                    .min_w_0()
                    .overflow_hidden()
                    .gap(px(1.))
                    .children(fit.map(HeaderFit::record_title))
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap(px(TITLE_EXTRAS_GAP))
                            .items_center()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(15.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(theme::text())
                                    .map(|title| match names_title {
                                        Some(names) => title.child(names),
                                        None => title.child(header_title),
                                    }),
                            )
                            .children(title_extras),
                    )
                    .when(!subline.is_empty(), |column| {
                        column.child(
                            h_flex()
                                .gap(px(4.))
                                .items_center()
                                .text_size(theme::text_small())
                                .text_color(theme::text_muted())
                                .when_some(subline_device_icon, |row, icon| {
                                    row.child(
                                        gpui::svg()
                                            .path(icon)
                                            .size(px(12.))
                                            .flex_none()
                                            .text_color(theme::text_muted()),
                                    )
                                })
                                .child(subline),
                        )
                    }),
            )
            .children(inline_tabs)
            .children(call_controls)
            .children(stack)
            .when(divided, |header| header.child(header_divider()))
            .when(!overflow, |header| {
                header
                    .children(self.copilot_button(cx))
                    .children(self.chat_find_button(cx))
            })
            .children(self.channel_find_button(cx))
            .when(!overflow, |header| {
                header.children(self.channel_details_button(cx))
            })
            .children(self.channel_more_button(cx))
            .children(self.chat_more_button(overflow, cx))
            .children(self.pop_in_button(current))
            .children(fit.map(HeaderFit::content_end_marker))
    }
    pub(super) fn pop_in_button(&self, current: &Current) -> Option<AnyElement> {
        if !self.popped_out {
            return None;
        }
        let app = self.app.clone();
        let (selection, thread_root) = (current.selection.clone(), self.pinned_thread.clone());
        Some(
            Button::new("chat-pop-in")
                .icon(IconName::SquareArrowDownLeft)
                .ghost()
                .size(px(POP_IN_BUTTON_SIZE))
                .rounded(px(8.))
                .tooltip(chat_pop_out::pop_in_tooltip())
                .on_click(move |_, window, cx| {
                    let (selection, thread_root) = (selection.clone(), thread_root.clone());
                    chat_pop_out::return_to_main_window(&app, selection, thread_root, window, cx)
                })
                .into_any_element(),
        )
    }
}

fn drag_area(area: Div) -> Div {
    area.h_full()
        .on_mouse_down(MouseButton::Left, |_, window, _| {
            // The group rename button inside the title claims its own mouse press.
            if !window.default_prevented() {
                window.start_window_move();
            }
        })
}

fn header_divider() -> Div {
    div()
        .w(px(1.))
        .h(px(HEADER_DIVIDER_HEIGHT))
        .mx(px(4.))
        .flex_none()
        .bg(theme::border())
}
