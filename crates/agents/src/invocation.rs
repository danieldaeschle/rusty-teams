use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::action::AgentAction;
use crate::panel_session::policy::AcpPermissionPolicy;
use crate::profile::{AgentProfile, Environment, OutputFormat};
use crate::template::{UnknownPlaceholder, Values, placeholders_in, render, split_command};

pub(crate) const WSL_PROGRAM: &str = "wsl.exe";
/// Kills the headless agent processes of session `$1`. Exits 0 only when it could look for them
/// and every match has exited, judged by `/proc` alone, so a process it may not signal is not taken
/// as gone (a zombie counts as exited: it runs no more): a missing `pgrep` or `tr`, a
/// failed search, a match whose command line cannot be read while it still runs, or a process
/// still running two seconds after `kill -9` is a failure, so the caller never takes a stop as
/// confirmed when it was not.
const APP_STOP_SCRIPT: &str = r#"gone() { [ -e "/proc/$1" ] || return 0; st=; read -r st <"/proc/$1/stat" 2>/dev/null || { [ -e "/proc/$1" ] && return 1; return 0; }; case "$st" in *") Z "*|*") X "*) return 0;; esac; return 1; }; command -v pgrep >/dev/null 2>&1 || exit 3; command -v tr >/dev/null 2>&1 || exit 3; pids=$(pgrep -f -- "$1"); rc=$?; [ "$rc" -le 1 ] || exit "$rc"; fail=0; for p in $pids; do c=$(tr '\0' ' ' </proc/$p/cmdline 2>/dev/null) || { gone "$p" || fail=1; continue; }; case "$c" in *app-stop-marker*) continue;; esac; case "$c" in *" -p "*|*" --print "*) ;; *) continue;; esac; case "$c" in *--output-format*) ;; *) continue;; esac; case "$c" in *"--session-id $1 "*) ;; *"--resume $1 "*) case "$c" in *--fork-session*) continue;; esac;; *) continue;; esac; kill -9 "$p" 2>/dev/null; i=0; until gone "$p"; do [ "$i" -ge 20 ] && { fail=1; break; }; sleep 0.1; i=$((i+1)); done; done; exit "$fail""#;
/// Kills every process of one WSL agent launch: each one carries `RUSTY_TEAMS_RUN=$1` in its
/// environment from the start (see [`wsl_tracked_launch_args`]), so the agent, the shell that
/// started it and anything they spawned are found even after the Windows `wsl.exe` launcher is
/// gone. Each match is frozen (`SIGSTOP`, so it cannot fork away) and then killed. The scan is
/// repeated until one finds nothing, at least twice 0.3 s apart so a launch that was still
/// starting is caught too. Exits 0 only then: a missing `tr` or `grep`, an empty marker, a process
/// still running two seconds after `kill -9`, or a match left after five rounds is a failure, so
/// the caller never takes a stop as confirmed when it was not. The scan after the last round only
/// looks: what it finds is left running, never frozen and forgotten.
const WSL_TRACKED_STOP_SCRIPT: &str = r#"[ -n "$1" ] || exit 2; m="RUSTY_TEAMS_RUN=$1"; gone() { [ -e "/proc/$1" ] || return 0; st=; read -r st <"/proc/$1/stat" 2>/dev/null || { [ -e "/proc/$1" ] && return 1; return 0; }; case "$st" in *") Z "*|*") X "*) return 0;; esac; return 1; }; mine() { tr '\0' '\n' <"/proc/$1/environ" 2>/dev/null | grep -qxF -- "$m"; }; command -v tr >/dev/null 2>&1 || exit 3; command -v grep >/dev/null 2>&1 || exit 3; fail=0; r=0; while :; do ps=; for d in /proc/[0-9]*; do p=${d#/proc/}; [ "$p" = "$$" ] && continue; mine "$p" || continue; [ "$r" -ge 5 ] && exit 1; kill -STOP "$p" 2>/dev/null; ps="$ps $p"; done; [ -z "$ps" ] && [ "$r" -gt 0 ] && exit "$fail"; for p in $ps; do kill -9 "$p" 2>/dev/null; done; for p in $ps; do i=0; until gone "$p"; do [ "$i" -ge 20 ] && { fail=1; break; }; sleep 0.1; i=$((i+1)); done; done; r=$((r+1)); sleep 0.3; done"#;
/// The environment variable that tags every process of one WSL agent launch.
const WSL_RUN_MARKER: &str = "RUSTY_TEAMS_RUN";
const SESSION_FLAG: &str = "--session-id {session_id}";
const RESUME_FLAG: &str = "--resume {session_id}";
pub(crate) const WSL_SCRIPT: &str = r#"case "$1" in "~"|"~/"*) dir="$HOME${1#\~}";; *) dir="$1";; esac; case "$dir" in */.rusty-teams/answer|*/.rusty-teams/build|*/.rusty-teams/build/*) mkdir -p "$dir" || exit;; esac; cd "$dir" && shift && exec "$@""#;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Invocation {
    pub program: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub stdin: Option<String>,
    /// Overrides for this child only. Credentials must never go in `args`.
    pub env: Vec<(String, String)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpEndpoint {
    pub url: String,
    pub token: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AcpActionConfig {
    /// The Teams tools of this run. Left `None` here, never the endpoint a CLI agent gets: the
    /// app fills in one with a token of the run's own when it starts the run. The chat Agents
    /// panel passes its read-only endpoint separately, through `PanelSessionConfig`.
    pub mcp: Option<McpEndpoint>,
    pub policy: AcpPermissionPolicy,
    pub environment: Environment,
    pub working_dir: String,
    /// The adapter's own id of the session to load, which is not the app's.
    pub resume_session_id: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunPlan {
    pub run: Invocation,
    pub stop: Option<Invocation>,
    /// Per-launch WSL environment marker (`RUSTY_TEAMS_RUN`), distinct from `session_id` so
    /// stopping a continuation never sweeps processes left by an earlier successful run.
    pub launch_marker: Option<String>,
    pub cleanup: Vec<PathBuf>,
    pub acp: Option<AcpActionConfig>,
}

impl RunPlan {
    /// Where the run starts: for WSL the distro its launch names, which its stop names too. Save
    /// this with the run, not what the agent's settings say at another moment: the default distro
    /// may have changed in between.
    pub fn environment(&self) -> Environment {
        wsl_launch_of(&self.run).map_or(Environment::Host, |(environment, _)| environment)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InvocationError {
    #[error("the command is empty")]
    EmptyCommand,
    #[error(transparent)]
    UnknownPlaceholder(#[from] UnknownPlaceholder),
    #[error("cannot write the MCP config: {0}")]
    McpConfig(String),
    #[error("the agent command has no \"{SESSION_FLAG}\" to resume with")]
    CannotResume,
    #[error("the session id is not valid")]
    InvalidSessionId,
}

pub(crate) fn expand_home(path: &str) -> String {
    let remainder = match path.strip_prefix('~') {
        Some(remainder) if remainder.is_empty() || remainder.starts_with(['/', '\\']) => remainder,
        _ => return path.to_string(),
    };
    match std::env::var("HOME").or_else(|_| std::env::var("USERPROFILE")) {
        Ok(home) => format!("{home}{remainder}"),
        Err(_) => path.to_string(),
    }
}

fn mcp_config_json(endpoint: &McpEndpoint) -> String {
    serde_json::json!({
        "mcpServers": {
            "teams": {
                "type": "http",
                "url": endpoint.url,
                "headers": {"Authorization": format!("Bearer {}", endpoint.token)},
            }
        }
    })
    .to_string()
}

fn wsl_unc_rest(path: &str) -> Option<&str> {
    path.strip_prefix(r"\\wsl.localhost\")
        .or_else(|| path.strip_prefix(r"\\wsl$\"))
}

pub fn wsl_unc_distro(path: &str) -> Option<&str> {
    wsl_unc_rest(path).map(|rest| rest.split('\\').next().unwrap_or(rest))
}

pub fn linux_path(path: &str) -> String {
    match wsl_unc_rest(path) {
        Some(rest) => match rest.split_once('\\') {
            Some((_, relative)) => format!("/{}", relative.replace('\\', "/")),
            None => "/".to_owned(),
        },
        None => wsl_path(path),
    }
}

pub fn wsl_path(path: &str) -> String {
    let mut characters = path.chars();
    match (characters.next(), characters.next(), characters.next()) {
        (Some(drive), Some(':'), Some('/' | '\\')) if drive.is_ascii_alphabetic() => format!(
            "/mnt/{}/{}",
            drive.to_ascii_lowercase(),
            path[3..].replace('\\', "/")
        ),
        _ => path.to_string(),
    }
}

pub(crate) fn write_mcp_config(
    directory: &Path,
    session_id: &str,
    endpoint: &McpEndpoint,
) -> Result<PathBuf, InvocationError> {
    let to_error = |error: std::io::Error| InvocationError::McpConfig(error.to_string());
    std::fs::create_dir_all(directory).map_err(to_error)?;
    let path = directory.join(format!("mcp-{session_id}.json"));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&path).map_err(to_error)?;
    #[cfg(unix)]
    file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))
        .map_err(to_error)?;
    std::io::Write::write_all(&mut file, mcp_config_json(endpoint).as_bytes()).map_err(to_error)?;
    Ok(path)
}

pub(crate) fn mcp_config_argument(flag: &str, path: &Path, environment: &Environment) -> String {
    let text = path.to_string_lossy();
    let text = match environment {
        Environment::Wsl { .. } if cfg!(windows) => wsl_path(&text),
        _ => text.into_owned(),
    };
    if flag.ends_with("additional-mcp-config") {
        format!("@{text}")
    } else {
        text
    }
}

/// `wsl.exe` arguments that choose the distro, always by its name: the stop of an agent must not
/// look in another one because the default was changed since.
pub(crate) fn wsl_prefix(environment: &Environment) -> Vec<String> {
    match environment.resolved() {
        Environment::Wsl {
            distro: Some(distro),
        } => vec!["-d".to_string(), distro],
        _ => Vec::new(),
    }
}

/// `wsl.exe` arguments that start `WSL_SCRIPT` with every process of the launch tagged by
/// `marker`, from the first one on, so [`wsl_tracked_stop`] can end them all inside the distro.
/// The working directory, program and its arguments follow.
pub(crate) fn wsl_tracked_launch_args(environment: &Environment, marker: &str) -> Vec<String> {
    let mut args = wsl_prefix(environment);
    args.extend([
        "-e".to_owned(),
        "env".to_owned(),
        format!("{WSL_RUN_MARKER}={marker}"),
        "sh".to_owned(),
        "-lc".to_owned(),
        WSL_SCRIPT.to_owned(),
        "sh".to_owned(),
    ]);
    args
}

/// A fresh marker for one WSL launch whose processes are not tied to a session id.
pub(crate) fn new_wsl_marker() -> String {
    uuid::Uuid::new_v4().to_string()
}

pub(crate) fn tracked_stop_invocation(environment: &Environment, marker: &str) -> Invocation {
    let mut args = wsl_prefix(environment);
    args.extend(["-e", "sh", "-c", WSL_TRACKED_STOP_SCRIPT, "sh", marker].map(String::from));
    Invocation {
        program: WSL_PROGRAM.to_string(),
        args,
        cwd: None,
        stdin: None,
        env: Vec::new(),
    }
}

/// The stop that ends, inside the distro, every process a launch built by
/// [`wsl_tracked_launch_args`] started. Killing the Windows `wsl.exe` launcher alone can leave the
/// Linux agent running. `None` for an invocation that is not such a launch.
pub(crate) fn wsl_tracked_stop(invocation: &Invocation) -> Option<Invocation> {
    let (environment, marker) = wsl_launch_of(invocation)?;
    Some(tracked_stop_invocation(&environment, &marker))
}

/// The distro and the marker of a launch built by [`wsl_tracked_launch_args`].
pub(crate) fn wsl_launch_of(invocation: &Invocation) -> Option<(Environment, String)> {
    if invocation.program != WSL_PROGRAM {
        return None;
    }
    let marker = invocation.args.windows(2).find_map(|pair| match pair {
        [env, tag] if env == "env" => tag.strip_prefix(WSL_RUN_MARKER)?.strip_prefix('='),
        _ => None,
    })?;
    let environment = Environment::Wsl {
        distro: match invocation.args.as_slice() {
            [flag, distro, ..] if flag == "-d" => Some(distro.clone()),
            _ => None,
        },
    };
    Some((environment, marker.to_owned()))
}

pub(crate) fn working_directory(profile: &AgentProfile, directory: &str) -> String {
    match profile.environment {
        Environment::Host => expand_home(directory),
        Environment::Wsl { .. } => directory.to_owned(),
    }
}

/// The prompt starts with text from other people; a leading dash would make the CLI read it as an option.
fn never_an_option(prompt: &str) -> String {
    if prompt.starts_with('-') {
        format!(" {prompt}")
    } else {
        prompt.to_string()
    }
}

/// The options that take the prompt or the session as their value in the commands agents document.
const PROTOCOL_VALUE_OPTIONS: [&str; 8] = [
    "--prompt",
    "-p",
    "--message",
    "--msg",
    "-m",
    "--session-id",
    "--session",
    "--resume",
];

/// `tokens` without those `dropped` picks (what would put the prompt or the session into the
/// arguments of an ACP agent), and without the option such a token was the value of: left alone,
/// `--prompt` would take the next argument for its value, or keep the adapter from starting.
pub(crate) fn without_protocol_values(
    tokens: Vec<String>,
    dropped: impl Fn(&String) -> bool,
) -> Vec<String> {
    let mut kept: Vec<String> = Vec::new();
    extend_without_protocol_values(&mut kept, tokens, dropped);
    kept
}

/// Adds `tokens` to `kept` the same way. A dropped token at their start also takes the option
/// `kept` ends in: `--prompt` at the end of the command goes with `{prompt}` in the extra
/// arguments, as it would in one field.
fn extend_without_protocol_values(
    kept: &mut Vec<String>,
    tokens: Vec<String>,
    dropped: impl Fn(&String) -> bool,
) {
    for token in tokens {
        if !dropped(&token) {
            kept.push(token);
        } else if kept
            .last()
            .is_some_and(|option| PROTOCOL_VALUE_OPTIONS.contains(&option.as_str()))
        {
            kept.pop();
        }
    }
}

pub fn build_invocation(
    profile: &AgentProfile,
    action: &AgentAction,
    prompt: &str,
    session_id: &str,
    mcp: Option<&McpEndpoint>,
    mcp_config_directory: Option<&Path>,
) -> Result<RunPlan, InvocationError> {
    if !is_plain_session_id(session_id) {
        return Err(InvocationError::InvalidSessionId);
    }
    let working_dir = working_directory(profile, &action.working_dir);
    // The default distro is looked up once: the launch, its stop and what is saved of it must
    // name the same one, also when the user changes the default while this runs.
    let environment = profile.environment.resolved();
    let values = Values {
        session_id: session_id.to_string(),
        agent: profile.id.clone(),
        prompt: never_an_option(prompt),
        cwd: working_dir.clone(),
        ..Values::default()
    };
    let is_acp = profile.output == OutputFormat::Acp;
    if is_acp && !is_plain_session_id(session_id) {
        return Err(InvocationError::InvalidSessionId);
    }
    let names_prompt = |token: &String| placeholders_in(token).iter().any(|name| name == "prompt");
    // An ACP prompt goes over JSON-RPC only: a token that would render it (`{prompt}`, also
    // inside a token such as `--msg={prompt}`, in the command or in the action's extra
    // arguments) is dropped, so Teams content never lands in the process arguments.
    let command_tokens = action.command_tokens(profile);
    let extra_tokens = split_command(action.extra_args_for(profile));
    let raw_tokens: Vec<String> = if is_acp {
        let mut kept = without_protocol_values(command_tokens, |token| {
            token == "{session_id}" || names_prompt(token)
        });
        extend_without_protocol_values(&mut kept, extra_tokens, names_prompt);
        kept
    } else {
        command_tokens.into_iter().chain(extra_tokens).collect()
    };
    if raw_tokens.is_empty() {
        return Err(InvocationError::EmptyCommand);
    }
    let uses_prompt_placeholder = !is_acp && raw_tokens.iter().any(names_prompt);
    let mut tokens = raw_tokens
        .iter()
        .map(|token| render(token, &values))
        .collect::<Result<Vec<_>, _>>()?;
    let mut cleanup = Vec::new();
    let mut env = Vec::new();
    if !is_acp
        && let Some(endpoint) = mcp
        && let Some(directory) = mcp_config_directory
        && !profile.mcp_config_flag.is_empty()
    {
        tokens.push(profile.mcp_config_flag.clone());
        if profile.mcp_config_flag == "-c" {
            // Codex has no --mcp-config. Replace the installed entry without hiding other servers.
            let url = serde_json::to_string(&endpoint.url).expect("a string serializes");
            tokens.push(format!(
                "mcp_servers.teams={{url={url},bearer_token_env_var=\"RUSTY_TEAMS_MCP_TOKEN\"}}"
            ));
            env.push(("RUSTY_TEAMS_MCP_TOKEN".to_string(), endpoint.token.clone()));
        } else {
            let path = write_mcp_config(directory, session_id, endpoint)?;
            tokens.push(mcp_config_argument(
                &profile.mcp_config_flag,
                &path,
                &profile.environment,
            ));
            cleanup.push(path);
        }
    }
    let stdin = (!uses_prompt_placeholder).then(|| prompt.to_string());
    let acp = is_acp.then(|| AcpActionConfig {
        mcp: None,
        policy: if action.id == "build-this" {
            AcpPermissionPolicy::ActionBuild
        } else {
            AcpPermissionPolicy::ActionAnswer
        },
        environment: environment.clone(),
        working_dir: working_dir.clone(),
        resume_session_id: None,
    });

    match &environment {
        Environment::Host => {
            let mut tokens = tokens.into_iter();
            let program = tokens.next().ok_or(InvocationError::EmptyCommand)?;
            Ok(RunPlan {
                run: Invocation {
                    program,
                    args: tokens.collect(),
                    cwd: Some(PathBuf::from(working_dir)),
                    stdin,
                    env,
                },
                stop: None,
                launch_marker: None,
                cleanup,
                acp,
            })
        }
        Environment::Wsl { .. } => {
            // Tagged with a distinct per-launch marker: not every agent names the session on its
            // command line, and reusing `session_id` across continuations would let a later stop
            // sweep background processes left by an earlier successful run.
            let marker = new_wsl_marker();
            let mut args = wsl_tracked_launch_args(&environment, &marker);
            let stop = tracked_stop_invocation(&environment, &marker);
            args.push(working_dir);
            args.extend(tokens);
            if !env.is_empty() {
                let mut wslenv = std::env::var("WSLENV").unwrap_or_default();
                if !wslenv.is_empty() {
                    wslenv.push(':');
                }
                wslenv.push_str("RUSTY_TEAMS_MCP_TOKEN/u");
                env.push(("WSLENV".to_string(), wslenv));
            }
            Ok(RunPlan {
                run: Invocation {
                    program: WSL_PROGRAM.to_string(),
                    args,
                    cwd: None,
                    stdin,
                    env,
                },
                stop: Some(stop),
                launch_marker: Some(marker),
                cleanup,
                acp,
            })
        }
    }
}

/// The stop for a message action run launched as `session_id` in `environment` that may have
/// outlived the app: by the tag of its launch (see [`build_invocation`]), or, for a run saved
/// before launches were tagged, by the session its command line names. `None` on the host.
pub fn wsl_run_stop_invocation(
    environment: &Environment,
    tagged: bool,
    session_id: &str,
) -> Option<Invocation> {
    if !matches!(environment, Environment::Wsl { .. }) || !is_plain_session_id(session_id) {
        return None;
    }
    if tagged {
        return Some(tracked_stop_invocation(environment, session_id));
    }
    let mut args = wsl_prefix(environment);
    args.extend(["-e", "sh", "-c", APP_STOP_SCRIPT, "sh", session_id].map(String::from));
    Some(Invocation {
        program: WSL_PROGRAM.to_string(),
        args,
        cwd: None,
        stdin: None,
        env: Vec::new(),
    })
}

/// An id an ACP adapter assigned: it is only ever sent as a JSON string, so anything printable and
/// reasonably short is accepted.
fn is_protocol_session_id(session_id: &str) -> bool {
    !session_id.trim().is_empty()
        && session_id.len() <= 256
        && !session_id.chars().any(char::is_control)
}

fn is_plain_session_id(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || character == '-')
}

/// Prints when process `$1` started, in a form that only that process has: the boot and the clock
/// tick on Linux, the UTC time where there is no /proc (without the padding `ps` adds, which a
/// saved mark does not have). Nothing when it is gone.
pub(crate) const PROCESS_IDENTITY_FUNCTION: &str = r#"identity() { if [ -r /proc/self/stat ]; then s=$(cat "/proc/$1/stat" 2>/dev/null); [ -n "$s" ] || return 0; s=${s##*) }; set -- $s; echo "$(cat /proc/sys/kernel/random/boot_id)/${20}"; else set -- $(TZ=UTC0 LC_ALL=C ps -p "$1" -o lstart= 2>/dev/null); echo "$*"; fi; }"#;

/// Succeeds while process `$1` has the start `$2` and has not ended. An ended process stays a
/// zombie, with its start, until its parent reaps it.
const RUNNING_BY_IDENTITY: &str = r#"running() { [ "$(identity "$1")" = "$2" ] || return 1; if [ -r /proc/self/stat ]; then s=$(cat "/proc/$1/stat" 2>/dev/null); s=${s##*) }; else s=$(ps -p "$1" -o stat= 2>/dev/null); fi; set -- $s; case "$1" in ""|Z*|X*|x*) return 1;; esac; }"#;

/// Succeeds while the command line of process `$1` names `$2`. A zombie has none.
const RUNNING_BY_COMMAND_LINE: &str = r#"running() { if [ -r "/proc/$1/cmdline" ]; then c=$(tr '\0' ' ' <"/proc/$1/cmdline" 2>/dev/null); else c=$(ps -ww -p "$1" -o command= 2>/dev/null); fi; case "$c" in *"$2"*) ;; *) return 1;; esac; }"#;

/// Ends process `$1`, with the process group it leads, and waits up to five seconds for `running`
/// to say it has ended: `kill` returns once the signal is sent. Fails when it runs on. `-s KILL`,
/// not `-9`: dash, which is `sh` on Debian and Ubuntu, takes no `--` after `-9`, and only the
/// leader would be ended.
const PROCESS_KILL: &str = r#"kill -s KILL -- "-$1" 2>/dev/null || kill -s KILL "$1" 2>/dev/null || ! kill -0 "$1" 2>/dev/null || exit 1; n=0; while running "$1" "$2"; do [ "$n" -lt 50 ] || exit 1; n=$((n + 1)); sleep 0.1; done; true"#;

/// `left`: succeeds while a process of the group `$1` runs. What an agent starts is in the group
/// the agent leads (`command_for`), and no other process gets that id while the group has one.
///
/// What is left is read from `ps`, not from a signal to the group: a signal also reaches a
/// process that has ended and was not collected yet, which no kill removes, and it reaches none
/// that belongs to another user (one started with `sudo`), which would read as an empty group.
/// Only without a usable `ps` is the signal asked.
pub(crate) const GROUP_LEFT_FUNCTION: &str = r#"left() {
  list=$(ps -A -o pgid= -o stat= 2>/dev/null)
  if [ -z "$list" ]; then
    kill -s 0 -- "-$1" 2>/dev/null
    return
  fi
  while read -r group state; do
    [ "$group" = "$1" ] || continue
    case "$state" in
      Z*) ;;
      *) return 0 ;;
    esac
  done <<LIST
$list
LIST
  return 1
}"#;

/// After [`PROCESS_KILL`]: waits up to five seconds until nothing of the group `$1` runs, and
/// fails when something does then, as a process of another user that the kill did not reach.
const GROUP_ENDED: &str =
    r#"g=0; while left "$1"; do [ "$g" -lt 50 ] || exit 1; g=$((g + 1)); sleep 0.1; done"#;

/// How a process saved by an earlier launch is told from another one that got its id since.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProcessMark<'a> {
    /// What [`crate::RunUpdate::Started`] reported for it. Once no process has the id, nothing
    /// is ended: a process group of that id can then belong to another program, which got the
    /// id since and left the group behind too. The stop fails while that group runs, on Windows
    /// while a process runs that the saved one may have started (`WINDOWS_STOP_FUNCTIONS`).
    Identity(&'a str),
    /// Its command line names this session. Once it is gone, the stop fails while the group of
    /// that id runs (on Windows: a process whose parent had the id).
    SessionId(&'a str),
    /// Nothing: it is never killed, and the stop fails while a process has the id, or the group
    /// of that id runs (on Windows: a process whose parent had the id).
    Unknown,
}

/// What the Windows stops share, in PowerShell, on one line (a `#` would end it). `$id` is the
/// saved process. Windows keeps the id of a parent that is gone and gives ids to other processes
/// later, so a process is told by its id and its start together (`KeyOf`). A start of 0 is one
/// the system did not tell: that process is not ended, and is not taken for ended either.
///
/// - `ToMs`: a file time to the millisecond, the precision the times are compared at: CIM may
///   not give the whole file time.
/// - `AllProcesses`: one look at every process: its id, its parent's id and its start. A look
///   that hangs fails after 20 seconds: later than the first try of a stop is given, sooner
///   than the second.
/// - `BeforeBoot $start $all`: `$start` is more than a minute before Windows last started, so
///   nothing of that time runs. The clock may have been set since, forward or back: the time
///   Windows names follows it, the starts of processes do not, and the earlier of the two counts.
/// - `LeftBehind $since $exact`: for a saved process that is gone or that is another one now.
///   Nothing is ended, as the id may have been another program's since and started processes of
///   its own. The stop fails while a process runs whose parent had the id, that started at or
///   after `$since` and, when another process has the id now, before that one: what the saved
///   process started may still run. `$exact`: `$since` is the saved start itself. Then a process
///   with the id and that start is the saved one, whatever else could not be read of it, and a
///   start before the last start of Windows shows that nothing is left.
/// - `Hold $n`: keeps the process open, so that its id goes to no other one while the stop runs.
/// - `EndOne $n`: ends one process. True once it has ended.
/// - `EndTree $root`: ends `$root` and what it started: a process whose parent is in the tree,
///   that started at or after that parent and, when another process has the parent's id now,
///   before that one. It looks again until none of them runs, for five seconds at most. No
///   process is ended before those it was seen to have started: what cannot be ended keeps its
///   parents, and so the next stop finds it again and fails too. Not found is a process whose
///   parent was gone when the stop looked, and one that seems older than its parent because the
///   clock was set back between their starts.
const WINDOWS_STOP_FUNCTIONS: &str = "$ErrorActionPreference = 'Stop'; \
    function ToMs([long]$t) { $t - $t % 10000 }; \
    function Row($i, $parent, $start) { [pscustomobject]@{ Id = [long]$i; \
        Parent = [long]$parent; Start = [long]$start; Under = ''; Process = $null } }; \
    function AllProcesses { \
        @(Get-CimInstance Win32_Process -Property ProcessId,ParentProcessId,CreationDate \
            -OperationTimeoutSec 20 | ForEach-Object { $c = 0; \
            if ($_.CreationDate) { $c = ToMs ($_.CreationDate.ToFileTimeUtc()) }; \
            Row $_.ProcessId $_.ParentProcessId $c }) }; \
    function KeyOf($p) { '' + $p.Id + '/' + $p.Start }; \
    function BeforeBoot([long]$start, $all) { \
        $b = (Get-CimInstance Win32_OperatingSystem -Property LastBootUpTime \
            -OperationTimeoutSec 20).LastBootUpTime; \
        if (-not $b) { return $false }; $b = $b.ToFileTimeUtc(); \
        foreach ($p in $all) { if ($p.Start -gt 0 -and $p.Start -lt $b) { $b = $p.Start } }; \
        $start -lt $b - 600000000 }; \
    function LeftBehind([long]$since, [bool]$exact) { $all = @(AllProcesses); \
        $h = $all | Where-Object { $_.Id -eq $id } | Select-Object -First 1; \
        if ($h -and ($h.Start -eq 0 -or ($exact -and $h.Start -eq $since))) { exit 1 }; \
        $left = @($all | Where-Object { $_.Parent -eq $id -and ($_.Start -eq 0 -or \
            ($_.Start -ge $since -and (-not $h -or $_.Start -lt $h.Start))) }); \
        if ($left.Count -eq 0) { exit 0 }; \
        if ($exact -and (BeforeBoot $since $all)) { exit 0 }; \
        exit 1 }; \
    function Hold($n) { $x = Get-Process -Id $n.Id -ErrorAction SilentlyContinue; \
        try { if ($x.Handle -and (ToMs ($x.StartTime.ToFileTimeUtc())) -eq $n.Start) \
            { $n.Process = $x } } catch { } }; \
    function EndOne($n) { \
        if (-not $n.Process) { \
            Stop-Process -Id $n.Id -Force -ErrorAction SilentlyContinue; return $false }; \
        try { $n.Process.Kill() } catch { }; \
        try { $n.Process.WaitForExit(500) } catch { $false } }; \
    function EndTree($root) { $tree = [ordered]@{}; $tree[(KeyOf $root)] = $root; Hold $root; \
        $end = (Get-Date).AddSeconds(5); \
        while ($true) { $all = @(AllProcesses); $byId = @{}; $alive = @{}; $untold = 0; \
            foreach ($p in $all) { $byId[$p.Id] = $p; $alive[(KeyOf $p)] = $true }; \
            do { $grown = $false; \
                foreach ($p in $all) { $k = KeyOf $p; if ($tree.Contains($k)) { continue }; \
                    foreach ($n in @($tree.Values)) { if ($n.Id -ne $p.Parent) { continue }; \
                        if ($p.Start -eq 0) { $untold = 1 }; \
                        if ($p.Start -lt $n.Start) { continue }; \
                        $h = $byId[$n.Id]; \
                        if ($h -and -not $tree.Contains((KeyOf $h)) -and $p.Start -ge $h.Start) \
                            { continue }; \
                        $p.Under = KeyOf $n; Hold $p; $tree[$k] = $p; $grown = $true; break } } \
                } while ($grown); \
            $left = @(foreach ($n in @($tree.Values)) { \
                if ($alive.Contains((KeyOf $n))) { $n } }); \
            if ($left.Count -eq 0) { exit $untold }; \
            if ((Get-Date) -gt $end) { exit 1 }; \
            $busy = @{}; \
            for ($i = $left.Count - 1; $i -ge 0 -and (Get-Date) -le $end; $i--) { $n = $left[$i]; \
                if ($busy.Contains((KeyOf $n)) -or -not (EndOne $n)) \
                    { $busy[$n.Under] = $true } }; \
            Start-Sleep -Milliseconds 100 } }";

/// The Windows stop by the start saved for `$id`, `$mark`, which `Get-Process` gives exactly
/// ([`crate::runner::process_identity`]). It is asked before and after the look at all processes:
/// the process with the id in that look is then the saved one. When that look fails (no WMI),
/// what the process started cannot be found: it is ended alone, and the stop fails.
const WINDOWS_STOP_BY_START: &str = "function IsLeader { \
        $p = Get-Process -Id $id -ErrorAction SilentlyContinue; $t = 0; \
        if ($p) { try { $t = $p.StartTime.ToFileTimeUtc() } catch { } }; $t -eq $mark }; \
    if (-not (IsLeader)) { LeftBehind (ToMs $mark) $true }; \
    try { $all = @(AllProcesses) } catch { \
        if (IsLeader) { Stop-Process -Id $id -Force -ErrorAction SilentlyContinue }; exit 1 }; \
    $root = $all | Where-Object { $_.Id -eq $id } | Select-Object -First 1; \
    if (-not $root -or -not (IsLeader)) { $root = Row $id 0 (ToMs $mark) }; \
    EndTree $root";

/// The Windows stop by the session the command line of `$id` names, `$session`. Without a saved
/// start, a process whose parent had the id cannot be told from one of an earlier process with
/// that id, unless it started before `$since`. Nor can a process with the id whose command line
/// or start the system does not tell.
const WINDOWS_STOP_BY_COMMAND_LINE: &str = "\
    $v = Get-CimInstance Win32_Process -Filter ('ProcessId=' + $id) -OperationTimeoutSec 20; \
    $t = 0; if ($v.CreationDate) { $t = ToMs ($v.CreationDate.ToFileTimeUtc()) }; \
    if ($v -and ($t -eq 0 -or (-not $v.CommandLine -and $t -ge $since))) { exit 1 }; \
    if ([string]$v.CommandLine -notlike $session) { LeftBehind $since }; \
    EndTree (Row $id 0 $t)";

/// The Windows stop of `$id` when nothing tells it from another process.
const WINDOWS_STOP_UNKNOWN: &str =
    "if (Get-Process -Id $id -ErrorAction SilentlyContinue) { exit 1 }; LeftBehind $since";

/// The PowerShell script of the stop on Windows. `mark` goes into it, so it must have been
/// checked first: a file time of digits, or a plain session id. `since` is a file time the saved
/// process did not start before, 0 when none is known.
fn windows_stop_script(process_id: u32, mark: ProcessMark, since: u64) -> String {
    let check = match mark {
        ProcessMark::Identity(started) => format!("$mark = {started}; {WINDOWS_STOP_BY_START}"),
        ProcessMark::SessionId(session_id) => {
            format!("$since = {since}; $session = '*{session_id}*'; {WINDOWS_STOP_BY_COMMAND_LINE}")
        }
        ProcessMark::Unknown => format!("$since = {since}; {WINDOWS_STOP_UNKNOWN}"),
    };
    format!("$id = [long]{process_id}; {WINDOWS_STOP_FUNCTIONS}; {check}")
}

/// How much earlier than the time its run was saved with a process may seem to have started: the
/// clock may have been set back in between.
const CLOCK_MARGIN: Duration = Duration::from_secs(60);

/// `time` less [`CLOCK_MARGIN`] as a Windows file time: 100 ns steps since 1601.
fn file_time_before(time: SystemTime) -> u64 {
    const UNIX_EPOCH_SECONDS: u64 = 11_644_473_600;
    let since_epoch = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let since_1601 = Duration::from_secs(UNIX_EPOCH_SECONDS) + since_epoch;
    u64::try_from(since_1601.saturating_sub(CLOCK_MARGIN).as_nanos() / 100).unwrap_or_default()
}

/// The stop for a process on this computer. It succeeds when the process is gone, and when its id
/// belongs to another process by now, once what it started has ended too: on Unix the process
/// group it led (`GROUP_LEFT_FUNCTION`), on Windows the processes it started, found by the id of
/// their parent (`WINDOWS_STOP_FUNCTIONS`). A process gone alone does not show that what it
/// started ended. A process it kills must have ended before it succeeds. `None` for a session id
/// that is not plain.
pub fn kill_process_invocation(process_id: u32, mark: ProcessMark) -> Option<Invocation> {
    kill_process_started_since(process_id, mark, None)
}

/// [`kill_process_invocation`] for a process that did not start before `since`. On Windows, a
/// process that is older than that cannot be one it started, so it does not hold the stop: many
/// that run all the time have a parent that is long gone, whose id may be the saved one again.
pub fn kill_process_started_since(
    process_id: u32,
    mark: ProcessMark,
    since: Option<SystemTime>,
) -> Option<Invocation> {
    let mark = match mark {
        ProcessMark::SessionId(session_id) if !is_plain_session_id(session_id) => return None,
        ProcessMark::Identity(identity) if !is_process_identity(identity) => ProcessMark::Unknown,
        mark => mark,
    };
    if cfg!(windows) {
        return Some(Invocation {
            program: "powershell".to_string(),
            args: [
                "-NoProfile",
                "-Command",
                &windows_stop_script(process_id, mark, since.map_or(0, file_time_before)),
            ]
            .map(String::from)
            .to_vec(),
            cwd: None,
            stdin: None,
            env: Vec::new(),
        });
    }
    let (script, expected) = match mark {
        ProcessMark::Identity(identity) => (
            format!(
                r#"{PROCESS_IDENTITY_FUNCTION}; {RUNNING_BY_IDENTITY}; {GROUP_LEFT_FUNCTION}; i=$(identity "$1"); if [ -z "$i" ]; then ! kill -0 "$1" 2>/dev/null && ! left "$1"; exit; fi; [ "$i" = "$2" ] || exit 0; {PROCESS_KILL}; {GROUP_ENDED}"#
            ),
            identity,
        ),
        // Not this process: gone, ended (a zombie names nothing), or another one that has the id.
        // Only another one that still runs shows that the group is gone too.
        ProcessMark::SessionId(session_id) => (
            format!(
                r#"{RUNNING_BY_COMMAND_LINE}; {GROUP_LEFT_FUNCTION}; if ! running "$1" "$2"; then s=$(ps -p "$1" -o stat= 2>/dev/null); case "$s" in ""|*Z*) ! left "$1" ;; esac; exit; fi; {PROCESS_KILL}; {GROUP_ENDED}"#
            ),
            session_id,
        ),
        ProcessMark::Unknown => (
            format!(r#"{GROUP_LEFT_FUNCTION}; ! kill -0 "$1" 2>/dev/null && ! left "$1""#),
            "",
        ),
    };
    Some(Invocation {
        program: "sh".to_string(),
        args: ["-c", &script, "sh", &process_id.to_string(), expected]
            .map(String::from)
            .to_vec(),
        cwd: None,
        stdin: None,
        env: Vec::new(),
    })
}

/// Windows identities are rendered inside a script: only the digits of a file time pass.
fn is_process_identity(identity: &str) -> bool {
    !identity.is_empty() && (!cfg!(windows) || identity.bytes().all(|byte| byte.is_ascii_digit()))
}

pub fn supports_resume(profile: &AgentProfile) -> bool {
    profile.is_command()
        && (profile.command.contains(SESSION_FLAG) || profile.output == OutputFormat::Acp)
}

/// `session_id` is the app's id of the session, which a CLI agent shares. An ACP adapter chooses
/// its own: it is `native_session_id`, and only travels inside JSON-RPC.
pub fn resume_invocation(
    profile: &AgentProfile,
    action: &AgentAction,
    prompt: &str,
    session_id: &str,
    native_session_id: Option<&str>,
    mcp: Option<&McpEndpoint>,
    mcp_config_directory: Option<&Path>,
) -> Result<RunPlan, InvocationError> {
    if !supports_resume(profile) {
        return Err(InvocationError::CannotResume);
    }
    if profile.output == OutputFormat::Acp {
        let native = native_session_id.ok_or(InvocationError::CannotResume)?;
        if !is_protocol_session_id(native) {
            return Err(InvocationError::InvalidSessionId);
        }
        let mut plan = build_invocation(
            profile,
            action,
            prompt,
            session_id,
            mcp,
            mcp_config_directory,
        )?;
        if let Some(acp) = plan.acp.as_mut() {
            acp.resume_session_id = Some(native.to_owned());
        }
        return Ok(plan);
    }
    if !is_plain_session_id(session_id) {
        return Err(InvocationError::InvalidSessionId);
    }
    let resuming_profile = AgentProfile {
        command: profile.command.replace(SESSION_FLAG, RESUME_FLAG),
        ..profile.clone()
    };
    build_invocation(
        &resuming_profile,
        action,
        prompt,
        session_id,
        mcp,
        mcp_config_directory,
    )
}

/// A session id a terminal can be opened on: [`open_session_invocation`] accepts only plain ids,
/// since some commands render the id inside a shell argument. Check it before stopping anything.
pub fn can_open_session_id(session_id: &str) -> bool {
    is_plain_session_id(session_id)
}

pub fn open_session_invocation(
    profile: &AgentProfile,
    action: &AgentAction,
    session_id: &str,
) -> Result<Invocation, InvocationError> {
    // Checked for every profile, because whether the id reaches a shell depends on the command:
    // the WSL presets render it inside an `sh -lc` argument, the host ones pass it on its own.
    if !is_plain_session_id(session_id) {
        return Err(InvocationError::InvalidSessionId);
    }
    let values = Values {
        session_id: session_id.to_string(),
        agent: profile.id.clone(),
        cwd: working_directory(profile, &action.working_dir),
        ..Values::default()
    };
    let template = split_command(&profile.open_session_command);
    let mut tokens = template
        .iter()
        .map(|token| render(token, &values))
        .collect::<Result<Vec<_>, _>>()?;
    // The session is in the distro the agent's launch names, which may not be the default one.
    if let Some(at) = wsl_distro_position(&template, &profile.environment) {
        tokens.splice(at..at, wsl_prefix(&profile.environment));
    }
    let mut tokens = tokens.into_iter();
    let program = tokens.next().ok_or(InvocationError::EmptyCommand)?;
    let args: Vec<String> = tokens.collect();
    Ok(Invocation {
        program,
        args,
        cwd: None,
        stdin: None,
        env: Vec::new(),
    })
}

/// Windows Terminal's options that take a value, its own and those of `new-tab` and `split-pane`
/// (learn.microsoft.com/windows/terminal/command-line-arguments).
const WT_VALUE_OPTIONS: &[&str] = &[
    "-w",
    "--window",
    "--pos",
    "--size",
    "-s",
    "-p",
    "--profile",
    "-d",
    "--startingDirectory",
    "--title",
    "--tabColor",
    "--colorScheme",
];

/// Its options that take none, the subcommands that start a program, and `;`, which starts the
/// next subcommand.
const WT_WORDS: &[&str] = &[
    "-M",
    "--maximized",
    "-F",
    "--fullscreen",
    "-f",
    "--focus",
    "-H",
    "--horizontal",
    "-V",
    "--vertical",
    "-D",
    "--duplicate",
    "--suppressApplicationTitle",
    "--useApplicationTitle",
    "--appendCommandLine",
    "--inheritEnvironment",
    "--reloadEnvironment",
    "new-tab",
    "nt",
    "split-pane",
    "sp",
    ";",
];

/// conhost's options that take a value, and those that take none. It has no documented command
/// line: these are the ones its ConsoleArguments.cpp (github.com/microsoft/terminal) reads, and
/// the first other word starts the program.
const CONHOST_VALUE_OPTIONS: &[&str] = &[
    "--server",
    "--signal",
    "--width",
    "--height",
    "--feature",
    "--textMeasurement",
];
const CONHOST_WORDS: &[&str] = &[
    "--headless",
    "--inheritcursor",
    "--ambiguousIsWide",
    "-ForceV1",
    "-ForceNoHandoff",
    "-Embedding",
];

/// The options of `wezterm start` that take a value, and those that take none
/// (wezterm.org/cli/start.html).
const WEZTERM_START_VALUE_OPTIONS: &[&str] =
    &["--cwd", "--class", "--workspace", "--position", "--domain"];
const WEZTERM_START_WORDS: &[&str] = &[
    "--no-auto-connect",
    "--always-new-process",
    "--new-tab",
    "--attach",
];

/// Alacritty's options that take a value, and those that take none (its alacritty(1) man page).
const ALACRITTY_VALUE_OPTIONS: &[&str] = &[
    "--class",
    "--config-file",
    "--embed",
    "--socket",
    "-T",
    "--title",
    "--working-directory",
    "-o",
    "--option",
];
const ALACRITTY_WORDS: &[&str] = &[
    "--hold",
    "--daemon",
    "--print-events",
    "--ref-test",
    "-q",
    "-qq",
    "-v",
    "-vv",
    "-vvv",
];

/// The options of cmd's `start` that take a value; each of its others is one word that starts
/// with `/` (learn.microsoft.com/windows-server/administration/windows-commands/start).
const START_VALUE_OPTIONS: &[&str] = &["/d", "/node", "/affinity", "/machine"];

/// Options after which terminals and shells run the next word as the program (`--` ends the
/// options), compared in lower case.
const RUN_OPTIONS: &[&str] = &[
    "--",
    "-e",
    "--exec",
    "--command",
    "-c",
    "-command",
    "-run",
    "-cmd",
    "/c",
    "/k",
];

/// Where the `wsl.exe` a terminal command starts stands. The program is the first word; for a
/// launcher whose command line the app knows (Windows Terminal, conhost, cmd and its `start`,
/// WezTerm, Alacritty) it is the program that one starts in turn, found past its own options, so
/// a value such as `--title WSL` is never taken for it. Behind any other program it is the word
/// [`unknown_launcher_wsl`] finds. `None` when the command starts no `wsl.exe`, or when that
/// cannot be told, as after an option of a known launcher that the app does not know, which may
/// or may not take a value.
fn started_wsl(template: &[String]) -> Option<usize> {
    let mut at = 0;
    loop {
        at = match crate::panel_session::normalized_program(template.get(at)?).as_str() {
            "wsl" => return Some(at),
            "wt" => past_options(template, at + 1, WT_VALUE_OPTIONS, WT_WORDS)?,
            "conhost" => past_options(template, at + 1, CONHOST_VALUE_OPTIONS, CONHOST_WORDS)?,
            "cmd" => cmd_program(template, at + 1)?,
            "wezterm" | "wezterm-gui" => wezterm_program(template, at + 1)?,
            "alacritty" => alacritty_program(template, at + 1)?,
            _ => return unknown_launcher_wsl(template, at + 1),
        };
    }
}

/// Whether `token` is one of `value_options` written with its value (`--title=WSL`).
fn option_with_value(token: &str, value_options: &[&str]) -> bool {
    token
        .split_once('=')
        .is_some_and(|(name, _)| name.starts_with("--") && value_options.contains(&name))
}

/// The first word from `index` on that is none of a launcher's own options: one of
/// `value_options` takes the next word as its value, `words` take none. After `--` the next word
/// is the program. `None` when no program follows, or at an option the app does not know.
fn past_options(
    template: &[String],
    mut index: usize,
    value_options: &[&str],
    words: &[&str],
) -> Option<usize> {
    while let Some(token) = template.get(index) {
        if token == "--" {
            return (index + 1 < template.len()).then_some(index + 1);
        }
        index += if option_with_value(token, value_options) || words.contains(&token.as_str()) {
            1
        } else if value_options.contains(&token.as_str()) {
            // The next word is the value, even one that starts with a dash (`-w -1`).
            2
        } else if token.starts_with('-') {
            return None;
        } else {
            return Some(index);
        };
    }
    None
}

/// The program `cmd /c` or `cmd /k` runs, past cmd's other switches, each one word
/// (learn.microsoft.com/windows-server/administration/windows-commands/cmd), and for `start`
/// the program that one starts.
fn cmd_program(template: &[String], mut index: usize) -> Option<usize> {
    loop {
        let switch = template.get(index)?.to_ascii_lowercase();
        index += 1;
        if switch == "/c" || switch == "/k" {
            break;
        }
        if !switch.starts_with('/') {
            return None;
        }
    }
    if template.get(index)?.eq_ignore_ascii_case("start") {
        start_program(template, index + 1)
    } else {
        Some(index)
    }
}

/// The program cmd's `start` starts: the first word past its options and its title. The title is
/// the word that reaches start in quotes: the command is split without its quotes, and only a
/// word that is empty or has a space is quoted again when it is run. A one-word title such as
/// `"WSL"` thus looks like the program; when a `wsl.exe` follows it, past start's options, it was
/// the title and that one is the program.
fn start_program(template: &[String], index: usize) -> Option<usize> {
    let (program, titled) = past_start_options(template, index, false)?;
    let after = || {
        past_start_options(template, program + 1, true)
            .map(|(after, _)| after)
            .filter(|&after| crate::panel_session::normalized_program(&template[after]) == "wsl")
    };
    if titled {
        Some(program)
    } else {
        after().or(Some(program))
    }
}

/// The first word from `index` on that is none of `start`'s options, nor its title unless
/// `titled` says one came already, and whether one came.
fn past_start_options(
    template: &[String],
    mut index: usize,
    mut titled: bool,
) -> Option<(usize, bool)> {
    loop {
        let word = template.get(index)?;
        let switch = word.to_ascii_lowercase();
        index += if !titled && (word.is_empty() || word.contains([' ', '\t'])) {
            titled = true;
            1
        } else if START_VALUE_OPTIONS.contains(&switch.as_str()) {
            2
        } else if switch.starts_with('/') {
            1
        } else {
            return Some((index, titled));
        };
    }
}

/// The program `wezterm` (or `wezterm-gui`) runs: only its `start` subcommand, also written `-e`,
/// runs one, after the global options (wezterm.org/cli/general.html) and its own.
fn wezterm_program(template: &[String], mut index: usize) -> Option<usize> {
    loop {
        index += match template.get(index)?.as_str() {
            "start" | "-e" => break,
            "-n" | "--skip-config" => 1,
            "--config-file" | "--config" => 2,
            token if token.starts_with("--config-file=") || token.starts_with("--config=") => 1,
            _ => return None,
        };
    }
    past_options(
        template,
        index + 1,
        WEZTERM_START_VALUE_OPTIONS,
        WEZTERM_START_WORDS,
    )
}

/// The program Alacritty runs: the word after `-e` or `--command`, which ends its options. A plain
/// word before it is a further value of `-o`, which takes one or more. Without either it runs the
/// shell.
fn alacritty_program(template: &[String], mut index: usize) -> Option<usize> {
    loop {
        let token = template.get(index)?;
        if token == "-e" || token == "--command" {
            return (index + 1 < template.len()).then_some(index + 1);
        }
        index += if option_with_value(token, ALACRITTY_VALUE_OPTIONS)
            || ALACRITTY_WORDS.contains(&token.as_str())
            || !token.starts_with('-')
        {
            1
        } else if ALACRITTY_VALUE_OPTIONS.contains(&token.as_str()) {
            2
        } else {
            return None;
        };
    }
}

/// Behind a program whose command line the app does not know: the first word from `index` on that
/// is a `wsl.exe` and no option's value. Right after one of [`RUN_OPTIONS`] any `wsl` is the
/// program. Right after a word that starts with neither `-` nor `/`, only one that names the
/// executable, with its `.exe` or a path, counts: a plain `WSL` there may be a name or a title.
/// Right after any other option it may be that option's value (`--title wsl.exe`), so it never
/// counts.
fn unknown_launcher_wsl(template: &[String], index: usize) -> Option<usize> {
    (index.max(1)..template.len()).find(|&at| {
        let word = &template[at];
        if crate::panel_session::normalized_program(word) != "wsl" {
            return false;
        }
        let before = template[at - 1].to_ascii_lowercase();
        if RUN_OPTIONS.contains(&before.as_str()) {
            true
        } else {
            !before.starts_with(['-', '/'])
                && (word.to_ascii_lowercase().ends_with(".exe") || word.contains(['/', '\\']))
        }
    })
}

/// Where a terminal command gets the distro of a WSL agent: right after the `wsl.exe` it starts
/// (after a leading `~`, which stays first). `None` when the agent does not run in WSL,
/// [`started_wsl`] finds no `wsl.exe` the command starts, or the command chooses a distro itself,
/// which is then kept. Looked up in the command as written, so a folder that `{cwd}` renders is
/// never taken for the program.
fn wsl_distro_position(template: &[String], environment: &Environment) -> Option<usize> {
    if !matches!(environment, Environment::Wsl { .. }) {
        return None;
    }
    let wsl = started_wsl(template)?;
    let options = &template[wsl + 1..];
    // wsl.exe's own options end where the Linux command starts.
    let own = options
        .iter()
        .position(|token| matches!(token.as_str(), "-e" | "--exec" | "--"))
        .unwrap_or(options.len());
    if options[..own]
        .iter()
        .any(|token| token == "-d" || token.starts_with("--distribution"))
    {
        return None;
    }
    Some(wsl + 1 + usize::from(options.first().is_some_and(|token| token == "~")))
}

pub fn version_check_invocation(profile: &AgentProfile) -> Invocation {
    let program = split_command(&profile.command)
        .into_iter()
        .next()
        .unwrap_or_default();
    match &profile.environment {
        Environment::Host => Invocation {
            program,
            args: vec!["--version".to_string()],
            cwd: None,
            stdin: None,
            env: Vec::new(),
        },
        Environment::Wsl { .. } => {
            let mut args = wsl_prefix(&profile.environment);
            args.extend(
                ["-e", "sh", "-lc", WSL_SCRIPT, "sh", "~"]
                    .into_iter()
                    .map(String::from),
            );
            args.push(program);
            args.push("--version".to_string());
            Invocation {
                program: WSL_PROGRAM.to_string(),
                args,
                cwd: None,
                stdin: None,
                env: Vec::new(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wsl_invocation_has_exact_args() {
        let mut profile = AgentProfile::claude_wsl();
        profile.environment = Environment::Wsl {
            distro: Some("Ubuntu".to_string()),
        };
        let action = AgentAction::answer_this("claude");
        let plan = build_invocation(&profile, &action, "hi there", "sid-1", None, None).unwrap();
        let marker = plan.launch_marker.clone().expect("WSL launch marker");
        assert_ne!(marker, "sid-1");
        // The launch, its stop and what is saved of it name one distro.
        assert_eq!(plan.environment(), profile.environment);
        let stop = plan.stop.as_ref().expect("a WSL stop");
        assert_eq!(stop.args[..2], plan.run.args[..2]);
        profile.environment = Environment::Host;
        let host = build_invocation(&profile, &action, "hi there", "sid-1", None, None);
        assert_eq!(host.unwrap().environment(), Environment::Host);
        let run_tag = format!("RUSTY_TEAMS_RUN={marker}");
        let expected_args: Vec<String> = [
            "-d",
            "Ubuntu",
            "-e",
            "env",
            run_tag.as_str(),
            "sh",
            "-lc",
            WSL_SCRIPT,
            "sh",
            "~/.rusty-teams/answer",
            "claude",
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--session-id",
            "sid-1",
            "--allowedTools",
            "mcp__teams",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(plan.run.program, "wsl.exe");
        assert_eq!(plan.run.args, expected_args);
        assert_eq!(plan.run.cwd, None);
        assert_eq!(plan.run.stdin.as_deref(), Some("hi there"));
        let stop = plan.stop.unwrap();
        assert_eq!(stop.program, "wsl.exe");
        assert_eq!(
            stop.args,
            [
                "-d",
                "Ubuntu",
                "-e",
                "sh",
                "-c",
                WSL_TRACKED_STOP_SCRIPT,
                "sh",
                marker.as_str()
            ]
            .map(String::from)
        );
    }

    #[test]
    fn prompt_placeholder_goes_in_args_without_stdin() {
        let profile = AgentProfile::copilot_wsl();
        let action = AgentAction::answer_this("copilot");
        let plan = build_invocation(&profile, &action, "a b\nc", "sid-2", None, None).unwrap();
        assert_eq!(plan.run.stdin, None);
        assert_eq!(plan.run.args[..2], ["-e".to_string(), "env".to_string()]);
        let prompt_position = plan.run.args.iter().position(|arg| arg == "-p").unwrap() + 1;
        assert_eq!(plan.run.args[prompt_position], "a b\nc");
    }

    #[test]
    fn copilot_runs_without_claude_only_flags() {
        for action in [
            AgentAction::answer_this("copilot"),
            AgentAction::build_this("copilot"),
        ] {
            let plan = build_invocation(
                &AgentProfile::copilot_host(),
                &action,
                "p",
                "sid",
                None,
                None,
            )
            .unwrap();
            assert!(
                plan.run
                    .args
                    .iter()
                    .any(|arg| arg.starts_with("--allow-tool="))
            );
            for claude_only in ["--allowedTools", "--permission-mode"] {
                assert!(
                    !plan.run.args.iter().any(|arg| arg == claude_only),
                    "{claude_only}"
                );
            }
        }
    }

    #[test]
    fn a_prompt_from_a_sender_never_reads_as_an_option() {
        let profile = AgentProfile::copilot_wsl();
        let action = AgentAction::answer_this("copilot");
        let prompt = "--allow-all-tools do it";
        let plan = build_invocation(&profile, &action, prompt, "sid-3", None, None).unwrap();
        let prompt_position = plan.run.args.iter().position(|arg| arg == "-p").unwrap() + 1;
        assert_eq!(plan.run.args[prompt_position], " --allow-all-tools do it");
    }

    #[test]
    fn host_invocation_expands_home() {
        let mut action = AgentAction::build_this("claude-host");
        action.working_dir = "~/work".to_string();
        let plan = build_invocation(
            &AgentProfile::claude_host(),
            &action,
            "p",
            "sid-3",
            None,
            None,
        )
        .unwrap();
        let home = std::env::var("HOME")
            .or_else(|_| std::env::var("USERPROFILE"))
            .unwrap();
        assert_eq!(plan.run.program, "claude");
        assert_eq!(plan.run.cwd, Some(PathBuf::from(format!("{home}/work"))));
        assert_eq!(plan.run.stdin.as_deref(), Some("p"));
        assert!(
            plan.run
                .args
                .ends_with(&["--permission-mode".to_string(), "acceptEdits".to_string()])
        );
        assert_eq!(plan.stop, None);
    }

    fn endpoint() -> McpEndpoint {
        McpEndpoint {
            url: "http://127.0.0.1:9/mcp".to_string(),
            token: "tok".to_string(),
        }
    }

    #[test]
    fn mcp_endpoint_writes_a_config_file_and_passes_its_path() {
        let directory = tempfile::tempdir().unwrap();
        let action = AgentAction::answer_this("claude");
        let plan = build_invocation(
            &AgentProfile::claude_host(),
            &action,
            "p",
            "sid",
            Some(&endpoint()),
            Some(directory.path()),
        )
        .unwrap();
        let flag_position = plan
            .run
            .args
            .iter()
            .position(|arg| arg == "--mcp-config")
            .unwrap();
        let expected_path = directory.path().join("mcp-sid.json");
        assert_eq!(
            plan.run.args[flag_position + 1],
            expected_path.to_string_lossy()
        );
        assert_eq!(plan.cleanup, vec![expected_path.clone()]);
        assert!(!plan.run.args.iter().any(|arg| arg.contains("tok")));
        let json: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&expected_path).unwrap()).unwrap();
        let server = &json["mcpServers"]["teams"];
        assert_eq!(server["type"], "http");
        assert_eq!(server["url"], "http://127.0.0.1:9/mcp");
        assert_eq!(server["headers"]["Authorization"], "Bearer tok");
        #[cfg(unix)]
        assert_eq!(
            std::os::unix::fs::PermissionsExt::mode(
                &std::fs::metadata(&expected_path).unwrap().permissions()
            ) & 0o777,
            0o600
        );
    }

    #[test]
    fn codex_overrides_the_installed_server_url_and_credential_together() {
        let directory = tempfile::tempdir().unwrap();
        let endpoint = McpEndpoint {
            url: "http://127.0.0.1:9/mcp?x=\"quoted\"".to_string(),
            token: "tok\"\\\n".to_string(),
        };
        let plan = build_invocation(
            &AgentProfile::codex_host(),
            &AgentAction::default(),
            "p",
            "sid",
            Some(&endpoint),
            Some(directory.path()),
        )
        .unwrap();
        let flag = plan.run.args.iter().position(|arg| arg == "-c").unwrap();
        assert_eq!(
            plan.run.args[flag + 1],
            r#"mcp_servers.teams={url="http://127.0.0.1:9/mcp?x=\"quoted\"",bearer_token_env_var="RUSTY_TEAMS_MCP_TOKEN"}"#
        );
        assert!(
            !plan
                .run
                .args
                .iter()
                .any(|arg| arg.contains(&endpoint.token))
        );
        assert_eq!(
            plan.run.env,
            vec![("RUSTY_TEAMS_MCP_TOKEN".to_string(), endpoint.token)]
        );
        assert!(plan.cleanup.is_empty());
    }

    #[test]
    fn codex_credential_crosses_wsl_through_the_environment_not_the_command() {
        let directory = tempfile::tempdir().unwrap();
        let mut profile = AgentProfile::codex_host();
        profile.environment = Environment::Wsl { distro: None };
        let endpoint = McpEndpoint {
            token: "private-wsl-credential".into(),
            ..endpoint()
        };
        let plan = build_invocation(
            &profile,
            &AgentAction::default(),
            "p",
            "sid",
            Some(&endpoint),
            Some(directory.path()),
        )
        .unwrap();
        assert!(
            !plan
                .run
                .args
                .iter()
                .any(|arg| arg.contains(&endpoint.token))
        );
        assert!(
            plan.run
                .env
                .contains(&("RUSTY_TEAMS_MCP_TOKEN".into(), endpoint.token))
        );
        let (_, wslenv) = plan
            .run
            .env
            .iter()
            .find(|(key, _)| key == "WSLENV")
            .unwrap();
        assert!(
            wslenv
                .split(':')
                .any(|entry| entry == "RUSTY_TEAMS_MCP_TOKEN/u")
        );
        if let Ok(inherited) = std::env::var("WSLENV") {
            assert!(wslenv.starts_with(&inherited));
        }
    }

    #[test]
    fn mcp_flag_is_omitted_without_endpoint_or_directory() {
        let directory = tempfile::tempdir().unwrap();
        let action = AgentAction::answer_this("claude");
        let profile = AgentProfile::claude_host();
        let without_endpoint =
            build_invocation(&profile, &action, "p", "sid", None, Some(directory.path())).unwrap();
        assert!(
            !without_endpoint
                .run
                .args
                .iter()
                .any(|arg| arg == "--mcp-config")
        );
        let without_directory =
            build_invocation(&profile, &action, "p", "sid", Some(&endpoint()), None).unwrap();
        assert!(
            !without_directory
                .run
                .args
                .iter()
                .any(|arg| arg == "--mcp-config")
        );
        assert!(without_directory.cleanup.is_empty());
    }

    #[test]
    fn copilot_takes_the_config_path_with_an_at_prefix() {
        let directory = tempfile::tempdir().unwrap();
        let action = AgentAction::answer_this("copilot");
        let plan = build_invocation(
            &AgentProfile::copilot_wsl(),
            &action,
            "p",
            "sid",
            Some(&endpoint()),
            Some(directory.path()),
        )
        .unwrap();
        let flag_position = plan
            .run
            .args
            .iter()
            .position(|arg| arg == "--additional-mcp-config")
            .unwrap();
        // copilot runs under WSL on Windows hosts and gets the /mnt/... form there;
        // wsl_path leaves other platforms' paths alone.
        assert_eq!(
            plan.run.args[flag_position + 1],
            format!(
                "@{}",
                wsl_path(&directory.path().join("mcp-sid.json").to_string_lossy())
            )
        );
    }

    #[test]
    fn windows_paths_translate_to_the_wsl_mount() {
        assert_eq!(
            wsl_path(r"C:\Users\x\AppData\mcp-1.json"),
            "/mnt/c/Users/x/AppData/mcp-1.json"
        );
        assert_eq!(wsl_path("D:/data/mcp.json"), "/mnt/d/data/mcp.json");
        assert_eq!(wsl_path("/tmp/mcp.json"), "/tmp/mcp.json");
        assert_eq!(wsl_path("relative/mcp.json"), "relative/mcp.json");
    }

    #[test]
    fn agent_placeholder_renders_profile_id() {
        let mut profile = AgentProfile::claude_host();
        profile.command = "tool --agent {agent}".to_string();
        let mut action = AgentAction::build_this("x");
        action.extra_args = String::new();
        let plan = build_invocation(&profile, &action, "p", "s", None, None).unwrap();
        assert_eq!(plan.run.args, ["--agent", "claude-host"].map(String::from));
    }

    #[test]
    fn empty_command_is_an_error() {
        let mut profile = AgentProfile::claude_host();
        profile.command = String::new();
        let mut action = AgentAction::build_this("x");
        action.extra_args = String::new();
        assert_eq!(
            build_invocation(&profile, &action, "p", "s", None, None),
            Err(InvocationError::EmptyCommand)
        );
    }

    #[test]
    fn open_session_renders_cwd_and_session() {
        let mut action = AgentAction::build_this("claude");
        action.working_dir = action.working_dir_for_session("sid-4");
        let invocation =
            open_session_invocation(&AgentProfile::claude_wsl(), &action, "sid-4").unwrap();
        assert_eq!(invocation.program, "wt.exe");
        assert_eq!(
            invocation.args,
            [
                "wsl.exe",
                "--cd",
                "~/.rusty-teams/build/sid-4",
                "-e",
                "sh",
                "-lc",
                "exec claude --resume sid-4"
            ]
            .map(String::from)
        );
    }

    #[test]
    fn open_session_opens_the_distro_the_agent_is_launched_in() {
        let mut action = AgentAction::build_this("claude");
        action.working_dir = action.working_dir_for_session("sid-4");
        let mut profile = AgentProfile::claude_wsl();
        profile.environment = Environment::Wsl {
            distro: Some("Debian".to_string()),
        };
        // The launch names the distro, and the preset does not: without it the terminal would
        // open the default one, which has no such session.
        let launch = build_invocation(&profile, &action, "", "sid-4", None, None).unwrap();
        assert_eq!(launch.run.args[..2], ["-d", "Debian"].map(String::from));
        let invocation = open_session_invocation(&profile, &action, "sid-4").unwrap();
        assert_eq!(invocation.program, "wt.exe");
        assert_eq!(
            invocation.args,
            [
                "wsl.exe",
                "-d",
                "Debian",
                "--cd",
                "~/.rusty-teams/build/sid-4",
                "-e",
                "sh",
                "-lc",
                "exec claude --resume sid-4"
            ]
            .map(String::from)
        );
        let args = |command: &str, environment: Environment, working_dir: &str| {
            let profile = AgentProfile {
                open_session_command: command.to_owned(),
                environment,
                ..profile.clone()
            };
            let action = AgentAction {
                working_dir: working_dir.to_owned(),
                ..action.clone()
            };
            open_session_invocation(&profile, &action, "sid-4")
                .unwrap()
                .args
        };
        let debian = || profile.environment.clone();
        // A command that chooses a distro itself keeps its choice.
        assert_eq!(
            args(
                "wt.exe wsl.exe -d Ubuntu -e claude --resume {session_id}",
                debian(),
                "~"
            ),
            [
                "wsl.exe", "-d", "Ubuntu", "-e", "claude", "--resume", "sid-4"
            ]
            .map(String::from)
        );
        assert_eq!(
            args("wsl.exe --distribution Ubuntu -e claude", debian(), "~"),
            ["--distribution", "Ubuntu", "-e", "claude"].map(String::from)
        );
        // `~` stays first, and a `-d` of the Linux command is not wsl.exe's.
        assert_eq!(
            args(
                r"C:\Windows\System32\wsl.exe ~ -e claude -d x",
                debian(),
                "~"
            ),
            ["~", "-d", "Debian", "-e", "claude", "-d", "x"].map(String::from)
        );
        // A folder named like the program is not taken for it.
        assert_eq!(
            args(
                "wt.exe -d {cwd} wsl.exe -e claude",
                debian(),
                "/home/me/wsl"
            ),
            [
                "-d",
                "/home/me/wsl",
                "wsl.exe",
                "-d",
                "Debian",
                "-e",
                "claude"
            ]
            .map(String::from)
        );
        // Nothing is added to a command that starts no wsl.exe, nor for an agent on the host.
        assert_eq!(
            args("kitty claude --resume {session_id}", debian(), "~"),
            ["claude", "--resume", "sid-4"].map(String::from)
        );
        assert_eq!(
            args("wt.exe wsl.exe -e claude", Environment::Host, "/work"),
            ["wsl.exe", "-e", "claude"].map(String::from)
        );
    }

    #[test]
    fn open_session_gives_the_distro_only_to_the_wsl_exe_the_terminal_starts() {
        let mut profile = AgentProfile::claude_wsl();
        profile.environment = Environment::Wsl {
            distro: Some("Debian".to_string()),
        };
        let action = AgentAction::build_this("claude");
        let args = |command: &str| {
            let profile = AgentProfile {
                open_session_command: command.to_owned(),
                ..profile.clone()
            };
            open_session_invocation(&profile, &action, "sid-4")
                .unwrap()
                .args
        };
        // A tab titled like the program: the distro goes to wsl.exe, not to the terminal.
        assert_eq!(
            args("wt.exe --title WSL wsl.exe -e claude --resume {session_id}"),
            [
                "--title", "WSL", "wsl.exe", "-d", "Debian", "-e", "claude", "--resume", "sid-4"
            ]
            .map(String::from)
        );
        // Windows Terminal's options, their values and its subcommands come before the program.
        assert_eq!(
            args("wt.exe -w -1 --title=WSL nt -p Ubuntu --tabColor #009999 -- wsl.exe -e claude"),
            [
                "-w",
                "-1",
                "--title=WSL",
                "nt",
                "-p",
                "Ubuntu",
                "--tabColor",
                "#009999",
                "--",
                "wsl.exe",
                "-d",
                "Debian",
                "-e",
                "claude"
            ]
            .map(String::from)
        );
        assert_eq!(
            args(r"wt ; split-pane -H -s .4 C:\Windows\System32\wsl.exe ~ -e claude"),
            [
                ";",
                "split-pane",
                "-H",
                "-s",
                ".4",
                r"C:\Windows\System32\wsl.exe",
                "~",
                "-d",
                "Debian",
                "-e",
                "claude"
            ]
            .map(String::from)
        );
        // A title that names the program too: the distro goes to the wsl.exe cmd starts.
        assert_eq!(
            args("wt.exe --title wsl.exe cmd /k wsl.exe -e claude"),
            [
                "--title", "wsl.exe", "cmd", "/k", "wsl.exe", "-d", "Debian", "-e", "claude"
            ]
            .map(String::from)
        );
        // Another terminal's title is no program either.
        assert_eq!(
            args("alacritty --title WSL -e wsl.exe -e claude"),
            [
                "--title", "WSL", "-e", "wsl.exe", "-d", "Debian", "-e", "claude"
            ]
            .map(String::from)
        );
        // Nothing is added to a wsl.exe the terminal does not start: an option's value, or one
        // after an option the app does not know (it may take a value).
        for command in [
            "wt.exe --title wsl.exe claude",
            "wt.exe --newOption WSL wsl.exe -e claude",
        ] {
            let written: Vec<String> = split_command(command).into_iter().skip(1).collect();
            assert_eq!(args(command), written, "{command}");
        }
    }

    #[test]
    fn open_session_gives_the_distro_to_the_wsl_exe_behind_other_launchers() {
        let mut profile = AgentProfile::claude_wsl();
        profile.environment = Environment::Wsl {
            distro: Some("Debian".to_string()),
        };
        let action = AgentAction::build_this("claude");
        let args = |command: &str| {
            let profile = AgentProfile {
                open_session_command: command.to_owned(),
                ..profile.clone()
            };
            open_session_invocation(&profile, &action, "sid-4")
                .unwrap()
                .args
        };
        let written =
            |command: &str| -> Vec<String> { split_command(command).into_iter().skip(1).collect() };
        for (command, expected) in [
            // conhost starts the first word after its own options.
            (
                "conhost.exe wsl.exe -e claude --resume {session_id}",
                "conhost.exe wsl.exe -d Debian -e claude --resume sid-4",
            ),
            (
                "conhost --width 120 --height 40 -- wsl ~ -e claude",
                "conhost --width 120 --height 40 -- wsl ~ -d Debian -e claude",
            ),
            // cmd runs the word after /c or /k, start the one after its options and its title.
            ("cmd /c wsl -e claude", "cmd /c wsl -d Debian -e claude"),
            (
                "cmd /c start wsl.exe -e claude --resume {session_id}",
                "cmd /c start wsl.exe -d Debian -e claude --resume sid-4",
            ),
            (
                r#"cmd /s /k start "" /max /d C:\work wsl.exe -e claude"#,
                r#"cmd /s /k start "" /max /d C:\work wsl.exe -d Debian -e claude"#,
            ),
            (
                r#"CMD.EXE /D /C START /WAIT "Claude in WSL" WSL.EXE ~ -e claude"#,
                r#"CMD.EXE /D /C START /WAIT "Claude in WSL" WSL.EXE ~ -d Debian -e claude"#,
            ),
            // A one-word title loses its quotes, so it looks like the program.
            (
                r#"cmd /c start "WSL" wsl -e claude"#,
                "cmd /c start WSL wsl -d Debian -e claude",
            ),
            // WezTerm runs a program with `start`, also written `-e`.
            (
                "wezterm start -- wsl.exe -e claude --resume {session_id}",
                "wezterm start -- wsl.exe -d Debian -e claude --resume sid-4",
            ),
            (
                r"wezterm-gui.exe -n start --class WSL --cwd C:\work wsl -e claude",
                r"wezterm-gui.exe -n start --class WSL --cwd C:\work wsl -d Debian -e claude",
            ),
            (
                "wezterm -e wsl.exe -e claude",
                "wezterm -e wsl.exe -d Debian -e claude",
            ),
            // Alacritty runs the word after -e or --command; -o takes one or more values.
            (
                "alacritty -o font.size=12 window.opacity=0.9 --command wsl.exe ~ -e claude",
                "alacritty -o font.size=12 window.opacity=0.9 --command wsl.exe ~ -d Debian -e claude",
            ),
            // A launcher behind another one.
            (
                "wt.exe -p Shell cmd /k conhost.exe wsl.exe -e claude",
                "wt.exe -p Shell cmd /k conhost.exe wsl.exe -d Debian -e claude",
            ),
            // Behind any other program: a wsl after an option that runs it, or one that names the
            // executable and is no option's value.
            (
                "pwsh -NoExit -Command wsl.exe -e claude --resume {session_id}",
                "pwsh -NoExit -Command wsl.exe -d Debian -e claude --resume sid-4",
            ),
            (
                "mintty -e wsl ~ -e claude",
                "mintty -e wsl ~ -d Debian -e claude",
            ),
            (
                r"ConEmu64.exe -Title WSL -run C:\Windows\System32\wsl.exe -e claude",
                r"ConEmu64.exe -Title WSL -run C:\Windows\System32\wsl.exe -d Debian -e claude",
            ),
            (
                "kitty --title wsl.exe wsl.exe -e claude",
                "kitty --title wsl.exe wsl.exe -d Debian -e claude",
            ),
        ] {
            assert_eq!(args(command), written(expected), "{command}");
        }
        // Nothing is added to an option's value, of a launcher the app knows or of another one,
        // nor behind a WezTerm subcommand other than start, which runs no program here.
        for command in [
            "alacritty --title WSL --class wsl.exe -e claude",
            "wezterm ssh host wsl.exe -e claude",
            "kitty --title wsl.exe claude",
            "mintty --title WSL claude",
        ] {
            assert_eq!(args(command), written(command), "{command}");
        }
    }

    #[test]
    fn build_sessions_have_distinct_folders_and_resume_keeps_its_folder() {
        let profile = AgentProfile::claude_host();
        let action = AgentAction::build_this(&profile.id);
        let mut action = action;
        action.working_dir = action.working_dir_for_session("first");
        let first = build_invocation(&profile, &action, "", "first", None, None).unwrap();
        let second_action = AgentAction {
            working_dir: AgentAction::build_this(&profile.id).working_dir_for_session("second"),
            ..action.clone()
        };
        let second = build_invocation(&profile, &second_action, "", "second", None, None).unwrap();
        let resumed = resume_invocation(&profile, &action, "", "first", None, None, None).unwrap();
        assert_ne!(first.run.cwd, second.run.cwd);
        assert_eq!(first.run.cwd, resumed.run.cwd);
        assert!(first.run.cwd.unwrap().ends_with(".rusty-teams/build/first"));
        let legacy = AgentAction::build_this(&profile.id);
        let resumed = resume_invocation(&profile, &legacy, "", "old", None, None, None).unwrap();
        assert!(resumed.run.cwd.unwrap().ends_with(".rusty-teams/build"));
    }

    #[cfg(unix)]
    #[test]
    fn wsl_shell_expands_home_and_creates_the_session_folder() {
        let home = tempfile::tempdir().unwrap();
        let result = std::process::Command::new("sh")
            .env("HOME", home.path())
            .args(["-c", WSL_SCRIPT, "sh", "~/.rusty-teams/build/sid-1", "pwd"])
            .output()
            .unwrap();
        assert!(result.status.success(), "{:?}", result.stderr);
        let expected = home
            .path()
            .join(".rusty-teams/build/sid-1")
            .canonicalize()
            .unwrap();
        assert_eq!(
            PathBuf::from(String::from_utf8(result.stdout).unwrap().trim())
                .canonicalize()
                .unwrap(),
            expected
        );
    }

    #[test]
    fn open_session_rejects_a_session_id_that_is_not_plain() {
        let action = AgentAction::build_this("claude");
        assert_eq!(
            open_session_invocation(&AgentProfile::claude_wsl(), &action, "a b; rm"),
            Err(InvocationError::InvalidSessionId)
        );
        // The host command reaches no shell, but wt.exe reads `;` as the next subcommand, so the
        // check is applied there too. It runs before the empty-command check, so this holds on
        // every platform even though the host command is empty off Windows.
        assert_eq!(
            open_session_invocation(&AgentProfile::claude_host(), &action, "x;calc"),
            Err(InvocationError::InvalidSessionId)
        );
    }
    #[test]
    fn version_check_runs_the_first_token_in_the_same_environment() {
        let host = version_check_invocation(&AgentProfile::claude_host());
        assert_eq!(host.program, "claude");
        assert_eq!(host.args, ["--version"].map(String::from));
        let mut wsl_profile = AgentProfile::claude_wsl();
        wsl_profile.environment = Environment::Wsl {
            distro: Some("Ubuntu".to_string()),
        };
        let wsl = version_check_invocation(&wsl_profile);
        assert_eq!(wsl.program, "wsl.exe");
        assert_eq!(
            wsl.args,
            [
                "-d",
                "Ubuntu",
                "-e",
                "sh",
                "-lc",
                WSL_SCRIPT,
                "sh",
                "~",
                "claude",
                "--version"
            ]
            .map(String::from)
        );
    }

    #[test]
    fn resume_swaps_the_session_flag_and_keeps_the_extra_args() {
        let mut profile = AgentProfile::claude_wsl();
        profile.environment = Environment::Wsl {
            distro: Some("Ubuntu".to_string()),
        };
        let action = AgentAction::answer_this("claude");
        let plan =
            resume_invocation(&profile, &action, "go on", "sid-9", None, None, None).unwrap();
        let marker = plan.launch_marker.clone().expect("WSL launch marker");
        assert_ne!(marker, "sid-9");
        let run_tag = format!("RUSTY_TEAMS_RUN={marker}");
        let expected_args: Vec<String> = [
            "-d",
            "Ubuntu",
            "-e",
            "env",
            run_tag.as_str(),
            "sh",
            "-lc",
            WSL_SCRIPT,
            "sh",
            "~/.rusty-teams/answer",
            "claude",
            "-p",
            "--output-format",
            "stream-json",
            "--verbose",
            "--resume",
            "sid-9",
            "--allowedTools",
            "mcp__teams",
        ]
        .map(String::from)
        .to_vec();
        assert_eq!(plan.run.args, expected_args);
        assert_eq!(plan.run.stdin.as_deref(), Some("go on"));
        assert_eq!(
            plan.stop.unwrap().args,
            [
                "-d",
                "Ubuntu",
                "-e",
                "sh",
                "-c",
                WSL_TRACKED_STOP_SCRIPT,
                "sh",
                marker.as_str()
            ]
            .map(String::from)
        );
    }

    #[test]
    fn resume_on_the_host_keeps_the_permission_mode() {
        let action = AgentAction::build_this("claude-host");
        let plan = resume_invocation(
            &AgentProfile::claude_host(),
            &action,
            "go on",
            "sid-8",
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(plan.run.program, "claude");
        assert!(!plan.run.args.contains(&"--session-id".to_string()));
        assert!(
            plan.run
                .args
                .windows(2)
                .any(|pair| pair == ["--resume", "sid-8"])
        );
        assert!(
            plan.run
                .args
                .ends_with(&["--permission-mode".to_string(), "acceptEdits".to_string()])
        );
        assert_eq!(plan.stop, None);
    }

    #[test]
    fn acp_resume_loads_the_adapters_session_under_the_apps_id() {
        let profile = acp_profile(Environment::Wsl { distro: None });
        let action = AgentAction::answer_this(&profile.id);
        let resume =
            |native| resume_invocation(&profile, &action, "x", "sid-1", native, None, None);
        let plan = resume(Some("session_42")).unwrap();
        let marker = plan.launch_marker.clone().expect("WSL launch marker");
        assert_ne!(marker, "sid-1");
        assert!(plan.run.args.contains(&format!("RUSTY_TEAMS_RUN={marker}")));
        assert_eq!(
            plan.stop,
            wsl_run_stop_invocation(&profile.environment, true, &marker)
        );
        let second = resume(Some("session_42")).unwrap();
        assert_ne!(second.launch_marker, plan.launch_marker);
        let acp = plan.acp.expect("ACP plan");
        assert_eq!(acp.resume_session_id.as_deref(), Some("session_42"));
        assert_eq!(resume(None), Err(InvocationError::CannotResume));
        assert_eq!(
            resume(Some("bad\nid")),
            Err(InvocationError::InvalidSessionId)
        );
    }

    #[test]
    fn resume_rejects_a_session_id_that_is_not_plain() {
        let action = AgentAction::answer_this("claude");
        assert!(matches!(
            resume_invocation(
                &AgentProfile::claude_wsl(),
                &action,
                "x",
                "a b; rm",
                None,
                None,
                None
            ),
            Err(InvocationError::InvalidSessionId)
        ));
    }

    #[test]
    fn linux_path_maps_drives_and_wsl_unc_paths() {
        assert_eq!(linux_path(r"C:\Users\dd\repo"), "/mnt/c/Users/dd/repo");
        assert_eq!(
            linux_path(r"\\wsl.localhost\Ubuntu\home\daniel\repo"),
            "/home/daniel/repo"
        );
        assert_eq!(linux_path(r"\\wsl$\Ubuntu\home"), "/home");
        assert_eq!(linux_path(r"\\wsl.localhost\Ubuntu"), "/");
        assert_eq!(
            wsl_unc_distro(r"\\wsl.localhost\Ubuntu\home"),
            Some("Ubuntu")
        );
        assert_eq!(wsl_unc_distro(r"\\wsl$\Debian"), Some("Debian"));
        assert_eq!(wsl_unc_distro(r"C:\Users"), None);
        assert_eq!(linux_path("/home/daniel"), "/home/daniel");
    }

    #[test]
    fn copilot_resumes_with_the_prompt_in_its_args() {
        let action = AgentAction::answer_this("copilot");
        let plan = resume_invocation(
            &AgentProfile::copilot_wsl(),
            &action,
            "go on",
            "sid-7",
            None,
            None,
            None,
        )
        .unwrap();
        assert_eq!(plan.run.stdin, None);
        assert!(
            plan.run
                .args
                .windows(2)
                .any(|pair| pair == ["--resume", "sid-7"])
        );
        assert!(plan.run.args.contains(&"go on".to_string()));
    }

    #[test]
    fn kill_refuses_a_session_id_that_is_not_plain() {
        for session_id in ["", "a'; rm -rf /; '", "a b"] {
            assert_eq!(
                kill_process_invocation(1, ProcessMark::SessionId(session_id)),
                None
            );
        }
    }

    /// Starts a process that names no session, as an ACP adapter does, and reports its identity.
    async fn unnamed_process() -> (tokio::process::Child, String) {
        let mut command = if cfg!(windows) {
            let mut command = tokio::process::Command::new("ping");
            command.args(["-n", "60", "127.0.0.1"]);
            command
        } else {
            let mut command = tokio::process::Command::new("sleep");
            command.arg("60");
            command
        };
        let child = command
            .stdout(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let identity = crate::runner::process_identity(&child).await.unwrap();
        (child, identity)
    }

    #[tokio::test]
    async fn a_saved_process_is_stopped_by_its_start_and_never_another_one() {
        let (mut child, identity) = unnamed_process().await;
        let process_id = child.id().unwrap();
        let stop = async |mark| {
            let stop = kill_process_invocation(process_id, mark).unwrap();
            let limit = std::time::Duration::from_secs(60);
            crate::run_stop_invocation_within(&stop, limit).await
        };
        // Alive and nothing to know it by: not stopped, and not reported as stopped.
        assert!(!stop(ProcessMark::Unknown).await);
        assert!(child.try_wait().unwrap().is_none());
        // The id went to another process since: that one is left alone, the saved one is gone.
        let earlier = if cfg!(windows) { "1" } else { "earlier" };
        assert!(stop(ProcessMark::Identity(earlier)).await);
        assert!(child.try_wait().unwrap().is_none());

        assert!(stop(ProcessMark::Identity(&identity)).await);
        assert!(!child.wait().await.unwrap().success());
        // Gone.
        assert!(stop(ProcessMark::Identity(&identity)).await);
        assert!(stop(ProcessMark::Unknown).await);
    }

    /// `kill` returns once the signal is sent: a saved process counts as stopped only once it has
    /// ended, and the stop fails while it runs on.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_saved_process_counts_as_stopped_only_once_it_has_ended() {
        let (mut child, identity) = unnamed_process().await;
        let stop =
            kill_process_invocation(child.id().unwrap(), ProcessMark::Identity(&identity)).unwrap();
        let limit = std::time::Duration::from_secs(60);
        // A signal that never takes effect.
        let mut ignored = stop.clone();
        ignored.args[1] = format!("kill() {{ :; }}; {}", stop.args[1]);
        assert!(!crate::run_stop_invocation_within(&ignored, limit).await);
        assert!(child.try_wait().unwrap().is_none());

        assert!(crate::run_stop_invocation_within(&stop, limit).await);
        // Ended by then, though this test, its parent, has not reaped it yet.
        assert!(child.try_wait().unwrap().is_some());
    }

    /// What a process started stays in its group when it exits. Once it is gone, that group is
    /// not killed, as it may be another program's by then, and the stop fails while it runs.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_group_that_outlives_its_leader_keeps_the_stop_unconfirmed() {
        use tokio::io::AsyncBufReadExt;

        // The leader of a group, as an agent is (`command_for`): it starts a worker and waits.
        let mut leader = tokio::process::Command::new("sh")
            .args([
                "-c",
                "sleep 300 </dev/null >/dev/null 2>&1 & echo $!; read _",
            ])
            .process_group(0)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let process_id = leader.id().unwrap();
        let identity = crate::runner::process_identity(&leader).await.unwrap();
        let mut worker = String::new();
        tokio::io::BufReader::new(leader.stdout.take().unwrap())
            .read_line(&mut worker)
            .await
            .unwrap();
        let worker = worker.trim().to_owned();
        // The leader exits and is reaped: only the worker is left in its group.
        drop(leader.stdin.take());
        leader.wait().await.unwrap();
        let on_worker = |script: &str| {
            std::process::Command::new("sh")
                .args(["-c", script, "sh", &worker])
                .status()
                .unwrap()
                .success()
        };
        let worker_runs =
            || on_worker(r#"set -- $(ps -o stat= -p "$1"); case "$1" in ""|Z*) exit 1 ;; esac"#);
        assert!(worker_runs());

        let stop = async |mark| {
            let stop = kill_process_invocation(process_id, mark).unwrap();
            let limit = std::time::Duration::from_secs(60);
            crate::run_stop_invocation_within(&stop, limit).await
        };
        let marks = [
            ProcessMark::Identity(&identity),
            ProcessMark::SessionId("fake-session-9"),
            ProcessMark::Unknown,
        ];
        for mark in marks {
            assert!(!stop(mark).await, "{mark:?} takes the group for ended");
        }
        assert!(worker_runs(), "a group it cannot tell is not killed");

        assert!(on_worker(r#"kill -s KILL "$1""#));
        for mark in marks {
            // The worker ends a moment after the signal.
            let mut stopped = false;
            for _ in 0..50 {
                stopped = stop(mark).await;
                if stopped {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            assert!(stopped, "{mark:?} sees the group ended");
        }
    }

    #[cfg(windows)]
    #[test]
    fn kill_checks_the_command_line_before_it_ends_the_tree() {
        let invocation = kill_process_invocation(4242, ProcessMark::SessionId("abc-123")).unwrap();
        assert_eq!(invocation.program, "powershell");
        assert_eq!(
            invocation.args[..2],
            ["-NoProfile", "-Command"].map(String::from)
        );
        let script = &invocation.args[2];
        assert_eq!(
            *script,
            windows_stop_script(4242, ProcessMark::SessionId("abc-123"), 0)
        );
        assert!(script.starts_with("$id = [long]4242; "));
        assert!(script.contains("$since = 0; $session = '*abc-123*'; "));
        assert!(script.contains("-notlike $session) { LeftBehind $since }; EndTree "));
        // On Windows a start is a file time: anything else is no mark, and goes into no script.
        assert_eq!(
            kill_process_invocation(4242, ProcessMark::Identity("1; exit 0")),
            kill_process_invocation(4242, ProcessMark::Unknown)
        );
    }

    /// The script is one argument: a `"` would need escaping on its way to PowerShell, and a `#`
    /// would turn the rest of the line into a comment.
    #[test]
    fn the_windows_stop_is_one_line_without_double_quotes() {
        let marks = [
            ProcessMark::Identity("133000000010001234"),
            ProcessMark::SessionId("abc-123"),
            ProcessMark::Unknown,
        ];
        for mark in marks {
            let script = windows_stop_script(4242, mark, 133_000_000_000_000_000);
            assert!(!script.contains(['"', '#', '\n', '\r', '\\']), "{script}");
        }
    }

    /// What the Windows stop asks the system, answered from `$global:procs`: the processes `P`
    /// makes, each with an id, its parent's id, a start given in milliseconds (its file time is
    /// what [`fake_start`] gives; the part below a millisecond only `Get-Process` shows in full,
    /// as on Windows) and a command line. One that `Stays` survives its end, which prints
    /// `ended <id>`; one that is `Hidden` tells neither its start nor its command line, except
    /// its start to CIM; one that is `Untold` tells its start to nobody. Windows itself started at
    /// `$global:boot`. Nothing real is looked at or ended. No progress is shown: that could go to
    /// the error output.
    const FAKE_PROCESSES: &str = "$ProgressPreference = 'SilentlyContinue'; $global:boot = 0; \
        function At($At) { [long](133000000000000000 + $At * 10000 + 1234) }; \
        function P($Id, $Parent, $At, $Line = '-', [switch]$Stays, [switch]$Hidden, \
            [switch]$Untold) { [pscustomobject]@{ Id = [long]$Id; Parent = [long]$Parent; \
            Start = (At $At); Line = $Line; Stays = [bool]$Stays; Hidden = [bool]$Hidden; \
            Untold = [bool]$Untold } }; \
        function Ended($Id) { [Console]::Out.WriteLine('ended ' + $Id); \
            $global:procs = @($global:procs | Where-Object { $_.Id -ne $Id -or $_.Stays }) }; \
        function CimTime($Start) { \
            [DateTime]::FromFileTimeUtc($Start - $Start % 10).ToLocalTime() }; \
        function Get-CimInstance { param([Parameter(Position = 0)] $ClassName, $Filter, $Property, \
                $OperationTimeoutSec) \
            if ($ClassName -eq 'Win32_OperatingSystem') { \
                return [pscustomobject]@{ LastBootUpTime = (CimTime (At $global:boot)) } }; \
            $all = @($global:procs); \
            if ($Filter) { $want = [long]($Filter -replace 'ProcessId=', ''); \
                $all = @($all | Where-Object { $_.Id -eq $want }) }; \
            foreach ($p in $all) { [pscustomobject]@{ ProcessId = [uint32]$p.Id; \
                ParentProcessId = [uint32]$p.Parent; \
                CommandLine = $(if (-not $p.Hidden) { $p.Line }); \
                CreationDate = $(if (-not $p.Untold) { CimTime $p.Start }) } } }; \
        function Get-Process { [CmdletBinding()] param($Id) \
            foreach ($p in @($global:procs | Where-Object { $_.Id -eq $Id })) { \
                $told = -not ($p.Hidden -or $p.Untold); \
                $x = [pscustomobject]@{ Id = $p.Id; Start = $p.Start; Handle = $(if ($told) { 1 }); \
                    StartTime = $(if ($told) { \
                        [DateTime]::FromFileTimeUtc($p.Start).ToLocalTime() }) }; \
                $x | Add-Member ScriptMethod Kill { Ended $this.Id }; \
                $x | Add-Member ScriptMethod WaitForExit { param($Milliseconds) \
                    -not @($global:procs | Where-Object { \
                        $_.Id -eq $this.Id -and $_.Start -eq $this.Start }).Count }; \
                $x } }; \
        function Stop-Process { [CmdletBinding()] param($Id, [switch]$Force) Ended $Id }";

    /// The start `P` gives a process started at `at`.
    fn fake_start(at: u64) -> String {
        (133_000_000_000_000_000 + at * 10_000 + 1234).to_string()
    }

    /// Starts the Windows stop of process 100 among `processes`, with [`FAKE_PROCESSES`] and then
    /// `changes` to them, in PowerShell: `pwsh` off Windows. `None` when that is not installed.
    fn start_windows_stop(
        changes: &str,
        processes: &str,
        mark: ProcessMark,
        since: u64,
    ) -> Option<std::process::Child> {
        let shell = if cfg!(windows) { "powershell" } else { "pwsh" };
        let script = format!(
            "{FAKE_PROCESSES}; {changes}$global:procs = @({processes}); {}",
            windows_stop_script(100, mark, since)
        );
        std::process::Command::new(shell)
            .args(["-NoProfile", "-NonInteractive", "-Command", &script])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .ok()
    }

    /// Whether the stop succeeded, and what it ended, in order.
    fn windows_stop_result(stop: std::process::Child) -> (bool, Vec<u32>) {
        let output = stop.wait_with_output().unwrap();
        // A script that broke fails too: the cases must fail by what the stop decided.
        let errors = String::from_utf8_lossy(&output.stderr);
        assert!(errors.trim().is_empty(), "the script runs: {errors}");
        let ended = String::from_utf8_lossy(&output.stdout)
            .lines()
            .filter_map(|line| line.strip_prefix("ended "))
            .map(|id| id.trim().parse().unwrap())
            .collect();
        (output.status.success(), ended)
    }

    #[test]
    fn a_time_is_a_windows_file_time_a_minute_earlier() {
        // 2020-01-01 00:01:00 UTC; 132223104000000000 is the file time of 00:00:00.
        let time = UNIX_EPOCH + Duration::from_secs(1_577_836_860);
        assert_eq!(file_time_before(time), 132_223_104_000_000_000);
    }

    /// How the Windows stop tells what the saved process started, with what the system answers
    /// made up: a process whose id goes to another one cannot be made on purpose. It runs where
    /// PowerShell does: on Windows, and elsewhere with `pwsh` installed.
    #[test]
    fn the_windows_stop_ends_only_what_the_saved_process_started() {
        let started = fake_start(1000);
        let by_start = ProcessMark::Identity(&started);
        let by_command_line = ProcessMark::SessionId("sess-1");
        let unknown = ProcessMark::Unknown;
        // 300 does not end: the stop tries for five seconds, and fails. What started it is kept.
        let stays = "(P 100 4 1000), (P 200 100 2000), (P 300 200 3000 -Stays), (P 400 100 4000)";
        let Some(first) = start_windows_stop("", stays, by_start, 0) else {
            eprintln!("skipped: no PowerShell");
            return;
        };
        // The saved process 100 with a child and a grandchild. 400 is a child of an earlier
        // process with the id 100, started before it, and 500 another program.
        let tree = "(P 100 4 1000 'agent --resume sess-1'), (P 200 100 2000), (P 300 200 3000), \
            (P 400 100 500), (P 500 4 100)";
        let gone_with_child = "(P 200 100 2000), (P 500 4 100)";
        // The id is another process's now. Its child started after it, 200 before it.
        let id_taken = "(P 100 4 4000 'other'), (P 200 100 2000), (P 300 100 5000)";
        let id_taken_by_parent = "(P 100 4 4000 'other'), (P 300 100 5000)";
        let only_older = "(P 400 100 500)";
        let nothing = "(P 500 4 100)";
        // 300 started before its parent 200: it is the child of an earlier process with that id.
        let older_than_parent = "(P 100 4 1000), (P 200 100 2000), (P 300 200 1500)";
        // The parent of 100 is gone, and its child got that id.
        let id_of_its_parent = "(P 100 200 1000), (P 200 100 2000)";
        // What cannot be read of a process never passes for its end.
        let unreadable = "(P 100 4 1000 'agent --resume sess-1' -Hidden)";
        let untold = "(P 100 4 1000 'agent --resume sess-1' -Untold)";
        let child_untold = "(P 100 4 1000 'agent --resume sess-1'), (P 200 100 2000 -Untold)";
        let gone_child_untold = "(P 200 100 2000 -Untold)";
        let cases: &[(&str, ProcessMark, bool, &[u32])] = &[
            (tree, by_start, true, &[300, 200, 100]),
            (tree, by_command_line, true, &[300, 200, 100]),
            (tree, unknown, false, &[]),
            // Gone: its child may be another program's by now, which had the id since.
            (gone_with_child, by_start, false, &[]),
            (gone_with_child, by_command_line, false, &[]),
            (gone_with_child, unknown, false, &[]),
            (id_taken, by_start, false, &[]),
            (id_taken, by_command_line, false, &[]),
            (id_taken_by_parent, by_start, true, &[]),
            (id_taken_by_parent, by_command_line, true, &[]),
            (id_taken_by_parent, unknown, false, &[]),
            (only_older, by_start, true, &[]),
            // Without a saved start, an older child cannot be told from one of the saved process.
            (only_older, by_command_line, false, &[]),
            (nothing, by_start, true, &[]),
            (nothing, by_command_line, true, &[]),
            (nothing, unknown, true, &[]),
            (older_than_parent, by_start, true, &[200, 100]),
            (id_of_its_parent, by_start, true, &[200, 100]),
            (unreadable, by_start, false, &[]),
            (unreadable, by_command_line, false, &[]),
            (untold, by_start, false, &[]),
            (untold, by_command_line, false, &[]),
            (child_untold, by_start, false, &[100]),
            (child_untold, by_command_line, false, &[100]),
            (gone_child_untold, by_start, false, &[]),
            (gone_child_untold, by_command_line, false, &[]),
        ];
        let check = |cases: &[(&str, &str, ProcessMark, u64, bool, &[u32])]| {
            for chunk in cases.chunks(6) {
                let stops: Vec<_> = chunk
                    .iter()
                    .map(|(changes, processes, mark, since, ..)| {
                        start_windows_stop(changes, processes, *mark, *since).unwrap()
                    })
                    .collect();
                for ((changes, processes, mark, since, stopped, ended), stop) in
                    chunk.iter().zip(stops)
                {
                    assert_eq!(
                        windows_stop_result(stop),
                        (*stopped, ended.to_vec()),
                        "{mark:?} among {processes} since {since}, {changes}"
                    );
                }
            }
        };
        let plain: Vec<_> = cases
            .iter()
            .map(|(processes, mark, stopped, ended)| ("", *processes, *mark, 0, *stopped, *ended))
            .collect();
        check(&plain);

        // While the stop runs, 200 starts 700 as its child is ended, and the id of 200 goes to
        // another process once 200 is ended, which starts 800. 700 is ended with the rest.
        let moving = "function Ended($Id) { [Console]::Out.WriteLine('ended ' + $Id); \
                $global:procs = @($global:procs | Where-Object { $_.Id -ne $Id }); \
                if ($Id -eq 300) { $global:procs += (P 700 200 9000) }; \
                if ($Id -eq 200) { $global:procs += (P 200 4 9500), (P 800 200 9600) } }; ";
        let three = "(P 100 4 1000), (P 200 100 2000), (P 300 200 3000)";
        // Windows started again after the saved process: what has its id as a parent's is another
        // program's. A process that is older than that start shows that only the clock was set.
        let restarted = "$global:boot = 70000; ";
        let after_restart = "(P 4 0 70000), (P 200 100 71000)";
        let clock_forward = "(P 4 0 500), (P 200 100 71000)";
        // Within the minute that the clock may have been set back.
        let just_before = "$global:boot = 60000; ";
        // No look at all processes: only the saved one, known by its start, can be ended.
        let no_wmi = "function Get-CimInstance { throw 'no WMI' }; ";
        // With the time the run was saved with, a process older than that holds no stop: it is
        // the child of an earlier process with the id. One that started since does.
        let since = fake_start(900).parse().unwrap();
        let older_unreadable = "(P 100 4 100 -Hidden)";
        check(&[
            (moving, three, by_start, 0, true, &[300, 200, 100, 700]),
            (restarted, after_restart, by_start, 0, true, &[]),
            (restarted, after_restart, by_command_line, 0, false, &[]),
            (restarted, after_restart, unknown, 0, false, &[]),
            (restarted, clock_forward, by_start, 0, false, &[]),
            (just_before, after_restart, by_start, 0, false, &[]),
            (no_wmi, tree, by_start, 0, false, &[100]),
            ("", only_older, by_command_line, since, true, &[]),
            ("", only_older, unknown, since, true, &[]),
            ("", gone_with_child, by_command_line, since, false, &[]),
            ("", gone_with_child, unknown, since, false, &[]),
            ("", older_unreadable, by_command_line, since, true, &[]),
        ]);

        // A failed stop is tried again, and later by Retry. 300 still runs then, so that fails
        // too: the first try ended nothing that leads to it.
        let (stopped, ended) = windows_stop_result(first);
        assert!(!stopped, "a process that runs on fails the stop");
        assert_eq!(ended[..2], [400, 300]);
        assert!(ended[1..].iter().all(|id| *id == 300), "{ended:?}");
        let left = "(P 100 4 1000), (P 200 100 2000), (P 300 200 3000 -Stays)";
        let second = start_windows_stop("", left, by_start, 0).unwrap();
        assert!(!windows_stop_result(second).0, "the second try finds it");
    }

    /// Ends a process when dropped, so that a Windows test that fails leaves nothing running.
    #[cfg(windows)]
    struct EndedOnDrop(String);

    #[cfg(windows)]
    impl EndedOnDrop {
        /// It is gone: nothing that got its id since is ended.
        fn ended(mut self) {
            self.0.clear();
        }
    }

    #[cfg(windows)]
    impl Drop for EndedOnDrop {
        fn drop(&mut self) {
            if self.0.is_empty() {
                return;
            }
            let _ = std::process::Command::new("taskkill")
                .args(["/PID", &self.0, "/F"])
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status();
        }
    }

    #[cfg(windows)]
    async fn runs_on_windows(process_id: &str) -> bool {
        let script = format!(
            "if (Get-Process -Id {process_id} -ErrorAction SilentlyContinue) {{ exit 0 }}; exit 1"
        );
        tokio::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &script])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .await
            .is_ok_and(|status| status.success())
    }

    /// A PowerShell that starts a `ping` for five minutes and then runs `then`. Returns it, its
    /// id and start, and the `ping`.
    #[cfg(windows)]
    async fn windows_leader(then: &str) -> (tokio::process::Child, u32, String, EndedOnDrop) {
        use tokio::io::AsyncBufReadExt;

        let script = format!(
            "[Console]::Out.WriteLine((Start-Process -WindowStyle Hidden -PassThru ping \
             -ArgumentList '-n','300','127.0.0.1').Id); {then}"
        );
        let mut leader = tokio::process::Command::new("powershell")
            .args(["-NoProfile", "-Command", &script])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .unwrap();
        let process_id = leader.id().unwrap();
        let identity = crate::runner::process_identity(&leader).await.unwrap();
        let mut line = String::new();
        let mut output = tokio::io::BufReader::new(leader.stdout.take().unwrap());
        tokio::time::timeout(
            std::time::Duration::from_secs(60),
            output.read_line(&mut line),
        )
        .await
        .expect("the leader names its worker")
        .unwrap();
        let worker = line.trim().to_owned();
        assert!(
            !worker.is_empty() && worker.bytes().all(|byte| byte.is_ascii_digit()),
            "{line:?}"
        );
        (leader, process_id, identity, EndedOnDrop(worker))
    }

    /// What a process started keeps its id as the parent's on Windows when the process is gone.
    /// It is not ended then, as the id may have been another program's since, and the stop fails
    /// while it runs.
    #[cfg(windows)]
    #[tokio::test]
    async fn a_windows_child_that_outlives_its_parent_keeps_the_stop_unconfirmed() {
        let (leader, process_id, identity, worker) = windows_leader("exit 0").await;
        // Not waited for: the test keeps its handle, so that its id goes to no other process.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while runs_on_windows(&process_id.to_string()).await {
            assert!(std::time::Instant::now() < deadline, "the leader exits");
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert!(runs_on_windows(&worker.0).await, "the worker outlives it");

        let stop = async |mark| {
            let stop = kill_process_invocation(process_id, mark).unwrap();
            let limit = std::time::Duration::from_secs(60);
            crate::run_stop_invocation_within(&stop, limit).await
        };
        let marks = [
            ProcessMark::Identity(&identity),
            ProcessMark::SessionId("fake-session-9"),
            ProcessMark::Unknown,
        ];
        for mark in marks {
            assert!(!stop(mark).await, "{mark:?} takes the worker for ended");
        }
        // A start in 1601 is before this Windows started: the worker cannot be from then.
        assert!(stop(ProcessMark::Identity("10000000")).await);
        assert!(
            runs_on_windows(&worker.0).await,
            "a process it cannot tell is not ended"
        );

        drop(worker);
        for mark in marks {
            // The worker ends a moment after `taskkill` returns.
            let mut stopped = false;
            for _ in 0..50 {
                stopped = stop(mark).await;
                if stopped {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
            assert!(stopped, "{mark:?} sees the worker ended");
        }
        drop(leader);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_saved_windows_process_is_ended_with_what_it_started() {
        let (mut leader, process_id, identity, worker) = windows_leader("Start-Sleep 300").await;
        assert!(runs_on_windows(&worker.0).await);

        let stop = kill_process_invocation(process_id, ProcessMark::Identity(&identity)).unwrap();
        let limit = std::time::Duration::from_secs(60);
        assert!(crate::run_stop_invocation_within(&stop, limit).await);
        assert!(
            !runs_on_windows(&worker.0).await,
            "the worker is ended with its leader"
        );
        worker.ended();
        let status = tokio::time::timeout(std::time::Duration::from_secs(10), leader.wait())
            .await
            .expect("the leader is ended")
            .unwrap();
        assert!(!status.success());
    }

    #[cfg(unix)]
    mod unix_kill {
        use super::super::*;

        // `; true` keeps the shell alive. Bash, unlike dash, execs a lone simple command
        // in place, so `/proc/<pid>/cmdline` would read `sleep 30` and lose the arguments
        // the stop scripts match on. The `sleep` outlives a killed shell, so it must not
        // hold the test's output open.
        const SLEEPER: &str = "sleep 30 </dev/null >/dev/null 2>&1; true";

        fn spawn_agent_like(arguments: &[&str]) -> std::process::Child {
            std::process::Command::new("sh")
                .args(["-c", SLEEPER, "claude"])
                .args(arguments)
                .spawn()
                .unwrap()
        }

        fn run_app_stop(session_id: &str) {
            let status = std::process::Command::new("sh")
                .args(["-c", APP_STOP_SCRIPT, "sh", session_id])
                .status()
                .unwrap();
            assert!(
                status.success(),
                "the stop helper reports success: {status}"
            );
        }

        #[test]
        fn the_app_stop_fails_when_it_cannot_look_for_processes() {
            // Without pgrep the helper cannot know the agent is gone: it must not report success.
            let status = std::process::Command::new("/bin/sh")
                .env("PATH", "/nonexistent")
                .args(["-c", APP_STOP_SCRIPT, "sh", "sid-missing-pgrep"])
                .status()
                .unwrap();
            assert!(!status.success());
        }

        #[test]
        fn the_app_stop_fails_when_it_cannot_read_command_lines() {
            // pgrep alone is not enough: without `tr` no match could be checked or killed.
            let Ok(found) = std::process::Command::new("sh")
                .args(["-c", "command -v pgrep"])
                .output()
            else {
                return;
            };
            let pgrep = String::from_utf8_lossy(&found.stdout).trim().to_owned();
            if pgrep.is_empty() {
                return;
            }
            let bin = std::env::temp_dir().join(format!("app-stop-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&bin).unwrap();
            std::os::unix::fs::symlink(&pgrep, bin.join("pgrep")).unwrap();
            let status = std::process::Command::new("/bin/sh")
                .env("PATH", &bin)
                .args(["-c", APP_STOP_SCRIPT, "sh", "sid-missing-tr"])
                .status()
                .unwrap();
            let _ = std::fs::remove_dir_all(&bin);
            assert!(!status.success());
        }

        fn is_running(child: &mut std::process::Child) -> bool {
            child.try_wait().unwrap().is_none()
        }

        #[cfg_attr(target_os = "macos", ignore = "the stop script reads /proc cmdline")]
        #[test]
        fn the_app_stop_matches_by_the_role_of_the_session_id() {
            let session = uuid::Uuid::new_v4().to_string();
            let fork_id = uuid::Uuid::new_v4().to_string();
            let mut headless = spawn_agent_like(&[
                "--print",
                "--resume",
                &session,
                "--output-format",
                "stream-json",
            ]);
            let mut fork = spawn_agent_like(&[
                "-p",
                "--output-format",
                "stream-json",
                "--resume",
                &session,
                "--fork-session",
                "--session-id",
                &fork_id,
            ]);
            let mut terminal = spawn_agent_like(&["--resume", &session]);
            std::thread::sleep(std::time::Duration::from_millis(200));
            run_app_stop(&session);
            assert!(headless.wait().is_ok_and(|status| !status.success()));
            assert!(is_running(&mut fork));
            assert!(is_running(&mut terminal));
            run_app_stop(&fork_id);
            assert!(fork.wait().is_ok_and(|status| !status.success()));
            assert!(is_running(&mut terminal));
            terminal.kill().unwrap();
            terminal.wait().unwrap();
        }

        #[test]
        fn a_running_stop_script_is_never_killed_by_another() {
            let session = uuid::Uuid::new_v4().to_string();
            let mut lookalike = std::process::Command::new("sh")
                .args([
                    "-c",
                    // Only the marker: the whole script also holds `--fork-session`,
                    // which skips the kill on its own.
                    &format!("{SLEEPER} # app-stop-marker"),
                    "sh",
                    "-p",
                    "--output-format",
                    "--resume",
                    &session,
                ])
                .spawn()
                .unwrap();
            std::thread::sleep(std::time::Duration::from_millis(200));
            run_app_stop(&session);
            assert!(is_running(&mut lookalike));
            lookalike.kill().unwrap();
            lookalike.wait().unwrap();
        }

        fn spawn_sleeper(label: &str) -> std::process::Child {
            std::process::Command::new("sh")
                .args(["-c", SLEEPER, label])
                .spawn()
                .unwrap()
        }

        fn run_kill(process_id: u32, session_id: &str) {
            let invocation =
                kill_process_invocation(process_id, ProcessMark::SessionId(session_id)).unwrap();
            let status = std::process::Command::new(invocation.program)
                .args(invocation.args)
                .status()
                .unwrap();
            assert!(status.success(), "nothing is left to stop: {status}");
        }

        #[test]
        fn a_process_that_is_gone_counts_as_stopped() {
            let mut child = spawn_sleeper("fake-session-0");
            child.kill().unwrap();
            child.wait().unwrap();
            run_kill(child.id(), "fake-session-0");
        }

        #[test]
        fn kills_a_process_whose_command_line_has_the_session_id() {
            let mut child = spawn_sleeper("fake-session-1");
            run_kill(child.id(), "fake-session-1");
            let status = child.wait().unwrap();
            assert!(!status.success());
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn the_tracked_stop_kills_every_tagged_process_and_only_those() {
            let marker = uuid::Uuid::new_v4().to_string();
            let tagged = |marker: &str| {
                std::process::Command::new("env")
                    .arg(format!("{WSL_RUN_MARKER}={marker}"))
                    .args(["sh", "-c", "sleep 30 & sleep 30; true"])
                    .stdout(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .spawn()
                    .unwrap()
            };
            let stop = |marker: &str| {
                std::process::Command::new("sh")
                    .args(["-c", WSL_TRACKED_STOP_SCRIPT, "sh", marker])
                    .status()
                    .unwrap()
            };
            let other_marker = uuid::Uuid::new_v4().to_string();
            let mut agent = tagged(&marker);
            let mut other = tagged(&other_marker);
            std::thread::sleep(std::time::Duration::from_millis(200));
            let status = stop(&marker);
            assert!(status.success(), "{status}");
            assert!(agent.wait().is_ok_and(|status| !status.success()));
            assert!(other.try_wait().unwrap().is_none());
            assert!(stop(&other_marker).success());
            assert!(other.wait().is_ok_and(|status| !status.success()));
            assert!(!stop("").success());
        }

        #[cfg(target_os = "linux")]
        #[test]
        fn the_tracked_stop_never_freezes_a_process_it_will_not_kill() {
            let marker = uuid::Uuid::new_v4().to_string();
            let mut agent = std::process::Command::new("env")
                .arg(format!("{WSL_RUN_MARKER}={marker}"))
                .args(["sleep", "30"])
                .spawn()
                .unwrap();
            // Wait for `env` to become the tagged `sleep`. An `env` that cannot run `sleep` exits
            // without the marker, so stop waiting then, or after a deadline.
            let environ = format!("/proc/{}/environ", agent.id());
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !std::fs::read(&environ)
                .is_ok_and(|bytes| String::from_utf8_lossy(&bytes).contains(&marker))
            {
                if let Some(status) = agent.try_wait().unwrap() {
                    panic!("the tagged process ended before it ran: {status}");
                }
                if std::time::Instant::now() >= deadline {
                    let _ = agent.kill();
                    let _ = agent.wait();
                    panic!("the tagged process never ran");
                }
                std::thread::yield_now();
            }
            // Signals that are only recorded: the process outlives every round, as one that keeps
            // starting others would.
            let script = format!(
                "kill() {{ echo \"$1 $2\"; }}; sleep() {{ :; }}; {WSL_TRACKED_STOP_SCRIPT}"
            );
            let output = std::process::Command::new("sh")
                .args(["-c", &script, "sh", &marker])
                .output()
                .unwrap();
            agent.kill().unwrap();
            agent.wait().unwrap();
            assert_eq!(output.status.code(), Some(1));
            let signals = String::from_utf8_lossy(&output.stdout).into_owned();
            let sent = |signal: &str| signals.lines().filter(|l| l.starts_with(signal)).count();
            assert_eq!(sent("-STOP"), 5, "{signals}");
            assert_eq!(sent("-9"), 5, "{signals}");
        }

        #[test]
        fn leaves_a_process_without_the_session_id_alone() {
            let mut child = spawn_sleeper("other-session");
            run_kill(child.id(), "fake-session-2");
            assert!(child.try_wait().unwrap().is_none());
            child.kill().unwrap();
            child.wait().unwrap();
        }
    }

    fn acp_profile(environment: Environment) -> AgentProfile {
        AgentProfile {
            id: "kiro".to_owned(),
            name: "Kiro".to_owned(),
            environment,
            command: "kiro-cli acp".to_owned(),
            output: OutputFormat::Acp,
            mcp_config_flag: "--mcp-config".to_owned(),
            ..AgentProfile::default()
        }
    }

    #[test]
    fn an_acp_action_never_gets_the_endpoint_of_a_cli_agent() {
        // Even with a config flag, an endpoint and a config directory: no credential in the
        // session, no flag in the arguments, no config file written.
        let directory = tempfile::tempdir().unwrap();
        let profile = acp_profile(Environment::Host);
        for action in [
            AgentAction::answer_this("kiro"),
            AgentAction::build_this("kiro"),
        ] {
            let plan = build_invocation(
                &profile,
                &action,
                "p",
                "sid-acp",
                Some(&endpoint()),
                Some(directory.path()),
            )
            .unwrap();
            assert_eq!(plan.acp.expect("ACP plan").mcp, None);
            assert_eq!(plan.run.args, ["acp"].map(String::from));
            assert!(plan.cleanup.is_empty());
            let resumed = resume_invocation(
                &profile,
                &action,
                "p",
                "sid-acp",
                Some("session_42"),
                Some(&endpoint()),
                Some(directory.path()),
            )
            .unwrap();
            assert_eq!(resumed.acp.expect("ACP plan").mcp, None);
            assert!(resumed.cleanup.is_empty());
        }
        assert_eq!(std::fs::read_dir(directory.path()).unwrap().count(), 0);
    }

    #[test]
    fn an_acp_prompt_never_reaches_the_process_arguments() {
        let mut profile = acp_profile(Environment::Host);
        profile.command = "kiro-cli acp --msg={prompt} {prompt} --cwd={cwd}".to_owned();
        let mut action = AgentAction::answer_this("kiro");
        action.extra_args = "--extra={prompt} {prompt} --keep".to_owned();
        action.working_dir = "/work".to_owned();
        let prompt = "secret Teams text";
        let plan = build_invocation(&profile, &action, prompt, "sid-acp", None, None).unwrap();
        assert_eq!(plan.run.program, "kiro-cli");
        assert_eq!(
            plan.run.args,
            ["acp", "--cwd=/work", "--keep"].map(String::from)
        );
        assert!(!plan.run.args.iter().any(|arg| arg.contains(prompt)));
        assert_eq!(plan.run.stdin.as_deref(), Some(prompt));
        // The option a dropped value belonged to goes with it: alone it would take the next
        // argument for its value, or keep the adapter from starting.
        profile.command =
            "kiro-cli acp --prompt {prompt} --session-id {session_id} --model m".to_owned();
        action.extra_args = "-p {prompt} --keep".to_owned();
        let plan = build_invocation(&profile, &action, prompt, "sid-acp", None, None).unwrap();
        assert_eq!(
            plan.run.args,
            ["acp", "--model", "m", "--keep"].map(String::from)
        );
        // Also when the option ends the command and its value starts the extra arguments: the
        // same arguments as with both in one field.
        profile.command = "kiro-cli acp --prompt".to_owned();
        action.extra_args = "{prompt} --keep".to_owned();
        let split = build_invocation(&profile, &action, prompt, "sid-acp", None, None).unwrap();
        assert_eq!(split.run.args, ["acp", "--keep"].map(String::from));
        profile.command = "kiro-cli acp --prompt {prompt} --keep".to_owned();
        action.extra_args = String::new();
        let joined = build_invocation(&profile, &action, prompt, "sid-acp", None, None).unwrap();
        assert_eq!(split.run.args, joined.run.args);
        assert_eq!(split.run.stdin.as_deref(), Some(prompt));
        // A CLI profile still renders the placeholder where it stands.
        let mut cli = AgentProfile::cursor_host();
        cli.command = "agent --msg={prompt}".to_owned();
        let mut cli_action = AgentAction::answer_this("cursor");
        cli_action.extra_args = String::new();
        let plan = build_invocation(&cli, &cli_action, "hi", "sid", None, None).unwrap();
        assert_eq!(plan.run.args, ["--msg=hi"].map(String::from));
        assert_eq!(plan.run.stdin, None);
    }

    #[test]
    fn a_wsl_acp_action_is_tagged_and_stopped_inside_the_distro() {
        let profile = acp_profile(Environment::Wsl {
            distro: Some("Ubuntu".to_owned()),
        });
        let action = AgentAction::answer_this("kiro");
        let plan = build_invocation(&profile, &action, "p", "sid-5", None, None).unwrap();
        let marker = plan.launch_marker.clone().expect("WSL launch marker");
        assert_ne!(marker, "sid-5");
        let run_tag = format!("RUSTY_TEAMS_RUN={marker}");
        assert_eq!(plan.run.program, WSL_PROGRAM);
        assert_eq!(
            plan.run.args,
            [
                "-d",
                "Ubuntu",
                "-e",
                "env",
                run_tag.as_str(),
                "sh",
                "-lc",
                WSL_SCRIPT,
                "sh",
                "~/.rusty-teams/answer",
                "kiro-cli",
                "acp",
            ]
            .map(String::from)
        );
        let stop = plan.stop.clone().expect("a WSL run has a stop");
        assert_eq!(stop.program, WSL_PROGRAM);
        assert_eq!(
            stop.args,
            [
                "-d",
                "Ubuntu",
                "-e",
                "sh",
                "-c",
                WSL_TRACKED_STOP_SCRIPT,
                "sh",
                marker.as_str()
            ]
            .map(String::from)
        );
        assert!(WSL_TRACKED_STOP_SCRIPT.contains(&format!("{WSL_RUN_MARKER}=$1")));
        // The stop rebuilt from the launch, and the one used after a restart, are the same.
        assert_eq!(wsl_tracked_stop(&plan.run), Some(stop.clone()));
        let saved_stop =
            |environment, tagged| wsl_run_stop_invocation(environment, tagged, &marker);
        assert_eq!(saved_stop(&profile.environment, true), Some(stop));
        // A CLI agent is tagged too, also one that names no session.
        let claude = AgentProfile::claude_wsl();
        let unnamed = AgentProfile {
            command: "llm {prompt}".to_owned(),
            output: OutputFormat::Text,
            ..claude.clone()
        };
        for profile in [&claude, &unnamed] {
            let plan = build_invocation(profile, &action, "p", "sid-5", None, None).unwrap();
            let marker = plan.launch_marker.as_deref().expect("WSL launch marker");
            assert_eq!(wsl_tracked_stop(&plan.run), plan.stop);
            assert_eq!(
                wsl_run_stop_invocation(&profile.environment, true, marker),
                plan.stop
            );
        }
        // A run saved before that is looked for by its session.
        let untagged = saved_stop(&claude.environment, false).unwrap();
        assert!(untagged.args.contains(&APP_STOP_SCRIPT.to_owned()));
        assert_eq!(saved_stop(&Environment::Host, true), None);
        // A distro that happens to be called `env` does not hide the marker.
        let mut named_env = profile.clone();
        named_env.environment = Environment::Wsl {
            distro: Some("env".to_owned()),
        };
        let plan = build_invocation(&named_env, &action, "p", "sid-6", None, None).unwrap();
        assert_eq!(wsl_tracked_stop(&plan.run), plan.stop);
    }

    #[test]
    fn a_command_without_the_session_flag_cannot_resume() {
        let mut profile = AgentProfile::claude_host();
        profile.command = "tool -p".to_string();
        let action = AgentAction::build_this("claude-host");
        assert!(!supports_resume(&profile));
        assert_eq!(
            resume_invocation(&profile, &action, "go on", "sid", None, None, None),
            Err(InvocationError::CannotResume)
        );
    }
    #[test]
    fn the_chat_panel_invocation_denies_write_tools() {
        let action = AgentAction::ask_chat("claude-host");
        let plan = build_invocation(
            &AgentProfile::claude_host(),
            &action,
            "question",
            "sid",
            None,
            None,
        )
        .unwrap();
        let args = plan.run.args.join(" ");
        assert!(args.contains("--disallowedTools"));
        for tool in [
            "write_message",
            "add_reaction",
            "create_meeting",
            "wait_for_event",
            "schedule_wakeup",
        ] {
            assert!(args.contains(&format!("mcp__teams__{tool}")), "{tool}");
        }
        let copilot_action = AgentAction::ask_chat("copilot-host");
        let plan = build_invocation(
            &AgentProfile::copilot_host(),
            &copilot_action,
            "question",
            "sid",
            None,
            None,
        )
        .unwrap();
        let args = plan.run.args.join(" ");
        for tool in [
            "write_message",
            "add_reaction",
            "create_meeting",
            "wait_for_event",
            "schedule_wakeup",
        ] {
            assert!(
                args.contains(&format!("--deny-tool=teams({tool})")),
                "{tool}"
            );
        }
    }
}
