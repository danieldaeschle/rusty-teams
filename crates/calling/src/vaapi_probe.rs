use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

pub const PROBE_FLAG: &str = "--probe-vaapi-drm";
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const PROBE_POLL: Duration = Duration::from_millis(10);

pub fn is_valid_render_node_path(path: &str) -> bool {
    let Some(digits) = path.strip_prefix("/dev/dri/renderD") else {
        return false;
    };
    !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit())
}

/// Hidden child-process entry point: probes a single DRM render node via
/// `vaGetDisplayDRM` + `vaInitialize` + `vaTerminate` and exits `0` on success
/// or `1` on failure. If the VA-API driver segfaults (e.g. `libva-vdpau-driver`
/// calling `XDisplayString(NULL)`), only this child dies.
pub fn run_child(path: Option<&str>) -> ! {
    let ok = path
        .filter(|candidate| is_valid_render_node_path(candidate))
        .is_some_and(webrtc_sys::vaapi_probe::probe_drm_node_in_process);
    std::process::exit(if ok { 0 } else { 1 });
}

/// Registers an out-of-process VA-API probe hook in `webrtc-sys` so encoder and
/// decoder probes verify each DRM render node in a short-lived child process
/// before calling `vaInitialize()` in-process.
pub fn install_subprocess_probe() {
    webrtc_sys::vaapi_probe::set_drm_probe_hook(Some(probe_in_current_exe));
}

fn probe_in_current_exe(path: &str) -> bool {
    // Prefer `/proc/self/exe` directly: it remains executable on Linux even if
    // the on-disk binary was replaced or unlinked during an in-place upgrade.
    let proc_exe = Path::new("/proc/self/exe");
    if proc_exe.exists() {
        return probe_with_binary(proc_exe, path, PROBE_TIMEOUT);
    }
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    probe_with_binary(&exe, path, PROBE_TIMEOUT)
}

pub fn probe_with_binary(binary: &Path, render_node: &str, timeout: Duration) -> bool {
    if !is_valid_render_node_path(render_node) {
        return false;
    }
    let Ok(mut child) = Command::new(binary)
        .arg(PROBE_FLAG)
        .arg(render_node)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                std::thread::sleep(PROBE_POLL);
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_canonical_drm_render_node_paths() {
        assert!(is_valid_render_node_path("/dev/dri/renderD128"));
        assert!(is_valid_render_node_path("/dev/dri/renderD131"));
        assert!(!is_valid_render_node_path(""));
        assert!(!is_valid_render_node_path("/dev/dri/renderD"));
        assert!(!is_valid_render_node_path("/dev/dri/card0"));
        assert!(!is_valid_render_node_path("/dev/dri/renderD128/../passwd"));
        assert!(!is_valid_render_node_path("/etc/passwd"));
    }

    fn write_helper_script(dir: &Path, name: &str, body: &str) -> std::path::PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.join(name);
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        script
    }

    #[test]
    fn subprocess_probe_handles_success_failure_timeout_and_crash() {
        let dir = tempfile::tempdir().unwrap();
        let ok = write_helper_script(dir.path(), "ok.sh", "exit 0");
        let fail = write_helper_script(dir.path(), "fail.sh", "exit 1");
        let hang = write_helper_script(dir.path(), "hang.sh", "sleep 5");
        let crash = write_helper_script(dir.path(), "crash.sh", "kill -SEGV $$");

        assert!(probe_with_binary(
            &ok,
            "/dev/dri/renderD128",
            Duration::from_secs(2),
        ));
        assert!(!probe_with_binary(
            &fail,
            "/dev/dri/renderD128",
            Duration::from_secs(2),
        ));
        assert!(!probe_with_binary(
            &crash,
            "/dev/dri/renderD128",
            Duration::from_secs(2),
        ));
        assert!(!probe_with_binary(
            Path::new("/nonexistent/probe-binary"),
            "/dev/dri/renderD128",
            Duration::from_secs(1),
        ));

        let timeout = Duration::from_millis(80);
        let started = Instant::now();
        assert!(!probe_with_binary(&hang, "/dev/dri/renderD128", timeout));
        let elapsed = started.elapsed();
        assert!(
            elapsed >= timeout && elapsed < Duration::from_secs(2),
            "expected bounded timeout kill, got {elapsed:?}"
        );
    }
}
