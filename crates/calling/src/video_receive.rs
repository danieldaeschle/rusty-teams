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
use crate::video_frame::{FrameGate, VideoHub, VideoKey, surface_from_frame};
use crate::video_layout::{
    Assignment, SlotTable, SourceRequest, TileDetail, VideoRouter, VideoWant, plan_receive,
    prioritize, requests_for,
};
use crate::video_quality::VideoQuality;

const HISTORY_LIMIT: usize = 16;
const SOURCE_RETRY_AFTER: Duration = Duration::from_secs(5);
const SOURCE_RETRIES: u8 = 3;
const REQUEST_LABEL: &str = "POST applyChannelParameters";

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
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut stream = NativeVideoStream::new(track);
        let mut gates: HashMap<VideoKey, FrameGate> = HashMap::new();
        while let Some(frame) = stream.next().await {
            counters.received.fetch_add(1, Ordering::Relaxed);
            let Some((key, generation)) = router.route_for(&mid) else {
                continue;
            };
            let gate = gates
                .entry(key.clone())
                .or_insert_with(|| FrameGate::new(key.max_fps()));
            if !gate.admit(Instant::now()) {
                continue;
            }
            let Some(surface) = surface_from_frame(frame, router.width_for(&key)) else {
                continue;
            };
            // A frame fetched before the route changed must not land after the switch.
            if hub.publish_surface_if(key, surface, || router.is_current(&mid, generation)) {
                counters.published.fetch_add(1, Ordering::Relaxed);
            }
        }
    })
}

struct QueuedRequest {
    request: SourceRequest,
    route_after: Option<VideoKey>,
}

/// Drops requests that only differ in size from a newer one for the same source on the same slot.
/// Every change of source is sent, in order: a slot gives up a source before another takes it,
/// and a stopped share unroutes its line before the next one starts.
fn merge_resizes(batch: Vec<QueuedRequest>) -> Vec<QueuedRequest> {
    let mut merged: Vec<QueuedRequest> = Vec::with_capacity(batch.len());
    for queued in batch {
        let last_of_slot = merged
            .iter_mut()
            .rev()
            .find(|held| held.request.mid == queued.request.mid);
        match last_of_slot {
            Some(held)
                if held.request.source == queued.request.source
                    && held.route_after == queued.route_after =>
            {
                *held = queued;
            }
            _ => merged.push(queued),
        }
    }
    merged
}

/// The mixer did not take a new source for this line, so its tile gets no picture.
struct FailedSource {
    source: Option<u32>,
    at: Instant,
    times: u8,
    asked_again: bool,
}

type FailedSources = Arc<Mutex<HashMap<String, FailedSource>>>;

/// Sends source requests one at a time so their sequence numbers stay in order.
pub struct SourceRequester {
    queue: mpsc::UnboundedSender<QueuedRequest>,
    failed: FailedSources,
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
        let failed = FailedSources::default();
        let noted = failed.clone();
        let task = tokio::spawn(async move {
            let mut sequence_number = 0u64;
            while let Some(first) = requests.recv().await {
                let mut batch = vec![first];
                while let Ok(more) = requests.try_recv() {
                    batch.push(more);
                }
                for queued in merge_resizes(batch) {
                    sequence_number += 1;
                    let body = queued.request.body(sequence_number);
                    match signaling.post_json(REQUEST_LABEL, &url, body).await {
                        Ok(()) => {
                            noted.lock().unwrap().remove(&queued.request.mid);
                            timeline.record(
                                "video source",
                                format!(
                                    "mid {} source {:?} accepted",
                                    queued.request.mid, queued.request.source
                                ),
                            );
                        }
                        Err(error) => {
                            timeline.record("video source failed", error.to_string());
                            // A line that already shows this source only misses its new size.
                            if router.key_for(&queued.request.mid).is_none() {
                                note_failure(&noted, &queued.request, Instant::now());
                            }
                        }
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
            }
        });
        SourceRequester {
            queue,
            failed,
            task,
        }
    }

    fn send(&self, request: SourceRequest, route_after: Option<VideoKey>) {
        let _ = self.queue.send(QueuedRequest {
            request,
            route_after,
        });
    }
}

fn note_failure(failed: &FailedSources, request: &SourceRequest, now: Instant) {
    let mut failed = failed.lock().unwrap();
    let before = failed
        .get(&request.mid)
        .filter(|failure| failure.source == request.source)
        .map_or(0, |failure| failure.times);
    failed.insert(
        request.mid.clone(),
        FailedSource {
            source: request.source,
            at: now,
            times: before.saturating_add(1),
            asked_again: false,
        },
    );
}

/// The lines whose request is due again, each once per failure.
fn lines_to_retry(failed: &FailedSources, now: Instant) -> Vec<String> {
    let mut failed = failed.lock().unwrap();
    let due = failed.iter_mut().filter(|(_, failure)| {
        failure.source.is_some()
            && !failure.asked_again
            && failure.times <= SOURCE_RETRIES
            && now.saturating_duration_since(failure.at) >= SOURCE_RETRY_AFTER
    });
    due.map(|(mid, failure)| {
        failure.asked_again = true;
        mid.clone()
    })
    .collect()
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
    own_endpoint: Option<(String, String)>,
    router: VideoRouter,
    table: SlotTable,
    held: Vec<Option<Assignment>>,
    screen_held: Option<Assignment>,
    history: Vec<String>,
    wants: Option<Vec<VideoWant>>,
    requester: Option<SourceRequester>,
    incoming_enabled: bool,
    meeting_held: bool,
    quality: VideoQuality,
    refresh_limits: bool,
}

impl VideoReceive {
    pub fn new(own_mri: String, router: VideoRouter) -> Self {
        VideoReceive {
            own_mri,
            own_endpoint: None,
            router,
            table: SlotTable::default(),
            held: Vec::new(),
            screen_held: None,
            history: Vec::new(),
            wants: None,
            requester: None,
            incoming_enabled: true,
            meeting_held: false,
            quality: VideoQuality::default(),
            refresh_limits: false,
        }
    }

    /// Identifies our own local endpoint so screen-share receive selection
    /// excludes only this endpoint and can still display a companion device
    /// signed in under `own_mri`.
    pub fn with_own_endpoint(mut self, endpoint_id: String, participant_id: String) -> Self {
        self.own_endpoint = Some((endpoint_id, participant_id));
        self
    }

    pub fn set_incoming_enabled(&mut self, enabled: bool) {
        self.incoming_enabled = enabled;
    }

    pub(crate) fn set_meeting_held(&mut self, held: bool) {
        self.meeting_held = held;
    }

    pub fn set_video_quality(&mut self, quality: VideoQuality) -> bool {
        if self.quality == quality {
            return false;
        }
        self.quality = quality;
        self.refresh_limits = true;
        self.publish_widths();
        true
    }

    pub fn set_wants(&mut self, wants: Vec<VideoWant>) -> bool {
        let changed = self.wants.as_ref() != Some(&wants);
        self.wants = Some(wants);
        self.publish_widths();
        changed
    }

    /// Each person's picture is scaled to the drawn tile before it reaches the UI.
    fn publish_widths(&self) {
        let widths = self
            .wants
            .iter()
            .flatten()
            .map(|want| {
                (
                    VideoKey::Person(want.mri.clone()),
                    want.ui_width(self.quality),
                )
            })
            .collect();
        self.router.set_widths(widths);
    }

    pub fn router(&self) -> &VideoRouter {
        &self.router
    }

    pub fn negotiated(&mut self, table: SlotTable, requester: Option<SourceRequester>) {
        self.requester = requester;
        self.held = vec![None; table.people.len()];
        self.screen_held = None;
        self.table = table;
    }

    pub fn replace_requester(&mut self, requester: SourceRequester) {
        self.requester = Some(requester);
        self.held.fill(None);
        self.screen_held = None;
    }

    /// Forgets the sources the mixer refused a while ago, so the next `reselect` asks again.
    pub fn retry_failed(&mut self, now: Instant) -> bool {
        let Some(requester) = &self.requester else {
            return false;
        };
        let mids = lines_to_retry(&requester.failed, now);
        for (slot, held) in self.table.people.iter().zip(&mut self.held) {
            if mids.contains(&slot.mid) {
                *held = None;
            }
        }
        let screen = self.table.screen.as_ref();
        if screen.is_some_and(|slot| mids.contains(&slot.mid)) {
            self.screen_held = None;
        }
        !mids.is_empty()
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
            let screen = match &self.own_endpoint {
                Some((endpoint_id, participant_id)) => {
                    roster.screen_share_for(&self.own_mri, endpoint_id, participant_id)
                }
                None => roster.screen_share(&self.own_mri),
            };
            let wanted = screen
                .filter(|_| !self.meeting_held)
                .map(|(mri, source)| Assignment {
                    mri,
                    source,
                    detail: TileDetail::Stage,
                });
            if wanted != self.screen_held {
                let route_after = wanted.as_ref().map(|_| VideoKey::Screen);
                // Both sharers use `VideoKey::Screen`. Unrouting bumps the line's generation,
                // so frames fetched from the old source are dropped. With a requester the line
                // stays unrouted until the mixer accepts the switch; the requester then forgets
                // the hub entry and routes it again.
                let switching = self.screen_held.is_some();
                if switching {
                    self.router.set(&slot.mid, None);
                }
                if !(switching && requester.is_some()) {
                    self.router.set(&slot.mid, route_after.clone());
                }
                if let Some(requester) = requester {
                    requester.send(
                        SourceRequest {
                            mid: slot.mid,
                            stream_id: slot.stream_id,
                            source: wanted.as_ref().map(|assignment| assignment.source),
                            screen: true,
                            detail: TileDetail::Stage,
                            quality: self.quality,
                        },
                        route_after,
                    );
                }
                change.screen_sharer =
                    Some(wanted.as_ref().map(|assignment| assignment.mri.clone()));
                self.screen_held = wanted;
            }
        }

        let Some(requester) = requester else {
            return change;
        };
        let mut candidates = if self.incoming_enabled && !self.meeting_held {
            prioritize(
                roster.video_candidates(&self.own_mri),
                &self.history,
                self.wants.as_deref(),
            )
        } else {
            Vec::new()
        };
        for candidate in &mut candidates {
            candidate.detail = candidate.detail.capped(self.quality);
        }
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
    fn a_refused_source_is_asked_for_again_a_few_times() {
        let failed = FailedSources::default();
        let request = queued("5", Some(7), TileDetail::Stage).request;
        let mut now = Instant::now();
        for _ in 0..SOURCE_RETRIES {
            note_failure(&failed, &request, now);
            assert!(lines_to_retry(&failed, now).is_empty(), "not at once");
            now += SOURCE_RETRY_AFTER;
            assert_eq!(lines_to_retry(&failed, now), ["5"]);
            assert!(lines_to_retry(&failed, now).is_empty(), "once per failure");
        }
        note_failure(&failed, &request, now);
        now += SOURCE_RETRY_AFTER;
        assert!(lines_to_retry(&failed, now).is_empty());
        // Another person in that tile starts from the beginning.
        let other = queued("5", Some(8), TileDetail::Stage).request;
        note_failure(&failed, &other, now);
        assert_eq!(lines_to_retry(&failed, now + SOURCE_RETRY_AFTER), ["5"]);
    }

    fn queued(mid: &str, source: Option<u32>, detail: TileDetail) -> QueuedRequest {
        QueuedRequest {
            request: SourceRequest {
                mid: mid.into(),
                stream_id: 200,
                source,
                screen: false,
                detail,
                quality: VideoQuality::Auto,
            },
            route_after: source.map(|source| VideoKey::Person(format!("8:orgid:p{source}"))),
        }
    }

    fn sent(batch: Vec<QueuedRequest>) -> Vec<(String, Option<u32>, TileDetail)> {
        merge_resizes(batch)
            .into_iter()
            .map(|queued| {
                (
                    queued.request.mid,
                    queued.request.source,
                    queued.request.detail,
                )
            })
            .collect()
    }

    #[test]
    fn a_burst_of_resizes_sends_only_the_newest_size_per_slot() {
        use TileDetail::{Medium, Small, Stage};
        assert_eq!(
            sent(vec![
                queued("2", Some(1), Small),
                queued("3", Some(2), Small),
                queued("2", Some(1), Medium),
                queued("3", Some(2), Medium),
                queued("2", Some(1), Stage),
            ]),
            vec![("2".into(), Some(1), Stage), ("3".into(), Some(2), Medium)]
        );
    }

    #[test]
    fn every_change_of_source_is_sent_in_order() {
        use TileDetail::Small;
        // Slot 2 holds 7 and gives it up for 8 before slot 3 takes it.
        assert_eq!(
            sent(vec![
                queued("3", Some(5), Small),
                queued("2", Some(8), Small),
                queued("3", None, Small),
                queued("3", Some(7), Small),
            ]),
            vec![
                ("3".into(), Some(5), Small),
                ("2".into(), Some(8), Small),
                ("3".into(), None, Small),
                ("3".into(), Some(7), Small),
            ]
        );
    }

    #[test]
    fn a_stopped_share_is_sent_before_the_next_one() {
        let share = |source: Option<u32>| {
            let mut share = queued("11", source, TileDetail::Stage);
            share.request.screen = true;
            share.route_after = source.map(|_| VideoKey::Screen);
            share
        };
        let sources: Vec<Option<u32>> = merge_resizes(vec![share(None), share(Some(22))])
            .into_iter()
            .map(|queued| queued.request.source)
            .collect();
        assert_eq!(sources, vec![None, Some(22)]);
    }

    #[test]
    fn wanted_tiles_set_the_width_of_their_pictures() {
        let mut receive = VideoReceive::new("8:orgid:me".into(), VideoRouter::default());
        let person = VideoKey::Person("8:orgid:a".into());
        receive.set_wants(vec![VideoWant {
            mri: "8:orgid:a".into(),
            detail: TileDetail::Stage,
            width: 1600,
        }]);
        assert_eq!(receive.router().width_for(&person), 1280);
        receive.set_video_quality(VideoQuality::P1080);
        assert_eq!(receive.router().width_for(&person), 1600);
        receive.set_wants(Vec::new());
        assert_eq!(receive.router().width_for(&person), 640);
    }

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

        receive.set_meeting_held(true);
        assert_eq!(receive.reselect(&roster).screen_sharer, Some(None));
        assert_eq!(receive.router().key_for("11"), None);
        receive.set_meeting_held(false);
        assert_eq!(
            receive.reselect(&roster).screen_sharer,
            Some(Some("8:orgid:b".into()))
        );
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
            failed: FailedSources::default(),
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
                failed: FailedSources::default(),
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

    #[tokio::test]
    async fn a_new_sharer_stays_unrouted_until_the_mixer_accepts_the_switch() {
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
                failed: FailedSources::default(),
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
        roster.apply(&json!({"sequenceNumber": 1, "participants": {"chris": presenting(12)}}));
        video.reselect(&roster);
        requests.try_recv().unwrap();
        let (key, fetched_generation) = router.route_for("11").unwrap();
        assert_eq!(key, VideoKey::Screen);

        roster.apply(&json!({"sequenceNumber": 2, "participants": {
            "chris": serde_json::Value::Null,
            "dana": presenting(22),
        }}));
        let change = video.reselect(&roster);

        assert_eq!(change.screen_sharer, Some(Some("dana".into())));
        assert_eq!(router.key_for("11"), None);
        assert!(!router.is_current("11", fetched_generation));
        let queued = requests.try_recv().unwrap();
        assert_eq!(queued.request.source, Some(22));
        assert_eq!(queued.route_after, Some(VideoKey::Screen));
    }

    #[test]
    fn a_frame_fetched_before_a_reroute_is_not_published_after_it() {
        let (notify, _updates) = mpsc::unbounded_channel();
        let hub = VideoHub::new(notify);
        let router = VideoRouter::default();
        router.set("11", Some(VideoKey::Screen));
        let (key, generation) = router.route_for("11").unwrap();

        router.set("11", None);
        hub.forget(&key);
        router.set("11", Some(VideoKey::Screen));
        let picture = crate::video_frame::VideoPicture::solid(2, 2, 0, 0, 0);

        assert!(!hub.publish_if(key, picture, || router.is_current("11", generation)));
        assert!(hub.drain().is_empty());
    }

    #[tokio::test]
    async fn companion_device_screen_share_is_routed_when_own_endpoint_is_known() {
        let router = VideoRouter::default();
        let mut video = VideoReceive::new("8:orgid:me".into(), router.clone())
            .with_own_endpoint("ep-pc".into(), "leg-pc".into());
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
                failed: FailedSources::default(),
                task: tokio::spawn(async {}),
            }),
        );

        let mut roster = Roster::for_self("8:orgid:me");
        // Only our own local endpoint sharing must not route to the receive stage.
        roster.apply(&json!({
            "type": "Delta",
            "sequenceNumber": 1,
            "participants": {
                "8:orgid:me": {
                    "version": 1,
                    "state": "active",
                    "endpoints": {
                        "ep-pc": {
                            "participantId": "leg-pc",
                            "call": {"mediaStreams": [{
                                "type": "applicationsharing-video",
                                "direction": "sendonly",
                                "sourceId": 101
                            }]}
                        }
                    }
                }
            }
        }));
        assert_eq!(video.reselect(&roster), ReceiveChange::default());
        assert_eq!(router.key_for("11"), None);

        // Companion device under the same account takes over: must subscribe and route.
        roster.apply(&json!({
            "type": "Delta",
            "sequenceNumber": 2,
            "participants": {
                "8:orgid:me": {
                    "version": 2,
                    "state": "active",
                    "endpoints": {
                        "ep-pc": {
                            "participantId": "leg-pc",
                            "call": {"mediaStreams": [{
                                "type": "applicationsharing-video",
                                "direction": "recvonly",
                                "sourceId": 101
                            }]}
                        },
                        "ep-phone": {
                            "participantId": "leg-phone",
                            "call": {"mediaStreams": [{
                                "type": "applicationsharing-video",
                                "direction": "sendonly",
                                "sourceId": 109
                            }]}
                        }
                    }
                }
            }
        }));
        let change = video.reselect(&roster);
        assert_eq!(change.screen_sharer, Some(Some("8:orgid:me".into())));
        assert_eq!(router.key_for("11"), Some(VideoKey::Screen));
        let queued = requests.try_recv().unwrap();
        assert!(queued.request.screen);
        assert_eq!(queued.request.source, Some(109));
    }
}
