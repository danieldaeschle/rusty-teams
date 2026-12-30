#![cfg(target_os = "linux")]

use std::io::ErrorKind;
use std::os::unix::net::UnixStream;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use calling::devices::{DeviceChoice, DeviceEntry, list_devices, shared_factory};

const WEBRTC_NAME_BUFFER: usize = 128;

struct PrivatePulseAudio {
    dir: tempfile::TempDir,
    child: Child,
}

impl PrivatePulseAudio {
    fn start(device_name: &str) -> Option<Self> {
        let dir = tempfile::tempdir().expect("temporary folder");
        let path = dir.path();
        let socket = path.join("sock");
        let config = path.join("test.pa");
        let create_devices = format!(
            "load-module module-null-sink sink_name=longsink sink_properties=\"device.description='{device_name}'\"\n\
             load-module module-remap-source source_name=longmic master=longsink.monitor source_properties=\"device.description='{device_name}'\"\n\
             set-default-sink longsink\n\
             set-default-source longmic\n"
        );
        let open_socket = format!(
            "load-module module-native-protocol-unix auth-anonymous=1 socket={}\n",
            socket.display()
        );
        std::fs::write(&config, format!("{create_devices}{open_socket}")).expect("server config");

        let spawned = Command::new("pulseaudio")
            .args(["-n", "-F"])
            .arg(&config)
            .args(["--daemonize=no", "--exit-idle-time=60", "--use-pid-file=no"])
            .env("HOME", path)
            .env("XDG_RUNTIME_DIR", path)
            .env("PULSE_RUNTIME_PATH", path)
            .env("DBUS_SESSION_BUS_ADDRESS", "unix:path=/nonexistent")
            .env_remove("LD_LIBRARY_PATH")
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn();
        let child = match spawned {
            Ok(child) => child,
            Err(error)
                if error.kind() == ErrorKind::NotFound && std::env::var_os("CI").is_none() =>
            {
                eprintln!("skipped: the pulseaudio program is missing");
                return None;
            }
            Err(error) => panic!("cannot start pulseaudio: {error}"),
        };
        let mut server = Self { dir, child };

        let deadline = Instant::now() + Duration::from_secs(10);
        while UnixStream::connect(&socket).is_err() {
            let exited = server.child.try_wait().expect("server state");
            assert!(exited.is_none(), "pulseaudio stopped: {exited:?}");
            assert!(Instant::now() < deadline, "pulseaudio is not ready");
            std::thread::sleep(Duration::from_millis(25));
        }
        Some(server)
    }

    fn address(&self) -> String {
        format!("unix:{}", self.dir.path().join("sock").display())
    }
}

impl Drop for PrivatePulseAudio {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[track_caller]
fn assert_default_and_long_named(entries: &[DeviceEntry], prefix: &str) {
    assert_eq!(entries.len(), 2, "{entries:?}");
    assert_eq!(entries[0].choice, DeviceChoice::SystemDefault);
    assert!(matches!(entries[1].choice, DeviceChoice::Device(_)));
    assert!(entries[1].label.starts_with(prefix), "{entries:?}");
}

#[test]
fn long_device_name_speaker_and_microphone_are_in_the_menus() {
    let prefix = "x".repeat(WEBRTC_NAME_BUFFER - 2);
    let Some(server) = PrivatePulseAudio::start(&format!("{prefix}ü tail")) else {
        return;
    };
    // SAFETY: the only test in this binary, and WebRTC has not started its threads yet.
    unsafe { std::env::set_var("PULSE_SERVER", server.address()) };

    let lists = list_devices(&shared_factory());

    assert_default_and_long_named(&lists.output_entries(), &prefix);
    assert_default_and_long_named(&lists.input_entries(), &prefix);
    for (kind, device) in [
        ("speaker", &lists.outputs[0]),
        ("microphone", &lists.inputs[0]),
    ] {
        let name = &device.name;
        assert!(name.starts_with("default: "), "{kind}: {name:?}");
        assert!(name.len() < WEBRTC_NAME_BUFFER, "{kind}: {name:?}");
    }
}
