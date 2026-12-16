use super::*;
use futures_util::future::BoxFuture;
use serde_json::Value;

#[derive(Default)]
pub(super) struct Recovery {
    due: Option<Instant>,
    request: Option<BoxFuture<'static, Refresh>>,
    retries: usize,
}

pub(super) struct Refresh {
    snapshot: Option<Value>,
    failed: bool,
}

impl Recovery {
    pub(super) fn schedule(&mut self) {
        // The endpoint announcement and message-loss notice often arrive together.
        self.due = Some(Instant::now() + Duration::from_millis(250));
        self.retries = 0;
    }

    // Keep the request across select! turns, but drop it when the call ends.
    // Serialize refreshes so an older address cannot be written after a newer one.
    pub(super) async fn next(&mut self) -> Option<Refresh> {
        if let Some(request) = &mut self.request {
            let result = request.await;
            self.request = None;
            return Some(result);
        }
        match self.due {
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
        self.due = None;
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
                if let Some(url) = leg {
                    remote.signaling.refresh_call_links(&url, &links).await?;
                }
                Ok::<_, Error>(())
            };
            let wait = Duration::from_secs(15);
            let (roster, call) = tokio::join!(timeout(wait, conversation), timeout(wait, media));
            Refresh {
                failed: !matches!(roster, Ok(Ok(_))) || !matches!(call, Ok(Ok(()))),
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
            record("link refresh failed");
            if let Some(delay) = [2, 5, 15, 30].get(self.retries) {
                self.retries += 1;
                self.due = Some(Instant::now() + Duration::from_secs(*delay));
            }
        }
        record(if result.snapshot.is_some() {
            "received roster snapshot"
        } else {
            "no roster snapshot"
        });
        result.snapshot
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
