//! The teardown of agents in WSL, run against a stand-in for `wsl.exe`: it plays the agent of a
//! tagged launch, and answers the in-distro stop of that tag as the test asks it to.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex};
use std::time::Duration;

use tokio::sync::{mpsc, oneshot};

use crate::invocation::{Invocation, WSL_PROGRAM};
use crate::panel_session::{
    PanelInterruptHandle, PanelProcess, PanelSession, PanelSessionConfig, PanelSessionEvent,
    PanelTurnOutcome, ProbeOutcome, list_panel_models, probe_acp_agent,
};
use crate::profile::{AgentProfile, Environment, OutputFormat};
use crate::runner::{RunOutcome, RunStatus, RunUpdate, run};

const FAKE_WSL: &str = r#"
import json, os, sys, time

here = os.path.dirname(os.path.abspath(__file__))
args = sys.argv[3:]  # after `-d <distro>`

def log(name, text):
    with open(os.path.join(here, name), "a", encoding="utf-8") as fh:
        fh.write(text + "\n")

def flag(name):
    return os.path.exists(os.path.join(here, name))

if args[:3] == ["-e", "sh", "-c"]:
    log("stops.log", args[-1])
    sys.exit(1 if flag("stops-fail") else 0)
if args[:3] == ["-e", "sh", "-lc"] and not args[5].startswith("RUSTY_TEAMS_RUN="):
    print("rusty-teams-folder:/home/u")
    sys.exit(0)

tag, agent = args[5], args[7]
assert tag.startswith("RUSTY_TEAMS_RUN="), args
log("launches.log", tag.split("=", 1)[1])
if flag("agent-breaks"):
    sys.exit(1)
if agent == "claude" and "claude-lost" in args:
    # Claude Code cannot resume this session.
    sys.stderr.write("No conversation found with session ID: claude-lost\n")
    sys.exit(1)

if agent == "llm":
    log("asked.log", " ".join(args[8:]))
    if "NO_SESSION" in args[-1]:
        sys.stderr.write("No conversation found with session ID: saved-1\n")
        sys.exit(1)
    print("partial", flush=True)
    if "DIES_ON_STOP" in args[-1]:
        time.sleep(30)
    sys.exit(0)

def emit(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

def reply(result):
    emit({"jsonrpc": "2.0", "id": msg["id"], "result": result})

def text_delta(text):
    if agent == "codex":
        emit({"jsonrpc": "2.0", "method": "item/agentMessage/delta", "params": {"itemId": "i", "delta": text}})
    elif agent == "agy":
        emit({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": session, "update": {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": text}}}})
    else:
        emit({"type": "stream_event", "event": {"type": "content_block_delta", "delta": {"type": "text_delta", "text": text}}})

session = f"{agent}-fresh"
for line in sys.stdin:
    msg = json.loads(line)
    method = msg.get("method") or msg.get("type")
    params = msg.get("params") or {}
    if method == "initialize":
        if flag("hang-init"):
            log("init-reached", "")
            time.sleep(30)
        reply({"protocolVersion": 1, "agentCapabilities": {"loadSession": True}})
    elif method == "config/read":
        reply({"config": {"model": "configured"}})
    elif method == "model/list":
        reply({"data": [{"id": "m", "isDefault": True}]})
    elif method in ("thread/start", "session/new"):
        log("opened.log", "fresh")
        reply({"thread": {"id": session}, "sessionId": session})
    elif method in ("thread/resume", "session/load"):
        session = params.get("threadId") or params["sessionId"]
        log("opened.log", session)
        reply({"thread": {"id": session}, "sessionId": session})
    elif method in ("turn/start", "session/prompt"):
        prompt_id = msg["id"]
        asked = (params.get("input") or params.get("prompt"))[0]["text"]
        if agent == "codex":
            reply({"turn": {"id": "t"}})
        if "EDITS" in asked:
            emit({"jsonrpc": "2.0", "id": "edit", "method": "session/request_permission", "params": {"sessionId": session, "toolCall": {"toolCallId": "t", "kind": "edit", "locations": [{"path": args[6] + "/new.txt"}]}, "options": [{"optionId": "granted", "kind": "allow_once"}, {"optionId": "refused", "kind": "reject_once"}]}})
            text_delta(json.loads(sys.stdin.readline())["result"]["outcome"]["optionId"])
            reply({"stopReason": "end_turn"})
            continue
        text_delta("partial")
        if "DIES_ON_STOP" in asked:
            # The launcher goes away on Stop; whether its agent did is up to the in-distro stop.
            sys.stdin.readline()
            sys.exit(0)
        if agent == "codex":
            emit({"jsonrpc": "2.0", "method": "turn/completed", "params": {"turn": {"id": "t", "status": "completed"}}})
        else:
            reply({"stopReason": "end_turn"})
    elif method == "control_request":
        emit({"type": "control_response", "response": {"subtype": "success", "request_id": msg["request_id"], "response": {"models": []}}})
    elif method == "user":
        for again in ("", "", "-again"):
            emit({"type": "system", "subtype": "init", "session_id": "claude-reported" + again})
        emit({"type": "result", "subtype": "success", "is_error": False, "result": "ok", "session_id": "claude-reported"})
        # The launcher ends by itself, which says nothing about what it started.
        sys.exit(0)
"#;

/// The stand-in (Python, script) of each distro name a test made up.
static FAKE_DISTROS: LazyLock<Mutex<HashMap<String, (PathBuf, PathBuf)>>> =
    LazyLock::new(Mutex::default);

/// Sends a `wsl.exe` command for a test's own distro to its stand-in. Called by `command_for`.
pub(crate) fn redirected(invocation: &Invocation) -> Option<Invocation> {
    let [flag, distro, ..] = invocation.args.as_slice() else {
        return None;
    };
    if invocation.program != WSL_PROGRAM || flag != "-d" {
        return None;
    }
    let (python, script) = FAKE_DISTROS.lock().ok()?.get(distro)?.clone();
    let mut args = vec!["-u".to_owned(), script.to_string_lossy().into_owned()];
    args.extend(invocation.args.iter().cloned());
    Some(Invocation {
        program: python.to_string_lossy().into_owned(),
        args,
        cwd: None,
        stdin: invocation.stdin.clone(),
        env: invocation.env.clone(),
    })
}

struct FakeDistro {
    dir: tempfile::TempDir,
    name: String,
}

impl FakeDistro {
    fn new() -> Option<Self> {
        let python = ["python3", "python"].into_iter().find_map(|name| {
            let path = crate::catalog::resolve_program(name)?;
            std::process::Command::new(&path)
                .arg("--version")
                .output()
                .is_ok_and(|out| out.status.success())
                .then_some(path)
        });
        let Some(python) = python else {
            assert!(std::env::var_os("CI").is_none(), "CI needs Python");
            eprintln!("skipping: python3/python not available");
            return None;
        };
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake_wsl.py");
        std::fs::write(&script, FAKE_WSL).unwrap();
        let name = format!("fake-{}", uuid::Uuid::new_v4());
        FAKE_DISTROS
            .lock()
            .unwrap()
            .insert(name.clone(), (python, script));
        Some(Self { dir, name })
    }

    fn set(&self, flag: &str) {
        std::fs::write(self.dir.path().join(flag), "").unwrap();
    }

    fn clear(&self, flag: &str) {
        std::fs::remove_file(self.dir.path().join(flag)).unwrap();
    }

    fn lines(&self, log: &str) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join(log))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// Every launch was followed by the in-distro stop of its own tag.
    fn assert_every_launch_was_stopped(&self, launches: usize) {
        let launched = self.lines("launches.log");
        assert_eq!(launched.len(), launches);
        let stopped: HashSet<String> = self.lines("stops.log").into_iter().collect();
        assert_eq!(launched.into_iter().collect::<HashSet<_>>(), stopped);
    }

    fn profile(&self, agent: &str) -> AgentProfile {
        AgentProfile {
            id: agent.to_owned(),
            name: agent.to_owned(),
            command: match agent {
                "agy" => "agy acp".to_owned(),
                _ => agent.to_owned(),
            },
            environment: Environment::Wsl {
                distro: Some(self.name.clone()),
            },
            output: match agent {
                "agy" => OutputFormat::Acp,
                _ => OutputFormat::Text,
            },
            ..AgentProfile::default()
        }
    }

    fn session(&self, agent: &str, resume: Option<&str>) -> PanelSession {
        PanelSession::start(self.session_config(agent, resume))
    }

    fn session_config(&self, agent: &str, resume: Option<&str>) -> PanelSessionConfig {
        PanelSessionConfig {
            profile: self.profile(agent),
            working_dir: "/work".to_owned(),
            system_prompt: String::new(),
            resume_session_id: resume.map(str::to_owned),
            model_override: None,
            mcp: None,
            mcp_config_directory: None,
        }
    }

    async fn wait_for(&self, marker: &str) {
        wait_for_file(&self.dir.path().join(marker)).await;
    }
}

impl Drop for FakeDistro {
    fn drop(&mut self) {
        if let Ok(mut distros) = FAKE_DISTROS.lock() {
            distros.remove(&self.name);
        }
    }
}

async fn wait_for_file(path: &Path) {
    tokio::time::timeout(Duration::from_secs(20), async {
        while !path.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{} never appeared", path.display()));
}

/// Asks `prompt` and presses Stop once the answer streams. Returns the events too.
async fn ask(
    session: &mut PanelSession,
    prompt: &str,
    stop: Option<PanelInterruptHandle>,
) -> (PanelTurnOutcome, Vec<PanelSessionEvent>) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let collect = async {
        let mut events = Vec::new();
        while let Some(event) = rx.recv().await {
            if let (PanelSessionEvent::TextDelta(_), Some(handle)) = (&event, &stop) {
                handle.interrupt();
            }
            events.push(event);
        }
        events
    };
    tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(
            session.ask(prompt.to_owned(), prompt.to_owned(), tx),
            collect
        )
    })
    .await
    .expect("the turn settles")
}

async fn shut_down(handle: &PanelInterruptHandle) -> bool {
    handle.shutdown_and_wait(Duration::from_secs(30)).await
}

#[tokio::test]
async fn test_and_model_discovery_end_their_agent_inside_the_distro() {
    let Some(distro) = FakeDistro::new() else {
        return;
    };
    /// Whether it answered, and whether its stop is unconfirmed.
    fn settled<T>(outcome: ProbeOutcome<T>) -> (bool, bool) {
        (outcome.result.is_ok(), outcome.stop_unconfirmed)
    }
    let discover = || async {
        [
            settled(probe_acp_agent(&distro.profile("agy")).await),
            settled(list_panel_models(&distro.profile("agy")).await),
            settled(list_panel_models(&distro.profile("codex")).await),
            settled(list_panel_models(&distro.profile("claude")).await),
        ]
    };
    assert_eq!(discover().await, [(true, false); 4]);
    distro.assert_every_launch_was_stopped(4);
    // An agent that breaks the handshake may have left something running just the same.
    distro.set("agent-breaks");
    assert_eq!(discover().await, [(false, false); 4]);
    distro.assert_every_launch_was_stopped(8);
    // The answer stands when the stop inside the distro fails, and the caller learns that the
    // agent may still be running.
    distro.clear("agent-breaks");
    distro.set("stops-fail");
    assert_eq!(discover().await, [(true, true); 4]);
    distro.assert_every_launch_was_stopped(12);
}

#[tokio::test]
async fn an_agent_that_repeats_its_session_is_heard_once() {
    let Some(distro) = FakeDistro::new() else {
        return;
    };
    let (_, events) = ask(&mut distro.session("claude", None), "q", None).await;
    let reported: Vec<_> = events
        .into_iter()
        .filter(|event| matches!(event, PanelSessionEvent::SessionReady(_)))
        .collect();
    let once = PanelSessionEvent::SessionReady("claude-reported".to_owned());
    assert_eq!(reported, [once]);
}

#[tokio::test]
async fn an_answered_one_shot_question_leaves_nothing_in_the_distro() {
    let Some(distro) = FakeDistro::new() else {
        return;
    };
    let mut session = distro.session("llm", None);
    let running = session.interrupt_handle().processes();
    let (answered, _) = ask(&mut session, "q", None).await;
    assert!(
        matches!(answered, PanelTurnOutcome::Completed { .. }),
        "{answered:?}"
    );
    distro.assert_every_launch_was_stopped(1);
    assert!(running.borrow().is_empty());

    // What it left behind could not be stopped: it stays on the list.
    distro.set("stops-fail");
    let (answered, _) = ask(&mut session, "q", None).await;
    assert!(
        matches!(answered, PanelTurnOutcome::Completed { .. }),
        "{answered:?}"
    );
    assert!(!session.interrupt_handle().unconfirmed_sessions().is_empty());
    let left = running.borrow().clone();
    let [left] = left.as_slice() else {
        panic!("{left:?}");
    };
    // Also for the next start of the app, which reads it back.
    let saved: PanelProcess = serde_json::from_str(&serde_json::to_string(left).unwrap()).unwrap();
    let Some(crate::ProcessStop::Helper(stop)) = saved.stop() else {
        panic!("{saved:?}");
    };
    assert_eq!(stop.args.last(), distro.lines("launches.log").last());
}

#[tokio::test]
async fn a_session_is_reopened_after_a_stop_only_when_the_stop_is_confirmed() {
    for (agent, saved) in [("codex", "codex-saved"), ("agy", "agy-saved")] {
        let Some(distro) = FakeDistro::new() else {
            return;
        };
        let mut session = distro.session(agent, Some(saved));
        let handle = session.interrupt_handle();

        // Confirmed: the stopped turn reports its session, and the next question reopens it.
        let (stopped, events) = ask(&mut session, "DIES_ON_STOP", Some(handle.clone())).await;
        assert_eq!(stopped.session_id(), Some(saved), "{stopped:?}");
        assert!(!events.contains(&PanelSessionEvent::SessionReset));
        distro.assert_every_launch_was_stopped(1);

        // Not confirmed: by the time the turn is answered the session is forgotten, so even a
        // question that was already waiting starts a fresh one.
        distro.set("stops-fail");
        let (stopped, events) = ask(&mut session, "DIES_ON_STOP", Some(handle.clone())).await;
        assert!(
            matches!(stopped, PanelTurnOutcome::Interrupted { .. }),
            "{stopped:?}"
        );
        assert_eq!(stopped.session_id(), None);
        assert_eq!(session.session_id(), None);
        assert!(events.contains(&PanelSessionEvent::SessionReset));
        assert_eq!(handle.unconfirmed_sessions(), [saved]);
        distro.clear("stops-fail");
        let (next, _) = ask(&mut session, "next", None).await;
        let fresh = format!("{agent}-fresh");
        assert_eq!(next.session_id(), Some(fresh.as_str()), "{next:?}");
        // (ACP also opens a throwaway session first, to learn the default model.)
        let opened = distro.lines("opened.log");
        assert_eq!(opened.iter().filter(|id| *id == saved).count(), 2);
        assert_eq!(opened.last().map(String::as_str), Some("fresh"));
        assert!(!shut_down(&handle).await, "the old process may still run");
    }
}

#[tokio::test]
async fn stopping_a_startup_never_hands_back_a_session_that_may_still_be_held() {
    for (agent, saved) in [("codex", "codex-saved"), ("agy", "agy-saved")] {
        let Some(distro) = FakeDistro::new() else {
            return;
        };
        distro.set("hang-init");
        distro.set("stops-fail");
        let mut session = distro.session(agent, Some(saved));
        let handle = session.interrupt_handle();
        let stop = async {
            distro.wait_for("init-reached").await;
            handle.interrupt();
        };
        let ((stopped, events), ()) = tokio::join!(ask(&mut session, "q", None), stop);
        assert!(
            matches!(
                stopped,
                PanelTurnOutcome::Interrupted {
                    session_id: None,
                    ..
                }
            ),
            "{stopped:?}"
        );
        assert!(events.contains(&PanelSessionEvent::SessionReset));
        distro.clear("hang-init");
        let (next, _) = ask(&mut session, "next", None).await;
        assert!(
            matches!(next, PanelTurnOutcome::Completed { .. }),
            "{next:?}"
        );
        assert_eq!(distro.lines("opened.log"), ["fresh"]);
    }
}

#[tokio::test]
async fn a_stop_that_fails_before_there_is_a_session_is_still_not_confirmed() {
    for agent in ["codex", "agy"] {
        for stop_works in [true, false] {
            let Some(distro) = FakeDistro::new() else {
                return;
            };
            distro.set("hang-init");
            if !stop_works {
                distro.set("stops-fail");
            }
            let mut session = distro.session(agent, None);
            let handle = session.interrupt_handle();
            let stop = async {
                distro.wait_for("init-reached").await;
                shut_down(&handle).await
            };
            let ((stopped, _), confirmed) = tokio::join!(ask(&mut session, "q", None), stop);
            assert!(
                matches!(stopped, PanelTurnOutcome::Interrupted { .. }),
                "{stopped:?}"
            );
            assert_eq!(confirmed, stop_works, "{agent}");
            assert_eq!(handle.finished_cleanly(), stop_works, "{agent}");
            assert!(handle.unconfirmed_sessions().is_empty());
        }
    }
}

#[tokio::test]
async fn claude_is_stopped_by_its_launch_tag_even_when_the_launcher_exits_by_itself() {
    for stop_works in [true, false] {
        let Some(distro) = FakeDistro::new() else {
            return;
        };
        if !stop_works {
            distro.set("stops-fail");
        }
        let mut session = distro.session("claude", None);
        let handle = session.interrupt_handle();
        let (answered, _) = ask(&mut session, "q", None).await;
        assert_eq!(answered.session_id(), Some("claude-reported"));
        assert_eq!(shut_down(&handle).await, stop_works);
        distro.assert_every_launch_was_stopped(1);
        let unconfirmed = handle.unconfirmed_sessions();
        if stop_works {
            assert!(unconfirmed.is_empty(), "{unconfirmed:?}");
        } else {
            // Both the id it was launched with and the one it reported.
            assert_eq!(unconfirmed.len(), 2, "{unconfirmed:?}");
            assert!(unconfirmed.contains(&"claude-reported".to_owned()));
        }
    }
}

#[tokio::test]
async fn a_cli_that_names_no_session_is_stopped_by_its_launch_tag() {
    for stop_works in [true, false] {
        let Some(distro) = FakeDistro::new() else {
            return;
        };
        if !stop_works {
            distro.set("stops-fail");
        }
        let mut config = distro.session_config("llm", Some("saved-1"));
        config.profile.command = "llm --session-id {session_id} {prompt}".to_owned();
        let mut session = PanelSession::start(config);
        let handle = session.interrupt_handle();
        let stop = async {
            distro.wait_for("asked.log").await;
            handle.interrupt();
        };
        let ((stopped, events), ()) = tokio::join!(ask(&mut session, "DIES_ON_STOP", None), stop);
        assert!(
            matches!(stopped, PanelTurnOutcome::Interrupted { .. }),
            "{stopped:?}"
        );
        distro.assert_every_launch_was_stopped(1);
        // A session its old process may still write to is not handed back.
        assert_eq!(stopped.session_id(), stop_works.then_some("saved-1"));
        assert_eq!(
            events.contains(&PanelSessionEvent::SessionReset),
            !stop_works
        );
        let (next, _) = ask(&mut session, "next", None).await;
        assert!(
            matches!(next, PanelTurnOutcome::Completed { .. }),
            "{next:?}"
        );
        let asked = distro.lines("asked.log");
        assert_eq!(asked[0], "--resume saved-1 DIES_ON_STOP");
        assert_eq!(asked[1] == "--resume saved-1 next", stop_works, "{asked:?}");
        assert_eq!(shut_down(&handle).await, stop_works);
    }
}

#[tokio::test]
async fn a_resume_that_fails_is_asked_afresh_only_once_its_process_is_gone() {
    for stop_works in [true, false] {
        let Some(distro) = FakeDistro::new() else {
            return;
        };
        if !stop_works {
            distro.set("stops-fail");
        }
        let mut config = distro.session_config("llm", Some("saved-1"));
        config.profile.command = "llm --session-id {session_id} {prompt}".to_owned();
        let mut session = PanelSession::start(config);
        let (answer, _) = ask(&mut session, "NO_SESSION", None).await;
        assert!(
            matches!(answer, PanelTurnOutcome::Failed { .. }),
            "{answer:?}"
        );
        // A fresh session works in the same folder: not beside a process that may still run.
        let asked = distro.lines("asked.log");
        assert_eq!(asked.len(), if stop_works { 2 } else { 1 }, "{asked:?}");
        assert_eq!(asked[0], "--resume saved-1 NO_SESSION");
        assert_eq!(
            session.interrupt_handle().unconfirmed_sessions().is_empty(),
            stop_works
        );
    }
}

#[tokio::test]
async fn a_claude_resume_that_fails_is_asked_afresh_only_once_its_process_is_gone() {
    for stop_works in [true, false] {
        let Some(distro) = FakeDistro::new() else {
            return;
        };
        if !stop_works {
            distro.set("stops-fail");
        }
        let mut session = distro.session("claude", Some("claude-lost"));
        let (answer, events) = ask(&mut session, "q", None).await;
        // A fresh session works in the same folder: not beside a process that may still run.
        let launched = distro.lines("launches.log");
        assert_eq!(
            launched.len(),
            if stop_works { 2 } else { 1 },
            "{launched:?}"
        );
        if stop_works {
            assert_eq!(answer.session_id(), Some("claude-reported"), "{answer:?}");
            assert!(session.interrupt_handle().unconfirmed_sessions().is_empty());
        } else {
            assert!(
                matches!(
                    answer,
                    PanelTurnOutcome::Failed {
                        session_id: None,
                        ..
                    }
                ),
                "{answer:?}"
            );
            assert_eq!(
                session.interrupt_handle().unconfirmed_sessions(),
                ["claude-lost"]
            );
        }
        // Either way the lost session is not tried again.
        assert!(events.contains(&PanelSessionEvent::SessionReset));
    }
}

#[tokio::test]
async fn an_acp_build_in_a_distro_gets_no_files_by_their_path() {
    let Some(distro) = FakeDistro::new() else {
        return;
    };
    let mut action = crate::AgentAction::build_this("agy");
    // It exists in the distro and, as another folder, on this computer.
    action.working_dir = if cfg!(windows) { "/Windows" } else { "/tmp" }.to_owned();
    let plan = crate::build_invocation(
        &distro.profile("agy"),
        &action,
        "EDITS",
        "sid-1",
        None,
        None,
    )
    .unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    let (_keep_alive, stop) = oneshot::channel();
    let outcome = run(plan, OutputFormat::Acp, tx, stop).await;
    let refused = RunStatus::Completed {
        final_text: "refused".to_owned(),
    };
    assert_eq!(outcome.status, refused);
}

#[tokio::test]
async fn an_acp_action_reports_an_unconfirmed_stop_beside_its_result() {
    async fn act(distro: &FakeDistro, stop_at: Option<&str>) -> RunOutcome {
        let action = crate::AgentAction::answer_this("agy");
        let profile = distro.profile("agy");
        let prompt = if stop_at == Some("turn") {
            "DIES_ON_STOP"
        } else {
            "q"
        };
        let plan = crate::build_invocation(&profile, &action, prompt, "sid-1", None, None).unwrap();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (stop_tx, stop_rx) = oneshot::channel();
        let stopper = async {
            match stop_at {
                None => return Some(stop_tx),
                Some("startup") => distro.wait_for("init-reached").await,
                Some(_) => {
                    while !matches!(
                        rx.recv().await.expect("the turn streams"),
                        RunUpdate::Event(crate::RunEvent::Text(_))
                    ) {}
                }
            }
            let _ = stop_tx.send(());
            None
        };
        let running = run(plan, OutputFormat::Acp, tx, stop_rx);
        let outcome = tokio::time::timeout(Duration::from_secs(30), async {
            tokio::join!(running, stopper).0
        })
        .await
        .expect("the action ends");
        // For the next stop, which may come after a restart of the app.
        let mut left = false;
        while let Ok(update) = rx.try_recv() {
            left |= matches!(update, RunUpdate::StopFailed(_));
        }
        assert_eq!(left, outcome.stop_unconfirmed);
        outcome
    }

    for stop_works in [true, false] {
        let Some(distro) = FakeDistro::new() else {
            return;
        };
        if !stop_works {
            distro.set("stops-fail");
        }
        let finished = act(&distro, None).await;
        let completed = RunStatus::Completed {
            final_text: "partial".to_owned(),
        };
        assert_eq!(finished.status, completed);
        assert_eq!(finished.stop_unconfirmed, !stop_works);
        let stopped = act(&distro, Some("turn")).await;
        assert_eq!(stopped.status, RunStatus::Stopped);
        assert_eq!(stopped.stop_unconfirmed, !stop_works);
        distro.set("hang-init");
        let stopped = act(&distro, Some("startup")).await;
        assert_eq!(stopped.status, RunStatus::Stopped);
        assert_eq!(stopped.stop_unconfirmed, !stop_works);
        distro.clear("hang-init");
        distro.set("agent-breaks");
        let failed = act(&distro, None).await;
        assert!(matches!(failed.status, RunStatus::Failed { .. }));
        assert_eq!(failed.stop_unconfirmed, !stop_works);
    }
}
