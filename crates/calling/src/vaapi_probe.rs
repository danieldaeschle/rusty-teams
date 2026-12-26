use std::fmt;
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, ExitStatus, Stdio};
use std::time::{Duration, Instant};

pub const PROBE_FLAG: &str = "--probe-vaapi-drm";
const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
const PROBE_POLL: Duration = Duration::from_millis(10);

#[derive(Debug)]
pub enum ProbeOutcome {
    Safe,
    InvalidPath,
    SpawnFailed(std::io::Error),
    WaitFailed(std::io::Error),
    ExitCode { code: i32, elapsed: Duration },
    Signal { signal: i32, elapsed: Duration },
    UnknownStatus { elapsed: Duration },
    Timeout(Duration),
}

impl ProbeOutcome {
    pub fn is_safe(&self) -> bool {
        matches!(self, Self::Safe)
    }
}

impl fmt::Display for ProbeOutcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Safe => f.write_str("safe"),
            Self::InvalidPath => f.write_str("invalid DRM render node path"),
            Self::SpawnFailed(error) => write!(f, "failed to spawn probe helper: {error}"),
            Self::WaitFailed(error) => write!(f, "failed while waiting for probe helper: {error}"),
            Self::ExitCode { code, elapsed } => {
                write!(
                    f,
                    "probe helper exited with code {code} after {} ms",
                    elapsed.as_millis()
                )
            }
            Self::Signal { signal, elapsed } => match signal_name(*signal) {
                Some(name) => write!(
                    f,
                    "probe helper terminated by signal {signal} ({name}) after {} ms",
                    elapsed.as_millis()
                ),
                None => write!(
                    f,
                    "probe helper terminated by signal {signal} after {} ms",
                    elapsed.as_millis()
                ),
            },
            Self::UnknownStatus { elapsed } => {
                write!(
                    f,
                    "probe helper ended with unknown status after {} ms",
                    elapsed.as_millis()
                )
            }
            Self::Timeout(timeout) => {
                write!(f, "probe helper timed out after {} ms", timeout.as_millis())
            }
        }
    }
}

fn signal_name(signal: i32) -> Option<&'static str> {
    match signal {
        libc::SIGILL => Some("SIGILL"),
        libc::SIGABRT => Some("SIGABRT"),
        libc::SIGBUS => Some("SIGBUS"),
        libc::SIGFPE => Some("SIGFPE"),
        libc::SIGKILL => Some("SIGKILL"),
        libc::SIGSEGV => Some("SIGSEGV"),
        libc::SIGTERM => Some("SIGTERM"),
        _ => None,
    }
}

fn classify_exit_status(status: ExitStatus, elapsed: Duration) -> ProbeOutcome {
    if status.success() {
        return ProbeOutcome::Safe;
    }
    if let Some(signal) = status.signal() {
        return ProbeOutcome::Signal { signal, elapsed };
    }
    if let Some(code) = status.code() {
        return ProbeOutcome::ExitCode { code, elapsed };
    }
    ProbeOutcome::UnknownStatus { elapsed }
}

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
    match std::env::current_exe() {
        Ok(exe) => probe_with_binary(&exe, path, PROBE_TIMEOUT),
        Err(error) => {
            log::warn!(
                "VA-API DRM safety probe marked {path} unsafe (could not resolve current executable: {error}); skipping hardware VA-API on this node"
            );
            false
        }
    }
}

pub fn probe_with_binary_outcome(
    binary: &Path,
    render_node: &str,
    timeout: Duration,
) -> ProbeOutcome {
    if !is_valid_render_node_path(render_node) {
        return ProbeOutcome::InvalidPath;
    }
    let mut child = match Command::new(binary)
        .arg(PROBE_FLAG)
        .arg(render_node)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => return ProbeOutcome::SpawnFailed(error),
    };
    let started = Instant::now();
    let deadline = started + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return classify_exit_status(status, started.elapsed()),
            Ok(None) => {
                let now = Instant::now();
                if now >= deadline {
                    if let Ok(Some(status)) = child.try_wait() {
                        return classify_exit_status(status, started.elapsed());
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                    return ProbeOutcome::Timeout(timeout);
                }
                std::thread::sleep(PROBE_POLL.min(deadline.saturating_duration_since(now)));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return ProbeOutcome::WaitFailed(error);
            }
        }
    }
}

pub fn probe_with_binary(binary: &Path, render_node: &str, timeout: Duration) -> bool {
    let outcome = probe_with_binary_outcome(binary, render_node, timeout);
    if !outcome.is_safe() {
        log::warn!(
            "VA-API DRM safety probe marked {render_node} unsafe ({outcome}); skipping hardware VA-API on this node"
        );
    }
    outcome.is_safe()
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
        assert!(matches!(
            probe_with_binary_outcome(&ok, "/dev/dri/renderD128", Duration::from_secs(2)),
            ProbeOutcome::Safe
        ));

        let invalid = probe_with_binary_outcome(&ok, "/etc/passwd", Duration::from_secs(1));
        assert!(matches!(invalid, ProbeOutcome::InvalidPath));
        assert!(invalid.to_string().contains("invalid DRM render node path"));

        let failed =
            probe_with_binary_outcome(&fail, "/dev/dri/renderD128", Duration::from_secs(2));
        assert!(matches!(failed, ProbeOutcome::ExitCode { code: 1, .. }));
        assert!(failed.to_string().contains("exited with code 1"));

        let crashed =
            probe_with_binary_outcome(&crash, "/dev/dri/renderD128", Duration::from_secs(2));
        assert!(matches!(
            crashed,
            ProbeOutcome::Signal {
                signal: libc::SIGSEGV,
                ..
            }
        ));
        assert!(crashed.to_string().contains("SIGSEGV"));

        let spawn_err = probe_with_binary_outcome(
            Path::new("/nonexistent/probe-binary"),
            "/dev/dri/renderD128",
            Duration::from_secs(1),
        );
        assert!(matches!(spawn_err, ProbeOutcome::SpawnFailed(_)));
        assert!(
            spawn_err
                .to_string()
                .contains("failed to spawn probe helper")
        );

        let timeout = Duration::from_millis(80);
        let started = Instant::now();
        let timed_out = probe_with_binary_outcome(&hang, "/dev/dri/renderD128", timeout);
        let elapsed = started.elapsed();
        assert!(matches!(timed_out, ProbeOutcome::Timeout(d) if d == timeout));
        assert!(timed_out.to_string().contains("timed out after 80 ms"));
        assert!(
            elapsed >= timeout && elapsed < Duration::from_secs(2),
            "expected bounded timeout kill, got {elapsed:?}"
        );
    }
}
