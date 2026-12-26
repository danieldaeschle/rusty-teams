//! The VA-API DRM probe helper child process, run as the real binary.
#![cfg(target_os = "linux")]

use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

fn run_probe(args: &[&str], extra_env: &[(&str, &str)]) -> ExitStatus {
    let mut command = Command::new(env!("CARGO_BIN_EXE_teams"));
    command
        .arg("--probe-vaapi-drm")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (key, value) in extra_env {
        command.env(key, value);
    }
    let mut child = command.spawn().expect("probe child starts");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = child.try_wait().expect("try_wait") {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("probe child hung");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn rejects_missing_and_non_render_node_paths() {
    assert_eq!(run_probe(&[], &[]).code(), Some(1));
    assert_eq!(run_probe(&["/etc/passwd"], &[]).code(), Some(1));
    assert_eq!(
        run_probe(&["/dev/dri/renderD128/../card0"], &[]).code(),
        Some(1)
    );
}

#[test]
fn broken_or_disabled_libva_driver_exits_cleanly() {
    let status = run_probe(&["/dev/dri/renderD128"], &[("LIBVA_DRIVER_NAME", "none")]);
    assert_eq!(status.code(), Some(1));
}

#[test]
fn real_render_node_probe_completes_without_hanging() {
    if !Path::new("/dev/dri/renderD128").exists() {
        return;
    }
    let status = run_probe(&["/dev/dri/renderD128"], &[]);
    // On healthy hosts this returns 0; on driverless hosts it returns 1; on
    // broken drivers (e.g. libva-vdpau-driver) the child terminates by signal
    // (`None`) while keeping the parent alive. Any of those is valid here as
    // long as the helper finishes without hanging.
    assert!(
        matches!(status.code(), Some(0) | Some(1) | None),
        "{status:?}"
    );
}
