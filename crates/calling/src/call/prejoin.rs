use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use chatsvc::TrouterCallback;
use serde_json::Value;
use tokio::sync::{mpsc, watch};

use super::recovery::Recovery;
use super::teardown::{RemoteCall, poll_broker};
use crate::CallEngine;
use crate::roster::{MeetingRole, Member, Roster, snapshot_is_partial};
use crate::signaling::{LeaveReason, MeetingTarget, Signaling, routed_url};
use crate::timeline::Timeline;
use crate::trouter_events::{CallEvent, classify, decode_body};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Attendance {
    /// Prejoin counts other people for its label and automatic mute threshold.
    pub count: usize,
    pub people: Vec<Attendee>,
    pub joined_elsewhere: Option<Attendee>,
    pub lobby: Lobby,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Lobby {
    pub count: usize,
    pub people: Vec<Attendee>,
}

// A count-only change can arrive before the corresponding admission or
// departure. Don't restore old names on the next unrelated roster delta.
#[derive(Default)]
pub(super) struct LobbyState {
    sequence: Option<u64>,
    count: usize,
    listed: std::collections::BTreeMap<String, u64>,
    // Waiting intervals that ended since the last authoritative total.
    // Only a guest present at the time of a delayed total can reduce it.
    departed: Vec<(u64, u64)>,
    cleared_at: Option<u64>,
}

impl LobbyState {
    pub(super) fn update(
        &mut self,
        roster: &Roster,
        body: &Value,
        full: bool,
        own_mri: &str,
    ) -> Lobby {
        let sequence = body["sequenceNumber"].as_u64();
        let current = sequence
            .zip(self.sequence)
            .is_none_or(|(next, last)| next >= last);
        let reported = body["participantCounts"]["lobbyParticipants"]
            .as_u64()
            .filter(|_| current)
            .and_then(|n| usize::try_from(n).ok());
        if full && current {
            self.cleared_at = None;
        }
        if reported == Some(0) {
            self.cleared_at = sequence.or(self.sequence);
        }
        let waiting = roster.members().iter().filter(|m| {
            m.in_lobby
                && !m.mri.eq_ignore_ascii_case(own_mri)
                && !m.mri.starts_with("28:")
                && self
                    .cleared_at
                    .is_none_or(|floor| m.lobby_confirmed_at > floor)
        });
        // A name that fills a previously anonymous place was already
        // counted, even if the endpoint first appears at a later sequence.
        let mut anonymous = self.count.saturating_sub(self.listed.len());
        let listed: std::collections::BTreeMap<_, _> = waiting
            .clone()
            .map(|m| {
                let since = self.listed.get(&m.mri).copied().unwrap_or_else(|| {
                    if anonymous > 0 {
                        anonymous -= 1;
                        self.sequence.unwrap_or_default().min(m.lobby_since)
                    } else {
                        m.lobby_since
                    }
                });
                (m.mri.clone(), since)
            })
            .collect();
        let mut removed = 0;
        let mut pending = self.listed.len().saturating_sub(self.count);
        let mut uncovered = 0;
        for (mri, since) in &self.listed {
            if !listed.contains_key(mri) {
                removed += 1;
                // Only a member already present at the reduction could be
                // the missing guest. A newer arrival leaving always counts.
                if pending > 0 && self.sequence.is_some_and(|seq| *since <= seq) {
                    pending -= 1;
                    continue;
                }
                uncovered += 1;
                if let Some(end) = sequence
                    && current
                    && reported.is_none()
                    && !full
                {
                    self.departed.push((*since, end));
                }
            }
        }
        let added = listed.len() + removed - self.listed.len();
        if let Some(count) = reported {
            // A delayed total cannot cover arrivals that happened after it.
            let later = listed
                .values()
                .filter(|since| sequence.is_some_and(|seq| **since > seq))
                .count();
            let left = self
                .departed
                .iter()
                .filter(|(start, end)| sequence.is_some_and(|seq| *start <= seq && seq < *end))
                .count();
            self.count = count.saturating_sub(left).saturating_add(later);
        } else if full && current {
            self.count = listed.len();
        } else if current {
            // Apply removals already covered by a drop before counting new
            // arrivals. Names can also fill in a previously anonymous total.
            self.count = self.count.saturating_sub(uncovered);
            if added > 0 {
                self.count = self.count.max(listed.len().saturating_sub(pending));
            }
        }
        // A guest joining does not invalidate another guest's delayed departure.
        // Only an authoritative total or snapshot covers the entire lobby.
        if current && (reported.is_some() || full) {
            self.sequence = sequence.or(self.sequence);
            self.departed
                .retain(|(_, end)| sequence.is_some_and(|seq| *end > seq));
        }
        self.listed = listed;
        let mut lobby = Lobby {
            count: self.count,
            people: Vec::new(),
        };
        if self.listed.len() <= self.count {
            for member in waiting {
                if member.display_name.trim().is_empty() {
                    continue;
                }
                lobby.people.push(Attendee {
                    user_id: member.mri.strip_prefix("8:orgid:").map(str::to_owned),
                    name: member.display_name.clone(),
                });
            }
        }
        lobby
    }
}

impl Attendance {
    /// The banner describes everyone in the meeting, including this account
    /// if another device is already connected. Keep the shared preview intact.
    pub fn for_banner(mut self: Arc<Self>) -> Arc<Self> {
        if self.joined_elsewhere.is_some() {
            let banner = Arc::make_mut(&mut self);
            if let Some(person) = banner.joined_elsewhere.take() {
                banner.count += 1;
                banner.people.insert(0, person);
            }
        }
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attendee {
    pub user_id: Option<String>,
    pub name: String,
}

#[derive(Default)]
struct PreviewRoster<'a> {
    observer: Option<&'a crate::signaling::Participant>,
    organizer: bool,
    lobby: LobbyState,
    roster: Roster,
    complete: bool,
    // The total before excluding self and bots, and the sequence it covers.
    partial_limit: Option<(usize, u64)>,
    snapshot_sequence: Option<u64>,
    count_sequence: Option<u64>,
    last_count: Option<usize>,
}

impl<'a> PreviewRoster<'a> {
    fn observing(from: &'a crate::signaling::Participant, organizer_id: &str) -> Self {
        Self {
            observer: Some(from),
            organizer: from
                .mri
                .strip_prefix("8:orgid:")
                .is_some_and(|id| !id.is_empty() && id.eq_ignore_ascii_case(organizer_id)),
            roster: Roster::for_preview(&from.endpoint_id),
            ..Default::default()
        }
    }

    fn update(&mut self, body: &Value, snapshot: bool, own_mri: &str) -> Option<Attendance> {
        let sequence = body["sequenceNumber"].as_u64();
        let snapshot = snapshot || body["type"] == "MultiPartyEndpoint";
        // An empty snapshot clears the list; an empty delta names no changes.
        let has_list = body["participants"]
            .as_object()
            .is_some_and(|people| snapshot || !people.is_empty());
        let has_snapshot = snapshot && has_list;
        let full_snapshot = has_snapshot && !snapshot_is_partial(body);
        // A full list can complete a count received at the same sequence.
        let stale_count = sequence
            .zip(self.count_sequence)
            .is_some_and(|(next, last)| next < last || (next == last && !full_snapshot));
        if (!has_list && stale_count)
            || sequence
                .zip(self.snapshot_sequence)
                .is_some_and(|(next, floor)| next <= floor)
        {
            return None;
        }
        if has_snapshot {
            // A sequenced snapshot can retain newer members from queued deltas.
            if full_snapshot && sequence.is_none() {
                self.roster = self.observer.map_or_else(Roster::default, |from| {
                    Roster::for_preview(&from.endpoint_id)
                });
            }
            self.roster.apply_preview_snapshot(body);
            // A partial answer leaves queued names for omitted people valid.
            // Roster checks versions and departures for everyone it listed.
            if full_snapshot {
                self.snapshot_sequence = sequence.or(self.snapshot_sequence);
                // A delayed full list cannot replace a newer headcount.
                self.complete = !stale_count || self.complete;
            }
        } else if !self.roster.apply_preview_delta(body, self.complete) && stale_count {
            return None;
        }

        let counts = &body["participantCounts"];
        let total = counts["totalParticipants"]
            .as_u64()
            .filter(|_| !stale_count)
            .and_then(|n| usize::try_from(n).ok());
        let excluded_member = |member: &Member| {
            member.mri.eq_ignore_ascii_case(own_mri) || member.mri.starts_with("28:")
        };
        let lobby = counts["lobbyParticipants"].as_u64().unwrap_or_default() as usize;
        let preheated = counts["preheatedParticipants"].as_u64().unwrap_or_default() as usize;
        let joined_total = total.map(|n| n.saturating_sub(lobby).saturating_sub(preheated));
        if full_snapshot && !stale_count {
            self.partial_limit = None;
        }
        let arrived_later =
            |member: &Member| sequence.is_some_and(|seq| member.membership_since > seq);
        // One delta only describes the people who changed. Never present its
        // length as the meeting size if we missed the initial roster.
        if let Some(total) = total {
            let known = self
                .roster
                .members()
                .iter()
                .filter(|member| {
                    !arrived_later(member) || body["participants"].get(&member.mri).is_some()
                })
                .count();
            if total < known
                && !full_snapshot
                && sequence.is_some()
                && (has_list || self.partial_limit.is_some() || (self.complete && total > 0))
            {
                // Keep the entries so queued departures can still identify who
                // left. Until then, only show names confirmed since the drop.
                self.partial_limit = joined_total.zip(sequence);
                if !has_list && self.complete {
                    self.roster.preview_name_floor = sequence;
                }
            } else {
                self.partial_limit = None;
            }
            if total > known {
                self.complete = false;
            } else if total < known && !full_snapshot && self.partial_limit.is_none() {
                // We can't tell whose names to show. Keep known exclusions
                // for subsequent totals and arrivals after this count.
                self.roster.retain_preview_members(sequence, |member| {
                    arrived_later(member)
                        || (total > 0
                            && ((member.joined && excluded_member(member))
                                || body["participants"].get(&member.mri).is_some()))
                });
                self.complete = false;
            }
        }
        // Once the queued departures account for the drop, the survivors
        // are known again, even if they never sent a name edit.
        if self.complete
            && self.partial_limit.is_some_and(|(limit, seq)| {
                self.roster
                    .members()
                    .iter()
                    .filter(|m| m.joined && m.membership_since <= seq)
                    .count()
                    <= limit
            })
        {
            self.partial_limit = None;
        }
        let floor = self
            .partial_limit
            .map(|(_, seq)| seq)
            .or(self.count_sequence);
        let covered_at = self.partial_limit.map(|(_, seq)| seq).or(sequence);
        let mut attendance = Attendance::default();
        let may_view_lobby = self.organizer
            || self.roster.members().iter().any(|member| {
                member.mri.eq_ignore_ascii_case(own_mri)
                    && (member.organizer
                        || matches!(
                            member.role,
                            Some(MeetingRole::Organizer | MeetingRole::Presenter)
                        ))
            });
        if may_view_lobby {
            attendance.lobby = self
                .lobby
                .update(&self.roster, body, full_snapshot, own_mri);
        } else {
            self.lobby = LobbyState::default();
        }
        let mut excluded = 0;
        let mut later_arrivals = 0;
        let mut confirmed_since_count = 0;
        for member in self.roster.members().iter().filter(|member| member.joined) {
            let later = covered_at.is_some_and(|seq| member.membership_since > seq);
            if excluded_member(member) {
                excluded += usize::from(!later);
                if member.joined_elsewhere
                    && member.mri.eq_ignore_ascii_case(own_mri)
                    && self
                        .partial_limit
                        .is_none_or(|(_, seq)| member.confirmed_at >= seq)
                    && (later || joined_total != Some(0))
                    && let Some(from) = self.observer
                {
                    attendance.joined_elsewhere = Some(Attendee {
                        user_id: own_mri.strip_prefix("8:orgid:").map(str::to_owned),
                        name: if member.display_name.trim().is_empty() {
                            from.display_name.clone()
                        } else {
                            member.display_name.clone()
                        },
                    });
                }
                continue;
            }
            later_arrivals += usize::from(later);
            attendance.count += 1;
            if floor.is_none_or(|seq| member.confirmed_at >= seq) {
                confirmed_since_count += 1;
            } else if self.partial_limit.is_some() {
                continue;
            }
            if !member.display_name.trim().is_empty() {
                attendance.people.push(Attendee {
                    user_id: member.mri.strip_prefix("8:orgid:").map(str::to_owned),
                    name: member.display_name.clone(),
                });
            }
        }
        if let Some((limit, _)) = self.partial_limit {
            let covered = limit.saturating_sub(excluded) + later_arrivals;
            let count = if self.complete {
                covered.min(attendance.count)
            } else {
                covered
            };
            attendance.count = count.max(confirmed_since_count);
        } else if let Some(joined) = joined_total {
            let in_meeting = joined.saturating_sub(excluded);
            if !has_list && attendance.count != in_meeting {
                // A count-only lobby admission can change who has joined
                // without changing the number of members in the roster.
                self.complete = false;
            }
            let covered = attendance.count - later_arrivals;
            let confirmed = covered.min(in_meeting) + later_arrivals;
            attendance.count = if self.complete {
                confirmed
            } else {
                in_meeting.max(confirmed)
            };
        }
        if self.complete || total.is_some() {
            self.last_count = Some(attendance.count);
            self.count_sequence = self.count_sequence.max(sequence);
        } else if self.partial_limit.is_none() {
            // A partial list alone isn't a headcount. Once we have one, the
            // confirmed attendees are a lower bound, not a new saved total.
            // A delayed list can still contain people who left before the count.
            attendance.count = self
                .last_count
                .map_or(0, |last| last.max(confirmed_since_count));
        }
        if attendance.people.len() > attendance.count {
            attendance.people.clear();
        }
        Some(attendance)
    }

    async fn follow(
        &mut self,
        callbacks: &mut mpsc::UnboundedReceiver<TrouterCallback>,
        own_mri: &str,
        updates: &watch::Sender<Arc<Attendance>>,
    ) -> PreviewEnd {
        while let Some(callback) = callbacks.recv().await {
            let Ok((_, event)) =
                decode_body(&callback).and_then(|body| classify(&callback.path, body))
            else {
                continue;
            };
            match event {
                CallEvent::RosterUpdate(body) => {
                    if let Some(attendance) = self.update(&body, false, own_mri) {
                        updates.send_replace(Arc::new(attendance));
                    }
                }
                CallEvent::ConversationEnd(body) => {
                    return PreviewEnd::of("conversation ended", &body);
                }
                CallEvent::End(_) => return PreviewEnd::of("call ended", &Value::Null),
                CallEvent::Rejection(body) => return PreviewEnd::of("rejected", &body),
                _ => {}
            }
        }
        PreviewEnd {
            text: "no more callbacks".to_owned(),
            moved_to: None,
        }
    }
}

/// Only an explicit Join may fall back to creating a conversation. A stale
/// banner must never start a new meeting.
pub enum RosterSource {
    /// Only a pending explicit Join holds a receiver for the fallback permit.
    Banner(String, watch::Sender<()>),
    Prejoin(Option<String>),
}

// A trusted host also serves the generic /epconv creation endpoint. Only
// subscribe automatically to a specific conversation, including after a 409.
fn running_owner(address: &str) -> bool {
    let Ok(url) = url::Url::parse(address) else {
        return false;
    };
    let mut path = url.path().trim_end_matches('/').rsplit('/');
    let Some(id) = path.next() else { return false };
    !id.is_empty() && matches!(path.next(), Some("conv" | "epconv" | "conversations"))
}

impl CallEngine {
    /// A separate participant and callback route, with no media invitation.
    /// The last receiver leaving closes the subscription, including during setup.
    pub async fn watch_attendance(
        &self,
        target: &MeetingTarget,
        source: RosterSource,
        updates: watch::Sender<Arc<Attendance>>,
        report: impl Fn(&str),
    ) {
        let inner = &self.inner;
        if let RosterSource::Banner(url, _) = &source
            && !running_owner(url)
        {
            report("no running conversation address");
            return;
        }
        tokio::select! {
            biased;
            _ = updates.closed() => return,
            _ = inner.confirm_callback_socket() => {}
        }
        // A preview POST may finish after Join now. Keep it and the broker
        // long poll off the live call's page-fetch queues, including on leave.
        let signaling = Arc::new(Signaling::with_epconv(
            inner.session.with_independent_page_queue(),
            inner.poll_session.with_independent_page_queue(),
            inner.config.routing.clone(),
            Timeline::new(false),
            inner.conversation_service_url.clone(),
        ));
        let from = inner.participant(&uuid::Uuid::new_v4().to_string());
        // Subscribe before reading the address: it may change during the POST.
        let mut endpoints = inner.callback_changes();
        // Teams subscribes to the conversation that already owns the meeting.
        // The cached address can expire between opening the chat and clicking Join.
        let (mut owner, permit) = match source {
            RosterSource::Banner(url, permit) => (Some(url), Some(permit)),
            RosterSource::Prejoin(url) => (url, None),
        };
        let mut moves = 0;
        let explicit_join = || permit.as_ref().is_none_or(|p| !p.is_closed());
        let conversation = loop {
            // A late callback from an earlier owner must never populate
            // the replacement roster or end the new observation.
            let links = inner.callback_links();
            let mut callbacks = inner.register_route(&links);
            let subscription = match owner.as_deref() {
                Some(url) => match signaling
                    .subscribe_meeting_at(url, &from, &links, target)
                    .await
                {
                    Err(_) if explicit_join() && !updates.is_closed() => {
                        report("live subscription failed, trying meeting service");
                        signaling.subscribe_meeting(&from, &links, target).await
                    }
                    result => result,
                },
                None => signaling.subscribe_meeting(&from, &links, target).await,
            };
            let Ok(conversation) = subscription else {
                inner.unregister_route(links.call_id());
                report("subscription failed");
                return;
            };
            let mut roster = PreviewRoster::observing(&from, &target.organizer_id);
            if let Some(snapshot) = &conversation.roster
                && let Some(attendance) = roster.update(snapshot, true, &from.mri)
            {
                report(if attendance.joined_elsewhere.is_some() {
                    "attendance ready on another device"
                } else if attendance.count == 0 {
                    "empty roster"
                } else {
                    "attendance ready"
                });
                updates.send_replace(Arc::new(attendance));
            } else {
                report("subscribed, waiting for roster");
            }
            let mut moved_to = None;
            // Release in-flight refresh and broker requests before sending Cancel.
            {
                let broker = poll_broker(
                    signaling.clone(),
                    conversation.clone(),
                    Arc::new(AtomicBool::new(true)),
                );
                tokio::pin!(broker);
                let remote = RemoteCall {
                    signaling: signaling.clone(),
                    conversation: conversation.clone(),
                    participant: from.clone(),
                    threadless: false,
                };
                let mut recovery = Recovery::default();
                loop {
                    tokio::select! {
                        _ = updates.closed() => break,
                        ended = roster.follow(&mut callbacks, &from.mri, &updates) => {
                            report(&ended.text);
                            moved_to = ended.moved_to;
                            break;
                        }
                        _ = &mut broker, if conversation.links.contains_key("subscribe") => {
                            report("broker ended");
                            break;
                        }
                        Ok(()) = endpoints.changed() => recovery.reconnect(true),
                        result = recovery.next() => {
                            if endpoints.has_changed().unwrap_or(false) {
                                recovery.reconnect(true);
                                continue;
                            }
                            let Some(mut result) = result else {
                                // Keep the participant and route. A preview has no media leg.
                                recovery.start(&remote, &inner.refresh_route(links.call_id()), None);
                                continue;
                            };
                            if result.snapshot.as_ref().is_some_and(|body| roster.roster.stale_snapshot(body)) {
                                result.snapshot = None;
                            }
                            if let Some(snapshot) = recovery.finish(result, &report)
                                && let Some(attendance) = roster.update(&snapshot, true, &from.mri)
                            {
                                updates.send_replace(Arc::new(attendance));
                            }
                        }
                    }
                }
            }
            inner.unregister_route(links.call_id());
            if moved_to.is_none()
                || moves == MOST_MOVES
                || updates.is_closed()
                || (!explicit_join() && !moved_to.as_deref().is_some_and(running_owner))
            {
                break conversation;
            }
            // The next owner may not supply an initial roster or grant the
            // same lobby visibility. Retire the old list before the POST.
            updates.send_replace(Arc::default());
            moves += 1;
            owner = moved_to;
        };
        updates.send_replace(Arc::default());
        if cancel_preview(|| signaling.leave(&conversation, &from, LeaveReason::Cancel))
            .await
            .is_err()
        {
            report("preview leave failed after retry");
        }
    }
}

/// Why the service ended the preview's subscription.
#[derive(Debug, PartialEq)]
struct PreviewEnd {
    /// The codes for the log, without the people and addresses in the body.
    text: String,
    /// The conversation that owns a running meeting. The first subscription makes one of its own,
    /// which the service then ends with a conflict; Teams subscribes again at this address.
    moved_to: Option<String>,
}

const CONVERSATION_CONFLICT: u64 = 409;
const MOST_MOVES: usize = 2;

impl PreviewEnd {
    fn of(kind: &str, body: &Value) -> Self {
        let end = ["conversationEnd", "callEnd", "end"]
            .iter()
            .find_map(|key| body.get(key))
            .unwrap_or(body);
        // Service phrases are free text. Keep only numeric codes in diagnostics.
        let codes = ["code", "subCode"]
            .iter()
            .filter_map(|key| Some(format!(" {key}={}", end.get(key)?.as_u64()?)))
            .collect::<String>();
        let address = end["conversationUrl"]["Location"].as_str();
        PreviewEnd {
            text: format!("{kind}{codes}"),
            moved_to: address
                .filter(|_| end["code"].as_u64() == Some(CONVERSATION_CONFLICT))
                .and_then(|url| routed_url(url).ok()),
        }
    }
}

async fn cancel_preview<F: Future<Output = crate::Result<()>>>(
    mut leave: impl FnMut() -> F,
) -> crate::Result<()> {
    if leave().await.is_ok() {
        return Ok(());
    }
    tokio::time::sleep(std::time::Duration::from_millis(250)).await;
    leave().await
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const ME: &str = "8:orgid:me";

    #[test]
    fn banner_owner_requires_a_specific_conversation_even_after_a_redirect() {
        for url in [
            crate::signaling::EPCONV_URL,
            "https://api-amer.flightproxy.teams.microsoft.com/api/v2/epconv/?id=42",
            "https://api.flightproxy.teams.microsoft.com/api/v2/epconv/42/..",
        ] {
            assert!(!running_owner(url));
            let end = PreviewEnd::of(
                "ended",
                &json!({"code":409, "conversationUrl":{"Location":url}}),
            );
            assert!(!end.moved_to.as_deref().is_some_and(running_owner));
        }
        assert!(running_owner(
            "https://api.flightproxy.teams.microsoft.com/api/v2/ep/owner/conv/42"
        ));
    }

    #[test]
    fn a_running_meeting_names_the_conversation_to_subscribe_to() {
        let end = |code: u64, url: &str| {
            let body = json!({"conversationEnd": {
                "code": code, "subCode": 5704, "phrase": "private service text",
                "conversationUrl": {"Location": url},
            }});
            PreviewEnd::of("conversation ended", &body)
        };
        const OWNER: &str = "https://api.flightproxy.teams.microsoft.com/api/v2/ep/owner/conv/1";
        let moved = end(409, OWNER);
        assert_eq!(moved.text, "conversation ended code=409 subCode=5704");
        assert_eq!(moved.moved_to.as_deref(), Some(OWNER));
        assert_eq!(end(0, OWNER).moved_to, None);
        assert_eq!(end(409, "https://evil.example/conv").moved_to, None);
    }

    #[tokio::test]
    async fn preview_cancel_retries_once_and_returns_the_final_result() {
        for failures in 0..=2 {
            let mut attempts = 0;
            let result = cancel_preview(|| {
                attempts += 1;
                std::future::ready(if attempts <= failures {
                    Err(crate::Error::Signaling("HTTP 503".into()))
                } else {
                    Ok(())
                })
            })
            .await;
            assert_eq!(attempts, (failures + 1).min(2));
            assert_eq!(result.is_ok(), failures < 2);
        }
    }

    #[test]
    fn delayed_total_still_excludes_the_local_user_after_a_metadata_update() {
        let mut roster = PreviewRoster::default();
        let list = json!({"sequenceNumber":4, "participants":{
            "8:orgid:me":{"state":"active"}, "a":{"state":"active"}
        }});
        assert_eq!(roster.update(&list, true, ME).unwrap().count, 1);
        let total = |sequence| json!({"sequenceNumber":sequence, "participantCounts":{"totalParticipants":3}});
        assert_eq!(roster.update(&total(5), false, ME).unwrap().count, 2);
        let change = json!({"sequenceNumber":7, "participants":{
            "8:orgid:me":{"state":"active","details":{"displayName":"Me"}}
        }});
        assert_eq!(roster.update(&change, false, ME).unwrap().count, 2);
        assert_eq!(roster.update(&total(6), false, ME).unwrap().count, 2);
    }

    #[test]
    fn delayed_empty_total_keeps_only_the_new_arrival() {
        let mut roster = PreviewRoster::default();
        let list = json!({"sequenceNumber":4, "participants":{"a":{"state":"active"}},
            "participantCounts":{"totalParticipants":2}});
        roster.update(&list, true, ME).unwrap();
        let change = json!({"sequenceNumber":7, "participants":{
            "a":{"state":"active","details":{"displayName":"Ana"}},
            "b":{"state":"active","details":{"displayName":"Bo"}}
        }});
        roster.update(&change, false, ME).unwrap();
        let empty = json!({"sequenceNumber":6, "participantCounts":{"totalParticipants":0}});
        let attendance = roster.update(&empty, false, ME).unwrap();
        assert_eq!(attendance.count, 1);
        assert_eq!(attendance.people.len(), 1);
        assert_eq!(attendance.people[0].name, "Bo");
    }

    #[test]
    fn a_name_edit_cannot_undo_a_lower_total_on_a_partial_update() {
        for snapshot in [false, true] {
            let mut roster = PreviewRoster::default();
            let mut list = json!({"sequenceNumber":4, "participants":{
                "a":{"state":"active"}, "b":{"state":"active"},
                "c":{"state":"active"}, "d":{"state":"active","details":{"displayName":"Dee"}}
            }});
            assert_eq!(roster.update(&list, true, ME).unwrap().count, 4);
            let lower = json!({"sequenceNumber":5, "participantCounts":{"totalParticipants":3},
                "participants":{"a":{"state":"active","details":{"displayName":"Ana"}}}});
            assert_eq!(roster.update(&lower, snapshot, ME).unwrap().count, 3);
            let edit = json!({"sequenceNumber":6, "participants":{
                "b":{"state":"active","details":{"displayName":"Bo"}}
            }});
            let attendance = roster.update(&edit, false, ME).unwrap();
            assert_eq!(attendance.count, 3);
            let names: Vec<_> = attendance.people.iter().map(|p| p.name.as_str()).collect();
            assert_eq!(names, ["Ana", "Bo"]);

            let more = json!({"sequenceNumber":7, "participants":{
                "c":{"state":"active"}, "e":{"state":"active"}
            }});
            assert_eq!(roster.update(&more, false, ME).unwrap().count, 4);

            list["sequenceNumber"] = json!(8);
            list["participants"].as_object_mut().unwrap().remove("d");
            assert_eq!(roster.update(&list, true, ME).unwrap().count, 3);
            let join = json!({"sequenceNumber":9, "participants":{"f":{"state":"active"}}});
            assert_eq!(roster.update(&join, false, ME).unwrap().count, 4);
        }
    }

    #[test]
    fn a_partial_count_keeps_a_newer_name_edit_in_either_order() {
        let list = json!({"sequenceNumber":4, "participantCounts":{"totalParticipants":5},
            "participants":{"a":{"state":"active"}, "b":{"state":"active"},
                "c":{"state":"active"}, "d":{"state":"active"}}});
        let edit = json!({"sequenceNumber":7, "participants":{
            "b":{"state":"active","version":5,"details":{"displayName":"Bo"}}
        }});
        let lower = json!({"sequenceNumber":6, "participantCounts":{"totalParticipants":3},
            "participants":{"a":{"state":"active"}}});
        for (first, second) in [(&edit, &lower), (&lower, &edit)] {
            let mut roster = PreviewRoster::default();
            roster.update(&list, true, ME).unwrap();
            roster.update(first, false, ME).unwrap();
            let attendance = roster.update(second, false, ME).unwrap();
            assert_eq!(attendance.count, 3);
            assert_eq!(attendance.people[0].name, "Bo");
        }
    }

    #[test]
    fn first_observation_does_not_make_an_older_membership_a_new_join() {
        for (who, expected) in [("e", 3), (ME, 2), ("28:bot", 2)] {
            let list = json!({"sequenceNumber":4, "participantCounts":{"totalParticipants":5},
                "participants":{"a":{"state":"active"}, "b":{"state":"active"},
                    "c":{"state":"active"}, "d":{"state":"active"}}});
            let edit =
                json!({"sequenceNumber":7, "participants":{who:{"state":"active","version":5}}});
            let lower = json!({"sequenceNumber":6, "participantCounts":{"totalParticipants":3},
                "participants":{"a":{"state":"active"}}});
            for (first, second) in [(&edit, &lower), (&lower, &edit)] {
                let mut roster = PreviewRoster::default();
                roster.update(&list, true, ME).unwrap();
                roster.update(first, false, ME).unwrap();
                assert_eq!(roster.update(second, false, ME).unwrap().count, expected);
            }
        }
    }

    #[test]
    fn a_confirmed_member_survives_a_queued_departure_after_a_drop() {
        let list = json!({"sequenceNumber":10,"participants":{
            "a":{"state":"active"},"b":{"state":"active","version":2},"c":{"state":"active"}}});
        let lower = json!({"sequenceNumber":11,"participantCounts":{"totalParticipants":2},
            "participants":{"a":{"state":"active"}}});
        let edit = json!({"sequenceNumber":12,"participants":{
            "b":{"state":"active","version":3,"details":{"displayName":"Bo"}}}});
        for (first, second) in [(&edit, &lower), (&lower, &edit)] {
            let mut roster = PreviewRoster::default();
            roster.update(&list, true, ME).unwrap();
            roster.update(first, false, ME).unwrap();
            let attendance = roster.update(second, false, ME).unwrap();
            assert_eq!(attendance.people[0].name, "Bo");
            let queued = json!({"sequenceNumber":11,"participants":{"b":null,"c":null}});
            roster.update(&queued, false, ME);
            let left = json!({"sequenceNumber":13,"participants":{"a":null}});
            let remaining = roster.update(&left, false, ME).unwrap();
            assert_eq!(remaining.count, 1);
            assert_eq!(remaining.people[0].name, "Bo");
        }
    }

    #[test]
    fn a_lobby_admission_after_a_drop_counts_as_an_arrival() {
        let mut roster = PreviewRoster::default();
        let called = json!({"state":"active","endpoints":{"ep":{"call":{}}}});
        let list = json!({"sequenceNumber":10,"participants":{
            "a":called,"b":called,"c":called,
            "d":{"state":"active","version":2,"endpoints":{"ep":{"lobby":{}}}}}});
        assert_eq!(roster.update(&list, true, ME).unwrap().count, 3);
        let lower = json!({"sequenceNumber":11,
            "participantCounts":{"totalParticipants":3,"lobbyParticipants":1},
            "participants":{"a":called}});
        assert_eq!(roster.update(&lower, false, ME).unwrap().count, 2);
        let admitted = json!({"sequenceNumber":12,"participants":{
            "d":{"state":"active","version":3,"endpoints":{"ep":{"call":{}}}}}});
        assert_eq!(roster.update(&admitted, false, ME).unwrap().count, 3);
    }

    #[test]
    fn a_repeated_total_does_not_prevent_counting_departures_after_recovery() {
        let mut roster = PreviewRoster::default();
        let list = json!({"sequenceNumber":5,"participants":{
            "a":{"state":"active"},"b":{"state":"active"},"c":{"state":"active"}}});
        roster.update(&list, true, ME).unwrap();
        for change in [
            json!({"sequenceNumber":6,"participantCounts":{"totalParticipants":2},"participants":{"a":{"state":"active"}}}),
            json!({"sequenceNumber":7,"participants":{"c":null}}),
            json!({"sequenceNumber":8,"participantCounts":{"totalParticipants":2}}),
            json!({"sequenceNumber":9,"participants":{"b":{"state":"active"}}}),
        ] {
            assert_eq!(roster.update(&change, false, ME).unwrap().count, 2);
        }
        let left = json!({"sequenceNumber":10,"participants":{"a":null}});
        assert_eq!(roster.update(&left, false, ME).unwrap().count, 1);
    }

    #[test]
    fn a_queued_unknown_name_cannot_undo_a_zero_count() {
        let mut roster = PreviewRoster::default();
        let list = json!({"sequenceNumber":5,"participants":{"a":{"state":"active"}}});
        roster.update(&list, true, ME).unwrap();
        let empty = json!({"sequenceNumber":9,"participantCounts":{"totalParticipants":0}});
        assert_eq!(roster.update(&empty, false, ME).unwrap().count, 0);
        let queued = json!({"sequenceNumber":7,"participants":{"b":{"state":"active"}}});
        assert_eq!(roster.update(&queued, false, ME).unwrap().count, 0);
        let old = json!({"participants":{"d":{"state":"active","version":7}}});
        assert_eq!(roster.update(&old, false, ME).unwrap().count, 0);
    }

    #[test]
    fn queued_departures_identify_who_left_without_another_name_edit() {
        for (who, expected) in [("c", 1), ("28:bot", 2)] {
            let mut roster = PreviewRoster::default();
            let list = json!({"sequenceNumber":5,"participants":{
                "a":{"state":"active"},"b":{"state":"active","details":{"displayName":"Bo"}},who:{"state":"active"}}});
            roster.update(&list, true, ME).unwrap();
            let lower = json!({"sequenceNumber":7,"participantCounts":{"totalParticipants":2},"participants":{"a":{"state":"active"}}});
            roster.update(&lower, false, ME).unwrap();
            let queued = json!({"sequenceNumber":6,"participants":{who:null}});
            let mut result = roster.update(&queued, false, ME).unwrap();
            if who == "c" {
                let left = json!({"sequenceNumber":8,"participants":{"a":null}});
                result = roster.update(&left, false, ME).unwrap();
            }
            assert_eq!(result.count, expected);
            assert_eq!(result.people[0].name, "Bo");
            let arrival =
                json!({"sequenceNumber":9,"participants":{"d":{"state":"active","version":6}}});
            assert_eq!(
                roster.update(&arrival, false, ME).unwrap().count,
                expected + 1
            );
        }
    }

    #[test]
    fn a_new_join_and_a_queued_departure_settle_in_either_order() {
        let list = json!({"sequenceNumber":5,"participants":{
            "a":{"state":"active"},"b":{"state":"active"},"c":{"state":"active"}}});
        let lower = json!({"sequenceNumber":7,"participantCounts":{"totalParticipants":2},"participants":{"a":{"state":"active"}}});
        let queued = json!({"sequenceNumber":6,"participants":{"c":null}});
        let arrival =
            json!({"sequenceNumber":9,"participants":{"d":{"state":"active","version":6}}});
        for (first, second) in [(&arrival, &queued), (&queued, &arrival)] {
            let mut roster = PreviewRoster::default();
            roster.update(&list, true, ME).unwrap();
            roster.update(&lower, false, ME).unwrap();
            roster.update(first, false, ME).unwrap();
            assert_eq!(roster.update(second, false, ME).unwrap().count, 3);
        }
    }

    #[test]
    fn an_unsequenced_departure_uses_the_participant_version() {
        let mut roster = PreviewRoster::default();
        let list = json!({"sequenceNumber":10,"participants":{"b":{"state":"active","version":2}}});
        roster.update(&list, true, ME).unwrap();
        let left = json!({"participants":{"b":{"state":"inactive","version":3}}});
        assert_eq!(roster.update(&left, false, ME).unwrap().count, 0);
    }

    #[test]
    fn live_roster_ignores_a_repeated_version_at_a_new_sequence() {
        let mut roster = Roster::default();
        let mut delta =
            json!({"sequenceNumber":10,"participants":{"a":{"state":"active","version":2}}});
        assert!(roster.apply(&delta));
        delta["sequenceNumber"] = json!(11);
        assert!(!roster.apply(&delta));
    }

    #[test]
    fn an_unsequenced_arrival_can_confirm_a_newer_membership() {
        let mut roster = PreviewRoster::default();
        let empty = json!({"sequenceNumber":5,"participantCounts":{"totalParticipants":0}});
        roster.update(&empty, false, ME).unwrap();
        let join = json!({"participants":{"a":{"state":"active","version":6}}});
        assert_eq!(roster.update(&join, false, ME).unwrap().count, 1);
    }

    #[test]
    fn prejoin_full_roster_at_a_reduced_count_restores_only_listed_people() {
        let mut roster = PreviewRoster::default();
        let initial = json!({"sequenceNumber":5, "participants":{
            "a":{"state":"active"}, "b":{"state":"active"},
            "c":{"state":"active"}, "d":{"state":"active"}
        }});
        roster.update(&initial, true, ME).unwrap();
        let count = json!({"sequenceNumber":9, "participantCounts":{"totalParticipants":3}});
        assert!(roster.update(&count, false, ME).unwrap().people.is_empty());
        let full = json!({"type":"MultiPartyEndpoint","sequenceNumber":9,"participants":{
            "a":{"state":"active","version":5,"details":{"displayName":"Ana"}},
            "b":{"state":"active","details":{"displayName":"Bo"}},
            "c":{"state":"active","details":{"displayName":"Cy"}}
        }});
        let restored = roster.update(&full, false, ME).unwrap();
        assert_eq!(restored.count, 3);
        assert_eq!(restored.people.len(), 3);
        let queued = json!({"sequenceNumber":7, "participants":{"a":null,"d":{"state":"active"}}});
        assert!(roster.update(&queued, false, ME).is_none());
        let mut next = full.clone();
        next["sequenceNumber"] = json!(10);
        next["participants"]["a"]["version"] = json!(6);
        next["participants"]["a"]["details"]["displayName"] = json!("Ava");
        let refreshed = roster.update(&next, false, ME).unwrap();
        assert!(refreshed.people.iter().any(|person| person.name == "Ava"));
    }

    #[test]
    fn prejoin_count_drop_rejects_queued_names_until_a_newer_update() {
        let mut roster = PreviewRoster::default();
        let list = json!({"sequenceNumber":5, "participants":{
            "a":{"state":"active"}, "b":{"state":"active"}
        }});
        roster.update(&list, true, ME).unwrap();
        let count = json!({"sequenceNumber":9, "participantCounts":{"totalParticipants":1}});
        assert!(roster.update(&count, false, ME).unwrap().people.is_empty());
        for seq in [7, 9, 10] {
            let delta = json!({"sequenceNumber":seq, "participants":{
                "a":{"state":"active","details":{"displayName":"Ana"}}
            }});
            let result = roster.update(&delta, false, ME);
            if seq <= 9 {
                assert!(result.is_none(), "queued sequence {seq}");
            } else {
                assert_eq!(result.unwrap().people[0].name, "Ana");
            }
        }
    }

    #[test]
    fn count_decrease_clears_names_but_keeps_exclusions_and_member_versions() {
        let mut roster = PreviewRoster::default();
        let list = json!({"sequenceNumber":5, "participants":{
            "8:orgid:me":{"state":"active"}, "28:bot":{"state":"active"},
            "a":{"state":"active"}, "b":{"state":"active"},
            "c":{"state":"active"}, "d":{"state":"active"}
        }});
        roster.update(&list, true, ME).unwrap();
        let change = json!({"sequenceNumber":8, "participants":{
            "a":null, "b":{"state":"active","details":{"displayName":"Bo"}}
        }});
        roster.update(&change, false, ME).unwrap();
        let count = json!({"sequenceNumber":9, "participantCounts":{"totalParticipants":4}});
        let attendance = roster.update(&count, false, ME).unwrap();
        assert_eq!(attendance.count, 2);
        assert!(attendance.people.is_empty());
        let mut delta = json!({"sequenceNumber":7, "participants":{
            "a":{"state":"active","details":{"displayName":"Ana"}},
            "b":{"state":"active","details":{"displayName":"Bo"}}
        }});
        assert!(roster.update(&delta, false, ME).is_none());
        delta["sequenceNumber"] = json!(10);
        assert_eq!(roster.update(&delta, false, ME).unwrap().people.len(), 2);
    }

    #[test]
    fn snapshot_after_a_count_only_answer_keeps_newer_arrivals() {
        let mut roster = PreviewRoster::default();
        let count = json!({"sequenceNumber":5, "participantCounts":{"totalParticipants":2}});
        roster.update(&count, true, ME).unwrap();
        let arrival = json!({"sequenceNumber":7, "participants":{
            "c":{"state":"active","details":{"displayName":"Cam"}}
        }});
        roster.update(&arrival, false, ME).unwrap();
        let list = json!({"sequenceNumber":6, "participantCounts":{"totalParticipants":2},
            "participants":{
                "a":{"state":"active","details":{"displayName":"Ana"}},
                "b":{"state":"active","details":{"displayName":"Bo"}}
            }
        });
        let attendance = roster.update(&list, true, ME).unwrap();
        assert_eq!(attendance.count, 3);
        assert_eq!(attendance.people.len(), 3);
    }

    #[tokio::test]
    async fn roster_callbacks_update_the_snapshot_until_the_meeting_ends() {
        let answer: Value = serde_json::from_str(include_str!(
            "../../tests/fixtures/meeting_join_answer.json"
        ))
        .unwrap();
        let mut roster = PreviewRoster::default();
        let before = roster.update(&answer["roster"], true, ME).unwrap();
        assert_eq!(before.count, 4);
        let (updates, attendance) = watch::channel(Arc::new(before));
        let (send, mut callbacks) = mpsc::unbounded_channel();
        let notify = |event, body: Value| {
            send.send(TrouterCallback {
                request_id: 1,
                path: format!("callAgent/preview/1/conversation/{event}/"),
                content_encoding: None,
                body: body.to_string(),
            })
            .unwrap();
        };
        notify(
            "rosterUpdate",
            json!({
                "sequenceNumber": 10,
                "participants": {"8:orgid:a":{"state":"active","details":{"displayName":"Ana"}}}
            }),
        );
        notify("conversationEnd", json!({}));
        notify(
            "rosterUpdate",
            json!({"sequenceNumber":11, "participants":{"8:orgid:a":null}}),
        );
        drop(send);
        roster.follow(&mut callbacks, ME, &updates).await;
        assert_eq!(attendance.borrow().count, 5);
        assert!(
            attendance
                .borrow()
                .people
                .iter()
                .any(|person| person.name == "Ana")
        );
    }

    #[test]
    fn a_full_endpoint_callback_can_supply_the_first_roster_and_replace_it() {
        let mut roster = PreviewRoster::default();
        let list = json!({
            "type":"MultiPartyEndpoint", "sequenceNumber":5,
            "participants":{
                "8:orgid:a":{"details":{"displayName":"Ana"},"endpoints":{"pc":{"call":{}}}},
                "8:orgid:b":{"endpoints":{"pc":{"lobby":{}}}}
            }
        });
        let attendance = roster.update(&list, false, ME).unwrap();
        assert_eq!(attendance.count, 1);
        assert_eq!(attendance.people[0].name, "Ana");
        let empty = json!({"type":"MultiPartyEndpoint", "sequenceNumber":6, "participants":{}});
        assert_eq!(
            roster.update(&empty, false, ME).unwrap(),
            Attendance::default()
        );
        assert!(roster.update(&list, false, ME).is_none());
    }

    #[test]
    fn banner_lobby_keeps_guests_separate_until_admission() {
        let mut roster = PreviewRoster {
            organizer: true,
            ..Default::default()
        };
        let waiting = json!({"type":"MultiPartyEndpoint", "sequenceNumber":1,
            "participants":{
                "8:guest:g":{"details":{"displayName":"Guest"},"endpoints":{"g":{"lobby":{}}}},
                "8:orgid:a":{"details":{"displayName":"Ana"},"endpoints":{"a":{"call":{}}}}
            }, "participantCounts":{"totalParticipants":2,"lobbyParticipants":1}});
        let first = roster.update(&waiting, true, ME).unwrap();
        assert_eq!(first.count, 1);
        assert_eq!(first.people[0].name, "Ana");
        assert_eq!(first.lobby.count, 1);
        assert_eq!(first.lobby.people[0].name, "Guest");
        let admit = json!({"sequenceNumber":2,"participants":{
            "8:guest:g":{"state":"active","endpoints":{"g":{"call":{}}}}
        }});
        let after = roster.update(&admit, false, ME).unwrap();
        assert_eq!(after.lobby, Lobby::default());
        assert_eq!(after.count, 2);
        assert!(after.people.iter().any(|person| person.name == "Guest"));

        let mut attendee = PreviewRoster::default();
        assert_eq!(
            attendee.update(&waiting, true, ME).unwrap().lobby,
            Lobby::default()
        );
        let role = |sequence, role: &str| {
            json!({"sequenceNumber":sequence,"participants":{
                (ME):{"state":"active","meetingRole":role,"endpoints":{"observer":{}}}
            }})
        };
        assert_eq!(
            attendee
                .update(&role(2, "presenter"), false, ME)
                .unwrap()
                .lobby
                .count,
            1
        );
        assert_eq!(
            attendee
                .update(&role(3, "attendee"), false, ME)
                .unwrap()
                .lobby,
            Lobby::default()
        );
    }

    #[test]
    fn banner_lobby_count_can_arrive_before_names_and_departures() {
        let mut roster = PreviewRoster {
            organizer: true,
            ..Default::default()
        };
        let count = |sequence, n| {
            json!({"sequenceNumber":sequence,
            "participantCounts":{"lobbyParticipants":n}})
        };
        let first = roster.update(&count(1, 2), false, ME).unwrap();
        assert_eq!(first.lobby.count, 2);
        assert!(first.lobby.people.is_empty());
        let guests = json!({"sequenceNumber":2,"participants":{
            "a":{"state":"active","details":{"displayName":"Ana"},"endpoints":{"a":{"lobby":{}}}},
            "b":{"state":"active","details":{"displayName":"Bo"},"endpoints":{"b":{"lobby":{}}}}
        }});
        assert_eq!(
            roster
                .update(&guests, false, ME)
                .unwrap()
                .lobby
                .people
                .len(),
            2
        );
        let lower = roster.update(&count(3, 1), false, ME).unwrap();
        assert_eq!(lower.lobby.count, 1);
        assert!(lower.lobby.people.is_empty());
        let left = json!({"sequenceNumber":4,"participants":{"a":null}});
        let after = roster.update(&left, false, ME).unwrap();
        assert_eq!(after.lobby.count, 1);
        assert_eq!(after.lobby.people[0].name, "Bo");
        assert_eq!(
            roster.update(&count(5, 0), false, ME).unwrap().lobby,
            Lobby::default()
        );
        let unrelated = json!({"sequenceNumber":6,"participants":{
            "b":{"state":"active","details":{"displayName":"Bo Updated"}}
        }});
        assert_eq!(
            roster.update(&unrelated, false, ME).unwrap().lobby,
            Lobby::default()
        );
        assert_eq!(
            roster.update(&count(4, 1), false, ME).unwrap().lobby,
            Lobby::default()
        );
        let next = roster.update(&count(7, 1), false, ME).unwrap();
        assert_eq!(next.lobby.count, 1);
        assert!(next.lobby.people.is_empty(), "Bo already left");
        let new_guest = json!({"sequenceNumber":8,"participants":{
            "d":{"state":"active","details":{"displayName":"Dee"},"endpoints":{"d":{"lobby":{}}}}
        }});
        let next = roster.update(&new_guest, false, ME).unwrap();
        assert_eq!(next.lobby.count, 1);
        assert_eq!(next.lobby.people[0].name, "Dee");
    }

    #[test]
    fn banner_preserves_the_remaining_guest_after_a_count_only_drop() {
        for waiting in [false, true] {
            let mut roster = PreviewRoster {
                organizer: true,
                ..Default::default()
            };
            let endpoint = if waiting {
                json!({"lobby":{}})
            } else {
                json!({"call":{}})
            };
            let list = json!({"sequenceNumber":1,"participants":{
                "a":{"state":"active","endpoints":{"a":endpoint}},
                "b":{"state":"active","details":{"displayName":"Bo"},"endpoints":{"b":{"call":{}}}}
            }});
            roster.update(&list, true, ME).unwrap();
            let drop = json!({"sequenceNumber":3,"participantCounts":{"totalParticipants":1,"lobbyParticipants":0}});
            let reduced = roster.update(&drop, false, ME).unwrap();
            assert_eq!(reduced.count, 1);
            let left = json!({"sequenceNumber":2,"participants":{"a":null}});
            let result = roster.update(&left, false, ME).unwrap();
            assert_eq!(result.count, 1);
            assert_eq!(result.people[0].name, "Bo");
            assert_eq!(result.lobby.count, 0);
        }
    }

    #[test]
    fn banner_lobby_preserves_new_arrivals_across_delayed_totals_and_departures() {
        let guest = |name| json!({"state":"active","details":{"displayName":name},"endpoints":{"pc":{"lobby":{}}}});
        for total in [0, 1] {
            for delayed in [false, true] {
                let mut roster = PreviewRoster {
                    organizer: true,
                    ..Default::default()
                };
                let first =
                    json!({"sequenceNumber":1,"participants":{"a":guest("A"),"b":guest("B")}});
                roster.update(&first, false, ME).unwrap();
                let count =
                    json!({"sequenceNumber":3,"participantCounts":{"lobbyParticipants":total}});
                let c = json!({"sequenceNumber":4,"participants":{"c":guest("C")}});
                let (one, two) = if delayed { (&c, &count) } else { (&count, &c) };
                roster.update(one, false, ME).unwrap();
                let lobby = roster.update(two, false, ME).unwrap().lobby;
                assert_eq!(lobby.count, total + 1);
                let left = json!({"sequenceNumber":2,"participants":{"a":null}});
                let lobby = roster.update(&left, false, ME).unwrap().lobby;
                assert_eq!(lobby.count, total + 1);
                assert_eq!(lobby.people.len(), total + 1);
                assert_eq!(lobby.people.last().unwrap().name, "C");
            }
        }
    }

    #[test]
    fn connected_lobby_distinguishes_new_guests_from_late_names() {
        let mut roster = Roster::for_self(ME);
        let mut lobby = LobbyState::default();
        let mut update = |body: Value| {
            roster.apply(&body);
            lobby.update(&roster, &body, false, ME).count
        };
        let guest = json!({"state":"active","endpoints":{"pc":{"lobby":{}}}});
        let total =
            |seq, n| json!({"sequenceNumber":seq,"participantCounts":{"lobbyParticipants":n}});
        assert_eq!(update(total(1, 2)), 2);
        assert_eq!(
            update(json!({"sequenceNumber":3,"participants":{"a":guest,"b":guest}})),
            2
        );
        assert_eq!(update(total(2, 2)), 2);
        assert_eq!(update(total(4, 1)), 1);
        assert_eq!(
            update(json!({"sequenceNumber":5,"participants":{"c":guest}})),
            2
        );
        assert_eq!(
            update(json!({"sequenceNumber":6,"participants":{"c":null}})),
            1
        );
        assert_eq!(
            update(json!({"sequenceNumber":7,"participants":{"a":null}})),
            1
        );
    }

    #[test]
    fn connected_lobby_reconciles_departures_after_a_delayed_total() {
        for since in [1, 3] {
            let mut roster = Roster::for_self(ME);
            let mut lobby = LobbyState::default();
            let mut update = |body: Value| {
                roster.apply(&body);
                lobby.update(&roster, &body, false, ME)
            };
            let guest = json!({"state":"active","endpoints":{"pc":{"lobby":{}}}});
            assert_eq!(
                update(json!({"sequenceNumber":since,"participants":{"a":guest}})).count,
                1
            );
            assert_eq!(
                update(json!({"sequenceNumber":4,"participants":{"a":null}})).count,
                0
            );
            let delayed =
                update(json!({"sequenceNumber":2,"participantCounts":{"lobbyParticipants":1}}));
            assert_eq!(delayed.count, usize::from(since > 2));
            assert!(delayed.people.is_empty());
            assert_eq!(
                update(json!({"sequenceNumber":5,"participantCounts":{"lobbyParticipants":1}}))
                    .count,
                1
            );
            assert!(lobby.departed.is_empty());
        }
    }

    #[test]
    fn banner_lobby_applies_delayed_departures_after_another_guest_arrives() {
        let mut roster = PreviewRoster {
            organizer: true,
            ..Default::default()
        };
        for (seq, guest) in [(1, "a"), (3, "b")] {
            let update = json!({"sequenceNumber":seq,"participants":{
                (guest):{"state":"active","details":{"displayName":guest},"endpoints":{"pc":{"lobby":{}}}}
            }});
            roster.update(&update, false, ME).unwrap();
        }
        let left = json!({"sequenceNumber":2,"participants":{"a":null}});
        let lobby = roster.update(&left, false, ME).unwrap().lobby;
        assert_eq!(lobby.count, 1);
        assert_eq!(lobby.people[0].name, "b");
    }

    #[test]
    fn banner_includes_a_companion_call_once_without_changing_prejoin() {
        let from = crate::signaling::Participant {
            mri: ME.into(),
            display_name: "Mara".into(),
            endpoint_id: "observer".into(),
            participant_id: "preview".into(),
            language_id: "en-gb".into(),
        };
        let mut roster = PreviewRoster::observing(&from, "me");
        let snapshot = |endpoints: Value| {
            json!({"type":"MultiPartyEndpoint",
            "participants":{(ME):{"endpoints":endpoints}}})
        };
        for endpoints in [
            json!({"observer":{}}),
            json!({"OBSERVER":{"call":{}}}),
            json!({"other":{"lobby":{}}}),
            json!({"other":{"call":{},"endpointState":{"endpointProperties":{"preheatProperties":1}}}}),
        ] {
            let update = roster.update(&snapshot(endpoints), true, ME).unwrap();
            assert_eq!(Arc::new(update).for_banner().count, 0);
        }
        let joined = snapshot(json!({"observer":{}, "desktop":{"call":{}}, "phone":{"call":{}}}));
        let shared = Arc::new(roster.update(&joined, true, ME).unwrap());
        let banner = shared.clone().for_banner();
        assert_eq!(banner.count, 1);
        assert_eq!(banner.people[0].name, "Mara");
        assert_eq!(banner.people[0].user_id.as_deref(), Some("me"));
        assert_eq!(shared.count, 0);
        assert!(shared.people.is_empty());

        let guest = json!({"sequenceNumber":2,"participants":{
            (ME):{"state":"active","details":{"displayName":"Mara L."}},
            "8:guest:g":{"state":"active","details":{"displayName":"Guest"},"endpoints":{"g":{"call":{}}}}
        }});
        let shared = Arc::new(roster.update(&guest, false, ME).unwrap());
        assert_eq!(shared.count, 1);
        let banner = shared.for_banner();
        assert_eq!(banner.count, 2);
        assert_eq!(banner.people[0].name, "Mara L.");
        assert_eq!(banner.people[1].name, "Guest");
        let left = json!({"sequenceNumber":3,"participants":{
            (ME):{"state":"active","endpoints":{"observer":{}}}
        }});
        let banner = Arc::new(roster.update(&left, false, ME).unwrap()).for_banner();
        assert_eq!(banner.count, 1);
        assert_eq!(banner.people[0].name, "Guest");
        let stale = json!({"sequenceNumber":2,"participants":{
            (ME):{"state":"active","endpoints":{"desktop":{"call":{}}}}
        }});
        assert!(roster.update(&stale, false, ME).is_none());
    }

    #[test]
    fn only_other_people_in_the_meeting_appear() {
        let mut roster = PreviewRoster::default();
        let snapshot = json!({"sequenceNumber": 8, "participants": {
            "8:orgid:me": {"state":"active"},
            "28:recorder": {"state":"active"},
            "8:orgid:left": {"state":"inactive"},
            "8:orgid:preview": {"state":"active", "endpoints":{"e":{}}},
            "8:orgid:preheated": {"state":"active", "endpoints":{"e":{"call":{}, "endpointState":{"endpointProperties":{"preheatProperties":1}}}}},
            "8:orgid:waiting": {"state":"active", "endpoints":{"e":{"lobby":{}}}},
            "8:orgid:a": {"state":"active", "details":{"displayName":"Ana"}, "endpoints":{"e":{"call":{}}, "phone":{"call":{}}}},
            "8:guest:b": {"state":"active", "endpoints":{"e":{"call":{}}}}
        }});
        let attendance = roster.update(&snapshot, true, ME).unwrap();
        assert_eq!(attendance.count, 2);
        assert_eq!(
            attendance.people,
            [Attendee {
                user_id: Some("a".into()),
                name: "Ana".into()
            }]
        );
        let change = json!({"sequenceNumber":9, "participants":{
            "8:orgid:a":null,
            "8:orgid:waiting":{"state":"active","details":{"displayName":"Bo"},"endpoints":{"e":{"call":{}}}}
        }});
        let attendance = roster.update(&change, false, ME).unwrap();
        assert_eq!(attendance.count, 2);
        assert_eq!(attendance.people[0].name, "Bo");
        assert!(roster.update(&snapshot, true, ME).is_none());
    }

    #[test]
    fn reordered_deltas_update_other_members_without_reviving_departures() {
        let mut roster = PreviewRoster::default();
        let list = json!({"sequenceNumber":5, "participants":{
            "8:orgid:a":{"version":2, "state":"active", "details":{"displayName":"Ana"}}
        }});
        roster.update(&list, true, ME).unwrap();
        let leave = json!({"sequenceNumber":8, "participants":{"8:orgid:a":null}});
        assert_eq!(roster.update(&leave, false, ME).unwrap().count, 0);
        let delayed = json!({"sequenceNumber":7, "participantCounts":{"totalParticipants":2}, "participants":{
            "8:orgid:a":{"state":"active"},
            "8:orgid:b":{"state":"active", "details":{"displayName":"Bo"}}
        }});
        let attendance = roster.update(&delayed, false, ME).unwrap();
        assert_eq!(attendance.count, 1);
        assert_eq!(attendance.people[0].name, "Bo");
        let older = json!({"sequenceNumber":6, "participants":{"8:orgid:b":null}});
        assert!(roster.update(&older, false, ME).is_none());
        let before_snapshot =
            json!({"sequenceNumber":4, "participants":{"8:orgid:c":{"state":"active"}}});
        assert!(roster.update(&before_snapshot, false, ME).is_none());
    }

    #[test]
    fn delayed_snapshot_fills_in_missing_people_without_losing_newer_arrivals() {
        let mut roster = PreviewRoster::default();
        let first = json!({"sequenceNumber":5, "participants":{"a":{"state":"active"}}});
        let latest = json!({"sequenceNumber":7, "participants":{"c":{"state":"active"}}});
        let delayed = json!({"sequenceNumber":6, "participants":{
            "a":{"state":"active"}, "b":{"state":"active"}
        }, "participantCounts":{"totalParticipants":2}});
        assert_eq!(roster.update(&first, true, ME).unwrap().count, 1);
        assert_eq!(roster.update(&latest, false, ME).unwrap().count, 2);
        assert_eq!(roster.update(&delayed, true, ME).unwrap().count, 3);
        assert!(roster.update(&first, true, ME).is_none());
    }

    #[test]
    fn a_partial_answer_allows_queued_names_only_for_people_it_omitted() {
        let mut roster = PreviewRoster::default();
        let answer = json!({"sequenceNumber":9, "participantCounts":{"totalParticipants":3},
            "participants":{"8:orgid:me":{"state":"active"}, "gone":{"state":"inactive"}}});
        let initial = roster.update(&answer, true, ME).unwrap();
        assert_eq!(initial.count, 2);
        assert!(initial.people.is_empty());

        let queued = json!({"sequenceNumber":7, "participantCounts":{"totalParticipants":5},
        "participants":{
            "gone":{"state":"active","details":{"displayName":"Gone"}},
            "a":{"state":"active","details":{"displayName":"Ana"}}
        }});
        let attendance = roster.update(&queued, false, ME).unwrap();
        assert_eq!(attendance.count, 2);
        assert_eq!(attendance.people.len(), 1);
        assert_eq!(attendance.people[0].name, "Ana");

        let full = json!({"type":"MultiPartyEndpoint","sequenceNumber":9,"participants":{}});
        assert_eq!(
            roster.update(&full, false, ME).unwrap(),
            Attendance::default()
        );
        assert!(roster.update(&queued, false, ME).is_none());
    }

    #[test]
    fn a_count_only_answer_allows_names_at_the_same_sequence() {
        let mut roster = PreviewRoster::default();
        let answer = json!({"sequenceNumber":5, "participantCounts":{"totalParticipants":1}});
        assert_eq!(roster.update(&answer, true, ME).unwrap().count, 1);
        let list = json!({"type":"MultiPartyEndpoint", "sequenceNumber":5, "participants":{
            "a":{"state":"active", "details":{"displayName":"Ana"}}
        }});
        let attendance = roster.update(&list, false, ME).unwrap();
        assert_eq!(attendance.count, 1);
        assert_eq!(attendance.people[0].name, "Ana");
        assert!(roster.update(&list, false, ME).is_none());
    }

    #[test]
    fn a_full_list_matching_a_count_update_restores_delta_counting() {
        let mut roster = PreviewRoster::default();
        let first = json!({"sequenceNumber":5, "participants":{"a":{"state":"active"}}});
        roster.update(&first, true, ME).unwrap();
        let count = json!({"sequenceNumber":6, "participantCounts":{"totalParticipants":2}});
        assert_eq!(roster.update(&count, false, ME).unwrap().count, 2);
        let list = json!({"type":"MultiPartyEndpoint", "sequenceNumber":6, "participants":{
            "a":{"state":"active", "details":{"displayName":"Ana"}},
            "b":{"state":"active", "details":{"displayName":"Bo"}}
        }});
        roster.update(&list, false, ME).unwrap();
        let joined = json!({"sequenceNumber":7, "participants":{
            "c":{"state":"active", "details":{"displayName":"Cam"}}
        }});
        let attendance = roster.update(&joined, false, ME).unwrap();
        assert_eq!(attendance.count, 3);
        assert_eq!(attendance.people.len(), 3);
    }

    #[test]
    fn count_only_admission_overrides_stale_lobby_membership() {
        let mut roster = PreviewRoster::default();
        let first = json!({"sequenceNumber":5, "participants":{
            "a":{"state":"active"}, "b":{"state":"active"},
            "c":{"state":"active","endpoints":{"pc":{"lobby":{}}}}
        }, "participantCounts":{"totalParticipants":3,"lobbyParticipants":1}});
        assert_eq!(roster.update(&first, true, ME).unwrap().count, 2);
        let admitted = json!({"sequenceNumber":7,
            "participantCounts":{"totalParticipants":3,"lobbyParticipants":0}});
        assert_eq!(roster.update(&admitted, false, ME).unwrap().count, 3);
        let mut delayed = first;
        delayed["sequenceNumber"] = json!(6);
        assert_eq!(roster.update(&delayed, true, ME).unwrap().count, 3);

        let mut roster = PreviewRoster::default();
        roster.update(&delayed, true, ME).unwrap();
        let mut admitted = admitted;
        admitted["participants"] = json!({});
        assert_eq!(roster.update(&admitted, false, ME).unwrap().count, 3);
    }

    #[test]
    fn an_older_partial_list_cannot_raise_a_newer_headcount() {
        let mut roster = PreviewRoster::default();
        let count = json!({"sequenceNumber":5,"participantCounts":{"totalParticipants":2}});
        roster.update(&count, true, ME).unwrap();
        let delayed = json!({"sequenceNumber":4, "participants":{
            "a":{"state":"active","details":{"displayName":"Ana"}},
            "b":{"state":"active","details":{"displayName":"Bo"}},
            "c":{"state":"active","details":{"displayName":"Cam"}}
        }});
        let attendance = roster.update(&delayed, false, ME).unwrap();
        assert_eq!(attendance.count, 2);
        assert!(attendance.people.is_empty());
        let edit = json!({"sequenceNumber":6, "participants":{
            "a":{"state":"active","details":{"displayName":"Anna"}}
        }});
        assert_eq!(roster.update(&edit, false, ME).unwrap().count, 2);
    }

    #[test]
    fn a_partial_list_can_confirm_more_people_than_the_last_headcount() {
        let mut roster = PreviewRoster::default();
        let count = json!({"sequenceNumber":5,"participantCounts":{"totalParticipants":2}});
        roster.update(&count, true, ME).unwrap();
        let names = json!({"sequenceNumber":6, "participants":{
            "a":{"state":"active","details":{"displayName":"Ana"}},
            "b":{"state":"active","details":{"displayName":"Bo"}}
        }});
        roster.update(&names, false, ME).unwrap();
        let arrival = json!({"sequenceNumber":7, "participants":{
            "c":{"state":"active","details":{"displayName":"Cam"}}
        }});
        let attendance = roster.update(&arrival, false, ME).unwrap();
        assert_eq!(attendance.count, 3);
        assert_eq!(attendance.people.len(), 3);
        let departure = json!({"sequenceNumber":8,"participants":{"c":null}});
        assert_eq!(roster.update(&departure, false, ME).unwrap().count, 2);

        let mut roster = PreviewRoster::default();
        roster.update(
            &json!({"participantCounts":{"totalParticipants":0}}),
            true,
            ME,
        );
        assert_eq!(roster.update(&arrival, false, ME).unwrap().count, 1);
    }

    #[test]
    fn partial_deltas_keep_the_last_count_until_new_totals_or_a_full_list() {
        let mut roster = PreviewRoster::default();
        let snapshot = json!({"sequenceNumber":1, "participantCounts":{"totalParticipants":5, "lobbyParticipants":2}});
        assert_eq!(roster.update(&snapshot, true, ME).unwrap().count, 3);
        let delta = json!({"sequenceNumber":3, "participants":{
            "8:orgid:a":{"state":"active", "details":{"displayName":"Ana"}}
        }});
        let attendance = roster.update(&delta, false, ME).unwrap();
        assert_eq!(attendance.count, 3);
        assert_eq!(attendance.people[0].name, "Ana");
        let count = json!({"sequenceNumber":2, "participantCounts":{"totalParticipants":4}});
        assert_eq!(roster.update(&count, false, ME).unwrap().count, 4);
        let newer = json!({"sequenceNumber":5, "participantCounts":{"totalParticipants":6}});
        assert_eq!(roster.update(&newer, false, ME).unwrap().count, 6);
        let late = json!({"sequenceNumber":4, "participantCounts":{"totalParticipants":1}, "participants":{"8:orgid:a":null}});
        let attendance = roster.update(&late, false, ME).unwrap();
        assert_eq!(attendance.count, 6);
        assert!(attendance.people.is_empty());
        let empty = json!({"type":"MultiPartyEndpoint", "sequenceNumber":6, "participants":{}});
        assert_eq!(roster.update(&empty, false, ME).unwrap().count, 0);
    }

    #[test]
    fn a_count_without_names_excludes_the_lobby_and_preheated_clients() {
        let mut roster = PreviewRoster::default();
        let snapshot = json!({"participantCounts":{"totalParticipants":8, "lobbyParticipants":2,"preheatedParticipants":1}});
        let attendance = roster.update(&snapshot, true, ME).unwrap();
        assert_eq!(attendance.count, 5);
        assert!(attendance.people.is_empty());
        let ended = json!({"participantCounts":{"totalParticipants":0}});
        assert_eq!(roster.update(&ended, false, ME).unwrap().count, 0);
    }

    #[test]
    fn a_delta_without_an_initial_snapshot_is_not_a_headcount() {
        let mut roster = PreviewRoster::default();
        let mut delta = json!({"participants":{"8:orgid:a":{"state":"active","details":{"displayName":"Ana"}}}});
        assert_eq!(roster.update(&delta, false, ME).unwrap().count, 0);
        delta["participantCounts"] = json!({"totalParticipants":5});
        let attendance = roster.update(&delta, false, ME).unwrap();
        assert_eq!(attendance.count, 5);
        assert_eq!(attendance.people.len(), 1);
    }
}
