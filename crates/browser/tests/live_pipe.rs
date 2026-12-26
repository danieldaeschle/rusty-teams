//! A real Chromium on the debugging pipe, with a throwaway profile beside the app's own:
//! `cargo test -p browser --test live_pipe -- --ignored --nocapture`. It loads the Teams start
//! page signed out; no account is used.

use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use browser::{Browser, Config, Mode};
use session::App;

const LEFTOVER_PORT: u16 = 9445;

fn listening_pids(port: u16) -> String {
    let output = Command::new("ss")
        .args(["-ltnpH", &format!("sport = :{port}")])
        .output()
        .unwrap();
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// The main browser processes running `profile`, with their command lines. Chromium rewrites its
/// process title, so `cmdline` may be one space-joined string rather than NUL-separated arguments.
fn browsers_of(profile: &str) -> Vec<(u32, String)> {
    let wanted = format!("--user-data-dir={profile}");
    std::fs::read_dir("/proc")
        .unwrap()
        .flatten()
        .filter_map(|entry| {
            let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
            let raw = std::fs::read(entry.path().join("cmdline")).ok()?;
            let line = String::from_utf8_lossy(&raw).replace('\0', " ");
            let runs_profile = line.split(' ').any(|argument| argument == wanted);
            (runs_profile && !line.contains(" --type=")).then(|| (pid, line.trim().to_owned()))
        })
        .collect()
}

/// Removes the throwaway profile and kills any browser on it, also when an assertion panics.
struct Cleanup {
    profile: String,
    mode_file: std::path::PathBuf,
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        for (pid, _) in browsers_of(&self.profile) {
            let _ = Command::new("kill")
                .args(["-KILL", &pid.to_string()])
                .status();
        }
        std::thread::sleep(Duration::from_millis(500));
        let _ = std::fs::remove_dir_all(&self.profile);
        let _ = std::fs::remove_file(&self.mode_file);
    }
}

async fn until(what: &str, deadline: Duration, mut check: impl FnMut() -> bool) {
    let end = Instant::now() + deadline;
    while !check() {
        assert!(Instant::now() < end, "{what}");
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts a real Chromium with a throwaway profile and loads the Teams start page"]
async fn the_sign_in_browser_runs_on_its_pipe_with_no_port() {
    let profile_name = format!("rusty-teams-chrome-pipe-test-{}", std::process::id());
    let config = Config::detect().unwrap().with_profile_name(&profile_name);
    assert!(
        config.uses_pipe(),
        "run without TEAMS_DEBUG_PORT, with a Chromium browser"
    );
    let profile = config.profile.clone();
    let mode_file = config.mode_file.clone();
    let executable = config.executable().unwrap();
    let _cleanup = Cleanup {
        profile: profile.clone(),
        mode_file: mode_file.clone(),
    };

    // What the current release leaves behind: a browser on this profile with an open port.
    let mut leftover = Command::new(&executable)
        .args([
            "--headless=new",
            &format!("--remote-debugging-port={LEFTOVER_PORT}"),
            &format!("--user-data-dir={profile}"),
            "--no-first-run",
            "about:blank",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    until(
        "the leftover browser listens",
        Duration::from_secs(20),
        || !listening_pids(LEFTOVER_PORT).is_empty(),
    )
    .await;

    let browser = Browser::new(config);
    let outcome = async {
        browser.ensure_running().await.unwrap();

        until(
            "the leftover browser and its port are gone",
            Duration::from_secs(15),
            || {
                matches!(leftover.try_wait(), Ok(Some(_)))
                    && listening_pids(LEFTOVER_PORT).is_empty()
            },
        )
        .await;

        let running = browsers_of(&profile);
        assert_eq!(running.len(), 1, "{running:?}");
        let (pid, command_line) = &running[0];
        println!("browser {pid}: {command_line}");
        assert!(command_line.contains("--remote-debugging-pipe"));
        assert!(!command_line.contains("--remote-debugging-port"));
        let sockets = Command::new("ss").args(["-ltnpH"]).output().unwrap();
        let listeners = String::from_utf8_lossy(&sockets.stdout);
        assert!(
            !listeners.contains(&format!("pid={pid},")),
            "the pipe browser listens on TCP: {listeners}"
        );

        let status = browser.status().await.unwrap();
        assert!(status.running);
        assert_eq!(status.mode, Mode::Headless);
        assert!(!status.tabs.is_empty(), "{:?}", status.tabs);

        // The session reaches the page over the pipe, wherever the signed-out page went.
        let transport = browser::session_transport(&browser, "http://127.0.0.1:1");
        transport.check().await.unwrap();
        let diagnosis = transport.diagnose(&App::ALL).await.unwrap();
        println!("diagnosis: {diagnosis:?}");
        if let Some((control, _)) = transport.open(App::Teams, false).await.unwrap() {
            let answer = control.evaluate("6 * 7").await.unwrap();
            println!("evaluated in the Teams tab: {answer}");
        }

        browser.stop().await.unwrap();
        assert!(!browser.is_running().await);
        assert!(browser.pipe().is_none());
        until("the pipe browser is gone", Duration::from_secs(10), || {
            browsers_of(&profile).is_empty()
        })
        .await;
    }
    .await;

    let _ = browser.stop_or_kill().await;
    let _ = leftover.kill();
    let _ = leftover.wait();
    outcome
}
