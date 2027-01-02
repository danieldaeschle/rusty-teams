//! Answers to the newest message as buttons above the composer: from the bot that wrote it, or
//! from Teams.
use app_ui_kit::spoken::SpokenControl as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::menu::{ContextMenuExt as _, PopupMenuItem};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use teams_core::{Draft, SuggestedReply, Suggestion};

use super::super::widgets::menu_icon;
use super::ConversationView;
use crate::app_state::Selection;
use crate::i18n::tr;
use crate::outgoing::Outgoing;
use crate::rows::Row;
use crate::theme;

pub(super) const SUGGESTED_REPLIES_TAG: &str = "suggested-replies";

#[derive(Default)]
pub(super) struct Suggestions {
    /// The message they answer.
    newest: String,
    shown: Vec<Suggestion>,
    by_bot: bool,
}

impl ConversationView {
    fn suggestions(&self, cx: &App) -> Suggestions {
        let Some(Selection::Chat(chat_id)) =
            self.current.as_ref().map(|current| &current.selection)
        else {
            return Suggestions::default();
        };
        if self.draft_active || self.is_detached() || !self.pending.is_empty() {
            return Suggestions::default();
        }
        let state = self.app.read(cx);
        let rows = self.rows.borrow();
        let newest = rows.iter().rev().find_map(|row| match row {
            Row::Message(message) => Some(message),
            _ => None,
        });
        let (Some(me), Some(newest)) = (state.directory.me.as_ref(), newest) else {
            return Suggestions::default();
        };
        let of_bot = newest
            .bot_notes
            .as_ref()
            .map(|notes| notes.replies_of(&me.user_id))
            .unwrap_or_default();
        let key = newest.key.clone();
        if self.suggestions_put_away.as_ref() == Some(&key) {
            return Suggestions::default();
        }
        if !of_bot.is_empty() {
            return Suggestions {
                newest: key,
                shown: of_bot.iter().cloned().map(Suggestion::Reply).collect(),
                by_bot: true,
            };
        }
        if newest.own || newest.deleted || self.pinned_thread.is_some() {
            return Suggestions::default();
        }
        let edited_at = newest.edited.then(|| {
            let stored = state.store.message(chat_id, &key).ok().flatten();
            stored
                .and_then(|record| record.edited_at)
                .unwrap_or(chrono::DateTime::<chrono::Utc>::MAX_UTC)
        });
        let mut shown = state.suggested_replies(chat_id, &key, edited_at);
        if !self.composer.read(cx).takes_files(cx) {
            shown.retain(|suggestion| *suggestion != Suggestion::ShareFile);
        }
        Suggestions {
            newest: key,
            shown,
            by_bot: false,
        }
    }

    pub(super) fn suggestions_follow_scroll(&self, cx: &App) -> bool {
        let hidden = self.suggestions_hidden.get();
        hidden.is_some_and(|hidden| hidden != self.scroller.read(cx).is_scrolled_up())
    }

    pub(super) fn follow_suggested_replies(&self, chat_id: &str, cx: &mut Context<Self>) {
        if self.conversation_id().as_deref() == Some(chat_id) {
            cx.notify();
        }
    }

    fn send_suggested(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let outgoing = Outgoing {
            draft: Draft::plain(text),
            ..Outgoing::from_markdown("")
        };
        self.send(outgoing, window, cx);
    }

    /// The answer goes into the box behind what is there, and the others go away.
    pub(super) fn edit_suggested(
        &mut self,
        newest: &str,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.suggestions_put_away = Some(newest.to_owned());
        self.composer.update(cx, |composer, cx| {
            composer.add_text(text, window, cx);
            composer.focus(window, cx);
        });
        cx.notify();
    }

    pub(super) fn render_suggested_replies(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let suggestions = self.suggestions(cx);
        self.suggestions_hidden.set(None);
        if suggestions.shown.is_empty() || self.write_lock(cx).is_some() {
            return None;
        }
        let newest = suggestions.newest;
        let reads_older = self.scroller.read(cx).is_scrolled_up();
        self.suggestions_hidden.set(Some(reads_older));
        let buttons: Vec<AnyElement> = suggestions
            .shown
            .into_iter()
            .enumerate()
            .map(|(index, suggestion)| match suggestion {
                Suggestion::Reply(reply) => reply_button(index, &newest, reply, cx),
                Suggestion::ShareFile => {
                    let label = tr("conversation.suggested_file");
                    suggestion_button(index, label)
                        .on_press(cx.listener(|this, _, window, cx| {
                            this.composer
                                .update(cx, |composer, cx| composer.open_attach_menu(window, cx));
                        }))
                        .into_any_element()
                }
            })
            .collect();
        Some(
            v_flex()
                .debug_selector(|| SUGGESTED_REPLIES_TAG.into())
                .px(px(20.))
                .pb(px(8.))
                .gap(px(4.))
                // They keep their place, or the list would move while it scrolls.
                .when(reads_older, |column| column.invisible())
                .child(
                    h_flex()
                        .id("suggested-replies")
                        .group_named(tr("conversation.suggested_replies"))
                        .flex_wrap()
                        .justify_end()
                        .gap(px(8.))
                        .children(buttons),
                )
                .when(suggestions.by_bot, |column| {
                    column.child(
                        h_flex()
                            .justify_end()
                            .text_size(theme::text_caption())
                            .text_color(theme::text_muted())
                            .child(tr("conversation.suggested_by_bot")),
                    )
                })
                .into_any_element(),
        )
    }
}

fn suggestion_button(index: usize, label: String) -> Stateful<Div> {
    div()
        .id(("suggested-reply", index))
        .button_named(label.clone())
        .debug_selector(move || format!("{SUGGESTED_REPLIES_TAG}/{index}"))
        .max_w_full()
        .px(px(12.))
        .py(px(5.))
        .rounded(px(14.))
        .bg(theme::surface_raised())
        .hover(|button| button.bg(theme::popup_hover()))
        .cursor_pointer()
        .text_size(theme::text_label())
        .text_color(theme::accent_text())
        .truncate()
        .child(label)
}

fn reply_button(
    index: usize,
    newest: &str,
    reply: SuggestedReply,
    cx: &mut Context<ConversationView>,
) -> AnyElement {
    let view = cx.entity().downgrade();
    let (newest, text) = (newest.to_owned(), reply.text.clone());
    suggestion_button(index, reply.title)
        .on_press(cx.listener(move |this, _, window, cx| {
            this.send_suggested(&reply.text, window, cx);
        }))
        .context_menu(move |menu, _, _| {
            let (view, newest, text) = (view.clone(), newest.clone(), text.clone());
            menu.item(
                PopupMenuItem::new(tr("message_menu.edit"))
                    .icon(menu_icon(IconName::Pencil))
                    .on_click(move |_, window, cx| {
                        view.update(cx, |this, cx| {
                            this.edit_suggested(&newest, &text, window, cx)
                        })
                        .ok();
                    }),
            )
        })
        .into_any_element()
}
