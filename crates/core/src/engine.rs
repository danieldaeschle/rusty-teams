use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use chatsvc::{ChatApp, ConversationRef, ConversationState, TeamPrivacy, TrouterEndpoint};
use chrono::{DateTime, Duration, Utc};
use graph::{DriveFolder, Graph, MESSAGE_PAGE_SIZE, Message};
use store::{
    ChatRecord, ImageFileCache, MessageChanges, MessageImportance, MessageRecord, Sidebar, Store,
    SyncState,
};
use tokio::sync::{OnceCell, broadcast};

use crate::chat_paging::ChatPaging;
use crate::error::{Error, Result};
use crate::events::CoreEvent;
use crate::folders::FolderSource;
use crate::links::LinkPreview;
use crate::mapping::{flatten_thread, message_record};
use crate::people::{DirectoryCache, MentionCache};
use crate::presence::Presence;
use crate::preview::OwnedPreview;
use crate::receipts::ReceiptCache;
use crate::remote::{Remote, RemotePage};
use crate::roster_event::thread_activity_record;
use crate::scheduled::NOTES_CHAT_ID;
use crate::user_writes::UserWrites;

const EVENT_CAPACITY: usize = 64;
const MAX_EMPTY_OLDER_PAGES: usize = 5;
/// Pages walked from the newest to find where a chat's stored history ends, when no older-page
/// link was stored for it.
const MAX_RESUME_PAGES: usize = 10;
pub(crate) const MEETING_CHAT_KIND: &str = "meeting";
pub(crate) const META_USER_ID: &str = "me_user_id";
// "me_tenant_id" could hold another member tenant than the home one, before the home tenant
// was told apart from them.
const META_TENANT_ID: &str = "me_home_tenant_id";
const META_DISPLAY_NAME: &str = "me_display_name";
const META_EMAIL: &str = "me_email";
const META_UPN: &str = "me_upn";
/// Older pages one [`SyncEngine::fill_channel`] loads: two are enough unless many of their posts
/// are events, which are not stored.
const MAX_FILL_PAGES: usize = 5;

/// The user whose chats `store` holds; `None` before the first sync.
pub fn cached_user_id(store: &Store) -> Option<String> {
    store.meta(META_USER_ID).ok().flatten()
}

#[derive(Debug, Clone)]
pub struct SyncConfig {
    pub chat_limit: usize,
    pub chat_page_size: usize,
    pub page_size: usize,
    /// Posts asked for when a channel that was never read is opened: the answer carries all their
    /// replies, so a smaller page shows sooner.
    pub channel_first_page_size: usize,
    pub open_limit: usize,
    pub max_catch_up_pages: usize,
    pub max_delta_pages: usize,
    pub teams_refresh_interval: Duration,
    pub team_layout_refresh_interval: Duration,
    pub full_chat_refresh_interval: Duration,
}

impl Default for SyncConfig {
    fn default() -> Self {
        SyncConfig {
            chat_limit: 200,
            chat_page_size: 50,
            page_size: MESSAGE_PAGE_SIZE,
            channel_first_page_size: 20,
            open_limit: MESSAGE_PAGE_SIZE,
            max_catch_up_pages: 10,
            max_delta_pages: 20,
            teams_refresh_interval: Duration::hours(6),
            team_layout_refresh_interval: Duration::minutes(15),
            full_chat_refresh_interval: Duration::days(7),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SidebarSummary {
    pub chats: usize,
    pub chat_pages: usize,
    pub full_chat_refresh: bool,
    pub teams_refreshed: bool,
    pub teams: usize,
    pub channels: usize,
    pub failed_teams: usize,
    /// The read marks were read, and with them when channels had their last post. A recent refresh
    /// reads those of the conversations with the latest activity.
    pub marks_read: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Delta {
    pub added: Vec<MessageRecord>,
    pub updated: Vec<MessageRecord>,
}

impl Delta {
    pub(crate) fn merge(&mut self, other: Delta) {
        for record in other.added {
            if !self
                .added
                .iter()
                .any(|known| known.message_id == record.message_id)
            {
                self.added.push(record);
            }
        }
        for record in other.updated {
            self.updated
                .retain(|known| known.message_id != record.message_id);
            self.updated.push(record);
        }
    }

    pub fn is_empty(&self) -> bool {
        self.added.is_empty() && self.updated.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Me {
    pub user_id: String,
    pub display_name: String,
}

pub(crate) enum Conversation {
    Chat,
    Channel { team_id: String },
}

pub struct SyncEngine<R: Remote = Graph> {
    pub(crate) remote: R,
    pub(crate) store: Arc<Store>,
    pub(crate) config: SyncConfig,
    pub(crate) events: broadcast::Sender<CoreEvent>,
    my_user_id: OnceCell<String>,
    my_tenant_id: OnceCell<String>,
    pub(crate) chat_list_settings_lock: tokio::sync::Mutex<()>,
    pub(crate) folder_source: Option<Arc<dyn FolderSource>>,
    /// Section, pin and collapse writes, so a folder read that overlapped one answers with older
    /// sections and must not overwrite them (issue #290).
    pub(crate) folder_writes: UserWrites,
    /// Channel and team hides and channel notification changes, for the team layout read.
    pub(crate) layout_writes: UserWrites,
    /// Skin tone and default reaction writes, for the chat list settings read.
    pub(crate) settings_writes: UserWrites,
    /// Makes a refresh's check and its cache store one step against a write's own store.
    pub(crate) folder_write_lock: tokio::sync::Mutex<()>,
    pub(crate) channel_layout_lock: tokio::sync::Mutex<()>,
    /// Each write sends the whole app bar that it read before.
    pub(crate) app_bar_lock: tokio::sync::Mutex<()>,
    /// The newest expand or collapse of each section, so an older one never stores over it.
    pub(crate) folder_toggles: std::sync::Mutex<std::collections::HashMap<String, u64>>,
    /// Per section, when its last expand or collapse started or finished, on `folder_toggle_seq`.
    pub(crate) folder_toggles_touched: std::sync::Mutex<std::collections::HashMap<String, u64>>,
    pub(crate) folder_toggle_seq: AtomicU64,
    pub(crate) presences: Mutex<HashMap<String, Presence>>,
    pub(crate) watched_presence: Mutex<HashSet<String>>,
    pub(crate) presence_endpoint: Mutex<Option<TrouterEndpoint>>,
    pub(crate) presence_subscribing: tokio::sync::Mutex<()>,
    pub(crate) avatars_in_flight: Mutex<HashSet<String>>,
    /// Threads channels whose feed was read since the app started: the first sync of the others
    /// reads it even when no reply came, and so does the one after a read that failed.
    pub(crate) feed_read: Mutex<HashSet<String>>,
    /// When the `rcmetadata` list of a channel was last read, since the app started.
    pub(crate) rc_read_at: Mutex<HashMap<String, std::time::Instant>>,
    /// Channels whose `rcmetadata` list is being read right now: a second read of one waits for
    /// nothing and does not start, so an older answer never lands after a newer one.
    pub(crate) rc_in_flight: Mutex<HashSet<String>>,
    /// Threads whose read marker is being written (`channel`, a newline, `root`): a second open of
    /// one does not write it twice.
    pub(crate) thread_reads_in_flight: Mutex<HashSet<String>>,
    /// The newest reply a second read asked for while the first was being written.
    pub(crate) thread_reads_wanted: Mutex<std::collections::HashMap<String, i64>>,
    /// Group pictures this app just set, by chat id: a chat listing fetched before the change landed
    /// would otherwise put the old picture back.
    pub(crate) set_pictures: Mutex<HashMap<String, (String, std::time::Instant)>>,
    /// The privacy this app gave a team, and when: Graph answers with the old one for some minutes.
    pub(crate) set_privacy: Mutex<HashMap<String, (TeamPrivacy, std::time::Instant)>>,
    /// When a message of each listed chat last changed, by the last listing.
    pub(crate) chat_changes: Mutex<HashMap<String, DateTime<Utc>>>,
    /// What the first row of the last listing was sorted by, channels included.
    pub(crate) listed_up_to: Mutex<Option<DateTime<Utc>>>,
    pub(crate) confirmed_reads: Mutex<crate::confirmed_reads::ConfirmedReads>,
    /// By chat id: whoever holds the lock is sending a read mark or an unread mark.
    pub(crate) mark_turns: Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>,
    /// Apart from the chats: their listing is another request and may lag behind chatsvc.
    pub(crate) confirmed_channel_reads: Mutex<crate::confirmed_reads::ConfirmedReads>,
    /// Scheduled messages that "Send now" posted already, by draft id.
    pub(crate) posted_scheduled: Mutex<std::collections::HashSet<String>>,
    pub(crate) images_in_flight: Mutex<HashSet<String>>,
    pub(crate) image_files: Option<Arc<ImageFileCache>>,
    pub(crate) directory_cache: Mutex<DirectoryCache>,
    pub(crate) mention_cache: MentionCache,
    preview_changed: AtomicBool,
    /// Conversations with a name written since their last [`Self::announce`].
    senders_named: Mutex<HashSet<String>>,
    pub(crate) receipts: ReceiptCache,
    pub(crate) channel_folders: Mutex<HashMap<String, DriveFolder>>,
    pub(crate) home_engine: Option<Arc<Self>>,
    /// Reattaching an upload from the cloud picker must not race a queued delete.
    pub(crate) discard_lock: tokio::sync::Mutex<()>,
    pub(crate) chat_apps: Mutex<HashMap<String, Vec<ChatApp>>>,
    pub(crate) user_apps: OnceCell<Vec<ChatApp>>,
    pub(crate) meeting_catalog: OnceCell<Vec<crate::meeting_apps::OfferedApp>>,
    /// Per chat: when the `@` picker may read its apps again. One lock per chat, so a slow chat holds up only itself.
    pub(crate) chat_apps_due:
        Mutex<HashMap<String, Arc<tokio::sync::Mutex<Option<tokio::time::Instant>>>>>,
    pub(crate) link_previews: Mutex<HashMap<String, Option<LinkPreview>>>,
    pub(crate) links_backfilled: Mutex<HashSet<String>>,
    pub(crate) forwards_healed: Mutex<HashSet<String>>,
    pub(crate) chat_states: Mutex<HashMap<String, ConversationState>>,
    pub(crate) app_channel_horizon_ms: Mutex<i64>,
    /// Held while the stored count of failed departure checks is read and written.
    pub(crate) departure_tries_lock: Mutex<()>,
    pub(crate) mark_all_channels_lock: tokio::sync::Mutex<()>,
    pub(crate) activity: Mutex<crate::activity_sync::ActivityState>,
    /// The last feed fetch for a tag mention: when it started and what it found. Held while one
    /// runs, so the lookups share it.
    pub(crate) tag_mention_fetch:
        tokio::sync::Mutex<Option<(tokio::time::Instant, Vec<chatsvc::MentionActivity>)>>,
    pub(crate) chat_paging: Mutex<ChatPaging>,
    pub(crate) locally_hidden_lock: Mutex<()>,
    pub(crate) bot_partners: Mutex<crate::bot_partners::BotPartners>,
    /// Per chat, the older-page links read since an older page last yielded a message, with the
    /// link stored when the load ended: a link back to one is a cycle, also when it spans several
    /// scrolls. Dropped on progress, and not used once another sync changed the stored link.
    older_links_read: Mutex<HashMap<String, (Option<String>, HashSet<String>)>>,
    /// Per chat, the older-page link last dropped as stale (until a stored link answers or a load
    /// yields a message): the same link refused again is an error, not another drop and walk from
    /// the newest page. A different link (from a later catch-up or walk) can be dropped again.
    older_links_dropped: Mutex<HashMap<String, String>>,
    /// One chat list line fill at a time ([`Self::fill_unknown_lines`]).
    pub(crate) line_fill_running: AtomicBool,
    /// Folder conversation ids that could not be fetched individually or from a fallback page.
    pub(crate) folder_chat_misses: Mutex<HashSet<String>>,
    /// History read for missing folder chats alone never changes the scroll cursor.
    pub(crate) folder_chat_paging: Mutex<ChatPaging>,
}

impl<R: Remote> SyncEngine<R> {
    pub fn new(remote: R, store: Arc<Store>) -> Self {
        Self::with_config(remote, store, SyncConfig::default())
    }

    pub fn with_config(remote: R, store: Arc<Store>, config: SyncConfig) -> Self {
        let chat_paging = crate::sidebar_sync::stored_chat_paging(&store);
        SyncEngine {
            remote,
            store,
            config,
            events: broadcast::channel(EVENT_CAPACITY).0,
            my_user_id: OnceCell::new(),
            my_tenant_id: OnceCell::new(),
            folder_source: None,
            folder_writes: UserWrites::default(),
            layout_writes: UserWrites::default(),
            settings_writes: UserWrites::default(),
            folder_write_lock: tokio::sync::Mutex::new(()),
            channel_layout_lock: tokio::sync::Mutex::new(()),
            app_bar_lock: tokio::sync::Mutex::new(()),
            folder_toggles: std::sync::Mutex::default(),
            folder_toggles_touched: std::sync::Mutex::default(),
            folder_toggle_seq: AtomicU64::new(0),
            chat_list_settings_lock: tokio::sync::Mutex::new(()),
            presences: Mutex::new(HashMap::new()),
            watched_presence: Mutex::new(HashSet::new()),
            presence_endpoint: Mutex::new(None),
            presence_subscribing: tokio::sync::Mutex::new(()),
            avatars_in_flight: Mutex::new(HashSet::new()),
            feed_read: Mutex::new(HashSet::new()),
            rc_read_at: Mutex::new(HashMap::new()),
            rc_in_flight: Mutex::new(HashSet::new()),
            thread_reads_in_flight: Mutex::new(HashSet::new()),
            thread_reads_wanted: Mutex::new(std::collections::HashMap::new()),
            set_privacy: Mutex::new(HashMap::new()),
            set_pictures: Mutex::new(HashMap::new()),
            chat_changes: Mutex::default(),
            listed_up_to: Mutex::default(),
            confirmed_reads: Mutex::default(),
            mark_turns: Mutex::default(),
            confirmed_channel_reads: Mutex::default(),
            posted_scheduled: Mutex::default(),
            images_in_flight: Mutex::new(HashSet::new()),
            image_files: None,
            directory_cache: Mutex::new(DirectoryCache::new()),
            mention_cache: MentionCache::default(),
            preview_changed: AtomicBool::new(false),
            senders_named: Mutex::new(HashSet::new()),
            receipts: ReceiptCache::default(),
            channel_folders: Mutex::new(HashMap::new()),
            home_engine: None,
            discard_lock: tokio::sync::Mutex::new(()),
            chat_apps: Mutex::new(HashMap::new()),
            user_apps: OnceCell::new(),
            meeting_catalog: OnceCell::new(),
            chat_apps_due: Mutex::new(HashMap::new()),
            link_previews: Mutex::new(HashMap::new()),
            links_backfilled: Mutex::new(HashSet::new()),
            forwards_healed: Mutex::new(HashSet::new()),
            chat_states: Mutex::new(HashMap::new()),
            app_channel_horizon_ms: Mutex::new(0),
            departure_tries_lock: Mutex::default(),
            mark_all_channels_lock: tokio::sync::Mutex::new(()),
            activity: Mutex::new(crate::activity_sync::ActivityState::default()),
            tag_mention_fetch: tokio::sync::Mutex::new(None),
            folder_chat_paging: Mutex::new(chat_paging.clone()),
            chat_paging: Mutex::new(chat_paging),
            locally_hidden_lock: Mutex::new(()),
            bot_partners: Mutex::default(),
            older_links_read: Mutex::default(),
            older_links_dropped: Mutex::default(),
            line_fill_running: AtomicBool::new(false),
            folder_chat_misses: Mutex::default(),
        }
    }

    /// Guest chats upload to the home OneDrive. Its engine owns cleanup even after the guest closes.
    pub fn with_home_engine(mut self, home: Arc<Self>) -> Self {
        self.home_engine = Some(home);
        self
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CoreEvent> {
        self.events.subscribe()
    }

    pub fn store(&self) -> &Arc<Store> {
        &self.store
    }

    pub fn remote(&self) -> &R {
        &self.remote
    }

    pub fn sidebar(&self) -> Result<Sidebar> {
        Ok(self.store.sidebar()?)
    }

    /// Cached page, newest messages last. Call `fetch_newer` afterwards for the network delta.
    pub fn open_conversation(&self, conversation_id: &str) -> Result<Vec<MessageRecord>> {
        Ok(self
            .store
            .messages(conversation_id, None, self.config.open_limit)?)
    }

    pub async fn fetch_newer(&self, conversation_id: &str) -> Result<Delta> {
        self.fetch_newer_sized(conversation_id, self.config.page_size)
            .await
    }

    /// [`Self::fetch_newer`] for a conversation on screen: a channel that was never read starts
    /// with a small page. Call [`Self::fill_channel`] afterwards.
    pub async fn fetch_newer_for_view(&self, conversation_id: &str) -> Result<Delta> {
        self.fetch_newer_sized(conversation_id, self.config.channel_first_page_size)
            .await
    }

    /// Loads older posts until a channel has at least those of a full page: agents and the local
    /// search read only what is cached. Goes on where an interrupted call stopped.
    pub async fn fill_channel(&self, conversation_id: &str) -> Result<()> {
        if self.store.channel(conversation_id)?.is_none() {
            return Ok(());
        }
        let mut loaded = Vec::new();
        for _ in 0..MAX_FILL_PAGES {
            if self.store.post_count(conversation_id)? >= self.config.page_size {
                break;
            }
            let page = self.load_older(conversation_id).await?;
            if page.is_empty() {
                break;
            }
            loaded.extend(page);
        }
        let mut records: Vec<_> = loaded.iter_mut().collect();
        let changed = self.attach_links(conversation_id, &mut records).await;
        self.announce(conversation_id, changed);
        Ok(())
    }

    async fn fetch_newer_sized(
        &self,
        conversation_id: &str,
        first_channel_page: usize,
    ) -> Result<Delta> {
        let heal = async {
            if self.heal_forwards(conversation_id).await {
                self.announce(conversation_id, true);
            }
        };
        let fetch = async {
            Ok::<_, Error>(match self.resolve(conversation_id).await? {
                Conversation::Chat => self.fetch_newer_chat(conversation_id).await?,
                Conversation::Channel { team_id } => {
                    self.fetch_newer_channel(&team_id, conversation_id, first_channel_page)
                        .await?
                }
            })
        };
        let (fetched, ()) = tokio::join!(fetch, heal);
        let mut delta = fetched?;
        let cache_changed = self.attach_delta_links(conversation_id, &mut delta).await
            | self.backfill_links(conversation_id).await;
        self.announce(conversation_id, cache_changed);
        self.name_senders(conversation_id).await;
        Ok(delta)
    }

    /// Also for messages stored earlier. Teams names the author of a post by the id where Graph
    /// sends `orgid:<id>` as the name.
    pub(crate) async fn name_senders(&self, conversation_id: &str) {
        let named = async {
            let unknown = self.name_known_senders(conversation_id)?;
            if !unknown.is_empty() {
                let names = self.remote.user_names(&unknown).await;
                self.store_names(conversation_id, &names)?;
            }
            Ok::<_, Error>(())
        };
        if let Err(error) = named.await {
            self.report(format!("cannot name the senders: {error}"));
        }
        self.announce(conversation_id, false);
    }

    /// Without a request. Returns who is still without a name.
    fn name_known_senders(&self, conversation_id: &str) -> Result<Vec<String>> {
        let mut unnamed = self.store.unnamed_senders(conversation_id)?;
        if unnamed.is_empty() {
            return Ok(unnamed);
        }
        let names = self.store.display_names(&unnamed)?;
        unnamed.retain(|user_id| !names.contains_key(user_id));
        self.store_names(conversation_id, &names)?;
        Ok(unnamed)
    }

    /// The next [`Self::announce`] tells about it, also when the work around this is given up.
    fn store_names(&self, conversation_id: &str, names: &HashMap<String, String>) -> Result<()> {
        if self.store.name_senders(conversation_id, names)? {
            self.senders_named
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(conversation_id.to_owned());
        }
        Ok(())
    }

    /// [`Self::name_senders`], also in `records`, which were read before it.
    pub(crate) async fn name_records(
        &self,
        conversation_id: &str,
        records: &mut [MessageRecord],
    ) -> Result<()> {
        self.name_senders(conversation_id).await;
        self.copy_stored_names(conversation_id, records)
    }

    fn copy_stored_names(
        &self,
        conversation_id: &str,
        records: &mut [MessageRecord],
    ) -> Result<()> {
        let unnamed: Vec<String> = records
            .iter()
            .filter(|record| record.sender_id.is_some() && record.sender_name.is_none())
            .map(|record| record.message_id.clone())
            .collect();
        if unnamed.is_empty() {
            return Ok(());
        }
        let mut stored = self.store.messages_by_id(conversation_id, &unnamed)?;
        for record in records {
            if let Some(stored) = stored.remove(&record.message_id) {
                record.sender_name = stored.sender_name;
            }
        }
        Ok(())
    }

    pub async fn fetch_until_cached(
        &self,
        conversation_id: &str,
        message_id: &str,
        retry_delays: &[std::time::Duration],
    ) -> Result<Delta> {
        let mut delta = Delta::default();
        for delay in retry_delays {
            if self.is_cached(conversation_id, message_id)? {
                break;
            }
            tokio::time::sleep(*delay).await;
            delta.merge(self.fetch_newer(conversation_id).await?);
        }
        Ok(delta)
    }

    fn is_cached(&self, conversation_id: &str, message_id: &str) -> Result<bool> {
        Ok(self
            .store
            .messages_by_id(conversation_id, &[message_id.to_owned()])?
            .contains_key(message_id))
    }

    /// A meeting can open a post older than the channel's cached pages.
    pub async fn open_channel_thread(&self, conversation_id: &str, root_id: &str) -> Result<()> {
        if !self.is_cached(conversation_id, root_id)?
            && let Some(post) = self.open_post(conversation_id, root_id).await?
            && post.replies_loaded
        {
            return Ok(());
        }
        self.refresh_thread(conversation_id, root_id).await?;
        Ok(())
    }

    pub async fn refresh_thread(&self, conversation_id: &str, root_id: &str) -> Result<Delta> {
        let delta = match self.resolve(conversation_id).await? {
            Conversation::Channel { team_id } => {
                self.refresh_channel_thread(&team_id, conversation_id, root_id)
                    .await?
            }
            Conversation::Chat => self.refresh_chat_thread(conversation_id, root_id).await?,
        };
        self.announce(conversation_id, !delta.is_empty());
        self.name_senders(conversation_id).await;
        Ok(delta)
    }

    /// A thread of a chat is a list of its own in the chat service, as one of a channel is.
    async fn refresh_chat_thread(&self, chat_id: &str, root_id: &str) -> Result<Delta> {
        let thread = ConversationRef::channel_reply(chat_id, root_id).conversation_id();
        let page = self
            .remote
            .chat_messages(&thread, None, self.config.page_size)
            .await?;
        let mut records: Vec<MessageRecord> = page
            .items
            .iter()
            .filter_map(|message| message_record(chat_id, message))
            .collect();
        for record in &mut records {
            record.reply_to_id = (record.message_id != root_id).then(|| root_id.to_owned());
        }
        self.ingest(chat_id, records)
    }

    pub async fn load_older(&self, conversation_id: &str) -> Result<Vec<MessageRecord>> {
        let conversation = self.resolve(conversation_id).await?;
        if self.store.sync_state(conversation_id)?.is_none() {
            self.fetch_newer(conversation_id).await?;
        }
        // A cycle of pages without a message can be longer than one call walks: remember the links
        // read until a page yields something, so a later scroll ends it instead of walking it again.
        let cursor = |engine: &Self| -> Result<Option<String>> {
            Ok(engine
                .store
                .sync_state(conversation_id)?
                .and_then(|state| state.older_cursor))
        };
        let read = self
            .older_links_read
            .lock()
            .unwrap()
            .remove(conversation_id);
        let current = cursor(self)?;
        let mut seen_links = read
            .filter(|(left_at, _)| *left_at == current)
            .map(|(_, links)| links)
            .unwrap_or_default();
        let result = self
            .load_older_rounds(conversation_id, &conversation, &mut seen_links)
            .await;
        let progressed = result.as_ref().is_ok_and(|records| !records.is_empty());
        if progressed {
            self.older_links_dropped
                .lock()
                .unwrap()
                .remove(conversation_id);
        }
        if !progressed
            && !seen_links.is_empty()
            && let Ok(left_at) = cursor(self)
        {
            self.older_links_read
                .lock()
                .unwrap()
                .insert(conversation_id.to_owned(), (left_at, seen_links));
        }
        result
    }

    async fn load_older_rounds(
        &self,
        conversation_id: &str,
        conversation: &Conversation,
        seen_links: &mut HashSet<String>,
    ) -> Result<Vec<MessageRecord>> {
        // At most one stale link dropped (and one walk from the newest page) per call.
        let mut dropped = false;
        // A page can hold only events we do not show; walk on so one call yields something.
        for _ in 0..MAX_EMPTY_OLDER_PAGES {
            let state = self.store.sync_state(conversation_id)?.unwrap_or_default();
            if !state.has_more {
                break;
            }
            let records = match conversation {
                Conversation::Chat => {
                    self.load_older_chat(conversation_id, state.clone(), seen_links, &mut dropped)
                        .await?
                }
                Conversation::Channel { .. } => {
                    self.load_older_channel(conversation_id, state.clone())
                        .await?
                }
            };
            if !records.is_empty() {
                let mut records = records;
                self.announce(conversation_id, true);
                self.name_records(conversation_id, &mut records).await?;
                return Ok(records);
            }
            // A page that moved nothing (an older link this client does not follow) would be read
            // again on the next round.
            if self.store.sync_state(conversation_id)?.as_ref() == Some(&state) {
                break;
            }
        }
        self.announce(conversation_id, false);
        Ok(Vec::new())
    }

    /// Known after the first sidebar refresh.
    pub fn me(&self) -> Option<Me> {
        Some(Me {
            user_id: self.store.meta(META_USER_ID).ok()??,
            display_name: self.store.meta(META_DISPLAY_NAME).ok()??,
        })
    }

    /// Cached chat messages from others after the last read time, at least 1 for an unread chat.
    pub fn unread_count(&self, conversation_id: &str) -> u32 {
        let unread_count = || -> Result<usize> {
            if let Some(channel) = self.store.channel(conversation_id)? {
                return Ok(usize::from(channel.unread));
            }
            let Some(chat) = self.store.chat(conversation_id)?.filter(|chat| chat.unread) else {
                return Ok(0);
            };
            let my_user_id = self.store.meta(META_USER_ID)?.unwrap_or_default();
            let cached =
                self.store
                    .count_messages_after(conversation_id, chat.last_read_at, &my_user_id)?;
            Ok(cached.max(1))
        };
        unread_count().map_or(0, |count| u32::try_from(count).unwrap_or(u32::MAX))
    }

    /// [`Self::unread_count`] of each unread chat among `chats`, which come fresh from the store.
    pub fn unread_counts(&self, chats: &[ChatRecord]) -> HashMap<String, u32> {
        self.of_unread(chats, |chat, my_user_id| {
            let cached = self
                .store
                .count_messages_after(&chat.id, chat.last_read_at, my_user_id)
                .map_or(0, |count| count.max(1));
            u32::try_from(cached).unwrap_or(u32::MAX)
        })
    }

    /// The importance of the last message of each unread chat among `chats`.
    pub fn unread_importance(&self, chats: &[ChatRecord]) -> HashMap<String, MessageImportance> {
        self.of_unread(chats, |chat, my_user_id| {
            self.store
                .unread_last_message_importance(&chat.id, chat.last_read_at, my_user_id)
                .unwrap_or_default()
        })
    }

    fn of_unread<T>(
        &self,
        chats: &[ChatRecord],
        value: impl Fn(&ChatRecord, &str) -> T,
    ) -> HashMap<String, T> {
        let my_user_id = self.store.meta(META_USER_ID).ok().flatten();
        let my_user_id = my_user_id.unwrap_or_default();
        chats
            .iter()
            .filter(|chat| chat.unread)
            .map(|chat| (chat.id.clone(), value(chat, &my_user_id)))
            .collect()
    }

    pub(crate) async fn my_user_id(&self) -> Result<String> {
        let id = self
            .my_user_id
            .get_or_try_init(|| async {
                if let Some(cached) = self.store.meta(META_USER_ID)? {
                    return Ok::<_, Error>(cached);
                }
                self.remember_me().await
            })
            .await?;
        Ok(id.clone())
    }

    pub(crate) async fn ensure_display_name(&self) -> Result<()> {
        if self.store.meta(META_DISPLAY_NAME)?.is_none()
            || self.store.meta(META_EMAIL)?.is_none()
            || self.store.meta(META_UPN)?.is_none()
        {
            self.remember_me().await?;
        }
        Ok(())
    }

    async fn remember_me(&self) -> Result<String> {
        let user = self.remote.me().await?;
        self.store.set_meta(META_USER_ID, &user.id)?;
        if let Some(name) = user.display_name.as_deref() {
            self.store.set_meta(META_DISPLAY_NAME, name)?;
        }
        let email = user.mail.as_deref().or(user.user_principal_name.as_deref());
        self.store.set_meta(META_EMAIL, email.unwrap_or_default())?;
        // Microsoft sign-in matches the UPN (userPrincipalName), which can differ from SMTP mail.
        let upn = user.user_principal_name.as_deref().or(user.mail.as_deref());
        self.store.set_meta(META_UPN, upn.unwrap_or_default())?;
        Ok(user.id)
    }

    /// The tenant of the signed-in account, cached after the first lookup.
    pub async fn followed_people(&self) -> Result<Vec<chatsvc::followed_people::FollowedContact>> {
        self.remote.followed_people().await
    }

    pub async fn set_followed(&self, user_id: &str, follow: bool) -> Result<()> {
        let tenant_id = self.my_tenant_id().await?;
        self.remote.set_followed(user_id, &tenant_id, follow).await
    }

    pub async fn my_tenant_id(&self) -> Result<String> {
        let tenant = self
            .my_tenant_id
            .get_or_try_init(|| async {
                if let Some(cached) = self.store.meta(META_TENANT_ID)? {
                    return Ok::<_, Error>(cached);
                }
                let tenant = self.remote.my_tenant_id().await?;
                self.store.set_meta(META_TENANT_ID, &tenant)?;
                Ok(tenant)
            })
            .await?;
        Ok(tenant.clone())
    }

    pub async fn meeting_join(&self, chat_id: &str) -> Result<Option<crate::ChatMeeting>> {
        Ok(crate::ChatMeeting::from_chat(
            self.remote.chat(chat_id).await?,
        ))
    }

    pub(crate) async fn resolve(&self, conversation_id: &str) -> Result<Conversation> {
        match self.resolve_stored(conversation_id) {
            Err(Error::UnknownConversation(_)) => self.fetch_unknown_chat(conversation_id).await,
            resolved => resolved,
        }
    }

    async fn fetch_unknown_chat(&self, conversation_id: &str) -> Result<Conversation> {
        let chat = match self.remote.chat(conversation_id).await {
            Ok(chat) => chat,
            Err(Error::UnknownConversation(_)) => {
                self.refresh_teams_for_new_channel().await;
                return self.resolve_stored(conversation_id);
            }
            Err(Error::Graph(graph::Error::Session(session::Error::Api {
                status: 403 | 404,
                ..
            }))) => {
                return Err(Error::UnknownConversation(conversation_id.to_owned()));
            }
            Err(error) => return Err(error),
        };
        let my_user_id = self.my_user_id().await?;
        self.resolve_bot_partners(std::slice::from_ref(&chat), &my_user_id)
            .await;
        self.store
            .upsert_chats(&[self.partner_chat_record(&chat, &my_user_id)])?;
        let _ = self.events.send(CoreEvent::SidebarChanged);
        Ok(Conversation::Chat)
    }

    pub(crate) fn resolve_stored(&self, conversation_id: &str) -> Result<Conversation> {
        if conversation_id == NOTES_CHAT_ID {
            return Ok(Conversation::Chat);
        }
        if let Some(channel) = self.store.channel(conversation_id)? {
            let host = self.store.channel_host(conversation_id)?;
            return Ok(Conversation::Channel {
                team_id: host.unwrap_or(channel.team_id),
            });
        }
        if self.store.chat(conversation_id)?.is_some() {
            return Ok(Conversation::Chat);
        }
        Err(Error::UnknownConversation(conversation_id.to_owned()))
    }

    async fn fetch_newer_chat(&self, conversation_id: &str) -> Result<Delta> {
        let previous = self.store.sync_state(conversation_id)?.unwrap_or_default();
        let mut collected: Vec<MessageRecord> = Vec::new();
        let mut collected_ids = HashSet::new();
        let mut link: Option<String> = None;
        let mut seen_links = HashSet::new();
        let mut unfollowed = false;
        // Where the pages' coverage ends, in last-change time: every message that arrived since
        // is read. An old message edited since is read too, before it; the view keeps it by its
        // edit time (`without_islands`), so the boundary does not move back for it.
        let mut covered_fetched: Option<DateTime<Utc>> = None;
        let mut reached_known = false;
        let mut ends = false;
        let mut cycled = false;
        for _ in 0..self.config.max_catch_up_pages.max(1) {
            let page = self.chat_page(conversation_id, link.as_deref()).await?;
            let page_covered = covered_from(&page);
            // The list is ordered by last change: an edited message can show up on two pages, the
            // newer page has its newer version.
            collected.extend(
                page.items
                    .iter()
                    .filter_map(|message| message_record(conversation_id, message))
                    .filter(|record| collected_ids.insert(record.message_id.clone())),
            );
            covered_fetched = [covered_fetched, page_covered].into_iter().flatten().min();
            // A link back to a page read in this catch-up would be asked for again and again.
            unfollowed = page.older_unfollowed;
            ends = page.next_link.is_none() && !unfollowed;
            cycled = page
                .next_link
                .as_ref()
                .is_some_and(|next| !seen_links.insert(next.clone()));
            link = page.next_link.filter(|_| !cycled);
            let Some(known) = previous.newest_seen else {
                break;
            };
            // An empty page has no boundary: unknown, so the catch-up follows its link. A cycle
            // ends the walk without reaching the known messages: the gap stays open.
            reached_known = ends || page_covered.is_some_and(|covered| covered <= known);
            if reached_known || link.is_none() {
                break;
            }
        }
        // A link this client does not follow is not the end of the history, nor is a cycle: with
        // no link stored, the next older load walks from the newest page.
        let has_next = link.is_some() || unfollowed || cycled;
        let newest_fetched = collected.iter().map(|record| record.created_at).max();
        let mut collected = collected;
        let covered = covered_fetched.filter(|_| has_next);
        let ((), activities) = tokio::join!(
            self.apply_chat_emotions(conversation_id, &mut collected),
            self.meeting_activities(conversation_id, covered),
        );
        collected.extend(activities);
        // One write for both: a reader between them would see the new messages with the old
        // paging state and miss a gap. The state merges with committed paging progress.
        let update_state = |latest: &mut SyncState, _, _| {
            let overlaps_latest = latest.newest_seen.is_some_and(|latest_known| {
                (previous.newest_seen.is_some() && reached_known)
                    || ends
                    || covered_fetched.is_some_and(|covered| covered <= latest_known)
            });
            latest.newest_seen = [latest.newest_seen, previous.newest_seen, newest_fetched]
                .into_iter()
                .flatten()
                .max();
            if !overlaps_latest {
                // Stored messages before the gap are islands until older pages reach them. With
                // no boundary read at all, keep the previous one.
                latest.oldest_loaded = covered_fetched.or(latest.oldest_loaded);
                latest.has_more = has_next;
                latest.older_cursor = link;
                latest.delta_link = None;
            }
        };
        let ((), changes) = self.store.upsert_messages_with_sync_state(
            conversation_id,
            &collected,
            false,
            update_state,
        )?;
        let delta = self.ingested(collected, changes, true)?;
        // The timeline can read the cached messages while link previews are still loading.
        self.announce(conversation_id, !delta.is_empty());
        Ok(delta)
    }

    /// `seen_links`: the older-page links read in this load; a link back to one is a cycle.
    async fn load_older_chat(
        &self,
        conversation_id: &str,
        state: SyncState,
        seen_links: &mut HashSet<String>,
        dropped: &mut bool,
    ) -> Result<Vec<MessageRecord>> {
        let (walked, page) = match self
            .older_chat_page(conversation_id, &state, seen_links)
            .await
        {
            Ok(found) => {
                // The stored link answered: a later refusal of a link is a new one.
                if state.older_cursor.is_some() {
                    self.older_links_dropped
                        .lock()
                        .unwrap()
                        .remove(conversation_id);
                }
                found
            }
            // One drop per call, and never the same link twice: a service that refuses every link
            // would otherwise cost a walk from the newest page on every round of every scroll.
            Err(error)
                if !*dropped
                    && is_stale_link(&error)
                    && state.older_cursor.as_ref().is_some_and(|link| {
                        self.older_links_dropped
                            .lock()
                            .unwrap()
                            .get(conversation_id)
                            != Some(link)
                    }) =>
            {
                *dropped = true;
                if let Some(link) = &state.older_cursor {
                    self.older_links_dropped
                        .lock()
                        .unwrap()
                        .insert(conversation_id.to_owned(), link.clone());
                }
                self.drop_older_link(conversation_id, &state, &error)?;
                seen_links.clear();
                return Ok(Vec::new());
            }
            Err(error) => return Err(error),
        };
        if let Some(link) = &state.older_cursor {
            seen_links.insert(link.clone());
        }
        let page_covered = covered_from(&page);
        // A link back to a page read in this load would be asked for again and again.
        let next_link = page
            .next_link
            .clone()
            .filter(|next| !seen_links.contains(next));
        // A link this client does not follow is not the end: the history stays open, from the same
        // place (the link read last, else a walk from the newest page).
        let has_more = next_link.is_some() || page.older_unfollowed;
        let older_cursor = match next_link {
            Some(next) => Some(next),
            None if page.older_unfollowed => state.older_cursor.clone(),
            None => None,
        };
        // Walked pages are newer than the page found: the first copy of a message is its newest.
        let mut ids = HashSet::new();
        let mut records: Vec<_> = walked
            .iter()
            .chain(&page.items)
            .filter_map(|message| message_record(conversation_id, message))
            .filter(|record| ids.insert(record.message_id.clone()))
            .collect();
        self.apply_chat_emotions(conversation_id, &mut records)
            .await;
        let covered = page_covered.filter(|_| has_more);
        records.extend(
            self.meeting_activities(conversation_id, covered)
                .await
                .into_iter()
                .filter(|record| {
                    state
                        .oldest_loaded
                        .is_none_or(|oldest| record.created_at <= oldest)
                }),
        );
        // An older page must not replace a newer version stored from a newer page.
        let delta = self.ingest_with(conversation_id, records.clone(), true, false)?;
        // A sync that ran meanwhile wins if it moved the boundary.
        self.store.update_sync_state(conversation_id, |latest| {
            if latest.oldest_loaded == state.oldest_loaded
                && latest.older_cursor == state.older_cursor
            {
                latest.oldest_loaded = [page_covered, state.oldest_loaded]
                    .into_iter()
                    .flatten()
                    .min();
                latest.has_more = has_more;
                latest.older_cursor = older_cursor;
            }
        })?;
        // The view already shows every stored message (it reads the cache before asking for a
        // page): return only what this load added. Pages walked from the newest, rows kept as
        // newer and rows a catch-up stored before are not new to it.
        let added: HashSet<&str> = delta
            .added
            .iter()
            .map(|record| record.message_id.as_str())
            .collect();
        records.retain(|record| added.contains(record.message_id.as_str()));
        Ok(sorted(records))
    }

    /// The service no longer answers the stored older-page link (it expires): forget it and keep
    /// the history open, so the next round walks from the newest page instead.
    fn drop_older_link(
        &self,
        conversation_id: &str,
        state: &SyncState,
        error: &Error,
    ) -> Result<()> {
        let reason = match error_status(error) {
            Some(status) => format!("HTTP {status}"),
            None => "no longer usable".to_owned(),
        };
        log::debug!(
            "chat history: stored older-page link refused, walking from the newest page ({reason})"
        );
        self.store.update_sync_state(conversation_id, |latest| {
            if latest.older_cursor == state.older_cursor {
                latest.older_cursor = None;
                latest.has_more = true;
            }
        })?;
        Ok(())
    }

    /// One page of a chat's messages. While the account has no notes thread on the server the
    /// chat service answers the notes chat's first page with 404 `LocationLookupFailed`: that
    /// is an empty history, not a failed read to show and retry. Only while nothing of the chat
    /// is stored: with a history here, the same answer must not close it.
    async fn chat_page(&self, conversation_id: &str, link: Option<&str>) -> Result<RemotePage> {
        let page = self
            .remote
            .chat_messages(conversation_id, link, self.config.page_size)
            .await;
        match page {
            Err(error)
                if link.is_none()
                    && crate::notes_chat::is_notes_chat(conversation_id)
                    && thread_not_located(&error)
                    && self.nothing_stored(conversation_id)? =>
            {
                Ok(RemotePage {
                    items: Vec::new(),
                    next_link: None,
                    older_unfollowed: false,
                    oldest_at: None,
                })
            }
            page => page,
        }
    }

    fn nothing_stored(&self, conversation_id: &str) -> Result<bool> {
        let unpaged = self
            .store
            .sync_state(conversation_id)?
            .is_none_or(|state| state.newest_seen.is_none() && state.oldest_loaded.is_none());
        Ok(unpaged && self.store.message_count(conversation_id)? == 0)
    }

    /// The page behind the stored older-page link. State stored before chats kept the link has
    /// none: walk from the newest page to the first page reaching past the oldest loaded message.
    /// Returns the items of the pages walked past (newest first; they can hold old messages
    /// edited since, so they are stored too) and the page found. A walk that reaches its page cap
    /// first returns the last page read: its link is stored, so the next round goes on from there.
    /// The links walked are added to `seen_links`, which starts afresh for a walk.
    async fn older_chat_page(
        &self,
        conversation_id: &str,
        state: &SyncState,
        seen_links: &mut HashSet<String>,
    ) -> Result<(Vec<Message>, RemotePage)> {
        if let Some(link) = state.older_cursor.as_deref() {
            let page = self.chat_page(conversation_id, Some(link)).await?;
            return Ok((Vec::new(), page));
        }
        let mut walked = Vec::new();
        seen_links.clear();
        let mut page = self.chat_page(conversation_id, None).await?;
        for _ in 1..MAX_RESUME_PAGES {
            let reaches_back = covered_from(&page)
                .is_some_and(|oldest| state.oldest_loaded.is_none_or(|known| oldest < known));
            let Some(link) = page
                .next_link
                .clone()
                .filter(|link| !reaches_back && seen_links.insert(link.clone()))
            else {
                break;
            };
            let next = self.chat_page(conversation_id, Some(&link)).await?;
            walked.append(&mut std::mem::replace(&mut page, next).items);
        }
        Ok((walked, page))
    }

    /// Graph leaves meeting chat system events out; chatsvc has them.
    async fn meeting_activities(
        &self,
        conversation_id: &str,
        covered_from: Option<DateTime<Utc>>,
    ) -> Vec<MessageRecord> {
        let is_meeting = self
            .store
            .chat(conversation_id)
            .ok()
            .flatten()
            .is_some_and(|chat| chat.kind == MEETING_CHAT_KIND);
        if !is_meeting {
            return Vec::new();
        }
        let Ok(activities) = self.remote.chat_thread_activities(conversation_id).await else {
            return Vec::new();
        };
        activities
            .iter()
            .filter(|activity| covered_from.is_none_or(|from| activity.created_at >= from))
            .map(|activity| thread_activity_record(conversation_id, activity))
            .collect()
    }

    pub(crate) fn ingest(
        &self,
        conversation_id: &str,
        records: Vec<MessageRecord>,
    ) -> Result<Delta> {
        self.ingest_with(conversation_id, records, false, false)
    }

    /// `keep_newer`: the records come from an older page, which must not replace a stored row
    /// that is newer (see [`store::Store::upsert_older_messages`]); the rows kept are left out
    /// of the delta.
    /// `fill_unknown`: the records are the chat's newest, so they may fill a line never known (see
    /// [`store::Store::update_chat_preview`]); an older page or a window around a message must not.
    pub(crate) fn ingest_with(
        &self,
        conversation_id: &str,
        records: Vec<MessageRecord>,
        keep_newer: bool,
        fill_unknown: bool,
    ) -> Result<Delta> {
        if records.is_empty() {
            return Ok(Delta::default());
        }
        debug_assert!(
            records
                .iter()
                .all(|record| record.conversation_id == conversation_id)
        );
        let changes = self.store.upsert_message_changes(&records, keep_newer)?;
        self.ingested(records, changes, fill_unknown)
    }

    /// What follows the write of `records`.
    fn ingested(
        &self,
        mut records: Vec<MessageRecord>,
        changes: MessageChanges,
        fill_unknown: bool,
    ) -> Result<Delta> {
        records.retain(|record| !changes.kept.contains(&record.message_id));
        // Before the change is announced, so a notification and the chat list have the name.
        if let Some(record) = records.iter().find(|record| record.sender_name.is_none()) {
            let conversation_id = record.conversation_id.clone();
            // The messages are stored already, so a failure here must not fail the load.
            if let Err(error) = self.name_ingested(&conversation_id, &mut records) {
                self.report(format!("cannot name the senders: {error}"));
            }
        }
        self.update_chat_preview(&records, fill_unknown)?;
        Ok(Delta {
            added: sorted(changes.added),
            updated: sorted(changes.updated),
        })
    }

    fn name_ingested(&self, conversation_id: &str, records: &mut [MessageRecord]) -> Result<()> {
        self.name_known_senders(conversation_id)?;
        self.copy_stored_names(conversation_id, records)
    }

    /// A call keeps the older line but moves the chat time to the call, like Teams.
    pub(crate) fn update_chat_preview(
        &self,
        records: &[MessageRecord],
        fill_unknown: bool,
    ) -> Result<()> {
        let (calls, lines): (Vec<&MessageRecord>, Vec<&MessageRecord>) = records
            .iter()
            .filter(|record| crate::preview::moves_the_chat(record))
            .partition(|record| crate::preview::keeps_previous_line(record));
        let mut changed = false;
        if let Some(newest) = lines.into_iter().max_by_key(|record| record.created_at) {
            let preview = OwnedPreview::from_record(newest);
            changed |= self.store.update_chat_preview(
                &newest.conversation_id,
                newest.created_at,
                &preview.as_store(),
                fill_unknown,
            )?;
            // The chat listing confirms it later; a live arrival must not wait for it.
            if fill_unknown
                && !preview.system
                && self
                    .store
                    .meta(META_USER_ID)?
                    .is_some_and(|me| preview.sender_id.as_ref() != Some(&me))
            {
                changed |= self
                    .store
                    .mark_chat_unread_since_read(&newest.conversation_id, newest.created_at)?;
            }
        }
        if let Some(call) = calls.into_iter().max_by_key(|record| record.created_at) {
            changed |= self
                .store
                .touch_chat_time(&call.conversation_id, call.created_at)?;
        }
        if changed {
            self.preview_changed.store(true, Ordering::SeqCst);
        }
        Ok(())
    }

    pub(crate) fn announce(&self, conversation_id: &str, changed: bool) {
        let named = self
            .senders_named
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(conversation_id);
        if changed || named {
            let _ = self.events.send(CoreEvent::MessagesChanged {
                conversation_id: conversation_id.to_owned(),
            });
        }
        if self.preview_changed.swap(false, Ordering::SeqCst) {
            let _ = self.events.send(CoreEvent::SidebarChanged);
        }
    }

    pub(crate) fn announce_stored_late(&self, conversation_id: &str, delta: &Delta) {
        if delta.added.is_empty() {
            return;
        }
        let _ = self.events.send(CoreEvent::MessagesStoredLate {
            conversation_id: conversation_id.to_owned(),
            message_ids: delta
                .added
                .iter()
                .map(|record| record.message_id.clone())
                .collect(),
        });
    }

    pub(crate) fn report(&self, message: String) {
        let _ = self.events.send(CoreEvent::Error { message });
    }
}

/// The service no longer answers an older-page link, so asking again cannot help: a link this
/// client no longer follows, a page without messages, or 400, 404 or 410. Not other client errors
/// (a 403 can pass, and must not throw a good link away), nor a network failure.
pub(crate) fn is_stale_link(error: &Error) -> bool {
    matches!(error, Error::StaleOlderLink)
        || error_status(error).is_some_and(|status| matches!(status, 400 | 404 | 410))
}

const THREAD_NOT_LOCATED: &str = "LocationLookupFailed";

/// The chat service knows no place for the thread: it does not exist (yet).
fn thread_not_located(error: &Error) -> bool {
    matches!(
        error,
        Error::Graph(graph::Error::Session(session::Error::Api { status: 404, message, body, .. }))
            if message.contains(THREAD_NOT_LOCATED) || body.to_string().contains(THREAD_NOT_LOCATED)
    )
}

pub(crate) fn error_status(error: &Error) -> Option<u16> {
    match error {
        Error::Graph(graph::Error::Session(session::Error::Api { status, .. })) => Some(*status),
        _ => None,
    }
}

/// Where the page's coverage ends, the paging boundary: the page's own boundary when it has one
/// (a chat page lists by last change, so an edited old message must not pull it back), else its
/// oldest item. Every message that arrived at or after it is in this page or a newer one.
fn covered_from(page: &RemotePage) -> Option<DateTime<Utc>> {
    page.oldest_at.or_else(|| {
        page.items
            .iter()
            .filter_map(|message| message.created_date_time)
            .min()
    })
}

pub(crate) fn thread_records(channel_id: &str, threads: &[Message]) -> Vec<MessageRecord> {
    threads
        .iter()
        .flat_map(|thread| flatten_thread(channel_id, thread))
        .collect()
}

pub(crate) fn sorted(mut records: Vec<MessageRecord>) -> Vec<MessageRecord> {
    records.sort_by(|left, right| {
        left.created_at
            .cmp(&right.created_at)
            .then_with(|| left.message_id.cmp(&right.message_id))
    });
    records
}
