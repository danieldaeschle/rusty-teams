//! The activity feed of one org, and which entries and agent proposals the user has seen.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use chrono::Utc;
use gpui_kit::*;
use teams_core::{ActivitySnapshot, stored_activity_feed};

use crate::activity::feed::{Entry, Feed, Kind};
use crate::activity::server::feed_of;
use crate::agent_api;
use crate::app_state::{AppEvent, AppState, CalendarRequest};
use crate::demo;
use crate::notice::NoticeAction;
use crate::ui_locale::{ActiveLocale, tr};

const SEEN_KEY: &str = "activity_seen_ms";
/// As long as the notice with "Undo" stays.
const UNDO_TIME: Duration = Duration::from_secs(6);

pub struct ActivityCenter {
    app: Entity<AppState>,
    main_window: AnyWindowHandle,
    snapshot: ActivitySnapshot,
    seen_locally_ms: i64,
    feed: Feed,
    /// Entries marked read because their message was on screen, by id and version. One try each:
    /// a refused mark brings the entry back while its message is still on screen.
    tried_on_screen: HashSet<(String, i64)>,
    /// Marked unread by hand: stays so while its message is on screen.
    kept_unread: HashSet<String>,
    /// Entries the user removed, also while "Undo" is still offered.
    removed: HashSet<String>,
    /// The waits for the end of "Undo", by entry.
    removals: HashMap<String, Task<()>>,
    _subscription: Subscription,
    _proposal_observation: Option<Subscription>,
    _language_observation: Subscription,
}

impl ActivityCenter {
    pub fn new(app: Entity<AppState>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let state = app.read(cx);
        let snapshot = if state.mode.demo {
            demo::activity_snapshot()
        } else {
            stored_activity_feed(&state.store).unwrap_or_default()
        };
        let seen_locally_ms = state
            .store
            .meta(SEEN_KEY)
            .ok()
            .flatten()
            .and_then(|text| text.parse().ok())
            .unwrap_or(0);
        let subscription = cx.subscribe(&app, |this, _, event: &AppEvent, cx| {
            this.on_app_event(event, cx);
        });
        let proposal_observation = agent_api::of_account(app.read(cx), cx)
            .map(|api| cx.observe(&api, |this, _, cx| this.on_proposals(cx)));
        let feed = feed_of(&snapshot, seen_locally_ms);
        let center = ActivityCenter {
            app,
            main_window: window.window_handle(),
            snapshot,
            seen_locally_ms,
            feed,
            tried_on_screen: HashSet::new(),
            kept_unread: HashSet::new(),
            removed: HashSet::new(),
            removals: HashMap::new(),
            _subscription: subscription,
            _proposal_observation: proposal_observation,
            // The feed stores translated previews and titles.
            _language_observation: cx.observe_global::<ActiveLocale>(Self::rebuild),
        };
        center.request_avatars(cx);
        center
    }

    pub fn feed(&self) -> &Feed {
        &self.feed
    }

    pub fn mark_read(&mut self, id: &str, cx: &mut Context<Self>) {
        self.mark_read_where(|entry| entry.id == id, cx);
    }

    /// Marks entries whose message the user has on screen. A refused mark is tried again only
    /// when the entry changes or the connection comes back.
    pub fn mark_read_on_screen(&mut self, ids: &[String], cx: &mut Context<Self>) {
        let state = self.app.read(cx);
        let connected = state.engine.is_some() || state.personal_session.is_some();
        if state.mode.read_only || (!connected && !state.mode.demo) {
            return;
        }
        let untried: HashSet<String> = self
            .snapshot
            .items
            .iter()
            .filter(|item| ids.contains(&item.message_id))
            .filter(|item| !self.kept_unread.contains(&item.message_id))
            .filter(|item| {
                self.tried_on_screen
                    .insert((item.message_id.clone(), item.version_ms))
            })
            .map(|item| item.message_id.clone())
            .collect();
        self.mark_read_where(|entry| untried.contains(&entry.id), cx);
    }

    pub fn mark_unread(&mut self, id: &str, cx: &mut Context<Self>) {
        self.kept_unread.insert(id.to_owned());
        self.snapshot.mark_unread(id);
        self.rebuild(cx);
        self.app.update(cx, |state, cx| {
            state.mark_activity_unread(id.to_owned(), cx)
        });
    }

    /// As in Teams the entry is gone at once and deleted when "Undo" is no longer offered.
    pub fn remove(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.removed.insert(id.to_owned()) {
            return;
        }
        self.rebuild(cx);
        let undo = NoticeAction::new(&tr("state.label.undo"), {
            let (center, id) = (cx.weak_entity(), id.to_owned());
            move |_, cx| {
                let (center, id) = (center.clone(), id.clone());
                cx.defer(move |cx| {
                    center.update(cx, |center, cx| center.restore(&id, cx)).ok();
                });
            }
        });
        self.app.update(cx, |state, cx| {
            state.raise_notice(tr("activity.removed"), Some(undo), cx)
        });
        let key = id.to_owned();
        let id = key.clone();
        let removal = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(UNDO_TIME).await;
            let deleted = this.update(cx, |this, cx| {
                this.removed.contains(&id).then(|| {
                    this.app
                        .update(cx, |state, cx| state.remove_activity(id.clone(), cx))
                })
            });
            let Ok(Some(deleted)) = deleted else {
                return;
            };
            if deleted.await {
                return;
            }
            this.update(cx, |this, cx| {
                this.restore(&id, cx);
                this.app.update(cx, |state, cx| {
                    state.raise_notice(tr("activity.not_removed"), None, cx)
                });
            })
            .ok();
        });
        self.removals.insert(key, removal);
    }

    fn restore(&mut self, id: &str, cx: &mut Context<Self>) {
        self.removed.remove(id);
        self.removals.remove(id);
        self.rebuild(cx);
    }

    pub fn mark_all_read(&mut self, cx: &mut Context<Self>) {
        let store = agent_api::account_store(self.app.read(cx), cx);
        agent_api::mark_all_proposals_seen(&store, cx);
        if self.feed.unread_count() == 0 {
            return;
        }
        self.snapshot.mark_all_read(Utc::now().timestamp_millis());
        self.rebuild(cx);
        self.app
            .update(cx, |state, cx| state.mark_all_activity_read(cx));
    }

    /// Teams resets the bell when the feed is opened.
    pub fn mark_seen(&mut self, cx: &mut Context<Self>) {
        if self.feed.bell_count() == 0 {
            return;
        }
        self.seen_locally_ms = Utc::now().timestamp_millis();
        let _ = self
            .app
            .read(cx)
            .store
            .set_meta(SEEN_KEY, &self.seen_locally_ms.to_string());
        self.rebuild(cx);
    }

    fn mark_read_where(&mut self, matches: impl Fn(&Entry) -> bool, cx: &mut Context<Self>) {
        let message_ids: Vec<String> = self
            .feed
            .unread_entries()
            .filter(|entry| matches(entry))
            .map(|entry| entry.id.clone())
            .collect();
        if message_ids.is_empty() {
            return;
        }
        for message_id in &message_ids {
            self.kept_unread.remove(message_id);
            self.snapshot.mark_read(message_id);
        }
        self.rebuild(cx);
        self.app
            .update(cx, |state, cx| state.mark_activity_read(message_ids, cx));
    }

    fn on_app_event(&mut self, event: &AppEvent, cx: &mut Context<Self>) {
        match event {
            AppEvent::Activity => self.reload(cx),
            AppEvent::Calendar(CalendarRequest::CameOnline) => self.tried_on_screen.clear(),
            AppEvent::Selection => self.on_selection(cx),
            AppEvent::Messages(conversation_id) if self.in_foreground(conversation_id, cx) => {
                let conversation_id = conversation_id.clone();
                // A reaction can be on a message far above the new one: it is read once the
                // conversation view shows that message (`mark_read_on_screen`).
                self.mark_read_where(
                    |entry| {
                        entry.conversation_id == conversation_id && entry.kind != Kind::Reaction
                    },
                    cx,
                );
            }
            _ => {}
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let state = self.app.read(cx);
        if state.mode.demo {
            return;
        }
        let Some(snapshot) = stored_activity_feed(&state.store) else {
            return;
        };
        self.snapshot = snapshot;
        self.rebuild(cx);
        self.request_avatars(cx);
    }

    fn on_selection(&mut self, cx: &mut Context<Self>) {
        // An org behind another one selects its last chat while it loads.
        if !self.app.read(cx).shown {
            return;
        }
        let Some(conversation_id) = self.selected_conversation(cx) else {
            return;
        };
        self.mark_proposals_seen(&conversation_id, cx);
        self.mark_read_where(|entry| entry.conversation_id == conversation_id, cx);
    }

    fn on_proposals(&mut self, cx: &mut Context<Self>) {
        // The home org keeps its selection while the window shows a guest org.
        if let Some(conversation_id) = self.selected_conversation(cx)
            && self.in_foreground(&conversation_id, cx)
        {
            self.mark_proposals_seen(&conversation_id, cx);
        }
        cx.notify();
    }

    /// The notes have the same id in every org, but only the home org shows the drafts.
    fn mark_proposals_seen(&self, conversation_id: &str, cx: &mut Context<Self>) {
        let store = self.app.read(cx).store.clone();
        if agent_api::owns_store(&store, cx) {
            agent_api::mark_conversation_proposals_seen(&store, conversation_id, cx);
        }
    }

    fn selected_conversation(&self, cx: &App) -> Option<String> {
        self.app
            .read(cx)
            .selection
            .as_ref()
            .map(|selection| selection.conversation_id().to_owned())
    }

    /// Points at a main window reopened from the tray.
    pub fn attach_main_window(&mut self, window: &Window) {
        self.main_window = window.window_handle();
    }

    fn in_foreground(&self, conversation_id: &str, cx: &mut Context<Self>) -> bool {
        self.app.read(cx).shown
            && self.selected_conversation(cx).as_deref() == Some(conversation_id)
            && self
                .main_window
                .update(cx, |_, window, _| window.is_window_active())
                .unwrap_or(false)
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        self.feed = if self.removed.is_empty() {
            feed_of(&self.snapshot, self.seen_locally_ms)
        } else {
            let mut shown = self.snapshot.clone();
            shown
                .items
                .retain(|item| !self.removed.contains(&item.message_id));
            feed_of(&shown, self.seen_locally_ms)
        };
        cx.notify();
    }

    fn request_avatars(&self, cx: &mut Context<Self>) {
        let mut user_ids: Vec<String> = self
            .feed
            .entries()
            .iter()
            .filter_map(|entry| entry.latest_actor()?.user_id.clone())
            .collect();
        user_ids.sort();
        user_ids.dedup();
        if user_ids.is_empty() {
            return;
        }
        self.app
            .update(cx, |state, cx| state.request_avatars(user_ids, cx));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use gpui_kit::{AppContext as _, Empty, Entity, TestAppContext, VisualTestContext};
    use store::Store;
    use teams_core::{ActivityItem, ActivitySnapshot};

    use mcp::{AgentHub, NewProposal};

    use super::ActivityCenter;
    use crate::agent_api;
    use crate::app_state::{AppEvent, AppState, Mode, Selection};
    use crate::ui_locale::{ActiveLocale, apply_locale, locale_test_lock};

    fn item(id: &str, activity_type: &str, conversation_id: &str) -> ActivityItem {
        ActivityItem {
            message_id: id.into(),
            activity_type: activity_type.into(),
            source_thread_id: conversation_id.into(),
            source_message_id: Some(format!("message-of-{id}")),
            thread_type: Some("chat".into()),
            timestamp_ms: 1,
            version_ms: 1,
            ..Default::default()
        }
    }

    fn org(id: &str, guest: bool) -> app_base::orgs::Org {
        app_base::orgs::Org {
            id: id.into(),
            name: id.into(),
            guest,
            member: false,
        }
    }

    /// The feed of an inactive main window that shows "open".
    fn center(cx: &mut TestAppContext) -> (Entity<ActivityCenter>, &mut VisualTestContext) {
        cx.update(gpui_kit::init);
        let store = Arc::new(Store::open_in_memory().unwrap());
        let snapshot = ActivitySnapshot {
            items: vec![
                item("mention", "mentionInChat", "open"),
                item("reply", "replyInChat", "open"),
                item("reaction", "reactionInChat", "open"),
                item("elsewhere", "mentionInChat", "other"),
            ],
            ..Default::default()
        };
        let feed = serde_json::to_string(&snapshot).unwrap();
        store.set_meta("activity_feed", &feed).unwrap();
        let app = cx.new(|_| {
            let mut state = AppState::new(store, Mode::default());
            state.selection = Some(Selection::Chat("open".into()));
            state
        });
        let mut center = None;
        let (_, cx) = cx.add_window_view(|window, cx| {
            center = Some(cx.new(|cx| ActivityCenter::new(app, window, cx)));
            Empty
        });
        (center.unwrap(), cx)
    }

    #[gpui_kit::test]
    fn the_feed_follows_the_language_also_in_demo_mode(cx: &mut TestAppContext) {
        let _guard = locale_test_lock();
        let (center, cx) = center(cx);
        cx.update(|_, cx| {
            center.update(cx, |center, cx| {
                center.app.update(cx, |state, _| state.mode.demo = true);
                center.snapshot.items[0].preview_template = "sentAFile".into();
                center.snapshot.items[1].activity_subtype = "recapIsReady".into();
            })
        });
        let mut shown_in = |language| {
            cx.update(|_, cx| {
                apply_locale(language);
                cx.set_global(ActiveLocale::default());
            });
            cx.update(|_, cx| {
                let feed = center.read(cx).feed();
                let title = feed.get("reply").unwrap().title.clone();
                (feed.get("mention").unwrap().preview.clone(), title.unwrap())
            })
        };
        let (german_preview, german_title) = shown_in("de");
        assert_eq!(german_preview, "Datei gesendet");
        let (english_preview, english_title) = shown_in("en");
        assert_eq!(english_preview, "Sent a file");
        assert_ne!(german_title, english_title);
    }

    #[gpui_kit::test]
    fn the_notes_of_a_guest_org_leave_the_drafts_of_the_home_org_unseen(cx: &mut TestAppContext) {
        const NOTES: &str = "48:notes";
        let (center, cx) = center(cx);
        let home = Arc::new(Store::open_in_memory().unwrap());
        let (sender, _ui) = tokio::sync::mpsc::unbounded_channel();
        AgentHub::new(home.clone(), Default::default(), sender)
            .add_proposal(NewProposal {
                conversation_id: NOTES.into(),
                text: "The report".into(),
                ..Default::default()
            })
            .unwrap();
        cx.executor().allow_parking();
        cx.update(|_, cx| agent_api::init(home.clone(), true, cx));
        cx.run_until_parked();
        cx.update(|_, cx| {
            // The demo has unseen drafts in other chats too.
            let unseen = agent_api::unseen_proposal_count(&home, cx);
            let app = center.read(cx).app.clone();
            app.update(cx, |state, _| {
                state.selection = Some(Selection::Chat(NOTES.into()));
                state.orgs.list = vec![org("home", false), org("guest", true)];
            });
            center.update(cx, |center, cx| center.on_selection(cx));
            assert_eq!(agent_api::unseen_proposal_count(&home, cx), unseen);
            center.update(cx, |center, cx| center.on_proposals(cx));
            assert_eq!(agent_api::unseen_proposal_count(&home, cx), unseen);
            assert!(agent_api::open_in_home_org(&app, NOTES, "", cx));

            app.update(cx, |state, _| state.store = home.clone());
            assert!(!agent_api::open_in_home_org(&app, NOTES, "", cx));
            center.update(cx, |center, cx| center.on_selection(cx));
            assert_eq!(agent_api::unseen_proposal_count(&home, cx), unseen - 1);
        });
    }

    fn unread_after_a_message(
        center: &Entity<ActivityCenter>,
        cx: &mut VisualTestContext,
    ) -> Vec<String> {
        cx.update(|_, cx| {
            let app = center.read(cx).app.clone();
            app.update(cx, |_, cx| cx.emit(AppEvent::Messages("open".into())));
        });
        cx.update(|_, cx| {
            let feed = center.read(cx).feed();
            feed.unread_entries()
                .map(|entry| entry.id.clone())
                .collect()
        })
    }

    #[gpui_kit::test]
    fn a_new_message_in_the_open_chat_reads_its_entries_but_no_reaction(cx: &mut TestAppContext) {
        let (center, cx) = center(cx);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        assert_eq!(
            unread_after_a_message(&center, cx),
            ["reaction", "elsewhere"]
        );
    }

    #[gpui_kit::test]
    fn an_org_behind_another_one_keeps_its_entries_unread(cx: &mut TestAppContext) {
        let (center, cx) = center(cx);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        for (shown, unread) in [(false, 4), (true, 1)] {
            cx.update(|_, cx| {
                let app = center.read(cx).app.clone();
                app.update(cx, |state, cx| {
                    state.shown = shown;
                    cx.emit(AppEvent::Messages("open".into()));
                    cx.emit(AppEvent::Selection);
                });
            });
            let left = center.read_with(cx, |center, _| center.feed().unread_count());
            assert_eq!(left, unread);
        }
    }

    #[gpui_kit::test]
    fn a_new_message_in_an_inactive_window_reads_nothing(cx: &mut TestAppContext) {
        let (center, cx) = center(cx);
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.deactivate_window();
        assert_eq!(
            unread_after_a_message(&center, cx),
            ["mention", "reply", "reaction", "elsewhere"]
        );
    }

    #[gpui_kit::test]
    fn a_removed_entry_comes_back_with_undo_and_when_it_was_not_deleted(cx: &mut TestAppContext) {
        let (center, cx) = center(cx);
        let shown = |cx: &mut VisualTestContext| {
            center.update(cx, |center, _| {
                center
                    .feed()
                    .entries()
                    .iter()
                    .any(|entry| entry.id == "reply")
            })
        };
        center.update(cx, |center, cx| center.remove("reply", cx));
        assert!(!shown(cx));
        let app = center.update(cx, |center, _| center.app.clone());
        app.update(cx, |state, cx| {
            let undo = state.notice.clone().and_then(|notice| notice.action);
            (undo.expect("undo").run)(state, cx);
        });
        cx.run_until_parked();
        assert!(shown(cx));

        let half = super::UNDO_TIME / 2;
        center.update(cx, |center, cx| center.remove("reply", cx));
        cx.executor().advance_clock(half);
        center.update(cx, |center, cx| center.restore("reply", cx));
        center.update(cx, |center, cx| center.remove("reply", cx));
        cx.executor().advance_clock(half);
        cx.run_until_parked();
        assert!(!shown(cx), "the first wait is over, not the second");
        // Not connected: nothing deleted it.
        cx.executor().advance_clock(super::UNDO_TIME);
        cx.run_until_parked();
        assert!(shown(cx));
    }
}
