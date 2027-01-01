use std::collections::{HashMap, HashSet};

use gpui_kit::*;
use store::{ChatRecord, MessageImportance, Sidebar, Store};

use crate::app_state::{AppState, Selection};
use crate::backend::Engine;
use crate::data;

#[derive(Default)]
pub struct SidebarLoad {
    running: bool,
    requested_again: bool,
    local_changes: u64,
}

impl SidebarLoad {
    pub fn local_change(&mut self) {
        self.local_changes += 1;
    }
}

#[derive(Default)]
pub struct Unread {
    pub counts: HashMap<String, u32>,
    pub importance: HashMap<String, MessageImportance>,
}

pub struct LoadedSidebar {
    pub sidebar: Sidebar,
    pub unread: Unread,
    pub moderated_channels: HashSet<String>,
    pub warning_channels: HashMap<String, usize>,
}

pub fn moderated_channels(store: &Store) -> HashSet<String> {
    (teams_core::teams_about(store).into_values())
        .flat_map(|team| team.moderated_channels)
        .collect()
}

/// The General channels that tell how many people a post reaches, with that number.
pub fn warning_channels(store: &Store) -> HashMap<String, usize> {
    (teams_core::teams_about(store).into_values())
        .filter(|team| team.people > 0)
        .filter_map(|team| Some((team.warning_channel?, team.people as usize)))
        .collect()
}

pub fn unread_of(engine: Option<&Engine>, chats: &[ChatRecord]) -> Unread {
    match engine {
        Some(engine) => Unread {
            counts: data::unread_counts(engine, chats),
            importance: data::unread_importance(engine, chats),
        },
        None => Unread::default(),
    }
}

fn load(store: &Store, engine: Option<&Engine>) -> Option<LoadedSidebar> {
    let sidebar = store.sidebar().ok()?;
    let unread = unread_of(engine, &sidebar.chats);
    Some(LoadedSidebar {
        sidebar,
        unread,
        moderated_channels: moderated_channels(store),
        warning_channels: warning_channels(store),
    })
}

impl AppState {
    pub fn reload_sidebar_after_sync(&mut self, cx: &mut Context<Self>) {
        if self.sidebar_load.running {
            self.sidebar_load.requested_again = true;
            return;
        }
        self.sidebar_load.running = true;
        cx.spawn(async move |this, cx| {
            loop {
                let Ok((store, engine, local_changes)) = this.update(cx, |state, _| {
                    state.sidebar_load.requested_again = false;
                    (
                        state.store.clone(),
                        state.engine.clone(),
                        state.sidebar_load.local_changes,
                    )
                }) else {
                    return;
                };
                let loaded = cx
                    .background_spawn(async move { load(&store, engine.as_deref()) })
                    .await;
                let again = this.update(cx, |state, cx| {
                    let stale = state.sidebar_load.local_changes != local_changes;
                    if let Some(loaded) = loaded.filter(|_| !stale) {
                        state.adopt_synced_sidebar(loaded, cx);
                    }
                    let again = state.sidebar_load.requested_again || stale;
                    state.sidebar_load.running = again;
                    again
                });
                if !matches!(again, Ok(true)) {
                    return;
                }
            }
        })
        .detach();
    }

    fn adopt_synced_sidebar(&mut self, loaded: LoadedSidebar, cx: &mut Context<Self>) {
        let selected = match &self.selection {
            Some(Selection::Chat(chat_id)) => Some(chat_id.clone()),
            _ => None,
        };
        let is_listed =
            |chats: &[ChatRecord], chat_id: &str| chats.iter().any(|chat| chat.id == chat_id);
        let was_listed = selected
            .as_deref()
            .is_some_and(|chat_id| is_listed(&self.sidebar.chats, chat_id));
        let removed = was_listed
            && selected
                .as_deref()
                .is_some_and(|chat_id| !is_listed(&loaded.sidebar.chats, chat_id));
        let next = selected
            .as_deref()
            .filter(|_| removed)
            .and_then(|chat_id| self.next_chat_after(chat_id));
        self.adopt_loaded_sidebar(loaded, cx);
        self.warm_recent_chats();
        self.warm_thread_states();
        if removed {
            self.leave_removed_selection(next, cx);
        }
        self.open_pending_link(cx);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext, TestAppContext};
    use store::{ChatRecord, Store};
    use teams_core::CoreEvent;

    use crate::app_state::{AppState, Mode, Selection};
    use crate::backend::BackendEvent;

    fn chat(id: &str) -> ChatRecord {
        ChatRecord {
            id: id.into(),
            kind: "group".into(),
            title: id.into(),
            ..Default::default()
        }
    }

    fn listed(app: &gpui_kit::Entity<AppState>, cx: &mut TestAppContext) -> Vec<String> {
        cx.update(|cx| {
            app.read(cx)
                .sidebar
                .chats
                .iter()
                .map(|chat| chat.id.clone())
                .collect()
        })
    }

    fn sidebar_changed(app: &gpui_kit::Entity<AppState>, cx: &mut TestAppContext) {
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.apply(BackendEvent::Core(CoreEvent::SidebarChanged), cx)
            })
        });
    }

    #[gpui_kit::test]
    fn confirmed_channel_layout_updates_without_a_full_sidebar_load(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        crate::demo::seed(&store);
        let id = "demo-channel-1-2";
        let (team, initial) = store.editable_channel_layout(id).unwrap().unwrap();
        let app = cx.update(|cx| {
            cx.new(|_| {
                AppState::new(
                    store.clone(),
                    Mode {
                        demo: true,
                        ..Default::default()
                    },
                )
            })
        });
        for value in [!initial, !initial, initial] {
            assert!(
                store
                    .save_confirmed_channel_layout(&team, id, value)
                    .unwrap()
            );
            cx.update(|cx| {
                app.update(cx, |state, cx| {
                    state.apply(
                        BackendEvent::Core(CoreEvent::ChannelLayoutChanged {
                            channel_id: id.to_owned(),
                        }),
                        cx,
                    );
                    assert!(!state.sidebar_load.running);
                    assert_eq!(
                        state
                            .sidebar
                            .teams
                            .iter()
                            .flat_map(|t| &t.threaded_channel_ids)
                            .filter(|s| s.as_str() == id)
                            .count(),
                        usize::from(value)
                    );
                })
            });
        }
    }

    #[gpui_kit::test]
    fn a_synced_sidebar_loads_in_the_background_and_bursts_load_once_more(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let app = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        store.upsert_chats(&[chat("first")]).unwrap();
        sidebar_changed(&app, cx);
        assert!(listed(&app, cx).is_empty());
        store.upsert_chats(&[chat("second")]).unwrap();
        sidebar_changed(&app, cx);
        cx.run_until_parked();
        let mut chats = listed(&app, cx);
        chats.sort();
        assert_eq!(chats, vec!["first".to_owned(), "second".to_owned()]);
    }

    #[gpui_kit::test]
    fn rekey_redirects_selection_without_closing_the_quick_view(cx: &mut TestAppContext) {
        use crate::app_state::QuickView;
        use crate::call::{ActiveCall, CallModel, end_screen::CallEndScreen};

        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        store.upsert_chats(&[chat("new")]).unwrap();
        let app = cx.new(|_| AppState::new(store, Mode::default()));
        app.update(cx, |state, cx| {
            state.selection = Some(Selection::Chat("old".into()));
            state.open_quick_view(QuickView::Saved, cx);
            state.mode.demo = true;
            state.join_meeting_by_id("234567890123", "abc", cx).unwrap();
            state.prejoin.as_mut().unwrap().join.conversation_id = Some("old".into());
            let call = |id| {
                let (handle, _) = calling::call_channel();
                ActiveCall::new(
                    id,
                    CallModel::test(),
                    handle.commands,
                    Some("old".into()),
                    handle.video,
                )
            };
            state.call = Some(call(1));
            state.held_call = Some(call(2));
            state.call_end =
                CallEndScreen::for_call(state.call.as_ref().unwrap(), &calling::EndReason::Dropped);
            state.apply(
                BackendEvent::Core(CoreEvent::ChatRekeyed {
                    old_id: "old".into(),
                    new_id: "new".into(),
                    kept_target_draft: false,
                }),
                cx,
            );
            assert_eq!(state.selection, Some(Selection::Chat("new".into())));
            assert_eq!(state.quick_view, Some(QuickView::Saved));
            for id in [
                &state.call.as_ref().unwrap().conversation_id,
                &state.held_call.as_ref().unwrap().conversation_id,
                &state.call_end.as_ref().unwrap().conversation_id,
                &state.prejoin.as_ref().unwrap().join.conversation_id,
            ] {
                assert_eq!(id.as_deref(), Some("new"));
            }
        });
    }

    #[gpui_kit::test]
    fn a_selected_chat_gone_after_sync_moves_the_selection_on(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        store.upsert_chats(&[chat("kept"), chat("gone")]).unwrap();
        let app = cx.update(|cx| cx.new(|_| AppState::new(store.clone(), Mode::default())));
        cx.update(|cx| {
            app.update(cx, |state, cx| {
                state.reload_sidebar(cx);
                state.selection = Some(Selection::Chat("gone".into()));
            })
        });
        store.remove_chats(&["gone".to_owned()]).unwrap();
        sidebar_changed(&app, cx);
        cx.run_until_parked();
        let selection = cx.update(|cx| app.read(cx).selection.clone());
        assert_eq!(selection, Some(Selection::Chat("kept".into())));
    }
}
