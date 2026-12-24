mod chat_run;
pub use chat_run::{api_origin, ask_chat, cleartext_blocked_message, cleartext_endpoint, cleartext_models_endpoint};
pub mod demo;
pub mod errors;
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures;
pub mod kills;
pub mod lanes;
pub mod mcp_bridge;
pub mod message_context;
pub mod runs;
pub mod session_options;
pub mod settings_problems;
pub mod store;

use std::path::{Path, PathBuf};
use std::time::Duration;

use agents::{AgentAction, AgentProfile, AgentSettings, Environment};
use app_base::ui_locale::{tr, tr_with};
pub use app_ui_kit::{settings_controls, spinner};
use gpui_kit::*;

pub use runs::{
    AgentRun, AgentRuns, AgentRunsEvent, AgentRunsHandle, HeldRevision, RunState, StartOptions,
    StartRequest, needs_dialog,
};

use crate::app_state::{AppHandle, AppState};

pub fn install(app: Entity<AppState>, cx: &mut App) {
    let runs = cx.new(|cx| AgentRuns::new(app, cx));
    cx.set_global(AgentRunsHandle(runs));
}

const MCP_POLL_INTERVAL: Duration = Duration::from_millis(100);
const MCP_WAIT_LIMIT: Duration = Duration::from_secs(5);
const MCP_CONFIG_FOLDER: &str = "agent-mcp";

/// Where this process writes the MCP config files of its runs: a folder of its own, named by its
/// process id, in the account's folder. A `--demo` or `--database` instance shares that folder with
/// the instance that holds the account, so the id tells whose files they are.
pub fn mcp_config_directory() -> Option<PathBuf> {
    mcp_config_root().map(|root| root.join(std::process::id().to_string()))
}

fn mcp_config_root() -> Option<PathBuf> {
    ::store::account::process()
        .data_local_dir()
        .map(|folder| folder.join(MCP_CONFIG_FOLDER))
}

/// Removes the MCP config files that instances of the app which no longer run left behind. For
/// the start of the app only: the folder belongs to the account, also when the store is one a
/// test made up.
pub fn remove_stale_mcp_configs() {
    if let Some(root) = mcp_config_root() {
        remove_stale_mcp_configs_in(&root, std::process::id(), crate::process::is_running);
    }
}

/// Removes the folder of every process in `root` that no longer runs, and the one of `own`: an
/// earlier process had that id, as this one has started no run yet. The folder of an instance that
/// still runs stays, so a CLI it started can still read its config. So do files outside these
/// folders: a build from before them may still run and read them.
fn remove_stale_mcp_configs_in(root: &Path, own: u32, is_running: impl Fn(u32) -> bool) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let Some(owner) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse().ok())
        else {
            continue;
        };
        if owner == own || !is_running(owner) {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

pub fn runs_handle(cx: &App) -> Option<Entity<AgentRuns>> {
    cx.try_global::<AgentRunsHandle>()
        .map(|handle| handle.0.clone())
}

/// Chat profile for «Write with», or `None` when Microsoft Copilot is selected.
pub fn local_writer(cx: &App) -> Option<AgentProfile> {
    runs_handle(cx)?
        .read(cx)
        .settings()
        .write_with_profile()
        .cloned()
}

/// True when the chat header shows Agents instead of Copilot.
pub fn show_agents_instead_of_copilot(cx: &App) -> bool {
    runs_handle(cx).is_some_and(|runs| runs.read(cx).settings().show_agents_instead_of_copilot)
}

/// All configured agents, CLI and API, in the order Settings lists them.
pub fn chat_agents(cx: &App) -> Vec<AgentProfile> {
    runs_handle(cx)
        .map(|runs| runs.read(cx).settings().agents.clone())
        .unwrap_or_default()
}

/// The agent selected in the chat Agents panel, or the first configured agent.
pub fn chat_agent_profile(cx: &App) -> Option<AgentProfile> {
    runs_handle(cx)?
        .read(cx)
        .settings()
        .chat_agent_profile()
        .cloned()
}

/// The model override selected in the chat Agents panel for `agent_id`, if any.
pub fn chat_agent_model(agent_id: &str, cx: &App) -> Option<String> {
    runs_handle(cx)?
        .read(cx)
        .settings()
        .chat_agent_model(agent_id)
        .map(str::to_owned)
}

/// Persists the selected panel model override for `agent_id` (`None` restores default).
pub fn set_chat_agent_model(agent_id: String, model: Option<String>, cx: &mut App) {
    let Some(runs) = runs_handle(cx) else {
        return;
    };
    runs.update(cx, |runs, cx| {
        runs.update_settings(
            |settings| match model.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
                Some(model) => {
                    settings
                        .chat_agent_models
                        .insert(agent_id.clone(), model.to_owned());
                }
                None => {
                    settings.chat_agent_models.remove(&agent_id);
                }
            },
            cx,
        );
    });
}

/// Whether somebody can answer in the chat's Copilot pane and "Write with": the user's own
/// agent, or Copilot when the account has it.
pub fn writer_available(state: &AppState, cx: &App) -> bool {
    local_writer(cx).is_some() || state.copilot_available()
}

pub fn agents_enabled(cx: &App) -> bool {
    runs_handle(cx).is_some_and(|runs| !runs.read(cx).settings().actions.is_empty())
}

pub fn raise_notice(text: String, cx: &mut App) {
    let Some(handle) = cx.try_global::<AppHandle>() else {
        return;
    };
    handle
        .0
        .clone()
        .update(cx, |state, cx| state.raise_notice(text, None, cx));
}

pub fn start_run(
    action_id: &str,
    conversation_id: &str,
    message_id: &str,
    extra: &str,
    options: StartOptions,
    cx: &mut App,
) {
    let Some(runs) = runs_handle(cx) else {
        return;
    };
    let started = runs.update(cx, |runs, cx| {
        runs.start_with(action_id, conversation_id, message_id, extra, options, cx)
    });
    if let Err(error) = started {
        raise_notice(
            tr_with("agent_run.could_not_start", &[("error", error.as_str())]),
            cx,
        );
    }
}

pub fn start_run_when_mcp_ready(
    action_id: String,
    conversation_id: String,
    message_id: String,
    extra: String,
    options: StartOptions,
    cx: &mut App,
) {
    cx.spawn(async move |cx| {
        let mut waited = Duration::ZERO;
        while waited < MCP_WAIT_LIMIT && !cx.update(|cx| mcp_bridge::endpoint(cx).is_some()) {
            cx.background_executor().timer(MCP_POLL_INTERVAL).await;
            waited += MCP_POLL_INTERVAL;
        }
        cx.update(|cx| {
            if mcp_bridge::endpoint(cx).is_none() {
                raise_notice(tr("agent_run.mcp_unavailable"), cx);
            }
            start_run(
                &action_id,
                &conversation_id,
                &message_id,
                &extra,
                options,
                cx,
            );
        });
    })
    .detach();
}

pub fn retry_run(run_id: u64, cx: &mut App) {
    let Some(runs) = runs_handle(cx) else {
        return;
    };
    runs.update(cx, |runs, cx| runs.retry_when_stopped(run_id, cx));
}

pub fn delegate(request: StartRequest, cx: &mut App) {
    let Some(runs) = runs_handle(cx) else {
        return;
    };
    let action = runs
        .read(cx)
        .settings()
        .actions
        .iter()
        .find(|action| action.id == request.action_id)
        .cloned();
    let Some(action) = action else {
        return;
    };
    let allowed = mcp_bridge::chat_allowed(&request.conversation_id, cx);
    if needs_dialog(&action, allowed) {
        runs.update(cx, |_, cx| cx.emit(AgentRunsEvent::StartRequested(request)));
    } else {
        start_run(
            &request.action_id,
            &request.conversation_id,
            &request.message_id,
            "",
            StartOptions::default(),
            cx,
        );
    }
}

pub fn open_settings(cx: &mut App) {
    if let Some(runs) = runs_handle(cx) {
        runs.update(cx, |_, cx| cx.emit(AgentRunsEvent::OpenSettings));
    }
}

/// True when "Open session" can do something: the run is known and its agent still
/// exists with an open session command. Codex, Cursor, Antigravity, DeepSeek Harness
/// and Hermes have none.
pub fn can_open_session(session_id: &str, cx: &App) -> bool {
    !session_id.is_empty()
        && runs_handle(cx).is_some_and(|runs| {
            let runs = runs.read(cx);
            runs.by_session(session_id)
                .is_some_and(|run| runs.can_open(run))
        })
}

pub fn open_session(session_id: &str, cx: &mut App) {
    let found = runs_handle(cx).and_then(|runs| {
        let run = runs.read(cx).by_session(session_id).cloned()?;
        Some((runs, run))
    });
    match found {
        Some((runs, run)) => runs.update(cx, |runs, cx| runs.open_finished(&run, cx)),
        None => raise_notice(tr("agent_run.not_from_app"), cx),
    }
}

pub fn can_open_panel_session(agent_id: &str, session_id: Option<&str>, cx: &App) -> bool {
    // An id the launcher rejects (an ACP id such as `session_42`) is not offered: the panel would
    // stop its process first and then fail to open the terminal.
    session_id.is_some_and(agents::can_open_session_id)
        && runs_handle(cx).is_some_and(|runs| runs.read(cx).settings().can_open_session(agent_id))
}

/// Opens a terminal on the panel's session, in `environment`: the one the caller checked the
/// session to be in.
pub fn open_panel_session(
    agent_id: &str,
    session_id: &str,
    environment: &Environment,
    cx: &mut App,
) -> bool {
    let Some(settings) = runs_handle(cx).map(|runs| runs.read(cx).settings().clone()) else {
        return false;
    };
    spawn_open_session(
        agent_id,
        agents::ANSWER_WORKING_DIR,
        session_id,
        Some(environment),
        &settings,
        cx,
    )
}

/// `settings` are the ones `AgentRuns` holds, as `can_open_session` reads them, so the button
/// and the click agree. They are passed in: `AgentRuns` may be updating when this runs.
///
/// False when the terminal could not be started: the session is then nobody's, and what waits
/// for it (a wakeup, queued messages) is not given up for it.
fn open_run_session(
    run: &AgentRun,
    session_id: &str,
    settings: &AgentSettings,
    cx: &mut App,
) -> bool {
    // The open command would look for a session of a session folder in the default Claude folder.
    if run.session_folder_inbox().is_some() {
        raise_notice(tr("agent_run.not_from_app"), cx);
        return false;
    }
    spawn_open_session(
        &run.agent_id,
        &run.working_dir,
        session_id,
        None,
        settings,
        cx,
    )
}

fn spawn_open_session(
    agent_id: &str,
    working_dir: &str,
    session_id: &str,
    environment: Option<&Environment>,
    settings: &AgentSettings,
    cx: &mut App,
) -> bool {
    let Some(mut profile) = settings
        .agents
        .iter()
        .find(|profile| profile.id == agent_id)
        .cloned()
    else {
        raise_notice(tr("agent_run.agent_gone"), cx);
        return false;
    };
    if let Some(environment) = environment {
        profile.environment = environment.clone();
    }
    let action = AgentAction {
        working_dir: working_dir.to_owned(),
        ..AgentAction::default()
    };
    let spawned = agents::open_session_invocation(&profile, &action, session_id)
        .map_err(|error| errors::describe_invocation(&error))
        .and_then(|invocation| {
            let mut command = std::process::Command::new(&invocation.program);
            command
                .args(&invocation.args)
                .envs(invocation.env.iter().map(|(key, value)| (key, value)));
            #[cfg(target_os = "linux")]
            app_base::linux_gpu::keep_from(&mut command);
            #[cfg(target_os = "linux")]
            app_base::linux_fonts::keep_from(&mut command);
            command.spawn().map(drop).map_err(|error| error.to_string())
        });
    match spawned {
        Ok(()) => true,
        Err(error) => {
            raise_notice(
                tr_with("agent_run.could_not_open", &[("error", error.as_str())]),
                cx,
            );
            false
        }
    }
}

/// The two actions every new install starts with are stored under their English labels; while the
/// user has not renamed them they are shown in the UI language.
pub fn display_action_label(label: &str) -> String {
    match label {
        "Answer this" => tr("agent_run.action_answer"),
        "Build this" => tr("agent_run.action_build"),
        other => other.to_owned(),
    }
}

pub fn environment_label(environment: &Environment) -> String {
    match environment {
        Environment::Host => {
            if cfg!(windows) {
                "Windows".to_owned()
            } else {
                tr("agents.settings.host")
            }
        }
        Environment::Wsl { distro: None } => "WSL".to_owned(),
        Environment::Wsl {
            distro: Some(distro),
        } => tr_with("agent_run.wsl_distro", &[("distro", distro.as_str())]),
    }
}

#[cfg(test)]
mod tests {
    use super::remove_stale_mcp_configs_in;

    #[test]
    fn only_the_configs_of_instances_that_no_longer_run_are_removed() {
        let root = tempfile::tempdir().unwrap();
        for owner in ["100", "200", "300"] {
            std::fs::create_dir(root.path().join(owner)).unwrap();
            std::fs::write(root.path().join(owner).join("mcp-run.json"), "{}").unwrap();
        }
        std::fs::write(root.path().join("mcp-older-build.json"), "{}").unwrap();

        // 100 is another instance that still runs, 200 one that is gone, 300 this process.
        remove_stale_mcp_configs_in(root.path(), 300, |owner| owner == 100 || owner == 300);

        assert!(root.path().join("100").join("mcp-run.json").is_file());
        assert!(!root.path().join("200").exists());
        assert!(!root.path().join("300").exists());
        assert!(root.path().join("mcp-older-build.json").is_file());
    }
}
