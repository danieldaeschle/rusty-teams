use std::collections::BTreeSet;

use crate::engine::SyncEngine;
use crate::error::Result;
use crate::remote::Remote;
use store::{Store, TeamLayoutRecord};

const META_BLOCKED_CHATS: &str = "copy_blocked_chats";
const META_BLOCKED_CHANNELS: &str = "copy_blocked_channels";

fn stored(store: &Store, key: &str) -> BTreeSet<String> {
    store
        .meta(key)
        .ok()
        .flatten()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save(store: &Store, key: &str, ids: &BTreeSet<String>) -> Result<()> {
    Ok(store.set_meta(key, &serde_json::to_string(ids).unwrap_or_default())?)
}

/// Whether Teams forbids copying out of a conversation, as far as this computer knows.
pub fn copy_blocked(store: &Store, conversation_id: &str) -> bool {
    [META_BLOCKED_CHATS, META_BLOCKED_CHANNELS]
        .iter()
        .any(|key| stored(store, key).contains(conversation_id))
}

/// Every conversation Teams forbids copying out of, as far as this computer knows.
pub fn copy_blocked_conversations(store: &Store) -> BTreeSet<String> {
    let mut blocked = stored(store, META_BLOCKED_CHATS);
    blocked.append(&mut stored(store, META_BLOCKED_CHANNELS));
    blocked
}

/// `answers` has the chats Teams told about; the others keep what is known.
pub(crate) fn save_blocked_chats(store: &Store, answers: &[(String, bool)]) -> Result<()> {
    let known = stored(store, META_BLOCKED_CHATS);
    let mut chats = known.clone();
    for (chat_id, blocked) in answers {
        if *blocked {
            chats.insert(chat_id.clone());
        } else {
            chats.remove(chat_id);
        }
    }
    if chats != known {
        save(store, META_BLOCKED_CHATS, &chats)?;
    }
    Ok(())
}

pub(crate) fn save_blocked_channels(store: &Store, teams: &[TeamLayoutRecord]) -> Result<()> {
    let channels = teams
        .iter()
        .filter(|team| team.copy_blocked)
        .flat_map(|team| &team.channels)
        .map(|channel| channel.channel_id.clone())
        .collect();
    save(store, META_BLOCKED_CHANNELS, &channels)
}

impl<R: Remote> SyncEngine<R> {
    /// Asks Teams whether copying out of a chat is forbidden. Channels come with the list of teams.
    pub async fn refresh_copy_block(&self, chat_id: &str) -> Result<bool> {
        let blocked = self.remote.chat_copy_blocked(chat_id).await?;
        save_blocked_chats(&self.store, &[(chat_id.to_owned(), blocked)])?;
        Ok(blocked)
    }
}
