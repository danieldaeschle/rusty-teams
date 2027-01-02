use super::*;
use app_ui_kit::spoken::read_news;

use super::super::avatar::{bot_tile, person_avatar, spec_avatar, team_avatar, with_presence};
use super::super::call_controls::header_call_controls;
use super::super::channel_tabs::{HEADER_TITLE_MAX_WIDTH, TITLE_TEXT_SIZE};
use super::super::chat_members::members_popover;
use super::super::chat_pop_out;
use super::super::find_panel::{FindPanel, FindPanelEvent, FindPost, panel_title};
use super::super::group_name::group_name_button;
use super::super::group_picture::{
    BUTTON_TOOLTIP as PICTURE_TOOLTIP, GROUP_PICTURE_BUTTON, PictureOf, open_group_picture_dialog,
};
use super::super::profile_card::opens_profile_on_avatar;
use super::super::widgets::icon;
use super::header_fit::{HeaderFit, TITLE_EXTRAS_GAP, TITLE_MIN_WIDTH};
use crate::app_state::Selection;
use crate::data::{is_one_on_one, one_on_one_bot, others};
use crate::find_in_chat::find_in_chat;
use crate::sidebar_model::{AvatarSpec, ChannelKind, Face, group_picture};
use crate::theme;
use app_ui_kit::layout::{ISLAND_GAP, rail_space};
use gpui_kit::assets::IconName;
use gpui_kit::component::{button::Button, h_flex, v_flex};
use teams_core::is_notes_chat;

pub const BACK_TO_CHANNEL_TAG: &str = "back-to-channel";
const BACK_ARROW_WIDTH: f32 = 24.;
/// The gap and the wider padding that "Back to channel" needs beside its text.
const BACK_LABEL_SPACING: f32 = 6.;

/// The title and "Back to channel" are both semibold.
fn header_text_width(text: &str, size: Pixels, window: &Window) -> f32 {
    let mut style = window.text_style();
    style.font_weight = FontWeight::SEMIBOLD;
    let line = window.text_system().shape_line(
        text.replace('\n', " ").into(),
        size,
        &[style.to_run(text.len())],
        None,
    );
    f32::from(line.width).ceil()
}

/// Without its team, which the picture beside it stands for.
fn channel_name<'a>(state: &'a AppState, selection: &Selection) -> Option<&'a str> {
    let Selection::Channel(channel_id) = selection else {
        return None;
    };
    let mut channels = state.sidebar.teams.iter().flat_map(|team| &team.channels);
    channels
        .find(|channel| &channel.id == channel_id)
        .map(|channel| channel.name.as_str())
}

impl ConversationView {
    /// Finds in the open post, else in the whole chat or channel.
    pub fn open_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.open_find_in(self.find_post(cx), window, cx);
    }
    fn find_post(&self, cx: &App) -> Option<FindPost> {
        let Some(root_id) = self.open_thread_root() else {
            // Opening the search closed the pane of the thread it looks at.
            return self.find_panel.as_ref()?.read(cx).post().cloned();
        };
        Some(FindPost {
            root_id,
            is_thread: self.in_chat() || self.channel_kind(cx) == ChannelKind::Threads,
        })
    }
    pub(super) fn find_label(&self, cx: &App) -> String {
        let Some(current) = &self.current else {
            return find_in_chat();
        };
        panel_title(&current.selection, self.find_post(cx).as_ref())
    }
    pub(super) fn open_find_in(
        &mut self,
        post: Option<FindPost>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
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
        self.close_thread_pane(None, cx);
        self.close_copilot();
        if let Some(panel) = &self.find_panel
            && panel.read(cx).post() == post.as_ref()
        {
            panel.update(cx, |panel, cx| panel.focus(window, cx));
            return;
        }
        let app = self.app.clone();
        let panel = cx.new(|cx| FindPanel::new(app, selection, post, window, cx));
        let subscription = cx.subscribe_in(
            &panel,
            window,
            move |this, _, event: &FindPanelEvent, window, cx| match event {
                FindPanelEvent::Close => this.close_find(window, cx),
                FindPanelEvent::Say(words) => this.say(words.clone(), cx),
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
    /// The search of a post ends with the post.
    pub(super) fn drop_find_of_other_post(&mut self, cx: &App) {
        let open = self.mode_thread_root();
        let is_other = self.find_panel.as_ref().is_some_and(|panel| {
            let post = panel.read(cx).post();
            post.is_some_and(|post| open.as_ref() != Some(&post.root_id))
        });
        if is_other {
            self.find_panel = None;
            self.find_subscription = None;
        }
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
            || self.tabs_min_width().is_some_and(|tabs| {
                self.title_and_tabs_room(window, cx) < self.title_min_width() + tabs
            })
    }
    /// The width between the picture and the buttons, for the title and the tabs beside it.
    fn title_and_tabs_room(&self, window: &Window, cx: &App) -> f32 {
        let picture = if self.header_has_picture(window, cx) {
            HEADER_LEAD_SIZE + HEADER_GAP
        } else {
            0.
        };
        self.room_beside_buttons(window, cx) - picture
    }
    fn room_beside_buttons(&self, window: &Window, cx: &App) -> f32 {
        self.header_width(window, cx)
            - 2. * HEADER_PADDING
            - 2. * self.header_gap()
            - self.header_buttons_width().get()
    }
    /// A channel gives up its picture only when the name needs the room.
    fn header_has_picture(&self, window: &Window, cx: &App) -> bool {
        if self.header_overflows() {
            return false;
        }
        if self.channel_id().is_none() {
            return true;
        }
        let back = if self.in_thread() {
            BACK_ARROW_WIDTH
        } else {
            0.
        };
        let needed = back + HEADER_LEAD_SIZE + HEADER_GAP + self.title_min_width();
        self.room_beside_buttons(window, cx) >= needed
    }
    /// As drawn last. Known from the first frame when a chat or channel is opened again.
    fn header_buttons_width(&self) -> Rc<Cell<f32>> {
        let id = self.conversation_id().unwrap_or_default();
        self.header_buttons_width
            .borrow_mut()
            .entry(id)
            .or_default()
            .clone()
    }
    fn title_min_width(&self) -> f32 {
        // Only the title of a chat has a badge or a rename button.
        let extras = match self.channel_id() {
            Some(_) => 0.,
            None => self.header_fit.title_extras_room(),
        };
        self.header_title_width.get().min(TITLE_MIN_WIDTH) + extras
    }
    /// Notes the title and which buttons this frame draws, before anything asks whether they fit.
    pub(super) fn note_header(&self, window: &Window, cx: &App) {
        let state = self.app.read(cx);
        self.header_in_meeting.set(self.is_in_meeting(state));
        self.header_call_faces.set(self.call_faces(state));
        self.header_has_copilot.set(self.copilot_offered(cx));
        let title_width = self.current.as_ref().map_or(0., |current| {
            let title = channel_name(state, &current.selection).unwrap_or(&current.title);
            header_text_width(title, px(TITLE_TEXT_SIZE), window)
        });
        self.header_title_width.set(title_width);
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

    /// Agent pictures in the participants popup come from the bot profile,
    /// fetched like a 1:1 bot's icon.
    fn request_bot_avatars(&self, current: &Current, cx: &mut Context<Self>) {
        let Selection::Chat(chat_id) = &current.selection else {
            return;
        };
        let app = self.app.read(cx);
        let Some(chat) = app.sidebar.chats.iter().find(|chat| &chat.id == chat_id) else {
            return;
        };
        let wanted: Vec<String> = chat
            .bots
            .iter()
            .filter_map(|bot| bot.user_id.clone())
            .filter(|key| app.directory.avatar(key).is_none())
            .collect();
        if wanted.is_empty() {
            return;
        }
        let app = self.app.clone();
        cx.defer(move |cx| {
            app.update(cx, |state, cx| state.request_avatars(wanted, cx));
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
        self.request_bot_avatars(current, cx);
        let has_picture = self.header_has_picture(window, cx);
        let back = self
            .in_thread()
            .then(|| self.back_to_channel_button(window, cx));
        let app = self.app.read(cx);
        let directory = &app.directory;
        let me = directory.me.as_ref();
        let mut lead: Option<AnyElement> = None;
        let mut subline = String::new();
        let mut subline_device_icon: Option<&'static str> = None;
        let mut stack: Option<AnyElement> = None;
        let mut rename: Option<AnyElement> = None;
        let mut names_title: Option<Div> = None;
        let mut external: Option<AnyElement> = None;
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
                                        PictureOf::Chat(chat_id.clone()),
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
                            chat.members.len(),
                            chat_header_actions::member_count(chat.members.len())
                                .debug_selector(|| MEMBERS_BUTTON.into()),
                            &self.members_open,
                        ));
                    }
                    if app.chat_has_external_member(chat_id) {
                        external = Some(
                            chat_header_actions::external_badge(!is_one_on_one(chat))
                                .into_any_element(),
                        );
                    }
                }
            }
            Selection::Channel(channel_id) => {
                let team = app.channel_team(channel_id);
                let (name, key) = team
                    .map_or((current.title.as_str(), current.title.as_str()), |entry| {
                        (entry.team.name.as_str(), entry.team.id.as_str())
                    });
                let photo = team.and_then(|entry| {
                    app.directory
                        .avatar(&teams_core::team_avatar_key(&entry.team.id))
                });
                lead = Some(team_avatar(photo, name, key, 36., 9.));
                if let Some(name) = channel_name(app, &current.selection) {
                    header_title = name.to_owned();
                }
            }
        }
        let header = h_flex()
            .w_full()
            .h(px(HEADER_HEIGHT))
            .flex_none()
            .px(px(HEADER_PADDING))
            .items_center();
        let channel_note = match current.mode {
            ViewMode::Flat => None,
            ViewMode::ThreadList => Some(self.posts_label(cx)),
            ViewMode::Thread(_) => Some(tr("conversation.header.conversation")),
        };
        if let Some(note) = channel_note {
            subline = note;
            subline_device_icon = None;
        }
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
            fit.drawing(tabs.is_some());
        }
        if self.header_fit.drawing_title_extras(has_title_extras) {
            window.request_animation_frame();
        }
        let title_extras = has_title_extras.then(|| {
            h_flex()
                .relative()
                .flex_none()
                .gap(px(TITLE_EXTRAS_GAP))
                .items_center()
                .children(external)
                .children(rename)
                .child(self.header_fit.record_title_extras())
        });
        let inline_tabs = tabs.map(|tabs| {
            h_flex()
                .relative()
                .h_full()
                .flex_1()
                .when_some(self.header_fit.folded_width(), |row, width| {
                    row.min_w(px(width))
                })
                .child(tabs)
                .when(draggable, |row| row.child(drag_area(div().flex_1())))
                .children(fit.map(HeaderFit::record_tabs_slot))
                .child(self.header_fit.record_tab_room())
        });
        let divided = !overflow
            && matches!(current.selection, Selection::Chat(_))
            && (!call_controls.is_empty() || stack.is_some());
        let gap = self.header_gap();
        let shared_badges = self.shared_channel_badges(&current.selection, cx);
        let channel_more = self.channel_more_button(cx);
        let details_in_menu = channel_more.is_some() && self.channel_details_in_menu();
        let buttons = h_flex()
            .relative()
            .flex_none()
            .gap(px(gap))
            .items_center()
            .child(record_width(&self.header_buttons_width()))
            .when(!shared_badges.is_empty(), |buttons| {
                // Close together, so the channel name keeps its room.
                buttons.child(h_flex().children(shared_badges))
            })
            .children(call_controls)
            .children(stack)
            .when(divided, |buttons| buttons.child(header_divider()))
            .when(!overflow, |buttons| {
                buttons
                    .children(self.copilot_button(cx))
                    .children(self.chat_find_button(cx))
            })
            .children(self.channel_find_button(cx))
            .when(!overflow && !details_in_menu, |buttons| {
                buttons.children(self.channel_details_button(cx))
            })
            .children(channel_more)
            .children(self.chat_more_button(overflow, cx))
            .children(self.pop_in_button(cx));
        header
            .relative()
            .gap(px(gap))
            .child(record_width(&self.header_width))
            .children(fit.map(HeaderFit::record_header))
            .when(sync.shown_at.is_some() || loading_window, |header| {
                header.child(progress_bar())
            })
            .children(back)
            .when(has_picture, |header| {
                let lead = lead.map(|lead| div().flex_none().mr(px(HEADER_GAP - gap)).child(lead));
                header.children(lead)
            })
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
                                    .text_size(px(TITLE_TEXT_SIZE))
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
            .child(buttons)
            .children(fit.map(HeaderFit::content_end_marker))
    }
    /// Teams' marks left of "Meet now" on a shared channel.
    fn shared_channel_badges(
        &self,
        selection: &Selection,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let Selection::Channel(channel_id) = selection else {
            return Vec::new();
        };
        let app = self.app.read(cx);
        let shared = app.channel_team(channel_id).is_some_and(|team| {
            team.channels.iter().any(|channel| {
                &channel.id == channel_id
                    && (channel.membership_type.as_deref())
                        .is_some_and(|kind| kind.eq_ignore_ascii_case("shared"))
            })
        });
        if !shared {
            return Vec::new();
        }
        let other_orgs = (app.store.channel_has_external_members(channel_id)).unwrap_or(false);
        let badge = |id: &'static str, name: &'static str, label: &'static str| {
            div()
                .id(id)
                .flex_none()
                .p(px(1.))
                .tooltip(move |window, cx| Tooltip::new(tr(label)).build(window, cx))
                .child(symbol(name, 18., theme::text_muted()))
                .into_any_element()
        };
        let mut badges = vec![badge(
            "shared-channel",
            "shared_channel",
            "sidebar.shared_channel",
        )];
        if other_orgs {
            badges.push(badge(
                "external-channel",
                "external_channel",
                "sidebar.shared_with_other_orgs",
            ));
        }
        badges
    }

    /// Only the arrow in a narrow header, so the title keeps its room.
    fn back_to_channel_button(&self, window: &Window, cx: &mut Context<Self>) -> Stateful<Div> {
        let label = tr("conversation.header.back_to_channel");
        let room = self.title_and_tabs_room(window, cx) - self.title_min_width();
        let label_width = header_text_width(&label, theme::text_label(), window);
        let narrow = room < BACK_ARROW_WIDTH + BACK_LABEL_SPACING + label_width;
        h_flex()
            .id(BACK_TO_CHANNEL_TAG)
            .role(Role::Button)
            .aria_label(label.clone())
            .debug_selector(|| BACK_TO_CHANNEL_TAG.into())
            .flex_none()
            .gap(px(2.))
            .pl(px(4.))
            .pr(px(if narrow { 4. } else { 8. }))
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
            .map(|button| {
                if narrow {
                    button.tooltip(move |window, cx| Tooltip::new(label.clone()).build(window, cx))
                } else {
                    button.child(label)
                }
            })
    }
    pub(super) fn pop_in_button(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if !self.popped_out {
            return None;
        }
        Some(
            Button::new("chat-pop-in")
                .icon(IconName::SquareArrowDownLeft)
                .ghost()
                .size(px(POP_IN_BUTTON_SIZE))
                .rounded(px(8.))
                .tooltip(chat_pop_out::pop_in_tooltip())
                .on_click(cx.listener(|this, _, window, cx| this.return_to_main_window(window, cx)))
                .into_any_element(),
        )
    }

    #[cfg(any(test, feature = "test-support"))]
    pub fn says_not_sent(&self) -> bool {
        self.stays_for.get().is_some()
    }

    /// Why the window stayed, until nothing holds it any more.
    pub(super) fn not_sent_bar(&self, cx: &App) -> Option<Stateful<Div>> {
        let leaving = self.stays_for.get()?;
        if !self.holds_unstored(cx) {
            self.stays_for.set(None);
            return None;
        }
        let reason = match leaving {
            Leaving::Return => "chat_pop_out.not_sent",
            Leaving::Close if self.draft_active => "chat_pop_out.close_again_new_chat",
            Leaving::Close => "chat_pop_out.close_again",
        };
        Some(
            read_news(reason, tr(reason))
                .px(px(20.))
                .py_1()
                .text_xs()
                .bg(theme::amber().opacity(0.15))
                .text_color(theme::amber()),
        )
    }

    /// Back to the main window from a window of its own. It would take a file, an edit or a reply
    /// under a post with it, so with one of these it stays and says so.
    pub fn return_to_main_window(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(current) = &self.current else {
            return;
        };
        let (selection, thread_root) = (current.selection.clone(), self.pinned_thread.clone());
        if !self.save_all_typed(cx) {
            self.stays_for.set(Some(Leaving::Return));
            cx.notify();
            return;
        }
        let app = self.app.clone();
        chat_pop_out::return_to_main_window(&app, selection, thread_root, window, cx);
    }

    /// Whether the window may close. What is typed is saved as a draft. With something no draft
    /// holds it says so and stays the first time; closing it again throws that away.
    pub(in crate::views) fn may_close(&mut self, cx: &mut Context<Self>) -> bool {
        self.save_typed_drafts(cx);
        if !self.holds_unstored(cx) || self.stays_for.get() == Some(Leaving::Close) {
            return true;
        }
        self.stays_for.set(Some(Leaving::Close));
        cx.notify();
        false
    }
}

pub(super) fn drag_area(area: Div) -> Div {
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
