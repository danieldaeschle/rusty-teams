use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::Duration;

use chatsvc::{EventKind, MemberHorizon, MessageEvent, StatusEvent, StatusKind};
use chrono::{DateTime, Utc};
use store::{MessageRecord, ReadHorizonRecord, is_bot_id};

use crate::engine::{Conversation, MEETING_CHAT_KIND, META_USER_ID, SyncEngine};
use crate::error::Result;
use crate::events::CoreEvent;
use crate::member_changes::MemberChanges;
use crate::people::unlisted_ids;
use crate::remote::Remote;

pub const DEFAULT_RECEIPT_DEBOUNCE: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiptReader {
    pub name: String,
    pub at: DateTime<Utc>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReceiptState {
    Sent,
    Read {
        readers: Vec<ReceiptReader>,
        total_others: usize,
    },
    Unknown,
}

impl ReceiptState {
    pub fn read_by_everyone(&self) -> bool {
        matches!(self, Self::Read { readers, total_others } if readers.len() == *total_others)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct OtherMember {
    name: String,
    read_until: DateTime<Utc>,
    read_at: DateTime<Utc>,
}

impl OtherMember {
    fn who_never_read(name: &str) -> Self {
        OtherMember {
            name: name.to_owned(),
            read_until: DateTime::UNIX_EPOCH,
            read_at: DateTime::UNIX_EPOCH,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
struct ConversationReceipts {
    my_user_id: String,
    others: Vec<OtherMember>,
    /// The members this was counted with, to notice that someone left.
    members: Vec<store::MemberRecord>,
}

pub(crate) struct ReceiptCache {
    conversations: Mutex<HashMap<String, Option<ConversationReceipts>>>,
    opened: Mutex<HashSet<String>>,
    pending: Mutex<HashSet<String>>,
    read_from_store: Mutex<HashSet<String>>,
    pub(crate) member_changes: MemberChanges,
    /// The number of the request each chat's read marks come from.
    asked_after: Mutex<HashMap<String, u64>>,
    pub(crate) debounce: Duration,
}

impl Default for ReceiptCache {
    fn default() -> Self {
        ReceiptCache {
            conversations: Mutex::new(HashMap::new()),
            opened: Mutex::new(HashSet::new()),
            pending: Mutex::new(HashSet::new()),
            read_from_store: Mutex::new(HashSet::new()),
            member_changes: MemberChanges::default(),
            asked_after: Mutex::new(HashMap::new()),
            debounce: DEFAULT_RECEIPT_DEBOUNCE,
        }
    }
}

impl ReceiptCache {
    /// The members changed after the read marks were asked for.
    fn is_outdated(&self, conversation_id: &str) -> bool {
        let asked = locked(&self.asked_after).get(conversation_id).copied();
        self.member_changes
            .changed_since(conversation_id, asked.unwrap_or_default())
    }
}

pub(crate) fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn same_user(left: &str, right: &str) -> bool {
    left.eq_ignore_ascii_case(right)
}

fn user_of(member_id: &str) -> &str {
    member_id.rsplit(':').next().unwrap_or(member_id)
}

fn stored_horizon(horizon: MemberHorizon) -> ReadHorizonRecord {
    ReadHorizonRecord {
        member_id: horizon.member_id,
        read_until: horizon.read_until,
        read_at: horizon.read_at,
    }
}

/// Meeting chats have no horizons, yet Teams marks own messages as sent there.
fn sent_only(my_user_id: &str) -> ConversationReceipts {
    ConversationReceipts {
        my_user_id: my_user_id.to_owned(),
        others: Vec::new(),
        members: Vec::new(),
    }
}

/// Everyone who can read the chat but me and the bots, each once, from the horizons and the roster.
fn audience(
    my_user_id: &str,
    horizons: &[ReadHorizonRecord],
    members: &[store::MemberRecord],
) -> Vec<OtherMember> {
    let (bots, people): (Vec<_>, Vec<_>) = horizons
        .iter()
        .filter(|horizon| !same_user(user_of(&horizon.member_id), my_user_id))
        .partition(|horizon| is_bot_id(&horizon.member_id));
    let mut others: Vec<OtherMember> = people
        .iter()
        .map(|horizon| OtherMember {
            name: name_of(user_of(&horizon.member_id), members),
            read_until: horizon.read_until,
            read_at: horizon.read_at.unwrap_or(horizon.read_until),
        })
        .collect();
    others.extend(
        silent_members(my_user_id, &bots, &people, members)
            .map(|member| OtherMember::who_never_read(&member.display_name)),
    );
    others.sort_by(|left, right| left.name.cmp(&right.name));
    others
}

/// The people of the roster without a horizon. A guest can be there without an id: such guests
/// stand for the horizons that match nobody.
fn silent_members<'a>(
    my_user_id: &'a str,
    bots: &'a [&ReadHorizonRecord],
    people: &'a [&ReadHorizonRecord],
    members: &'a [store::MemberRecord],
) -> impl Iterator<Item = &'a store::MemberRecord> {
    let has_horizon = move |user_id: &str| {
        bots.iter()
            .chain(people)
            .any(|horizon| same_user(user_of(&horizon.member_id), user_id))
    };
    let unmatched = people
        .iter()
        .filter(|horizon| !in_roster(horizon, members))
        .count();
    let without_id = members.iter().filter(|member| member.user_id.is_none());
    let known = members.iter().filter(move |member| {
        member.user_id.as_deref().is_some_and(|user_id| {
            !same_user(user_id, my_user_id) && !is_bot_id(user_id) && !has_horizon(user_id)
        })
    });
    known.chain(without_id.skip(unmatched))
}

fn in_roster(horizon: &ReadHorizonRecord, members: &[store::MemberRecord]) -> bool {
    members
        .iter()
        .filter_map(|member| member.user_id.as_deref())
        .any(|user_id| same_user(user_id, user_of(&horizon.member_id)))
}

fn name_of(user_id: &str, members: &[store::MemberRecord]) -> String {
    members
        .iter()
        .find(|member| {
            member
                .user_id
                .as_deref()
                .is_some_and(|known| same_user(known, user_id))
        })
        .map(|member| member.display_name.clone())
        .unwrap_or_default()
}

/// The chat list leaves out members without a profile, such as a person of another
/// organization. They have to read too.
fn with_unlisted_members(
    store: &store::Store,
    service_roster: Vec<String>,
    mut members: Vec<store::MemberRecord>,
) -> Result<Vec<store::MemberRecord>> {
    let unlisted = unlisted_ids(service_roster, &members);
    let mut names = store.display_names(&unlisted)?;
    members.extend(unlisted.into_iter().map(|user_id| store::MemberRecord {
        display_name: names.remove(&user_id).unwrap_or_default(),
        user_id: Some(user_id),
    }));
    Ok(members)
}

/// Who has read a chat, from its stored read marks and members.
fn count_receipts(
    store: &store::Store,
    conversation_id: &str,
    my_user_id: &str,
    service_roster: Vec<String>,
) -> Result<Option<ConversationReceipts>> {
    let chat = store.chat(conversation_id)?.unwrap_or_default();
    let members = with_unlisted_members(store, service_roster, chat.members)?;
    let horizons = store.read_horizons(conversation_id)?;
    Ok(build(my_user_id, &horizons, &members)
        .or_else(|| (chat.kind == MEETING_CHAT_KIND).then(|| sent_only(my_user_id))))
}

/// `None` when the service names nobody but me, as it does with receipts turned off.
fn build(
    my_user_id: &str,
    horizons: &[ReadHorizonRecord],
    members: &[store::MemberRecord],
) -> Option<ConversationReceipts> {
    horizons
        .iter()
        .any(|horizon| !same_user(user_of(&horizon.member_id), my_user_id))
        .then(|| ConversationReceipts {
            my_user_id: my_user_id.to_owned(),
            others: audience(my_user_id, horizons, members),
            members: members.to_vec(),
        })
}

fn state_of(receipts: &ConversationReceipts, record: &MessageRecord) -> ReceiptState {
    let own = record
        .sender_id
        .as_deref()
        .is_some_and(|sender| same_user(sender, &receipts.my_user_id));
    if !own || record.deleted {
        return ReceiptState::Unknown;
    }
    let mut readers: Vec<ReceiptReader> = receipts
        .others
        .iter()
        .filter(|member| member.read_until >= record.created_at)
        .map(|member| ReceiptReader {
            name: member.name.clone(),
            at: member.read_at,
        })
        .collect();
    if readers.is_empty() {
        return ReceiptState::Sent;
    }
    readers.sort_by(|left, right| {
        left.at
            .cmp(&right.at)
            .then_with(|| left.name.cmp(&right.name))
    });
    ReceiptState::Read {
        readers,
        total_others: receipts.others.len(),
    }
}

impl<R: Remote> SyncEngine<R> {
    pub fn with_receipt_debounce(mut self, debounce: Duration) -> Self {
        self.receipts.debounce = debounce;
        self
    }

    /// Own messages in chats only. Unknown for others' messages, channels, deleted messages and disabled receipts.
    pub fn receipt_state(&self, conversation_id: &str, message_id: &str) -> ReceiptState {
        let record = self
            .store
            .messages_by_id(conversation_id, &[message_id.to_owned()])
            .ok()
            .and_then(|mut found| found.remove(message_id));
        record.map_or(ReceiptState::Unknown, |record| {
            self.receipt_state_for(&record)
        })
    }

    /// Memory first; the stored horizons of a chat are read once per session, so receipts show before the refresh.
    pub fn receipt_state_for(&self, record: &MessageRecord) -> ReceiptState {
        self.load_stored_receipts(&record.conversation_id);
        let conversations = locked(&self.receipts.conversations);
        match conversations.get(&record.conversation_id) {
            Some(Some(receipts)) => state_of(receipts, record),
            _ => ReceiptState::Unknown,
        }
    }

    fn load_stored_receipts(&self, conversation_id: &str) {
        if !locked(&self.receipts.read_from_store).insert(conversation_id.to_owned()) {
            return;
        }
        if locked(&self.receipts.conversations).contains_key(conversation_id) {
            return;
        }
        let has_horizons = self
            .store
            .read_horizons(conversation_id)
            .is_ok_and(|horizons| !horizons.is_empty());
        if has_horizons {
            let _ = self.recount_receipts(conversation_id);
        }
    }

    /// Call when a chat opens. Channels are skipped.
    pub async fn refresh_receipts(&self, conversation_id: &str) -> Result<()> {
        locked(&self.receipts.opened).insert(conversation_id.to_owned());
        if matches!(
            self.resolve(conversation_id).await?,
            Conversation::Channel { .. }
        ) {
            return Ok(());
        }
        self.fetch_receipts(conversation_id).await
    }

    async fn fetch_receipts(&self, conversation_id: &str) -> Result<()> {
        self.my_user_id().await?;
        let asked = self.receipts.member_changes.ask();
        let horizons: Vec<ReadHorizonRecord> = self
            .remote
            .consumption_horizons(conversation_id)
            .await?
            .into_iter()
            .map(stored_horizon)
            .collect();
        if self.store_read_marks(conversation_id, &horizons, asked)? {
            self.update_receipts(conversation_id)?;
        }
        Ok(())
    }

    /// False when the stored marks were asked for later than these.
    fn store_read_marks(
        &self,
        conversation_id: &str,
        horizons: &[ReadHorizonRecord],
        asked: u64,
    ) -> Result<bool> {
        let mut asked_after = locked(&self.receipts.asked_after);
        if asked_after
            .get(conversation_id)
            .is_some_and(|stored| *stored > asked)
        {
            return Ok(false);
        }
        self.store.set_read_horizons(conversation_id, horizons)?;
        locked(&self.receipts.read_from_store).insert(conversation_id.to_owned());
        asked_after.insert(conversation_id.to_owned(), asked);
        Ok(true)
    }

    /// True when the count changed.
    fn update_receipts(&self, conversation_id: &str) -> Result<bool> {
        let changed = self.recount_receipts(conversation_id)?;
        if changed {
            let _ = self.events.send(CoreEvent::ReceiptsChanged {
                conversation_id: conversation_id.to_owned(),
            });
        }
        Ok(changed)
    }

    fn recount_receipts(&self, conversation_id: &str) -> Result<bool> {
        let Some(my_user_id) = self.store.meta(META_USER_ID)? else {
            return Ok(false);
        };
        // Locked before the store is read, so an older count never replaces a newer one.
        let mut conversations = locked(&self.receipts.conversations);
        let fresh = count_receipts(
            &self.store,
            conversation_id,
            &my_user_id,
            self.service_roster(conversation_id),
        )?;
        let previous = conversations.insert(conversation_id.to_owned(), fresh.clone());
        if let Some(Some(previous)) = &previous
            && let Some(fresh) = &fresh
            && previous.members != fresh.members
        {
            self.receipts.member_changes.note(conversation_id);
        }
        Ok(previous.is_none_or(|previous| previous != fresh))
    }

    /// Calls within the debounce window return at once, the first call does the single refresh.
    pub async fn refresh_receipts_debounced(&self, conversation_id: &str) -> Result<()> {
        let Some(guard) = PendingReceiptGuard::claim(&self.receipts.pending, conversation_id)
        else {
            return Ok(());
        };
        tokio::time::sleep(self.receipts.debounce).await;
        drop(guard);
        self.refresh_listed_receipts(conversation_id).await
    }

    /// Skips hidden and removed chats: looking those up would bring them back.
    async fn refresh_listed_receipts(&self, conversation_id: &str) -> Result<()> {
        if self.store.chat(conversation_id)?.is_none() {
            return Ok(());
        }
        self.fetch_receipts(conversation_id).await
    }

    /// Only conversations opened before are refreshed. Opening a chat fetches anyway.
    pub async fn handle_receipt_event(&self, event: &MessageEvent) {
        if event.kind != EventKind::ReadReceipt {
            return;
        }
        let Some(conversation_id) = event.conversation_id.as_deref() else {
            return;
        };
        self.refresh_opened_receipts(conversation_id).await;
    }

    async fn refresh_opened_receipts(&self, conversation_id: &str) {
        if locked(&self.receipts.conversations).contains_key(conversation_id) {
            let _ = self.refresh_receipts_debounced(conversation_id).await;
        }
    }

    /// The stored members count at once, also when the fetch of the read marks fails.
    pub(crate) async fn refresh_receipts_for_new_members(&self, conversation_id: &str) {
        self.recount_opened_chat(conversation_id);
        self.refresh_opened_receipts(conversation_id).await;
    }

    pub(crate) fn opened_since_start(&self, conversation_id: &str) -> bool {
        locked(&self.receipts.opened).contains(conversation_id)
    }

    pub fn recount_opened_chat(&self, conversation_id: &str) {
        if locked(&self.receipts.conversations).contains_key(conversation_id) {
            let _ = self.update_receipts(conversation_id);
        }
    }

    /// Only the service knows whose read marks still count, so chats with other members ask
    /// again, at every sync until an answer came.
    pub(crate) async fn refresh_receipts_of_changed_chats(&self) {
        for conversation_id in self.opened_conversations() {
            let _ = self.update_receipts(&conversation_id);
            if self.receipts.is_outdated(&conversation_id) {
                let _ = self.refresh_listed_receipts(&conversation_id).await;
            }
        }
    }

    /// Without the hidden and removed chats, whose members are no longer stored.
    fn opened_conversations(&self) -> Vec<String> {
        let mut opened: Vec<String> = locked(&self.receipts.conversations)
            .keys()
            .cloned()
            .collect();
        opened.retain(|conversation_id| !matches!(self.store.chat(conversation_id), Ok(None)));
        opened
    }

    /// Refetches every known conversation after a reconnect or lost messages.
    pub async fn handle_receipt_status(&self, status: &StatusEvent) {
        if !matches!(status.kind, StatusKind::Connected | StatusKind::MessageLoss) {
            return;
        }
        for conversation_id in self.opened_conversations() {
            let _ = self.refresh_listed_receipts(&conversation_id).await;
        }
    }
}

struct PendingReceiptGuard<'a> {
    pending: &'a Mutex<HashSet<String>>,
    conversation_id: String,
}

impl<'a> PendingReceiptGuard<'a> {
    fn claim(pending: &'a Mutex<HashSet<String>>, conversation_id: &str) -> Option<Self> {
        locked(pending)
            .insert(conversation_id.to_owned())
            .then(|| PendingReceiptGuard {
                pending,
                conversation_id: conversation_id.to_owned(),
            })
    }
}

impl Drop for PendingReceiptGuard<'_> {
    fn drop(&mut self) {
        locked(self.pending).remove(&self.conversation_id);
    }
}

#[cfg(test)]
mod tests {
    use super::count_receipts;

    const CHAT: &str = "19:unlisted-reader@thread.v2";

    /// How many others count when Ada, Bob and a guest have a read mark.
    fn others(listed: &[&str], service_roster: &[&str]) -> usize {
        let store = store::Store::open_in_memory().unwrap();
        let member = |user_id: &&str| store::MemberRecord {
            user_id: Some((*user_id).to_owned()),
            display_name: (*user_id).to_owned(),
        };
        let chat = store::ChatRecord {
            id: CHAT.to_owned(),
            kind: "group".to_owned(),
            members: listed.iter().map(member).collect(),
            ..Default::default()
        };
        store.upsert_chats(&[chat]).unwrap();
        let marks = ["8:orgid:ada", "8:orgid:bob", "8:teamsvisitor:guest"];
        let marks = marks.map(|member_id| store::ReadHorizonRecord {
            member_id: member_id.to_owned(),
            read_until: chrono::DateTime::UNIX_EPOCH,
            read_at: None,
        });
        store.set_read_horizons(CHAT, &marks).unwrap();
        let roster = service_roster.iter().map(|id| (*id).to_owned()).collect();
        let receipts = count_receipts(&store, CHAT, "me", roster).unwrap();
        receipts.unwrap().others.len()
    }

    #[test]
    fn everyone_the_service_or_the_chat_list_names_has_to_read() {
        // The chat list leaves out Ada and Cy, who have no profile. Cy never opened the chat.
        assert_eq!(others(&["me", "bob"], &["me", "bob", "ada", "cy"]), 4);
        // Just added by me, the service roster is older.
        assert_eq!(others(&["me", "bob", "cy"], &["me", "bob"]), 4);
        // A new member can have a read mark before any list names them.
        assert_eq!(others(&["me", "bob"], &["me", "bob"]), 3);
    }
}
