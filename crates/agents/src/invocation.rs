use std::path::{Path, PathBuf};

use crate::action::AgentAction;
use crate::profile::{AgentProfile, Environment};
use crate::template::{UnknownPlaceholder, Values, placeholders_in, render, split_command};

const WSL_PROGRAM: &str = "wsl.exe";
const APP_STOP_SCRIPT: &str = r#"for p in $(pgrep -f -- "$1"); do c=$(tr '\0' ' ' </proc/$p/cmdline 2>/dev/null) || continue; case "$c" in *app-stop-marker*) continue;; esac; case "$c" in *--output-format*) ;; *) continue;; esac; case "$c" in *"--session-id $1 "*) kill -9 "$p";; *"--resume $1 "*) case "$c" in *--fork-session*) ;; *) kill -9 "$p";; esac;; esac; done"#;
/// macOS has no `/proc`. The agent leads its own process group, so its children go too.
/// `kill -9 -- -1234` is an error in dash, the `sh` of Debian and Ubuntu.
const KILL_SCRIPT: &str = r#"if [ -d /proc/self ]; then tr '\0' ' ' <"/proc/$1/cmdline"; else ps -ww -o args= -p "$1"; fi 2>/dev/null | grep -qaF -- "$2" && [ "$1" -gt 1 ] && { kill -s KILL -- "-$1" 2>/dev/null || kill -9 "$1"; }"#;
const SESSION_FLAG: &str = "--session-id {session_id}";
const OPENCODE_SESSION_FLAG: &str = "--session {session_id}";
const RESUME_FLAG: &str = "--resume {session_id}";
const WSL_SCRIPT: &str = r#"case "$1" in "~"|"~/"*) dir="$HOME${1#\~}";; *) dir="$1";; esac; case "$dir" in */.rusty-teams/answer|*/.rusty-teams/build|*/.rusty-teams/build/*) mkdir -p "$dir" || exit;; esac; cd "$dir" && shift && exec "$@""#;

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
pub struct RunPlan {
    pub run: Invocation,
    pub stop: Option<Invocation>,
    pub cleanup: Vec<PathBuf>,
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

fn expand_home(path: &str) -> String {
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

/// Turns installed servers off for one run. By the name of the program, because one that the user
/// added may not start with an option it does not know.
fn options_without(servers: &[String], profile: &AgentProfile) -> Vec<String> {
    let program = crate::action::program_name(&profile.command);
    let options = |name: &String| match program.as_str() {
        "claude" => vec![format!("--disallowedTools=mcp__{name}")],
        "copilot" => vec![format!("--disable-mcp-server={name}")],
        // Codex takes only a whole entry, and it may have none of this name.
        "codex" => vec![
            "-c".to_owned(),
            format!("mcp_servers.{name}={{url=\"http://127.0.0.1\",enabled=false}}"),
        ],
        _ => Vec::new(),
    };
    servers.iter().flat_map(options).collect()
}

fn opencode_config_json(endpoint: &McpEndpoint) -> String {
    serde_json::json!({
        "$schema": "https://opencode.ai/config.json",
        "mcp": {
            "servers": {
                "teams": {
                    "type": "remote",
                    "url": endpoint.url,
                    "enabled": true,
                    "oauth": false,
                    "headers": {"Authorization": format!("Bearer {}", endpoint.token)},
                }
            }
        }
    })
    .to_string()
}

fn write_config_file(
    directory: &Path,
    filename: &str,
    contents: &str,
) -> Result<PathBuf, InvocationError> {
    let to_error = |error: std::io::Error| InvocationError::McpConfig(error.to_string());
    std::fs::create_dir_all(directory).map_err(to_error)?;
    let path = directory.join(filename);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&path).map_err(to_error)?;
    #[cfg(unix)]
    file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))
        .map_err(to_error)?;
    std::io::Write::write_all(&mut file, contents.as_bytes()).map_err(to_error)?;
    Ok(path)
}

fn write_mcp_config(
    directory: &Path,
    session_id: &str,
    endpoint: &McpEndpoint,
) -> Result<PathBuf, InvocationError> {
    write_config_file(
        directory,
        &format!("mcp-{session_id}.json"),
        &mcp_config_json(endpoint),
    )
}

fn mcp_config_argument(flag: &str, path: &Path, environment: &Environment) -> String {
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

fn wsl_prefix(environment: &Environment) -> Vec<String> {
    match environment {
        Environment::Wsl {
            distro: Some(distro),
        } => vec!["-d".to_string(), distro.clone()],
        _ => Vec::new(),
    }
}

fn working_directory(profile: &AgentProfile, directory: &str) -> String {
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
    let values = Values {
        session_id: session_id.to_string(),
        agent: profile.id.clone(),
        prompt: never_an_option(prompt),
        cwd: working_dir.clone(),
        ..Values::default()
    };
    let raw_tokens: Vec<String> = split_command(&profile.command)
        .into_iter()
        .chain(split_command(action.extra_args_for(profile)))
        .collect();
    if raw_tokens.is_empty() {
        return Err(InvocationError::EmptyCommand);
    }
    let uses_prompt_placeholder = raw_tokens
        .iter()
        .any(|token| placeholders_in(token).iter().any(|name| name == "prompt"));
    let mut tokens = raw_tokens
        .iter()
        .map(|token| render(token, &values))
        .collect::<Result<Vec<_>, _>>()?;
    let mut cleanup = Vec::new();
    let mut env = Vec::new();
    tokens.extend(options_without(&action.servers_off, profile));
    if let Some(endpoint) = mcp
        && let Some(directory) = mcp_config_directory
    {
        if profile.output == crate::profile::OutputFormat::OpenCodeJsonl
            && profile.mcp_config_flag.is_empty()
        {
            let path = write_config_file(
                directory,
                &format!("mcp-opencode-{session_id}.json"),
                &opencode_config_json(endpoint),
            )?;
            let config_path = match profile.environment {
                Environment::Wsl { .. } if cfg!(windows) => wsl_path(&path.to_string_lossy()),
                _ => path.to_string_lossy().into_owned(),
            };
            env.push(("OPENCODE_CONFIG".to_string(), config_path));
            cleanup.push(path);
        } else if !profile.mcp_config_flag.is_empty() {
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
    }
    let stdin = (!uses_prompt_placeholder).then(|| prompt.to_string());

    match &profile.environment {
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
                cleanup,
            })
        }
        Environment::Wsl { .. } => {
            let mut args = wsl_prefix(&profile.environment);
            args.extend(
                ["-e", "sh", "-lc", WSL_SCRIPT, "sh"]
                    .into_iter()
                    .map(String::from),
            );
            args.push(working_dir);
            args.extend(tokens);
            if !env.is_empty() {
                let mut wslenv = std::env::var("WSLENV").unwrap_or_default();
                for (key, _) in &env {
                    if !wslenv.is_empty() {
                        wslenv.push(':');
                    }
                    wslenv.push_str(&format!("{key}/u"));
                }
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
                stop: Some(app_stop_invocation(&profile.environment, session_id)),
                cleanup,
            })
        }
    }
}

fn app_stop_invocation(environment: &Environment, session_id: &str) -> Invocation {
    let mut args = wsl_prefix(environment);
    args.extend(["-e", "sh", "-c", APP_STOP_SCRIPT, "sh", session_id].map(String::from));
    Invocation {
        program: WSL_PROGRAM.to_string(),
        args,
        cwd: None,
        stdin: None,
        env: Vec::new(),
    }
}

pub fn wsl_stop_invocation(environment: &Environment, session_id: &str) -> Option<Invocation> {
    (matches!(environment, Environment::Wsl { .. }) && is_plain_session_id(session_id))
        .then(|| app_stop_invocation(environment, session_id))
}

fn is_plain_session_id(session_id: &str) -> bool {
    !session_id.is_empty()
        && session_id
            .chars()
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '-' | '_'))
}

pub fn kill_process_invocation(process_id: u32, session_id: &str) -> Option<Invocation> {
    if !is_plain_session_id(session_id) {
        return None;
    }
    if cfg!(windows) {
        let script = format!(
            "$p = Get-CimInstance Win32_Process -Filter 'ProcessId={process_id}'; if ($p -and $p.CommandLine -like '*{session_id}*') {{ taskkill /PID {process_id} /T /F }}"
        );
        return Some(Invocation {
            program: "powershell".to_string(),
            args: ["-NoProfile", "-Command", &script]
                .map(String::from)
                .to_vec(),
            cwd: None,
            stdin: None,
            env: Vec::new(),
        });
    }
    Some(Invocation {
        program: "sh".to_string(),
        args: ["-c", KILL_SCRIPT, "sh", &process_id.to_string(), session_id]
            .map(String::from)
            .to_vec(),
        cwd: None,
        stdin: None,
        env: Vec::new(),
    })
}

pub fn supports_resume(profile: &AgentProfile) -> bool {
    profile.is_command()
        && (profile.command.contains(SESSION_FLAG)
            || profile.output == crate::profile::OutputFormat::OpenCodeJsonl)
}

pub fn uses_mcp(profile: &AgentProfile) -> bool {
    !profile.mcp_config_flag.is_empty()
        || profile.output == crate::profile::OutputFormat::OpenCodeJsonl
}

/// Whether a run of this agent can ask for a wake-up, which takes its own MCP token, and be
/// continued by it. A chat API gets a new request with the wake-up's own text instead.
pub fn can_be_woken(profile: &AgentProfile) -> bool {
    profile.is_chat() || (supports_resume(profile) && uses_mcp(profile))
}

pub fn resume_invocation(
    profile: &AgentProfile,
    action: &AgentAction,
    prompt: &str,
    session_id: &str,
    mcp: Option<&McpEndpoint>,
    mcp_config_directory: Option<&Path>,
) -> Result<RunPlan, InvocationError> {
    resume_with_flag(
        profile,
        action,
        prompt,
        session_id,
        RESUME_FLAG,
        mcp,
        mcp_config_directory,
    )
}

fn resume_with_flag(
    profile: &AgentProfile,
    action: &AgentAction,
    prompt: &str,
    session_id: &str,
    flag: &str,
    mcp: Option<&McpEndpoint>,
    mcp_config_directory: Option<&Path>,
) -> Result<RunPlan, InvocationError> {
    if !supports_resume(profile) {
        return Err(InvocationError::CannotResume);
    }
    if !is_plain_session_id(session_id) {
        return Err(InvocationError::InvalidSessionId);
    }
    let resuming_profile = AgentProfile {
        command: if profile.command.contains(SESSION_FLAG) {
            profile.command.replace(SESSION_FLAG, flag)
        } else if profile.output == crate::profile::OutputFormat::OpenCodeJsonl
            && !profile.command.contains(OPENCODE_SESSION_FLAG)
        {
            // Before the prompt with its quotes, else the option becomes a part of the prompt.
            let prompt = ["\"{prompt}\"", "'{prompt}'", "{prompt}"]
                .into_iter()
                .find(|prompt| profile.command.contains(prompt));
            match prompt {
                Some(prompt) => {
                    (profile.command).replace(prompt, &format!("{OPENCODE_SESSION_FLAG} {prompt}"))
                }
                None => format!("{} {OPENCODE_SESSION_FLAG}", profile.command),
            }
        } else {
            profile.command.clone()
        },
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
    let mut tokens = split_command(&profile.open_session_command)
        .iter()
        .map(|token| render(token, &values))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter();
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
        let expected_args: Vec<String> = [
            "-d",
            "Ubuntu",
            "-e",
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
                APP_STOP_SCRIPT,
                "sh",
                "sid-1"
            ]
            .map(String::from)
        );
    }

    #[test]
    fn prompt_placeholder_goes_in_args_without_stdin() {
        let profile = AgentProfile {
            command: "copilot -p {prompt}".to_owned(),
            ..AgentProfile::copilot_wsl()
        };
        let action = AgentAction::answer_this("copilot");
        let plan = build_invocation(&profile, &action, "a b\nc", "sid-2", None, None).unwrap();
        assert_eq!(plan.run.stdin, None);
        assert_eq!(plan.run.args[..2], ["-e".to_string(), "sh".to_string()]);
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
        let profile = AgentProfile {
            command: "copilot -p {prompt}".to_owned(),
            ..AgentProfile::copilot_wsl()
        };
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

    /// Also when the account of the run has its own server off.
    #[test]
    fn a_run_turns_the_servers_of_other_accounts_off() {
        let directory = tempfile::tempdir().unwrap();
        let action = AgentAction {
            servers_off: vec!["teams-work".to_owned()],
            ..AgentAction::default()
        };
        let own = endpoint();
        for mcp in [Some(&own), None] {
            let plan = |profile: AgentProfile| {
                build_invocation(&profile, &action, "p", "sid", mcp, Some(directory.path()))
                    .unwrap()
            };
            for (profile, option) in [
                (
                    AgentProfile::claude_host(),
                    "--disallowedTools=mcp__teams-work",
                ),
                (
                    AgentProfile::copilot_host(),
                    "--disable-mcp-server=teams-work",
                ),
                (
                    AgentProfile::codex_host(),
                    r#"mcp_servers.teams-work={url="http://127.0.0.1",enabled=false}"#,
                ),
            ] {
                let args = plan(profile).run.args;
                assert!(args.iter().any(|arg| arg == option), "{args:?}");
            }
            // An agent the user added, with an option of the same name.
            for flag in ["--mcp-config", "--additional-mcp-config", "-c"] {
                let own_agent = AgentProfile {
                    command: "my-agent".to_owned(),
                    mcp_config_flag: flag.to_owned(),
                    ..AgentProfile::default()
                };
                let args = plan(own_agent).run.args;
                assert!(
                    !args.iter().any(|arg| arg.contains("teams-work")),
                    "{args:?}"
                );
            }
        }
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
        let resumed = resume_invocation(&profile, &action, "", "first", None, None).unwrap();
        assert_ne!(first.run.cwd, second.run.cwd);
        assert_eq!(first.run.cwd, resumed.run.cwd);
        assert!(first.run.cwd.unwrap().ends_with(".rusty-teams/build/first"));
        let legacy = AgentAction::build_this(&profile.id);
        let resumed = resume_invocation(&profile, &legacy, "", "old", None, None).unwrap();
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
        let plan = resume_invocation(&profile, &action, "go on", "sid-9", None, None).unwrap();
        let expected_args: Vec<String> = [
            "-d",
            "Ubuntu",
            "-e",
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
                APP_STOP_SCRIPT,
                "sh",
                "sid-9"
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
    fn resume_rejects_a_session_id_that_is_not_plain() {
        let action = AgentAction::answer_this("claude");
        assert!(matches!(
            resume_invocation(
                &AgentProfile::claude_wsl(),
                &action,
                "x",
                "a b; rm",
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
    fn copilot_resumes_with_the_prompt_on_standard_input() {
        let action = AgentAction::answer_this("copilot");
        let plan = resume_invocation(
            &AgentProfile::copilot_wsl(),
            &action,
            "go on",
            "sid-7",
            None,
            None,
        )
        .unwrap();
        assert_eq!(plan.run.stdin.as_deref(), Some("go on"));
        assert!(
            plan.run
                .args
                .windows(2)
                .any(|pair| pair == ["--resume", "sid-7"])
        );
        assert!(!plan.run.args.contains(&"go on".to_string()));
    }

    #[test]
    fn kill_refuses_a_session_id_that_is_not_plain() {
        assert_eq!(kill_process_invocation(1, ""), None);
        assert_eq!(kill_process_invocation(1, "a'; rm -rf /; '"), None);
        assert_eq!(kill_process_invocation(1, "a b"), None);
    }

    #[cfg(windows)]
    #[test]
    fn kill_checks_the_command_line_before_taskkill() {
        let invocation = kill_process_invocation(4242, "abc-123").unwrap();
        assert_eq!(invocation.program, "powershell");
        assert_eq!(
            invocation.args[..2],
            ["-NoProfile", "-Command"].map(String::from)
        );
        let script = &invocation.args[2];
        assert!(script.contains("ProcessId=4242"));
        assert!(script.contains("-like '*abc-123*'"));
        assert!(script.contains("taskkill /PID 4242 /T /F"));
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
            std::process::Command::new("sh")
                .args(["-c", APP_STOP_SCRIPT, "sh", session_id])
                .status()
                .unwrap();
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
            let copilot_id = uuid::Uuid::new_v4().to_string();
            let mut copilot =
                spawn_agent_like(&["--output-format", "json", "--session-id", &copilot_id]);
            std::thread::sleep(std::time::Duration::from_millis(200));
            run_app_stop(&session);
            assert!(headless.wait().is_ok_and(|status| !status.success()));
            assert!(is_running(&mut fork));
            assert!(is_running(&mut terminal));
            run_app_stop(&fork_id);
            assert!(fork.wait().is_ok_and(|status| !status.success()));
            assert!(is_running(&mut copilot));
            run_app_stop(&copilot_id);
            assert!(copilot.wait().is_ok_and(|status| !status.success()));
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
            let invocation = kill_process_invocation(process_id, session_id).unwrap();
            std::process::Command::new(invocation.program)
                .args(invocation.args)
                .status()
                .unwrap();
        }

        #[test]
        fn kills_a_process_whose_command_line_has_the_session_id() {
            let mut child = spawn_sleeper("fake-session-1");
            run_kill(child.id(), "fake-session-1");
            let status = child.wait().unwrap();
            assert!(!status.success());
        }

        #[test]
        fn kills_what_the_agent_started_too() {
            use std::os::unix::process::CommandExt;
            let folder = tempfile::tempdir().unwrap();
            let mark = folder.path().join("child");
            let mut agent = std::process::Command::new("sh")
                .args([
                    "-c",
                    r#"sleep 30 </dev/null >/dev/null 2>&1 & echo $! >"$1.new"; mv "$1.new" "$1"; wait"#,
                    "fake-session-3",
                ])
                .arg(&mark)
                .process_group(0)
                .spawn()
                .unwrap();
            while !mark.exists() {
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            let child = std::fs::read_to_string(&mark).unwrap().trim().to_owned();
            run_kill(agent.id(), "fake-session-3");
            agent.wait().unwrap();
            let gone = (0..200).any(|_| {
                std::thread::sleep(std::time::Duration::from_millis(10));
                let state = std::process::Command::new("ps")
                    .args(["-o", "stat=", "-p", &child])
                    .output()
                    .unwrap();
                let state = String::from_utf8_lossy(&state.stdout).trim().to_owned();
                state.is_empty() || state.starts_with('Z')
            });
            assert!(gone);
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

    #[test]
    fn commands_without_a_resume_or_an_own_token_cannot_be_woken() {
        for profile in [
            AgentProfile::claude_wsl(),
            AgentProfile::claude_host(),
            AgentProfile::copilot_wsl(),
            AgentProfile::copilot_host(),
            AgentProfile::opencode_host(),
            AgentProfile::ollama(),
            AgentProfile::anthropic(),
        ] {
            assert!(can_be_woken(&profile), "{}", profile.id);
        }
        for profile in [
            AgentProfile::codex_host(),
            AgentProfile::cursor_host(),
            AgentProfile::agy_host(),
            AgentProfile::dsh_host(),
            AgentProfile::hermes_host(),
        ] {
            assert!(!can_be_woken(&profile), "{}", profile.id);
        }
        let mut without_own_token = AgentProfile::claude_host();
        without_own_token.mcp_config_flag.clear();
        assert!(!can_be_woken(&without_own_token));
    }

    #[test]
    fn a_command_without_the_session_flag_cannot_resume() {
        let mut profile = AgentProfile::claude_host();
        profile.command = "tool -p".to_string();
        let action = AgentAction::build_this("claude-host");
        assert!(!supports_resume(&profile));
        assert_eq!(
            resume_invocation(&profile, &action, "go on", "sid", None, None),
            Err(InvocationError::CannotResume)
        );
    }

    #[test]
    fn opencode_uses_per_run_config_env_without_leaking_token_and_supports_underscore_sessions() {
        let profile = AgentProfile::opencode_host();
        let action = AgentAction::build_this("opencode");
        let directory = tempfile::tempdir().unwrap();
        let endpoint = McpEndpoint {
            url: "http://127.0.0.1:4321/mcp".to_string(),
            token: "secret-tok".to_string(),
        };
        let plan = build_invocation(
            &profile,
            &action,
            "hello",
            "ses_abc_123",
            Some(&endpoint),
            Some(directory.path()),
        )
        .unwrap();

        assert_eq!(plan.run.program, "opencode");
        assert!(
            !plan
                .run
                .args
                .iter()
                .any(|arg| arg.contains("secret-tok") || arg == "--auto" || arg == "--session")
        );
        assert_eq!(plan.cleanup.len(), 1);
        let config_path = &plan.cleanup[0];
        assert!(plan.run.env.iter().any(
            |(key, value)| key == "OPENCODE_CONFIG" && value == &config_path.to_string_lossy()
        ));
        let written = std::fs::read_to_string(config_path).unwrap();
        assert!(written.contains("Bearer secret-tok"));
        assert!(written.contains("http://127.0.0.1:4321/mcp"));

        let resumed = resume_invocation(
            &profile,
            &action,
            "continue",
            "ses_abc_123",
            Some(&endpoint),
            Some(directory.path()),
        )
        .unwrap();
        assert!(resumed.run.args.contains(&"--session".to_string()));
        assert!(resumed.run.args.contains(&"ses_abc_123".to_string()));

        for command in [
            "opencode run --format json \"{prompt}\"",
            "opencode run --format json '{prompt}'",
            "opencode run --format json {prompt}",
        ] {
            let quoted = AgentProfile {
                command: command.to_owned(),
                ..AgentProfile::opencode_host()
            };
            let resumed =
                resume_invocation(&quoted, &action, "go on", "ses_1", None, None).unwrap();
            let args: Vec<&str> = resumed.run.args.iter().map(String::as_str).collect();
            assert_eq!(
                args,
                ["run", "--format", "json", "--session", "ses_1", "go on"],
                "{command}"
            );
        }
    }
}
