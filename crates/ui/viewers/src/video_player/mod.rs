mod mpv_backend;
mod mpv_ffi;

use std::path::PathBuf;

pub use mpv_backend::{PlayerUpdate, VideoPlayerSession};

pub const MAX_FRAME_EDGE: u32 = 1280;

/// The speeds Teams offers for videos and meeting recordings, in the order of its list.
pub const SPEEDS: [f64; 6] = [2., 1.8, 1.5, 1.2, 1., 0.8];

#[derive(Debug, Clone, Default, PartialEq)]
pub enum PlaybackPhase {
    #[default]
    Loading,
    Playing,
    Paused,
    Ended,
    Error(String),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlayerSnapshot {
    pub phase: PlaybackPhase,
    pub position_secs: f64,
    pub duration_secs: f64,
    pub muted: bool,
    pub video_size: Option<(u32, u32)>,
}

/// One decoded frame: rows top to bottom, 4 bytes per pixel in B, G, R, A order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PlayerCommand {
    TogglePause,
    SetPaused(bool),
    SeekAbsolute(f64),
    SeekRelative(f64),
    ToggleMute,
    SetSpeed(f64),
    Shutdown,
}

/// Ensures `LC_NUMERIC` is `"C"` on Unix before worker threads start, as
/// required by libmpv.
pub fn prepare_locale() {
    mpv_ffi::use_c_numeric_locale();
}

/// Whether libmpv can be loaded. The first call loads it, so call this off
/// the UI thread.
pub fn available() -> bool {
    mpv_ffi::available()
}

/// Starts playing `path` on a new worker thread. Errors only when libmpv is
/// missing or the thread cannot start; a file libmpv cannot play reports
/// [`PlaybackPhase::Error`] through the session's updates.
pub fn open(path: PathBuf) -> Result<VideoPlayerSession, String> {
    mpv_backend::spawn(path)
}

/// The size to decode a `video_size` video at: the same shape, no edge
/// longer than `max_edge`, both sides even and at least 2.
pub fn render_dimensions(video_size: (u32, u32), max_edge: u32) -> (u32, u32) {
    let (width, height) = video_size;
    if width == 0 || height == 0 {
        return (2, 2);
    }
    let scale = (f64::from(max_edge) / f64::from(width.max(height))).min(1.);
    let even = |side: u32| (((f64::from(side) * scale).round() as u32) & !1).max(2);
    (even(width), even(height))
}

/// The next speed of [`SPEEDS`] up or down, or the same one at the end of the list.
pub fn next_speed(speed: f64, faster: bool) -> f64 {
    let next = if faster {
        SPEEDS.iter().rev().find(|other| **other > speed)
    } else {
        SPEEDS.iter().find(|other| **other < speed)
    };
    next.copied().unwrap_or(speed)
}

pub fn speed_label(speed: f64) -> String {
    format!("{speed}x")
}

/// `0:04`, `1:23` or `1:02:05`. Anything that is not a time shows as `0:00`.
pub fn format_timecode(seconds: f64) -> String {
    let total = if seconds.is_finite() && seconds > 0. {
        seconds.floor() as u64
    } else {
        0
    };
    let (hours, minutes, seconds) = (total / 3600, total / 60 % 60, total % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes}:{seconds:02}")
    }
}

pub fn scrub_position(
    pointer_x: f32,
    track_left: f32,
    track_width: f32,
    duration_secs: f64,
) -> f64 {
    let measurable = track_width > 0. && duration_secs.is_finite() && duration_secs > 0.;
    if !measurable {
        return 0.;
    }
    let fraction = (pointer_x - track_left) / track_width;
    if fraction.is_nan() {
        return 0.;
    }
    f64::from(fraction.clamp(0., 1.)) * duration_secs
}

pub fn progress_fraction(position_secs: f64, duration_secs: f64) -> f32 {
    if !(duration_secs.is_finite() && duration_secs > 0.) || !position_secs.is_finite() {
        return 0.;
    }
    (position_secs / duration_secs).clamp(0., 1.) as f32
}

#[cfg(any(test, feature = "test-support"))]
pub fn libmpv_missing() -> bool {
    if available() {
        return false;
    }
    assert!(
        std::env::var_os("REQUIRE_LIBMPV").is_none(),
        "libmpv is not installed"
    );
    eprintln!("skipped: libmpv is not installed");
    true
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::mpv_backend::PlayerUpdates;
    use super::*;

    #[test]
    fn render_dimensions_keep_the_shape_and_cap_the_long_edge() {
        assert_eq!(render_dimensions((720, 1280), 1280), (720, 1280));
        assert_eq!(render_dimensions((1920, 1080), 1280), (1280, 720));
        assert_eq!(render_dimensions((1080, 1920), 1280), (720, 1280));
        assert_eq!(render_dimensions((3840, 2160), 640), (640, 360));
    }

    #[test]
    fn render_dimensions_never_upscale_and_stay_even() {
        assert_eq!(render_dimensions((180, 320), 1280), (180, 320));
        assert_eq!(render_dimensions((181, 321), 1280), (180, 320));
        assert_eq!(render_dimensions((1, 1), 1280), (2, 2));
        assert_eq!(render_dimensions((4000, 3), 1280), (1280, 2));
    }

    #[test]
    fn render_dimensions_survive_zero_sizes() {
        assert_eq!(render_dimensions((0, 0), 1280), (2, 2));
        assert_eq!(render_dimensions((0, 720), 1280), (2, 2));
        assert_eq!(render_dimensions((1280, 720), 0), (2, 2));
    }

    #[test]
    fn speeds_step_through_the_list_and_stop_at_its_ends() {
        let walk = |start: f64, faster: bool| {
            let steps = std::iter::successors(Some(start), |speed| {
                Some(next_speed(*speed, faster)).filter(|next| next != speed)
            });
            steps.map(speed_label).collect::<Vec<_>>()
        };
        assert_eq!(walk(1., true), ["1x", "1.2x", "1.5x", "1.8x", "2x"]);
        assert_eq!(walk(1., false), ["1x", "0.8x"]);
    }

    #[test]
    fn timecodes_read_like_a_video_player() {
        assert_eq!(format_timecode(0.), "0:00");
        assert_eq!(format_timecode(4.9), "0:04");
        assert_eq!(format_timecode(83.), "1:23");
        assert_eq!(format_timecode(599.99), "9:59");
        assert_eq!(format_timecode(3725.), "1:02:05");
    }

    #[test]
    fn timecodes_of_non_times_are_zero() {
        assert_eq!(format_timecode(-3.), "0:00");
        assert_eq!(format_timecode(f64::NAN), "0:00");
        assert_eq!(format_timecode(f64::INFINITY), "0:00");
    }

    #[test]
    fn scrubbing_maps_the_pointer_onto_the_clip() {
        assert_eq!(scrub_position(150., 100., 200., 12.), 3.);
        assert_eq!(scrub_position(100., 100., 200., 12.), 0.);
        assert_eq!(scrub_position(300., 100., 200., 12.), 12.);
    }

    #[test]
    fn scrubbing_outside_the_track_clamps_to_its_ends() {
        assert_eq!(scrub_position(20., 100., 200., 12.), 0.);
        assert_eq!(scrub_position(900., 100., 200., 12.), 12.);
        assert_eq!(scrub_position(150., 100., 0., 12.), 0.);
        assert_eq!(scrub_position(150., 100., 200., 0.), 0.);
        assert_eq!(scrub_position(f32::NAN, 100., 200., 12.), 0.);
        assert_eq!(scrub_position(150., 100., 200., f64::INFINITY), 0.);
    }

    #[test]
    fn progress_is_a_clamped_fraction() {
        assert_eq!(progress_fraction(3., 12.), 0.25);
        assert_eq!(progress_fraction(-1., 12.), 0.);
        assert_eq!(progress_fraction(13., 12.), 1.);
        assert_eq!(progress_fraction(3., 0.), 0.);
        assert_eq!(progress_fraction(f64::NAN, 12.), 0.);
    }

    struct Watch {
        runtime: tokio::runtime::Runtime,
        updates: PlayerUpdates,
    }

    impl Watch {
        fn new(updates: PlayerUpdates) -> Self {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_time()
                .build()
                .unwrap();
            Self { runtime, updates }
        }

        fn next(&self) -> Option<PlayerUpdate> {
            self.runtime.block_on(async {
                tokio::time::timeout(Duration::from_secs(10), self.updates.next())
                    .await
                    .expect("the player went quiet")
            })
        }

        fn until(&self, what: &str, done: impl Fn(&PlayerUpdate) -> bool) -> PlayerUpdate {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                let update = self
                    .next()
                    .unwrap_or_else(|| panic!("the player stopped before {what}"));
                if done(&update) {
                    return update;
                }
            }
        }
    }

    #[test]
    fn plays_the_demo_clip_with_libmpv() {
        if libmpv_missing() {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("clip.avi");
        std::fs::write(&path, crate::demo_clip::avi()).unwrap();
        let player = open(path).unwrap();
        let watch = Watch::new(player.updates());

        let first = watch.until("the first frame", |update| update.frame.is_some());
        let frame = first.frame.unwrap();
        assert_eq!((frame.width, frame.height), crate::demo_clip::SIZE);
        assert_eq!(frame.bgra.len(), (frame.width * frame.height * 4) as usize);
        let (pixels, _) = frame.bgra.as_chunks::<4>();
        assert!(
            pixels.iter().all(|pixel| pixel[3] == 0xff),
            "frames must be opaque"
        );
        assert!(
            pixels.iter().any(|pixel| pixel[..3] != [0, 0, 0]),
            "the frame has picture"
        );
        assert_eq!(first.snapshot.video_size, Some(crate::demo_clip::SIZE));

        let playing = watch.until("playback", |update| {
            update.snapshot.phase == PlaybackPhase::Playing && update.snapshot.duration_secs > 0.
        });
        assert!((playing.snapshot.duration_secs - 3.).abs() < 0.2);

        player.send(PlayerCommand::TogglePause);
        watch.until("pause", |update| {
            update.snapshot.phase == PlaybackPhase::Paused
        });

        player.send(PlayerCommand::SeekAbsolute(2.));
        let seeked = watch.until("the frame at the seek", |update| {
            (update.snapshot.position_secs - 2.).abs() < 0.15 && update.frame.is_some()
        });
        assert!(seeked.frame.unwrap().bgra != frame.bgra, "the clip moves");

        player.send(PlayerCommand::ToggleMute);
        watch.until("mute", |update| update.snapshot.muted);

        player.send(PlayerCommand::SetPaused(false));
        watch.until("the end", |update| {
            update.snapshot.phase == PlaybackPhase::Ended
        });

        player.send(PlayerCommand::TogglePause);
        watch.until("the replay", |update| {
            update.snapshot.phase == PlaybackPhase::Playing && update.snapshot.position_secs < 1.
        });

        drop(player);
        while watch.next().is_some() {}
    }

    /// A QuickTime clip of raw RGB frames, left half red and right half blue,
    /// whose track matrix says to show it turned 90° clockwise: how phones
    /// store portrait video.
    fn rotated_quicktime_clip() -> Vec<u8> {
        const WIDTH: u16 = 32;
        const HEIGHT: u16 = 16;
        const FRAMES: u32 = 10;
        fn atom(kind: &[u8; 4], parts: &[&[u8]]) -> Vec<u8> {
            let body = parts.concat();
            [&(body.len() as u32 + 8).to_be_bytes()[..], kind, &body].concat()
        }
        fn words(values: &[u32]) -> Vec<u8> {
            values
                .iter()
                .flat_map(|value| value.to_be_bytes())
                .collect()
        }
        let matrix = |a: i32, b: i32, c: i32, d: i32, x: i32| {
            words(&[
                a as u32,
                b as u32,
                0,
                c as u32,
                d as u32,
                0,
                x as u32,
                0,
                1 << 30,
            ])
        };
        let one = 1 << 16;
        let frame: Vec<u8> = (0..HEIGHT)
            .flat_map(|_| 0..WIDTH)
            .flat_map(|x| {
                if x < WIDTH / 2 {
                    [255, 0, 0]
                } else {
                    [0, 0, 255]
                }
            })
            .collect();

        let ftyp = atom(b"ftyp", &[b"qt  ", &words(&[0x200]), b"qt  "]);
        let mdat = atom(b"mdat", &[&frame.repeat(FRAMES as usize)]);
        let mvhd = atom(
            b"mvhd",
            &[
                &words(&[0, 0, 0, 10, FRAMES, 0x10000]),
                &[1, 0],
                &[0; 10],
                &matrix(one, 0, 0, one, 0),
                &[0; 24],
                &words(&[2]),
            ],
        );
        let tkhd = atom(
            b"tkhd",
            &[
                &words(&[3, 0, 0, 1, 0, FRAMES, 0, 0, 0, 0]),
                &matrix(0, one, -one, 0, i32::from(HEIGHT) << 16),
                &words(&[u32::from(WIDTH) << 16, u32::from(HEIGHT) << 16]),
            ],
        );
        let sample = [
            &[0; 6][..],
            &[0, 1],
            &[0; 16],
            &WIDTH.to_be_bytes(),
            &HEIGHT.to_be_bytes(),
            &words(&[0x48_0000, 0x48_0000, 0]),
            &[0, 1],
            &[0; 32],
            &[0, 24, 0xff, 0xff],
        ]
        .concat();
        let stbl = atom(
            b"stbl",
            &[
                &atom(b"stsd", &[&words(&[0, 1]), &atom(b"raw ", &[&sample])]),
                &atom(b"stts", &[&words(&[0, 1, FRAMES, 1])]),
                &atom(b"stsc", &[&words(&[0, 1, 1, FRAMES, 1])]),
                &atom(b"stsz", &[&words(&[0, frame.len() as u32, FRAMES])]),
                &atom(b"stco", &[&words(&[0, 1, ftyp.len() as u32 + 8])]),
            ],
        );
        let dinf = atom(
            b"dinf",
            &[&atom(
                b"dref",
                &[&words(&[0, 1]), &atom(b"url ", &[&words(&[1])])],
            )],
        );
        let minf = atom(
            b"minf",
            &[&atom(b"vmhd", &[&words(&[1]), &[0; 8]]), &dinf, &stbl],
        );
        let mdia = atom(
            b"mdia",
            &[
                &atom(b"mdhd", &[&words(&[0, 0, 0, 10, FRAMES, 0])]),
                &atom(b"hdlr", &[&words(&[0]), b"mhlrvide", &[0; 13]]),
                &minf,
            ],
        );
        let moov = atom(b"moov", &[&mvhd, &atom(b"trak", &[&tkhd, &mdia])]);
        [ftyp, mdat, moov].concat()
    }

    /// libmpv's software renderer aborts the process on rotated clips, so
    /// the player must turn them itself.
    #[test]
    fn turns_a_rotated_phone_clip_upright() {
        if libmpv_missing() {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("portrait.mov");
        std::fs::write(&path, rotated_quicktime_clip()).unwrap();
        let player = open(path).unwrap();
        let watch = Watch::new(player.updates());

        let first = watch.until("the first frame", |update| update.frame.is_some());
        let frame = first.frame.unwrap();
        assert_eq!((frame.width, frame.height), (16, 32));
        let rgb = |x: u32, y: u32| {
            let at = ((y * frame.width + x) * 4) as usize;
            [frame.bgra[at + 2], frame.bgra[at + 1], frame.bgra[at]]
        };
        let (top, bottom) = (rgb(8, 4), rgb(8, 27));
        assert!(top[0] > 200 && top[2] < 60, "top is {top:?}");
        assert!(bottom[2] > 200 && bottom[0] < 60, "bottom is {bottom:?}");
        assert_eq!(first.snapshot.video_size, Some((16, 32)));

        drop(player);
        while watch.next().is_some() {}
    }

    #[test]
    fn a_file_libmpv_cannot_read_reports_an_error() {
        if libmpv_missing() {
            return;
        }
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("clip.mp4");
        std::fs::write(&path, b"not a video").unwrap();
        let player = open(path).unwrap();
        let update = Watch::new(player.updates()).until("the error", |update| {
            matches!(update.snapshot.phase, PlaybackPhase::Error(_))
        });
        let PlaybackPhase::Error(message) = update.snapshot.phase else {
            unreachable!()
        };
        assert!(!message.is_empty());
    }

    #[test]
    fn m3u_playlist_cannot_contact_a_url_or_open_another_file() {
        if libmpv_missing() {
            return;
        }
        use std::net::TcpListener;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let contacted = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let (server_contacted, server_stop) = (contacted.clone(), stop.clone());
        let server = std::thread::spawn(move || {
            while !server_stop.load(Ordering::Relaxed) {
                if listener.accept().is_ok() {
                    server_contacted.store(true, Ordering::SeqCst);
                    break;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        });

        let directory = tempfile::tempdir().unwrap();
        let target_clip = directory.path().join("target.avi");
        std::fs::write(&target_clip, crate::demo_clip::avi()).unwrap();

        let network_m3u = directory.path().join("network.mp4");
        std::fs::write(&network_m3u, format!("#EXTM3U\nhttp://{address}/leak\n")).unwrap();
        let player = open(network_m3u).unwrap();
        let update = Watch::new(player.updates()).until("network playlist error", |update| {
            assert!(
                update.frame.is_none(),
                "playlist clip must not render frames"
            );
            matches!(update.snapshot.phase, PlaybackPhase::Error(_))
        });
        assert!(matches!(update.snapshot.phase, PlaybackPhase::Error(_)));
        drop(player);

        let local_m3u = directory.path().join("local.mp4");
        std::fs::write(&local_m3u, format!("#EXTM3U\n{}\n", target_clip.display())).unwrap();
        let player = open(local_m3u).unwrap();
        let update = Watch::new(player.updates()).until("local playlist error", |update| {
            assert!(
                update.frame.is_none(),
                "playlist clip must not play referenced local file"
            );
            matches!(update.snapshot.phase, PlaybackPhase::Error(_))
        });
        assert!(matches!(update.snapshot.phase, PlaybackPhase::Error(_)));
        drop(player);

        let edl = directory.path().join("edl.mp4");
        std::fs::write(&edl, format!("# mpv EDL v0\n{}\n", target_clip.display())).unwrap();
        let player = open(edl).unwrap();
        let update = Watch::new(player.updates()).until("edl error", |update| {
            assert!(
                update.frame.is_none(),
                "EDL clip must not play referenced local file"
            );
            matches!(update.snapshot.phase, PlaybackPhase::Error(_))
        });
        assert!(matches!(update.snapshot.phase, PlaybackPhase::Error(_)));
        drop(player);

        let ffconcat = directory.path().join("concat.mp4");
        std::fs::write(
            &ffconcat,
            format!("ffconcat version 1.0\nfile {}\n", target_clip.display()),
        )
        .unwrap();
        let player = open(ffconcat).unwrap();
        let update = Watch::new(player.updates()).until("ffconcat error", |update| {
            assert!(
                update.frame.is_none(),
                "ffconcat clip must not read sibling local files"
            );
            matches!(update.snapshot.phase, PlaybackPhase::Error(_))
        });
        assert!(matches!(update.snapshot.phase, PlaybackPhase::Error(_)));
        drop(player);

        let sdp = directory.path().join("stream.mp4");
        std::fs::write(
            &sdp,
            "v=0\no=- 0 0 IN IP4 127.0.0.1\ns=test\nc=IN IP4 127.0.0.1\nt=0 0\nm=video 5004 RTP/AVP 96\na=rtpmap:96 H264/90000\n",
        )
        .unwrap();
        let player = open(sdp).unwrap();
        let update = Watch::new(player.updates()).until("sdp error", |update| {
            assert!(update.frame.is_none(), "SDP clip must be rejected");
            matches!(update.snapshot.phase, PlaybackPhase::Error(_))
        });
        assert!(matches!(update.snapshot.phase, PlaybackPhase::Error(_)));
        drop(player);

        stop.store(true, Ordering::Relaxed);
        server.join().unwrap();
        assert!(
            !contacted.load(Ordering::SeqCst),
            "crafted M3U playlist contacted a network URL"
        );
    }
}
