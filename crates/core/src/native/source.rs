use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LazyLock, Mutex, Once};

use chatsvc::{ChatListing, UserProfile, UserProfiles, messages::MessageTransport};
use chrono::{DateTime, Utc};
use futures_util::{StreamExt, stream};
use graph::{Chat, Member, Message};
use serde_json::Value;
use session::Session;
use store::Store;

use super::chat::{
    NativeMember, ORGID_PREFIX, aggregator_members, chat_type, graph_chat,
    graph_chat_from_aggregator, graph_member, is_team_thread, one_on_one_ids, thread_bots,
    thread_members,
};
use super::message::graph_message;
use crate::error::{Error, Result};
use crate::member_changes::MemberChanges;
use crate::remote::{ChatsPage, RemotePage};

const THREADS_IN_FLIGHT: usize = 6;

/// Profiles looked up so far; `None` when the directory does not know the id, such as a bot.
static PROFILES: LazyLock<Mutex<HashMap<String, Option<UserProfile>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// Outsiders' organization names by user id.
type Outsiders = HashMap<String, Option<String>>;
/// Outsiders by the guest tenant (`None` is home) whose lookup met them; another org may know them.
static EXTERNAL: LazyLock<Mutex<HashMap<Option<String>, Outsiders>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// Ids each org's lookups classified this run, by guest tenant (`None` is home).
static CLASSIFIED: LazyLock<Mutex<HashMap<Option<String>, HashSet<String>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
static TENANTS: LazyLock<Mutex<HashMap<String, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// Thread members by chat, keyed by the roster version and any latest membership activity.
static ROSTERS: LazyLock<Mutex<HashMap<String, (String, Vec<NativeMember>)>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// My removals, which a roster asked for before them does not know.
static REMOVALS: LazyLock<MemberChanges> = LazyLock::new(MemberChanges::default);
/// Profiles that came from the store and were not fetched in this run.
static STALE_PROFILES: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));
/// Failed lookups to retry, by guest tenant (`None` is home), so another org cannot take them.
static RETRIES: LazyLock<Mutex<HashMap<Option<String>, HashSet<String>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));
/// Orgs whose sync ended: their next lookup refetches `STALE_PROFILES` and its `RETRIES`.
static REFRESH_DUE: LazyLock<Mutex<HashSet<Option<String>>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));
/// Set when `ROSTERS` or `PROFILES` changed since the last save.
static CACHES_DIRTY: AtomicBool = AtomicBool::new(false);
/// The store is read once per process; later syncs keep the caches in memory.
static CACHES_LOADED: Once = Once::new();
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

/// Chats, members and messages read from the Teams chat service instead of Graph.
pub struct NativeChats<'a> {
    session: &'a Session,
}

impl<'a> NativeChats<'a> {
    pub fn new(session: &'a Session) -> Self {
        NativeChats { session }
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
            .map(|(chat_id, version)| Self::roster(&listing, chat_id, version))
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
                member.name = profile_name(&member.user_id);
            }
        }
        let members = members
            .iter()
            .map(|member| graph_member(member, profile_email(&member.user_id).as_deref()))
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
                    name: None,
                })
                .collect();
        }
        if let Some((known, members)) = ROSTERS.lock().unwrap().get(chat_id)
            && *known == version
        {
            return members.clone();
        }
        match Self::fetched_roster(listing, chat_id, &version).await {
            Some(members) => members,
            None => ROSTERS
                .lock()
                .unwrap()
                .get_mut(chat_id)
                .map(|(known, members)| {
                    // Keep the fallback, but retry even if a text message
                    // replaces the membership event before the next sync.
                    // A serialized roster key is never empty.
                    if !known.is_empty() && *known != version {
                        known.clear();
                        CACHES_DIRTY.store(true, Ordering::Relaxed);
                    }
                    members.clone()
                })
                .unwrap_or_default(),
        }
    }

    /// Asks again when I removed someone meanwhile: that answer would bring them back.
    async fn fetched_roster(
        listing: &ChatListing<impl MessageTransport>,
        chat_id: &str,
        version: &str,
    ) -> Option<Vec<NativeMember>> {
        loop {
            let asked = REMOVALS.ask();
            let thread = listing.thread(chat_id).await.ok()?;
            let mut rosters = ROSTERS.lock().unwrap();
            if REMOVALS.changed_since(chat_id, asked) {
                continue;
            }
            remember_tenants(&thread);
            let mut members = thread_members(&thread);
            members.extend(thread_bots(&thread));
            rosters.insert(chat_id.to_owned(), (version.to_owned(), members.clone()));
            CACHES_DIRTY.store(true, Ordering::Relaxed);
            return Some(members);
        }
    }

    /// One request for all of them, and none for people looked up before.
    pub async fn user_names(&self, user_ids: &[String]) -> HashMap<String, String> {
        self.learn_profiles(user_ids).await;
        user_ids
            .iter()
            .filter_map(|user_id| Some((user_id.clone(), profile_name(user_id)?)))
            .filter(|(_, name)| !name.trim().is_empty())
            .collect()
    }

    async fn learn_profiles(&self, user_ids: &[String]) {
        let scope = self.session.tenant();
        let mut taken = Taken {
            scope,
            refetch: Some(take_stale_profiles(scope)),
        };
        let stale: Vec<String> = taken.refetch.as_ref().map_or_else(Vec::new, |refetch| {
            refetch
                .saved
                .keys()
                .chain(&refetch.retries)
                .cloned()
                .collect()
        });
        let unknown = profiles_to_learn(scope, user_ids, &stale);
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
                    let mut external = EXTERNAL.lock().unwrap();
                    let external = external
                        .entry(self.session.tenant().map(str::to_owned))
                        .or_default();
                    for profile in &federated {
                        external.insert(profile.user_id.clone(), profile.tenant_name.clone());
                    }
                    profiles.extend(federated);
                }
                Err(_) => federated_failed = true,
            }
        }
        let refetch = taken.finish();
        CLASSIFIED
            .lock()
            .unwrap()
            .entry(scope.map(str::to_owned))
            .or_default()
            .extend(unknown.iter().cloned());
        let mut known = PROFILES.lock().unwrap();
        if federated_failed {
            // Treat them as unknown for now (hides bots, stops re-asking every lookup), ask again after the next sync.
            for user_id in &missing {
                known.entry(user_id.clone()).or_insert(None);
            }
            retry_failed(scope, missing, &refetch.saved);
        } else {
            mark_unfound(&mut known, unknown, &refetch.saved);
        }
        for profile in profiles {
            known.insert(profile.user_id.clone(), Some(profile));
        }
        CACHES_DIRTY.store(true, Ordering::Relaxed);
    }

    /// `drop_unknown` leaves out ids the directory does not know, which in a 1:1 is a bot.
    fn named(&self, members: Vec<NativeMember>, drop_unknown: bool) -> Vec<Value> {
        let known = PROFILES.lock().unwrap();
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
    lookup: &UserProfiles<T>,
    members: Vec<NativeMember>,
) -> Vec<Member> {
    let mut profiles = HashMap::new();
    let mut missing = Vec::new();
    for member in &members {
        if let Some(profile) = known_profile(&member.user_id)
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

/// Directory people for profiles found outside the own organization, remembered as external.
pub fn remember_external(
    guest_tenant: Option<&str>,
    profiles: Vec<UserProfile>,
) -> Vec<graph::User> {
    let mut external = EXTERNAL.lock().unwrap();
    let external = external.entry(guest_tenant.map(str::to_owned)).or_default();
    let mut known = PROFILES.lock().unwrap();
    let mut classified = CLASSIFIED.lock().unwrap();
    let classified = classified
        .entry(guest_tenant.map(str::to_owned))
        .or_default();
    profiles
        .into_iter()
        .map(|profile| {
            external.insert(profile.user_id.clone(), profile.tenant_name.clone());
            classified.insert(profile.user_id.clone());
            let user = graph::User {
                id: profile.user_id.clone(),
                display_name: profile.display_name.clone(),
                mail: profile.email.clone(),
                user_principal_name: profile.user_principal_name.clone(),
                job_title: profile.job_title.clone(),
                department: profile.department.clone(),
            };
            known.insert(profile.user_id.clone(), Some(profile));
            CACHES_DIRTY.store(true, Ordering::Relaxed);
            user
        })
        .collect()
}

/// Who is on the chat's roster as last read from the chat service; empty for a 1:1.
/// Whether the kept roster of the chat is from before a change that could not be read yet.
pub fn roster_is_outdated(chat_id: &str) -> bool {
    ROSTERS
        .lock()
        .unwrap()
        .get(chat_id)
        .is_some_and(|(version, _)| version.is_empty())
}

/// The people on the roster; bots in the cache stay out of presence,
/// read receipts and calls.
pub fn roster_user_ids(chat_id: &str) -> Vec<String> {
    ROSTERS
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

#[cfg(test)]
pub(crate) fn set_test_roster(chat_id: &str, user_ids: &[&str]) {
    let member = |user_id: &&str| NativeMember {
        user_id: (*user_id).into(),
        owner: false,
        name: None,
    };
    ROSTERS.lock().unwrap().insert(
        chat_id.into(),
        ("7".into(), user_ids.iter().map(member).collect()),
    );
}

/// After I removed someone, before the chat service lists the new roster. Saved at once, so a
/// restart does not bring them back.
pub fn forget_roster_member(store: &Store, chat_id: &str, user_id: &str) {
    load_caches(store);
    REMOVALS.note(chat_id);
    if let Some((_, members)) = ROSTERS.lock().unwrap().get_mut(chat_id) {
        members.retain(|member| !member.user_id.eq_ignore_ascii_case(user_id));
        CACHES_DIRTY.store(true, Ordering::Relaxed);
    }
    save_caches(store);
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

/// Ids to look up for the org of `scope`: new ones, `stale` ones, and ones only another org classified.
fn profiles_to_learn(scope: Option<&str>, user_ids: &[String], stale: &[String]) -> Vec<String> {
    let known = PROFILES.lock().unwrap();
    let classified = CLASSIFIED.lock().unwrap();
    let here = classified.get(&scope.map(str::to_owned));
    let elsewhere = |user_id: &String| {
        classified
            .iter()
            .any(|(other, ids)| other.as_deref() != scope && ids.contains(user_id))
    };
    let mut unknown: Vec<String> = user_ids
        .iter()
        .filter(|user_id| {
            !known.contains_key(*user_id)
                || (here.is_none_or(|ids| !ids.contains(*user_id)) && elsewhere(user_id))
        })
        .chain(stale)
        .cloned()
        .collect();
    unknown.sort();
    unknown.dedup();
    unknown
}

/// Fills the roster and profile caches from the store, once per process; unreadable data is ignored.
pub fn load_caches(store: &Store) {
    CACHES_LOADED.call_once(|| read_caches(store));
}

fn read_caches(store: &Store) {
    fn saved<V: serde::de::DeserializeOwned>(store: &Store, key: &str) -> Option<V> {
        let json = store.meta(key).ok().flatten()?;
        serde_json::from_str(&json).ok()
    }
    if let Some(rosters) = saved(store, META_ROSTERS) {
        merge_missing(&mut ROSTERS.lock().unwrap(), rosters);
    }
    if let Some(profiles) = saved::<HashMap<String, Option<UserProfile>>>(store, META_PROFILES) {
        let mut known = PROFILES.lock().unwrap();
        let added: Vec<String> = profiles
            .keys()
            .filter(|id| !known.contains_key(*id))
            .cloned()
            .collect();
        merge_missing(&mut known, profiles);
        STALE_PROFILES.lock().unwrap().extend(added);
    }
}

/// Asks this org's next profile lookup to refetch saved profiles and retry its failed ones.
pub fn refresh_saved_profiles(guest_tenant: Option<&str>) {
    REFRESH_DUE
        .lock()
        .unwrap()
        .insert(guest_tenant.map(str::to_owned));
}

/// What an org's lookup refetches after its sync.
#[derive(Debug, Default)]
struct Refetch {
    /// Saved profiles as they were when taken; one the lookup no longer finds becomes unknown.
    saved: HashMap<String, Option<UserProfile>>,
    /// This org's failed lookups; finding nobody keeps another org's profile.
    retries: Vec<String>,
}

fn take_stale_profiles(scope: Option<&str>) -> Refetch {
    let scope = scope.map(str::to_owned);
    if !REFRESH_DUE.lock().unwrap().remove(&scope) {
        return Refetch::default();
    }
    let saved: Vec<String> = STALE_PROFILES.lock().unwrap().drain().collect();
    let known = PROFILES.lock().unwrap();
    Refetch {
        saved: saved
            .into_iter()
            .map(|id| {
                let was = known.get(&id).cloned().flatten();
                (id, was)
            })
            .collect(),
        retries: RETRIES
            .lock()
            .unwrap()
            .remove(&scope)
            .map(|ids| ids.into_iter().collect())
            .unwrap_or_default(),
    }
}

/// Refetch work a lookup took; dropping it unfinished, as when its task ends, gives it back.
struct Taken<'a> {
    scope: Option<&'a str>,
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
            give_back(self.scope, refetch);
        }
    }
}

/// After a failed request: saved profiles go back to every org, retries stay with this one.
fn give_back(scope: Option<&str>, refetch: Refetch) {
    STALE_PROFILES
        .lock()
        .unwrap()
        .extend(refetch.saved.into_keys());
    retry_later(scope, refetch.retries);
}

/// After a failed outsider lookup this org retries them all; saved ones also go back to every org.
fn retry_failed(
    scope: Option<&str>,
    missing: Vec<String>,
    saved: &HashMap<String, Option<UserProfile>>,
) {
    STALE_PROFILES
        .lock()
        .unwrap()
        .extend(missing.iter().filter(|id| saved.contains_key(*id)).cloned());
    retry_later(scope, missing);
}

fn retry_later(scope: Option<&str>, user_ids: Vec<String>) {
    RETRIES
        .lock()
        .unwrap()
        .entry(scope.map(str::to_owned))
        .or_default()
        .extend(user_ids);
}

fn merge_missing<V>(known: &mut HashMap<String, V>, saved: HashMap<String, V>) {
    for (key, value) in saved {
        known.entry(key).or_insert(value);
    }
}

/// Writes the roster and profile caches to the store if they changed since the last save.
pub fn save_caches(store: &Store) {
    if !CACHES_DIRTY.swap(false, Ordering::Relaxed) {
        return;
    }
    let rosters = serde_json::to_string(&*ROSTERS.lock().unwrap());
    let profiles = serde_json::to_string(&*PROFILES.lock().unwrap());
    for (key, json) in [(META_ROSTERS, rosters), (META_PROFILES, profiles)] {
        let saved = json.map_err(|error| error.to_string()).and_then(|json| {
            store
                .set_meta(key, &json)
                .map_err(|error| error.to_string())
        });
        if let Err(error) = saved {
            log::warn!("cannot save {key}: {error}");
            CACHES_DIRTY.store(true, Ordering::Relaxed);
        }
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

fn remember_tenants(thread: &Value) {
    let mut tenants = TENANTS.lock().unwrap();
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

/// People of other organizations the lookups of `guest_tenant`'s session met, with their
/// organization's name when known. A chat member whose tenant is not `home_tenant` counts too.
pub fn external_people(
    guest_tenant: Option<&str>,
    home_tenant: Option<&str>,
) -> Vec<(String, Option<String>)> {
    let mut people: Outsiders = EXTERNAL
        .lock()
        .unwrap()
        .get(&guest_tenant.map(str::to_owned))
        .cloned()
        .unwrap_or_default();
    if let Some(home_tenant) = home_tenant {
        for (user_id, tenant) in TENANTS.lock().unwrap().iter() {
            if tenant != home_tenant {
                people.entry(user_id.clone()).or_default();
            }
        }
    }
    people.into_iter().collect()
}

/// What the directory lookups learned about a user, for callers outside the chat path.
pub fn known_profile(user_id: &str) -> Option<UserProfile> {
    PROFILES.lock().unwrap().get(user_id).cloned().flatten()
}

fn profile_name(user_id: &str) -> Option<String> {
    known_profile(user_id).and_then(|profile| profile.display_name)
}

fn profile_email(user_id: &str) -> Option<String> {
    known_profile(user_id).and_then(|profile| profile.email)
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
        let first = super::channel_profiles(&lookup, roster()).await;
        assert_eq!(first[0].display_name.as_deref(), Some("Local"));
        assert!(first[1].display_name.is_none());
        let retry = super::channel_profiles(&lookup, roster()).await;
        assert_eq!(retry[1].display_name.as_deref(), Some("Guest"));
        let known = super::PROFILES.lock().unwrap();
        assert!(!known.contains_key("picker-local") && !known.contains_key("picker-guest"));
    }

    /// Tests that take saved profiles would otherwise take each other's.
    static STALE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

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
        let read = |chat| NativeChats::roster(&listing, id.to_owned(), roster_key(chat));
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
        super::ROSTERS.lock().unwrap().remove(id);
    }

    /// The chat and user I remove while the request runs, then the members it answers with.
    type Request<'a> = (Option<(&'a str, &'a str)>, Option<&'a [&'a str]>);

    struct RemovedMeanwhile<'a> {
        store: &'a store::Store,
        requests: std::cell::Cell<&'a [Request<'a>]>,
    }

    impl super::MessageTransport for &RemovedMeanwhile<'_> {
        async fn send(&self, _: session::Request) -> chatsvc::Result<session::ApiResponse> {
            let (request, later) = self.requests.get().split_first().expect("one more request");
            self.requests.set(later);
            let (removal, answer) = *request;
            if let Some((chat, user)) = removal {
                super::forget_roster_member(self.store, chat, user);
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
        let _stale = STALE_LOCK.lock().unwrap();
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
            if known {
                super::set_test_roster(CHAT, all);
            }
            let transport = RemovedMeanwhile {
                store: &store,
                requests: requests.into(),
            };
            let listing = super::ChatListing::with_transport(&transport, "emea");
            let read = super::NativeChats::roster(&listing, CHAT.to_owned(), "8".to_owned());
            let ids = |members: Vec<super::NativeMember>| -> Vec<String> {
                members.into_iter().map(|member| member.user_id).collect()
            };
            assert_eq!(ids(read.now_or_never().unwrap()), expected, "{case}");
            assert!(transport.requests.get().is_empty(), "{case}");
            let failed = requests.last().unwrap().1.is_none();
            assert_eq!(super::roster_is_outdated(CHAT), failed, "{case}");
            super::save_caches(&store);
            super::ROSTERS.lock().unwrap().remove(CHAT);
            super::read_caches(&store);
            let restarted = super::roster_user_ids(CHAT);
            assert_eq!(restarted, expected, "{case}, after a restart");
            super::ROSTERS.lock().unwrap().remove(CHAT);
        }
    }

    #[test]
    fn a_chat_member_of_another_tenant_is_external() {
        super::remember_tenants(&serde_json::json!({"members": [
            {"id": "8:orgid:tenant-test-home", "tenantId": "home"},
            {"id": "8:orgid:tenant-test-guest", "tenantId": "other"},
        ]}));
        let people = super::external_people(None, Some("home"));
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
        super::remember_external(
            Some("guest-org"),
            vec![chatsvc::UserProfile {
                user_id: "scope-test-colleague".into(),
                display_name: None,
                email: None,
                user_principal_name: None,
                job_title: None,
                department: None,
                tenant_name: Some("Home Corp".into()),
            }],
        );
        let met = |people: Vec<(String, Option<String>)>| {
            people
                .iter()
                .any(|(user_id, _)| user_id == "scope-test-colleague")
        };
        assert!(met(super::external_people(
            Some("guest-org"),
            Some("guest-org")
        )));
        assert!(!met(super::external_people(None, Some("home"))));
        let colleague = ["scope-test-colleague".to_owned()];
        assert_eq!(
            super::profiles_to_learn(None, &colleague, &[]),
            colleague,
            "the home org classifies a person the guest org's search found"
        );
        assert!(super::profiles_to_learn(Some("guest-org"), &colleague, &[]).is_empty());
    }

    #[test]
    fn a_profile_another_org_classified_is_looked_up_again_for_this_org() {
        let ids = [
            "scope-test-shared".to_owned(),
            "scope-test-saved".to_owned(),
        ];
        for id in &ids {
            super::PROFILES.lock().unwrap().insert(id.clone(), None);
        }
        super::CLASSIFIED
            .lock()
            .unwrap()
            .entry(None)
            .or_default()
            .insert(ids[0].clone());
        assert_eq!(
            super::profiles_to_learn(Some("scope-test-guest"), &ids, &[]),
            vec![ids[0].clone()],
            "only the one the home org classified; a saved profile waits for the refresh"
        );
        assert!(super::profiles_to_learn(None, &ids, &[]).is_empty());
    }

    #[test]
    fn a_lookup_that_finds_nobody_keeps_the_profile_another_org_found() {
        let profile = chatsvc::UserProfile {
            user_id: "ann".into(),
            display_name: Some("Ann".into()),
            email: None,
            user_principal_name: None,
            job_title: None,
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
        let _stale = STALE_LOCK.lock().unwrap();
        let (a, b) = (Some("retry-test-org-a"), Some("retry-test-org-b"));
        let guest = "retry-test-guest".to_owned();
        super::retry_later(a, vec![guest.clone()]);
        super::refresh_saved_profiles(b);
        assert!(!super::take_stale_profiles(b).retries.contains(&guest));
        assert!(
            super::take_stale_profiles(a).retries.is_empty(),
            "the retry waits for its own org's sync"
        );
        super::refresh_saved_profiles(a);
        let for_a = super::take_stale_profiles(a);
        assert_eq!(for_a.retries, vec![guest.clone()]);
        assert!(
            !for_a.saved.contains_key(&guest),
            "finding nobody must not wipe a retry's profile"
        );
    }

    #[test]
    fn a_failed_request_shares_saved_profiles_again_and_keeps_its_retries() {
        let _stale = STALE_LOCK.lock().unwrap();
        let (a, b) = (Some("give-back-test-org-a"), Some("give-back-test-org-b"));
        let (saved, retry) = (
            "give-back-test-saved".to_owned(),
            "give-back-test-retry".to_owned(),
        );
        super::give_back(
            a,
            super::Refetch {
                saved: std::collections::HashMap::from([(saved.clone(), None)]),
                retries: vec![retry.clone()],
            },
        );
        super::refresh_saved_profiles(b);
        let for_b = super::take_stale_profiles(b);
        assert!(for_b.saved.contains_key(&saved) && !for_b.retries.contains(&retry));
        super::refresh_saved_profiles(a);
        assert_eq!(super::take_stale_profiles(a).retries, vec![retry]);
    }

    #[test]
    fn a_failed_outsider_lookup_shares_saved_ids_again_and_retries_them_all() {
        let _stale = STALE_LOCK.lock().unwrap();
        let (a, b) = (
            Some("outsider-fail-test-org-a"),
            Some("outsider-fail-test-org-b"),
        );
        let (saved, own) = (
            "outsider-fail-test-saved".to_owned(),
            "outsider-fail-test-own".to_owned(),
        );
        super::retry_failed(
            a,
            vec![saved.clone(), own.clone()],
            &std::collections::HashMap::from([(saved.clone(), None)]),
        );
        super::refresh_saved_profiles(b);
        let for_b = super::take_stale_profiles(b);
        assert!(for_b.saved.contains_key(&saved) && !for_b.retries.contains(&own));
        super::refresh_saved_profiles(a);
        let mut retries = super::take_stale_profiles(a).retries;
        retries.sort();
        assert_eq!(
            retries,
            vec![own, saved],
            "another org refreshing the saved one must not end this org's retry"
        );
    }

    #[test]
    fn a_lookup_dropped_before_it_finishes_gives_its_refetch_back() {
        let _stale = STALE_LOCK.lock().unwrap();
        let org = Some("dropped-lookup-test-org");
        let (saved, retry) = (
            "dropped-lookup-test-saved".to_owned(),
            "dropped-lookup-test-retry".to_owned(),
        );
        let refetch = || super::Refetch {
            saved: std::collections::HashMap::from([(saved.clone(), None)]),
            retries: vec![retry.clone()],
        };
        drop(super::Taken {
            scope: org,
            refetch: Some(refetch()),
        });
        super::refresh_saved_profiles(org);
        let back = super::take_stale_profiles(org);
        assert!(back.saved.contains_key(&saved));
        assert_eq!(back.retries, vec![retry.clone()]);
        let mut finished = super::Taken {
            scope: org,
            refetch: Some(refetch()),
        };
        finished.finish();
        drop(finished);
        super::refresh_saved_profiles(org);
        let after = super::take_stale_profiles(org);
        assert!(!after.saved.contains_key(&saved) && after.retries.is_empty());
    }

    #[test]
    fn someone_i_removed_is_off_the_roster_at_once() {
        const CHAT: &str = "19:removal-test@thread.v2";
        let _stale = STALE_LOCK.lock().unwrap();
        super::set_test_roster(CHAT, &["ada", "bob"]);
        let store = store::Store::open_in_memory().unwrap();
        super::forget_roster_member(&store, CHAT, "ADA");
        super::forget_roster_member(&store, "19:never-listed@thread.v2", "ada");
        assert_eq!(super::roster_user_ids(CHAT), ["bob"]);
        super::ROSTERS.lock().unwrap().remove(CHAT);
        super::read_caches(&store);
        assert_eq!(super::roster_user_ids(CHAT), ["bob"], "after a restart");
        super::ROSTERS.lock().unwrap().remove(CHAT);
    }

    #[test]
    fn saved_rosters_and_profiles_come_back_and_garbage_is_ignored() {
        let _stale = STALE_LOCK.lock().unwrap();
        let store = store::Store::open_in_memory().unwrap();
        super::ROSTERS.lock().unwrap().insert(
            "19:cache-test@thread.v2".into(),
            (
                "7".into(),
                vec![super::NativeMember {
                    user_id: "cache-test-user".into(),
                    owner: true,
                    name: Some("Ada".into()),
                }],
            ),
        );
        super::PROFILES
            .lock()
            .unwrap()
            .insert("cache-test-bot".into(), None);
        super::CACHES_DIRTY.store(true, std::sync::atomic::Ordering::Relaxed);
        super::save_caches(&store);
        super::ROSTERS
            .lock()
            .unwrap()
            .remove("19:cache-test@thread.v2");
        super::PROFILES.lock().unwrap().remove("cache-test-bot");
        super::read_caches(&store);
        super::refresh_saved_profiles(None);
        assert!(
            super::take_stale_profiles(None)
                .saved
                .contains_key("cache-test-bot")
        );
        assert!(super::take_stale_profiles(None).saved.is_empty());
        let rosters = super::ROSTERS.lock().unwrap();
        let (version, members) = &rosters["19:cache-test@thread.v2"];
        assert_eq!(
            (version.as_str(), members[0].user_id.as_str()),
            ("7", "cache-test-user")
        );
        assert_eq!(super::PROFILES.lock().unwrap()["cache-test-bot"], None);
        drop(rosters);
        assert_eq!(
            super::roster_user_ids("19:cache-test@thread.v2"),
            ["cache-test-user"]
        );
        assert!(super::roster_user_ids("19:never-listed@thread.v2").is_empty());
        super::ROSTERS
            .lock()
            .unwrap()
            .get_mut("19:cache-test@thread.v2")
            .unwrap()
            .0 = "8".into();
        super::read_caches(&store);
        assert_eq!(
            super::ROSTERS.lock().unwrap()["19:cache-test@thread.v2"].0,
            "8"
        );
        store.set_meta(super::META_ROSTERS, "not json").unwrap();
        super::ROSTERS
            .lock()
            .unwrap()
            .remove("19:cache-test@thread.v2");
        super::read_caches(&store);
        assert!(
            !super::ROSTERS
                .lock()
                .unwrap()
                .contains_key("19:cache-test@thread.v2")
        );
    }
}
