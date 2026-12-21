use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Instant;

use futures_util::StreamExt;
use libwebrtc::video_frame::BoxVideoFrame;
use libwebrtc::video_stream::native::NativeVideoStream;
use libwebrtc::video_track::RtcVideoTrack;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::roster::Roster;
use crate::signaling::Signaling;
use crate::timeline::Timeline;
use crate::video_frame::{VideoHub, VideoKey, picture_from_frame};
use crate::video_layout::{
    Assignment, SlotTable, SourceRequest, TileDetail, VideoRouter, VideoWant, plan_receive,
    prioritize, requests_for,
};
use crate::video_quality::VideoQuality;

mod receive_gate;
pub use receive_gate::ReceiveGate;

const HISTORY_LIMIT: usize = 16;
const REQUEST_LABEL: &str = "POST applyChannelParameters";

#[derive(Default)]
pub struct VideoCounters {
    pub received: AtomicU64,
    pub published: AtomicU64,
}

struct SlotState {
    pending: Option<(BoxVideoFrame, VideoKey, u64)>,
    closed: bool,
}

struct LatestVideoFrame {
    state: Mutex<SlotState>,
    wake: Condvar,
}

struct CloseOnDrop(Arc<LatestVideoFrame>);

impl Drop for CloseOnDrop {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().expect("video slot lock");
        state.closed = true;
        drop(state);
        self.0.wake.notify_one();
    }
}

fn spawn_convert_worker(
    mid: String,
    router: VideoRouter,
    hub: Arc<VideoHub>,
    counters: Arc<VideoCounters>,
    slot: Arc<LatestVideoFrame>,
) -> bool {
    let name = format!("video-rx-{mid}");
    let spawned = std::thread::Builder::new().name(name).spawn(move || {
        loop {
            let next = {
                let mut state = slot.state.lock().expect("video slot lock");
                while state.pending.is_none() && !state.closed {
                    state = slot.wake.wait(state).expect("video slot condvar");
                }
                if state.closed {
                    state.pending = None;
                    None
                } else {
                    state.pending.take()
                }
            };
            let Some((frame, key, generation)) = next else {
                break;
            };
            if !router.is_current(&mid, generation) {
                continue;
            }
            let Some(picture) = picture_from_frame(frame, key.max_width()) else {
                continue;
            };
            // A frame fetched before the route changed must not land after the switch.
            if hub.publish_if(key, picture, || router.is_current(&mid, generation)) {
                counters.published.fetch_add(1, Ordering::Relaxed);
            }
        }
    });
    spawned.is_ok()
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
        let mut last_gate: Option<(VideoKey, ReceiveGate)> = None;
        let mut worker: Option<CloseOnDrop> = None;
        while let Some(frame) = stream.next().await {
            counters.received.fetch_add(1, Ordering::Relaxed);
            let Some((key, generation)) = router.route_for(&mid) else {
                continue;
            };
            if last_gate
                .as_ref()
                .is_none_or(|(cached_key, _)| *cached_key != key)
            {
                let fps = key.max_fps();
                last_gate = Some((key.clone(), ReceiveGate::new(fps)));
            }
            let gate = &mut last_gate.as_mut().expect("video gate initialized").1;
            if !gate.admit(Instant::now()) {
                continue;
            }
            // Offload scaling and YUV->BGRA conversion off Tokio workers, keeping only the newest frame.
            // If the worker thread cannot start, convert this frame here and try again next time.
            if worker.is_none() {
                let slot = Arc::new(LatestVideoFrame {
                    state: Mutex::new(SlotState {
                        pending: None,
                        closed: false,
                    }),
                    wake: Condvar::new(),
                });
                if spawn_convert_worker(
                    mid.clone(),
                    router.clone(),
                    hub.clone(),
                    counters.clone(),
                    slot.clone(),
                ) {
                    worker = Some(CloseOnDrop(slot));
                } else {
                    if let Some(picture) = picture_from_frame(frame, key.max_width())
                        && hub.publish_if(key, picture, || router.is_current(&mid, generation))
                    {
                        counters.published.fetch_add(1, Ordering::Relaxed);
                    }
                    continue;
                }
            }
            let slot = &worker.as_ref().expect("video worker").0;
            {
                let mut state = slot.state.lock().expect("video slot lock");
                state.pending = Some((frame, key, generation));
            }
            slot.wake.notify_one();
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
    incoming_enabled: bool,
    meeting_held: bool,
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
            incoming_enabled: true,
            meeting_held: false,
            quality: VideoQuality::default(),
            refresh_limits: false,
        }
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
        self.held = vec![None; table.people.len()];
        self.screen_held = None;
        self.table = table;
    }

    pub fn replace_requester(&mut self, requester: SourceRequester) {
        self.requester = Some(requester);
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
        let candidates = if self.incoming_enabled && !self.meeting_held {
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
}
