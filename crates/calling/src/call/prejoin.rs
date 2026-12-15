use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use chatsvc::TrouterCallback;
use serde_json::Value;
use tokio::sync::{mpsc, watch};

use super::teardown::poll_broker;
use crate::CallEngine;
use crate::roster::Roster;
use crate::signaling::{LeaveReason, MeetingTarget};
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
    sequence: Option<u64>,
}

impl PreviewRoster {
    fn update(&mut self, body: &Value, snapshot: bool, own_mri: &str) -> Option<Attendance> {
        let sequence = body["sequenceNumber"].as_u64();
        if let (Some(next), Some(last)) = (sequence, self.sequence)
            && next <= last
        {
            return None;
        }
        self.sequence = sequence.or(self.sequence);
        let has_list = body["participants"].is_object();
        if snapshot || body["type"] == "MultiPartyEndpoint" {
            self.roster = Roster::default();
            self.roster.apply_snapshot(body);
            self.complete = has_list;
        } else {
            self.roster.apply(body);
        }

        let counts = &body["participantCounts"];
        let total = counts["totalParticipants"]
            .as_u64()
            .and_then(|n| usize::try_from(n).ok());
        // One delta only describes the people who changed. Never present its
        // length as the meeting size if we missed the initial roster.
        if let Some(total) = total {
            let known = self.roster.members().len();
            if total > known {
                self.complete = false;
            } else if total < known && !has_list {
                // A count-only decrease doesn't say which people left.
                self.roster = Roster::default();
                self.complete = false;
            }
        }
        let mut attendance = Attendance::default();
        let mut excluded = 0;
        for member in self.roster.members().iter().filter(|member| member.joined) {
            if member.mri.eq_ignore_ascii_case(own_mri) || member.mri.starts_with("28:") {
                excluded += 1;
                continue;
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
            attendance.count = if self.complete {
                attendance.count.min(in_meeting)
            } else {
                in_meeting
            };
            if attendance.people.len() > attendance.count {
                attendance.people.clear();
            }
        } else if !self.complete {
            return has_list.then(Attendance::default);
        }
        Some(attendance)
    }

    async fn follow(
        mut self,
        mut callbacks: mpsc::UnboundedReceiver<TrouterCallback>,
        own_mri: &str,
        updates: &watch::Sender<Arc<Attendance>>,
    ) {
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
                CallEvent::ConversationEnd(_) | CallEvent::End(_) | CallEvent::Rejection(_) => {
                    break;
                }
                _ => {}
            }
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
        report: impl Fn(&'static str),
    ) {
        if updates.is_closed() {
            return;
        }
        let inner = &self.inner;
        let signaling = Arc::new(inner.signaling(Timeline::new(false)));
        let from = inner.participant(&uuid::Uuid::new_v4().to_string());
        let links = inner.callback_links();
        let callbacks = inner.register_route(&links);
        // Teams subscribes to the conversation that already owns the meeting.
        // The cached address can expire between opening the chat and clicking Join.
        let subscription = match live_url {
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
        tokio::select! {
            _ = updates.closed() => {}
            _ = roster.follow(callbacks, &from.mri, &updates) => {}
            _ = poll_broker(signaling.clone(), conversation.clone(), Arc::new(AtomicBool::new(true))),
                if conversation.links.contains_key("subscribe") => {}
        }
        inner.unregister_route(links.call_id());
        updates.send_replace(Arc::default());
        let _ = signaling
            .leave(&conversation, &from, LeaveReason::Cancel)
            .await;
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    const ME: &str = "8:orgid:me";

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
        let (send, callbacks) = mpsc::unbounded_channel();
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
        roster.follow(callbacks, ME, &updates).await;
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
