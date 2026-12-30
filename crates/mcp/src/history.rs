//! Pages of a conversation's messages, going back past what the app has cached.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use store::{MessageRecord, Store};
use tokio::sync::Mutex;
use tokio::time::{Instant, timeout_at};

use crate::policy::ConversationKind;
use crate::source::{SourceError, TeamsSource};

/// Enough for the longest page an agent can ask for, with some loads that add little.
const MAX_LOADS: usize = 8;

const STILL_LOADING: &str = "older messages are still loading, try again";

pub(crate) struct HistoryRequest<'a> {
    pub conversation_id: &'a str,
    pub kind: ConversationKind,
    /// Only messages older than this.
    pub before: Option<DateTime<Utc>>,
    pub limit: usize,
}

/// Oldest first.
pub(crate) struct HistoryPage {
    pub messages: Vec<MessageRecord>,
    pub older_remain: bool,
    /// The page starts before a gap in the cache, so messages can be missing in it.
    pub may_have_gaps: bool,
}

impl HistoryPage {
    fn is_final(&self, request: &HistoryRequest<'_>) -> bool {
        self.messages.len() >= request.limit
            || !self.older_remain
            // Loading goes on at the gap, which can be far from this page.
            || self.may_have_gaps && !self.messages.is_empty()
    }
}

pub(crate) struct HistoryReader<'a> {
    pub source: &'a Arc<dyn TeamsSource>,
    pub store: &'a Store,
    /// One load at a time: a second one from the same place would only repeat the first.
    pub loads: &'a Arc<Mutex<()>>,
    pub deadline: Instant,
}

impl HistoryReader<'_> {
    /// One page, with older messages of a chat loaded from Teams when the cache has too few. When
    /// Teams can't be reached the cached ones are returned; without any, that is an error.
    pub async fn page(&self, request: &HistoryRequest<'_>) -> Result<HistoryPage, String> {
        let mut page = cached_page(self.store, request)?;
        if !self.source.loads_older() {
            page.older_remain &= page.messages.len() >= request.limit;
            return Ok(page);
        }
        if request.kind == ConversationKind::Channel {
            return Ok(page);
        }
        for _ in 0..MAX_LOADS {
            if page.is_final(request) {
                return Ok(page);
            }
            match self.load_older(request.conversation_id).await {
                Ok(true) => page = cached_page(self.store, request)?,
                Err(error) if page.messages.is_empty() => return Err(error),
                // Without this the agent would ask for the same page for ever.
                Ok(false) if page.messages.is_empty() && request.before.is_some() => {
                    return Err("Teams returned no older messages".to_owned());
                }
                Ok(false) | Err(_) => return Ok(page),
            }
        }
        // Only events so far: an empty page without a place to go on from would look like the end.
        if page.messages.is_empty() && page.older_remain && request.before.is_none() {
            return Err(STILL_LOADING.to_owned());
        }
        Ok(page)
    }

    /// Loads the next older page. Returns whether the loaded history moved, so that asking again
    /// can help. A slow download goes on after the deadline: a later call finds its messages.
    async fn load_older(&self, conversation_id: &str) -> Result<bool, String> {
        let state = || self.store.sync_state(conversation_id).map_err(text);
        let before = state()?;
        let still_loading = || STILL_LOADING.to_owned();
        let turn = timeout_at(self.deadline, self.loads.clone().lock_owned())
            .await
            .map_err(|_| still_loading())?;
        if state()? != before {
            return Ok(true);
        }
        let source = self.source.clone();
        let id = conversation_id.to_owned();
        let load = tokio::spawn(async move {
            let _turn = turn;
            source.load_older(id).await
        });
        match timeout_at(self.deadline, load).await {
            Ok(Ok(loaded)) => loaded.map_err(|error| not_loaded(&error))?,
            _ => return Err(still_loading()),
        }
        Ok(state()? != before)
    }
}

/// What the cache has, up to the first gap: messages before it wait until older pages reach them.
fn cached_page(store: &Store, request: &HistoryRequest<'_>) -> Result<HistoryPage, String> {
    let state = store.sync_state(request.conversation_id).map_err(text)?;
    let mut messages = store
        .messages(request.conversation_id, request.before, request.limit + 1)
        .map_err(text)?;
    if request.kind == ConversationKind::Channel {
        // A channel lists its posts by their newest reply, so its cache has no such edge.
        let older_remain = keep_newest(&mut messages, request.limit);
        return Ok(HistoryPage {
            messages,
            older_remain,
            may_have_gaps: false,
        });
    }
    let more_on_server = state.as_ref().is_none_or(|state| state.has_more);
    let edge = state
        .filter(|state| state.has_more)
        .and_then(|state| state.oldest_loaded);
    let may_have_gaps = request
        .before
        .is_some_and(|before| edge.is_some_and(|edge| before < edge));
    if let Some(edge) = edge.filter(|_| !may_have_gaps) {
        messages.retain(|message| message.created_at >= edge);
    }
    let more_cached = keep_newest(&mut messages, request.limit);
    Ok(HistoryPage {
        messages,
        older_remain: more_cached || more_on_server,
        may_have_gaps,
    })
}

/// Whether there were more than `limit`.
pub(crate) fn keep_newest(messages: &mut Vec<MessageRecord>, limit: usize) -> bool {
    let extra = messages.len().saturating_sub(limit);
    messages.drain(..extra);
    extra > 0
}

fn not_loaded(error: &SourceError) -> String {
    format!("older messages could not be loaded: {error}")
}

fn text(error: impl std::fmt::Display) -> String {
    error.to_string()
}
