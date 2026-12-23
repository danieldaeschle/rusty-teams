//! Windows check of the call's speaker path, without a Teams call.
//! `playout_probe [output device name part] [seconds]` sends a tone through a local call, plays it
//! on that device (default: the Windows default) and measures what this process really put out.
//! Set the device to 192 kHz or 5.1 in the Windows sound settings to check a format that only
//! Windows' converter can play (ADR 0078); at 48 kHz stereo only the normal path runs, so the
//! device's format is printed too. Exits with 1 when the tone does not come out.

#[cfg(windows)]
#[tokio::main]
async fn main() {
    let mut arguments = std::env::args().skip(1);
    let device = arguments.next().unwrap_or_default();
    let seconds = arguments
        .next()
        .map_or(5, |value| value.parse().expect("seconds"));
    if !probe::run(&device, seconds).await {
        std::process::exit(1);
    }
}

#[cfg(not(windows))]
fn main() {
    eprintln!("playout_probe runs on Windows only");
}

#[cfg(windows)]
mod probe {
    use std::time::{Duration, Instant};

    use calling::DeviceChoice;
    use calling::audio::{SAMPLE_RATE, rms, tone_ratio};
    use calling::audio_io::{AudioMode, AudioSetup};
    use calling::devices::{list_devices, select_output, shared_factory};
    use calling::mic_processing::MicSettings;
    use calling::pcm::SampleQueue;
    use libwebrtc::peer_connection_factory::native::PeerConnectionFactoryExt;
    use libwebrtc::prelude::*;
    use tokio::sync::mpsc;
    use tokio::time::{MissedTickBehavior, interval, timeout};
    use windows::Win32::Media::Audio::{
        IAudioClient, IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender,
    };
    use windows::Win32::System::Com::{
        CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree,
    };
    use windows::core::HSTRING;

    const TONE_HZ: f32 = 440.0;
    const SETTLE: Duration = Duration::from_secs(2);
    const AUDIBLE: f32 = 0.05;
    const CLEAN: f32 = 0.5;

    pub async fn run(device: &str, seconds: u64) -> bool {
        let factory = shared_factory();
        let choice = if device.is_empty() {
            DeviceChoice::SystemDefault
        } else {
            let outputs = list_devices(&factory).outputs;
            let found = outputs.iter().find(|output| output.name.contains(device));
            let Some(found) = found else {
                eprintln!("no output device with {device:?} in {outputs:?}");
                return false;
            };
            DeviceChoice::Device(found.key())
        };

        // The tone is this call's microphone, so nothing is recorded.
        let tone = AudioSetup::start(
            &factory,
            AudioMode::Tone,
            TONE_HZ,
            &DeviceChoice::SystemDefault,
            &DeviceChoice::SystemDefault,
            MicSettings::default(),
        );
        assert!(factory.acquire_platform_adm(), "no audio devices");
        factory.set_adm_playout_enabled(true);
        let opened = select_output(&factory, &choice);
        println!("device format: {}, opened: {opened}", mix_format(&choice));

        let queue = SampleQueue::default();
        let capture = calling::start_process_capture(queue.clone(), std::process::id())
            .expect("process capture");
        let (sender, receiver) = connect(&factory, &tone.track).await;

        let mut tick = interval(Duration::from_millis(10));
        tick.set_missed_tick_behavior(MissedTickBehavior::Burst);
        let started = Instant::now();
        let mut played = Vec::new();
        while started.elapsed() < SETTLE + Duration::from_secs(seconds) {
            tick.tick().await;
            while let Some(frame) = queue.next_frame() {
                if started.elapsed() > SETTLE {
                    played.extend_from_slice(&frame);
                }
            }
        }
        drop(capture);
        sender.close();
        receiver.close();
        factory.stop_playout();
        factory.release_platform_adm();
        tone.stop().await;

        let window = SAMPLE_RATE as usize / 50;
        let quiet = played
            .chunks_exact(window)
            .filter(|part| rms(part) < AUDIBLE)
            .count();
        // Averaged over single seconds: the call evens out clock drift with small phase jumps.
        let shares: Vec<f32> = played
            .chunks_exact(SAMPLE_RATE as usize)
            .map(|second| tone_ratio(second, TONE_HZ))
            .collect();
        let clean = shares.iter().sum::<f32>() / shares.len().max(1) as f32;
        let level = rms(&played);
        println!(
            "played {:.1} s, level {level:.3}, tone share {clean:.3}, quiet 20 ms windows {quiet}",
            played.len() as f32 / SAMPLE_RATE as f32
        );
        opened && level > AUDIBLE && clean > CLEAN
    }

    fn mix_format(choice: &DeviceChoice) -> String {
        let read = || unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = match choice {
                DeviceChoice::SystemDefault => {
                    enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?
                }
                DeviceChoice::Device(id) => enumerator.GetDevice(&HSTRING::from(id))?,
            };
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let format = client.GetMixFormat()?;
            let (rate, channels) = ((*format).nSamplesPerSec, (*format).nChannels);
            CoTaskMemFree(Some(format.cast()));
            windows::core::Result::Ok(format!("{rate} Hz, {channels} channels"))
        };
        read().unwrap_or_else(|error| error.to_string())
    }

    async fn connect(
        factory: &PeerConnectionFactory,
        track: &RtcAudioTrack,
    ) -> (PeerConnection, PeerConnection) {
        let peer = || {
            factory
                .create_peer_connection(RtcConfiguration::default())
                .expect("peer connection")
        };
        let (sender, receiver) = (peer(), peer());
        let (to_receiver, mut for_receiver) = mpsc::unbounded_channel::<IceCandidate>();
        let (to_sender, mut for_sender) = mpsc::unbounded_channel::<IceCandidate>();
        sender.on_ice_candidate(Some(Box::new(move |candidate| {
            let _ = to_receiver.send(candidate);
        })));
        receiver.on_ice_candidate(Some(Box::new(move |candidate| {
            let _ = to_sender.send(candidate);
        })));
        let (arrived, mut tracks) = mpsc::unbounded_channel();
        receiver.on_track(Some(Box::new(move |event| {
            let _ = arrived.send(event.track);
        })));
        sender
            .add_track(MediaStreamTrack::Audio(track.clone()), &["tone"])
            .expect("tone track");

        let offer = sender.create_offer(OfferOptions::default()).await.unwrap();
        sender.set_local_description(offer.clone()).await.unwrap();
        receiver.set_remote_description(offer).await.unwrap();
        let answer = receiver
            .create_answer(AnswerOptions::default())
            .await
            .unwrap();
        receiver
            .set_local_description(answer.clone())
            .await
            .unwrap();
        sender.set_remote_description(answer).await.unwrap();

        let (relay_sender, relay_receiver) = (sender.clone(), receiver.clone());
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    Some(candidate) = for_receiver.recv() => { let _ = relay_receiver.add_ice_candidate(candidate).await; }
                    Some(candidate) = for_sender.recv() => { let _ = relay_sender.add_ice_candidate(candidate).await; }
                    else => break,
                }
            }
        });
        timeout(Duration::from_secs(15), tracks.recv())
            .await
            .expect("the tone arrives within 15 s");
        (sender, receiver)
    }
}
