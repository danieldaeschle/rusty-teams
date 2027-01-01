use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use chatsvc::{ChatListing, UserProfile, UserProfiles, messages::MessageTransport};
use chrono::{DateTime, Utc};
use futures_util::{StreamExt, stream};
use graph::{Chat, Member, Message};
use serde_json::Value;
use session::Session;
use store::Store;

use super::chat::{
    NativeMember, ORGID_PREFIX, aggregator_members, chat_type, graph_chat,
    graph_chat_from_aggregator, graph_member, is_team_thread, one_on_one_ids, sorted_by,
    thread_bots, thread_members,
};
use super::message::graph_message;
use crate::error::{Error, Result};
use crate::member_changes::MemberChanges;
use crate::remote::{ChatsPage, RemotePage};

const THREADS_IN_FLIGHT: usize = 6;

// v2: rosters now also carry the chat's bots; a v1 cache would hide them
// until the roster version changes.
const META_ROSTERS: &str = "native_rosters_v2";
const META_PROFILES: &str = "native_profiles";

fn roster_key(conversation: &Value) -> String {
    let version = &conversation["threadProperties"]["rosterVersion"];
    let last = &conversation["lastMessage"];
    let kind = last["messagetype"]
        .as_str()
        .or_else(|| last["messageType"].as_str());
    // A membership event can arrive without a new rosterVersion. Include its
    // identity so the next listing refreshes once, even after a restart.
    match kind {
        Some(
            "ThreadActivity/AddMember"
            | "ThreadActivity/MemberJoined"
            | "ThreadActivity/DeleteMember"
            | "ThreadActivity/MemberLeft",
        ) => serde_json::json!([version, kind, last["id"]]).to_string(),
        _ => version.to_string(),
    }
}

/// What the chat service lookups learned in one session, so one org's cache never holds another's.
#[derive(Default)]
struct Caches {
    /// Profiles looked up so far; `None` when the directory does not know the id, such as a bot.
    profiles: Mutex<HashMap<String, Option<UserProfile>>>,
    external: Mutex<HashMap<String, Option<String>>>,
    tenants: Mutex<HashMap<String, String>>,
    /// Thread members by chat, keyed by the roster version and any latest membership activity.
    rosters: Mutex<HashMap<String, (String, Vec<NativeMember>)>>,
    /// My removals, which a roster asked for before them does not know.
    removals: MemberChanges,
    /// Profiles that came from the store and were not fetched in this run.
    stale_profiles: Mutex<HashSet<String>>,
    /// Failed lookups to retry after the next sync.
    retries: Mutex<HashSet<String>>,
    /// Set after each sync: the next profile lookup refetches `stale_profiles` and `retries`, so
    /// the first sync stays fast.
    profiles_refresh: AtomicBool,
    /// Set when `rosters` or `profiles` changed since the last save.
    dirty: AtomicBool,
    /// The store is read once per session; later syncs keep the caches in memory.
    loaded: OnceLock<()>,
}

/// The roster and profile caches of one session.
#[derive(Clone)]
pub struct NativeCache(Arc<Caches>);

/// Chats, members and messages read from the Teams chat service instead of Graph.
pub struct NativeChats<'a> {
    session: &'a Session,
    cache: NativeCache,
}

impl<'a> NativeChats<'a> {
    pub fn new(session: &'a Session) -> Self {
        NativeChats {
            session,
            cache: NativeCache::of(session),
        }
    }

    pub async fn first_page(&self, page_size: usize) -> Result<ChatsPage> {
        let url = ChatListing::new(self.session).first_page_url(page_size);
        self.page(&url).await
    }

    pub async fn page(&self, url: &str) -> Result<ChatsPage> {
        let listing = ChatListing::new(self.session);
        let page = listing.page(url).await?;
        let conversations: Vec<&Value> = page
            .conversations
            .iter()
            .filter(|conversation| chat_type(conversation).is_some())
            .collect();
        let keys: Vec<(String, String)> = conversations
            .iter()
            .map(|conversation| {
                (
                    conversation["id"].as_str().unwrap_or_default().to_owned(),
                    roster_key(conversation),
                )
            })
            .collect();
        let rosters: Vec<Vec<NativeMember>> = stream::iter(keys)
            .map(|(chat_id, version)| Self::roster(&self.cache, &listing, chat_id, version))
            .buffered(THREADS_IN_FLIGHT)
            .collect()
            .await;
        // Bots ride along in the roster cache but stay beside the people:
        // no directory profile, no title, no count.
        let user_ids: Vec<String> = rosters
            .iter()
            .flatten()
            .filter(|member| !member.is_bot())
            .map(|member| member.user_id.clone())
            .collect();
        self.learn_profiles(&user_ids).await;
        let items = conversations
            .into_iter()
            .zip(rosters)
            .filter_map(|(conversation, roster)| {
                let (bots, people): (Vec<_>, Vec<_>) =
                    roster.into_iter().partition(|member| member.is_bot());
                let bots = bots
                    .iter()
                    .map(|member| graph_member(member, None))
                    .collect();
                graph_chat(conversation, self.named(people, true), bots)
            })
            .collect();
        Ok(ChatsPage {
            items,
            next_link: page.next_url,
            sorted_from: page.conversations.first().and_then(sorted_by),
            // Of all rows: a page can end with channels, or have nothing else.
            sorted_down_to: page.conversations.last().and_then(sorted_by),
        })
    }

    pub async fn chat(&self, chat_id: &str) -> Result<Chat> {
        let chat = chatsvc::aggregator_chat(self.session, chat_id).await?;
        if is_team_thread(&chat) {
            return Err(Error::UnknownConversation(chat_id.to_owned()));
        }
        let (bots, mut members): (Vec<_>, Vec<_>) = aggregator_members(&chat)
            .into_iter()
            .partition(|member| member.is_bot());
        let user_ids: Vec<String> = members
            .iter()
            .map(|member| member.user_id.clone())
            .collect();
        self.learn_profiles(&user_ids).await;
        for member in &mut members {
            if member.name.is_none() {
                member.name = self.cache.profile_name(&member.user_id);
            }
        }
        let members = members
            .iter()
            .map(|member| {
                graph_member(member, self.cache.profile_email(&member.user_id).as_deref())
            })
            .collect();
        let bots = bots
            .iter()
            .map(|member| graph_member(member, None))
            .collect();
        graph_chat_from_aggregator(&chat, members, bots)
            .ok_or_else(|| Error::Unsupported("a chat the chat service aggregator cannot describe"))
    }

    /// A chat just created here, before the chat service lists it.
    pub async fn created_chat(
        &self,
        chat_id: &str,
        kind: &str,
        topic: Option<&str>,
        user_ids: &[String],
    ) -> Result<Chat> {
        self.learn_profiles(user_ids).await;
        let members: Vec<NativeMember> = user_ids
            .iter()
            .map(|user_id| NativeMember {
                user_id: user_id.clone(),
                owner: kind != "oneOnOne",
                guest: false,
                name: None,
            })
            .collect();
        serde_json::from_value(serde_json::json!({
            "id": chat_id,
            "topic": topic,
            "chatType": kind,
            "createdDateTime": Utc::now().to_rfc3339(),
            "members": self.named(members, false),
        }))
        .map_err(|_| Error::Unsupported("a new chat without a Graph shape"))
    }

    pub async fn members(&self, chat_id: &str) -> Result<Vec<Member>> {
        let listing = ChatListing::new(self.session);
        let thread = listing.thread(chat_id).await?;
        self.named_members(thread_members(&thread)).await
    }

    pub async fn channel_members(&self, channel_id: &str) -> Result<Vec<Member>> {
        let rows = ChatListing::new(self.session)
            .channel_members(channel_id)
            .await?;
        Ok(channel_profiles(
            &self.cache,
            &UserProfiles::new(self.session),
            super::chat::roster_members(&rows),
        )
        .await)
    }

    async fn named_members(&self, members: Vec<NativeMember>) -> Result<Vec<Member>> {
        let user_ids: Vec<String> = members
            .iter()
            .map(|member| member.user_id.clone())
            .collect();
        self.learn_profiles(&user_ids).await;
        let named = self.named(members, false);
        Ok(named
            .into_iter()
            .filter_map(|member| serde_json::from_value(member).ok())
            .collect())
    }

    /// The newest page, or with `older_link` the page behind a [`RemotePage::next_link`] of this chat.
    pub async fn messages(
        &self,
        chat_id: &str,
        older_link: Option<&str>,
        page_size: usize,
    ) -> Result<RemotePage> {
        let listing = ChatListing::new(self.session);
        let page = match older_link {
            None => listing.messages(chat_id, page_size).await?,
            Some(link) => listing.messages_at(chat_id, link).await?,
        };
        Ok(RemotePage {
            items: page
                .messages
                .iter()
                .filter_map(|message| graph_message(chat_id, message))
                .collect(),
            next_link: page.older_link,
            older_unfollowed: page.older_unfollowed,
            oldest_at: page
                .covered_from_ms
                .and_then(DateTime::from_timestamp_millis),
        })
    }

    pub async fn message(&self, chat_id: &str, message_id: &str) -> Result<Message> {
        let native = ChatListing::new(self.session)
            .message(chat_id, message_id)
            .await?;
        graph_message(chat_id, &native).ok_or(Error::Unsupported(
            "a chat service message without a Graph shape",
        ))
    }

    async fn roster(
        cache: &NativeCache,
        listing: &ChatListing<impl MessageTransport>,
        chat_id: String,
        version: String,
    ) -> Vec<NativeMember> {
        let chat_id = chat_id.as_str();
        if chat_id.is_empty() {
            return Vec::new();
        }
        if let Some(pair) = one_on_one_ids(chat_id) {
            return pair
                .into_iter()
                .map(|user_id| NativeMember {
                    user_id,
                    owner: false,
                    guest: false,
                    name: None,
                })
                .collect();
        }
        if let Some((known, members)) = cache.0.rosters.lock().unwrap().get(chat_id)
            && *known == version
        {
            return members.clone();
        }
        match Self::fetched_roster(cache, listing, chat_id, &version).await {
            Some(members) => members,
            None => cache
                .0
                .rosters
                .lock()
                .unwrap()
                .get_mut(chat_id)
                .map(|(known, members)| {
                    // Keep the fallback, but retry even if a text message
                    // replaces the membership event before the next sync.
                    // A serialized roster key is never empty.
                    if !known.is_empty() && *known != version {
                        known.clear();
                        cache.0.dirty.store(true, Ordering::Relaxed);
                    }
                    members.clone()
                })
                .unwrap_or_default(),
        }
    }

    /// Asks again when I removed someone meanwhile: that answer would bring them back.
    async fn fetched_roster(
        cache: &NativeCache,
        listing: &ChatListing<impl MessageTransport>,
        chat_id: &str,
        version: &str,
    ) -> Option<Vec<NativeMember>> {
        loop {
            let asked = cache.0.removals.ask();
            let thread = listing.thread(chat_id).await.ok()?;
            let mut rosters = cache.0.rosters.lock().unwrap();
            if cache.0.removals.changed_since(chat_id, asked) {
                continue;
            }
            cache.remember_tenants(&thread);
            let mut members = thread_members(&thread);
            members.extend(thread_bots(&thread));
            rosters.insert(chat_id.to_owned(), (version.to_owned(), members.clone()));
            cache.0.dirty.store(true, Ordering::Relaxed);
            return Some(members);
        }
    }

    /// One request for all of them, and none for people looked up before.
    pub async fn user_names(&self, user_ids: &[String]) -> HashMap<String, String> {
        self.learn_profiles(user_ids).await;
        user_ids
            .iter()
            .filter_map(|user_id| Some((user_id.clone(), self.cache.profile_name(user_id)?)))
            .filter(|(_, name)| !name.trim().is_empty())
            .collect()
    }

    async fn learn_profiles(&self, user_ids: &[String]) {
        let mut taken = Taken {
            cache: &self.cache,
            refetch: Some(self.cache.take_stale_profiles()),
        };
        let stale: Vec<String> = taken.refetch.as_ref().map_or_else(Vec::new, |refetch| {
            refetch
                .saved
                .keys()
                .chain(&refetch.retries)
                .cloned()
                .collect()
        });
        let unknown = self.cache.profiles_to_learn(user_ids, &stale);
        if unknown.is_empty() {
            return;
        }
        let lookup = UserProfiles::new(self.session);
        let Ok(mut profiles) = lookup.fetch(&unknown).await else {
            return;
        };
        let missing: Vec<String> = unknown
            .iter()
            .filter(|user_id| !profiles.iter().any(|profile| &profile.user_id == *user_id))
            .cloned()
            .collect();
        let mut federated_failed = false;
        if !missing.is_empty() {
            match lookup.fetch_federated(&missing).await {
                Ok(federated) => {
                    let mut external = self.cache.0.external.lock().unwrap();
                    for profile in &federated {
                        external.insert(profile.user_id.clone(), profile.tenant_name.clone());
                    }
                    profiles.extend(federated);
                }
                Err(_) => federated_failed = true,
            }
        }
        let refetch = taken.finish();
        let mut known = self.cache.0.profiles.lock().unwrap();
        if federated_failed {
            // Treat them as unknown for now (hides bots, stops re-asking every lookup), ask again after the next sync.
            for user_id in &missing {
                known.entry(user_id.clone()).or_insert(None);
            }
            self.cache.retry_failed(missing, &refetch.saved);
        } else {
            mark_unfound(&mut known, unknown, &refetch.saved);
        }
        for profile in profiles {
            known.insert(profile.user_id.clone(), Some(profile));
        }
        self.cache.0.dirty.store(true, Ordering::Relaxed);
    }

    /// `drop_unknown` leaves out ids the directory does not know, which in a 1:1 is a bot.
    fn named(&self, members: Vec<NativeMember>, drop_unknown: bool) -> Vec<Value> {
        let known = self.cache.0.profiles.lock().unwrap();
        members
            .into_iter()
            .filter(|member| !drop_unknown || !matches!(known.get(&member.user_id), Some(None)))
            .map(|mut member| {
                let profile = known.get(&member.user_id).cloned().flatten();
                if member.name.is_none() {
                    member.name = profile
                        .as_ref()
                        .and_then(|profile| profile.display_name.clone());
                }
                graph_member(
                    &member,
                    profile
                        .as_ref()
                        .and_then(|profile| profile.email.as_deref()),
                )
            })
            .collect()
    }
}

/// Editor focus is speculative. Reuse known names but keep any new profiles
/// in the channel picker only. A failed federation lookup must not record a
/// negative result that outlives the picker's retry interval.
async fn channel_profiles<T: chatsvc::pins::CsaTransport>(
    cache: &NativeCache,
    lookup: &UserProfiles<T>,
    members: Vec<NativeMember>,
) -> Vec<Member> {
    let mut profiles = HashMap::new();
    let mut missing = Vec::new();
    for member in &members {
        if let Some(profile) = cache.known_profile(&member.user_id)
            && profile.display_name.is_some()
        {
            profiles.insert(member.user_id.clone(), profile);
        } else {
            missing.push(member.user_id.clone());
        }
    }
    if let Ok(found) = lookup.fetch(&missing).await {
        for profile in found {
            profiles.insert(profile.user_id.clone(), profile);
        }
        missing.retain(|id| !profiles.contains_key(id));
    }
    if let Ok(external) = lookup.fetch_federated(&missing).await {
        for profile in external {
            profiles.insert(profile.user_id.clone(), profile);
        }
    }
    members
        .into_iter()
        .filter_map(|mut member| {
            let profile = profiles.get(&member.user_id);
            member.name = profile.and_then(|p| p.display_name.clone());
            serde_json::from_value(graph_member(
                &member,
                profile.and_then(|p| p.email.as_deref()),
            ))
            .ok()
        })
        .collect()
}

impl NativeCache {
    /// The session's cache: shared by its clones, its own for every tenant.
    pub fn of(session: &Session) -> NativeCache {
        NativeCache(session.extension())
    }

    /// Whether the kept roster of the chat is from before a change that could not be read yet.
    pub fn roster_is_outdated(&self, chat_id: &str) -> bool {
        self.0
            .rosters
            .lock()
            .unwrap()
            .get(chat_id)
            .is_some_and(|(version, _)| version.is_empty())
    }

    /// After I removed someone, before the chat service lists the new roster. Saved at once, so a
    /// restart does not bring them back.
    pub fn forget_roster_member(&self, store: &Store, chat_id: &str, user_id: &str) {
        self.load(store);
        self.0.removals.note(chat_id);
        if let Some((_, members)) = self.0.rosters.lock().unwrap().get_mut(chat_id) {
            members.retain(|member| !member.user_id.eq_ignore_ascii_case(user_id));
            self.0.dirty.store(true, Ordering::Relaxed);
        }
        self.save(store);
    }

    #[cfg(test)]
    fn set_roster(&self, chat_id: &str, user_ids: &[&str]) {
        let member = |user_id: &&str| NativeMember {
            user_id: (*user_id).into(),
            owner: false,
            guest: false,
            name: None,
        };
        self.0.rosters.lock().unwrap().insert(
            chat_id.into(),
            ("7".into(), user_ids.iter().map(member).collect()),
        );
    }

    /// Who is on the chat's roster as last read from the chat service; empty for a 1:1. Bots stay
    /// out of presence, read receipts and calls.
    pub fn roster_user_ids(&self, chat_id: &str) -> Vec<String> {
        self.0
            .rosters
            .lock()
            .unwrap()
            .get(chat_id)
            .map(|(_, members)| {
                members
                    .iter()
                    .filter(|member| !member.is_bot())
                    .map(|member| member.user_id.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Directory people for profiles found outside the own organization, remembered as external.
    pub fn remember_external(&self, profiles: Vec<UserProfile>) -> Vec<graph::User> {
        let mut external = self.0.external.lock().unwrap();
        let mut known = self.0.profiles.lock().unwrap();
        profiles
            .into_iter()
            .map(|profile| {
                external.insert(profile.user_id.clone(), profile.tenant_name.clone());
                let user = graph::User {
                    id: profile.user_id.clone(),
                    display_name: profile.display_name.clone(),
                    mail: profile.email.clone(),
                    user_principal_name: profile.user_principal_name.clone(),
                    job_title: profile.job_title.clone(),
                    department: profile.department.clone(),
                };
                known.insert(profile.user_id.clone(), Some(profile));
                self.0.dirty.store(true, Ordering::Relaxed);
                user
            })
            .collect()
    }

    /// Fills the roster and profile caches from the store, once per session; unreadable data is
    /// ignored.
    pub fn load(&self, store: &Store) {
        self.0.loaded.get_or_init(|| self.read(store));
    }

    fn read(&self, store: &Store) {
        fn saved<V: serde::de::DeserializeOwned>(store: &Store, key: &str) -> Option<V> {
            let json = store.meta(key).ok().flatten()?;
            serde_json::from_str(&json).ok()
        }
        if let Some(rosters) = saved(store, META_ROSTERS) {
            merge_missing(&mut self.0.rosters.lock().unwrap(), rosters);
        }
        if let Some(profiles) = saved::<HashMap<String, Option<UserProfile>>>(store, META_PROFILES)
        {
            let mut known = self.0.profiles.lock().unwrap();
            let added: Vec<String> = profiles
                .keys()
                .filter(|id| !known.contains_key(*id))
                .cloned()
                .collect();
            merge_missing(&mut known, profiles);
            self.0.stale_profiles.lock().unwrap().extend(added);
        }
    }

    /// Asks the next profile lookup to refetch saved profiles and retry failed ones.
    pub fn refresh_saved_profiles(&self) {
        self.0.profiles_refresh.store(true, Ordering::Relaxed);
    }

    fn take_stale_profiles(&self) -> Refetch {
        if !self.0.profiles_refresh.swap(false, Ordering::Relaxed) {
            return Refetch::default();
        }
        let saved: Vec<String> = self.0.stale_profiles.lock().unwrap().drain().collect();
        let known = self.0.profiles.lock().unwrap();
        Refetch {
            saved: saved
                .into_iter()
                .map(|id| {
                    let was = known.get(&id).cloned().flatten();
                    (id, was)
                })
                .collect(),
            retries: self.0.retries.lock().unwrap().drain().collect(),
        }
    }

    /// Ids to look up: new ones and `stale` ones.
    fn profiles_to_learn(&self, user_ids: &[String], stale: &[String]) -> Vec<String> {
        let known = self.0.profiles.lock().unwrap();
        let mut unknown: Vec<String> = user_ids
            .iter()
            .filter(|user_id| !known.contains_key(*user_id))
            .chain(stale)
            .cloned()
            .collect();
        unknown.sort();
        unknown.dedup();
        unknown
    }

    /// After a failed request: saved profiles are stale again, retries wait for the next sync.
    fn give_back(&self, refetch: Refetch) {
        self.0
            .stale_profiles
            .lock()
            .unwrap()
            .extend(refetch.saved.into_keys());
        self.retry_later(refetch.retries);
    }

    /// After a failed outsider lookup all of them are retried; saved ones are also stale again.
    fn retry_failed(&self, missing: Vec<String>, saved: &HashMap<String, Option<UserProfile>>) {
        self.0
            .stale_profiles
            .lock()
            .unwrap()
            .extend(missing.iter().filter(|id| saved.contains_key(*id)).cloned());
        self.retry_later(missing);
    }

    fn retry_later(&self, user_ids: Vec<String>) {
        self.0.retries.lock().unwrap().extend(user_ids);
    }

    /// Writes the roster and profile caches to the store if they changed since the last save.
    pub fn save(&self, store: &Store) {
        if !self.0.dirty.swap(false, Ordering::Relaxed) {
            return;
        }
        let rosters = serde_json::to_string(&*self.0.rosters.lock().unwrap());
        let profiles = serde_json::to_string(&*self.0.profiles.lock().unwrap());
        for (key, json) in [(META_ROSTERS, rosters), (META_PROFILES, profiles)] {
            let saved = json.map_err(|error| error.to_string()).and_then(|json| {
                store
                    .set_meta(key, &json)
                    .map_err(|error| error.to_string())
            });
            if let Err(error) = saved {
                log::warn!("cannot save {key}: {error}");
                self.0.dirty.store(true, Ordering::Relaxed);
            }
        }
    }

    fn remember_tenants(&self, thread: &Value) {
        let mut tenants = self.0.tenants.lock().unwrap();
        for member in thread["members"].as_array().into_iter().flatten() {
            if let (Some(user_id), Some(tenant)) = (
                member["id"]
                    .as_str()
                    .and_then(|id| id.strip_prefix(ORGID_PREFIX)),
                member["tenantId"]
                    .as_str()
                    .filter(|tenant| !tenant.is_empty()),
            ) {
                tenants.insert(user_id.to_owned(), tenant.to_owned());
            }
        }
    }

    /// People of other organizations the lookups met, with their organization's name when known.
    /// A chat member whose tenant is not `home_tenant` counts too.
    pub fn external_people(&self, home_tenant: Option<&str>) -> Vec<(String, Option<String>)> {
        let mut people: HashMap<String, Option<String>> = self.0.external.lock().unwrap().clone();
        if let Some(home_tenant) = home_tenant {
            for (user_id, tenant) in self.0.tenants.lock().unwrap().iter() {
                if tenant != home_tenant {
                    people.entry(user_id.clone()).or_default();
                }
            }
        }
        people.into_iter().collect()
    }

    /// Whether a lookup found this person in another organization.
    pub fn met_outside(&self, user_id: &str) -> bool {
        self.0.external.lock().unwrap().contains_key(user_id)
    }

    /// The people whose sign-in name says that they are guests of the organization.
    pub fn guests(&self) -> Vec<String> {
        let profiles = self.0.profiles.lock().unwrap();
        profiles
            .iter()
            .filter(|(_, profile)| profile.as_ref().is_some_and(is_guest))
            .map(|(user_id, _)| user_id.clone())
            .collect()
    }

    /// What the directory lookups learned about a user, for callers outside the chat path.
    pub fn known_profile(&self, user_id: &str) -> Option<UserProfile> {
        self.0
            .profiles
            .lock()
            .unwrap()
            .get(user_id)
            .cloned()
            .flatten()
    }

    fn profile_name(&self, user_id: &str) -> Option<String> {
        self.known_profile(user_id)
            .and_then(|profile| profile.display_name)
    }

    fn profile_email(&self, user_id: &str) -> Option<String> {
        self.known_profile(user_id)
            .and_then(|profile| profile.email)
    }
}

/// Entra gives a guest account a sign-in name such as `ada_example.com#EXT#@contoso.onmicrosoft.com`.
fn is_guest(profile: &UserProfile) -> bool {
    profile
        .user_principal_name
        .as_deref()
        .is_some_and(|name| name.to_ascii_uppercase().contains("#EXT#"))
}

/// What a lookup refetches after a sync.
#[derive(Debug, Default)]
struct Refetch {
    /// Saved profiles as they were when taken; one the lookup no longer finds becomes unknown.
    saved: HashMap<String, Option<UserProfile>>,
    /// Failed lookups; finding nobody keeps a profile found meanwhile.
    retries: Vec<String>,
}

/// Refetch work a lookup took; dropping it unfinished, as when its task ends, gives it back.
struct Taken<'a> {
    cache: &'a NativeCache,
    refetch: Option<Refetch>,
}

impl Taken<'_> {
    fn finish(&mut self) -> Refetch {
        self.refetch.take().unwrap_or_default()
    }
}

impl Drop for Taken<'_> {
    fn drop(&mut self) {
        if let Some(refetch) = self.refetch.take() {
            self.cache.give_back(refetch);
        }
    }
}

/// Ids the lookup did not find become unknown; only an unchanged saved one loses its profile.
fn mark_unfound(
    known: &mut HashMap<String, Option<UserProfile>>,
    unfound: Vec<String>,
    saved: &HashMap<String, Option<UserProfile>>,
) {
    for user_id in unfound {
        if saved
            .get(&user_id)
            .is_some_and(|was| known.get(&user_id) == Some(was))
        {
            known.insert(user_id, None);
        } else {
            known.entry(user_id).or_insert(None);
        }
    }
}

fn merge_missing<V>(known: &mut HashMap<String, V>, saved: HashMap<String, V>) {
    for (key, value) in saved {
        known.entry(key).or_insert(value);
    }
}

pub fn user_has_address(
    mail: Option<&str>,
    user_principal_name: Option<&str>,
    query: &str,
) -> bool {
    let query = query.trim();
    [mail, user_principal_name]
        .into_iter()
        .flatten()
        .any(|address| address.eq_ignore_ascii_case(query))
}

pub fn is_email_address(query: &str) -> bool {
    let query = query.trim();
    query.split_once('@').is_some_and(|(local, domain)| {
        !local.is_empty() && domain.contains('.') && !query.contains(char::is_whitespace)
    })
}

#[cfg(test)]
mod tests {
    #[tokio::test]
    async fn channel_profile_retry_recovers_federated_members_without_persisting_profiles() {
        use serde_json::json;
        use session::{ApiResponse, Request};
        struct Profiles(std::cell::Cell<bool>);
        impl chatsvc::pins::CsaTransport for Profiles {
            async fn send(&self, request: Request) -> chatsvc::Result<ApiResponse> {
                let body = if request.url.contains("fetchFederated") {
                    if !self.0.replace(true) {
                        return Err(chatsvc::Error::UnexpectedAnswer("offline".into()));
                    }
                    json!([{"objectId":"picker-guest", "displayName":"Guest"}])
                } else {
                    json!([{"objectId":"picker-local", "displayName":"Local"}])
                };
                Ok(ApiResponse {
                    status: 200,
                    body,
                    retry_after: None,
                })
            }
        }
        let lookup = super::UserProfiles::with_transport(Profiles(false.into()), "emea");
        let roster = || {
            super::super::chat::roster_members(&[
                json!({"id":"8:orgid:picker-local"}),
                json!({"id":"8:orgid:picker-guest"}),
            ])
        };
        let cache = super::NativeCache(std::sync::Arc::default());
        let first = super::channel_profiles(&cache, &lookup, roster()).await;
        assert_eq!(first[0].display_name.as_deref(), Some("Local"));
        assert!(first[1].display_name.is_none());
        let retry = super::channel_profiles(&cache, &lookup, roster()).await;
        assert_eq!(retry[1].display_name.as_deref(), Some("Guest"));
        let known = cache.0.profiles.lock().unwrap();
        assert!(!known.contains_key("picker-local") && !known.contains_key("picker-guest"));
    }

    #[test]
    fn only_membership_events_break_a_matching_roster_version() {
        use serde_json::json;

        let key = |kind: &str, id, version| {
            super::roster_key(&json!({
                "threadProperties": {"rosterVersion": version},
                "lastMessage": {"messageType": kind, "id": id}
            }))
        };
        let ordinary = key("Text", 1, 7);
        assert_eq!(ordinary, "7");
        assert_eq!(key("RichText/Html", 2, 7), ordinary);
        assert_eq!(key("ThreadActivity/TopicUpdate", 3, 7), ordinary);
        for kind in [
            "ThreadActivity/AddMember",
            "ThreadActivity/MemberJoined",
            "ThreadActivity/DeleteMember",
            "ThreadActivity/MemberLeft",
        ] {
            assert_ne!(key(kind, 1, 7), ordinary);
            assert_ne!(key(kind, 1, 7), key(kind, 2, 7));
            assert_ne!(key(kind, 1, 7), key(kind, 1, 8));
        }
    }

    #[tokio::test]
    async fn a_removal_refreshes_an_unversioned_roster_and_retries_after_failure() {
        use super::{ChatListing, MessageTransport, NativeChats, roster_key};
        use serde_json::json;
        use std::cell::Cell;

        struct Thread(Cell<usize>);
        impl MessageTransport for &Thread {
            async fn send(&self, _: session::Request) -> chatsvc::Result<session::ApiResponse> {
                let attempt = self.0.get() + 1;
                self.0.set(attempt);
                let count = if attempt == 1 { 7 } else { 5 };
                let members: Vec<_> = (0..count)
                    .map(|i| json!({"id": format!("8:orgid:member-{i}")}))
                    .collect();
                Ok(session::ApiResponse {
                    status: if attempt == 2 { 503 } else { 200 },
                    body: json!({"members": members}),
                    retry_after: None,
                })
            }
        }

        let thread = Thread(Cell::new(0));
        let listing = ChatListing::with_transport(&thread, "emea");
        let id = "19:roster-removal@thread.v2";
        let before = json!({"lastMessage": {"id": "11", "messagetype": "Text"}});
        let removed =
            json!({"lastMessage": {"id": "12", "messagetype": "ThreadActivity/DeleteMember"}});
        let after = json!({"lastMessage": {"id": "13", "messagetype": "Text"}});
        let cache = super::NativeCache(std::sync::Arc::default());
        let read = |chat| NativeChats::roster(&cache, &listing, id.to_owned(), roster_key(chat));
        assert_eq!(read(&before).await.len(), 7);
        assert_eq!(read(&removed).await.len(), 7);
        assert_eq!(read(&after).await.len(), 5);
        assert_eq!(read(&after).await.len(), 5);
        assert_eq!(thread.0.get(), 3);
        let joined =
            json!({"lastMessage": {"id": "14", "messagetype": "ThreadActivity/MemberJoined"}});
        assert_eq!(read(&joined).await.len(), 5);
        assert_eq!(read(&joined).await.len(), 5);
        assert_eq!(thread.0.get(), 4);
    }

    /// The chat and user I remove while the request runs, then the members it answers with.
    type Request<'a> = (Option<(&'a str, &'a str)>, Option<&'a [&'a str]>);

    struct RemovedMeanwhile<'a> {
        cache: super::NativeCache,
        store: &'a store::Store,
        requests: std::cell::Cell<&'a [Request<'a>]>,
    }

    impl super::MessageTransport for &RemovedMeanwhile<'_> {
        async fn send(&self, _: session::Request) -> chatsvc::Result<session::ApiResponse> {
            let (request, later) = self.requests.get().split_first().expect("one more request");
            self.requests.set(later);
            let (removal, answer) = *request;
            if let Some((chat, user)) = removal {
                self.cache.forget_roster_member(self.store, chat, user);
            }
            let ids = answer.unwrap_or_default().iter();
            let members: Vec<_> = ids
                .map(|id| serde_json::json!({"id": format!("8:orgid:{id}")}))
                .collect();
            Ok(session::ApiResponse {
                status: if answer.is_some() { 200 } else { 503 },
                body: serde_json::json!({"members": members}),
                retry_after: None,
            })
        }
    }

    #[test]
    fn a_roster_asked_for_before_a_removal_does_not_bring_the_member_back() {
        use futures_util::FutureExt;
        const CHAT: &str = "19:late-roster-test@thread.v2";
        const OTHER: &str = "19:late-roster-other@thread.v2";
        let all: &[&str] = &["ada", "bob", "cy"];
        let cases: [(&str, &[Request], &[&str]); 6] = [
            (
                "one removal",
                &[
                    (Some((CHAT, "ada")), Some(all)),
                    (None, Some(&["bob", "cy"])),
                ],
                &["bob", "cy"],
            ),
            (
                "one removal during each of two requests",
                &[
                    (Some((CHAT, "ada")), Some(all)),
                    (Some((CHAT, "bob")), Some(&["bob", "cy"])),
                    (None, Some(&["cy"])),
                ],
                &["cy"],
            ),
            (
                "removed and added back",
                &[(Some((CHAT, "ada")), Some(all)), (None, Some(all))],
                all,
            ),
            (
                "the second request fails",
                &[(Some((CHAT, "ada")), Some(all)), (None, None)],
                &["bob", "cy"],
            ),
            (
                "the first request fails",
                &[(Some((CHAT, "ada")), None)],
                &["bob", "cy"],
            ),
            (
                "a removal in another chat",
                &[(Some((OTHER, "ada")), Some(all))],
                all,
            ),
        ];
        let known = cases.map(|case| (true, case));
        // Before any roster is kept, a removal while the first one is asked for counts too.
        let first_ever = cases[..3].iter().map(|case| (false, *case));
        for (known, (case, requests, expected)) in known.into_iter().chain(first_ever) {
            let store = store::Store::open_in_memory().unwrap();
            let cache = super::NativeCache(std::sync::Arc::default());
            if known {
                cache.set_roster(CHAT, all);
            }
            let transport = RemovedMeanwhile {
                cache: cache.clone(),
                store: &store,
                requests: requests.into(),
            };
            let listing = super::ChatListing::with_transport(&transport, "emea");
            let read =
                super::NativeChats::roster(&cache, &listing, CHAT.to_owned(), "8".to_owned());
            let ids = |members: Vec<super::NativeMember>| -> Vec<String> {
                members.into_iter().map(|member| member.user_id).collect()
            };
            assert_eq!(ids(read.now_or_never().unwrap()), expected, "{case}");
            assert!(transport.requests.get().is_empty(), "{case}");
            let failed = requests.last().unwrap().1.is_none();
            assert_eq!(cache.roster_is_outdated(CHAT), failed, "{case}");
            cache.save(&store);
            let restarted = super::NativeCache(std::sync::Arc::default());
            restarted.load(&store);
            let restarted = restarted.roster_user_ids(CHAT);
            assert_eq!(restarted, expected, "{case}, after a restart");
        }
    }

    #[test]
    fn a_chat_member_of_another_tenant_is_external() {
        let cache = super::NativeCache(std::sync::Arc::default());
        cache.remember_tenants(&serde_json::json!({"members": [
            {"id": "8:orgid:tenant-test-home", "tenantId": "home"},
            {"id": "8:orgid:tenant-test-guest", "tenantId": "other"},
        ]}));
        let people = cache.external_people(Some("home"));
        assert!(
            people
                .iter()
                .any(|(user_id, _)| user_id == "tenant-test-guest")
        );
        assert!(
            !people
                .iter()
                .any(|(user_id, _)| user_id == "tenant-test-home")
        );
    }

    #[test]
    fn an_outsider_met_in_a_guest_org_stays_internal_to_the_home_org() {
        let (home, guest) = (
            super::NativeCache(std::sync::Arc::default()),
            super::NativeCache(std::sync::Arc::default()),
        );
        guest.remember_external(vec![chatsvc::UserProfile {
            user_id: "scope-test-colleague".into(),
            display_name: None,
            email: None,
            user_principal_name: None,
            job_title: None,
            location: None,
            department: None,
            tenant_name: Some("Home Corp".into()),
        }]);
        let met = |people: Vec<(String, Option<String>)>| {
            people
                .iter()
                .any(|(user_id, _)| user_id == "scope-test-colleague")
        };
        assert!(guest.met_outside("scope-test-colleague"));
        assert!(!home.met_outside("scope-test-colleague"));
        assert!(met(guest.external_people(Some("guest-org"))));
        assert!(!met(home.external_people(Some("home"))));
        let colleague = ["scope-test-colleague".to_owned()];
        assert_eq!(
            home.profiles_to_learn(&colleague, &[]),
            colleague,
            "the home org classifies a person the guest org's search found"
        );
        assert!(guest.profiles_to_learn(&colleague, &[]).is_empty());
    }

    #[test]
    fn a_lookup_that_finds_nobody_keeps_a_profile_found_meanwhile() {
        let profile = chatsvc::UserProfile {
            user_id: "ann".into(),
            display_name: Some("Ann".into()),
            email: None,
            user_principal_name: None,
            job_title: None,
            location: None,
            department: None,
            tenant_name: None,
        };
        let newer = chatsvc::UserProfile {
            display_name: Some("Ann B".into()),
            ..profile.clone()
        };
        let mut known = std::collections::HashMap::from([
            ("ann".to_owned(), Some(profile.clone())),
            ("gone".to_owned(), Some(profile.clone())),
            ("renamed".to_owned(), Some(newer)),
        ]);
        let saved = std::collections::HashMap::from([
            ("gone".to_owned(), Some(profile.clone())),
            ("renamed".to_owned(), Some(profile)),
        ]);
        let unfound = ["ann", "gone", "renamed", "new"]
            .map(str::to_owned)
            .to_vec();
        super::mark_unfound(&mut known, unfound, &saved);
        assert!(known["ann"].is_some());
        assert!(known["gone"].is_none());
        assert!(
            known["renamed"].is_some(),
            "a profile written during the lookup is newer than the saved one"
        );
        assert!(known["new"].is_none());
    }

    #[test]
    fn only_a_full_email_address_asks_for_people_of_other_organizations() {
        assert!(super::is_email_address(" ann@example.com "));
        assert!(!super::is_email_address("ann@example"));
        assert!(!super::is_email_address("ann example@x.com"));
        assert!(!super::is_email_address("@example.com"));
    }

    #[test]
    fn an_address_matches_mail_or_the_principal_name() {
        assert!(super::user_has_address(
            None,
            Some("Ada@Other.Example"),
            "ada@other.example"
        ));
        assert!(!super::user_has_address(
            Some("other@example.com"),
            Some("ada@other.example"),
            "missing@example.com"
        ));
    }

    #[test]
    fn one_org_cannot_take_another_orgs_failed_lookup_retry() {
        let (a, b) = (
            super::NativeCache(std::sync::Arc::default()),
            super::NativeCache(std::sync::Arc::default()),
        );
        let guest = "retry-test-guest".to_owned();
        a.retry_later(vec![guest.clone()]);
        b.refresh_saved_profiles();
        assert!(!b.take_stale_profiles().retries.contains(&guest));
        assert!(
            a.take_stale_profiles().retries.is_empty(),
            "the retry waits for its own org's sync"
        );
        a.refresh_saved_profiles();
        let for_a = a.take_stale_profiles();
        assert_eq!(for_a.retries, vec![guest.clone()]);
        assert!(
            !for_a.saved.contains_key(&guest),
            "finding nobody must not wipe a retry's profile"
        );
    }

    #[test]
    fn a_failed_request_gives_back_saved_profiles_and_retries() {
        let cache = super::NativeCache(std::sync::Arc::default());
        let (saved, retry) = (
            "give-back-test-saved".to_owned(),
            "give-back-test-retry".to_owned(),
        );
        cache.give_back(super::Refetch {
            saved: std::collections::HashMap::from([(saved.clone(), None)]),
            retries: vec![retry.clone()],
        });
        cache.refresh_saved_profiles();
        let back = cache.take_stale_profiles();
        assert!(back.saved.contains_key(&saved));
        assert_eq!(back.retries, vec![retry]);
    }

    #[test]
    fn a_failed_outsider_lookup_refetches_saved_ids_and_retries_them_all() {
        let cache = super::NativeCache(std::sync::Arc::default());
        let (saved, own) = (
            "outsider-fail-test-saved".to_owned(),
            "outsider-fail-test-own".to_owned(),
        );
        cache.retry_failed(
            vec![saved.clone(), own.clone()],
            &std::collections::HashMap::from([(saved.clone(), None)]),
        );
        cache.refresh_saved_profiles();
        let back = cache.take_stale_profiles();
        assert!(back.saved.contains_key(&saved) && !back.saved.contains_key(&own));
        let mut retries = back.retries;
        retries.sort();
        assert_eq!(retries, vec![own, saved]);
    }

    #[test]
    fn a_lookup_dropped_before_it_finishes_gives_its_refetch_back() {
        let cache = super::NativeCache(std::sync::Arc::default());
        let (saved, retry) = (
            "dropped-lookup-test-saved".to_owned(),
            "dropped-lookup-test-retry".to_owned(),
        );
        let refetch = || super::Refetch {
            saved: std::collections::HashMap::from([(saved.clone(), None)]),
            retries: vec![retry.clone()],
        };
        drop(super::Taken {
            cache: &cache,
            refetch: Some(refetch()),
        });
        cache.refresh_saved_profiles();
        let back = cache.take_stale_profiles();
        assert!(back.saved.contains_key(&saved));
        assert_eq!(back.retries, vec![retry.clone()]);
        let mut finished = super::Taken {
            cache: &cache,
            refetch: Some(refetch()),
        };
        finished.finish();
        drop(finished);
        cache.refresh_saved_profiles();
        let after = cache.take_stale_profiles();
        assert!(!after.saved.contains_key(&saved) && after.retries.is_empty());
    }

    #[test]
    fn someone_i_removed_is_off_the_roster_at_once() {
        const CHAT: &str = "19:removal-test@thread.v2";
        let cache = super::NativeCache(std::sync::Arc::default());
        cache.set_roster(CHAT, &["ada", "bob"]);
        let store = store::Store::open_in_memory().unwrap();
        cache.forget_roster_member(&store, CHAT, "ADA");
        cache.forget_roster_member(&store, "19:never-listed@thread.v2", "ada");
        assert_eq!(cache.roster_user_ids(CHAT), ["bob"]);
        let restarted = super::NativeCache(std::sync::Arc::default());
        restarted.load(&store);
        assert_eq!(restarted.roster_user_ids(CHAT), ["bob"], "after a restart");
    }

    #[test]
    fn saved_rosters_and_profiles_come_back_and_garbage_is_ignored() {
        let store = store::Store::open_in_memory().unwrap();
        let cache = super::NativeCache(std::sync::Arc::default());
        cache.0.rosters.lock().unwrap().insert(
            "19:cache-test@thread.v2".into(),
            (
                "7".into(),
                vec![super::NativeMember {
                    user_id: "cache-test-user".into(),
                    owner: true,
                    guest: false,
                    name: Some("Ada".into()),
                }],
            ),
        );
        cache
            .0
            .profiles
            .lock()
            .unwrap()
            .insert("cache-test-bot".into(), None);
        cache
            .0
            .dirty
            .store(true, std::sync::atomic::Ordering::Relaxed);
        cache.save(&store);
        cache
            .0
            .rosters
            .lock()
            .unwrap()
            .remove("19:cache-test@thread.v2");
        cache.0.profiles.lock().unwrap().remove("cache-test-bot");
        cache.read(&store);
        cache.refresh_saved_profiles();
        assert!(
            cache
                .take_stale_profiles()
                .saved
                .contains_key("cache-test-bot")
        );
        assert!(cache.take_stale_profiles().saved.is_empty());
        let rosters = cache.0.rosters.lock().unwrap();
        let (version, members) = &rosters["19:cache-test@thread.v2"];
        assert_eq!(
            (version.as_str(), members[0].user_id.as_str()),
            ("7", "cache-test-user")
        );
        assert_eq!(cache.0.profiles.lock().unwrap()["cache-test-bot"], None);
        drop(rosters);
        assert_eq!(
            cache.roster_user_ids("19:cache-test@thread.v2"),
            ["cache-test-user"]
        );
        assert!(
            cache
                .roster_user_ids("19:never-listed@thread.v2")
                .is_empty()
        );
        cache
            .0
            .rosters
            .lock()
            .unwrap()
            .get_mut("19:cache-test@thread.v2")
            .unwrap()
            .0 = "8".into();
        cache.read(&store);
        assert_eq!(
            cache.0.rosters.lock().unwrap()["19:cache-test@thread.v2"].0,
            "8"
        );
        store.set_meta(super::META_ROSTERS, "not json").unwrap();
        cache
            .0
            .rosters
            .lock()
            .unwrap()
            .remove("19:cache-test@thread.v2");
        cache.read(&store);
        assert!(
            !cache
                .0
                .rosters
                .lock()
                .unwrap()
                .contains_key("19:cache-test@thread.v2")
        );
    }
}
