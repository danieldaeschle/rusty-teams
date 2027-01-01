use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use tokio::sync::Notify;

use super::mpv_ffi::{Client, Event, Format, Value};
use super::{
    DecodedFrame, MAX_FRAME_EDGE, PlaybackPhase, PlayerCommand, PlayerSnapshot, render_dimensions,
};

/// Mandatory options set before `mpv_initialize`. Any failure aborts startup
/// so untrusted-clip isolation and rotation safety never fail open.
const REQUIRED_OPTIONS: &[(&CStr, &CStr)] = &[
    (c"vo", c"libmpv"),
    (c"keep-open", c"yes"),
    (c"osd-level", c"0"),
    (c"sid", c"no"),
    (c"sub-auto", c"no"),
    (c"audio-file-auto", c"no"),
    (c"cover-art-auto", c"no"),
    (c"autoload-files", c"no"),
    (c"config", c"no"),
    (c"load-scripts", c"no"),
    (c"access-references", c"no"),
    (c"ordered-chapters", c"no"),
    (
        c"demuxer-lavf-o",
        c"protocol_whitelist=none,format_whitelist=\"mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,avi,ogg,mpegts,mpeg,flv,asf,wav,mp3,flac,aac,gif,apng,webp\"",
    ),
    (c"input-default-bindings", c"no"),
    (c"input-vo-keyboard", c"no"),
    (c"terminal", c"no"),
    // The software renderer cannot rotate: libmpv leaves rotation to it and
    // then aborts the whole process on a phone clip with rotation metadata
    // (mpv 0.41). `rotation_filter` turns the picture instead.
    (c"video-rotate", c"no"),
];

/// Version- or build-dependent options set before `mpv_initialize`. Skipped
/// when an older libmpv (0.36+) or stripped build does not define them.
const OPTIONAL_OPTIONS: &[(&CStr, &CStr)] = &[
    (c"hwdec", c"auto-copy"),
    (c"osc", c"no"),
    (c"ytdl", c"no"),
    (c"osd-font-provider", c"none"),
    (c"sub-font-provider", c"none"),
    (c"load-stats-overlay", c"no"),
    (c"load-osd-console", c"no"),
    (c"load-console", c"no"),
    (c"load-auto-profiles", c"no"),
    (c"load-select", c"no"),
    (c"load-positioning", c"no"),
    (c"load-commands", c"no"),
    (c"load-context-menu", c"no"),
    (c"audio-fallback-to-null", c"yes"),
];

#[repr(u64)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Property {
    Pause = 1,
    TimePos = 2,
    Duration = 3,
    Mute = 4,
    EofReached = 5,
    Width = 6,
    Height = 7,
    Rotation = 8,
}

impl Property {
    fn from_id(id: u64) -> Option<Self> {
        OBSERVED
            .iter()
            .find(|(property, _, _)| *property as u64 == id)
            .map(|(property, _, _)| *property)
    }
}

const OBSERVED: [(Property, &CStr, Format); 8] = [
    (Property::Pause, c"pause", Format::Flag),
    (Property::TimePos, c"time-pos", Format::Double),
    (Property::Duration, c"duration", Format::Double),
    (Property::Mute, c"mute", Format::Flag),
    (Property::EofReached, c"eof-reached", Format::Flag),
    (Property::Width, c"dwidth", Format::Int),
    (Property::Height, c"dheight", Format::Int),
    (
        Property::Rotation,
        c"current-tracks/video/demux-rotation",
        Format::Int,
    ),
];

/// The `vf` chain that shows a clip upright, from its clockwise rotation
/// metadata. Empty clears the chain. Angles off the quarter turns, which
/// cameras do not write, stay as recorded.
fn rotation_filter(degrees: i64) -> &'static [u8] {
    match degrees.rem_euclid(360) {
        90 => b"lavfi=[transpose=clock]",
        180 => b"lavfi=[hflip,vflip]",
        270 => b"lavfi=[transpose=cclock]",
        _ => b"",
    }
}

pub(super) fn spawn(path: PathBuf) -> Result<VideoPlayerSession, String> {
    if !super::available() {
        return Err("libmpv is not installed".to_owned());
    }
    let control = Arc::new(Control::default());
    let latest = Arc::new(Latest::default());
    let (worker_control, worker_latest) = (control.clone(), latest.clone());
    std::thread::Builder::new()
        .name("video-player".to_owned())
        .spawn(move || {
            match Player::start(&path, &worker_control) {
                Ok(mut player) => player.run(&worker_control, &worker_latest),
                Err(error) => worker_latest.publish(Observed::failed(error).snapshot(), None),
            }
            worker_latest.close();
        })
        .map_err(|error| error.to_string())?;
    Ok(VideoPlayerSession { control, latest })
}

pub struct VideoPlayerSession {
    control: Arc<Control>,
    latest: Arc<Latest>,
}

impl VideoPlayerSession {
    pub fn send(&self, command: PlayerCommand) {
        self.control.send(command);
    }

    pub fn updates(&self) -> PlayerUpdates {
        PlayerUpdates(self.latest.clone())
    }
}

impl Drop for VideoPlayerSession {
    fn drop(&mut self) {
        self.control.send(PlayerCommand::Shutdown);
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlayerUpdate {
    pub snapshot: PlayerSnapshot,
    pub frame: Option<DecodedFrame>,
}

pub struct PlayerUpdates(Arc<Latest>);

impl PlayerUpdates {
    /// Waits for the player to change, then returns its newest state and
    /// frame. Frames decoded in between are skipped. `None` once it stopped.
    pub async fn next(&self) -> Option<PlayerUpdate> {
        loop {
            {
                let mut pending = lock(&self.0.pending);
                if pending.changed {
                    pending.changed = false;
                    return Some(PlayerUpdate {
                        snapshot: pending.snapshot.clone(),
                        frame: pending.frame.take(),
                    });
                }
                if pending.closed {
                    return None;
                }
            }
            self.0.ready.notified().await;
        }
    }
}

#[derive(Default)]
struct Control {
    inbox: Mutex<Inbox>,
    signal: Condvar,
    frame_due: AtomicBool,
}

#[derive(Default)]
struct Inbox {
    commands: Vec<PlayerCommand>,
    woken: bool,
}

impl Control {
    fn send(&self, command: PlayerCommand) {
        let mut inbox = lock(&self.inbox);
        inbox.commands.push(command);
        inbox.woken = true;
        self.signal.notify_one();
    }

    /// Safe to call from libmpv's callbacks: it only takes a short lock.
    fn wake(&self) {
        lock(&self.inbox).woken = true;
        self.signal.notify_one();
    }

    fn wait(&self) -> Vec<PlayerCommand> {
        let mut inbox = lock(&self.inbox);
        while !inbox.woken {
            inbox = self
                .signal
                .wait(inbox)
                .unwrap_or_else(PoisonError::into_inner);
        }
        inbox.woken = false;
        std::mem::take(&mut inbox.commands)
    }
}

#[derive(Default)]
struct Latest {
    pending: Mutex<Pending>,
    ready: Notify,
}

#[derive(Default)]
struct Pending {
    snapshot: PlayerSnapshot,
    frame: Option<DecodedFrame>,
    changed: bool,
    closed: bool,
}

impl Latest {
    fn publish(&self, snapshot: PlayerSnapshot, frame: Option<DecodedFrame>) {
        let mut pending = lock(&self.pending);
        pending.snapshot = snapshot;
        if frame.is_some() {
            pending.frame = frame;
        }
        pending.changed = true;
        drop(pending);
        self.ready.notify_one();
    }

    fn close(&self) {
        lock(&self.pending).closed = true;
        self.ready.notify_one();
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Default, Clone, PartialEq)]
struct Observed {
    paused: bool,
    position: f64,
    duration: f64,
    muted: bool,
    eof_reached: bool,
    width: i64,
    height: i64,
    rotation: i64,
    rendered: bool,
    error: Option<String>,
}

impl Observed {
    fn failed(error: String) -> Self {
        Self {
            error: Some(error),
            ..Self::default()
        }
    }

    fn set(&mut self, id: u64, value: Value) {
        let Some(property) = Property::from_id(id) else {
            return;
        };
        match (property, value) {
            (Property::Pause, Value::Flag(paused)) => self.paused = paused,
            (Property::Mute, Value::Flag(muted)) => self.muted = muted,
            (Property::EofReached, Value::Flag(reached)) => self.eof_reached = reached,
            (Property::EofReached, Value::Unavailable) => self.eof_reached = false,
            (Property::TimePos, Value::Double(position)) => self.position = position,
            (Property::Duration, Value::Double(duration)) => self.duration = duration,
            (Property::Width, Value::Int(width)) => self.width = width,
            (Property::Height, Value::Int(height)) => self.height = height,
            (Property::Rotation, Value::Int(degrees)) => self.rotation = degrees,
            (Property::Rotation, Value::Unavailable) => self.rotation = 0,
            _ => {}
        }
    }

    fn video_size(&self) -> Option<(u32, u32)> {
        let width = u32::try_from(self.width).ok().filter(|side| *side > 0)?;
        let height = u32::try_from(self.height).ok().filter(|side| *side > 0)?;
        Some((width, height))
    }

    fn phase(&self) -> PlaybackPhase {
        if let Some(error) = &self.error {
            PlaybackPhase::Error(error.clone())
        } else if self.eof_reached {
            PlaybackPhase::Ended
        } else if !self.rendered && self.position <= 0.5 {
            PlaybackPhase::Loading
        } else if self.paused {
            PlaybackPhase::Paused
        } else {
            PlaybackPhase::Playing
        }
    }

    fn snapshot(&self) -> PlayerSnapshot {
        PlayerSnapshot {
            phase: self.phase(),
            position_secs: self.position,
            duration_secs: self.duration,
            muted: self.muted,
            video_size: self.video_size(),
        }
    }
}

const HOOK_ON_LOAD: u64 = 1;
const HOOK_ON_PRELOADED: u64 = 2;

struct Player {
    client: Client,
    observed: Observed,
    allowed_path: Vec<u8>,
    loaded_once: bool,
    applied_rotation: i64,
}

impl Player {
    fn start(path: &Path, control: &Arc<Control>) -> Result<Self, String> {
        let mut client = Client::create()?;
        for &(name, value) in REQUIRED_OPTIONS {
            client
                .set_option(name, value)
                .map_err(|error| format!("option {name:?} failed: {error}"))?;
        }
        for &(name, value) in OPTIONAL_OPTIONS {
            if let Err(error) = client.set_option(name, value) {
                log::debug!("video player: option {name:?} skipped: {error}");
            }
        }
        client.initialize()?;
        let events = control.clone();
        client.set_wakeup(Box::new(move || events.wake()));
        let frames = control.clone();
        client.create_renderer(Box::new(move || {
            frames.frame_due.store(true, Ordering::Release);
            frames.wake();
        }))?;
        for (property, name, format) in OBSERVED {
            client.observe(property as u64, name, format)?;
        }
        client.add_hook(HOOK_ON_LOAD, c"on_load", 0)?;
        client.add_hook(HOOK_ON_PRELOADED, c"on_preloaded", 0)?;
        let allowed_path = path_bytes(path);
        client.command(&[b"loadfile", &allowed_path])?;
        Ok(Self {
            client,
            observed: Observed::default(),
            allowed_path,
            loaded_once: false,
            applied_rotation: 0,
        })
    }

    fn run(&mut self, control: &Control, latest: &Latest) {
        let mut published = None;
        loop {
            let commands = coalesce_commands(control.wait());
            for command in commands {
                if command == PlayerCommand::Shutdown {
                    return;
                }
                self.apply(command);
            }
            while let Some(event) = self.client.poll_event() {
                match event {
                    Event::Shutdown => return,
                    Event::Failed(error) => {
                        self.observed.error.get_or_insert(error);
                    }
                    Event::Redirected => {
                        let _ = self.client.command(&[b"stop"]);
                        self.observed
                            .error
                            .get_or_insert_with(|| "playlists are not supported".to_owned());
                    }
                    Event::Hook { tag, id } => self.handle_hook(tag, id),
                    Event::Property { id, value } => self.observed.set(id, value),
                    Event::Other => {}
                }
            }
            self.turn_upright();
            let frame = if control.frame_due.swap(false, Ordering::AcqRel) {
                self.render()
            } else {
                None
            };
            let snapshot = self.observed.snapshot();
            if frame.is_some() || published.as_ref() != Some(&snapshot) {
                latest.publish(snapshot.clone(), frame);
                published = Some(snapshot);
            }
        }
    }

    fn handle_hook(&mut self, tag: u64, id: u64) {
        match tag {
            HOOK_ON_LOAD => self.enforce_single_file(),
            HOOK_ON_PRELOADED => self.preload_rotation(),
            _ => {}
        }
        if let Err(error) = self.client.hook_continue(id) {
            log::debug!("video player: hook continue failed: {error}");
        }
    }

    /// Only the single downloaded clip may open: playlists, redirects and
    /// external references are refused before `stream_open` touches disk or
    /// the network.
    fn enforce_single_file(&mut self) {
        let opened = self.client.get_string_bytes(c"stream-open-filename");
        let allowed = !self.loaded_once && opened.as_deref() == Some(self.allowed_path.as_slice());
        if allowed {
            self.loaded_once = true;
        } else {
            let _ = self.client.set_string(c"stream-open-filename", c"");
            let _ = self.client.command(&[b"stop"]);
            self.observed
                .error
                .get_or_insert_with(|| "external references are not allowed".to_owned());
        }
    }

    /// Applies the rotation filter before decoders and filters initialize, so
    /// the first decoded frame is already upright. Prefers the default video
    /// track, falling back to the first non-albumart video track.
    fn preload_rotation(&mut self) {
        let count = self.client.get_int(c"track-list/count").unwrap_or(0);
        let mut chosen = None;
        for index in 0..count {
            let Ok(kind_key) = CString::new(format!("track-list/{index}/type")) else {
                continue;
            };
            if self.client.get_string_bytes(&kind_key).as_deref() != Some(b"video") {
                continue;
            }
            let Ok(albumart_key) = CString::new(format!("track-list/{index}/albumart")) else {
                continue;
            };
            if self.client.get_flag(&albumart_key).unwrap_or(false) {
                continue;
            }
            let Ok(rot_key) = CString::new(format!("track-list/{index}/demux-rotation")) else {
                continue;
            };
            let rotation = self.client.get_int(&rot_key);
            let is_default = CString::new(format!("track-list/{index}/default"))
                .ok()
                .and_then(|key| self.client.get_flag(&key))
                .unwrap_or(false);
            if is_default {
                chosen = rotation;
                break;
            }
            if chosen.is_none() {
                chosen = rotation;
            }
        }
        if let Some(rotation) = chosen {
            self.observed.rotation = rotation;
            self.turn_upright();
        }
    }

    fn apply(&mut self, command: PlayerCommand) {
        let client = &self.client;
        let seek = |seconds: f64, mode: &[u8]| {
            client.command(&[b"seek", format!("{seconds:.3}").as_bytes(), mode])
        };
        let result = match command {
            PlayerCommand::TogglePause if self.observed.eof_reached => {
                seek(0., b"absolute+exact").and_then(|()| client.set_flag(c"pause", false))
            }
            PlayerCommand::TogglePause => client.command(&[b"cycle", b"pause"]),
            PlayerCommand::SetPaused(paused) => client.set_flag(c"pause", paused),
            PlayerCommand::SeekAbsolute(seconds) => seek(seconds, b"absolute+exact"),
            PlayerCommand::SeekRelative(seconds) => seek(seconds, b"relative+exact"),
            PlayerCommand::ToggleMute => client.command(&[b"cycle", b"mute"]),
            // libmpv keeps the pitch of voices (`audio-pitch-correction` is on by default).
            PlayerCommand::SetSpeed(speed) => {
                client.command(&[b"set", b"speed", speed.to_string().as_bytes()])
            }
            PlayerCommand::Shutdown => Ok(()),
        };
        if let Err(error) = result {
            log::debug!("video player: {command:?} failed: {error}");
        }
    }

    fn turn_upright(&mut self) {
        let rotation = self.observed.rotation;
        if rotation == self.applied_rotation {
            return;
        }
        self.applied_rotation = rotation;
        let filter = rotation_filter(rotation);
        if let Err(error) = self.client.command(&[b"set", b"vf", filter]) {
            log::debug!("video player: rotation by {rotation} failed: {error}");
        }
    }

    fn render(&mut self) -> Option<DecodedFrame> {
        if !self.client.frame_due() {
            return None;
        }
        // Asked now, not taken from the observed copy: that one can lag a
        // resize by an event, which would squash this frame.
        let width = u32::try_from(self.client.get_int(c"dwidth")?)
            .ok()
            .filter(|side| *side > 0)?;
        let height = u32::try_from(self.client.get_int(c"dheight")?)
            .ok()
            .filter(|side| *side > 0)?;
        let size = (width, height);
        let (width, height) = render_dimensions(size, MAX_FRAME_EDGE);
        match self.client.render(width, height) {
            Ok(bgra) => {
                self.observed.rendered = true;
                Some(DecodedFrame {
                    width,
                    height,
                    bgra,
                })
            }
            Err(error) => {
                log::debug!("video player: frame not rendered: {error}");
                None
            }
        }
    }
}

/// Drops earlier `SeekAbsolute` commands in a batch when a newer one follows,
/// so fast scrubbing does not queue redundant synchronous seeks.
fn coalesce_commands(commands: Vec<PlayerCommand>) -> Vec<PlayerCommand> {
    let mut kept = Vec::with_capacity(commands.len());
    for command in commands {
        if matches!(command, PlayerCommand::SeekAbsolute(_))
            && matches!(kept.last(), Some(PlayerCommand::SeekAbsolute(_)))
        {
            kept.pop();
        }
        kept.push(command);
    }
    kept
}

#[cfg(unix)]
fn path_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

/// libmpv takes UTF-8 paths on Windows.
#[cfg(not(unix))]
fn path_bytes(path: &Path) -> Vec<u8> {
    path.to_string_lossy().into_owned().into_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(property: Property) -> u64 {
        property as u64
    }

    fn observed(changes: &[(Property, Value)]) -> Observed {
        let mut observed = Observed {
            rendered: true,
            ..Observed::default()
        };
        for (property, value) in changes {
            observed.set(id(*property), *value);
        }
        observed
    }

    #[test]
    fn libmpv_takes_every_speed_and_keeps_the_pitch() {
        if crate::video_player::libmpv_missing() {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("clip.avi");
        std::fs::write(&path, crate::demo_clip::avi()).unwrap();
        let mut player = Player::start(&path, &Arc::default()).unwrap();
        for speed in crate::video_player::SPEEDS {
            player.apply(PlayerCommand::SetSpeed(speed));
            let set = player.client.get_string_bytes(c"speed").unwrap();
            let set: f64 = String::from_utf8(set).unwrap().parse().unwrap();
            assert!((set - speed).abs() < 0.001, "{set} instead of {speed}");
        }
        assert_eq!(
            player.client.get_flag(c"audio-pitch-correction"),
            Some(true)
        );
    }

    #[test]
    fn phase_waits_for_the_first_frame() {
        let mut state = observed(&[]);
        state.rendered = false;
        assert_eq!(state.phase(), PlaybackPhase::Loading);
        state.rendered = true;
        assert_eq!(state.phase(), PlaybackPhase::Playing);
    }

    #[test]
    fn phase_follows_pause_and_the_end_of_the_clip() {
        let paused = observed(&[(Property::Pause, Value::Flag(true))]);
        assert_eq!(paused.phase(), PlaybackPhase::Paused);
        // keep-open pauses on the last frame, which must read as ended.
        let ended = observed(&[
            (Property::Pause, Value::Flag(true)),
            (Property::EofReached, Value::Flag(true)),
        ]);
        assert_eq!(ended.phase(), PlaybackPhase::Ended);
        let replayed = observed(&[
            (Property::EofReached, Value::Flag(true)),
            (Property::EofReached, Value::Unavailable),
        ]);
        assert_eq!(replayed.phase(), PlaybackPhase::Playing);
    }

    #[test]
    fn an_error_wins_over_every_other_phase() {
        let mut state = observed(&[(Property::EofReached, Value::Flag(true))]);
        state.error = Some("unrecognized file format".to_owned());
        assert_eq!(
            state.phase(),
            PlaybackPhase::Error("unrecognized file format".to_owned())
        );
    }

    #[test]
    fn video_size_needs_both_sides() {
        let state = observed(&[(Property::Width, Value::Int(720))]);
        assert_eq!(state.video_size(), None);
        let state = observed(&[
            (Property::Width, Value::Int(720)),
            (Property::Height, Value::Int(1280)),
        ]);
        assert_eq!(state.snapshot().video_size, Some((720, 1280)));
    }

    #[test]
    fn values_of_the_wrong_format_or_unknown_ids_are_ignored() {
        let mut state = observed(&[(Property::Duration, Value::Double(12.))]);
        state.set(id(Property::Duration), Value::Flag(true));
        state.set(99, Value::Double(1.));
        assert_eq!(state.duration, 12.);
    }

    #[test]
    fn rotation_reads_any_turn_of_the_same_angle_alike() {
        assert_eq!(rotation_filter(-90), rotation_filter(270));
        assert_eq!(rotation_filter(450), rotation_filter(90));
        assert_ne!(rotation_filter(90), rotation_filter(270));
        assert_eq!(rotation_filter(0), b"");
        assert_eq!(rotation_filter(45), b"");
    }

    #[test]
    fn latest_keeps_only_the_newest_frame() {
        let latest = Arc::new(Latest::default());
        let frame = |width| DecodedFrame {
            width,
            height: 2,
            bgra: vec![0; width as usize * 8],
        };
        latest.publish(PlayerSnapshot::default(), Some(frame(2)));
        latest.publish(PlayerSnapshot::default(), Some(frame(4)));
        latest.publish(PlayerSnapshot::default(), None);
        latest.close();
        let updates = PlayerUpdates(latest);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let update = runtime.block_on(updates.next()).unwrap();
        assert_eq!(update.frame.map(|frame| frame.width), Some(4));
        assert_eq!(runtime.block_on(updates.next()), None);
    }

    #[test]
    fn commands_sent_before_the_worker_waits_are_not_lost() {
        let control = Control::default();
        control.send(PlayerCommand::ToggleMute);
        control.send(PlayerCommand::Shutdown);
        assert_eq!(
            control.wait(),
            vec![PlayerCommand::ToggleMute, PlayerCommand::Shutdown]
        );
    }

    #[test]
    fn audio_only_and_eof_clips_do_not_stay_stuck_loading() {
        let mut playing = observed(&[(Property::TimePos, Value::Double(1.0))]);
        playing.rendered = false;
        assert_eq!(playing.phase(), PlaybackPhase::Playing);

        let mut ended = observed(&[(Property::EofReached, Value::Flag(true))]);
        ended.rendered = false;
        assert_eq!(ended.phase(), PlaybackPhase::Ended);
    }

    #[test]
    fn consecutive_seeks_coalesce_to_the_last_one() {
        let commands = vec![
            PlayerCommand::SeekAbsolute(1.0),
            PlayerCommand::SeekAbsolute(2.0),
            PlayerCommand::SeekAbsolute(3.5),
            PlayerCommand::ToggleMute,
            PlayerCommand::SeekAbsolute(4.0),
            PlayerCommand::SeekAbsolute(5.0),
        ];
        assert_eq!(
            coalesce_commands(commands),
            vec![
                PlayerCommand::SeekAbsolute(3.5),
                PlayerCommand::ToggleMute,
                PlayerCommand::SeekAbsolute(5.0),
            ]
        );
    }
}
