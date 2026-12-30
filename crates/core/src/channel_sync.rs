use chrono::{DateTime, Duration, Utc};
use graph::Message;
use store::{MessageRecord, SyncState};

use crate::engine::{Delta, SyncEngine, error_status, sorted, thread_records};
use crate::error::{Error, Result};
use crate::mapping::message_record;
use crate::remote::{DeltaPage, Remote};

const MAX_DELTA_AGE_DAYS: i64 = 200;

struct DeltaRun {
    items: Vec<Message>,
    link: Option<String>,
    /// Whether every change was read; otherwise `link` continues at the next page.
    complete: bool,
}

impl<R: Remote> SyncEngine<R> {
    pub(crate) async fn fetch_newer_channel(
        &self,
        team_id: &str,
        channel_id: &str,
        first_page: usize,
    ) -> Result<Delta> {
        let delta = self
            .fetch_newer_channel_graph(team_id, channel_id, first_page)
            .await?;
        self.read_channel_feed(team_id, channel_id, &delta).await;
        self.read_thread_states(channel_id, crate::rc_sync::SYNC_MIN_AGE)
            .await;
        Ok(delta)
    }

    async fn fetch_newer_channel_graph(
        &self,
        team_id: &str,
        channel_id: &str,
        first_page: usize,
    ) -> Result<Delta> {
        let previous = self.store.sync_state(channel_id)?.unwrap_or_default();
        if let Some(link) = previous.delta_link.clone() {
            let start = DeltaStart::Link(link);
            match self.fetch_channel_delta(team_id, channel_id, start).await {
                Ok(delta) => {
                    self.announce(channel_id, !delta.is_empty());
                    return Ok(delta);
                }
                Err(error) if is_invalid_delta(&error) => {
                    self.store.update_sync_state(channel_id, |latest| {
                        if latest.delta_link == previous.delta_link {
                            latest.delta_link = None;
                        }
                    })?;
                }
                // Keep the link for the next sync, but still refresh the first page now so a
                // delta that keeps failing (5xx, 429) does not freeze the channel.
                Err(_) => {}
            }
        }
        // With posts cached this page stands in for the delta: a small one would leave a larger gap
        // below it while the delta keeps failing.
        let page_size = if previous.newest_seen.is_none() {
            first_page
        } else {
            self.config.page_size
        };
        self.refresh_channel_first_page(team_id, channel_id, page_size)
            .await
    }

    async fn refresh_channel_first_page(
        &self,
        team_id: &str,
        channel_id: &str,
        page_size: usize,
    ) -> Result<Delta> {
        let started_at = Utc::now();
        let page = self
            .remote
            .channel_messages(team_id, channel_id, page_size)
            .await?;
        let next_link = page.next_link.clone();
        let mut records = thread_records(channel_id, &page.items);
        let newest_fetched = records.iter().map(|record| record.created_at).max();
        let oldest_fetched = records.iter().map(|record| record.created_at).min();
        self.apply_chat_emotions(channel_id, &mut records).await;
        let mut delta = self.ingest(channel_id, records)?;
        let since = self.store.update_sync_state(channel_id, |latest| {
            let since = bootstrap_start(latest.newest_seen, started_at);
            if latest.newest_seen.is_none() {
                latest.newest_seen = newest_fetched;
                latest.oldest_loaded = oldest_fetched;
                latest.has_more = next_link.is_some();
                latest.older_cursor = next_link;
                latest.delta_link = None;
            }
            since
        })?;
        self.announce(channel_id, !delta.is_empty());
        if let Ok(extra) = self
            .fetch_channel_delta(team_id, channel_id, DeltaStart::Since(since))
            .await
        {
            self.announce(channel_id, !extra.is_empty());
            delta.merge(extra);
        }
        Ok(delta)
    }

    async fn fetch_channel_delta(
        &self,
        team_id: &str,
        channel_id: &str,
        start: DeltaStart,
    ) -> Result<Delta> {
        let run = self.run_delta(team_id, channel_id, start).await?;
        let mut records = self.delta_records(team_id, channel_id, &run.items).await?;
        self.apply_chat_emotions(channel_id, &mut records).await;
        let newest = records.iter().map(|record| record.created_at).max();
        let delta = self.ingest(channel_id, records)?;
        let newest = newest.filter(|_| run.complete);
        self.store.update_sync_state(channel_id, |latest| {
            latest.newest_seen = match (latest.newest_seen, newest) {
                (Some(known), Some(found)) => Some(known.max(found)),
                (known, found) => known.or(found),
            };
            latest.delta_link = run.link;
        })?;
        Ok(delta)
    }

    async fn run_delta(
        &self,
        team_id: &str,
        channel_id: &str,
        start: DeltaStart,
    ) -> Result<DeltaRun> {
        let mut page = match start {
            DeltaStart::Link(link) => self.remote.channel_delta_at(&link).await?,
            DeltaStart::Since(since) => {
                self.remote
                    .channel_delta(team_id, channel_id, Some(since))
                    .await?
            }
        };
        let mut items = Vec::new();
        for _ in 1..self.config.max_delta_pages.max(1) {
            items.append(&mut page.items);
            let DeltaPage {
                next_link: Some(next),
                ..
            } = &page
            else {
                break;
            };
            page = self.remote.channel_delta_at(next).await?;
        }
        items.append(&mut page.items);
        let complete = page.next_link.is_none();
        let link = page.delta_link.or(page.next_link);
        Ok(DeltaRun {
            items,
            link,
            complete,
        })
    }

    async fn delta_records(
        &self,
        team_id: &str,
        channel_id: &str,
        items: &[Message],
    ) -> Result<Vec<MessageRecord>> {
        let mut records: Vec<MessageRecord> = items
            .iter()
            .filter_map(|message| message_record(channel_id, message))
            .collect();
        let root_ids: Vec<String> = items
            .iter()
            .filter(|message| message.reply_to_id.is_none() && !message.is_deleted())
            .filter(|message| message_record(channel_id, message).is_some())
            .map(|message| message.id.clone())
            .collect();
        if !root_ids.is_empty() {
            let listings = self
                .remote
                .channel_replies(team_id, channel_id, &root_ids)
                .await?;
            for listing in listings {
                let replies = match listing {
                    // This thread stays unreadable: failing the delta would stop the channel here.
                    Err(error) if is_refused(&error) => continue,
                    listing => listing?,
                };
                records.extend(
                    replies
                        .iter()
                        .filter_map(|reply| message_record(channel_id, reply)),
                );
            }
        }
        let vanished: Vec<String> = items
            .iter()
            .filter(|message| message.is_deleted() && message_record(channel_id, message).is_none())
            .map(|message| message.id.clone())
            .collect();
        if !vanished.is_empty() {
            let cached = self.store.messages_by_id(channel_id, &vanished)?;
            records.extend(cached.into_values().map(|record| MessageRecord {
                deleted: true,
                body_html: String::new(),
                ..record
            }));
        }
        Ok(records)
    }

    pub(crate) async fn refresh_channel_thread(
        &self,
        team_id: &str,
        channel_id: &str,
        root_id: &str,
    ) -> Result<Delta> {
        let listings = self
            .remote
            .channel_replies(team_id, channel_id, &[root_id.to_owned()])
            .await?;
        let mut records = Vec::new();
        for listing in listings {
            records.extend(
                listing?
                    .iter()
                    .filter_map(|reply| message_record(channel_id, reply)),
            );
        }
        self.apply_chat_emotions(channel_id, &mut records).await;
        self.ingest(channel_id, records)
    }

    pub(crate) async fn load_older_channel(
        &self,
        channel_id: &str,
        state: SyncState,
    ) -> Result<Vec<MessageRecord>> {
        let Some(cursor) = state.older_cursor.as_deref() else {
            self.store.update_sync_state(channel_id, |latest| {
                if latest.older_cursor.is_none() && latest.oldest_loaded == state.oldest_loaded {
                    latest.has_more = false;
                }
            })?;
            return Ok(Vec::new());
        };
        let page = self.remote.channel_messages_at(cursor).await?;
        let mut records = thread_records(channel_id, &page.items);
        self.apply_chat_emotions(channel_id, &mut records).await;
        self.ingest_with(channel_id, records.clone(), true, false)?;
        let page_oldest = records.iter().map(|record| record.created_at).min();
        // Posts past the retention policy were not stored: they are no progress for the reader.
        if let Some(until) = self.store.retention_until(channel_id)? {
            let ids: Vec<String> = (records.iter())
                .map(|record| record.message_id.clone())
                .collect();
            let stored = self.store.messages_by_id(channel_id, &ids)?;
            records.retain_mut(|record| {
                if record.created_at.timestamp_millis() > until {
                    return true;
                }
                match stored.get(&record.message_id) {
                    Some(left) => record.clone_from(left),
                    None => return false,
                }
                true
            });
        }
        // A link back to the same page would be asked for again and again.
        let next_link = page.next_link.filter(|link| link != cursor);
        // A sync that ran meanwhile may have written newer fields; it wins if it moved the cursor.
        self.store.update_sync_state(channel_id, |latest| {
            if latest.older_cursor == state.older_cursor {
                latest.oldest_loaded = [page_oldest, state.oldest_loaded]
                    .into_iter()
                    .flatten()
                    .min();
                latest.has_more = next_link.is_some();
                latest.older_cursor = next_link;
            }
        })?;
        Ok(sorted(records))
    }
}

enum DeltaStart {
    Link(String),
    Since(DateTime<Utc>),
}

/// The service refuses this one request, so asking again cannot help. Not an expired token, a
/// timeout or throttling.
fn is_refused(error: &Error) -> bool {
    error_status(error).is_some_and(|status| matches!(status, 400 | 403 | 404 | 410))
}

/// The stored delta link can no longer be used (rejected/expired token, foreign link, or
/// unsupported delta endpoint), so clearing it and falling back to a first-page refresh is safe.
/// Transient network errors (status 0), an expired token (401), throttling (429) and 5xx keep
/// `delta_link`. A 403 falls back too: the delta can be refused while the message list is readable.
fn is_invalid_delta(error: &Error) -> bool {
    matches!(
        error,
        Error::Unsupported(_) | Error::Graph(graph::Error::ForeignNextLink)
    ) || error_status(error).is_some_and(|status| matches!(status, 400 | 403 | 404 | 410))
}

fn bootstrap_start(newest_seen: Option<DateTime<Utc>>, started_at: DateTime<Utc>) -> DateTime<Utc> {
    let oldest_allowed = started_at - Duration::days(MAX_DELTA_AGE_DAYS);
    newest_seen.unwrap_or(started_at).max(oldest_allowed)
}
