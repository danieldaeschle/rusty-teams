use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use chatsvc::{ConversationState, MentionActivity};
use chrono::{DateTime, Duration, Utc};
use store::{ChannelReadState, ChatRecord, ChatWriting, MeetingAnswer, MutedState, Store};
use tokio::sync::broadcast;

use crate::bot_partners::BotPartners;
use crate::channel_mentions::channel_mentions;
use crate::chat_paging::ChatPaging;
use crate::confirmed_reads::ConfirmedReads;
use crate::engine::{SidebarSummary, SyncEngine, cached_user_id};
use crate::error::{Error, Result};
use crate::events::CoreEvent;
use crate::hidden_chats::{LocallyHidden, resolve_hidden};
use crate::mapping::{channel_record, team_record};
use crate::notes_chat::is_notes_chat;
use crate::remote::{ChatsPage, Remote};

const META_CHATS_FULL_AT: &str = "chats_full_refreshed_at";
const META_TEAMS_AT: &str = "teams_refreshed_at";
const META_NEW_CHANNEL_AT: &str = "teams_new_channel_refreshed_at";
const NEW_CHANNEL_REFRESH_GAP: Duration = Duration::minutes(1);
const META_CHATS_NEXT_LINK: &str = "chats_next_link";
const META_CHATS_EXHAUSTED: &str = "chats_exhausted";

/// `alerts` is the state whose muted flag counts: the listed one, or a newer one from here.
fn muted_state(
    listed: &ConversationState,
    alerts: &ConversationState,
    my_user_id: &str,
) -> MutedState {
    let mine = listed.creator.as_deref().is_some_and(|creator| {
        !my_user_id.is_empty() && chatsvc::emotions::user_id_from_mri(creator) == my_user_id
    });
    let answer = match listed.meeting_answer.as_deref() {
        _ if mine || (alerts.alerts_chosen && !alerts.muted) => MeetingAnswer::Unmuted,
        Some("Accepted") => MeetingAnswer::Accepted,
        Some("Declined" | "Follow") => MeetingAnswer::NotComing,
        _ => MeetingAnswer::Open,
    };
    MutedState {
        chat_id: listed.id.clone(),
        muted: alerts.muted,
        meeting_answer: listed.id.starts_with("19:meeting_").then_some(answer),
    }
}

#[derive(Default)]
struct ChatRefresh {
    fetched: usize,
    pages: usize,
    full: bool,
    marks_read: bool,
}

#[derive(Default)]
pub(crate) struct TeamsRefresh {
    refreshed: bool,
    teams: usize,
    channels: usize,
    failed: usize,
}

/// How far the two halves of one sidebar read are, for showing what is stored before both end.
#[derive(Default)]
struct SidebarSteps {
    /// This read got the read marks of all conversations.
    marks_read: AtomicBool,
    chats_shown: AtomicBool,
    teams_ended: AtomicBool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StateScope {
    All,
    Recent,
}

/// Hidden or its history removed: the chat is off the list until a newer message.
fn gone_until_ms(state: &ConversationState) -> Option<i64> {
    state.hidden_at_ms.max(state.history_cleared_ms)
}

impl<R: Remote> SyncEngine<R> {
    pub async fn refresh_sidebar(&self) -> Result<SidebarSummary> {
        self.refresh_sidebar_with(false, StateScope::All).await
    }

    /// For the reads between two full ones: read marks and mute of the conversations with the
    /// latest activity only. An account with thousands of conversations has many pages of them.
    pub async fn refresh_recent_sidebar(&self) -> Result<SidebarSummary> {
        self.refresh_sidebar_with(false, StateScope::Recent).await
    }

    pub async fn refresh_sidebar_full(&self) -> Result<SidebarSummary> {
        self.refresh_sidebar_with(true, StateScope::All).await
    }

    async fn refresh_sidebar_with(&self, force: bool, scope: StateScope) -> Result<SidebarSummary> {
        // Before anything can fail: the save below must never write a cache that was not loaded.
        let native = self.remote.native_cache();
        if let Some(native) = &native {
            native.load(&self.store);
        }
        let steps = SidebarSteps::default();
        // The teams go first: when they are not due they end at once, before the chats can.
        let (teams, chats) = tokio::join!(
            async {
                let teams = self.refresh_teams(force).await;
                steps.teams_ended.store(true, Ordering::Relaxed);
                // Not before the first chats: their read marks come with the chats, and teams next
                // to an empty chat list look like an account without chats.
                if teams.refreshed && steps.chats_shown.load(Ordering::Relaxed) {
                    if steps.marks_read.load(Ordering::Relaxed) {
                        self.mark_new_channels().await;
                    }
                    let _ = self.events.send(CoreEvent::SidebarChanged);
                }
                teams
            },
            async {
                let chats = self.refresh_chats(force, scope, &steps).await;
                if chats.is_ok() && !steps.teams_ended.load(Ordering::Relaxed) {
                    self.show_chats_so_far(&steps).await;
                }
                chats
            }
        );
        // Also on error: a sync that fails halfway keeps the members and profiles it learned.
        if let Some(native) = &native {
            native.save(&self.store);
        }
        if chats.is_ok() {
            if scope == StateScope::All && teams.refreshed {
                self.mark_new_channels().await;
            }
            let _ = self.events.send(CoreEvent::SidebarChanged);
        }
        self.refresh_receipts_of_changed_chats().await;
        let chats = chats?;
        Ok(SidebarSummary {
            chats: chats.fetched,
            chat_pages: chats.pages,
            full_chat_refresh: chats.full,
            teams_refreshed: teams.refreshed,
            teams: teams.teams,
            channels: teams.channels,
            failed_teams: teams.failed,
            marks_read: chats.marks_read,
        })
    }

    /// The listed chats in which a message was written, edited, deleted or reacted to after
    /// `since`, by the last listing.
    pub fn chats_changed_since(&self, since: DateTime<Utc>) -> HashSet<String> {
        let changes = self.chat_changes.lock().unwrap();
        let after = changes.iter().filter(|(_, at)| **at > since);
        after.map(|(id, _)| id.clone()).collect()
    }

    /// Lets the window show the stored chats while the rest of the read goes on.
    async fn show_chats_so_far(&self, steps: &SidebarSteps) {
        let first = !steps.chats_shown.swap(true, Ordering::Relaxed);
        if first && steps.marks_read.load(Ordering::Relaxed) {
            self.mark_new_channels().await;
        }
        let _ = self.events.send(CoreEvent::SidebarChanged);
    }

    /// The channel list arrives alongside the read marks: a channel stored after them has none yet.
    async fn mark_new_channels(&self) {
        let Ok(my_user_id) = self.my_user_id().await else {
            return;
        };
        // Held until the states are stored: "Mark all as read" must not come in between.
        let horizon = self.app_channel_horizon_ms.lock().unwrap();
        let mut confirmed = self.confirmed_channel_reads.lock().unwrap();
        let known = self.confirmed_chat_states(&mut confirmed, std::time::Instant::now());
        self.apply_channel_read_states(Some(&known), &my_user_id, *horizon);
    }

    async fn refresh_chats(
        &self,
        force: bool,
        scope: StateScope,
        steps: &SidebarSteps,
    ) -> Result<ChatRefresh> {
        let my_user_id = self.my_user_id().await?;
        self.ensure_display_name().await?;
        let full = force || self.chat_refresh_is_full()?;
        let mut refresh = ChatRefresh {
            full,
            ..ChatRefresh::default()
        };
        let stored_before = if full {
            self.store.chat_ids()?
        } else {
            HashSet::new()
        };
        let mut kept_ids = HashSet::new();
        let mut listed_ids = HashSet::new();
        let mut complete = false;
        let mut continuation = None;
        let asked = self.receipts.member_changes.ask();
        // The first page does not depend on the other three, so fetch it alongside them.
        let (mut states, app_horizon_ms, mentions, first_page) = tokio::join!(
            self.refresh_chat_states(scope),
            self.refresh_app_channel_horizon(),
            self.refresh_activity_feed(),
            self.remote.chats_page(self.config.chat_page_size)
        );
        steps.marks_read.store(
            scope == StateScope::All && states.is_some(),
            Ordering::Relaxed,
        );
        refresh.marks_read = states.is_some();
        let first_listed = first_page.as_ref().map_or(&[][..], |page| &page.items[..]);
        self.drop_chats_hidden_by_chatsvc(states.as_deref(), first_listed)?;
        let mut page = first_page?;
        let listed_before = *self.listed_up_to.lock().unwrap();
        let listed_now = page.sorted_from;
        let mut changes = Vec::new();
        loop {
            self.resolve_bot_partners(&page.items, &my_user_id).await;
            refresh.pages += 1;
            refresh.fetched += page.items.len();
            let (mut records, hidden) = self.split_page(&page, &my_user_id, asked)?;
            self.keep_set_pictures(&mut records);
            let changed = |chat: &graph::Chat| Some((chat.id.clone(), chat.last_change_date_time?));
            changes.extend(page.items.iter().filter_map(changed));
            // An edit moves no last message, so `any_changed` does not see it.
            let more_edits = listed_before.is_some() && page.sorted_down_to > listed_before;
            let any_changed = self.any_chat_changed(&records)?;
            self.store.upsert_chats(&records)?;
            self.store_external_people().await?;
            self.fill_kept_previews(&records)?;
            self.store.remove_chats(&hidden)?;
            self.forget_left_chats(&page.items)?;
            listed_ids.extend(page.items.iter().map(|chat| chat.id.clone()));
            if states.is_some() {
                self.apply_known_mutes(&records)?;
            }
            kept_ids.extend(records.iter().map(|record| record.id.clone()));
            let wants_more = full || any_changed || more_edits;
            let within_limit = refresh.fetched < self.config.chat_limit;
            let is_last = page.next_link.is_none() || !wants_more || !within_limit;
            // After the last page of a full read the notes chat may take a request of its own.
            if any_changed && (full || !is_last) {
                self.show_chats_so_far(steps).await;
            }
            let Some(link) = page.next_link.clone() else {
                complete = true;
                break;
            };
            if !wants_more || !within_limit {
                continuation = Some(link);
                break;
            }
            page = self.remote.chats_at(&link).await?;
        }
        // Not before all pages were read: a failed read has to look at the same ones again.
        self.chat_changes.lock().unwrap().extend(changes);
        if listed_now.is_some() {
            *self.listed_up_to.lock().unwrap() = listed_now;
        }
        if let Some(native) = self.remote.native_cache() {
            native.refresh_saved_profiles();
        }
        kept_ids.extend(
            self.refresh_notes_chat(
                states.as_ref().map(|_| self.known_chat_states()).as_deref(),
                &my_user_id,
            )
            .await,
        );
        {
            // A mark-all response can arrive while the sidebar's requests are in flight.
            let known = self.app_channel_horizon_ms.lock().unwrap();
            let horizon = app_horizon_ms.max(*known);
            // So can the answer to a channel's own read mark. Held until the states are stored.
            let mut confirmed = self.confirmed_channel_reads.lock().unwrap();
            let now = std::time::Instant::now();
            confirmed.apply_to_states(states.as_deref_mut().unwrap_or_default(), now);
            self.apply_channel_read_states(states.as_deref(), &my_user_id, horizon);
            // The counts replace all stored ones, so they need every channel.
            let known = states
                .as_ref()
                .map(|_| self.confirmed_chat_states(&mut confirmed, now));
            self.apply_channel_mentions(known.as_deref(), mentions, &my_user_id, horizon);
        }
        self.apply_muted_chats(states);
        if full {
            if complete {
                kept_ids.extend(self.folder_chat_ids()?);
                // Only what was there before: a chat started during the read is on no page of it.
                let gone: Vec<String> = stored_before.difference(&kept_ids).cloned().collect();
                self.store.remove_chats(&gone)?;
                // A hidden chat is gone from the list only. No page has the notes chat.
                let unlisted: Vec<String> = (gone.into_iter())
                    .filter(|chat_id| !listed_ids.contains(chat_id) && !is_notes_chat(chat_id))
                    .collect();
                self.forget_unopened(unlisted)?;
            }
            self.store.set_meta_time(META_CHATS_FULL_AT, Utc::now())?;
            self.remember_chat_continuation(continuation.filter(|_| !complete))?;
        }
        Ok(refresh)
    }

    fn known_chat_states(&self) -> Vec<ConversationState> {
        self.chat_states.lock().unwrap().values().cloned().collect()
    }

    /// Keeps the read marks sent from here in the known states: a read of the recent ones does
    /// not list an older channel again.
    fn confirmed_chat_states(
        &self,
        confirmed: &mut ConfirmedReads,
        now: std::time::Instant,
    ) -> Vec<ConversationState> {
        let mut states = self.known_chat_states();
        confirmed.apply_to_states(&mut states, now);
        let mut known = self.chat_states.lock().unwrap();
        for state in &states {
            if let Some(known) = known.get_mut(&state.id) {
                known.read.consumed_until_ms = state.read.consumed_until_ms;
            }
        }
        states
    }

    /// The states the server listed now; the known ones keep the rest.
    async fn refresh_chat_states(&self, scope: StateScope) -> Option<Vec<ConversationState>> {
        let recent = scope == StateScope::Recent && !self.chat_states.lock().unwrap().is_empty();
        let listed = if recent {
            self.remote.recent_chat_states().await
        } else {
            self.remote.chat_states().await
        };
        match listed {
            Ok(states) => {
                let mut known = self.chat_states.lock().unwrap();
                if !recent {
                    known.clear();
                }
                known.extend(states.iter().map(|state| (state.id.clone(), state.clone())));
                Some(states)
            }
            Err(error) => {
                self.report(format!("cannot refresh muted chats: {error}"));
                None
            }
        }
    }

    /// `listed`: the chats of the listing's first page, fetched alongside `states`.
    fn drop_chats_hidden_by_chatsvc(
        &self,
        states: Option<&[ConversationState]>,
        listed: &[graph::Chat],
    ) -> Result<()> {
        let states = states.unwrap_or_default();
        // Also a history removed in another Teams client.
        let cleared: Vec<(String, i64)> = states
            .iter()
            .filter_map(|state| Some((state.id.clone(), state.history_cleared_ms?)))
            .collect();
        self.clear_histories(&cleared)?;
        let retained_from: Vec<(String, i64)> = states
            .iter()
            .filter_map(|state| Some((state.id.clone(), state.retained_from_ms?)))
            .collect();
        self.apply_retention(&retained_from)?;
        let reported: Vec<&str> = states
            .iter()
            .filter(|state| state.hidden == Some(true))
            .map(|state| state.id.as_str())
            .collect();
        let timed_ids: Vec<String> = states
            .iter()
            .filter(|state| gone_until_ms(state).is_some())
            .map(|state| state.id.clone())
            .collect();
        let cached_times = self
            .store
            .chat_last_message_times(&timed_ids)
            .unwrap_or_else(|_| {
                // Preserve the best-effort per-chat lookup on a bulk read failure.
                // Explicit server hide flags must still be applied.
                timed_ids
                    .iter()
                    .filter_map(|id| self.store.chat(id).ok().flatten())
                    .map(|chat| (chat.id, chat.last_message_at))
                    .collect()
            });
        // A listed departure or rename counts as the listing counts it (`history_cleared`): the
        // chat keeps its older time, but was active at the departure. A chat the first page lists
        // after its hide time is left to the listing, which keeps it and its stored row.
        let departures = self
            .store
            .chat_listed_departures(&timed_ids)
            .unwrap_or_default();
        let listed_times: HashMap<&str, DateTime<Utc>> = listed
            .iter()
            .filter_map(|chat| Some((chat.id.as_str(), chat.last_message_time()?)))
            .collect();
        let hidden_by_time: Vec<&str> = states
            .iter()
            .filter(|state| {
                let Some(gone_until_ms) = gone_until_ms(state) else {
                    return false;
                };
                cached_times.get(&state.id).is_some_and(|last_message_at| {
                    let departure = departures.get(&state.id).copied().flatten();
                    let listed = listed_times.get(state.id.as_str()).copied();
                    (*last_message_at)
                        .max(departure)
                        .max(listed)
                        .is_none_or(|last| last.timestamp_millis() <= gone_until_ms)
                })
            })
            .map(|state| state.id.as_str())
            .collect();
        let now = Utc::now();
        let hidden: Vec<String> = self.with_locally_hidden(|locally| {
            let mut hidden: Vec<String> = reported
                .iter()
                .filter(|chat_id| locally.reported_hidden(chat_id, now))
                .map(|chat_id| (*chat_id).to_owned())
                .collect();
            hidden.extend(
                hidden_by_time
                    .iter()
                    .filter(|chat_id| !locally.unhide_override_active(chat_id, now))
                    .map(|chat_id| (*chat_id).to_owned()),
            );
            hidden
        })?;
        self.store.remove_chats(&hidden)?;
        Ok(())
    }

    async fn refresh_app_channel_horizon(&self) -> i64 {
        match self.remote.app_consumption_horizon().await {
            Ok(horizon) => {
                let mut known = self.app_channel_horizon_ms.lock().unwrap();
                *known = horizon.channel_ms.max(*known);
                *known
            }
            Err(error) => {
                self.report(format!("cannot read the mark all as read horizon: {error}"));
                *self.app_channel_horizon_ms.lock().unwrap()
            }
        }
    }

    pub(crate) async fn refresh_marked_channel_mentions(&self) {
        let Ok(my_user_id) = self.my_user_id().await else {
            return;
        };
        let (mut states, mentions) = tokio::join!(
            self.refresh_chat_states(StateScope::All),
            self.refresh_activity_feed()
        );
        let known = self.app_channel_horizon_ms.lock().unwrap();
        let mut confirmed = self.confirmed_channel_reads.lock().unwrap();
        confirmed.apply_to_states(
            states.as_deref_mut().unwrap_or_default(),
            std::time::Instant::now(),
        );
        self.apply_channel_mentions(states.as_deref(), mentions, &my_user_id, *known);
        let _ = self.events.send(CoreEvent::SidebarChanged);
    }

    fn apply_channel_mentions(
        &self,
        states: Option<&[ConversationState]>,
        mentions: Result<Vec<MentionActivity>>,
        my_user_id: &str,
        app_horizon_ms: i64,
    ) {
        let (Some(states), Ok(mentions)) = (
            states,
            mentions.inspect_err(|error| {
                if !matches!(error, Error::Unsupported(_)) {
                    self.report(format!("cannot refresh the activity feed: {error}"));
                }
            }),
        ) else {
            return;
        };
        let counts = channel_mentions(&mentions, states, my_user_id, app_horizon_ms);
        if let Err(error) = self.store.replace_channel_mentions(&counts) {
            self.report(format!("cannot store channel mentions: {error}"));
        }
    }

    fn apply_channel_read_states(
        &self,
        states: Option<&[ConversationState]>,
        my_user_id: &str,
        app_horizon_ms: i64,
    ) {
        let Some(states) = states else {
            return;
        };
        let read_states: Vec<_> = states
            .iter()
            .map(|state| ChannelReadState {
                channel_id: state.id.clone(),
                unread: state.read.is_unread_after(my_user_id, app_horizon_ms),
                last_message_at: state.read.last_message_at(),
                read_until: Some(state.read.read_until_ms(app_horizon_ms))
                    .filter(|read_until_ms| *read_until_ms > 0)
                    .and_then(DateTime::from_timestamp_millis),
            })
            .collect();
        if let Err(error) = self.store.apply_channel_read_states(&read_states) {
            self.report(format!("cannot refresh unread channels: {error}"));
        }
    }

    fn apply_muted_chats(&self, states: Option<Vec<ConversationState>>) {
        let Some(states) = states else {
            return;
        };
        // A chat muted here during the read is newer than its answer. Held until the store has it.
        let known = self.chat_states.lock().unwrap();
        let me = cached_user_id(&self.store).unwrap_or_default();
        let muted: Vec<MutedState> = states
            .into_iter()
            .map(|state| muted_state(&state, known.get(&state.id).unwrap_or(&state), &me))
            .collect();
        if let Err(error) = self.store.apply_muted_states(&muted) {
            self.report(format!("cannot refresh muted chats: {error}"));
        }
    }

    fn chat_refresh_is_full(&self) -> Result<bool> {
        let last_full = self.store.meta_time(META_CHATS_FULL_AT)?;
        Ok(self.store.chat_count()? == 0
            || !self.chat_paging.lock().unwrap().is_known()
            || is_due(last_full, self.config.full_chat_refresh_interval))
    }

    fn remember_chat_continuation(&self, continuation: Option<String>) -> Result<()> {
        self.folder_chat_paging
            .lock()
            .unwrap()
            .adopt_continuation(continuation.clone());
        let mut paging = self.chat_paging.lock().unwrap();
        paging.adopt_continuation(continuation);
        store_chat_paging(&self.store, &paging)
    }

    fn folder_chat_ids(&self) -> Result<std::collections::BTreeSet<String>> {
        let mut candidates = std::collections::BTreeSet::new();
        for folder in self.store.folders()? {
            if !matches!(folder.kind.as_str(), "Favorites" | "UserCreated") {
                continue;
            }
            for id in folder.conversation_ids {
                if is_folder_chat(&id) {
                    candidates.insert(id);
                }
            }
        }
        Ok(candidates)
    }

    /// Folder membership is independent of the recent-chat paging cursor.
    /// Returns false while an older history page still has to be searched for a missing chat.
    pub async fn fill_folder_chats(&self) -> Result<bool> {
        use futures_util::{StreamExt, stream};
        let candidates = self.folder_chat_ids()?;
        if candidates.is_empty() {
            return Ok(true);
        }
        let candidate_list: Vec<String> = candidates.iter().cloned().collect();
        let existing = self.store.existing_chat_ids(&candidate_list)?;
        let misses = self.folder_chat_misses.lock().unwrap().clone();
        let missing: Vec<String> = candidates
            .into_iter()
            .filter(|id| !existing.contains(id) && !misses.contains(id))
            .collect();
        if missing.is_empty() {
            return Ok(true);
        }
        let me = self.my_user_id().await?;
        let asked = self.receipts.member_changes.ask();
        let mut requests = stream::iter(missing)
            .map(|id: String| async move {
                let result = self.remote.chat(&id).await;
                (id, result)
            })
            .buffer_unordered(3);
        let mut items = Vec::new();
        let mut unresolved = Vec::new();
        let mut permanent_misses = Vec::new();
        let mut first_error = None;
        while let Some((id, result)) = requests.next().await {
            match result {
                Ok(chat) if chat.id == id => items.push(chat),
                Ok(_) => permanent_misses.push(id),
                Err(Error::Graph(graph::Error::Session(session::Error::Api {
                    status: 404,
                    ..
                }))) => unresolved.push(id),
                // A confirmed roster denial stays missed. A plain 403 can clear once
                // authorization recovers, so it is retried with the other transient errors.
                Err(
                    Error::Graph(graph::Error::NotAMember)
                    | Error::UnknownConversation(_)
                    | Error::Unsupported(_)
                    | Error::Graph(graph::Error::Session(session::Error::Api {
                        status: 400, ..
                    })),
                ) => permanent_misses.push(id),
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error);
                    }
                }
            }
        }
        // Live messages or normal pagination may have filled a row during the fetch.
        if !items.is_empty() {
            let fetched_ids: Vec<String> = items.iter().map(|chat| chat.id.clone()).collect();
            let now_existing = self.store.existing_chat_ids(&fetched_ids)?;
            let page = ChatsPage {
                items: items
                    .into_iter()
                    .filter(|chat| !now_existing.contains(&chat.id))
                    .collect(),
                next_link: None,
                sorted_from: None,
                sorted_down_to: None,
            };
            if !page.items.is_empty() {
                self.resolve_bot_partners(&page.items, &me).await;
                self.store_external_people().await?;
                self.store_older_page(&me, &page, asked)?;
                let _ = self.events.send(CoreEvent::SidebarChanged);
            }
            // A chat hidden in Teams is dropped on store; asking again gives the same answer.
            let stored = self.store.existing_chat_ids(&fetched_ids)?;
            permanent_misses.extend(fetched_ids.into_iter().filter(|id| !stored.contains(id)));
        }
        // A 404 may sit on a later history page. Read one page per pass, and remember
        // the id only once that walk is finished. A page already in flight has not
        // been checked, so those ids stay eligible.
        let mut fallback_error = None;
        let mut searched = true;
        if !unresolved.is_empty() {
            let now_existing = self.store.existing_chat_ids(&unresolved)?;
            let mut still_missing: Vec<String> = unresolved
                .into_iter()
                .filter(|id| !now_existing.contains(id))
                .collect();
            if !still_missing.is_empty() && !self.is_loading_older_chats() {
                match self.load_folder_history_page().await {
                    Ok(()) => {
                        let after_page = self.store.existing_chat_ids(&still_missing)?;
                        still_missing.retain(|id| !after_page.contains(id));
                    }
                    Err(error) => fallback_error = Some(error),
                }
            }
            if self.history_search_finished() {
                let stored = self.store.existing_chat_ids(&still_missing)?;
                still_missing.retain(|id| !stored.contains(id));
                permanent_misses.extend(still_missing);
            } else {
                searched = still_missing.is_empty() || !self.history_search_can_continue();
            }
        }
        if !permanent_misses.is_empty() {
            self.folder_chat_misses
                .lock()
                .unwrap()
                .extend(permanent_misses);
        }
        if let Some(error) = first_error.or(fallback_error) {
            return Err(error);
        }
        Ok(searched)
    }

    /// Fetches a chat the list does not reach, such as an old one a link leads to. False when the
    /// user is not in it or hid it.
    pub async fn load_chat(&self, chat_id: &str) -> Result<bool> {
        if self.store.chat(chat_id)?.is_some() {
            return Ok(true);
        }
        let me = self.my_user_id().await?;
        let asked = self.receipts.member_changes.ask();
        let chat = self.remote.chat(chat_id).await?;
        if chat.id != chat_id {
            return Ok(false);
        }
        let page = ChatsPage {
            items: vec![chat],
            next_link: None,
            sorted_from: None,
            sorted_down_to: None,
        };
        self.resolve_bot_partners(&page.items, &me).await;
        self.store_external_people().await?;
        // A live message may have stored it during the fetch.
        if self.store.chat(chat_id)?.is_none() {
            self.store_older_page(&me, &page, asked)?;
            let _ = self.events.send(CoreEvent::SidebarChanged);
        }
        Ok(self.store.chat(chat_id)?.is_some())
    }

    /// Chats by their ids, for the name of a hidden one. They are not stored: that would put them
    /// back into the list on the left. A chat that Teams does not give out is left out.
    pub async fn chats_outside_the_list(&self, chat_ids: Vec<String>) -> Vec<ChatRecord> {
        use futures_util::{StreamExt, stream};
        let Ok(me) = self.my_user_id().await else {
            return Vec::new();
        };
        let chats: Vec<_> = stream::iter(chat_ids)
            .map(|id| async move {
                self.remote
                    .chat(&id)
                    .await
                    .ok()
                    .filter(|chat| chat.id == id)
            })
            .buffered(3)
            .filter_map(std::future::ready)
            .collect()
            .await;
        self.resolve_bot_partners(&chats, &me).await;
        let records = chats.iter().map(|chat| self.partner_chat_record(chat, &me));
        records.collect()
    }

    pub fn has_older_chats(&self) -> bool {
        self.chat_paging.lock().unwrap().has_more()
    }

    pub fn is_loading_older_chats(&self) -> bool {
        self.chat_paging.lock().unwrap().is_loading()
    }

    /// One of the history readers has walked every page.
    fn history_search_finished(&self) -> bool {
        [&self.chat_paging, &self.folder_chat_paging]
            .into_iter()
            .any(|paging| {
                let paging = paging.lock().unwrap();
                paging.is_exhausted() && !paging.is_loading()
            })
    }

    fn history_search_can_continue(&self) -> bool {
        [&self.chat_paging, &self.folder_chat_paging]
            .into_iter()
            .any(|paging| paging.lock().unwrap().is_loading())
            || self.folder_chat_paging.lock().unwrap().has_more()
    }

    async fn load_folder_history_page(&self) -> Result<()> {
        let Some((link, epoch)) = self.folder_chat_paging.lock().unwrap().begin() else {
            return Ok(());
        };
        let fetched = self.fetch_older_chats(&link).await;
        let mut paging = self.folder_chat_paging.lock().unwrap();
        if !paging.is_current(epoch) {
            paging.finish(epoch, None);
            return Ok(());
        }
        let result = fetched.and_then(|(user_id, page, asked)| {
            self.store_older_page(&user_id, &page, asked)?;
            paging.finish(epoch, page.next_link);
            let _ = self.events.send(CoreEvent::SidebarChanged);
            Ok(())
        });
        match &result {
            // An expired link never works again; the next full refresh brings a new one.
            Err(error) if crate::engine::is_stale_link(error) => paging.fail(epoch),
            Err(_) => paging.keep_for_retry(),
            Ok(()) => {}
        }
        result
    }

    pub async fn load_older_chats(&self) -> Result<usize> {
        let Some((link, epoch)) = self.chat_paging.lock().unwrap().begin() else {
            return Ok(0);
        };
        let mut guard = ChatPagingLoadGuard {
            paging: &self.chat_paging,
            events: &self.events,
            finished: false,
        };
        let _ = self.events.send(CoreEvent::SidebarChanged);
        let fetched = self.fetch_older_chats(&link).await;
        let loaded = self.apply_older_chats(fetched, epoch);
        guard.finished = true;
        let _ = self.events.send(CoreEvent::SidebarChanged);
        loaded
    }

    async fn fetch_older_chats(&self, link: &str) -> Result<(String, ChatsPage, u64)> {
        let my_user_id = self.my_user_id().await?;
        if self.chat_states.lock().unwrap().is_empty() {
            self.refresh_chat_states(StateScope::All).await;
        }
        let asked = self.receipts.member_changes.ask();
        let page = self.remote.chats_at(link).await?;
        self.resolve_bot_partners(&page.items, &my_user_id).await;
        self.store_external_people().await?;
        Ok((my_user_id, page, asked))
    }

    fn apply_older_chats(
        &self,
        fetched: Result<(String, ChatsPage, u64)>,
        epoch: u64,
    ) -> Result<usize> {
        let mut paging = self.chat_paging.lock().unwrap();
        let (my_user_id, page, asked) = match fetched {
            Ok(fetched) => fetched,
            Err(error) => {
                paging.fail(epoch);
                let _ = store_chat_paging(&self.store, &paging);
                return Err(error);
            }
        };
        if !paging.is_current(epoch) {
            paging.finish(epoch, None);
            return Ok(0);
        }
        match self.store_older_page(&my_user_id, &page, asked) {
            Ok(()) => {
                paging.finish(epoch, page.next_link.clone());
                store_chat_paging(&self.store, &paging)?;
                Ok(page.items.len())
            }
            Err(error) => {
                paging.fail(epoch);
                let _ = store_chat_paging(&self.store, &paging);
                Err(error)
            }
        }
    }

    /// A line never set behind a kept or unreadable listed message (a call, an event, a card the
    /// listing has no text for) comes from the cached messages when they reach the listed one; else
    /// [`Self::fill_unknown_lines`] asks for it.
    fn fill_kept_previews(&self, records: &[ChatRecord]) -> Result<()> {
        let without_line_time = |record: &&ChatRecord| {
            record.keeps_stored_preview
                || (record.preview_at.is_none() && !record.without_last_message)
        };
        for record in records.iter().filter(without_line_time) {
            let stored = self.store.chat(&record.id)?;
            if stored.is_some_and(|chat| chat.last_message_preview.is_none()) {
                self.fill_line_from_cache(&record.id)?;
            }
        }
        Ok(())
    }

    async fn store_external_people(&self) -> Result<()> {
        let Some(native) = self.remote.native_cache() else {
            return Ok(());
        };
        let home_tenant = self.my_tenant_id().await.ok();
        self.store
            .upsert_external_people(&native.external_people(home_tenant.as_deref()))?;
        self.store.add_guests(&native.guests())?;
        Ok(())
    }

    fn store_older_page(&self, my_user_id: &str, page: &ChatsPage, asked: u64) -> Result<()> {
        let (records, hidden) = self.split_page(page, my_user_id, asked)?;
        self.store.upsert_chats(&records)?;
        self.fill_kept_previews(&records)?;
        self.store.remove_chats(&hidden)?;
        self.forget_left_chats(&page.items)?;
        self.apply_known_mutes(&records)
    }

    /// Left in another client, or removed by somebody. Teams still lists such a chat and its
    /// history up to then, which loads again when the chat is opened.
    fn forget_left_chats(&self, listed: &[graph::Chat]) -> Result<()> {
        let left = (listed.iter())
            .filter(|chat| chat.writing.as_deref() == Some(ChatWriting::NotMember.key()))
            .map(|chat| chat.id.clone())
            .collect();
        self.forget_unopened(left)
    }

    /// A chat opened since the start keeps its messages until the next one: it may be on screen.
    fn forget_unopened(&self, mut chat_ids: Vec<String>) -> Result<()> {
        chat_ids.retain(|chat_id| !self.opened_since_start(chat_id));
        self.store.forget_histories(&chat_ids)?;
        Ok(())
    }

    fn apply_known_mutes(&self, records: &[ChatRecord]) -> Result<()> {
        // Held until the store has it: a chat muted in between would be reset.
        let states = self.chat_states.lock().unwrap();
        let me = cached_user_id(&self.store).unwrap_or_default();
        let muted: Vec<MutedState> = records
            .iter()
            .filter_map(|record| states.get(&record.id))
            .map(|state| muted_state(state, state, &me))
            .collect();
        self.store.apply_muted_states(&muted)?;
        Ok(())
    }

    fn split_page(
        &self,
        page: &ChatsPage,
        my_user_id: &str,
        asked: u64,
    ) -> Result<(Vec<ChatRecord>, Vec<String>)> {
        let now = Utc::now();
        let (mut records, hidden) = self.with_locally_hidden(|locally| {
            split_hidden(
                page,
                my_user_id,
                &self.chat_states.lock().unwrap(),
                &self.bot_partners(),
                locally,
                now,
            )
        })?;
        self.name_departed_partners(&page.items, &mut records, my_user_id);
        self.keep_confirmed_reads(&mut records);
        self.keep_changed_members(&mut records, asked)?;
        Ok((records, hidden))
    }

    /// A listing asked for before someone was added or removed does not know that yet.
    fn keep_changed_members(&self, records: &mut [ChatRecord], asked: u64) -> Result<()> {
        for record in records {
            if self
                .receipts
                .member_changes
                .changed_since(&record.id, asked)
                && let Some(stored) = self.store.chat(&record.id)?
            {
                record.members = stored.members;
                record.bots = stored.bots;
            }
        }
        Ok(())
    }

    pub(crate) fn keep_confirmed_reads(&self, records: &mut [ChatRecord]) {
        let changed_elsewhere = self
            .confirmed_reads
            .lock()
            .unwrap()
            .apply(records, std::time::Instant::now());
        for mark in changed_elsewhere {
            let _ = self.events.send(CoreEvent::ChatUnreadMarkChanged {
                chat_id: mark.chat_id,
                marked_unread: mark.is_set,
            });
        }
    }

    /// Whether the user has marked the chat as unread, here or on another device.
    pub fn is_marked_unread(&self, chat_id: &str) -> bool {
        self.confirmed_reads
            .lock()
            .unwrap()
            .is_marked_unread(chat_id)
    }

    fn any_chat_changed(&self, records: &[ChatRecord]) -> Result<bool> {
        let ids: Vec<String> = records.iter().map(|record| record.id.clone()).collect();
        let cached = self.store.chat_last_message_times(&ids)?;
        let departures = if records.iter().any(|record| record.keeps_stored_time) {
            self.store.chat_listed_departures(&ids)?
        } else {
            HashMap::new()
        };
        Ok(records.iter().any(|record| match cached.get(&record.id) {
            None => true,
            // A departure or rename keeps the stored time, which is older than the listed one: it
            // is new only when it is newer than the departure listed before.
            Some(cached_time) if record.keeps_stored_time => {
                let listed_before = departures.get(&record.id).copied().flatten();
                record.last_message_at > listed_before.max(*cached_time)
            }
            Some(cached_time) => record.last_message_at > *cached_time,
        }))
    }

    pub(crate) async fn refresh_teams(&self, force: bool) -> TeamsRefresh {
        let mut refresh = TeamsRefresh::default();
        match self.store.meta_time(META_TEAMS_AT) {
            Ok(last) if !force && !is_due(last, self.config.teams_refresh_interval) => {
                return refresh;
            }
            Err(error) => {
                self.report(format!("cannot read the team refresh time: {error}"));
                return refresh;
            }
            Ok(_) => {}
        }
        if let Err(error) = self.refresh_teams_now(&mut refresh).await {
            self.report(format!("cannot refresh teams: {error}"));
            return refresh;
        }
        refresh.refreshed = true;
        if refresh.failed == 0
            && let Err(error) = self.store.set_meta_time(META_TEAMS_AT, Utc::now())
        {
            self.report(format!("cannot store the team refresh time: {error}"));
        }
        refresh
    }

    /// A message from a channel the store does not know yet: the channel is new, so list the teams again.
    pub(crate) async fn refresh_teams_for_new_channel(&self) {
        let recent = self
            .store
            .meta_time(META_NEW_CHANNEL_AT)
            .is_ok_and(|last| !is_due(last, NEW_CHANNEL_REFRESH_GAP));
        if recent
            || self
                .store
                .set_meta_time(META_NEW_CHANNEL_AT, Utc::now())
                .is_err()
        {
            return;
        }
        if self.refresh_teams(true).await.refreshed {
            let _ = self.events.send(CoreEvent::SidebarChanged);
        }
    }

    /// Teams the user is not in, but has shared channels of, from Teams' own list and from Graph:
    /// each may know a team the other does not. When one of them cannot be read, the teams known
    /// from before stay as they are.
    async fn channel_only_teams(&self, joined: &[String]) -> ChannelOnlyTeams {
        let mut listed = Vec::new();
        let mut failed = false;
        if let Some(source) = &self.folder_source {
            match source.team_listing().await {
                Ok(teams) => listed = teams,
                Err(error) => {
                    failed = true;
                    self.report(format!("cannot list teams with shared channels: {error}"));
                }
            }
        }
        // Read before the filter: a team added from Graph below may be in this list too.
        let thread_ids = (listed.iter())
            .filter_map(|team| Some((team.id.clone(), team.thread_id.clone()?)))
            .collect();
        listed.retain(|team| {
            team.channel_only && !team.channels.is_empty() && !joined.contains(&team.id)
        });
        failed |= !self.add_associated_teams(joined, &mut listed).await;
        let mut ids: Vec<String> = listed.iter().map(|team| team.id.clone()).collect();
        if failed {
            let stored: Vec<String> = (self.store.meta(META_CHANNEL_ONLY_TEAMS).ok().flatten())
                .and_then(|ids| serde_json::from_str(&ids).ok())
                .unwrap_or_default();
            for id in stored {
                if !ids.contains(&id) && !joined.contains(&id) {
                    ids.push(id);
                }
            }
        }
        let json = serde_json::to_string(&ids).unwrap_or_default();
        if let Err(error) = self.store.set_meta(META_CHANNEL_ONLY_TEAMS, &json) {
            self.report(format!(
                "cannot store the teams with shared channels: {error}"
            ));
        }
        ChannelOnlyTeams {
            ids,
            listed,
            thread_ids,
        }
    }

    /// Adds the shared channels of the teams Graph associates with the user that are not in
    /// `listed` yet. `false` when not all of them could be read.
    async fn add_associated_teams(
        &self,
        joined: &[String],
        listed: &mut Vec<chatsvc::ListedTeam>,
    ) -> bool {
        let report = |error: Error| {
            self.report(format!("cannot list teams with shared channels: {error}"));
        };
        let mut teams = match self.remote.associated_teams().await {
            Ok(teams) => teams,
            Err(error) => {
                report(error);
                return false;
            }
        };
        let left = self.left_team_ids();
        teams.retain(|team| !joined.contains(&team.id) && !left.contains_key(&team.id));
        if teams.is_empty() {
            return true;
        }
        let ids: Vec<String> = teams.iter().map(|team| team.id.clone()).collect();
        let listings = match self.remote.channels_for_teams(&ids).await {
            Ok(listings) => listings,
            Err(error) => {
                report(error);
                return false;
            }
        };
        let mut complete = true;
        for (team, listing) in teams.into_iter().zip(listings) {
            let channels = match listing {
                Ok(channels) => channels,
                Err(error) => {
                    complete = false;
                    report(error);
                    continue;
                }
            };
            // The user is in the team only through shared channels: nothing else can be opened.
            let channels: Vec<_> = (channels.into_iter())
                .filter(|channel| channel.membership_type.as_deref() == Some("shared"))
                .map(|channel| chatsvc::ListedChannel {
                    id: channel.id,
                    name: channel.display_name,
                    membership_type: "shared".to_owned(),
                })
                .collect();
            if let Some(known) = listed.iter_mut().find(|known| known.id == team.id) {
                for channel in channels {
                    if !known.channels.iter().any(|listed| listed.id == channel.id) {
                        known.channels.push(channel);
                    }
                }
            } else if !channels.is_empty() {
                listed.push(chatsvc::ListedTeam {
                    id: team.id,
                    name: team.display_name,
                    thread_id: None,
                    channel_only: true,
                    channels,
                });
            }
        }
        complete
    }

    /// `None` for a team whose shared channels cannot be read.
    async fn incoming_channels(
        &self,
        team_ids: &[String],
    ) -> Vec<Option<Vec<graph::IncomingChannel>>> {
        let report = |error: Error| {
            self.report(format!("cannot list shared channels of a team: {error}"));
        };
        match self.remote.incoming_channels_for_teams(team_ids).await {
            Ok(listings) => (listings.into_iter())
                .map(|listing| listing.map_err(report).ok())
                .collect(),
            Err(error) => {
                report(error);
                team_ids.iter().map(|_| None).collect()
            }
        }
    }

    async fn refresh_teams_now(&self, refresh: &mut TeamsRefresh) -> Result<()> {
        let (teams, listed) = match self.remote.joined_teams().await {
            Ok(mut teams) => {
                let left = self.left_team_ids();
                teams.retain(|team| !left.contains_key(&team.id));
                (teams, None)
            }
            Err(error) if is_forbidden(&error) => {
                let Some(source) = &self.folder_source else {
                    return Err(error);
                };
                let mut listed = source.team_listing().await?;
                let left = self.left_team_ids();
                listed.retain(|team| !left.contains_key(&team.id));
                let teams = listed
                    .iter()
                    .map(|team| graph::Team {
                        id: team.id.clone(),
                        display_name: team.name.clone(),
                    })
                    .collect();
                (teams, Some(listed))
            }
            Err(error) => return Err(error),
        };
        let mut records: Vec<_> = teams.iter().map(team_record).collect();
        let mut team_ids: Vec<String> = records.iter().map(|team| team.id.clone()).collect();
        let (incoming, shared) = match &listed {
            Some(_) => (Vec::new(), ChannelOnlyTeams::default()),
            None => (
                self.incoming_channels(&team_ids).await,
                self.channel_only_teams(&team_ids).await,
            ),
        };
        // Read before anything is removed: another team can hold the row of such a channel.
        let mut unread_shares = HashMap::new();
        for (team_id, _) in (team_ids.iter().zip(&incoming)).filter(|(_, read)| read.is_none()) {
            unread_shares.insert(team_id.clone(), self.store.incoming_channels(team_id)?);
        }
        let reported: HashSet<String> = (incoming.iter().flatten().flatten())
            .map(|channel| channel.id.clone())
            .collect();
        let kept: Vec<String> = team_ids.iter().chain(&shared.ids).cloned().collect();
        self.store.remove_teams_except(&kept)?;
        let listings = match listed {
            Some(listed) => Ok(listed
                .into_iter()
                .map(|team| Ok(team.channels.into_iter().map(listed_channel).collect()))
                .collect()),
            None => self.remote.channels_for_teams(&team_ids).await,
        };
        let listings = listings.map(|mut listings: Vec<_>| {
            for team in shared.listed {
                records.push(team_record(&graph::Team {
                    id: team.id.clone(),
                    display_name: team.name,
                }));
                team_ids.push(team.id);
                listings.push(Ok(team.channels.into_iter().map(listed_channel).collect()));
            }
            listings
        });
        // After the channels arrived: the window may read the store in between, and a team without
        // its channels would show as an empty one.
        self.store.upsert_teams(&records)?;
        for (team_id, thread_id) in &shared.thread_ids {
            self.store.set_team_thread_id(team_id, thread_id)?;
        }
        refresh.teams = records.len();
        let listings: Vec<_> = listings?;
        let deleted = self.deleted_channel_ids();
        // A channel has one row. Where it is listed already, a team it is shared with shows that row.
        let mut listed_ids: HashSet<String> = (listings.iter().flatten().flatten())
            .map(|channel| channel.id.clone())
            .collect();
        let mut incoming = incoming.into_iter();
        for (team_id, listing) in team_ids.iter().zip(listings) {
            let incoming = incoming.next();
            match listing {
                Ok(channels) => {
                    let mut channel_records: Vec<_> = channels
                        .iter()
                        .filter(|channel| !deleted.contains_key(&channel.id))
                        .map(|channel| channel_record(team_id, channel))
                        .collect();
                    let mut hosts: HashMap<String, String> = HashMap::new();
                    // `None` when they could not be read: the stored ones stay.
                    let mut shares = None;
                    match incoming {
                        Some(Some(shared_in)) => {
                            let mut also_here = Vec::new();
                            for channel in shared_in {
                                let Some(host) = channel.host_team_id() else {
                                    continue;
                                };
                                if deleted.contains_key(&channel.id) {
                                    continue;
                                }
                                if !listed_ids.insert(channel.id.clone()) {
                                    also_here.push(channel.id);
                                    continue;
                                }
                                hosts.insert(channel.id.clone(), host.to_owned());
                                channel_records.push(channel_record(
                                    team_id,
                                    &graph::Channel {
                                        id: channel.id,
                                        display_name: channel.display_name,
                                        membership_type: Some("shared".to_owned()),
                                    },
                                ));
                            }
                            shares = Some(also_here);
                        }
                        // Keep the ones known from before.
                        Some(None) => {
                            let stored = unread_shares.remove(team_id).unwrap_or_default();
                            for (mut record, host) in stored {
                                let elsewhere =
                                    record.team_id != *team_id && reported.contains(&record.id);
                                if elsewhere
                                    || deleted.contains_key(&record.id)
                                    || !listed_ids.insert(record.id.clone())
                                {
                                    continue;
                                }
                                record.team_id = team_id.clone();
                                hosts.insert(record.id.clone(), host);
                                channel_records.push(record);
                            }
                        }
                        None => {}
                    }
                    self.store.upsert_channels(&channel_records)?;
                    for record in &channel_records {
                        let host = hosts.get(&record.id).map(String::as_str);
                        self.store.set_channel_host(&record.id, host)?;
                    }
                    let kept: Vec<String> = channel_records
                        .iter()
                        .map(|channel| channel.id.clone())
                        .collect();
                    self.store.remove_channels_except(team_id, &kept)?;
                    if let Some(shares) = shares {
                        self.store.set_channel_shares(team_id, &shares)?;
                    }
                    self.store.remove_chats(&kept)?;
                    refresh.channels += channel_records.len();
                }
                Err(error) => {
                    refresh.failed += 1;
                    self.report(format!("cannot list channels of a team: {error}"));
                }
            }
        }
        Ok(())
    }
}

const META_CHANNEL_ONLY_TEAMS: &str = "channel_only_teams";

#[derive(Default)]
struct ChannelOnlyTeams {
    ids: Vec<String>,
    listed: Vec<chatsvc::ListedTeam>,
    thread_ids: Vec<(String, String)>,
}

/// Chats a folder can hold. Channels (`@thread.tacv2`) and message links stay on the team list.
/// Work 1:1 chats use `@unq.gbl.spaces`; group and meeting chats use `@thread.v2`.
fn is_folder_chat(id: &str) -> bool {
    id.ends_with("@unq.gbl.spaces") || id.ends_with("@thread.v2")
}

/// Graph refuses `/me/joinedTeams` for a guest of an org that does not let guests read its groups
/// (`GetUserGroupsRequest` … Forbidden) or whose Conditional Access asks for more than this
/// sign-in has (401), while Teams itself still lists the teams.
fn is_forbidden(error: &Error) -> bool {
    let Error::Graph(graph::Error::Session(session::Error::Api { status, body, .. })) = error
    else {
        return false;
    };
    *status == 403 || session::is_policy_refusal(*status, body)
}

fn listed_channel(channel: chatsvc::ListedChannel) -> graph::Channel {
    graph::Channel {
        id: channel.id,
        display_name: channel.name,
        membership_type: Some(channel.membership_type),
    }
}

fn is_due(last: Option<DateTime<Utc>>, interval: Duration) -> bool {
    last.is_none_or(|last| Utc::now() - last >= interval)
}

fn split_hidden(
    page: &ChatsPage,
    my_user_id: &str,
    states: &HashMap<String, ConversationState>,
    partners: &BotPartners,
    locally: &mut LocallyHidden,
    now: DateTime<Utc>,
) -> (Vec<ChatRecord>, Vec<String>) {
    let mut records = Vec::new();
    let mut hidden = Vec::new();
    for chat in &page.items {
        if resolve_hidden(chat, states, locally, now) {
            hidden.push(chat.id.clone());
        } else {
            records.push(partners.chat_record(chat, my_user_id));
        }
    }
    (records, hidden)
}

pub(crate) fn stored_chat_paging(store: &Store) -> ChatPaging {
    let next_link = store
        .meta(META_CHATS_NEXT_LINK)
        .ok()
        .flatten()
        .filter(|link| !link.is_empty());
    let exhausted = store.meta(META_CHATS_EXHAUSTED).ok().flatten().as_deref() == Some("true");
    ChatPaging::restored(next_link, exhausted)
}

fn store_chat_paging(store: &Store, paging: &ChatPaging) -> Result<()> {
    store.set_meta(META_CHATS_NEXT_LINK, paging.next_link().unwrap_or_default())?;
    store.set_meta(META_CHATS_EXHAUSTED, &paging.is_exhausted().to_string())?;
    Ok(())
}

struct ChatPagingLoadGuard<'a> {
    paging: &'a Mutex<ChatPaging>,
    events: &'a broadcast::Sender<CoreEvent>,
    finished: bool,
}

impl Drop for ChatPagingLoadGuard<'_> {
    fn drop(&mut self) {
        if !self.finished {
            self.paging
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .cancel();
            let _ = self.events.send(CoreEvent::SidebarChanged);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn listed(answer: Option<&str>) -> ConversationState {
        ConversationState {
            id: "19:meeting_a@thread.v2".into(),
            meeting_answer: answer.map(str::to_owned),
            creator: Some("8:orgid:ann".into()),
            ..ConversationState::default()
        }
    }

    #[test]
    fn a_meeting_chat_follows_the_answer_to_the_invitation() {
        let answer = |state: &ConversationState, me: &str| {
            muted_state(state, state, me).meeting_answer.unwrap()
        };
        for (text, expected) in [
            (Some("Accepted"), MeetingAnswer::Accepted),
            (Some("Tentative"), MeetingAnswer::Open),
            (Some("Declined"), MeetingAnswer::NotComing),
            (Some("Follow"), MeetingAnswer::NotComing),
            (None, MeetingAnswer::Open),
        ] {
            assert_eq!(answer(&listed(text), "me"), expected, "{text:?}");
            assert_eq!(answer(&listed(text), "ann"), MeetingAnswer::Unmuted);
        }
    }

    #[test]
    fn unmuting_the_chat_wins_over_the_answer() {
        let declined = listed(Some("Declined"));
        let mut unmuted = declined.clone();
        unmuted.alerts_chosen = true;
        let state = muted_state(&declined, &unmuted, "me");
        assert_eq!(state.meeting_answer, Some(MeetingAnswer::Unmuted));
        unmuted.muted = true;
        let state = muted_state(&declined, &unmuted, "me");
        assert_eq!(state.meeting_answer, Some(MeetingAnswer::NotComing));
        assert!(state.muted);
    }

    #[test]
    fn only_a_meeting_chat_has_an_answer() {
        let mut group = listed(Some("Accepted"));
        group.id = "19:a@thread.v2".into();
        assert_eq!(muted_state(&group, &group, "me").meeting_answer, None);
    }
}
