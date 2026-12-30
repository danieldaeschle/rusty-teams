use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::Instant;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use chatsvc::{ChannelKind, ChatApp, bot_guid};
use graph::{MentionTarget, Tag, User};
use store::is_bot_id;

use crate::engine::{Conversation, MEETING_CHAT_KIND, META_USER_ID, SyncEngine};
use crate::error::{Error, Result};
use crate::mentions::MentionInput;
use crate::receipts::locked;
use crate::remote::Remote;
use crate::scheduled::NOTES_CHAT_ID;

const DIRECTORY_CACHE_TTL: Duration = Duration::from_secs(300);
const DIRECTORY_CACHE_MAX_QUERIES: usize = 64;
const DIRECTORY_MIN_QUERY_CHARS: usize = 2;
const RECENT_SENDERS_SCANNED: usize = 200;
const MENTION_CACHE_TTL: Duration = Duration::from_secs(300);
const MENTION_RETRY: Duration = Duration::from_secs(15);
/// People must not wait long for the list of apps on a slow connection.
const CHAT_APPS_TIMEOUT: Duration = Duration::from_secs(3);
const CHAT_APPS_TTL: Duration = Duration::from_secs(300);
const CHAT_APPS_RETRY: Duration = Duration::from_secs(30);
const GROUP_CHAT_KIND: &str = "group";
pub const EVERYONE_MENTION_TEXT: &str = "Everyone";

// A Teams session can read channels without the separate Graph scopes for
// tags or membership. Keep the usual retry backoff for network errors and 429s.
fn missing_graph_scope(error: &Error) -> bool {
    matches!(
        error,
        Error::Graph(graph::Error::Session(
            session::Error::LoginRequired(_)
                | session::Error::NoFreshToken { .. }
                | session::Error::Api {
                    status: 401 | 403,
                    ..
                }
        ))
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersonSource {
    Member,
    Directory,
    /// A directory hit for a chat whose members are known and do not include them.
    NotInChat,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonCandidate {
    pub user_id: String,
    pub display_name: String,
    pub mail: Option<String>,
    pub job_title: Option<String>,
    pub source: PersonSource,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MentionCandidate {
    Person(PersonCandidate),
    Channel {
        channel_id: String,
        name: String,
    },
    Team {
        team_id: String,
        name: String,
    },
    Everyone {
        chat_id: String,
    },
    Tag {
        tag_id: String,
        name: String,
        member_count: Option<u32>,
    },
    Bot {
        bot_id: String,
        app_id: String,
        name: String,
        description: Option<String>,
        icon_url: Option<String>,
    },
}

impl MentionCandidate {
    /// A mention would reach no one: they are not in the chat.
    pub fn is_not_in_chat(&self) -> bool {
        matches!(self, MentionCandidate::Person(person) if person.source == PersonSource::NotInChat)
    }

    /// Whether the name or address holds what was typed after the `@`, or it starts the channel's
    /// or team's keyword. `@` alone matches no channel, team or tag, as the lookup lists none:
    /// the open list drops them while the lookup runs.
    pub fn matches(&self, query: &str) -> bool {
        let query = normalized(query);
        if query.is_empty() {
            return !matches!(
                self,
                MentionCandidate::Channel { .. }
                    | MentionCandidate::Team { .. }
                    | MentionCandidate::Tag { .. }
            );
        }
        keyword_matches(self, &query)
            || match_tier(self, &query).is_some_and(|tier| tier < DIRECTORY_MATCH_TIER)
    }

    pub fn display_name(&self) -> &str {
        match self {
            MentionCandidate::Person(person) => &person.display_name,
            MentionCandidate::Channel { name, .. }
            | MentionCandidate::Team { name, .. }
            | MentionCandidate::Tag { name, .. }
            | MentionCandidate::Bot { name, .. } => name,
            MentionCandidate::Everyone { .. } => EVERYONE_MENTION_TEXT,
        }
    }

    /// Ready to pass to the send, reply and edit calls.
    pub fn to_mention(&self) -> crate::MentionInput {
        match self {
            MentionCandidate::Person(person) => {
                crate::MentionInput::user(&person.user_id, &person.display_name)
            }
            MentionCandidate::Channel { channel_id, name } => {
                crate::MentionInput::channel(channel_id, name)
            }
            MentionCandidate::Team { team_id, name } => crate::MentionInput::team(team_id, name),
            MentionCandidate::Everyone { chat_id } => {
                crate::MentionInput::everyone(chat_id, EVERYONE_MENTION_TEXT)
            }
            MentionCandidate::Tag { tag_id, name, .. } => crate::MentionInput::tag(tag_id, name),
            MentionCandidate::Bot {
                bot_id,
                app_id,
                name,
                ..
            } => crate::MentionInput::bot(
                bot_id,
                Some(app_id.as_str()).filter(|app_id| !app_id.is_empty()),
                name,
            ),
        }
    }
}

#[derive(Default)]
pub(crate) struct MentionCache {
    teams: Lookup<Vec<Tag>>,
    channels: Lookup<Roster>,
    team_apps: Lookup<Vec<ChatApp>>,
}

#[derive(Default, Clone)]
struct ChannelSources {
    tags: Vec<Tag>,
    roster: Option<Arc<Roster>>,
    apps: Vec<ChatApp>,
    complete: bool,
}

enum Roster {
    Members(Vec<MentionCandidate>),
    Offline,
}

type Lookup<T> = std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<LookupEntry<T>>>>>;

struct LookupEntry<T> {
    expires: Instant,
    items: Option<Arc<T>>,
}

// Adjacent keystrokes can overlap. Share the in-flight request only within its team/channel.
async fn lookup<T>(
    cache: &Lookup<T>,
    key: &str,
    fetch: impl Future<Output = Result<(T, Duration)>>,
) -> Result<Option<Arc<T>>> {
    let entry = {
        let mut cache = cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|_, item| {
            Arc::strong_count(item) > 1
                || item
                    .try_lock()
                    .is_ok_and(|item| item.expires > Instant::now())
        });
        cache
            .entry(key.to_owned())
            .or_insert_with(|| {
                Arc::new(tokio::sync::Mutex::new(LookupEntry {
                    expires: Instant::now(),
                    items: None,
                }))
            })
            .clone()
    };
    let mut entry = entry.lock().await;
    if Instant::now() >= entry.expires {
        match tokio::time::timeout(Duration::from_secs(120), fetch)
            .await
            .unwrap_or(Err(Error::Unsupported("mention lookup timed out")))
        {
            Ok((items, ttl)) => {
                entry.items = Some(Arc::new(items));
                entry.expires = Instant::now() + ttl;
            }
            Err(error) => {
                entry.items = None;
                entry.expires = Instant::now() + MENTION_RETRY;
                return Err(error);
            }
        }
    }
    Ok(entry.items.clone())
}

pub(crate) struct DirectoryCache {
    entries: std::collections::HashMap<String, (Instant, Vec<User>)>,
}

impl DirectoryCache {
    pub(crate) fn new() -> Self {
        DirectoryCache {
            entries: std::collections::HashMap::new(),
        }
    }

    fn get(&self, query: &str) -> Option<Vec<User>> {
        let (stored_at, users) = self.entries.get(query)?;
        (stored_at.elapsed() < DIRECTORY_CACHE_TTL).then(|| users.clone())
    }

    fn put(&mut self, query: &str, users: Vec<User>) {
        if self.entries.len() >= DIRECTORY_CACHE_MAX_QUERIES {
            self.entries
                .retain(|_, (stored_at, _)| stored_at.elapsed() < DIRECTORY_CACHE_TTL);
        }
        if self.entries.len() >= DIRECTORY_CACHE_MAX_QUERIES {
            self.entries.clear();
        }
        self.entries
            .insert(query.to_owned(), (Instant::now(), users));
    }
}

fn graph_tag_id(tenant_id: &str, team_id: &str, tag_id: &str) -> String {
    STANDARD.encode(format!("{tenant_id}##{team_id}##{tag_id}"))
}

impl<R: Remote> SyncEngine<R> {
    /// The organization the chat service lookups found for a user, when it is known.
    pub fn known_organization(&self, user_id: &str) -> Option<String> {
        self.remote
            .native_cache()?
            .known_profile(user_id)?
            .tenant_name
    }

    /// Who is on the chat's roster of the chat service, see [`crate::native::NativeCache`].
    pub(crate) fn service_roster(&self, conversation_id: &str) -> Vec<String> {
        self.remote
            .native_cache()
            .map(|cache| cache.roster_user_ids(conversation_id))
            .unwrap_or_default()
    }

    /// Directory search, answers are cached in memory for five minutes per query.
    pub async fn search_people(&self, query: &str) -> Result<Vec<User>> {
        let key = query.trim().to_lowercase();
        if let Some(cached) = self.directory_lock().get(&key) {
            return Ok(cached);
        }
        let users = self.remote.search_people(query).await?;
        self.directory_lock().put(&key, users.clone());
        Ok(users)
    }

    /// The team's tags, cached in memory for five minutes with a short retry after failures.
    pub async fn team_tags(&self, team_id: &str) -> Result<Vec<Tag>> {
        Ok(lookup(&self.mention_cache.teams, team_id, async {
            Ok((self.load_team_tags(team_id).await?, MENTION_CACHE_TTL))
        })
        .await?
        .as_deref()
        .cloned()
        .unwrap_or_default())
    }

    /// After a change here: the `@` picker reads the tags of the team again.
    pub(crate) fn forget_team_tags(&self, team_id: &str) {
        let teams = &self.mention_cache.teams;
        teams
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(team_id);
    }

    async fn load_team_tags(&self, team_id: &str) -> Result<Vec<Tag>> {
        match self.remote.team_tags(team_id).await {
            Err(error) if missing_graph_scope(&error) => {
                let Some(thread) = self.store.verified_team_thread_id(team_id)? else {
                    return Err(error);
                };
                let cards = self.remote.team_tag_cards(&thread).await?;
                if cards.is_empty() {
                    return Ok(Vec::new());
                }
                let tenant = self.my_tenant_id().await?;
                // Channel posts and replies use Graph's composite teamworkTag id.
                Ok(cards
                    .into_iter()
                    .map(|card| Tag {
                        id: graph_tag_id(&tenant, team_id, &card.tag_id),
                        display_name: card.tag_name,
                        member_count: card.member_count,
                    })
                    .collect())
            }
            result => result.map(|mut tags| {
                tags.retain(|tag| tag.member_count != Some(0));
                tags
            }),
        }
    }

    /// Channel mentions are scoped to that channel's roster and team tags. Only chats
    /// admit people from the directory without first confirming membership.
    /// In a chat with known members a directory hit is marked `NotInChat`.
    pub async fn mention_candidates(
        &self,
        conversation_id: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<MentionCandidate>> {
        self.mention_candidates_with_preview(conversation_id, query, limit, None)
            .await
    }

    /// Keep the final answer attached to the current query, even when a
    /// previous keystroke owns a slow roster request. Send at most one preview.
    pub async fn mention_candidates_with_preview(
        &self,
        conversation_id: &str,
        query: &str,
        limit: usize,
        preview: Option<tokio::sync::oneshot::Sender<Vec<MentionCandidate>>>,
    ) -> Result<Vec<MentionCandidate>> {
        let conversation = self.resolve(conversation_id).await?;
        let query = normalized(query);
        let my_user_id = self.store.meta(META_USER_ID)?.unwrap_or_default();
        if let Conversation::Channel { team_id } = &conversation {
            let mut sources = ChannelSources::default();
            let mut preview = preview;
            let deadline = Instant::now() + Duration::from_secs(3);
            let tags = self.team_tags(team_id);
            let roster = self.cached_channel_roster(team_id, conversation_id);
            let apps = self.team_bots(team_id);
            tokio::pin!(tags, roster, apps);
            let (mut have_tags, mut have_roster, mut have_apps) = (false, false, false);
            while !have_tags || !have_roster || !have_apps {
                tokio::select! {
                    biased;
                    result = &mut tags, if !have_tags => {
                        sources.tags = result.unwrap_or_default();
                        have_tags = true;
                    }
                    result = &mut roster, if !have_roster => {
                        sources.roster = result;
                        have_roster = true;
                    }
                    result = &mut apps, if !have_apps => {
                        sources.apps = result;
                        have_apps = true;
                    }
                    _ = tokio::time::sleep_until(deadline), if preview.is_some() => {
                        let rows = self.channel_candidates(team_id, conversation_id, &query, &my_user_id, limit, sources.clone()).await?;
                        if let Some(sender) = preview.take() {
                            let _ = sender.send(rows);
                        }
                    }
                }
            }
            sources.complete = true;
            return self
                .channel_candidates(
                    team_id,
                    conversation_id,
                    &query,
                    &my_user_id,
                    limit,
                    sources,
                )
                .await;
        }
        let apps = self.mentionable_apps(conversation_id).await;
        let everyone = everyone_entry(&self.store, conversation_id)?;
        let mut local_seen: HashSet<String> = HashSet::from([my_user_id.clone()]);
        let mut local_member_names: HashMap<String, String> = HashMap::new();
        let mut bot_member_ids: HashSet<String> = HashSet::new();
        let mut local_candidates = Vec::new();
        // A bot member, such as the partner of a 1:1 bot chat, is mentioned only as a bot. Its app
        // lists it when known; otherwise it is offered by its member name and sent without an app id.
        for person in self.local_people(conversation_id)? {
            if !local_seen.insert(person.user_id.clone()) {
                continue;
            }
            if !is_bot_id(&person.user_id) {
                local_member_names.insert(person.user_id.clone(), person.display_name.clone());
                local_candidates.push(MentionCandidate::Person(person));
            } else {
                bot_member_ids.insert(person.user_id.clone());
                if !apps.iter().any(|app| app.has_bot(&person.user_id)) {
                    local_candidates.push(MentionCandidate::Bot {
                        bot_id: bot_guid(&person.user_id).to_owned(),
                        app_id: String::new(),
                        name: person.display_name,
                        description: None,
                        icon_url: None,
                    });
                }
            }
        }
        let mut candidates = ranked(
            apps.iter()
                .filter_map(bot_candidate)
                .chain(local_candidates),
            &query,
        );
        // Only exclude self, bots, and members already matched locally so unmatched chat members
        // can still be found by alias, email, or userPrincipalName through directory search.
        let mut seen: HashSet<String> = HashSet::from([my_user_id.clone()]);
        seen.extend(bot_member_ids);
        for candidate in &candidates {
            if let MentionCandidate::Person(person) = candidate {
                seen.insert(person.user_id.clone());
            }
        }
        // Everyone keeps the last row, never cut off by a long member list.
        let people_limit = limit.saturating_sub(usize::from(everyone.is_some()));
        // Every directory hit goes after these rows. Rows already full of members and apps leave
        // none of them room, so looking them up would cost a request on every keystroke for nothing.
        if query.chars().count() >= DIRECTORY_MIN_QUERY_CHARS
            && candidates.len() < people_limit
            && let Ok(users) = self.search_people(&query).await
        {
            // A list without me is only the people added since, not the whole chat.
            let members_known = !self
                .remote
                .native_cache()
                .is_some_and(|cache| cache.roster_is_outdated(conversation_id))
                && self.store.chat(conversation_id)?.is_some_and(|chat| {
                    chat.members
                        .iter()
                        .any(|member| member.user_id.as_deref() == Some(my_user_id.as_str()))
                });
            // A member without a known name is on the roster only.
            let roster: HashSet<String> =
                self.service_roster(conversation_id).into_iter().collect();
            let is_member = |user_id: &str| {
                local_member_names.contains_key(user_id)
                    || (members_known && roster.contains(user_id))
            };
            let directory = users
                .into_iter()
                // A typed address names one account, and chat members stay even without mail.
                .filter(|user| query.contains('@') || has_mail_address(user) || is_member(&user.id))
                .filter(|user| seen.insert(user.id.clone()))
                .map(|mut user| {
                    if user
                        .display_name
                        .as_deref()
                        .is_none_or(|name| name.trim().is_empty())
                        && let Some(local_name) = local_member_names
                            .get(&user.id)
                            .filter(|name| !name.trim().is_empty())
                    {
                        user.display_name = Some(local_name.clone());
                    }
                    let mut person = directory_person(user);
                    if members_known && !is_member(&person.user_id) {
                        person.source = PersonSource::NotInChat;
                    }
                    MentionCandidate::Person(person)
                });
            let (mut member_hits, other_hits): (Vec<_>, Vec<_>) = ranked(directory, &query)
                .into_iter()
                .partition(|candidate| {
                    matches!(candidate, MentionCandidate::Person(person) if is_member(&person.user_id))
                });
            for candidate in &mut member_hits {
                if let MentionCandidate::Person(person) = candidate {
                    person.source = PersonSource::Member;
                }
            }
            candidates.extend(member_hits);
            candidates.extend(other_hits);
        }
        candidates.truncate(people_limit);
        candidates.extend(everyone);
        Ok(candidates)
    }

    /// Warm the same in-flight lookups used by the picker without ranking
    /// suggestions or scanning messages until the user actually types @.
    pub async fn prefetch_channel_mentions(&self, channel: &str) {
        if let Ok(Conversation::Channel { team_id }) = self.resolve_stored(channel) {
            let _ = tokio::join!(
                self.team_tags(&team_id),
                self.cached_channel_roster(&team_id, channel),
                self.team_bots(&team_id)
            );
        }
    }

    /// The team's apps with a bot, or none when they cannot be read.
    async fn team_bots(&self, team: &str) -> Vec<ChatApp> {
        let apps = lookup(&self.mention_cache.team_apps, team, async {
            let thread = self
                .store
                .verified_team_thread_id(team)?
                .ok_or(Error::Unsupported("apps of an unknown team"))?;
            let mut apps = self.remote.team_apps(&thread).await?;
            apps.retain(|app| !app.bot_ids.is_empty());
            Ok((apps, MENTION_CACHE_TTL))
        });
        apps.await
            .ok()
            .flatten()
            .as_deref()
            .cloned()
            .unwrap_or_default()
    }

    /// The people of a channel as (user id, name), without its bots.
    pub async fn channel_people(&self, channel: &str) -> Result<Vec<(String, String)>> {
        let Conversation::Channel { team_id } = self.resolve_stored(channel)? else {
            return Err(Error::Unsupported("the people of a chat"));
        };
        let roster = self.cached_channel_roster(&team_id, channel).await;
        let Some(Roster::Members(people)) = roster.as_deref() else {
            return Err(Error::Unsupported("the people of this channel"));
        };
        Ok(people
            .iter()
            .filter_map(|candidate| match candidate {
                MentionCandidate::Person(person) => {
                    Some((person.user_id.clone(), person.display_name.clone()))
                }
                _ => None,
            })
            .collect())
    }

    async fn cached_channel_roster(&self, team: &str, channel: &str) -> Option<Arc<Roster>> {
        lookup(&self.mention_cache.channels, channel, async {
            match self.channel_roster_candidates(team, channel).await {
                Err(error) if offline_roster(&error) => Ok((Roster::Offline, MENTION_RETRY)),
                result => result,
            }
        })
        .await
        .ok()
        .flatten()
    }

    async fn channel_roster_candidates(
        &self,
        team: &str,
        channel: &str,
    ) -> Result<(Roster, Duration)> {
        let mut ttl = MENTION_CACHE_TTL;
        let members = match self.remote.channel_members(team, channel).await {
            Err(error) if missing_graph_scope(&error) => {
                // Standard threads may list only subscribers. Only a known
                // standard channel inherits the full parent team roster.
                let standard = self.store.channel(channel)?.is_some_and(|record| {
                    record
                        .membership_type
                        .as_deref()
                        .is_some_and(|kind| kind.eq_ignore_ascii_case("standard"))
                });
                let parent = if standard {
                    self.store.verified_team_thread_id(team)?
                } else {
                    None
                };
                if let Some(parent) = parent.as_deref().filter(|id| *id != channel)
                    && let Ok(members) = self.remote.channel_roster(parent).await
                    && !members.is_empty()
                {
                    members
                } else {
                    // A standard channel thread may only contain subscribers.
                    if standard && parent.as_deref() != Some(channel) {
                        ttl = MENTION_RETRY;
                    }
                    self.remote.channel_roster(channel).await?
                }
            }
            result => result?,
        };

        // A failed profile lookup needn't hide a confirmed member whose
        // name we already know from another conversation.
        let unnamed: Vec<_> = members
            .iter()
            .filter(|member| !has_member_name(member))
            .filter_map(|member| member.user_id.clone())
            .collect();
        let names = self.store.display_names(&unnamed).unwrap_or_default();
        let count = members.len();
        let people: Vec<_> = members
            .into_iter()
            .filter_map(|member| channel_person(member, &names))
            .collect();
        if people.len() < count {
            ttl = MENTION_RETRY;
        }
        Ok((Roster::Members(people), ttl))
    }

    async fn channel_candidates(
        &self,
        team: &str,
        channel: &str,
        query: &str,
        me: &str,
        limit: usize,
        ChannelSources {
            tags,
            roster,
            apps,
            complete,
        }: ChannelSources,
    ) -> Result<Vec<MentionCandidate>> {
        let mut bots: Vec<_> = apps.iter().filter_map(bot_candidate).collect();
        let mut bot_ids = HashSet::new();
        let mut recent = Vec::new();
        for person in self.local_people(channel)? {
            if !is_bot_id(&person.user_id) {
                recent.push(MentionCandidate::Person(person));
            } else if bot_ids.insert(person.user_id.clone())
                && !apps.iter().any(|app| app.has_bot(&person.user_id))
            {
                bots.push(MentionCandidate::Bot {
                    bot_id: bot_guid(&person.user_id).to_owned(),
                    app_id: String::new(),
                    name: person.display_name,
                    description: None,
                    icon_url: None,
                });
            }
        }
        // Recent authors give us ordering, not membership. Only use them as a fallback offline.
        let order: HashMap<_, _> = recent
            .iter()
            .enumerate()
            .rev()
            .filter_map(|(index, candidate)| {
                let MentionCandidate::Person(person) = candidate else {
                    return None;
                };
                Some((person.user_id.as_str(), index))
            })
            .collect();
        let people: &[_] = match roster.as_deref() {
            Some(Roster::Members(people)) => people,
            Some(Roster::Offline) => &recent,
            None => &[],
        };
        let mut seen = HashSet::from([me]);
        let mut matches: Vec<_> = people
            .iter()
            .chain(&bots)
            .filter_map(|candidate| {
                let tier = match_tier(candidate, query)?;
                let position = match candidate {
                    MentionCandidate::Person(person) => {
                        if !seen.insert(&person.user_id) {
                            return None;
                        }
                        order
                            .get(person.user_id.as_str())
                            .copied()
                            .unwrap_or(usize::MAX)
                    }
                    _ => usize::MAX,
                };
                Some(((tier, position), candidate))
            })
            .collect();
        matches.sort_by_key(|(score, _)| *score);
        // Like Teams: `@` alone lists people only. Typed text adds the team and the channel, then
        // the tags, below the people and each with room of its own.
        let (scope, tags) = if query.is_empty() {
            (Vec::new(), Vec::new())
        } else {
            let scope: Vec<_> = self
                .scope_entries(channel, team)?
                .filter(|candidate| candidate.matches(query))
                .collect();
            let mut tags: Vec<_> = tags
                .into_iter()
                .map(tag_candidate)
                .filter_map(|tag| {
                    let tier = match_tier(&tag, query)?;
                    let inexact = u8::from(tag.display_name().to_lowercase() != query);
                    Some(((inexact, tier), tag))
                })
                .collect();
            tags.sort_by_key(|(score, _)| *score);
            tags.truncate(limit);
            (scope, tags)
        };
        // Graph can match a mail nickname or UPN absent from the roster.
        // Use directory hits only as a filter on confirmed channel members. A channel or team
        // found only by its keyword (`@tea`) leaves the lookup to run.
        let named_scope = scope
            .iter()
            .any(|candidate| match_tier(candidate, query).is_some());
        if complete
            && matches.is_empty()
            && !named_scope
            && tags.is_empty()
            && limit > 0
            && query.chars().count() >= DIRECTORY_MIN_QUERY_CHARS
            && let Some(Roster::Members(confirmed)) = roster.as_deref()
            && !confirmed.is_empty()
            && let Ok(users) = self.search_people(query).await
        {
            let ids: HashSet<_> = users.iter().map(|user| user.id.as_str()).collect();
            return Ok(confirmed.iter().filter(|candidate| {
                matches!(candidate, MentionCandidate::Person(p) if ids.contains(p.user_id.as_str()) && seen.insert(&p.user_id))
            }).take(limit).cloned().chain(scope).collect());
        }
        Ok(matches
            .into_iter()
            .take(limit)
            .map(|(_, candidate)| candidate.clone())
            .chain(scope)
            .chain(tags.into_iter().map(|(_, tag)| tag))
            .collect())
    }

    /// The `@` picker shows the known list at once; `refresh_chat_apps` keeps it current.
    /// Only a chat without a list yet waits for the lookup.
    async fn mentionable_apps(&self, chat_id: &str) -> Vec<ChatApp> {
        if chat_id == NOTES_CHAT_ID {
            return Vec::new();
        }
        if let Some(apps) = locked(&self.chat_apps).get(chat_id).cloned() {
            return apps;
        }
        self.read_chat_apps(chat_id).await;
        locked(&self.chat_apps)
            .get(chat_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Reads a chat's apps again once they are due, so an app added to the chat shows up.
    /// The composer starts it in the background when the `@` picker opens. True when the list changed.
    pub async fn refresh_chat_apps(&self, chat_id: &str) -> bool {
        chat_id != NOTES_CHAT_ID
            && matches!(self.resolve_stored(chat_id), Ok(Conversation::Chat))
            && self.read_chat_apps(chat_id).await
    }

    /// The `@` picker offers a removed agent no longer, and asks for the apps of the chat anew.
    pub(crate) fn forget_chat_app(&self, chat_id: &str, bot_id: &str) {
        locked(&self.chat_apps_due).remove(chat_id);
        if let Some(apps) = locked(&self.chat_apps).get_mut(chat_id) {
            apps.retain(|app| {
                !app.bot_ids
                    .iter()
                    .any(|known| bare_bot_id(known).eq_ignore_ascii_case(bare_bot_id(bot_id)))
            });
        }
    }

    /// A failed or slow lookup keeps the last known list and is tried again sooner. True when the list changed.
    async fn read_chat_apps(&self, chat_id: &str) -> bool {
        let slot = locked(&self.chat_apps_due)
            .entry(chat_id.to_owned())
            .or_default()
            .clone();
        // Held during the lookup: a caller that comes meanwhile waits for the same answer instead of asking again.
        let mut due = slot.lock().await;
        if due.is_some_and(|due| due > tokio::time::Instant::now()) {
            return false;
        }
        let deadline = tokio::time::Instant::now() + CHAT_APPS_TIMEOUT;
        let lookup = tokio::time::timeout_at(deadline, self.remote.chat_apps(chat_id));
        let (wait, changed) = match lookup.await {
            Ok(Ok(mut apps)) => {
                let complete = self.add_member_apps(chat_id, &mut apps, deadline).await;
                let previous = locked(&self.chat_apps).insert(chat_id.to_owned(), apps.clone());
                let wait = if complete {
                    CHAT_APPS_TTL
                } else {
                    CHAT_APPS_RETRY
                };
                (wait, previous.as_ref() != Some(&apps))
            }
            _ => (CHAT_APPS_RETRY, false),
        };
        *due = Some(tokio::time::Instant::now() + wait);
        changed
    }

    /// A bot member can be missing from the chat's app list; the user's own apps may know it.
    /// False when they could not be read in time, so the chat's list is read again sooner.
    async fn add_member_apps(
        &self,
        chat_id: &str,
        apps: &mut Vec<ChatApp>,
        deadline: tokio::time::Instant,
    ) -> bool {
        let unmatched: Vec<String> = self
            .local_people(chat_id)
            .unwrap_or_default()
            .into_iter()
            .map(|person| person.user_id)
            .filter(|user_id| is_bot_id(user_id) && !apps.iter().any(|app| app.has_bot(user_id)))
            .collect();
        if unmatched.is_empty() {
            return true;
        }
        let Ok(Ok(user_apps)) = tokio::time::timeout_at(deadline, self.user_apps()).await else {
            return false;
        };
        apps.extend(
            user_apps
                .iter()
                .filter(|app| unmatched.iter().any(|bot_id| app.has_bot(bot_id)))
                .cloned(),
        );
        true
    }

    /// A stored message does not keep the app id of a bot mention, and Teams sends it.
    pub(crate) async fn with_bot_app_ids(
        &self,
        chat_id: &str,
        mentions: &[MentionInput],
    ) -> Vec<MentionInput> {
        let mut mentions = mentions.to_vec();
        if mentions
            .iter()
            .any(|mention| matches!(mention.target, MentionTarget::Bot { app_id: None, .. }))
        {
            // An agent added since the list was read is found once it is due again.
            self.refresh_chat_apps(chat_id).await;
        }
        for mention in &mut mentions {
            if let MentionTarget::Bot { bot_id, app_id } = &mut mention.target
                && app_id.is_none()
            {
                *app_id = self
                    .mentionable_apps(chat_id)
                    .await
                    .into_iter()
                    .find(|app| app.has_bot(bot_id))
                    .map(|app| app.app_id);
            }
        }
        mentions
    }

    /// An edited channel post goes to the chat service, which has its own team and tag ids.
    pub(crate) fn with_chatsvc_ids(&self, mentions: &[MentionInput]) -> Result<Vec<MentionInput>> {
        let mut mentions = mentions.to_vec();
        for mention in &mut mentions {
            match &mut mention.target {
                MentionTarget::Team { team_id } if !team_id.starts_with("19:") => {
                    if let Some(thread) = self.store.verified_team_thread_id(team_id)? {
                        *team_id = thread;
                    }
                }
                MentionTarget::Tag { tag_id } => {
                    if let Some(tag) = crate::teams_quote::chatsvc_tag_id(tag_id) {
                        *tag_id = tag;
                    }
                }
                _ => {}
            }
        }
        Ok(mentions)
    }

    /// The way back: a scheduled post that is sent at once goes to Graph.
    pub async fn with_graph_ids(
        &self,
        conversation_id: &str,
        mentions: &[MentionInput],
    ) -> Result<Vec<MentionInput>> {
        let mut mentions = mentions.to_vec();
        if self.store.channel(conversation_id)?.is_none() {
            return Ok(mentions);
        }
        let Conversation::Channel { team_id: owner } = self.resolve_stored(conversation_id)? else {
            return Ok(mentions);
        };
        for mention in &mut mentions {
            match &mut mention.target {
                MentionTarget::Team { team_id } if team_id.starts_with("19:") => {
                    *team_id = owner.clone();
                }
                MentionTarget::Tag { tag_id }
                    if crate::teams_quote::chatsvc_tag_id(tag_id).is_none() =>
                {
                    let tenant = self.my_tenant_id().await?;
                    *tag_id = graph_tag_id(&tenant, &owner, tag_id);
                }
                _ => {}
            }
        }
        Ok(mentions)
    }

    fn local_people(&self, conversation_id: &str) -> Result<Vec<PersonCandidate>> {
        let member = |user_id: &str, display_name: &str| PersonCandidate {
            user_id: user_id.to_owned(),
            display_name: display_name.to_owned(),
            mail: None,
            job_title: None,
            source: PersonSource::Member,
        };
        if let Some(chat) = self.store.chat(conversation_id)? {
            let mut people: Vec<PersonCandidate> = (chat.members.iter())
                .chain(&chat.bots)
                .filter_map(|record| Some(member(record.user_id.as_deref()?, &record.display_name)))
                .collect();
            let unnamed = |person: &PersonCandidate| is_unnamed(&person.display_name);
            // The chat list leaves out a member the directory has no profile for, such as a
            // person of another organization. The roster has them, their messages have the name.
            let unlisted = unlisted_ids(self.service_roster(conversation_id), &chat.members);
            let nameless = people.iter().filter(|person| unnamed(person));
            let wanted: Vec<String> = nameless
                .map(|person| person.user_id.clone())
                .chain(unlisted.iter().cloned())
                .collect();
            let names = self.store.display_names(&wanted).unwrap_or_default();
            for person in people.iter_mut().filter(|person| unnamed(person)) {
                if let Some(name) = names.get(&person.user_id) {
                    person.display_name = name.clone();
                }
            }
            people.extend(
                unlisted
                    .iter()
                    .filter_map(|user_id| Some(member(user_id, names.get(user_id)?))),
            );
            return Ok(people);
        }
        let mut recent = self
            .store
            .messages(conversation_id, None, RECENT_SENDERS_SCANNED)?;
        recent.reverse();
        Ok(recent
            .iter()
            .filter_map(|record| {
                Some(member(
                    record.sender_id.as_deref()?,
                    record.sender_name.as_deref()?,
                ))
            })
            .collect())
    }

    fn scope_entries(
        &self,
        channel_id: &str,
        team_id: &str,
    ) -> Result<impl Iterator<Item = MentionCandidate> + use<R>> {
        let channel = self.store.channel(channel_id)?;
        // Teams offers the team only in a standard channel.
        let kind = channel
            .as_ref()
            .and_then(|channel| channel.membership_type.as_deref());
        let team = if ChannelKind::from_membership_type(kind) == ChannelKind::Standard {
            self.store.team(team_id)?
        } else {
            None
        };
        let team = team.map(|team| MentionCandidate::Team {
            team_id: team.id,
            name: team.name,
        });
        let channel = channel.map(|channel| MentionCandidate::Channel {
            channel_id: channel.id,
            name: channel.name,
        });
        Ok(team.into_iter().chain(channel))
    }

    fn directory_lock(&self) -> std::sync::MutexGuard<'_, DirectoryCache> {
        self.directory_cache
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

// A denied or malformed roster must never reintroduce former members.
fn offline_roster(error: &Error) -> bool {
    matches!(
        error,
        Error::Graph(graph::Error::Session(
            session::Error::NoBrowser { .. } | session::Error::Api { status: 0, .. }
        ))
    )
}

fn has_member_name(member: &graph::Member) -> bool {
    member
        .display_name
        .as_deref()
        .is_some_and(|name| !matches!(name.trim(), "" | "?" | store::UNKNOWN_USER_NAME))
}

fn channel_person(
    mut member: graph::Member,
    names: &HashMap<String, String>,
) -> Option<MentionCandidate> {
    if !has_member_name(&member) {
        member.display_name = names.get(member.user_id.as_ref()?).cloned();
    }
    if !has_member_name(&member) || is_bot_id(member.user_id.as_ref()?) {
        return None;
    }
    Some(MentionCandidate::Person(PersonCandidate {
        user_id: member.user_id?,
        display_name: member.display_name.filter(|name| !name.trim().is_empty())?,
        mail: member.email,
        job_title: None,
        source: PersonSource::Member,
    }))
}

/// The roster ids that are not among the stored members.
pub(crate) fn unlisted_ids(
    roster_user_ids: Vec<String>,
    members: &[store::MemberRecord],
) -> Vec<String> {
    roster_user_ids
        .into_iter()
        .filter(|user_id| {
            !members
                .iter()
                .any(|record| record.user_id.as_deref() == Some(user_id))
        })
        .collect()
}

/// `None` for an app without a bot, such as one that only adds a tab.
fn bot_candidate(app: &ChatApp) -> Option<MentionCandidate> {
    Some(MentionCandidate::Bot {
        bot_id: bot_guid(app.bot_ids.first()?).to_owned(),
        app_id: app.app_id.clone(),
        name: app.name.clone(),
        description: app.short_description.clone(),
        icon_url: app.icon_url.clone(),
    })
}

fn tag_candidate(tag: Tag) -> MentionCandidate {
    MentionCandidate::Tag {
        tag_id: tag.id,
        name: tag.display_name,
        member_count: tag.member_count,
    }
}

/// A directory hit without an email address is left out of a name search: a tenant's separate
/// admin account "Ada Example (Admin)" has none, and Teams lists only the person's own account.
fn has_mail_address(user: &User) -> bool {
    user.mail
        .as_deref()
        .is_some_and(|mail| !mail.trim().is_empty())
}

fn directory_person(user: User) -> PersonCandidate {
    PersonCandidate {
        display_name: user
            .display_name
            .or_else(|| user.mail.clone())
            .or(user.user_principal_name)
            .unwrap_or_default(),
        mail: user.mail,
        job_title: user.job_title,
        user_id: user.id,
        source: PersonSource::Directory,
    }
}

/// The directory matched it on a field we do not hold, like the alias "bto"; Teams lists it too.
const DIRECTORY_MATCH_TIER: u8 = 5;

/// Teams offers Everyone up to these sizes: `maxAtMentionEveryoneGroupChatRosterSize` and
/// `maxAtMentionEveryoneMeetingChatRosterSize`.
const MAX_EVERYONE_IN_GROUP: usize = 250;
const MAX_EVERYONE_IN_MEETING: usize = 1000;

/// Teams offers Everyone in group and meeting chats whatever is typed.
pub(crate) fn everyone_entry(
    store: &store::Store,
    conversation_id: &str,
) -> Result<Option<MentionCandidate>> {
    Ok(store
        .chat(conversation_id)?
        .filter(|chat| {
            [
                (GROUP_CHAT_KIND, MAX_EVERYONE_IN_GROUP),
                (MEETING_CHAT_KIND, MAX_EVERYONE_IN_MEETING),
            ]
            .iter()
            .any(|(kind, limit)| {
                chat.kind.eq_ignore_ascii_case(kind) && chat.members.len() <= *limit
            })
        })
        .map(|chat| MentionCandidate::Everyone { chat_id: chat.id }))
}

pub(crate) fn is_unnamed(display_name: &str) -> bool {
    matches!(display_name.trim(), "" | "?" | store::UNKNOWN_USER_NAME)
}

pub(crate) fn normalized(query: &str) -> String {
    query.trim().trim_start_matches('@').trim().to_lowercase()
}

/// Keeps matches only. Best match first, the incoming order breaks ties.
pub(crate) fn ranked(
    candidates: impl Iterator<Item = MentionCandidate>,
    query: &str,
) -> Vec<MentionCandidate> {
    let mut scored: Vec<(u8, MentionCandidate)> = candidates
        .filter_map(|candidate| Some((match_tier(&candidate, query)?, candidate)))
        .collect();
    scored.sort_by_key(|(tier, _)| *tier);
    scored.into_iter().map(|(_, candidate)| candidate).collect()
}

/// `@channel` and `@team` find the current channel and its team whatever their names, as in Teams.
fn keyword_matches(candidate: &MentionCandidate, query: &str) -> bool {
    let keyword = match candidate {
        MentionCandidate::Channel { .. } => "channel",
        MentionCandidate::Team { .. } => "team",
        _ => return false,
    };
    keyword.starts_with(query)
}

fn match_tier(candidate: &MentionCandidate, query: &str) -> Option<u8> {
    if query.is_empty() {
        return Some(0);
    }
    let name = candidate.display_name().to_lowercase();
    if name.starts_with(query) {
        return Some(0);
    }
    if name
        .split(|character: char| !character.is_alphanumeric())
        .any(|word| word.starts_with(query))
    {
        return Some(1);
    }
    if name.contains(query) {
        return Some(2);
    }
    let MentionCandidate::Person(person) = candidate else {
        return None;
    };
    let mail = person.mail.as_deref().map(str::to_lowercase);
    match mail {
        Some(mail) if mail.starts_with(query) => Some(3),
        Some(mail) if mail.contains(query) => Some(4),
        _ => (person.source != PersonSource::Member).then_some(DIRECTORY_MATCH_TIER),
    }
}

fn bare_bot_id(id: &str) -> &str {
    id.strip_prefix("28:").unwrap_or(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn person(user_id: &str, name: &str, mail: Option<&str>) -> MentionCandidate {
        MentionCandidate::Person(PersonCandidate {
            user_id: user_id.to_owned(),
            display_name: name.to_owned(),
            mail: mail.map(str::to_owned),
            job_title: None,
            source: PersonSource::Member,
        })
    }

    fn names(candidates: Vec<MentionCandidate>) -> Vec<String> {
        candidates
            .iter()
            .map(|candidate| candidate.display_name().to_owned())
            .collect()
    }

    #[test]
    fn the_channel_and_the_team_match_their_keywords_while_typing() {
        let channel = MentionCandidate::Channel {
            channel_id: "19:c@thread.tacv2".to_owned(),
            name: "General".to_owned(),
        };
        let team = MentionCandidate::Team {
            team_id: "team-1".to_owned(),
            name: "Squad".to_owned(),
        };
        assert!(channel.matches("@ch") && channel.matches("Channel") && channel.matches("gen"));
        assert!(team.matches("tea") && team.matches("squ"));
        assert!(!channel.matches("team") && !team.matches("chan"));
        assert!(!person("user-1", "Bob", None).matches("team"));
    }

    #[test]
    fn a_bare_at_keeps_people_and_everyone_in_the_open_list() {
        let tag = MentionCandidate::Tag {
            tag_id: "tag-1".to_owned(),
            name: "Designers".to_owned(),
            member_count: Some(3),
        };
        let channel = MentionCandidate::Channel {
            channel_id: "19:c@thread.tacv2".to_owned(),
            name: "General".to_owned(),
        };
        let team = MentionCandidate::Team {
            team_id: "team-1".to_owned(),
            name: "Squad".to_owned(),
        };
        let everyone = MentionCandidate::Everyone {
            chat_id: "19:chat@thread.v2".to_owned(),
        };
        // Back to `@` from `@team`: the rows the lookup no longer lists leave at once.
        for query in ["", "@"] {
            assert!(!channel.matches(query) && !team.matches(query) && !tag.matches(query));
            assert!(person("user-1", "Bob", None).matches(query) && everyone.matches(query));
        }
    }

    #[test]
    fn roster_ids_missing_from_the_member_list_are_unlisted() {
        let members = [
            store::MemberRecord {
                user_id: Some("user-ada".to_owned()),
                display_name: "Ada Example".to_owned(),
            },
            store::MemberRecord {
                user_id: None,
                display_name: "Guest".to_owned(),
            },
        ];
        let roster = vec!["user-ada".to_owned(), "user-outside".to_owned()];
        assert_eq!(unlisted_ids(roster, &members), ["user-outside"]);
        assert!(unlisted_ids(Vec::new(), &members).is_empty());
    }

    #[test]
    fn prefix_beats_word_start_beats_contains() {
        let ranked = ranked(
            [
                person("1", "Maria Adams", None),
                person("2", "Madame Curie", None),
                person("3", "Ada Example", None),
                person("4", "Nobody", None),
            ]
            .into_iter(),
            "ada",
        );
        assert_eq!(
            names(ranked),
            ["Ada Example", "Maria Adams", "Madame Curie"]
        );
    }

    #[test]
    fn mail_matches_rank_after_name_matches() {
        let ranked = ranked(
            [
                person("1", "Zed", Some("ada@example.com")),
                person("2", "Ada", None),
            ]
            .into_iter(),
            "ada",
        );
        assert_eq!(names(ranked), ["Ada", "Zed"]);
    }

    #[test]
    fn a_directory_hit_on_the_alias_stays_after_the_name_matches() {
        let MentionCandidate::Person(mut alias_hit) = person("1", "Bogdan Example", None) else {
            unreachable!()
        };
        alias_hit.source = PersonSource::Directory;
        let ranked = ranked(
            [
                MentionCandidate::Person(alias_hit),
                person("2", "Bto Member", None),
                person("3", "Nobody", None),
            ]
            .into_iter(),
            "bto",
        );
        assert_eq!(names(ranked), ["Bto Member", "Bogdan Example"]);
    }

    #[test]
    fn empty_query_keeps_the_incoming_order() {
        let ranked = ranked(
            [person("1", "B", None), person("2", "A", None)].into_iter(),
            "",
        );
        assert_eq!(names(ranked), ["B", "A"]);
    }

    #[tokio::test]
    async fn typing_while_channel_mentions_prefetch_shares_the_pending_lookup() {
        let cache = Lookup::<Vec<u32>>::default();
        let (send, receive) = tokio::sync::oneshot::channel();
        let prefetch = lookup(&cache, "channel", async {
            Ok((vec![receive.await.unwrap()], MENTION_CACHE_TTL))
        });
        let typing = lookup(&cache, "channel", async {
            panic!("duplicate roster request")
        });
        tokio::pin!(prefetch, typing);
        tokio::select! {
            biased;
            _ = &mut prefetch => panic!("prefetch should wait for the roster"),
            _ = &mut typing => panic!("typing should wait for prefetch"),
            _ = std::future::ready(()) => {}
        }
        send.send(42).unwrap();
        let (first, second) = tokio::join!(prefetch, typing);
        let first = first.unwrap().unwrap();
        assert_eq!(first.as_slice(), &[42]);
        assert!(Arc::ptr_eq(&first, &second.unwrap().unwrap()));
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_mention_source_releases_waiters_and_partial_results_expire_early() {
        let cache = Lookup::<u32>::default();
        let (slow, ready) = tokio::join!(
            lookup(&cache, "slow", std::future::pending()),
            lookup(&cache, "ready", async { Ok((42, MENTION_RETRY)) }),
        );
        assert!(slow.is_err());
        assert_eq!(ready.unwrap().as_deref(), Some(&42));
        let entry = cache.lock().unwrap()["ready"].clone();
        assert!(entry.lock().await.expires <= Instant::now() + MENTION_RETRY);
    }

    #[tokio::test]
    async fn failed_mention_lookup_backs_off_then_retries_independently_of_other_teams() {
        let cache = Lookup::<Vec<u32>>::default();
        let unavailable = async { Err(crate::Error::Unsupported("tags")) };
        assert!(lookup(&cache, "one", unavailable).await.is_err());
        assert!(
            lookup(&cache, "one", async { panic!("retried too soon") })
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            lookup(&cache, "two", async { Ok((vec![2], MENTION_CACHE_TTL)) })
                .await
                .unwrap()
                .unwrap()[0],
            2
        );
        let first = cache.lock().unwrap()["one"].clone();
        first.lock().await.expires = Instant::now();
        assert_eq!(
            lookup(&cache, "one", async { Ok((vec![1], MENTION_CACHE_TTL)) })
                .await
                .unwrap()
                .unwrap()[0],
            1
        );
    }

    #[test]
    fn candidates_convert_to_the_matching_mention() {
        let team = MentionCandidate::Team {
            team_id: "t".to_owned(),
            name: "Squad".to_owned(),
        };
        assert_eq!(team.to_mention(), crate::MentionInput::team("t", "Squad"));
        let everyone = MentionCandidate::Everyone {
            chat_id: "19:g".to_owned(),
        };
        assert_eq!(
            everyone.to_mention(),
            crate::MentionInput::everyone("19:g", "Everyone")
        );
        let tag = MentionCandidate::Tag {
            tag_id: "tag-1".to_owned(),
            name: "Design".to_owned(),
            member_count: Some(3),
        };
        assert_eq!(
            tag.to_mention(),
            crate::MentionInput::tag("tag-1", "Design")
        );
    }

    #[test]
    fn everyone_matches_only_text_in_its_name() {
        let everyone = MentionCandidate::Everyone {
            chat_id: "19:g".to_owned(),
        };
        assert!(everyone.matches("ev") && everyone.matches(""));
        assert!(!everyone.matches("ada"));
    }

    #[test]
    fn the_directory_cache_expires_and_is_bounded() {
        let mut cache = DirectoryCache::new();
        cache.put("ada", Vec::new());
        assert!(cache.get("ada").is_some());
        assert!(cache.get("bo").is_none());
        for index in 0..DIRECTORY_CACHE_MAX_QUERIES + 1 {
            cache.put(&format!("q{index}"), Vec::new());
        }
        assert!(cache.entries.len() <= DIRECTORY_CACHE_MAX_QUERIES);
    }
}
