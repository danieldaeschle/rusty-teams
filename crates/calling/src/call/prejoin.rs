use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use chatsvc::TrouterCallback;
use serde_json::Value;
use tokio::sync::{mpsc, watch};

use super::recovery::Recovery;
use super::teardown::{RemoteCall, poll_broker};
use crate::CallEngine;
use crate::roster::{Member, Roster, snapshot_is_partial};
use crate::signaling::{LeaveReason, MeetingTarget, Signaling, routed_url};
use crate::timeline::Timeline;
use crate::trouter_events::{CallEvent, classify, decode_body};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Attendance {
    pub count: usize,
    pub people: Vec<Attendee>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Attendee {
    pub user_id: Option<String>,
    pub name: String,
}

#[derive(Default)]
struct PreviewRoster {
    roster: Roster,
    complete: bool,
    snapshot_sequence: Option<u64>,
    count_sequence: Option<u64>,
    last_count: Option<usize>,
}

impl PreviewRoster {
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
                self.roster = Roster::default();
            }
            self.roster.apply_preview_snapshot(body);
            // A partial answer leaves queued names for omitted people valid.
            // Roster checks versions and departures for everyone it listed.
            if full_snapshot {
                self.snapshot_sequence = sequence.or(self.snapshot_sequence);
                // A delayed full list cannot replace a newer headcount.
                self.complete = !stale_count || self.complete;
            }
        } else if !self.roster.apply(body) && stale_count {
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
            if total > known {
                self.complete = false;
            } else if total < known && !has_list {
                // We can't tell whose names to show. Keep known exclusions
                // for subsequent totals and arrivals after this count.
                self.roster.retain_preview_members(sequence, |member| {
                    arrived_later(member) || (total > 0 && member.joined && excluded_member(member))
                });
                self.complete = false;
            }
        }
        let mut attendance = Attendance::default();
        let mut excluded = 0;
        let mut later_arrivals = 0;
        let mut confirmed_since_count = 0;
        for member in self.roster.members().iter().filter(|member| member.joined) {
            if excluded_member(member) {
                excluded += usize::from(!arrived_later(member));
                continue;
            }
            later_arrivals += usize::from(arrived_later(member));
            if self
                .count_sequence
                .is_none_or(|seq| member.membership_since >= seq)
            {
                confirmed_since_count += 1;
            }
            attendance.count += 1;
            if !member.display_name.trim().is_empty() {
                attendance.people.push(Attendee {
                    user_id: member.mri.strip_prefix("8:orgid:").map(str::to_owned),
                    name: member.display_name.clone(),
                });
            }
        }
        if let Some(total) = total {
            let lobby = counts["lobbyParticipants"].as_u64().unwrap_or_default() as usize;
            let preheated = counts["preheatedParticipants"].as_u64().unwrap_or_default() as usize;
            let in_meeting = total
                .saturating_sub(lobby)
                .saturating_sub(preheated)
                .saturating_sub(excluded);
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
        } else {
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

impl CallEngine {
    /// A separate participant and callback route, with no media invitation.
    /// Dropping the pending join closes the receiver, including during setup.
    pub async fn watch_prejoin(
        &self,
        target: &MeetingTarget,
        live_url: Option<&str>,
        updates: watch::Sender<Arc<Attendance>>,
        report: impl Fn(&str),
    ) {
        let inner = &self.inner;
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
        let links = inner.callback_links();
        let mut callbacks = inner.register_route(&links);
        // Teams subscribes to the conversation that already owns the meeting.
        // The cached address can expire between opening the chat and clicking Join.
        let mut owner = live_url.map(str::to_owned);
        let mut moves = 0;
        let conversation = loop {
            let subscription = match owner.as_deref() {
                Some(url) => match signaling
                    .subscribe_meeting_at(url, &from, &links, target)
                    .await
                {
                    Err(_) if !updates.is_closed() => {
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
            let mut roster = PreviewRoster::default();
            if let Some(snapshot) = &conversation.roster
                && let Some(attendance) = roster.update(snapshot, true, &from.mri)
            {
                report(if attendance.count == 0 {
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
            if moved_to.is_none() || moves == MOST_MOVES {
                break conversation;
            }
            moves += 1;
            owner = moved_to;
        };
        inner.unregister_route(links.call_id());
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
        let codes = ["code", "subCode", "phrase"]
            .iter()
            .filter_map(|key| Some(format!(" {key}={}", end.get(key)?)))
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
    fn a_running_meeting_names_the_conversation_to_subscribe_to() {
        let end = |code: u64, url: &str| {
            let body = json!({"conversationEnd": {
                "code": code, "subCode": 5704, "conversationUrl": {"Location": url},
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
