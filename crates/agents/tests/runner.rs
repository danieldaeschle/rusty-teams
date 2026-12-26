#![cfg(unix)]

use std::time::{Duration, Instant};

use agents::{Invocation, OutputFormat, RunEvent, RunPlan, RunStatus, RunUpdate, probe, run};
use tokio::sync::{mpsc, oneshot};

fn plan(program: &str, args: &[&str], stdin: Option<&str>) -> RunPlan {
    RunPlan {
        run: Invocation {
            program: program.to_string(),
            args: args.iter().map(|arg| arg.to_string()).collect(),
            cwd: Some("/".into()),
            stdin: stdin.map(str::to_string),
            env: Vec::new(),
        },
        stop: None,
        launch_marker: None,
        cleanup: Vec::new(),
        acp: None,
    }
}

#[tokio::test]
async fn completes_with_claude_final_text() {
    let fixture = format!(
        "{}/tests/fixtures/claude-stream.jsonl",
        env!("CARGO_MANIFEST_DIR")
    );
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let (_keep_alive, stop) = oneshot::channel();
    let outcome = run(
        plan("sh", &["-c", &format!("cat '{fixture}'")], Some("prompt")),
        OutputFormat::ClaudeStreamJson,
        sender,
        stop,
    )
    .await;
    assert_eq!(
        outcome.status,
        RunStatus::Completed {
            final_text: "The first word in `/etc/hostname` is `HOST01`.".to_string()
        }
    );
    assert_eq!(outcome.exit_code, Some(0));
    let mut saw_step = false;
    while let Ok(update) = receiver.try_recv() {
        if update == RunUpdate::Event(RunEvent::Step("Reading hostname".to_string())) {
            saw_step = true;
        }
    }
    assert!(saw_step);
}

#[tokio::test]
async fn a_run_passes_its_credential_only_to_the_child_environment() {
    let token = "private-run-credential";
    let mut plan = plan(
        "sh",
        &[
            "-c",
            r#"IFS= read -r expected; [ "$RUSTY_TEAMS_MCP_TOKEN" = "$expected" ] || exit 9; printf '%s\n' '{"type":"result","subtype":"success","result":"credential accepted"}'"#,
        ],
        Some(&format!("{token}\n")),
    );
    plan.run
        .env
        .push(("RUSTY_TEAMS_MCP_TOKEN".into(), token.into()));
    assert!(!plan.run.args.iter().any(|arg| arg.contains(token)));
    let parent = std::env::var_os("RUSTY_TEAMS_MCP_TOKEN");
    let (sender, _receiver) = mpsc::unbounded_channel();
    let (_keep_alive, stop) = oneshot::channel();
    let outcome = run(plan, OutputFormat::ClaudeStreamJson, sender, stop).await;
    assert_eq!(
        outcome.status,
        RunStatus::Completed {
            final_text: "credential accepted".into()
        }
    );
    assert_eq!(std::env::var_os("RUSTY_TEAMS_MCP_TOKEN"), parent);
}

#[tokio::test]
async fn failing_command_reports_stderr() {
    let (sender, _receiver) = mpsc::unbounded_channel();
    let (_keep_alive, stop) = oneshot::channel();
    let outcome = run(
        plan("sh", &["-c", "echo boom >&2; exit 3"], None),
        OutputFormat::ClaudeStreamJson,
        sender,
        stop,
    )
    .await;
    assert_eq!(outcome.exit_code, Some(3));
    match outcome.status {
        RunStatus::Failed {
            message,
            stderr_tail,
        } => {
            assert_eq!(message, "boom");
            assert_eq!(stderr_tail, vec!["boom".to_string()]);
        }
        other => panic!("unexpected status {other:?}"),
    }
}

#[tokio::test]
async fn missing_program_fails_readably() {
    let (sender, _receiver) = mpsc::unbounded_channel();
    let (_keep_alive, stop) = oneshot::channel();
    let outcome = run(
        plan("definitely-not-a-real-program", &[], None),
        OutputFormat::Text,
        sender,
        stop,
    )
    .await;
    assert!(matches!(
        outcome.status,
        RunStatus::Failed { message, .. } if message.contains("cannot start definitely-not-a-real-program")
    ));
}

#[tokio::test]
async fn stop_kills_the_process() {
    let (sender, _receiver) = mpsc::unbounded_channel();
    let (stop_sender, stop) = oneshot::channel();
    let started = Instant::now();
    let handle = tokio::spawn(run(
        plan("sh", &["-c", "sleep 30"], None),
        OutputFormat::Text,
        sender,
        stop,
    ));
    tokio::time::sleep(Duration::from_millis(200)).await;
    stop_sender.send(()).unwrap();
    let outcome = handle.await.unwrap();
    assert_eq!(outcome.status, RunStatus::Stopped);
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn the_process_id_is_reported_before_its_start_is_looked_up() {
    // Telling the start runs a helper: an app that ends meanwhile must have saved the id already.
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let (stop_sender, stop) = oneshot::channel();
    let handle = tokio::spawn(run(
        plan("sh", &["-c", "sleep 30"], None),
        OutputFormat::Text,
        sender,
        stop,
    ));
    let Some(RunUpdate::Started {
        process_id,
        identity: None,
    }) = receiver.recv().await
    else {
        panic!("the first report must be the process id alone");
    };
    assert!(matches!(
        receiver.recv().await,
        Some(RunUpdate::Started { process_id: id, identity: Some(_) }) if id == process_id
    ));
    stop_sender.send(()).unwrap();
    assert_eq!(handle.await.unwrap().status, RunStatus::Stopped);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_agent_stopped_while_its_start_is_recorded_does_not_get_its_question() {
    let folder = tempfile::tempdir().unwrap();
    let got = folder.path().join("got");
    let script = format!("while IFS= read -r line; do : > '{}'; done", got.display());
    for _ in 0..5 {
        let (sender, mut receiver) = mpsc::unbounded_channel();
        let (stop_sender, stop) = oneshot::channel();
        // Sent before the run, so that it always waits when the start is recorded: the run looks
        // for it only then.
        stop_sender.send(()).unwrap();
        let outcome = run(
            plan("sh", &["-c", &script], Some("What is new?\n")),
            OutputFormat::ClaudeStreamJson,
            sender,
            stop,
        )
        .await;
        assert_eq!(outcome.status, RunStatus::Stopped);
        assert!(receiver.recv().await.is_some(), "it had started");
        assert!(!got.exists());
    }
}

#[tokio::test]
async fn stop_reaches_an_agent_that_closed_its_output_and_works_on() {
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let (stop_sender, stop) = oneshot::channel();
    let started = Instant::now();
    let script = "echo done; exec >&- 2>&-; sleep 30";
    let handle = tokio::spawn(run(
        plan("sh", &["-c", script], None),
        OutputFormat::Text,
        sender,
        stop,
    ));
    while !matches!(receiver.recv().await.unwrap(), RunUpdate::Event(_)) {}
    tokio::time::sleep(Duration::from_millis(500)).await;
    stop_sender.send(()).unwrap();
    assert_eq!(handle.await.unwrap().status, RunStatus::Stopped);
    assert!(started.elapsed() < Duration::from_secs(5));
}

#[tokio::test]
async fn stop_ends_what_an_agent_that_is_done_left_running() {
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let (stop_sender, stop) = oneshot::channel();
    // Its stderr stays open: the run waits a moment for what comes there.
    let script = r#"sleep 60 >/dev/null & echo "{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"$!\"}""#;
    let run = tokio::spawn(run(
        plan("sh", &["-c", script], None),
        OutputFormat::ClaudeStreamJson,
        sender,
        stop,
    ));
    let left = loop {
        if let RunUpdate::Event(RunEvent::Final(left)) = receiver.recv().await.unwrap() {
            break left;
        }
    };
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(runs(&left).await);
    stop_sender.send(()).unwrap();
    let outcome = run.await.unwrap();
    assert_eq!(outcome.status, RunStatus::Stopped);
    assert!(!outcome.stop_unconfirmed);
    assert!(!runs(&left).await);
}

#[tokio::test]
async fn a_finished_run_does_not_wait_for_what_it_left_running() {
    // The child keeps the error output open, or both, also behind an unfinished line.
    for script in [
        "sleep 30 >/dev/null & echo done",
        "sleep 30 & echo done",
        "sleep 30 & printf done",
    ] {
        let (sender, _receiver) = mpsc::unbounded_channel();
        let (_keep_alive, stop) = oneshot::channel();
        let started = Instant::now();
        let outcome = run(
            plan("sh", &["-c", script], None),
            OutputFormat::Text,
            sender,
            stop,
        )
        .await;
        let completed = RunStatus::Completed {
            final_text: "done".to_string(),
        };
        assert_eq!(outcome.status, completed, "{script}");
        assert!(started.elapsed() < Duration::from_secs(10), "{script}");
    }
}

/// True while `process_id` runs. Read from `ps`: an ended process that its new parent has not
/// collected yet still takes a signal.
async fn runs(process_id: &str) -> bool {
    let script = r#"set -- $(ps -o stat= -p "$1" 2>/dev/null); case "$1" in ''|Z*) exit 1 ;; esac"#;
    tokio::process::Command::new("sh")
        .args(["-c", script, "sh", process_id])
        .stdin(std::process::Stdio::null())
        .status()
        .await
        .is_ok_and(|status| status.success())
}

#[tokio::test]
async fn a_failed_run_ends_what_it_left_running() {
    // The worker keeps the output open after the command failed. It names itself on the error
    // output, which it does not hold.
    let script = "sleep 30 2>/dev/null & echo $! >&2; exit 3";
    let (sender, _receiver) = mpsc::unbounded_channel();
    let (_keep_alive, stop) = oneshot::channel();
    let outcome = run(
        plan("sh", &["-c", script], None),
        OutputFormat::Text,
        sender,
        stop,
    )
    .await;
    assert_eq!(outcome.exit_code, Some(3));
    assert!(!outcome.stop_unconfirmed);
    let RunStatus::Failed {
        message: worker, ..
    } = outcome.status
    else {
        panic!("{:?}", outcome.status);
    };
    assert!(
        !worker.is_empty() && worker.bytes().all(|byte| byte.is_ascii_digit()),
        "{worker}"
    );
    assert!(!runs(&worker).await, "the worker {worker} still runs");
}

#[tokio::test]
async fn an_agent_that_never_stops_talking_is_ended() {
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let drain = tokio::spawn(async move { while receiver.recv().await.is_some() {} });
    let (_keep_alive, stop) = oneshot::channel();
    // One line without an end, which no reader may collect forever.
    let endless = plan("sh", &["-c", "tr '\\0' x </dev/zero"], None);
    let outcome = run(endless, OutputFormat::Text, sender, stop).await;
    let RunStatus::Failed { message, .. } = outcome.status else {
        panic!("{:?}", outcome.status);
    };
    assert!(message.contains("larger than"), "{message}");
    drain.await.unwrap();
}

#[tokio::test]
async fn probe_returns_the_first_output_line() {
    let invocation = Invocation {
        program: "sh".to_string(),
        args: ["-c", "echo '2.1.290 (Claude Code)'; echo more"]
            .map(String::from)
            .to_vec(),
        cwd: None,
        stdin: None,
        env: Vec::new(),
    };
    assert_eq!(
        probe(&invocation).await,
        Ok("2.1.290 (Claude Code)".to_string())
    );
}

#[tokio::test]
async fn probe_reports_stderr_of_a_failing_command() {
    let invocation = Invocation {
        program: "sh".to_string(),
        args: ["-c", "echo 'not logged in' >&2; exit 2"]
            .map(String::from)
            .to_vec(),
        cwd: None,
        stdin: None,
        env: Vec::new(),
    };
    assert_eq!(probe(&invocation).await, Err("not logged in".to_string()));
    let missing = Invocation {
        program: "definitely-not-a-program".to_string(),
        args: Vec::new(),
        cwd: None,
        stdin: None,
        env: Vec::new(),
    };
    assert!(
        probe(&missing)
            .await
            .unwrap_err()
            .starts_with("cannot start")
    );
}

#[tokio::test]
async fn cleanup_files_are_removed_when_the_run_ends() {
    let directory = tempfile::tempdir().unwrap();
    let config = directory.path().join("mcp.json");
    std::fs::write(&config, "{}").unwrap();
    let mut finished_plan = plan("sh", &["-c", "exit 0"], None);
    finished_plan.cleanup = vec![config.clone()];
    let (sender, _receiver) = mpsc::unbounded_channel();
    let (_keep_alive, stop) = oneshot::channel();
    run(finished_plan, OutputFormat::ClaudeStreamJson, sender, stop).await;
    assert!(!config.exists());

    std::fs::write(&config, "{}").unwrap();
    let mut stopped_plan = plan("sleep", &["30"], None);
    stopped_plan.cleanup = vec![config.clone()];
    let (sender, _receiver) = mpsc::unbounded_channel();
    let (stop_sender, stop) = oneshot::channel();
    stop_sender.send(()).unwrap();
    run(stopped_plan, OutputFormat::ClaudeStreamJson, sender, stop).await;
    assert!(!config.exists());
}

#[tokio::test]
async fn a_hanging_stop_command_is_killed_after_the_limit() {
    let invocation = Invocation {
        program: "sleep".to_string(),
        args: vec!["30".to_string()],
        cwd: None,
        stdin: None,
        env: Vec::new(),
    };
    let started = std::time::Instant::now();
    agents::run_stop_invocation_within(&invocation, std::time::Duration::from_millis(200)).await;
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
}
