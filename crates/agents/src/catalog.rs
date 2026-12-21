use std::path::{Path, PathBuf};

use crate::profile::{AgentProfile, Environment};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CliHit {
    pub profile: AgentProfile,
    pub binary: PathBuf,
}

struct Template {
    names: &'static [&'static str],
    build: fn() -> AgentProfile,
    cursor: bool,
}

pub fn scan_clis() -> Vec<CliHit> {
    let templates = [
        Template {
            names: &["claude"],
            build: AgentProfile::claude_host,
            cursor: false,
        },
        Template {
            names: &["copilot"],
            build: AgentProfile::copilot_host,
            cursor: false,
        },
        Template {
            names: &["codex"],
            build: AgentProfile::codex_host,
            cursor: false,
        },
        Template {
            names: &["cursor-agent", "agent"],
            build: AgentProfile::cursor_host,
            cursor: true,
        },
        Template {
            names: &["agy"],
            build: AgentProfile::agy_host,
            cursor: false,
        },
    ];
    templates
        .into_iter()
        .filter_map(|template| {
            let binary = find_binary(template.names, template.cursor)?;
            let program = binary
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(template.names[0]);
            let mut profile = with_program((template.build)(), program);
            profile.environment = Environment::Host;
            Some(CliHit { profile, binary })
        })
        .collect()
}

/// A bare program name is looked up on `PATH` and in `~/.local/bin`.
/// A desktop session often omits the user bin directory, so `claude` and
/// `cursor-agent` exist for the shell but not for the app.
pub fn resolve_program(program: &str) -> Option<PathBuf> {
    let path = Path::new(program);
    if path.is_absolute() || program.contains('/') || program.contains('\\') {
        return path.is_file().then(|| path.to_path_buf());
    }
    for directory in candidate_dirs() {
        if let Some(found) = executable(&directory, program) {
            return Some(found);
        }
    }
    None
}

pub fn already_installed(existing: &[AgentProfile], hit: &AgentProfile) -> bool {
    let program = hit.command_program();
    existing.iter().any(|agent| {
        agent.is_command()
            && agent.environment == hit.environment
            && agent.command_program() == program
    })
}

fn with_program(mut profile: AgentProfile, program: &str) -> AgentProfile {
    let rest = profile.command.split_once(' ').map(|(_, rest)| rest);
    profile.command = match rest {
        Some(rest) => format!("{program} {rest}"),
        None => program.to_owned(),
    };
    profile
}

fn candidate_dirs() -> Vec<PathBuf> {
    user_path_dirs()
}

/// Where the user's tools live: the app's `PATH`, then what the user's login shell puts on
/// `PATH`, then the usual install folders. A Mac app opened from Finder or the Dock gets only
/// `/usr/bin:/bin:/usr/sbin:/sbin`, so a CLI installed with nvm, Homebrew or `~/.local/bin`
/// (and the `node` it needs) would otherwise be missing from the app although it works in the
/// terminal.
pub fn user_path_dirs() -> Vec<PathBuf> {
    static DIRS: std::sync::OnceLock<Vec<PathBuf>> = std::sync::OnceLock::new();
    DIRS.get_or_init(|| {
        let mut dirs: Vec<PathBuf> = Vec::new();
        let mut push = |directory: PathBuf| {
            if !directory.as_os_str().is_empty() && !dirs.contains(&directory) {
                dirs.push(directory);
            }
        };
        if let Some(path) = std::env::var_os("PATH") {
            std::env::split_paths(&path).for_each(&mut push);
        }
        #[cfg(unix)]
        login_shell_path().into_iter().for_each(&mut push);
        if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
            let home = PathBuf::from(home);
            for relative in [
                ".local/bin",
                ".claude/local",
                ".npm-global/bin",
                ".bun/bin",
                ".cargo/bin",
                ".volta/bin",
            ] {
                push(home.join(relative));
            }
        }
        #[cfg(target_os = "macos")]
        for fixed in ["/opt/homebrew/bin", "/usr/local/bin"] {
            push(PathBuf::from(fixed));
        }
        dirs
    })
    .clone()
}

/// Starts reading the login shell's `PATH` in the background, so the first CLI scan does not
/// wait for the shell to start.
pub fn warm_user_path() {
    let _ = std::thread::Builder::new()
        .name("user-path".into())
        .spawn(|| {
            user_path_dirs();
        });
}

/// `PATH` as an interactive login shell sees it (`~/.zprofile`, `~/.zshrc`, nvm and so on).
/// Gives up after a few seconds, so a slow shell never blocks the app.
#[cfg(unix)]
fn login_shell_path() -> Vec<PathBuf> {
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    const MARK: &str = "__RUSTY_TEAMS_PATH__";
    let shell = std::env::var_os("SHELL")
        .filter(|shell| Path::new(shell).is_file())
        .unwrap_or_else(|| "/bin/zsh".into());
    let Ok(mut child) = Command::new(shell)
        .args(["-ilc", &format!("printf '{MARK}%s{MARK}' \"$PATH\"")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return Vec::new();
    };
    let Some(mut stdout) = child.stdout.take() else {
        return Vec::new();
    };
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        text
    });
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => break,
            Ok(None) if started.elapsed() > Duration::from_secs(5) => {
                let _ = child.kill();
                let _ = child.wait();
                break;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    let text = reader.join().unwrap_or_default();
    text.split(MARK)
        .nth(1)
        .map(|path| std::env::split_paths(path).collect())
        .unwrap_or_default()
}

fn find_binary(names: &[&str], cursor: bool) -> Option<PathBuf> {
    for directory in candidate_dirs() {
        for name in names {
            if let Some(path) = executable(&directory, name) {
                if cursor && *name == "agent" && !looks_like_cursor(&path) {
                    continue;
                }
                return Some(path);
            }
        }
    }
    None
}

fn executable(directory: &Path, name: &str) -> Option<PathBuf> {
    ["", ".exe", ".cmd"].into_iter().find_map(|extension| {
        let path = directory.join(format!("{name}{extension}"));
        path.is_file().then_some(path)
    })
}

fn looks_like_cursor(path: &Path) -> bool {
    let linked = std::fs::read_link(path).unwrap_or_else(|_| path.to_path_buf());
    let text = format!("{} {}", path.display(), linked.display());
    text.contains("cursor-agent")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_wsl_claude_does_not_hide_the_host_binary() {
        let wsl = AgentProfile::claude_wsl();
        let host = AgentProfile::claude_host();
        assert!(!already_installed(&[wsl], &host));
        assert!(already_installed(&[host.clone()], &host));
    }

    #[test]
    fn an_absolute_program_is_used_and_a_missing_name_is_not() {
        let directory = std::env::temp_dir().join(format!("agents-resolve-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        std::fs::create_dir_all(&directory).unwrap();
        let binary = directory.join("claude");
        std::fs::write(&binary, b"").unwrap();
        assert_eq!(
            resolve_program(binary.to_str().unwrap()).as_deref(),
            Some(binary.as_path())
        );
        assert!(resolve_program("definitely-not-a-real-program").is_none());
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn the_program_token_is_replaced_and_the_rest_stays() {
        let profile = with_program(AgentProfile::cursor_host(), "cursor-agent");
        assert_eq!(
            profile.command,
            "cursor-agent -p --trust --approve-mcps {prompt}"
        );
    }
}
