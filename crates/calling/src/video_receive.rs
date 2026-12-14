use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use libwebrtc::video_stream::native::NativeVideoStream;
use libwebrtc::video_track::RtcVideoTrack;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::roster::Roster;
use crate::signaling::Signaling;
use crate::timeline::Timeline;
use crate::video_frame::{FrameGate, VideoHub, VideoKey, picture_from_frame};
use crate::video_layout::{
    Assignment, SlotTable, SourceRequest, TileDetail, VideoRouter, VideoWant, plan_receive,
    prioritize, requests_for,
};
use crate::video_quality::VideoQuality;

const HISTORY_LIMIT: usize = 16;
const REQUEST_LABEL: &str = "POST applyChannelParameters";
const SHARE_RECOVERY_COOLDOWN: Duration = Duration::from_secs(15);
const SHARE_MAX_RECOVERY_ATTEMPTS: u8 = 3;

#[derive(Debug, Default)]
struct ShareResolutionTracker {
    last: Option<(u32, u32)>,
    peak_pixels: u64,
    last_recovery_at: Option<Instant>,
    attempts: u8,
}

#[derive(Debug, PartialEq, Eq)]
struct ShareResolutionObservation {
    change_detail: Option<String>,
    should_recover: bool,
}

impl ShareResolutionTracker {
    fn observe(&mut self, width: u32, height: u32, now: Instant) -> ShareResolutionObservation {
        let size = (width, height);
        let pixels = u64::from(width) * u64::from(height);
        let change_detail = match self.last {
            None => Some(format!("initial {width}x{height}")),
            Some(prev) if prev != size => {
                Some(format!("{}x{} -> {width}x{height}", prev.0, prev.1))
            }
            _ => None,
        };
        self.last = Some(size);
        let mut should_recover = false;
        if pixels >= self.peak_pixels {
            self.peak_pixels = pixels;
            self.attempts = 0;
        } else if pixels > 0
            && pixels.saturating_mul(2) <= self.peak_pixels
            && self.attempts < SHARE_MAX_RECOVERY_ATTEMPTS
            && self
                .last_recovery_at
                .is_none_or(|last| now.duration_since(last) >= SHARE_RECOVERY_COOLDOWN)
        {
            self.attempts += 1;
            self.last_recovery_at = Some(now);
            should_recover = true;
        }
        ShareResolutionObservation {
            change_detail,
            should_recover,
        }
    }
}

#[derive(Clone, Default)]
pub struct ScreenRecovery {
    target: Arc<Mutex<Option<(mpsc::UnboundedSender<QueuedRequest>, SourceRequest)>>>,
}

impl ScreenRecovery {
    fn set(&self, sender: mpsc::UnboundedSender<QueuedRequest>, request: SourceRequest) {
        *self.target.lock().expect("screen recovery lock") = Some((sender, request));
    }

    fn clear(&self) {
        *self.target.lock().expect("screen recovery lock") = None;
    }

    fn trigger(&self, timeline: &Timeline, width: u32, height: u32) {
        let active = self.target.lock().expect("screen recovery lock").clone();
        if let Some((sender, request)) = active {
            timeline.record(
                "share resolution recovery",
                format!(
                    "re-requesting mid {} source {:?} after drop to {width}x{height}",
                    request.mid, request.source
                ),
            );
            let _ = sender.send(QueuedRequest {
                request,
                route_after: Some(VideoKey::Screen),
            });
        }
    }
}

#[derive(Default)]
pub struct VideoCounters {
    pub received: AtomicU64,
    pub published: AtomicU64,
}

pub fn spawn_video_pump(
    track: RtcVideoTrack,
    mid: String,
    router: VideoRouter,
    hub: Arc<VideoHub>,
    counters: Arc<VideoCounters>,
    timeline: Timeline,
    screen_recovery: ScreenRecovery,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut stream = NativeVideoStream::new(track);
        let mut gates: HashMap<VideoKey, FrameGate> = HashMap::new();
        let mut share_resolution = ShareResolutionTracker::default();
        while let Some(frame) = stream.next().await {
            counters.received.fetch_add(1, Ordering::Relaxed);
            let Some(key) = router.key_for(&mid) else {
                continue;
            };
            let gate = gates
                .entry(key.clone())
                .or_insert_with(|| FrameGate::new(key.max_fps()));
            if !gate.admit(Instant::now()) {
                continue;
            }
            let Some(picture) = picture_from_frame(frame, key.max_width()) else {
                continue;
            };
            if key == VideoKey::Screen {
                let observation =
                    share_resolution.observe(picture.width, picture.height, Instant::now());
                if let Some(detail) = observation.change_detail {
                    timeline.record("share resolution", detail);
                }
                if observation.should_recover {
                    screen_recovery.trigger(&timeline, picture.width, picture.height);
                }
            }
            counters.published.fetch_add(1, Ordering::Relaxed);
            hub.publish(key, picture);
        }
    })
}

struct QueuedRequest {
    request: SourceRequest,
    route_after: Option<VideoKey>,
}

/// Sends source requests one at a time so their sequence numbers stay in order.
pub struct SourceRequester {
    queue: mpsc::UnboundedSender<QueuedRequest>,
    task: JoinHandle<()>,
}

impl SourceRequester {
    pub fn start(
        signaling: Arc<Signaling>,
        url: String,
        router: VideoRouter,
        hub: Arc<VideoHub>,
        timeline: Timeline,
    ) -> Self {
        let (queue, mut requests) = mpsc::unbounded_channel::<QueuedRequest>();
        let task = tokio::spawn(async move {
            let mut sequence_number = 0u64;
            while let Some(queued) = requests.recv().await {
                sequence_number += 1;
                let body = queued.request.body(sequence_number);
                match signaling.post_json(REQUEST_LABEL, &url, body).await {
                    Ok(()) => timeline.record(
                        "video source",
                        format!(
                            "mid {} source {:?} accepted",
                            queued.request.mid, queued.request.source
                        ),
                    ),
                    Err(error) => timeline.record("video source failed", error.to_string()),
                }
                if let Some(key) = queued
                    .route_after
                    .as_ref()
                    .filter(|key| router.key_for(&queued.request.mid).as_ref() != Some(key))
                {
                    hub.forget(key);
                }
                router.set(&queued.request.mid, queued.route_after);
            }
        });
        SourceRequester { queue, task }
    }

    fn send(&self, request: SourceRequest, route_after: Option<VideoKey>) {
        let _ = self.queue.send(QueuedRequest {
            request,
            route_after,
        });
    }
}

impl Drop for SourceRequester {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReceiveChange {
    pub screen_sharer: Option<Option<String>>,
}

pub struct VideoReceive {
    own_mri: String,
    router: VideoRouter,
    table: SlotTable,
    held: Vec<Option<Assignment>>,
    screen_held: Option<Assignment>,
    history: Vec<String>,
    wants: Option<Vec<VideoWant>>,
    requester: Option<SourceRequester>,
    screen_recovery: ScreenRecovery,
    incoming_enabled: bool,
    quality: VideoQuality,
    refresh_limits: bool,
}

impl VideoReceive {
    pub fn new(own_mri: String, router: VideoRouter) -> Self {
        VideoReceive {
            own_mri,
            router,
            table: SlotTable::default(),
            held: Vec::new(),
            screen_held: None,
            history: Vec::new(),
            wants: None,
            requester: None,
            screen_recovery: ScreenRecovery::default(),
            incoming_enabled: true,
            quality: VideoQuality::default(),
            refresh_limits: false,
        }
    }

    pub fn screen_recovery(&self) -> ScreenRecovery {
        self.screen_recovery.clone()
    }

    pub fn set_incoming_enabled(&mut self, enabled: bool) {
        self.incoming_enabled = enabled;
    }

    pub fn set_video_quality(&mut self, quality: VideoQuality) -> bool {
        if self.quality == quality {
            return false;
        }
        self.quality = quality;
        self.refresh_limits = true;
        true
    }

    pub fn set_wants(&mut self, wants: Vec<VideoWant>) -> bool {
        let changed = self.wants.as_ref() != Some(&wants);
        self.wants = Some(wants);
        changed
    }

    pub fn router(&self) -> &VideoRouter {
        &self.router
    }

    pub fn negotiated(&mut self, table: SlotTable, requester: Option<SourceRequester>) {
        self.requester = requester;
        self.screen_recovery.clear();
        self.held = vec![None; table.people.len()];
        self.screen_held = None;
        self.table = table;
    }

    pub fn replace_requester(&mut self, requester: SourceRequester) {
        self.requester = Some(requester);
        self.screen_recovery.clear();
        self.held.fill(None);
        self.screen_held = None;
    }

    pub fn is_ready(&self) -> bool {
        self.requester.is_some() && !self.table.is_empty()
    }

    pub fn note_speakers(&mut self, speakers: &[String]) -> bool {
        let Some(first) = speakers.iter().find(|mri| **mri != self.own_mri) else {
            return false;
        };
        if self.history.first() == Some(first) {
            return false;
        }
        self.history.retain(|mri| mri != first);
        self.history.insert(0, first.clone());
        self.history.truncate(HISTORY_LIMIT);
        true
    }

    pub fn reselect(&mut self, roster: &Roster) -> ReceiveChange {
        let mut change = ReceiveChange::default();
        let requester = self.requester.as_ref();

        // The roster knows who shares even when the mixer did not give us a subscription link.
        // Keep the stage indicator and route in sync regardless of that link.
        if let Some(slot) = self.table.screen.clone() {
            let wanted = roster
                .screen_share(&self.own_mri)
                .map(|(mri, source)| Assignment {
                    mri,
                    source,
                    detail: TileDetail::Stage,
                });
            if wanted != self.screen_held {
                let route_after = wanted.as_ref().map(|_| VideoKey::Screen);
                self.router.set(&slot.mid, route_after.clone());
                if let Some(requester) = requester {
                    let request = SourceRequest {
                        mid: slot.mid,
                        stream_id: slot.stream_id,
                        source: wanted.as_ref().map(|assignment| assignment.source),
                        screen: true,
                        detail: TileDetail::Stage,
                        quality: self.quality,
                    };
                    if request.source.is_some() {
                        self.screen_recovery
                            .set(requester.queue.clone(), request.clone());
                    } else {
                        self.screen_recovery.clear();
                    }
                    requester.send(request, route_after);
                }
                change.screen_sharer =
                    Some(wanted.as_ref().map(|assignment| assignment.mri.clone()));
                self.screen_held = wanted;
            }
        }

        let Some(requester) = requester else {
            return change;
        };
        let candidates = if self.incoming_enabled {
            prioritize(
                roster.video_candidates(&self.own_mri),
                &self.history,
                self.wants.as_deref(),
            )
        } else {
            Vec::new()
        };
        let next = plan_receive(&self.held, &candidates);
        let current = if self.refresh_limits {
            vec![None; self.held.len()]
        } else {
            self.held.clone()
        };
        for request in requests_for(&current, &next, &self.table.people, self.quality) {
            let slot = self
                .table
                .people
                .iter()
                .position(|slot| slot.mid == request.mid);
            let route_after = slot
                .and_then(|index| next[index].as_ref())
                .map(|assignment| VideoKey::Person(assignment.mri.clone()));
            let same_person = slot.is_some_and(|index| {
                self.held[index]
                    .as_ref()
                    .zip(next[index].as_ref())
                    .is_some_and(|(before, after)| before.mri == after.mri)
            });
            if !same_person {
                self.router.set(&request.mid, None);
            }
            requester.send(request, route_after);
        }
        self.held = next;
        self.refresh_limits = false;
        change
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::roster::Roster;
    use crate::video_layout::ReceiveSlot;

    #[test]
    fn a_remote_share_is_visible_without_a_subscription_link() {
        let mut roster = Roster::default();
        roster.apply(&json!({
            "type": "Delta",
            "sequenceNumber": 1,
            "participants": {
                "8:orgid:b": {
                    "version": 1,
                    "state": "active",
                    "details": {"displayName": "Bo"},
                    "endpoints": {"ep": {
                        "call": {"mediaStreams": [{
                            "type": "applicationsharing-video",
                            "direction": "sendonly",
                            "sourceId": 207
                        }]},
                        "endpointState": {"state": {"isMuted": false}}
                    }}
                }
            }
        }));
        let table = SlotTable {
            people: Vec::new(),
            screen: Some(ReceiveSlot {
                mid: "11".into(),
                stream_id: 207,
            }),
        };
        let mut receive = VideoReceive::new("8:orgid:a".into(), VideoRouter::default());
        receive.negotiated(table, None);

        let change = receive.reselect(&roster);
        assert_eq!(change.screen_sharer, Some(Some("8:orgid:b".into())));
        assert_eq!(receive.router().key_for("11"), Some(VideoKey::Screen));
    }

    #[tokio::test]
    async fn replacement_requester_sends_one_screen_request() {
        let mut roster = Roster::default();
        roster.apply(&json!({
            "type": "Delta",
            "sequenceNumber": 1,
            "participants": {
                "8:orgid:b": {
                    "version": 1,
                    "state": "active",
                    "details": {"displayName": "Bo"},
                    "endpoints": {"ep": {
                        "call": {"mediaStreams": [{
                            "type": "applicationsharing-video",
                            "direction": "sendonly",
                            "sourceId": 207
                        }]},
                        "endpointState": {"state": {"isMuted": false}}
                    }}
                }
            }
        }));
        let table = SlotTable {
            people: Vec::new(),
            screen: Some(ReceiveSlot {
                mid: "11".into(),
                stream_id: 207,
            }),
        };
        let (queue, mut requests) = mpsc::unbounded_channel::<QueuedRequest>();
        let requester = SourceRequester {
            queue,
            task: tokio::spawn(async {}),
        };
        let mut receive = VideoReceive::new("8:orgid:a".into(), VideoRouter::default());
        receive.negotiated(table, None);
        receive.reselect(&roster);
        receive.replace_requester(requester);
        receive.reselect(&roster);

        let mut total_requests = 0;
        let mut screen_requests = 0;
        while let Ok(queued) = requests.try_recv() {
            total_requests += 1;
            if queued.request.screen {
                screen_requests += 1;
            }
        }
        assert_eq!(total_requests, 1);
        assert_eq!(screen_requests, 1);
    }

    #[tokio::test]
    async fn a_rejoining_presenter_resubscribes_on_the_existing_screen_slot() {
        let router = VideoRouter::default();
        let mut video = VideoReceive::new("viewer".into(), router.clone());
        let (queue, mut requests) = mpsc::unbounded_channel();
        video.negotiated(
            SlotTable {
                people: vec![],
                screen: Some(ReceiveSlot {
                    mid: "11".into(),
                    stream_id: 7,
                }),
            },
            Some(SourceRequester {
                queue,
                task: tokio::spawn(async {}),
            }),
        );
        let presenting = |source| {
            json!({"state": "active", "endpoints": {"ep": {"call": {
                "mediaStreams": [{"type": "video", "label": "applicationsharing-video",
                                  "direction": "sendonly", "sourceId": source}]
            }}}})
        };
        let mut roster = Roster::default();
        for (sequence, person, expected) in [
            (1, presenting(12), Some(12)),
            (2, serde_json::Value::Null, None),
            (3, presenting(22), Some(22)),
        ] {
            roster
                .apply(&json!({"sequenceNumber": sequence, "participants": {"presenter": person}}));
            let change = video.reselect(&roster);
            assert_eq!(
                change.screen_sharer,
                Some(expected.map(|_| "presenter".into()))
            );
            let request = requests.try_recv().unwrap().request;
            assert!(request.screen);
            assert_eq!(request.mid, "11");
            assert_eq!(request.stream_id, 7);
            assert_eq!(request.source, expected);
            assert_eq!(router.key_for("11"), expected.map(|_| VideoKey::Screen));
            assert_eq!(video.reselect(&roster), ReceiveChange::default());
            assert!(matches!(
                requests.try_recv(),
                Err(mpsc::error::TryRecvError::Empty)
            ));
        }
    }

    #[test]
    fn share_resolution_tracker_logs_changes_and_rate_limits_recovery() {
        let mut tracker = ShareResolutionTracker::default();
        let t0 = Instant::now();
        let first = tracker.observe(1152, 744, t0);
        assert_eq!(first.change_detail.as_deref(), Some("initial 1152x744"));
        assert!(!first.should_recover);

        let same = tracker.observe(1152, 744, t0 + Duration::from_secs(1));
        assert_eq!(same.change_detail, None);
        assert!(!same.should_recover);

        // Drop to half dimensions (quarter area) triggers recovery once.
        let drop1 = tracker.observe(576, 372, t0 + Duration::from_secs(2));
        assert_eq!(drop1.change_detail.as_deref(), Some("1152x744 -> 576x372"));
        assert!(drop1.should_recover);

        // Within cooldown, no second recovery.
        let within_cooldown = tracker.observe(576, 372, t0 + Duration::from_secs(5));
        assert_eq!(within_cooldown.change_detail, None);
        assert!(!within_cooldown.should_recover);

        // After cooldown, retries up to max attempts, then stops.
        assert!(
            tracker
                .observe(576, 372, t0 + Duration::from_secs(20))
                .should_recover
        );
        assert!(
            tracker
                .observe(576, 372, t0 + Duration::from_secs(40))
                .should_recover
        );
        assert!(
            !tracker
                .observe(576, 372, t0 + Duration::from_secs(60))
                .should_recover
        );

        // Returning to peak resets attempts.
        let back = tracker.observe(1152, 744, t0 + Duration::from_secs(65));
        assert_eq!(back.change_detail.as_deref(), Some("576x372 -> 1152x744"));
        assert!(!back.should_recover);
        assert!(
            tracker
                .observe(576, 372, t0 + Duration::from_secs(85))
                .should_recover
        );
    }
}
