use gpui_kit::*;

use super::ConversationView;
use crate::views::composer::Composer;

/// Every conversation of the app: the main one of each org, Saved, calls and pop-outs.
#[derive(Default)]
struct OpenConversations(Vec<WeakEntity<ConversationView>>);

impl Global for OpenConversations {}

pub(super) fn remember_conversation(view: WeakEntity<ConversationView>, cx: &mut App) {
    let open = &mut cx.default_global::<OpenConversations>().0;
    open.retain(|view| view.is_upgradable());
    open.push(view);
}

/// Whether restarting now would lose or interrupt a message in any conversation.
pub fn any_unsent_message(cx: &App) -> bool {
    let open = cx.try_global::<OpenConversations>();
    let mut views = open
        .into_iter()
        .flat_map(|open| &open.0)
        .filter_map(WeakEntity::upgrade);
    views.any(|view| view.read(cx).has_unsent_message(cx))
}

impl ConversationView {
    /// Out of sight, a stored draft is no reason to wait: it comes back after the restart.
    fn has_unsent_message(&self, cx: &App) -> bool {
        let composer = self.composer.read(cx);
        let unsent = if self.is_out_of_sight(cx) {
            composer.has_unstored_content(cx)
        } else {
            !composer.is_empty(cx)
        };
        unsent
            || composer.has_uncommitted_start(cx)
            || composer.has_files_elsewhere(cx)
            || composer.has_voice_clip(cx)
            || self.has_unsent_reply(cx)
            || self.send_in_flight()
            || self.has_draft_pending()
            || !self.kept_new_chats.is_empty()
            || self.app.read(cx).holds_failed_text()
    }

    /// Saves what is typed here and in the thread beside it. False when that fails, or when a
    /// part of it has no place in the stored drafts: a file, a voice clip, a reply under a post,
    /// or an edit, which comes back to the composer when saving it fails.
    pub(crate) fn save_all_typed(&mut self, cx: &mut Context<Self>) -> bool {
        let saved = self
            .composer
            .update(cx, |composer, cx| composer.store_all_text(cx));
        let pane = self.thread_pane.as_ref().map(|pane| pane.view.clone());
        let pane_saved =
            pane.is_none_or(|pane| pane.update(cx, |pane, cx| pane.save_all_typed(cx)));
        saved && pane_saved && !self.holds_unstored(cx)
    }

    /// Whether something here has no place in the stored drafts.
    pub(super) fn holds_unstored(&self, cx: &App) -> bool {
        let composer = self.composer.read(cx);
        let pane = self.thread_pane.as_ref();
        !self.kept_panes.is_empty()
            || !self.saving_edits.is_empty()
            || !self.scheduled_in_flight.is_empty()
            || self.has_unsent_reply(cx)
            || self.has_draft_pending()
            || composer.has_voice_clip(cx)
            || composer.has_content_without_draft(cx)
            || composer.has_uncommitted_start(cx)
            || composer.has_files_elsewhere(cx)
            || pane.is_some_and(|pane| pane.view.read(cx).holds_unstored(cx))
    }

    pub(super) fn is_out_of_sight(&self, cx: &App) -> bool {
        self.covered || !(self.popped_out || self.app.read(cx).shown)
    }

    /// Replies under a channel post are kept only in memory, also after their editor closes.
    fn has_unsent_reply(&self, cx: &App) -> bool {
        let unsent =
            |composer: &Composer| !composer.is_empty(cx) || composer.has_uncommitted_start(cx);
        self.reply_composer()
            .is_some_and(|composer| unsent(composer.read(cx)))
            || !self.kept_replies.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use chrono::Utc;
    use gpui_kit::{
        AnyWindowHandle, App, AppContext as _, Context, Entity, TestAppContext, Window,
        WindowOptions,
    };
    use store::Store;

    use super::any_unsent_message;
    use crate::app_state::{AppState, Mode, Selection};
    use crate::data::others;
    use crate::views::composer::{ComposerEvent, Outgoing};
    use crate::views::conversation::send::{KeptNewChat, NewChatResult, new_chat_for};
    use crate::views::conversation::{ConversationView, Delivery};
    use crate::views::new_chat::Pick;

    const CHANNEL: &str = "demo-channel-1-1";

    fn open_channel(
        cx: &mut TestAppContext,
    ) -> (Entity<AppState>, AnyWindowHandle, Entity<ConversationView>) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        cx.update(|cx| {
            let app = cx.new(|_| {
                let mode = Mode {
                    demo: true,
                    ..Default::default()
                };
                let mut state = AppState::new(store, mode);
                state.shown = true;
                state.selection = Some(Selection::Channel(CHANNEL.into()));
                state
            });
            let shown = app.clone();
            let (window, view) =
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| ConversationView::new(shown, window, cx))
                })
                .unwrap();
            (app, window, view)
        })
    }

    #[gpui_kit::test]
    fn a_file_counts_also_out_of_sight(cx: &mut TestAppContext) {
        let (_, window, view) = open_channel(cx);
        let file = vec![concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml").into()];
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.set_covered(true, cx);
                assert!(!view.has_unsent_message(cx));
                view.composer
                    .update(cx, |composer, cx| composer.add_paths(file, window, cx));
                assert!(view.has_unsent_message(cx));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_file_waits_in_its_channel(cx: &mut TestAppContext) {
        let (_, window, view) = open_channel(cx);
        let attach = |view: &mut ConversationView, name: &str, cx: &mut Context<_>| {
            let file = mcp::ProposalFile {
                name: name.into(),
                path: None,
                bytes: b"plan".to_vec().into(),
            };
            view.composer
                .update(cx, |composer, cx| composer.add_proposal_files(&[file], cx));
        };
        let files = |view: &ConversationView, cx: &App| {
            let composer = view.composer.read(cx);
            (
                composer.has_unstored_content(cx),
                composer.has_files_elsewhere(cx),
            )
        };
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                let channel = || Selection::Channel(CHANNEL.into());
                let chat = || Selection::Chat("demo-chat-mara".into());
                attach(view, "channel.pdf", cx);
                view.open(chat(), window, cx);
                assert_eq!(files(view, cx), (false, true));
                assert!(view.has_unsent_message(cx));
                assert!(!view.save_all_typed(cx), "closing the window would lose it");
                view.open(channel(), window, cx);
                assert_eq!(files(view, cx), (true, false));

                view.enter_draft(window, cx);
                assert_eq!(files(view, cx), (false, true));
                view.leave_draft(window, cx);
                view.open(channel(), window, cx);
                assert_eq!(files(view, cx), (true, false));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_draft_of_a_chat_stays_there_when_new_chat_passes_it(cx: &mut TestAppContext) {
        let (app, window, view) = open_channel(cx);
        let mara_chat = "demo-chat-mara";
        let person = |user_id: &str| Pick {
            user_id: user_id.into(),
            name: user_id.into(),
            mail: None,
            aliases: Vec::new(),
            organization: None,
        };
        cx.update_window(window, |_, window, cx| {
            app.update(cx, |state, cx| state.reload_sidebar(cx));
            let state = app.read(cx);
            let chat = state.sidebar.chats.iter().find(|chat| chat.id == mara_chat);
            let mut members = chat.unwrap().members.iter();
            let mara = members
                .find_map(|member| {
                    let id = member.user_id.as_deref()?;
                    (id != crate::demo::DEMO_USER_ID).then(|| person(id))
                })
                .unwrap();
            let both = vec![mara.clone(), person("somebody")];
            let mara = vec![mara];
            let store = state.store.clone();
            let draft_for_mara = || Some(store.draft(mara_chat).unwrap()?.preview);
            view.update(cx, |view, cx| {
                let choose = |view: &mut ConversationView,
                              people: &[Pick],
                              window: &mut _,
                              cx: &mut Context<_>| {
                    view.draft
                        .update(cx, |draft, cx| draft.set_chips(people.to_vec(), cx));
                    view.on_draft_changed(window, cx);
                    let unsent = view.composer.read(cx).unsent(cx);
                    unsent.map_or_else(String::new, |unsent| unsent.text().to_owned())
                };
                view.open(Selection::Chat(mara_chat.into()), window, cx);
                view.set_composer_text("for Mara", window, cx);
                view.enter_draft(window, cx);

                assert_eq!(choose(view, &mara, window, cx), "for Mara");
                assert_eq!(choose(view, &both, window, cx), "");
                assert_eq!(draft_for_mara().as_deref(), Some("for Mara"));
                assert_eq!(choose(view, &mara, window, cx), "for Mara");

                view.set_composer_text("for both", window, cx);
                assert_eq!(choose(view, &both, window, cx), "for both");
                // As it was loaded in Mara's chat, but here it is the text of the group.
                view.set_composer_text("for Mara", window, cx);
                assert_eq!(choose(view, &mara, window, cx), "for Mara");
                view.set_composer_text("for both", window, cx);
                assert_eq!(choose(view, &both, window, cx), "for both");
                view.set_composer_text("", window, cx);
                assert_eq!(choose(view, &mara, window, cx), "for both");
                assert_eq!(choose(view, &[], window, cx), "");

                view.set_composer_text("written first", window, cx);
                assert_eq!(choose(view, &mara, window, cx), "written first");

                assert_eq!(choose(view, &both, window, cx), "written first");
                view.set_composer_text("", window, cx);
                assert_eq!(choose(view, &mara, window, cx), "written first");
                view.composer
                    .update(cx, |composer, cx| composer.submit_current(window, cx));
                // The same words again, but not the draft that was sent.
                view.set_composer_text("written first", window, cx);
                assert_eq!(choose(view, &both, window, cx), "written first");
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_failed_first_message_of_a_new_chat_counts(cx: &mut TestAppContext) {
        let (_, window, view) = open_channel(cx);
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.enter_draft(window, cx);
                view.set_composer_text("Hello", window, cx);
                let message = view.composer.read(cx).unsent(cx).unwrap();
                view.set_composer_text("", window, cx);
                assert!(!view.has_unsent_message(cx));
                let key = view.next_pending_key();
                view.push_pending(key.clone(), Utc::now(), &message, None, cx);
                view.pending[0].delivery = Delivery::Failed("no network".into());
                assert!(view.has_unsent_message(cx));
                view.delete_pending(&key, cx);
                assert!(!view.has_unsent_message(cx));
            });
        })
        .unwrap();
    }

    /// A new chat in a window of its own, over a main window that shows `CHANNEL`.
    fn open_new_chat_window(
        cx: &mut TestAppContext,
    ) -> (Entity<AppState>, AnyWindowHandle, Entity<ConversationView>) {
        let (app, ..) = open_channel(cx);
        let shown = app.clone();
        let (window, view) = cx
            .update(|cx| {
                gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                    cx.new(|cx| ConversationView::new_chat_window(shown, window, cx))
                })
            })
            .unwrap();
        (app, window, view)
    }

    #[gpui_kit::test]
    fn a_first_message_that_waits_or_failed_holds_its_window(cx: &mut TestAppContext) {
        let (_, window, view) = open_new_chat_window(cx);
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                assert!(view.save_all_typed(cx), "nothing typed");
                view.set_composer_text("Hello", window, cx);
                let message = view.composer.read(cx).unsent(cx).unwrap();
                view.set_composer_text("", window, cx);
                let key = view.next_pending_key();
                view.push_pending(key.clone(), Utc::now(), &message, None, cx);
                assert!(!view.save_all_typed(cx), "it is being sent");
                view.pending[0].delivery = Delivery::Failed("no network".into());
                assert!(!view.save_all_typed(cx), "it failed");
                view.delete_pending(&key, cx);
                assert!(view.save_all_typed(cx));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn text_typed_while_the_first_message_failed_stays_in_the_window(cx: &mut TestAppContext) {
        let (app, window, view) = open_new_chat_window(cx);
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.set_composer_text("typed meanwhile", window, cx);
                view.show_failed_first_message("19:new".into(), window, cx);
                assert_eq!(view.conversation_id().as_deref(), Some("19:new"));
                let text = view.composer.read(cx).unsent(cx).unwrap();
                assert_eq!(text.text(), "typed meanwhile");
            });
        })
        .unwrap();
        let selection = app.read_with(cx, |state, _| state.selection.clone());
        assert_eq!(selection, Some(Selection::Channel(CHANNEL.into())));
    }

    #[gpui_kit::test]
    fn a_started_new_chat_waits_until_it_is_opened_again(cx: &mut TestAppContext) {
        let (_, window, view) = open_channel(cx);
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                let chat = || Selection::Chat("demo-chat-mara".into());
                let kept = |view: &ConversationView, cx: &App| view.app.read(cx).new_chat_kept;
                view.enter_draft(window, cx);
                view.leave_draft(window, cx);
                assert!(!kept(view, cx), "nothing was typed");

                view.enter_draft(window, cx);
                view.draft.update(cx, |draft, cx| {
                    draft.set_group_name("Launch", window, cx);
                });
                view.set_composer_text("Hello", window, cx);
                view.leave_draft(window, cx);
                view.open(chat(), window, cx);
                assert!(kept(view, cx));
                assert!(view.has_unsent_message(cx));

                view.enter_draft(window, cx);
                assert!(!kept(view, cx));
                assert_eq!(view.draft.read(cx).group_name(cx), "Launch");
                let text = view.composer.read(cx).unsent(cx).unwrap();
                assert_eq!(text.text(), "Hello");
            });
        })
        .unwrap();
    }

    fn person(name: &str) -> Pick {
        Pick {
            user_id: name.into(),
            name: name.into(),
            mail: None,
            aliases: Vec::new(),
            organization: None,
        }
    }

    fn write_to(
        view: &mut ConversationView,
        people: &[Pick],
        text: &str,
        window: &mut Window,
        cx: &mut Context<ConversationView>,
    ) {
        view.draft
            .update(cx, |draft, cx| draft.set_chips(people.to_vec(), cx));
        view.set_composer_text(text, window, cx);
    }

    /// A first message on its way: its row, its people and what it says.
    type FirstMessage = (String, KeptNewChat, Outgoing);

    fn send_first(
        view: &mut ConversationView,
        window: &mut Window,
        cx: &mut Context<ConversationView>,
    ) -> FirstMessage {
        let message = view.composer.read(cx).unsent(cx).unwrap();
        view.set_composer_text("", window, cx);
        let key = view.next_pending_key();
        view.push_pending(key.clone(), Utc::now(), &message, None, cx);
        let draft = view.draft.read(cx);
        let started = KeptNewChat {
            recipients: draft.chips().to_vec(),
            group_name: draft.group_name(cx),
            ..Default::default()
        };
        let chat = new_chat_for(&started.recipients, &started.group_name);
        view.chats_being_created.insert(key.clone(), chat);
        (key, started, message)
    }

    fn end_first(
        view: &mut ConversationView,
        (key, started, message): FirstMessage,
        result: NewChatResult,
        window: &mut Window,
        cx: &mut Context<ConversationView>,
    ) {
        view.finish_new_chat(&key, started, message, Ok(result), window, cx);
    }

    const JONAS_CHAT: &str = "demo-chat-jonas";

    fn sent() -> NewChatResult {
        NewChatResult::Sent {
            requested: JONAS_CHAT.into(),
            chat_id: JONAS_CHAT.into(),
            kept_target_draft: false,
        }
    }

    fn not_created() -> NewChatResult {
        NewChatResult::Failed {
            created: None,
            error: "no network".into(),
        }
    }

    /// The people, the failed messages and the text in the box.
    fn new_chat_on_screen(view: &ConversationView, cx: &App) -> [String; 3] {
        let failed = view.pending.iter().filter_map(|row| match row.delivery {
            Delivery::Failed(_) => Some(view.pending_outgoing[&row.key].text()),
            _ => None,
        });
        let text = view.composer.read(cx).unsent(cx);
        [
            view.drafted_people(cx).unwrap_or_default().join(", "),
            failed.collect::<Vec<_>>().join(", "),
            text.map_or_else(String::new, |text| text.text().to_owned()),
        ]
    }

    fn go_to_mara(
        view: &mut ConversationView,
        window: &mut Window,
        cx: &mut Context<ConversationView>,
    ) {
        view.leave_draft(window, cx);
        view.open(Selection::Chat("demo-chat-mara".into()), window, cx);
    }

    fn reopen_new_chat(
        view: &mut ConversationView,
        window: &mut Window,
        cx: &mut Context<ConversationView>,
    ) -> [String; 3] {
        go_to_mara(view, window, cx);
        view.enter_draft(window, cx);
        new_chat_on_screen(view, cx)
    }

    #[gpui_kit::test]
    fn text_typed_after_a_failed_first_message_waits_with_it(cx: &mut TestAppContext) {
        let (_, window, view) = open_channel(cx);
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.enter_draft(window, cx);
                write_to(view, &[person("Ada")], "Hello", window, cx);
                let hello = send_first(view, window, cx);
                end_first(view, hello, not_created(), window, cx);
                view.set_composer_text("And more", window, cx);
                let all = ["Ada", "Hello", "And more"];
                assert_eq!(reopen_new_chat(view, window, cx), all);

                // The same while the first message is still on its way.
                let key = view.pending[0].key.clone();
                view.delete_pending(&key, cx);
                view.set_composer_text("Hello", window, cx);
                let hello = send_first(view, window, cx);
                view.set_composer_text("And more", window, cx);
                go_to_mara(view, window, cx);
                end_first(view, hello, not_created(), window, cx);
                view.enter_draft(window, cx);
                assert_eq!(new_chat_on_screen(view, cx), all);
            });
        })
        .unwrap();
    }

    /// The first message to Ada fails while, or after, a new chat to Ben is written.
    fn a_second_new_chat_keeps_its_people(left_before: bool, cx: &mut TestAppContext) {
        let (_, window, view) = open_channel(cx);
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.enter_draft(window, cx);
                write_to(view, &[person("Ada")], "Hello Ada", window, cx);
                let hello = send_first(view, window, cx);
                assert_eq!(reopen_new_chat(view, window, cx), ["", "", ""]);

                let to_ben = ["Ben", "", "Hello Ben"];
                write_to(view, &[person("Ben")], "Hello Ben", window, cx);
                if left_before {
                    // No other chat was open before.
                    view.leave_draft(window, cx);
                    end_first(view, hello, not_created(), window, cx);
                } else {
                    end_first(view, hello, not_created(), window, cx);
                    // New chat pressed once more.
                    view.enter_draft(window, cx);
                    assert_eq!(new_chat_on_screen(view, cx), to_ben);
                    view.leave_draft(window, cx);
                }
                view.enter_draft(window, cx);
                assert_eq!(new_chat_on_screen(view, cx), to_ben, "left last");
                assert!(view.app.read(cx).new_chat_kept, "the one to Ada waits");
                write_to(view, &[], "", window, cx);
                assert_eq!(reopen_new_chat(view, window, cx), ["Ada", "Hello Ada", ""]);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_first_message_that_fails_meanwhile_leaves_the_next_new_chat(cx: &mut TestAppContext) {
        a_second_new_chat_keeps_its_people(false, cx);
    }

    #[gpui_kit::test]
    fn a_waiting_new_chat_does_not_go_to_the_people_of_a_failed_one(cx: &mut TestAppContext) {
        a_second_new_chat_keeps_its_people(true, cx);
    }

    /// Ben is picked in place of Ada while the first message to Ada is on its way.
    fn ben_takes_the_place_of_ada(
        left: bool,
        result: NewChatResult,
        cx: &mut TestAppContext,
    ) -> (AnyWindowHandle, Entity<ConversationView>) {
        let (_, window, view) = open_channel(cx);
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.enter_draft(window, cx);
                write_to(view, &[person("Ada")], "Hello Ada", window, cx);
                let hello = send_first(view, window, cx);
                write_to(view, &[person("Ben")], "Hello Ben", window, cx);
                (view.draft).update(cx, |draft, cx| draft.set_group_name("Launch", window, cx));
                if left {
                    go_to_mara(view, window, cx);
                }
                end_first(view, hello, result, window, cx);
                if left {
                    view.enter_draft(window, cx);
                }
                let to_ben = ["Ben", "", "Hello Ben"];
                assert_eq!(new_chat_on_screen(view, cx), to_ben);
                assert_eq!(view.draft.read(cx).group_name(cx), "Launch");
                assert!(view.pending.is_empty(), "Ben can be written to");
            });
        })
        .unwrap();
        (window, view)
    }

    fn a_failed_message_stays_with_ada(left: bool, cx: &mut TestAppContext) {
        let (window, view) = ben_takes_the_place_of_ada(left, not_created(), cx);
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                write_to(view, &[], "", window, cx);
                (view.draft).update(cx, |draft, cx| draft.set_group_name("", window, cx));
                let to_ada = ["Ada", "Hello Ada", ""];
                assert_eq!(reopen_new_chat(view, window, cx), to_ada);
                // Picked after it failed: it can still be sent to the people that are shown.
                write_to(view, &[person("Ben")], "", window, cx);
                view.on_draft_changed(window, cx);
                assert_eq!(new_chat_on_screen(view, cx), ["Ben", "Hello Ada", ""]);
                // Another message starts the chat, or there is one already.
                view.send_new_chat(Outgoing::from_markdown("Hello Ben"), window, cx);
                write_to(view, &[], "", window, cx);
                assert_eq!(reopen_new_chat(view, window, cx), to_ada);
                let chats = &view.app.read(cx).sidebar.chats;
                let jonas = chats.iter().find(|chat| chat.id == JONAS_CHAT).unwrap();
                let people = others(jonas, None);
                let jonas = people.iter().find(|(_, name)| name.starts_with("Jonas"));
                let jonas = Pick {
                    user_id: jonas.unwrap().0.clone().unwrap(),
                    ..person("Jonas")
                };
                write_to(view, &[jonas], "", window, cx);
                view.on_draft_changed(window, cx);
                assert_eq!(view.conversation_id().as_deref(), Some(JONAS_CHAT));
                assert_eq!(new_chat_on_screen(view, cx)[1], "");
                write_to(view, &[], "", window, cx);
                view.on_draft_changed(window, cx);
                assert_eq!(reopen_new_chat(view, window, cx), to_ada);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_first_message_stays_with_its_people_when_others_are_picked(cx: &mut TestAppContext) {
        a_failed_message_stays_with_ada(false, cx);
    }

    #[gpui_kit::test]
    fn a_first_message_stays_with_its_people_when_others_wait(cx: &mut TestAppContext) {
        a_failed_message_stays_with_ada(true, cx);
    }

    #[gpui_kit::test]
    fn a_waiting_group_keeps_its_name_when_another_chat_starts(cx: &mut TestAppContext) {
        ben_takes_the_place_of_ada(true, sent(), cx);
    }

    #[gpui_kit::test]
    fn a_first_message_on_its_way_is_there_again(cx: &mut TestAppContext) {
        let (app, window, view) = open_channel(cx);
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.enter_draft(window, cx);
                write_to(view, &[person("Ada")], "Hello", window, cx);
                let hello = send_first(view, window, cx);
                view.set_composer_text("And more", window, cx);
                reopen_new_chat(view, window, cx);
                assert!(view.has_draft_pending(), "no second chat is created");
                end_first(view, hello, not_created(), window, cx);
                let all = ["Ada", "Hello", "And more"];
                assert_eq!(new_chat_on_screen(view, cx), all);

                let more = send_first(view, window, cx);
                view.set_composer_text("The rest", window, cx);
                go_to_mara(view, window, cx);
                app.update(cx, |state, _| state.sidebar.chats.clear());
                end_first(view, more, sent(), window, cx);
                let chats = &app.read(cx).sidebar.chats;
                assert!(!chats.is_empty(), "the chat is in the list");
                // All of it goes into that chat, and not into another one with the same people.
                assert!(view.kept_new_chats.is_empty());
                let store = &app.read(cx).store;
                let draft = store.draft(JONAS_CHAT).unwrap().unwrap();
                assert_eq!(draft.preview, "The rest");
                let waiting = store.outbox_for_conversation(JONAS_CHAT).unwrap();
                assert_eq!(waiting.len(), 1);
                assert_eq!(waiting[0].state, store::OutboxState::Failed);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_group_that_is_being_created_is_not_created_twice(cx: &mut TestAppContext) {
        let (_, window, view) = open_channel(cx);
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                let launch = [person("Ada"), person("Ben")];
                let swapped = [person("Ben"), person("Ada")];
                let name = |view: &mut ConversationView, name, window: &mut Window, cx: &mut _| {
                    view.draft
                        .update(cx, |draft, cx| draft.set_group_name(name, window, cx))
                };
                view.enter_draft(window, cx);
                write_to(view, &launch, "Hello", window, cx);
                name(view, "Launch", window, cx);
                let hello = send_first(view, window, cx);
                // Others are picked before New chat is left.
                write_to(view, &[person("Cleo")], "", window, cx);
                go_to_mara(view, window, cx);
                view.enter_draft(window, cx);

                let again = Outgoing::from_markdown("Hello again");
                let waits = Some("conversation.notice.still_creating");
                write_to(view, &[person("Cleo")], "", window, cx);
                name(view, "Launch", window, cx);
                assert_ne!(view.new_chat_refused(&again, cx), waits, "other people");
                write_to(view, &swapped, "", window, cx);
                name(view, "", window, cx);
                assert_ne!(view.new_chat_refused(&again, cx), waits, "another name");
                name(view, "Launch", window, cx);
                assert_eq!(view.new_chat_refused(&again, cx), waits);
                end_first(view, hello, not_created(), window, cx);
                assert_ne!(view.new_chat_refused(&again, cx), waits, "it failed");
            });
        })
        .unwrap();
    }

    /// A group is written to. One message failed, and another is sent instead of trying again.
    fn a_group_that_starts(result: NewChatResult, cx: &mut TestAppContext) {
        let (app, window, view) = open_channel(cx);
        app.update(cx, |state, cx| state.start_new_chat(cx));
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                let group = [person("Ada"), person("Ben")];
                write_to(view, &group, "Hello", window, cx);
                let hello = send_first(view, window, cx);
                end_first(view, hello, not_created(), window, cx);
                view.set_composer_text("Hello again", window, cx);
                let again = send_first(view, window, cx);
                end_first(view, again, result, window, cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        view.read_with(cx, |view, cx| {
            assert_eq!(view.conversation_id().as_deref(), Some(JONAS_CHAT));
            assert!(
                view.kept_new_chats.is_empty(),
                "it would start a second group"
            );
            let store = &app.read(cx).store;
            let waiting = store.outbox_for_conversation(JONAS_CHAT).unwrap();
            assert_eq!(waiting.len(), 1, "the one that failed before");
            assert_eq!(waiting[0].state, store::OutboxState::Failed);
        });
    }

    #[gpui_kit::test]
    fn a_failed_first_message_follows_into_the_chat(cx: &mut TestAppContext) {
        a_group_that_starts(sent(), cx);
    }

    #[gpui_kit::test]
    fn a_group_whose_first_message_failed_is_not_started_twice(cx: &mut TestAppContext) {
        let result = NewChatResult::Failed {
            created: Some(JONAS_CHAT.into()),
            error: "no network".into(),
        };
        a_group_that_starts(result, cx);
    }

    #[gpui_kit::test]
    fn trying_again_offline_leaves_the_box_alone(cx: &mut TestAppContext) {
        let (app, window, view) = open_channel(cx);
        app.update(cx, |state, _| state.mode.demo = false);
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.enter_draft(window, cx);
                write_to(view, &[person("Ada")], "Hello", window, cx);
                let hello = send_first(view, window, cx);
                let key = hello.0.clone();
                end_first(view, hello, not_created(), window, cx);
                view.set_composer_text("And more", window, cx);
                view.retry(&key, window, cx);
                assert!(view.notice.is_some());
                let all = ["Ada", "Hello", "And more"];
                assert_eq!(new_chat_on_screen(view, cx), all);
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn discarding_takes_the_new_chat_that_opens_next(cx: &mut TestAppContext) {
        let (app, window, view) = open_channel(cx);
        let go = |cx: &mut TestAppContext, step: fn(&mut AppState, &mut Context<AppState>)| {
            app.update(cx, step);
            cx.run_until_parked();
            let row = app.read_with(cx, |state, _| state.new_chat || state.new_chat_kept);
            (view.read_with(cx, new_chat_on_screen), row)
        };
        let start = |state: &mut AppState, cx: &mut Context<AppState>| state.start_new_chat(cx);
        let leave = |state: &mut AppState, cx: &mut Context<AppState>| state.close_new_chat(cx);
        let discard = |state: &mut AppState, cx: &mut Context<AppState>| state.discard_new_chat(cx);
        let mut first = Vec::new();
        for name in ["Ada", "Ben", "Cem"] {
            go(cx, start);
            let message = cx.update_window(window, |_, window, cx| {
                view.update(cx, |view, cx| {
                    write_to(view, &[person(name)], "Hello", window, cx);
                    send_first(view, window, cx)
                })
            });
            first.push(message.unwrap());
            go(cx, leave);
        }
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                // The order they were left in counts, not the one they fail in.
                for message in first.into_iter().rev() {
                    end_first(view, message, not_created(), window, cx);
                }
            });
        })
        .unwrap();
        cx.run_until_parked();
        let hello_to = |name: &str| ([name.to_owned(), "Hello".into(), String::new()], true);
        assert_eq!(go(cx, start), hello_to("Cem"));
        go(cx, leave);
        assert!(go(cx, discard).1);
        assert_eq!(go(cx, start), hello_to("Ben"));
        // Saved covers the open one: the row stands for Ada.
        go(cx, |state, cx| {
            state.open_quick_view(crate::app_state::QuickView::Saved, cx)
        });
        assert!(!go(cx, discard).1);
        go(cx, start);
        assert!(go(cx, leave).1, "the one to Ben");
        assert!(!go(cx, discard).1);
        view.read_with(cx, |view, _| assert!(view.kept_new_chats.is_empty()));
    }

    #[gpui_kit::test]
    fn a_reply_under_a_post_has_no_stored_draft(cx: &mut TestAppContext) {
        let (_, window, view) = open_channel(cx);
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.set_composer_text("a post", window, cx);
                assert!(view.save_all_typed(cx));
                view.open_reply_editor("t1".into(), None, window, cx);
                assert!(view.save_all_typed(cx), "nothing typed in it");
                let reply = view.reply_composer().cloned().unwrap();
                reply.update(cx, |reply, cx| reply.set_text("a reply", window, cx));
                assert!(!view.save_all_typed(cx));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn an_edit_that_is_being_saved_has_no_stored_draft(cx: &mut TestAppContext) {
        let (_, window, view) = open_channel(cx);
        cx.update_window(window, |_, _, cx| {
            view.update(cx, |view, cx| {
                view.saving_edits.insert("m1".into(), Default::default());
                assert!(!view.save_all_typed(cx), "it comes back when it fails");
                view.saving_edits.clear();
                assert!(view.save_all_typed(cx));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_thread_beside_the_chat_is_saved_too(cx: &mut TestAppContext) {
        let (app, window, view) = open_channel(cx);
        let drafts = |cx: &gpui_kit::App| app.read(cx).store.draft_previews().unwrap();
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.open_thread_pane("t1".into(), false, window, cx);
                let pane = view.thread_pane.as_ref().unwrap().view.clone();
                pane.update(cx, |pane, cx| {
                    pane.set_composer_text("in the thread", window, cx)
                });
                assert!(view.save_all_typed(cx));
                assert!(drafts(cx).values().any(|text| text == "in the thread"));
            });
        })
        .unwrap();
    }

    fn reply_text(view: &ConversationView, cx: &gpui_kit::App) -> Option<String> {
        let unsent = view.reply_composer()?.read(cx).unsent(cx)?;
        Some(unsent.text().to_owned())
    }

    #[gpui_kit::test]
    fn a_begun_reply_stays_with_its_post(cx: &mut TestAppContext) {
        let (_, window, view) = open_channel(cx);
        let channel = || Selection::Channel(CHANNEL.into());
        let other_channel = || Selection::Channel("demo-channel-1-2".into());
        let file = vec![concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml").into()];
        cx.update_window(window, |_, window, cx| {
            view.update(cx, |view, cx| {
                view.open_reply_editor("t1".into(), None, window, cx);
                let first = view.reply_composer().cloned().unwrap();
                first.update(cx, |reply, cx| reply.set_text("a reply", window, cx));

                view.open(other_channel(), window, cx);
                assert!(view.reply_composer().is_none());
                view.open_reply_editor("t1".into(), None, window, cx);
                assert_eq!(reply_text(view, cx), None, "the same id elsewhere");
                view.open(channel(), window, cx);
                assert_eq!(reply_text(view, cx).as_deref(), Some("a reply"));

                view.open_thread("t2".into(), window, cx);
                assert!(view.reply_composer().is_none());
                view.back_to_threads(cx);
                assert_eq!(reply_text(view, cx).as_deref(), Some("a reply"));

                view.open_reply_editor("t2".into(), None, window, cx);
                let second = view.reply_composer().cloned().unwrap();
                second.update(cx, |reply, cx| reply.add_paths(file, window, cx));
                view.close_reply_editor(cx);
                view.open(other_channel(), window, cx);
                view.open(channel(), window, cx);
                assert!(view.reply_composer().is_none(), "closed by the user");
                view.open_reply_editor("t2".into(), None, window, cx);
                assert!(!second.read(cx).is_empty(cx), "the file is still there");
                assert!(view.reply_composer() == Some(&second));
                view.open_reply_editor("t1".into(), None, window, cx);
                assert_eq!(reply_text(view, cx).as_deref(), Some("a reply"));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_kept_reply_does_not_act_on_the_open_one(cx: &mut TestAppContext) {
        let (_, window, view) = open_channel(cx);
        let kept = cx
            .update_window(window, |_, window, cx| {
                view.update(cx, |view, cx| {
                    view.open_reply_editor("t1".into(), None, window, cx);
                    let kept = view.reply_composer().cloned().unwrap();
                    kept.update(cx, |reply, cx| reply.set_text("a reply", window, cx));
                    view.open_reply_editor("t2".into(), None, window, cx);
                    kept
                })
            })
            .unwrap();
        cx.update(|cx| {
            kept.update(cx, |reply, cx| {
                let outgoing = Box::new(reply.unsent(cx).unwrap());
                cx.emit(ComposerEvent::Submit(outgoing));
            })
        });
        cx.run_until_parked();
        view.read_with(cx, |view, _| {
            assert_eq!(view.reply_root().map(String::as_str), Some("t2"));
            assert!(view.pending.is_empty());
        });
    }

    #[gpui_kit::test]
    fn a_restart_waits_for_messages_in_every_window(cx: &mut TestAppContext) {
        let (app, window, main) = open_channel(cx);
        let (pop_out_window, pop_out) = cx.update(|cx| {
            let app = app.clone();
            let channel = Selection::Channel(CHANNEL.into());
            gpui_kit::open_window(WindowOptions::default(), cx, |window, cx| {
                cx.new(|cx| ConversationView::popped_out(app, channel, None, window, cx))
            })
            .unwrap()
        });
        assert!(!cx.update(|cx| any_unsent_message(cx)));

        let write = |cx: &mut TestAppContext, text: &str| {
            cx.update_window(pop_out_window, |_, window, cx| {
                pop_out.update(cx, |view, cx| view.set_composer_text(text, window, cx));
            })
            .unwrap();
        };
        write(cx, "still writing");
        assert!(cx.update(|cx| any_unsent_message(cx)));
        app.update(cx, |state, _| state.shown = false);
        assert!(
            cx.update(|cx| any_unsent_message(cx)),
            "the pop-out stays in sight when the main window shows another org"
        );
        app.update(cx, |state, _| state.shown = true);
        write(cx, "");
        assert!(!cx.update(|cx| any_unsent_message(cx)));

        cx.update_window(window, |_, window, cx| {
            main.update(cx, |view, cx| {
                view.set_composer_text("a stored draft", window, cx);
                assert!(view.has_unsent_message(cx));
                view.set_covered(true, cx);
                assert!(!view.has_unsent_message(cx), "covering it stores the draft");

                view.set_covered(false, cx);
                view.set_composer_text("", window, cx);
                view.open_reply_editor("t1".into(), None, window, cx);
                assert!(!view.has_unsent_message(cx));
                let reply = view.reply_composer().cloned().unwrap();
                reply.update(cx, |reply, cx| reply.set_text("a reply", window, cx));
                view.set_covered(true, cx);
                assert!(view.has_unsent_message(cx), "a reply is stored nowhere");
                view.close_reply_editor(cx);
                assert!(view.has_unsent_message(cx), "closed, but kept");
            });
        })
        .unwrap();
        assert!(cx.update(|cx| any_unsent_message(cx)));
        drop((main, pop_out));
        for window in [window, pop_out_window] {
            cx.update_window(window, |_, window, _| window.remove_window())
                .unwrap();
        }
        cx.run_until_parked();
        assert!(!cx.update(|cx| any_unsent_message(cx)));
    }
}
