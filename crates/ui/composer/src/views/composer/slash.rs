use std::ops::Range;
use std::rc::Rc;

use app_ui_kit::spoken::{SpokenControl as _, joined};
use app_ui_kit::suggestions::{SuggestionList, Suggestions as _};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{ForcedAvailability, ForcedKind};

use super::{Composer, ComposerEvent};
use crate::call::target::is_echo_chat;
use crate::chat_members::can_leave;
use crate::i18n::tr;
use crate::theme::{self, ElevatedSurface as _};
use crate::views::actions::OpenSwitcher;
use crate::views::app_hooks::pop_out_conversation;
use crate::views::channel_admin_dialogs::confirm_leave_channel;
use crate::views::chat_menu::{confirm_leave, confirm_remove_history};
use crate::views::notifications_dialog::open_notifications;
use crate::views::shortcuts::{OpenSettings, ShowShortcuts};

const GROUP_KIND: &str = "group";
const MEETING_KIND: &str = "meeting";
const WIDTH: f32 = 380.;
const ROW_HEIGHT: f32 = 32.;
pub(super) const HEADER_HEIGHT: f32 = 28.;
const VISIBLE_ROWS: usize = 8;
const NAME_WIDTH: f32 = 128.;
pub const HEADER: &str = "composer.slash.header";
pub const NO_RESULTS: &str = "composer.slash.no_results";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlashCommand {
    Presence(ForcedKind),
    ResetPresence,
    CodeBlock,
    Gif,
    Goto,
    Hide,
    LeaveChannel,
    LeaveChat,
    LeaveMeeting,
    MeetNow,
    Mute,
    ChatNotifications,
    ChannelNotifications,
    Unmute,
    Participants,
    Record,
    RecordClip,
    RemoveHistory,
    ScheduleMessage,
    Settings,
    Shortcuts,
    Window,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SlashContext {
    pub chat: bool,
    pub notes: bool,
    pub group: bool,
    pub muted: bool,
    pub meeting: bool,
    /// The user may leave this chat or channel.
    pub can_leave: bool,
    pub can_call: bool,
    pub can_attach: bool,
    pub can_record: bool,
    pub can_record_clip: bool,
    pub open_conversation: bool,
    /// A channel of which the user can choose the notifications.
    pub channel_notifications: bool,
}

impl SlashCommand {
    pub const ALL: [SlashCommand; 27] = [
        SlashCommand::Presence(ForcedKind::Available),
        SlashCommand::Presence(ForcedKind::Away),
        SlashCommand::Presence(ForcedKind::BeRightBack),
        SlashCommand::Presence(ForcedKind::Busy),
        SlashCommand::CodeBlock,
        SlashCommand::Presence(ForcedKind::DoNotDisturb),
        SlashCommand::Gif,
        SlashCommand::Goto,
        SlashCommand::Hide,
        SlashCommand::LeaveChannel,
        SlashCommand::LeaveChat,
        SlashCommand::LeaveMeeting,
        SlashCommand::MeetNow,
        SlashCommand::Mute,
        SlashCommand::ChatNotifications,
        SlashCommand::ChannelNotifications,
        SlashCommand::Presence(ForcedKind::Offline),
        SlashCommand::Participants,
        SlashCommand::Record,
        SlashCommand::RecordClip,
        SlashCommand::RemoveHistory,
        SlashCommand::ResetPresence,
        SlashCommand::ScheduleMessage,
        SlashCommand::Settings,
        SlashCommand::Shortcuts,
        SlashCommand::Unmute,
        SlashCommand::Window,
    ];

    pub fn name(self) -> &'static str {
        match self {
            SlashCommand::Presence(ForcedKind::Available) => "available",
            SlashCommand::Presence(ForcedKind::Away) => "away",
            SlashCommand::Presence(ForcedKind::BeRightBack) => "brb",
            SlashCommand::Presence(ForcedKind::Busy) => "busy",
            SlashCommand::Presence(ForcedKind::DoNotDisturb) => "dnd",
            SlashCommand::Presence(ForcedKind::Offline) => "offline",
            SlashCommand::ResetPresence => "reset",
            SlashCommand::Goto => "goto",
            SlashCommand::LeaveChat => "leavechat",
            SlashCommand::Mute => "mute",
            SlashCommand::Unmute => "unmute",
            SlashCommand::ScheduleMessage => "schedulemessage",
            SlashCommand::Settings => "settings",
            SlashCommand::Shortcuts => "shortcuts",
            SlashCommand::CodeBlock => "code",
            SlashCommand::Gif => "gif",
            SlashCommand::Hide => "hide",
            SlashCommand::LeaveChannel => "leavechannel",
            SlashCommand::LeaveMeeting => "leavemeeting",
            SlashCommand::MeetNow => "meetnow",
            SlashCommand::ChatNotifications | SlashCommand::ChannelNotifications => "notifications",
            SlashCommand::Participants => "participants",
            SlashCommand::Record | SlashCommand::RecordClip => "record",
            SlashCommand::RemoveHistory => "removehistory",
            SlashCommand::Window => "window",
        }
    }

    pub fn description(self) -> String {
        tr(match self {
            SlashCommand::Presence(ForcedKind::Available) => "composer.slash.desc_available",
            SlashCommand::Presence(ForcedKind::Away) => "composer.slash.desc_away",
            SlashCommand::Presence(ForcedKind::BeRightBack) => "composer.slash.desc_brb",
            SlashCommand::Presence(ForcedKind::Busy) => "composer.slash.desc_busy",
            SlashCommand::Presence(ForcedKind::DoNotDisturb) => "composer.slash.desc_dnd",
            SlashCommand::Presence(ForcedKind::Offline) => "composer.slash.desc_offline",
            SlashCommand::ResetPresence => "composer.slash.desc_reset",
            SlashCommand::Goto => "composer.slash.desc_goto",
            SlashCommand::LeaveChat => "composer.slash.desc_leavechat",
            SlashCommand::Mute => "composer.slash.desc_mute",
            SlashCommand::Unmute => "composer.slash.desc_unmute",
            SlashCommand::ScheduleMessage => "composer.slash.desc_schedulemessage",
            SlashCommand::Settings => "composer.slash.desc_settings",
            SlashCommand::Shortcuts => "composer.slash.desc_shortcuts",
            SlashCommand::CodeBlock => "composer.slash.desc_code",
            SlashCommand::Gif => "composer.slash.desc_gif",
            SlashCommand::Hide => "composer.slash.desc_hide",
            SlashCommand::LeaveChannel => "composer.slash.desc_leavechannel",
            SlashCommand::LeaveMeeting => "composer.slash.desc_leavemeeting",
            SlashCommand::MeetNow => "composer.slash.desc_meetnow",
            SlashCommand::ChatNotifications => "composer.slash.desc_notifications_chat",
            SlashCommand::ChannelNotifications => "composer.slash.desc_notifications_channel",
            SlashCommand::Participants => "composer.slash.desc_participants",
            SlashCommand::Record => "composer.slash.desc_record",
            SlashCommand::RecordClip => "composer.clip.title",
            SlashCommand::RemoveHistory => "composer.slash.desc_removehistory",
            SlashCommand::Window => "chat_pop_out.new_window",
        })
    }

    pub fn confirmation(self) -> Option<String> {
        Some(tr(match self {
            SlashCommand::Presence(ForcedKind::Available) => "composer.slash.done_available",
            SlashCommand::Presence(ForcedKind::Away) => "composer.slash.done_away",
            SlashCommand::Presence(ForcedKind::BeRightBack) => "composer.slash.done_brb",
            SlashCommand::Presence(ForcedKind::Busy) => "composer.slash.done_busy",
            SlashCommand::Presence(ForcedKind::DoNotDisturb) => "composer.slash.done_dnd",
            SlashCommand::Presence(ForcedKind::Offline) => "composer.slash.done_offline",
            SlashCommand::ResetPresence => "composer.slash.done_reset",
            _ => return None,
        }))
    }

    fn available_in(self, context: SlashContext) -> bool {
        match self {
            SlashCommand::LeaveChat => context.chat && context.group,
            SlashCommand::LeaveMeeting => context.meeting && context.can_leave,
            SlashCommand::LeaveChannel => !context.chat && context.can_leave,
            SlashCommand::Hide => context.chat,
            SlashCommand::RemoveHistory => {
                context.chat && !context.group && !context.meeting && !context.notes
            }
            SlashCommand::Participants => context.group || context.meeting,
            SlashCommand::MeetNow => context.group && context.can_call,
            SlashCommand::ChatNotifications => context.group,
            SlashCommand::ChannelNotifications => context.channel_notifications,
            SlashCommand::Gif => context.can_attach,
            SlashCommand::Record => context.can_record,
            SlashCommand::RecordClip => context.can_record_clip,
            SlashCommand::Window => context.open_conversation,
            SlashCommand::Mute => context.chat && !context.notes && !context.muted,
            SlashCommand::Unmute => context.chat && !context.notes && context.muted,
            SlashCommand::ScheduleMessage => context.chat && !context.notes,
            _ => true,
        }
    }
}

fn commands() -> impl Iterator<Item = SlashCommand> {
    SlashCommand::ALL.iter().copied()
}

/// The command query while the draft starts with "/" and the caret is still in its first word.
pub fn active_query(value: &str, cursor: usize) -> Option<(Range<usize>, String)> {
    if !value.starts_with('/') || cursor == 0 || cursor > value.len() {
        return None;
    }
    let typed = value.get(1..cursor)?;
    if typed.chars().any(char::is_whitespace) {
        return None;
    }
    let word_end = value
        .char_indices()
        .find(|(_, character)| character.is_whitespace())
        .map_or(value.len(), |(index, _)| index);
    if cursor < word_end {
        return None;
    }
    Some((0..cursor, typed.to_lowercase()))
}

pub fn matching(query: &str, context: SlashContext) -> Vec<SlashCommand> {
    let available: Vec<SlashCommand> = commands()
        .filter(|command| command.available_in(context))
        .collect();
    let starts = available
        .iter()
        .filter(|command| command.name().starts_with(query));
    let contains = available
        .iter()
        .filter(|command| !command.name().starts_with(query) && command.name().contains(query));
    let described = available.iter().filter(|command| {
        !command.name().contains(query) && command.description().to_lowercase().contains(query)
    });
    starts.chain(contains).chain(described).copied().collect()
}

pub struct SlashPopup {
    pub range: Range<usize>,
    pub query: String,
    pub commands: Vec<SlashCommand>,
    pub highlighted: usize,
    scroll: ScrollHandle,
}

impl SlashPopup {
    pub fn new(range: Range<usize>, query: String, commands: Vec<SlashCommand>) -> Self {
        SlashPopup {
            range,
            query,
            commands,
            highlighted: 0,
            scroll: ScrollHandle::new(),
        }
    }

    pub fn move_highlight(&mut self, delta: isize) {
        let count = self.commands.len() as isize;
        if count > 0 {
            self.highlighted = (self.highlighted as isize + delta).rem_euclid(count) as usize;
            self.scroll.scroll_to_item(self.highlighted);
        }
    }

    pub fn selected(&self) -> Option<SlashCommand> {
        self.commands.get(self.highlighted).copied()
    }
}

fn spoken_command(command: SlashCommand) -> String {
    joined([command.name().to_owned(), command.description()])
}

fn row(index: usize, command: SlashCommand, selected: bool) -> Stateful<Div> {
    h_flex()
        .id(ElementId::Name(format!("slash-row-{index}").into()))
        .flex_none()
        .h(px(ROW_HEIGHT))
        .px(px(8.))
        .gap(px(8.))
        .items_center()
        .rounded(px(6.))
        .cursor_pointer()
        .when(selected, |row| row.bg(theme::popup_hover()))
        .hover(|row| row.bg(theme::popup_hover()))
        .suggestion_row(spoken_command(command), index, selected)
        .child(
            div()
                .w(px(NAME_WIDTH))
                .flex_none()
                .truncate()
                .text_size(theme::text_label())
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(theme::text())
                .child(format!("/{}", command.name())),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(theme::text_small())
                .text_color(theme::text_muted())
                .child(command.description()),
        )
}

pub(super) fn label(text: String) -> Div {
    h_flex()
        .h(px(HEADER_HEIGHT))
        .px(px(8.))
        .items_center()
        .text_size(theme::text_small())
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme::text_muted())
        .child(text)
}

pub fn render(
    popup: &SlashPopup,
    on_pick: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> AnyElement {
    let on_pick = Rc::new(on_pick);
    let rows = popup.commands.iter().enumerate().map(|(index, command)| {
        let on_pick = on_pick.clone();
        row(index, *command, index == popup.highlighted)
            .on_press(move |_, window, cx| on_pick(index, window, cx))
    });
    let spoken = popup
        .selected()
        .map_or_else(|| tr(NO_RESULTS), spoken_command);
    let visible = popup.commands.len().clamp(1, VISIBLE_ROWS) as f32;
    v_flex()
        .id("slash-popup")
        .absolute()
        .bottom(relative(1.))
        .left_0()
        .mb(px(6.))
        .w(px(WIDTH))
        .p(px(4.))
        .rounded(px(10.))
        .flyout_surface()
        .occlude()
        .suggestion_list(SuggestionList {
            name: tr(HEADER),
            count: popup.commands.len(),
            highlighted: Some(popup.highlighted),
            spoken,
        })
        .child(label(tr(HEADER)))
        .when(popup.commands.is_empty(), |panel| {
            panel.child(
                h_flex()
                    .h(px(ROW_HEIGHT))
                    .flex_none()
                    .px(px(8.))
                    .items_center()
                    .text_size(theme::text_label())
                    .text_color(theme::text_muted())
                    .child(tr(NO_RESULTS)),
            )
        })
        .when(!popup.commands.is_empty(), |panel| {
            panel.child(
                v_flex()
                    .id("slash-rows")
                    .max_h(px(ROW_HEIGHT * visible))
                    .overflow_y_scrollbar()
                    .track_scroll(&popup.scroll)
                    .children(rows),
            )
        })
        .into_any_element()
}

impl Composer {
    fn slash_context(&self, cx: &App) -> SlashContext {
        let Some(conversation_id) = self.conversation_id.as_deref() else {
            return SlashContext::default();
        };
        let state = self.app.read(cx);
        let context = SlashContext {
            can_attach: self.can_add_attachments(cx),
            can_record: self.voice.is_none() && self.offers_voice(cx),
            can_record_clip: self.offers_clip(cx),
            open_conversation: true,
            ..SlashContext::default()
        };
        let Some(chat) = state
            .sidebar
            .chats
            .iter()
            .find(|chat| chat.id == conversation_id)
        else {
            return SlashContext {
                can_leave: state.channel_access(conversation_id).can_leave,
                channel_notifications: state.channel_notifications(conversation_id).is_some(),
                ..context
            };
        };
        SlashContext {
            chat: true,
            notes: teams_core::is_notes_chat(conversation_id),
            group: chat.kind == GROUP_KIND,
            meeting: chat.kind == MEETING_KIND,
            muted: chat.muted,
            can_leave: can_leave(chat, state.directory.me.as_ref()),
            can_call: !is_echo_chat(chat),
            ..context
        }
    }

    pub(super) fn update_slash(&mut self, cx: &mut Context<Self>) {
        let state = self.input.read(cx);
        let found = active_query(&state.value(), state.cursor()).filter(|_| self.editing.is_none());
        let Some((range, query)) = found else {
            self.slash_popup = None;
            self.slash_dismissed = false;
            return;
        };
        if self.slash_dismissed {
            return;
        }
        let unchanged = self
            .slash_popup
            .as_ref()
            .is_some_and(|popup| popup.query == query && popup.range == range);
        if unchanged {
            return;
        }
        let commands = matching(&query, self.slash_context(cx));
        self.slash_popup = Some(SlashPopup::new(range, query, commands));
    }

    /// The list opens from an empty message only, as it does when "/" is typed.
    pub fn show_commands(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus(window, cx);
        if self.editing.is_none() && self.input.read(cx).value().is_empty() {
            self.replace_text(0..0, "/", 0, window, cx);
            self.update_slash(cx);
            cx.notify();
        }
    }

    pub(super) fn accept_slash(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(popup) = self.slash_popup.take() else {
            return;
        };
        let Some(command) = popup.selected() else {
            return;
        };
        let typed_end = popup.range.end;
        self.replace_text(popup.range, "", typed_end, window, cx);
        self.run_slash_command(command, window, cx);
        cx.notify();
    }

    fn run_slash_command(
        &mut self,
        command: SlashCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let chat_id = self.conversation_id.clone().unwrap_or_default();
        match command {
            SlashCommand::Presence(kind) => self.set_presence(
                Some(ForcedAvailability {
                    kind,
                    expires_at: None,
                }),
                command,
                cx,
            ),
            SlashCommand::ResetPresence => self.set_presence(None, command, cx),
            SlashCommand::Goto => window.dispatch_action(Box::new(OpenSwitcher), cx),
            SlashCommand::Settings => window.dispatch_action(Box::new(OpenSettings), cx),
            SlashCommand::Shortcuts => window.dispatch_action(Box::new(ShowShortcuts), cx),
            SlashCommand::ScheduleMessage => self.open_schedule_menu(cx),
            SlashCommand::Mute | SlashCommand::Unmute => {
                let muted = command == SlashCommand::Mute;
                self.app
                    .update(cx, |state, cx| state.set_chat_muted(&chat_id, muted, cx));
            }
            SlashCommand::CodeBlock => self.toggle_code_block(window, cx),
            SlashCommand::Gif => self.gif_wanted.set(true),
            SlashCommand::Record => self.press_voice(cx),
            SlashCommand::RecordClip => self.open_clip_dialog(window, cx),
            SlashCommand::Participants => cx.emit(ComposerEvent::ShowParticipants),
            SlashCommand::Hide => self
                .app
                .update(cx, |state, cx| state.hide_chat(&chat_id, cx)),
            SlashCommand::MeetNow => self
                .app
                .update(cx, |state, cx| state.start_chat_call(&chat_id, cx)),
            SlashCommand::Window => {
                let app = self.app.clone();
                cx.defer(move |cx| pop_out_conversation(&app, &chat_id, cx));
            }
            SlashCommand::ChatNotifications | SlashCommand::ChannelNotifications => {
                open_notifications(&self.app, &chat_id, window, cx)
            }
            SlashCommand::RemoveHistory => confirm_remove_history(&self.app, &chat_id, window, cx),
            SlashCommand::LeaveChannel => {
                confirm_leave_channel(self.app.clone(), &chat_id, window, cx)
            }
            SlashCommand::LeaveChat | SlashCommand::LeaveMeeting => {
                let Some(chat) = self
                    .app
                    .read(cx)
                    .sidebar
                    .chats
                    .iter()
                    .find(|chat| chat.id == chat_id)
                    .cloned()
                else {
                    return;
                };
                let title = crate::app_state::chat_title(&chat);
                confirm_leave(&self.app, &chat_id, &title, chat.members.len(), window, cx);
            }
        }
    }

    fn set_presence(
        &mut self,
        forced: Option<ForcedAvailability>,
        command: SlashCommand,
        cx: &mut Context<Self>,
    ) {
        self.app.update(cx, |state, cx| {
            state.set_own_availability(forced, cx);
            if let Some(text) = command.confirmation() {
                state.raise_notice(text, None, cx);
            }
        });
    }

    pub(super) fn render_slash_popup(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let popup = self.slash_popup.as_ref()?;
        let composer = cx.entity().downgrade();
        Some(render(popup, move |index, window, cx| {
            composer
                .update(cx, |this, cx| {
                    if let Some(popup) = this.slash_popup.as_mut() {
                        popup.highlighted = index;
                    }
                    this.accept_slash(window, cx);
                })
                .ok();
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::{SlashCommand, SlashContext, active_query, matching};

    fn chat() -> SlashContext {
        SlashContext {
            chat: true,
            ..SlashContext::default()
        }
    }

    #[test]
    fn notifications_are_offered_in_group_chats_and_channels_as_in_teams() {
        let offered = |context| matching("notifications", context);
        assert!(offered(chat()).is_empty());
        let group = SlashContext {
            group: true,
            ..chat()
        };
        assert_eq!(offered(group), [SlashCommand::ChatNotifications]);
        let channel = SlashContext {
            channel_notifications: true,
            ..SlashContext::default()
        };
        assert_eq!(offered(channel), [SlashCommand::ChannelNotifications]);
    }

    #[test]
    fn a_slash_at_the_start_opens_the_list() {
        assert_eq!(active_query("/", 1), Some((0..1, String::new())));
        assert_eq!(active_query("/Aw", 3), Some((0..3, "aw".to_owned())));
    }

    #[test]
    fn a_slash_later_in_the_text_or_after_a_space_does_not_open() {
        assert_eq!(active_query("hi /away", 8), None);
        assert_eq!(active_query("/away now", 9), None);
        assert_eq!(active_query("/away", 0), None);
        assert_eq!(active_query("/away", 2), None);
    }

    #[test]
    fn the_list_is_sorted_by_name_like_teams() {
        let names: Vec<&str> = matching("", chat())
            .iter()
            .map(|command| command.name())
            .collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        assert_eq!(names, sorted);
        assert!(names.contains(&"mute") && !names.contains(&"unmute"));
        assert!(!names.contains(&"leavechat"));
    }

    #[test]
    fn name_prefix_matches_come_before_description_matches() {
        let found = matching("b", chat());
        assert_eq!(found[0].name(), "brb");
        assert_eq!(found[1].name(), "busy");
        assert!(found.iter().any(|command| command.name() == "available"));
        assert_eq!(matching("status", chat())[0].name(), "available");
    }

    #[test]
    fn commands_follow_the_conversation() {
        let group_muted = SlashContext {
            chat: true,
            group: true,
            muted: true,
            ..SlashContext::default()
        };
        let names: Vec<&str> = matching("", group_muted)
            .iter()
            .map(|command| command.name())
            .collect();
        assert!(
            names.contains(&"leavechat") && names.contains(&"unmute") && !names.contains(&"mute")
        );
        let notes = SlashContext {
            chat: true,
            notes: true,
            ..SlashContext::default()
        };
        let names: Vec<&str> = matching("", notes)
            .iter()
            .map(|command| command.name())
            .collect();
        assert!(!names.contains(&"mute") && !names.contains(&"schedulemessage"));
        let channel: Vec<&str> = matching("", SlashContext::default())
            .iter()
            .map(|command| command.name())
            .collect();
        assert!(channel.contains(&"goto") && !channel.contains(&"leavechat"));
    }

    fn names(context: SlashContext) -> Vec<&'static str> {
        matching("", context)
            .iter()
            .map(|command| command.name())
            .collect()
    }

    #[test]
    fn a_command_is_offered_only_where_it_does_something() {
        let one_on_one = names(chat());
        assert!(one_on_one.contains(&"hide") && one_on_one.contains(&"removehistory"));
        assert!(!one_on_one.contains(&"participants") && !one_on_one.contains(&"meetnow"));

        let group = names(SlashContext {
            group: true,
            can_call: true,
            ..chat()
        });
        assert!(group.contains(&"meetnow") && group.contains(&"participants"));
        assert!(!group.contains(&"removehistory") && !group.contains(&"leavemeeting"));

        let meeting = names(SlashContext {
            meeting: true,
            can_leave: true,
            ..chat()
        });
        assert!(meeting.contains(&"leavemeeting") && meeting.contains(&"participants"));
        assert!(!meeting.contains(&"leavechat") && !meeting.contains(&"leavechannel"));

        let channel = names(SlashContext {
            can_leave: true,
            open_conversation: true,
            ..SlashContext::default()
        });
        assert!(channel.contains(&"leavechannel") && channel.contains(&"window"));
        assert!(!channel.contains(&"hide") && !channel.contains(&"gif"));
    }
}
