use super::*;
use futures_util::future::BoxFuture;
use serde_json::Value;

/// Probe once per interruption. Keep polling the same future across media ticks,
/// even if media recovers independently while the socket is still half-open.
#[derive(Default)]
pub(super) struct MediaProbe<'a> {
    deadline: Option<Instant>,
    restart: Option<Instant>,
    pending: Option<BoxFuture<'a, chatsvc::Confirmed>>,
}

impl<'a> MediaProbe<'a> {
    pub(super) fn interrupted(&self) -> bool {
        self.deadline.is_some()
    }

    pub(super) fn observe(
        &mut self,
        deadline: Option<Instant>,
        window: Duration,
        meeting: bool,
        failed: bool,
        check: impl Future<Output = chatsvc::Confirmed> + Send + 'a,
    ) {
        if self.deadline == deadline {
            return;
        }
        self.deadline = deadline;
        // Give meetings ten seconds for natural recovery; direct calls keep #902’s five.
        // Shorter custom windows retain the same split and the original hard deadline.
        let grace = (window / 3).min(if meeting {
            PASSIVE_RECONNECT
        } else {
            Duration::from_secs(5)
        });
        self.restart = deadline.map(|end| end - window + grace);
        let Some(restart) = self.restart else { return };
        self.pending = Some(Box::pin(async move {
            tokio::time::timeout_at(restart, async {
                if meeting && !failed {
                    // Allow transient drops to settle and pre-drop frames to age out
                    // of the native Trouter socket's three-second freshness check.
                    tokio::time::sleep(Duration::from_secs(3)).await;
                }
                check.await
            })
            .await
            .unwrap_or(chatsvc::Confirmed::Unconfirmed)
        }));
    }

    pub(super) fn restart_at(
        &self,
        requested: bool,
        attempted: bool,
        now: Instant,
    ) -> Option<Instant> {
        let restart = self.restart?;
        if now >= self.deadline? {
            return None;
        }
        // Explicit failures and glare retries need not wait out the grace period.
        if requested {
            return Some(now);
        }
        (!attempted && self.pending.is_none()).then_some(restart)
    }

    pub(super) async fn complete(&mut self) -> chatsvc::Confirmed {
        let Some(probe) = &mut self.pending else {
            return std::future::pending().await;
        };
        let outcome = probe.await;
        self.pending = None;
        outcome
    }
}

#[derive(Default)]
pub(super) struct Recovery {
    due: Option<Instant>,
    // A successful link repair can have an empty response. Give the meeting
    // one more opportunity to supply a full list, independently of leg repair.
    roster_due: Option<Instant>,
    want_snapshot: bool,
    /// Until the last refresh of a reconnect answered: a missed mute may still come.
    pub(super) reconnecting: bool,
    report_delta: bool,
    request: Option<BoxFuture<'static, Refresh>>,
    retries: usize,
    periodic: bool,
    // None until the first refresh; it may have run before a leg existed.
    attempted_leg: Option<Option<String>>,
}

pub(super) struct Refresh {
    pub(super) snapshot: Option<Value>,
    failed: bool,
    roster_only: bool,
}

impl Recovery {
    pub(super) fn reconnect(&mut self, meeting: bool) {
        self.schedule();
        self.want_snapshot = meeting;
        self.reconnecting = true;
        self.report_delta = meeting;
    }

    pub(super) fn roster_push(&mut self, roster: &Roster, body: &Value) -> Option<&'static str> {
        if !body["participants"].is_object() || roster.stale_snapshot(body) {
            return None;
        }
        let full = body["type"] == "MultiPartyEndpoint";
        // Even an advancing callback may have been queued before message loss.
        // Report it, but only a refresh response can satisfy the snapshot request.
        if full && !roster.advances_snapshot(body) {
            return None;
        }
        let first = std::mem::take(&mut self.report_delta);
        first.then_some(if full {
            "received full endpoint roster"
        } else {
            "roster deltas resumed"
        })
    }

    pub(super) fn observe_leg(&mut self, leg: Option<&str>) {
        if self
            .attempted_leg
            .as_ref()
            .is_some_and(|old| old.as_deref() != leg)
        {
            self.attempted_leg = None;
            self.schedule();
        }
    }

    pub(super) fn schedule(&mut self) {
        // The endpoint announcement and message-loss notice often arrive together.
        self.due = Some(Instant::now() + Duration::from_millis(250));
        self.roster_due = None;
        self.retries = 0;
        self.periodic = false;
    }

    pub(super) fn keep_alive(&mut self) {
        // Bring a delayed repair forward instead of replacing it with a
        // weaker heartbeat. A repair in flight renews both subscriptions.
        if self.request.is_none() {
            self.periodic = self.due.is_none();
            self.due = Some(Instant::now());
            self.retries = 0;
        }
    }

    // Keep the request across select! turns, but drop it when the call ends.
    // Serialize refreshes so an older address cannot be written after a newer one.
    pub(super) async fn next(&mut self) -> Option<Refresh> {
        if let Some(request) = &mut self.request {
            let result = request.await;
            self.request = None;
            return Some(result);
        }
        match self.due.or(self.roster_due) {
            Some(at) => sleep_until(at).await,
            None => std::future::pending().await,
        }
        None
    }

    pub(super) fn start(
        &mut self,
        remote: &RemoteCall,
        links: &CallbackLinks,
        leg: Option<String>,
    ) {
        let roster_only = self.due.is_none() && self.roster_due.is_some();
        // A heartbeat before the retry deadline may also fetch a snapshot,
        // but an empty heartbeat must not spend the delayed attempt.
        if roster_only {
            self.roster_due = None;
        }
        self.due = None;
        let periodic = std::mem::take(&mut self.periodic);
        if !remote.conversation.links.contains_key("notificationLinks") {
            self.want_snapshot = false;
        }
        if !periodic && !roster_only {
            self.attempted_leg = Some(leg.clone());
        }
        let remote = remote.clone();
        let links = links.clone();
        self.request = Some(Box::pin(async move {
            let conversation = async {
                if !remote.conversation.links.contains_key("notificationLinks") {
                    return Ok(None);
                }
                remote
                    .signaling
                    .refresh_conversation_links(&remote.conversation, &remote.participant, &links)
                    .await
            };
            let media = async {
                if !roster_only && let Some(url) = leg {
                    if periodic {
                        remote.signaling.keep_call_alive(&url).await?;
                    } else {
                        remote.signaling.refresh_call_links(&url, &links).await?;
                    }
                }
                Ok::<_, Error>(())
            };
            let wait = Duration::from_secs(15);
            let (roster, call) = tokio::join!(timeout(wait, conversation), timeout(wait, media));
            Refresh {
                failed: !matches!(roster, Ok(Ok(_))) || !matches!(call, Ok(Ok(()))),
                roster_only,
                snapshot: roster.ok().and_then(Result::ok).flatten(),
            }
        }));
    }

    pub(super) fn finish(
        &mut self,
        result: Refresh,
        mut record: impl FnMut(&'static str),
    ) -> Option<Value> {
        if self.due.is_some() {
            return None; // another reconnect superseded this response
        }
        if result.failed {
            if result.roster_only {
                self.reconnecting = false;
                record("roster retry failed");
                return None;
            }
            record("link refresh failed");
            if let Some(delay) = [2, 5, 15, 30].get(self.retries) {
                self.retries += 1;
                // A failed heartbeat needs both links repaired. Include the
                // leg in the already scheduled retry rather than delaying it.
                self.due = Some(
                    self.roster_due
                        .take()
                        .unwrap_or_else(|| Instant::now() + Duration::from_secs(*delay)),
                );
            }
        }
        if result.snapshot.as_ref().is_some_and(|body| {
            body["participants"].is_object() && !crate::roster::snapshot_is_partial(body)
        }) {
            self.want_snapshot = false;
            self.roster_due = None;
            self.report_delta = false;
            record("received roster snapshot");
        } else if !result.failed && std::mem::take(&mut self.want_snapshot) {
            self.roster_due = Some(Instant::now() + Duration::from_secs(2));
            record("no roster snapshot, retrying conversation once");
        } else {
            record("no roster snapshot");
        }
        self.reconnecting &= self.due.is_some() || self.roster_due.is_some();
        result.snapshot
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chatsvc::Confirmed;
    use serde_json::json;

    #[tokio::test]
    async fn direct_restart_keeps_five_seconds_and_failure_bypasses_the_probe() {
        let mut probe = MediaProbe::default();
        let now = Instant::now();
        probe.observe(
            Some(now + RECONNECT_WINDOW),
            RECONNECT_WINDOW,
            false,
            false,
            std::future::ready(Confirmed::Alive),
        );
        assert_eq!(probe.restart_at(true, false, now), Some(now));
        assert_eq!(probe.complete().await, Confirmed::Alive);
        assert_eq!(
            probe.restart_at(false, false, now),
            Some(now + Duration::from_secs(5))
        );
    }

    #[tokio::test]
    async fn a_stalled_socket_cannot_consume_the_ice_recovery_window() {
        let mut probe = MediaProbe::default();
        let now = Instant::now();
        let end = now + Duration::from_secs(20);
        probe.observe(
            Some(end),
            RECONNECT_WINDOW,
            true,
            false,
            std::future::pending(),
        );
        assert_eq!(probe.complete().await, Confirmed::Unconfirmed);
        assert_eq!(probe.restart_at(false, false, now), Some(now));
        assert_eq!(probe.restart_at(false, true, now), None);
        assert_eq!(probe.restart_at(true, true, end), None);
    }

    #[tokio::test]
    async fn natural_recovery_cancels_ice_and_the_next_route_change_gets_a_fresh_window() {
        let mut probe = MediaProbe::default();
        let now = Instant::now();
        let end = now + Duration::from_secs(30);
        let check = || std::future::ready(Confirmed::Alive);
        probe.observe(Some(end), RECONNECT_WINDOW, true, false, check());
        probe.observe(None, RECONNECT_WINDOW, true, false, check());
        assert_eq!(probe.restart_at(false, false, now), None);

        let later = now + Duration::from_secs(5);
        let next_end = later + RECONNECT_WINDOW;
        probe.observe(Some(next_end), RECONNECT_WINDOW, true, true, check());
        assert_eq!(probe.complete().await, Confirmed::Alive);
        assert_eq!(probe.restart_at(true, false, later), Some(later));
        assert_eq!(
            probe.restart_at(false, false, later),
            Some(later + Duration::from_secs(10))
        );
        assert_eq!(probe.restart_at(false, true, later), None);
        assert_eq!(probe.restart_at(true, true, later), Some(later));
    }

    #[tokio::test]
    async fn a_leg_adopted_during_a_refresh_supersedes_even_a_successful_skip() {
        for leg in [None, Some("previous".to_owned())] {
            let mut recovery = Recovery {
                attempted_leg: Some(leg),
                request: Some(Box::pin(async {
                    Refresh {
                        snapshot: Some(json!({"participants":{}})),
                        failed: false,
                        roster_only: false,
                    }
                })),
                ..Default::default()
            };
            recovery.observe_leg(Some("active"));
            let old = recovery.next().await.unwrap();
            assert!(recovery.finish(old, |_| panic!("obsolete leg")).is_none());
            let due = recovery.due.unwrap();
            recovery.observe_leg(Some("active"));
            assert_eq!(recovery.due, Some(due));
        }
    }

    #[tokio::test]
    async fn periodic_renewal_still_runs_after_the_last_callback_retry_failed() {
        let mut recovery = Recovery {
            retries: 4,
            ..Default::default()
        };
        recovery.finish(
            Refresh {
                snapshot: None,
                failed: true,
                roster_only: false,
            },
            |_| {},
        );
        assert!(recovery.due.is_none());
        recovery.keep_alive();
        assert!(recovery.next().await.is_none());
        assert!(recovery.periodic);
    }

    #[test]
    fn a_heartbeat_snapshot_satisfies_the_retry_but_failure_keeps_its_deadline() {
        let deadline = Instant::now() + Duration::from_secs(1);
        for failed in [false, true] {
            let mut recovery = Recovery {
                roster_due: Some(deadline),
                ..Default::default()
            };
            let snapshot = (!failed).then(|| json!({"participants":{}}));
            let received = recovery.finish(
                Refresh {
                    snapshot: snapshot.clone(),
                    failed,
                    roster_only: false,
                },
                |_| {},
            );
            assert_eq!(received, snapshot);
            assert_eq!(recovery.due, failed.then_some(deadline));
            assert!(recovery.roster_due.is_none());
        }
    }

    #[tokio::test]
    async fn a_second_disconnect_supersedes_the_pending_roster() {
        let mut recovery = Recovery::default();
        let (tx, rx) = tokio::sync::oneshot::channel();
        recovery.request = Some(Box::pin(async move { rx.await.unwrap() }));
        recovery.schedule();
        recovery.schedule();
        assert!(
            tx.send(Refresh {
                snapshot: Some(json!({"participants":{}})),
                failed: false,
                roster_only: false,
            })
            .is_ok()
        );
        let old = recovery.next().await.unwrap();
        assert!(
            recovery
                .finish(old, |_| panic!("obsolete result"))
                .is_none()
        );
        assert!(recovery.due.is_some());
    }

    #[test]
    fn a_partial_answer_is_applied_and_retried_once_until_a_complete_one() {
        let answer = |participants: Value| Refresh {
            snapshot: Some(json!({
                "participantCounts": {"totalParticipants": 3},
                "participants": participants,
            })),
            failed: false,
            roster_only: false,
        };
        let mut recovery = Recovery::default();
        recovery.reconnect(true);
        recovery.due = None;
        let mut events = Vec::new();
        let partial = answer(json!({"me": {"state": "active"}}));
        let snapshot = partial.snapshot.clone();
        assert_eq!(
            recovery.finish(partial, |event| events.push(event)),
            snapshot
        );
        assert_eq!(events, ["no roster snapshot, retrying conversation once"]);
        assert!(recovery.roster_due.is_some());

        events.clear();
        let complete = answer(json!({
            "me": {"state": "active"},
            "a": {"state": "active"},
            "b": {"state": "active"},
        }));
        assert!(
            recovery
                .finish(complete, |event| events.push(event))
                .is_some()
        );
        assert_eq!(events, ["received roster snapshot"]);
        assert!(recovery.roster_due.is_none());
    }

    #[test]
    fn empty_refresh_retries_once_only_for_a_reconnecting_meeting() {
        let empty = || Refresh {
            snapshot: None,
            failed: false,
            roster_only: false,
        };
        let mut recovery = Recovery::default();
        recovery.reconnect(false);
        recovery.due = None;
        recovery.finish(empty(), |_| {});
        assert!(recovery.roster_due.is_none());
        assert!(!recovery.reconnecting);
        recovery.reconnect(true);
        recovery.due = None;
        recovery.finish(empty(), |_| {});
        assert!(recovery.reconnecting, "the roster is asked for again");
        assert!(recovery.roster_due.take().is_some());
        recovery.finish(empty(), |_| {});
        assert!(recovery.roster_due.is_none());
        assert!(!recovery.reconnecting);
        recovery.reconnect(true);
        recovery.due = None;
        recovery.finish(empty(), |_| {});
        let roster = Roster::default();
        let delta = json!({"type":"Delta","participants":{"a":{"state":"active"}}});
        assert!(recovery.roster_push(&roster, &delta).is_some());
        assert!(recovery.roster_due.is_some());
        let full = json!({"type":"MultiPartyEndpoint","sequenceNumber":1,"participants":{}});
        assert!(recovery.roster_push(&roster, &full).is_none());
        assert!(recovery.roster_due.take().is_some());
        let mut events = Vec::new();
        recovery.finish(
            Refresh {
                failed: true,
                roster_only: true,
                snapshot: None,
            },
            |event| events.push(event),
        );
        assert_eq!(events, ["roster retry failed"]);
        assert!(recovery.due.is_none() && recovery.roster_due.is_none());
    }

    #[test]
    fn replayed_roster_cannot_cancel_the_retry_for_a_missed_mute() {
        let mut roster = Roster::default();
        let mut full = json!({"type":"MultiPartyEndpoint","sequenceNumber":5,
            "participants":{"a":{"endpoints":{"ep":{"call":{},"endpointState":{"state":{"isMuted":false}}}}}}});
        roster.apply_snapshot(&full);
        let mut recovery = Recovery::default();
        recovery.reconnect(true);
        assert!(recovery.roster_push(&roster, &full).is_none());
        // A previously unseen list overtook the disconnect notification.
        full["sequenceNumber"] = json!(6);
        assert!(recovery.roster_push(&roster, &full).is_some());
        roster.apply(&full);
        recovery.due = None;
        recovery.finish(
            Refresh {
                snapshot: None,
                failed: false,
                roster_only: false,
            },
            |_| {},
        );
        let retry = recovery.roster_due.unwrap();
        for seq in [Value::Null, json!(4), json!(5)] {
            full["sequenceNumber"] = seq;
            assert!(recovery.roster_push(&roster, &full).is_none());
            assert_eq!(recovery.roster_due, Some(retry));
        }
        full["sequenceNumber"] = json!(7);
        recovery.roster_push(&roster, &full);
        roster.apply(&full);
        assert_eq!(recovery.roster_due.take(), Some(retry));
        assert!(!roster.entries()[0].muted);
        full["sequenceNumber"] = json!(8);
        full["participants"]["a"]["endpoints"]["ep"]["endpointState"]["state"]["isMuted"] =
            json!(true);
        let snapshot = recovery
            .finish(
                Refresh {
                    snapshot: Some(full),
                    failed: false,
                    roster_only: true,
                },
                |_| {},
            )
            .unwrap();
        assert!(roster.apply_snapshot(&snapshot));
        assert!(roster.entries()[0].muted);
        assert!(recovery.roster_due.is_none());
    }

    #[test]
    fn a_failed_media_refresh_still_repairs_missed_joins_and_departures() {
        let mut roster = crate::roster::Roster::default();
        roster.apply_snapshot(&json!({"sequenceNumber": 1, "participants": {
            "gone": {"state":"active"}, "leaving": {"state":"active"}
        }}));
        roster.apply(&json!({"sequenceNumber": 6, "participants": {
            "leaving": null, "newer": {"state":"active"}
        }}));
        let mut recovery = Recovery::default();
        let result = Refresh {
            failed: true,
            roster_only: false,
            snapshot: Some(
                json!({"type":"Delta", "sequenceNumber": 5, "participants": {
                    "joined": {"state":"active"}, "leaving": {"state":"active"}
                }}),
            ),
        };
        let mut events = Vec::new();
        let snapshot = recovery.finish(result, |event| events.push(event)).unwrap();
        assert_eq!(events, ["link refresh failed", "received roster snapshot"]);
        assert!(recovery.due.is_some());
        assert!(roster.apply_snapshot(&snapshot));
        let mut ids: Vec<_> = roster.members().iter().map(|m| m.mri.as_str()).collect();
        ids.sort();
        assert_eq!(ids, ["joined", "newer"]);
    }
}
