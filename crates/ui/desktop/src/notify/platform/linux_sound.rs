//! Linux and macOS notification and ringtone playback.
//!
//! On Linux the saved call output is a Pulse sink description or name. Tones go to that
//! sink. When the Pulse daemon is not running, Linux uses the same cpal lookup as macOS.
//! A sink that disappears while a tone is playing falls back to the system default.

use std::collections::HashSet;
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use rodio::Source;
use rodio::cpal::traits::{DeviceTrait, HostTrait};

use crate::notify::second_ringer::SecondRinger;

const POLL: Duration = Duration::from_millis(20);
static SOUND_OUTPUT: Mutex<Option<String>> = Mutex::new(None);
static LOGGED_MISSES: LazyLock<Mutex<HashSet<String>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

pub fn set_sound_output(device_key: Option<String>) {
    *SOUND_OUTPUT.lock().unwrap_or_else(|p| p.into_inner()) = device_key;
}

/// One Pulse sink, as listed by the daemon.
#[derive(Clone)]
pub(crate) struct PulseSink {
    pub name: String,
    pub description: String,
}

/// Trim, drop one leading `default:` prefix, then ASCII-lowercase.
pub(crate) fn normalized_audio_key(value: &str) -> String {
    let trimmed = value.trim();
    let rest = strip_default_prefix(trimmed).trim();
    rest.to_ascii_lowercase()
}

fn strip_default_prefix(value: &str) -> &str {
    const PREFIX: &str = "default:";
    match value.split_at_checked(PREFIX.len()) {
        Some((prefix, rest)) if prefix.eq_ignore_ascii_case(PREFIX) => rest,
        _ => value,
    }
}

/// Exact name or description match. A Game sink does not satisfy a Chat key.
pub(crate) fn matching_sink<'a>(sinks: &'a [PulseSink], key: &str) -> Option<&'a PulseSink> {
    let key = normalized_audio_key(key);
    if key.is_empty() {
        return None;
    }
    sinks.iter().find(|sink| {
        normalized_audio_key(&sink.name) == key || normalized_audio_key(&sink.description) == key
    })
}

/// True the first time this key is reported missing.
fn claim_miss(key: &str) -> bool {
    LOGGED_MISSES
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .insert(key.to_owned())
}

fn note_missing_once(key: &str, message: String) {
    if claim_miss(key) {
        app_base::diagnostics::record(message);
    }
}

/// True when a call-output key names this cpal device (id or friendly name).
pub(crate) fn device_matches_key(device_id: &str, device_name: &str, key: &str) -> bool {
    let key = key.trim();
    if key.is_empty() {
        return false;
    }
    if device_id == key || device_name == key {
        return true;
    }
    let key_lower = key.to_ascii_lowercase();
    let id_lower = device_id.to_ascii_lowercase();
    let name_lower = device_name.to_ascii_lowercase();
    id_lower == key_lower
        || name_lower == key_lower
        || (!key_lower.contains(' ') && id_lower.contains(&key_lower))
        || (key_lower.len() >= 4 && name_lower.contains(&key_lower))
}

/// PulseAudio first, like the call tones: it knows the speaker of the calls by its name.
pub(crate) fn open_speaker(
    recording: &crate::voice_player::Recording,
) -> Result<Box<dyn crate::voice_player::Speaker>, String> {
    #[cfg(target_os = "linux")]
    {
        let sink = selected_output_key()
            .and_then(|key| Some(matching_sink(&pulse_sinks()?, &key)?.name.clone()));
        match PulseSpeaker::open(sink.as_deref(), recording) {
            Ok(speaker) => return Ok(Box::new(speaker)),
            Err(error) => note_missing_once(
                "pulse:voice",
                format!("voice message: {error}, trying ALSA"),
            ),
        }
    }
    Ok(Box::new(crate::voice_player::RodioSpeaker::new(
        open_sink()?,
        recording,
    )))
}

#[cfg(target_os = "linux")]
struct PulseSpeaker(libpulse_simple_binding::Simple);

#[cfg(target_os = "linux")]
impl PulseSpeaker {
    fn open(
        sink: Option<&str>,
        recording: &crate::voice_player::Recording,
    ) -> Result<PulseSpeaker, String> {
        use libpulse_binding::def::BufferAttr;
        use libpulse_binding::sample::{Format, Spec};
        use libpulse_binding::stream::Direction;

        let spec = Spec {
            format: Format::FLOAT32NE,
            channels: u8::try_from(recording.channels).map_err(|_| "too many channels")?,
            rate: recording.rate,
        };
        if !spec.is_valid() {
            return Err("pulse cannot play this format".to_owned());
        }
        // Its own choice is up to two seconds, so long a pause would come late.
        let fifth = spec.rate * u32::from(spec.channels) * 4 / 5;
        let buffer = BufferAttr {
            maxlength: u32::MAX,
            tlength: fifth,
            prebuf: u32::MAX,
            minreq: u32::MAX,
            fragsize: u32::MAX,
        };
        libpulse_simple_binding::Simple::new(
            None,
            "rusty-teams",
            Direction::Playback,
            sink,
            "voice message",
            &spec,
            None,
            Some(&buffer),
        )
        .map(PulseSpeaker)
        .map_err(|error| format!("pulse open: {error}"))
    }
}

#[cfg(target_os = "linux")]
impl crate::voice_player::Speaker for PulseSpeaker {
    fn write(&mut self, samples: &[f32]) -> Result<(), String> {
        let bytes: Vec<u8> = samples.iter().flat_map(|s| s.to_ne_bytes()).collect();
        self.0
            .write(&bytes)
            .map_err(|error| format!("pulse write: {error}"))
    }

    fn finish(&mut self) {
        let _ = self.0.drain();
    }
}

struct Decoded {
    rate: u32,
    channels: u16,
    samples: Vec<f32>,
}

fn decode(bytes: &[u8]) -> Result<Decoded, String> {
    let decoder = rodio::Decoder::try_from(Cursor::new(bytes.to_vec()))
        .map_err(|error| format!("cannot decode notification sound: {error}"))?;
    let rate = decoder.sample_rate().get();
    let channels = decoder.channels().get();
    let samples = decoder.collect();
    Ok(Decoded {
        rate,
        channels,
        samples,
    })
}

fn play_on_rodio(
    sink: &mut rodio::MixerDeviceSink,
    bytes: Vec<u8>,
    looped: bool,
    stop: &AtomicBool,
) -> Result<(), String> {
    sink.log_on_drop(false);
    loop {
        if stop.load(Ordering::SeqCst) {
            return Ok(());
        }
        let player = rodio::play(sink.mixer(), Cursor::new(bytes.clone()))
            .map_err(|error| format!("cannot decode notification sound: {error}"))?;
        while !player.empty() {
            if stop.load(Ordering::SeqCst) {
                player.stop();
                return Ok(());
            }
            std::thread::sleep(POLL);
        }
        if !looped {
            return Ok(());
        }
    }
}

#[cfg(target_os = "linux")]
fn open_default_and_play(bytes: Vec<u8>, looped: bool, stop: &AtomicBool) -> Result<(), String> {
    if let Ok(decoded) = decode(&bytes) {
        match play_on_pulse(None, &decoded, looped, stop) {
            Ok(()) => return Ok(()),
            Err(error) => {
                if stop.load(Ordering::SeqCst) {
                    return Ok(());
                }
                note_missing_once(
                    "pulse:default",
                    format!("sound: default pulse output failed ({error}), trying ALSA default"),
                );
            }
        }
    }
    let mut sink = rodio::DeviceSinkBuilder::open_default_sink()
        .map_err(|error| format!("cannot open audio output: {error}"))?;
    play_on_rodio(&mut sink, bytes, looped, stop)
}

fn selected_output_key() -> Option<String> {
    SOUND_OUTPUT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}

fn find_output_device(key: &str) -> Option<rodio::cpal::Device> {
    output_devices().find(|device| {
        let SecondRinger { id, name } = identity(device);
        is_call_output(&id, &name, key)
    })
}

fn output_devices() -> impl Iterator<Item = rodio::cpal::Device> {
    rodio::cpal::default_host()
        .output_devices()
        .ok()
        .into_iter()
        .flatten()
}

fn identity(device: &rodio::cpal::Device) -> SecondRinger {
    SecondRinger {
        id: device_uid(device).unwrap_or_default(),
        name: device
            .description()
            .map(|description| description.name().to_owned())
            .unwrap_or_default(),
    }
}

/// On macOS the calls name their output by its CoreAudio number, cpal by its UID.
#[cfg(target_os = "macos")]
fn is_call_output(id: &str, name: &str, key: &str) -> bool {
    match key.trim().parse::<u32>() {
        Ok(number) => super::macos_audio_device::device_for_uid(id) == Some(number),
        Err(_) => device_matches_key(id, name, key),
    }
}

/// The UID behind a CoreAudio number, which changes each time the device is connected.
#[cfg(target_os = "macos")]
pub fn stable_output_id(key: &str) -> String {
    key.trim()
        .parse()
        .ok()
        .and_then(super::macos_audio_device::uid_of_device)
        .unwrap_or_else(|| key.to_owned())
}

#[cfg(not(target_os = "macos"))]
fn is_call_output(id: &str, name: &str, key: &str) -> bool {
    device_matches_key(id, name, key)
}

#[cfg(not(target_os = "macos"))]
fn open_sink() -> Result<rodio::MixerDeviceSink, String> {
    if let Some(key) = selected_output_key().as_ref() {
        if let Some(device) = find_output_device(key) {
            match rodio::DeviceSinkBuilder::from_device(device)
                .and_then(|builder| builder.open_stream())
            {
                Ok(sink) => return Ok(sink),
                Err(error) => app_base::diagnostics::record(format!(
                    "sound: selected output {key:?} failed ({error}), using system default"
                )),
            }
        } else {
            app_base::diagnostics::record(format!(
                "sound: selected output {key:?} not found, using system default"
            ));
        }
    }
    rodio::DeviceSinkBuilder::open_default_sink()
        .map_err(|error| format!("cannot open audio output: {error}"))
}

/// The stream config for a tone on a device that a call may be using at the same time.
///
/// rodio asks for a fixed buffer of about 50 ms (2048 frames at 48 kHz). On macOS cpal
/// writes that as the device's `kAudioDevicePropertyBufferFrameSize`. That property is
/// shared by every stream of this process on the device, so it also resizes the
/// buffer under WebRTC's running call playout, which then plays loud and distorted.
/// That buffer write is what breaks the call audio, and `BufferSize::Default` avoids it.
/// cpal 0.17.3 sets the sample rate only for input streams, so for an output stream the
/// rate below does not change the device. It only matches the tone to the device's rate.
#[cfg(any(target_os = "macos", test))]
fn shared_device_stream_config(
    channels: u16,
    stream_rate: u32,
    nominal_rate: Option<f64>,
) -> rodio::cpal::StreamConfig {
    let sample_rate = nominal_rate
        .filter(|rate| rate.is_finite() && *rate >= 1.0)
        .map(|rate| rate.round() as u32)
        .unwrap_or(stream_rate);
    rodio::cpal::StreamConfig {
        channels,
        sample_rate,
        buffer_size: rodio::cpal::BufferSize::Default,
    }
}

/// The speaker of the calls, else the default one, with a stream that leaves a running call alone.
#[cfg(target_os = "macos")]
fn open_sink() -> Result<rodio::MixerDeviceSink, String> {
    let open = |device: rodio::cpal::Device| {
        let state = device_uid(&device)
            .as_deref()
            .and_then(super::macos_audio_device::read_state);
        open_shared_device_sink(device, state.map(|state| state.nominal_rate))
    };
    if let Some(key) = selected_output_key() {
        match find_output_device(&key).map(open) {
            Some(Ok(sink)) => return Ok(sink),
            failed => note_missing_once(
                &key,
                match failed {
                    Some(Err(error)) => {
                        format!("sound: selected output failed ({error}), using system default")
                    }
                    _ => "sound: selected output not found, using system default".to_owned(),
                },
            ),
        }
    }
    rodio::cpal::default_host()
        .default_output_device()
        .ok_or_else(|| "cannot open audio output: no output device".to_owned())
        .and_then(open)
        .map_err(|error| format!("cannot open audio output: {error}"))
}

#[cfg(target_os = "macos")]
fn open_shared_device_sink(
    device: rodio::cpal::Device,
    nominal_rate: Option<f64>,
) -> Result<rodio::MixerDeviceSink, String> {
    let default = device
        .default_output_config()
        .map_err(|error| format!("cannot read output config: {error}"))?;
    let config =
        shared_device_stream_config(default.channels(), default.sample_rate(), nominal_rate);
    // `from_device` sets a fixed buffer. `with_config` replaces the whole stream config,
    // buffer size included (rodio 0.22 `DeviceSinkBuilder::with_config`), and the
    // fallback in `open_sink_or_fallback` builds from supported configs, which keep
    // `BufferSize::Default`.
    rodio::DeviceSinkBuilder::from_device(device)
        .map(|builder| builder.with_config(&config))
        .and_then(|builder| builder.open_sink_or_fallback())
        .map_err(|error| error.to_string())
}

fn device_uid(device: &rodio::cpal::Device) -> Option<String> {
    device.id().ok().map(|id| id.1)
}

#[cfg(target_os = "macos")]
fn describe_state(state: Option<super::macos_audio_device::DeviceState>) -> String {
    match state {
        Some(state) => format!(
            "{} Hz, buffer {} frames",
            state.nominal_rate, state.buffer_frames
        ),
        None => "unreadable".to_owned(),
    }
}

/// Plays on the selected output, or the system default. Logs only when the selected
/// output is unusable (once) or when the tone changed the output's rate or buffer size.
#[cfg(target_os = "macos")]
fn play_macos(bytes: Vec<u8>, looped: bool, stop: &AtomicBool) -> Result<(), String> {
    use super::macos_audio_device::read_state;

    let mut candidates = Vec::new();
    if let Some(key) = selected_output_key() {
        match find_output_device(&key) {
            Some(device) => candidates.push((Some(key), device)),
            None => note_missing_once(
                &key,
                "sound: selected output not found, using system default".to_owned(),
            ),
        }
    }
    if let Some(device) = rodio::cpal::default_host().default_output_device() {
        let selected_is_default = candidates
            .first()
            .is_some_and(|(_, selected)| device_uid(selected) == device_uid(&device));
        if !selected_is_default {
            candidates.push((None, device));
        }
    }
    let mut last_error = "cannot open audio output: no output device".to_owned();
    for (key, device) in candidates {
        let uid = device_uid(&device);
        let before = uid.as_deref().and_then(read_state);
        let mut sink = match open_shared_device_sink(device, before.map(|state| state.nominal_rate))
        {
            Ok(sink) => sink,
            Err(error) => {
                if let Some(key) = key {
                    note_missing_once(
                        &key,
                        format!("sound: selected output failed ({error}), using system default"),
                    );
                }
                last_error = format!("cannot open audio output: {error}");
                continue;
            }
        };
        let playing = uid.as_deref().and_then(read_state);
        if before != playing {
            app_base::diagnostics::record(format!(
                "sound: output changed when the tone stream opened ({} before, {} now), the call audio may be distorted",
                describe_state(before),
                describe_state(playing)
            ));
        }
        let result = play_on_rodio(&mut sink, bytes, looped, stop);
        drop(sink);
        let after = uid.as_deref().and_then(read_state);
        if after != playing {
            app_base::diagnostics::record(format!(
                "sound: output changed after the tone ({} before, {} now)",
                describe_state(playing),
                describe_state(after)
            ));
        }
        return result;
    }
    Err(last_error)
}

#[cfg(target_os = "linux")]
fn pulse_sinks() -> Option<Vec<PulseSink>> {
    query_pulse_sinks(None)
}

#[cfg(target_os = "linux")]
fn default_pulse_sink() -> Option<PulseSink> {
    query_pulse_sinks(Some("@DEFAULT_SINK@"))?.pop()
}

/// The sink with this name, or all of them.
#[cfg(target_os = "linux")]
fn query_pulse_sinks(name: Option<&str>) -> Option<Vec<PulseSink>> {
    use libpulse_binding::callbacks::ListResult;
    use libpulse_binding::context::introspect::SinkInfo;
    use libpulse_binding::context::{Context, FlagSet, State};
    use libpulse_binding::mainloop::standard::Mainloop;

    let mut mainloop = Mainloop::new()?;
    let mut context = Context::new(&mainloop, "rusty-teams")?;
    context.connect(None, FlagSet::NOAUTOSPAWN, None).ok()?;
    let deadline = std::time::Instant::now() + Duration::from_millis(400);
    loop {
        if std::time::Instant::now() > deadline {
            return None;
        }
        let _ = mainloop.iterate(false);
        match context.get_state() {
            State::Ready => break,
            State::Failed | State::Terminated => return None,
            _ => std::thread::sleep(Duration::from_millis(5)),
        }
    }
    // The list gets its own budget: a slow connect must not starve it, or the tone
    // would fall back to the fuzzy cpal device matching and could land on the wrong output.
    let deadline = std::time::Instant::now() + Duration::from_millis(400);
    let found = Arc::new(Mutex::new(Vec::new()));
    let done = Arc::new(AtomicBool::new(false));
    let found_cb = Arc::clone(&found);
    let done_cb = Arc::clone(&done);
    let collect = move |item: ListResult<&SinkInfo>| match item {
        ListResult::Item(info) => found_cb
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .push(PulseSink {
                name: info.name.as_deref().unwrap_or("").to_owned(),
                description: info.description.as_deref().unwrap_or("").to_owned(),
            }),
        ListResult::End | ListResult::Error => done_cb.store(true, Ordering::SeqCst),
    };
    let introspect = context.introspect();
    let operation = match name {
        Some(name) => introspect.get_sink_info_by_name(name, collect),
        None => introspect.get_sink_info_list(collect),
    };
    while !done.load(Ordering::SeqCst) {
        if std::time::Instant::now() > deadline {
            return None;
        }
        let _ = mainloop.iterate(false);
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(operation);
    Some(
        found
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone(),
    )
}

#[cfg(target_os = "linux")]
fn play_on_pulse(
    sink_name: Option<&str>,
    decoded: &Decoded,
    looped: bool,
    stop: &AtomicBool,
) -> Result<(), String> {
    use libpulse_binding::sample::{Format, Spec};
    use libpulse_binding::stream::Direction;
    use libpulse_simple_binding::Simple;

    let channels =
        u8::try_from(decoded.channels).map_err(|_| "too many audio channels".to_owned())?;
    let spec = Spec {
        format: Format::FLOAT32NE,
        channels,
        rate: decoded.rate,
    };
    if !spec.is_valid() {
        return Err(format!(
            "pulse cannot play {} Hz {} ch",
            decoded.rate, decoded.channels
        ));
    }
    let label = sink_name.unwrap_or("default");
    let simple = Simple::new(
        None,
        "rusty-teams",
        Direction::Playback,
        sink_name,
        "call tone",
        &spec,
        None,
        None,
    )
    .map_err(|error| format!("pulse open {label}: {error}"))?;
    let frame = decoded.channels as usize;
    let chunk = (decoded.rate as usize / 10).max(1) * frame.max(1);
    loop {
        for piece in decoded.samples.chunks(chunk.max(1)) {
            if stop.load(Ordering::SeqCst) {
                return Ok(());
            }
            let mut bytes = Vec::with_capacity(piece.len() * 4);
            for sample in piece {
                bytes.extend_from_slice(&sample.to_ne_bytes());
            }
            simple
                .write(&bytes)
                .map_err(|error| format!("pulse write: {error}"))?;
        }
        if !looped {
            simple
                .drain()
                .map_err(|error| format!("pulse drain: {error}"))?;
            return Ok(());
        }
    }
}

#[cfg(target_os = "linux")]
fn play_linux(bytes: Vec<u8>, looped: bool, stop: &AtomicBool) -> Result<(), String> {
    let key = SOUND_OUTPUT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    if let Some(key) = key.filter(|key| !normalized_audio_key(key).is_empty()) {
        match pulse_sinks() {
            Some(sinks) => {
                if let Some(sink) = matching_sink(&sinks, &key) {
                    let decoded = decode(&bytes)?;
                    match play_on_pulse(Some(&sink.name), &decoded, looped, stop) {
                        Ok(()) => return Ok(()),
                        Err(error)
                            if error.starts_with("pulse open ")
                                || error.starts_with("pulse cannot play")
                                || error.starts_with("pulse write")
                                || error.starts_with("pulse drain") =>
                        {
                            note_missing_once(
                                &key,
                                format!(
                                    "sound: selected output {key:?} failed ({error}), using system default"
                                ),
                            );
                        }
                        Err(error) => return Err(error),
                    }
                } else {
                    note_missing_once(
                        &key,
                        format!("sound: selected output {key:?} not found, using system default"),
                    );
                }
            }
            None => {
                note_missing_once(
                    &format!("pulse:{key}"),
                    format!("sound: pulse unavailable for {key:?}, trying the device list"),
                );
                let mut sink = open_sink()?;
                return play_on_rodio(&mut sink, bytes, looped, stop);
            }
        }
    }
    open_default_and_play(bytes, looped, stop)
}

fn play(bytes: Vec<u8>, looped: bool, stop: Arc<AtomicBool>) -> Result<(), String> {
    if stop.load(Ordering::SeqCst) {
        return Ok(());
    }
    #[cfg(target_os = "linux")]
    {
        return play_linux(bytes, looped, &stop);
    }
    #[cfg(target_os = "macos")]
    {
        play_macos(bytes, looped, &stop)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let mut sink = open_sink()?;
        play_on_rodio(&mut sink, bytes, looped, &stop)
    }
}

pub fn play_mp3_until(bytes: Vec<u8>, looped: bool, stop: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        if let Err(error) = play(bytes, looped, stop) {
            app_base::diagnostics::record(format!("sound: {error}"));
        }
    });
}

/// Rings on a second device too. Nothing plays when the call tones already use that device,
/// or when it is not connected.
pub fn play_second_ring(bytes: Vec<u8>, ringer: SecondRinger, stop: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        if stop.load(Ordering::SeqCst) {
            return;
        }
        if let Err(error) = ring_on(&ringer, bytes, &stop) {
            note_missing_once(
                &format!("second ringer:{}", ringer.id),
                format!("sound: secondary ringer: {error}"),
            );
        }
    });
}

#[cfg(target_os = "linux")]
fn ring_on(ringer: &SecondRinger, bytes: Vec<u8>, stop: &AtomicBool) -> Result<(), String> {
    let Some(sinks) = pulse_sinks() else {
        return ring_on_device(ringer, bytes, stop);
    };
    let sink = matching_sink(&sinks, &ringer.id)
        .or_else(|| matching_sink(&sinks, &ringer.name))
        .ok_or("device not found")?;
    if sink.name == call_tone_sink(&sinks, selected_output_key(), default_pulse_sink) {
        return Ok(());
    }
    play_on_pulse(Some(&sink.name), &decode(&bytes)?, true, stop)
}

#[cfg(target_os = "linux")]
fn call_tone_sink(
    sinks: &[PulseSink],
    selected: Option<String>,
    default: impl FnOnce() -> Option<PulseSink>,
) -> String {
    selected
        .and_then(|key| matching_sink(sinks, &key).cloned())
        .or_else(default)
        .map(|sink| sink.name)
        .unwrap_or_default()
}

#[cfg(not(target_os = "linux"))]
fn ring_on(ringer: &SecondRinger, bytes: Vec<u8>, stop: &AtomicBool) -> Result<(), String> {
    ring_on_device(ringer, bytes, stop)
}

fn ring_on_device(ringer: &SecondRinger, bytes: Vec<u8>, stop: &AtomicBool) -> Result<(), String> {
    let device = ringer
        .find_in(output_devices(), identity)
        .ok_or("device not found")?;
    if call_tone_device().as_ref().and_then(device_uid) == device_uid(&device) {
        return Ok(());
    }
    let mut sink = open_device_sink(device)?;
    play_on_rodio(&mut sink, bytes, true, stop)
}

fn call_tone_device() -> Option<rodio::cpal::Device> {
    selected_output_key()
        .and_then(|key| find_output_device(&key))
        .or_else(|| rodio::cpal::default_host().default_output_device())
}

#[cfg(target_os = "macos")]
fn open_device_sink(device: rodio::cpal::Device) -> Result<rodio::MixerDeviceSink, String> {
    let state = device_uid(&device).and_then(|uid| super::macos_audio_device::read_state(&uid));
    open_shared_device_sink(device, state.map(|state| state.nominal_rate))
}

#[cfg(not(target_os = "macos"))]
fn open_device_sink(device: rodio::cpal::Device) -> Result<rodio::MixerDeviceSink, String> {
    rodio::DeviceSinkBuilder::from_device(device)
        .and_then(|builder| builder.open_stream())
        .map_err(|error| error.to_string())
}

pub fn play_mp3(bytes: Vec<u8>) {
    play_mp3_until(bytes, false, Arc::new(AtomicBool::new(false)));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sink(name: &str, description: &str) -> PulseSink {
        PulseSink {
            name: name.to_owned(),
            description: description.to_owned(),
        }
    }

    /// The Teams notification sound the app cached on an earlier run.
    fn cached_notification() -> Vec<u8> {
        let directory = crate::notify::sound_cache::cache_directory().expect("cache directory");
        crate::notify::sound_cache::read_cached(
            &directory,
            "00_teams_basic_notification_r4_default.mp3",
        )
        .expect("start the app once so it caches the Teams notification sound")
    }

    fn headset_sinks() -> Vec<PulseSink> {
        vec![
            sink("alsa_output.headset.mono-chat", "Headset Chat"),
            sink("alsa_output.headset.stereo-game", "Headset Game"),
        ]
    }

    #[test]
    fn a_tone_keeps_the_device_buffer_size_and_nominal_rate() {
        let config = shared_device_stream_config(2, 44_100, Some(48_000.0));
        assert_eq!(config.channels, 2);
        assert_eq!(config.sample_rate, 48_000);
        assert_eq!(config.buffer_size, rodio::cpal::BufferSize::Default);
    }

    #[test]
    fn a_tone_uses_the_stream_rate_when_the_nominal_rate_is_unreadable() {
        for nominal in [None, Some(0.0), Some(f64::NAN)] {
            let config = shared_device_stream_config(2, 48_000, nominal);
            assert_eq!(config.sample_rate, 48_000);
            assert_eq!(config.buffer_size, rodio::cpal::BufferSize::Default);
        }
    }

    #[test]
    fn a_fractional_nominal_rate_rounds_to_the_nearest_hertz() {
        let config = shared_device_stream_config(1, 44_100, Some(44_099.6));
        assert_eq!(config.sample_rate, 44_100);
    }

    #[test]
    fn cancelled_playback_does_not_open_a_device_or_decode_audio() {
        assert!(play(Vec::new(), true, Arc::new(AtomicBool::new(true))).is_ok());
    }

    #[test]
    fn call_output_keys_match_cpal_ids_and_friendly_names() {
        assert!(device_matches_key(
            "sink-a",
            "Front Speakers",
            "Front Speakers"
        ));
        assert!(device_matches_key("sink-a", "Front Speakers", "sink-a"));
        assert!(device_matches_key(
            "sink-a",
            "Front Speakers",
            "front speakers"
        ));
        assert!(device_matches_key(
            "alsa_output.pci-0000_00_1f.3.analog-stereo",
            "Built-in Audio Analog Stereo",
            "alsa_output.pci-0000_00_1f.3.analog-stereo"
        ));
        assert!(!device_matches_key(
            "sink-a",
            "Front Speakers",
            "Headphones"
        ));
        assert!(!device_matches_key("id", "Speaker", ""));
    }

    #[test]
    fn a_pulse_description_selects_that_sink_and_not_the_other_output() {
        let sinks = headset_sinks();
        let game = matching_sink(&sinks, "Headset Game").unwrap();
        assert_eq!(game.name, "alsa_output.headset.stereo-game");
        let prefixed = matching_sink(&sinks, "default: Headset Game").unwrap();
        assert_eq!(prefixed.name, "alsa_output.headset.stereo-game");
        let chat = matching_sink(&sinks, "Headset Chat").unwrap();
        assert_eq!(chat.name, "alsa_output.headset.mono-chat");
        assert!(matching_sink(&sinks, "Headset Game").unwrap().name != chat.name);
        assert!(matching_sink(&sinks, "missing output").is_none());
        assert!(matching_sink(&sinks, "Game").is_none());
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn an_output_is_saved_by_its_uid_and_not_by_its_number() {
        for uid in output_devices().filter_map(|device| device_uid(&device)) {
            let number = super::super::macos_audio_device::device_for_uid(&uid).unwrap();
            assert_eq!(stable_output_id(&number.to_string()), uid);
        }
        assert_eq!(stable_output_id("Speakers"), "Speakers");
    }

    #[test]
    fn a_device_name_in_any_script_is_matched() {
        let sinks = vec![sink("alsa_output.laptop", "笔记本扬声器")];
        assert!(matching_sink(&sinks, "Speakers").is_none());
        assert_eq!(
            matching_sink(&sinks, "笔记本扬声器").map(|found| found.name.as_str()),
            Some("alsa_output.laptop")
        );
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn call_tones_use_the_selected_sink_or_the_default_one() {
        let sinks = headset_sinks();
        let default = || Some(sink("alsa_output.speakers", "Speakers"));
        let tone_sink = |key: Option<&str>| call_tone_sink(&sinks, key.map(Into::into), default);
        assert_eq!(
            tone_sink(Some("Headset Game")),
            "alsa_output.headset.stereo-game"
        );
        assert_eq!(tone_sink(Some("unplugged")), "alsa_output.speakers");
        assert_eq!(tone_sink(None), "alsa_output.speakers");
    }

    #[test]
    fn a_missing_key_is_noted_once() {
        let key = format!("missing-output-{}", std::process::id());
        assert!(claim_miss(&key));
        assert!(!claim_miss(&key));
        assert!(claim_miss(&format!("{key}-other")));
    }

    #[test]
    #[ignore = "plays the cached Teams notification on the real default audio output"]
    fn notification_plays_on_default_output() {
        play(
            cached_notification(),
            false,
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "plays a short tone on the Pulse sink named by CALL_OUTPUT_KEY"]
    fn selected_pulse_sink_plays_the_tone() {
        let key = std::env::var("CALL_OUTPUT_KEY").expect("CALL_OUTPUT_KEY");
        let sinks = pulse_sinks().expect("pulse");
        let sink = matching_sink(&sinks, &key).unwrap_or_else(|| {
            panic!(
                "no sink for {key:?}; have {}",
                sinks
                    .iter()
                    .map(|sink| format!("{} ({})", sink.description, sink.name))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        });
        eprintln!("pulse sink {} ({})", sink.name, sink.description);
        set_sound_output(Some(key));
        play(
            cached_notification(),
            false,
            Arc::new(AtomicBool::new(false)),
        )
        .unwrap();
    }
}
