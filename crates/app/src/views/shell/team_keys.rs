use calling::AcceptMode;
use gpui_kit::*;
use teams_core::{ForcedAvailability, ForcedKind};

use super::AppShell;
use crate::app_state::AppState;
use crate::chat_filter::ChatFilterPill;
use crate::nav_history::Direction;
use crate::sidebar_model::Step;
use crate::views::shortcuts::{
    AcceptAudioCall, AcceptCall, FilterChannels, FocusChatList, FocusMessages, GoToComposeBox,
    NextListSection, NextUnreadConversation, OpenHeaderTab, OpenHelp, OpenHistoryMenu,
    PreviousListSection, PreviousUnreadConversation, ReactToLastMessage, ReplyToLastMessage,
    SetPresenceAvailable, SetPresenceAway, SetPresenceBeRightBack, SetPresenceBusy,
    SetPresenceDoNotDisturb, ShowCommands, ToggleBackgroundBlur, ToggleCallSpeaker, ToggleDetails,
    ToggleLiveCaptions,
};

fn force_presence(state: &Entity<AppState>, kind: ForcedKind, cx: &mut App) {
    let forced = ForcedAvailability {
        kind,
        expires_at: None,
    };
    state.update(cx, |state, cx| state.set_own_availability(Some(forced), cx));
}

fn presence_listener<A: Action>(
    state: &Entity<AppState>,
    kind: ForcedKind,
) -> impl Fn(&A, &mut Window, &mut App) + 'static {
    let state = state.clone();
    move |_, _, cx| force_presence(&state, kind, cx)
}

impl AppShell {
    pub(super) fn team_keys(&self, shell: Stateful<Div>, cx: &mut Context<Self>) -> Stateful<Div> {
        shell
            .on_action(cx.listener(|this, _: &GoToComposeBox, window, cx| {
                this.close_lightbox(window, cx);
                this.conversation.update(cx, |conversation, cx| {
                    conversation.focus_composer(window, cx)
                });
            }))
            .on_action(cx.listener(|this, _: &ShowCommands, window, cx| {
                this.close_lightbox(window, cx);
                this.conversation.update(cx, |conversation, cx| {
                    conversation.show_commands(window, cx)
                });
            }))
            .on_action(cx.listener(|this, _: &ToggleDetails, window, cx| {
                this.close_lightbox(window, cx);
                this.conversation
                    .update(cx, |conversation, cx| conversation.toggle_details_pane(cx));
            }))
            .on_action(cx.listener(|this, tab: &OpenHeaderTab, window, cx| {
                this.close_lightbox(window, cx);
                this.conversation.update(cx, |conversation, cx| {
                    conversation.open_header_tab(tab.0, window, cx)
                });
            }))
            .on_action(cx.listener(|this, _: &FilterChannels, _, cx| {
                this.sidebar.update(cx, |sidebar, cx| {
                    sidebar.toggle_pill(ChatFilterPill::Channels, cx)
                });
            }))
            .on_action(cx.listener(|this, _: &OpenHelp, _, cx| {
                let store = this.state.read(cx).store.clone();
                let page = app_base::repository::repository_url("#readme");
                crate::external_browser::open_url(cx, &store, &page);
            }))
            .on_action(cx.listener(|this, _: &ReplyToLastMessage, window, cx| {
                this.close_lightbox(window, cx);
                this.conversation.update(cx, |conversation, cx| {
                    conversation.reply_to_latest_from_others(window, cx)
                });
            }))
            .on_action(cx.listener(|this, _: &ReactToLastMessage, window, cx| {
                if !this.conversation_shown(cx) {
                    return;
                }
                this.close_lightbox(window, cx);
                this.conversation.update(cx, |conversation, cx| {
                    conversation.react_to_latest(window, cx)
                });
            }))
            .on_action(cx.listener(|this, _: &ToggleCallSpeaker, _, cx| {
                this.state
                    .update(cx, |state, cx| state.toggle_call_speaker(cx));
            }))
            .on_action(cx.listener(|this, _: &FocusChatList, window, cx| {
                this.act_on_list(|list, window, cx| list.focus_list(window, cx), window, cx)
            }))
            .on_action(cx.listener(|this, _: &NextListSection, window, cx| {
                this.act_on_list(
                    |list, window, cx| list.focus_section(Step::Next, window, cx),
                    window,
                    cx,
                )
            }))
            .on_action(cx.listener(|this, _: &PreviousListSection, window, cx| {
                this.act_on_list(
                    |list, window, cx| list.focus_section(Step::Previous, window, cx),
                    window,
                    cx,
                )
            }))
            .on_action(cx.listener(|this, _: &OpenHistoryMenu, window, cx| {
                this.toggle_nav_menu(Direction::Back, window, cx)
            }))
            .on_action(cx.listener(|this, _: &FocusMessages, window, cx| {
                if !this.conversation_shown(cx) {
                    return;
                }
                this.close_lightbox(window, cx);
                if this.quick_view_shown(cx) {
                    (this.quick_pane).update(cx, |pane, cx| pane.focus_list(window, cx));
                    return;
                }
                this.conversation.update(cx, |conversation, cx| {
                    conversation.focus_messages(window, cx)
                });
            }))
            .on_action(
                cx.listener(|this, _: &PreviousUnreadConversation, window, cx| {
                    this.close_lightbox(window, cx);
                    this.select_unread(Step::Previous, cx);
                }),
            )
            .on_action(cx.listener(|this, _: &NextUnreadConversation, window, cx| {
                this.close_lightbox(window, cx);
                this.select_unread(Step::Next, cx);
            }))
            .on_action(presence_listener::<SetPresenceAvailable>(
                &self.state,
                ForcedKind::Available,
            ))
            .on_action(presence_listener::<SetPresenceBusy>(
                &self.state,
                ForcedKind::Busy,
            ))
            .on_action(presence_listener::<SetPresenceDoNotDisturb>(
                &self.state,
                ForcedKind::DoNotDisturb,
            ))
            .on_action(presence_listener::<SetPresenceBeRightBack>(
                &self.state,
                ForcedKind::BeRightBack,
            ))
            .on_action(presence_listener::<SetPresenceAway>(
                &self.state,
                ForcedKind::Away,
            ))
            .on_action(cx.listener(|this, _: &AcceptCall, _, cx| {
                this.accept_or_pass_on(AcceptMode::Video, cx);
            }))
            .on_action(cx.listener(|this, _: &AcceptAudioCall, _, cx| {
                this.accept_or_pass_on(AcceptMode::Audio, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleBackgroundBlur, _, cx| {
                this.state
                    .update(cx, |state, cx| state.toggle_call_background_blur(cx));
            }))
            .on_action(cx.listener(|this, _: &ToggleLiveCaptions, _, cx| {
                this.state
                    .update(cx, |state, cx| state.toggle_call_captions(cx));
            }))
    }

    /// The keys that accept a call can start another one while none rings in any account. They must
    /// not do that right after a call was answered, which would end it, or after the caller gave up.
    fn accept_or_pass_on(&mut self, mode: AcceptMode, cx: &mut Context<Self>) {
        if !self.state.read(cx).call_coming() && !self.notifications.read(cx).call_coming(cx) {
            cx.propagate();
            return;
        }
        self.state
            .update(cx, |state, cx| state.accept_ringing_call(mode, cx));
    }

    fn select_unread(&mut self, step: Step, cx: &mut Context<Self>) {
        let target = self.state.read(cx).adjacent_unread_chat_selection(step);
        if let Some(selection) = target {
            self.sidebar
                .update(cx, |sidebar, cx| sidebar.show_chats(cx));
            self.state
                .update(cx, |state, cx| state.select(selection, cx));
        }
    }
}
