mod deeplink;
mod entry;
mod error;
mod file;
mod json_file;
mod toml_file;
mod wsl;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use crate::McpEndpoint;
pub use entry::SERVER_NAME;
use entry::ServerEntry;
pub use error::InstallError;

/// Each change reads a config and writes it as a whole, and several accounts can do that at once.
fn one_change_at_a_time() -> MutexGuard<'static, ()> {
    static CHANGE: Mutex<()> = Mutex::new(());
    CHANGE.lock().unwrap_or_else(|error| error.into_inner())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Target {
    ClaudeCode,
    Codex,
    CopilotCli,
    VsCode,
    Cursor,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Location {
    Windows,
    Wsl { distro: String },
    Native,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstallState {
    pub target: Target,
    pub available: bool,
    pub installed_at: Vec<Location>,
    pub stale: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallReport {
    Written(Vec<Location>),
    OpenUrl(String),
}

#[derive(Debug, Clone, Default)]
pub struct Homes {
    pub entries: Vec<(Location, PathBuf)>,
    /// WSL is there but did not tell its home, so the configs in it are unknown.
    pub incomplete: bool,
}

impl Homes {
    pub fn detect() -> Homes {
        let mut entries = Vec::new();
        #[cfg_attr(not(windows), allow(unused_mut))]
        let mut incomplete = false;
        #[cfg(windows)]
        {
            if let Some(profile) = std::env::var_os("USERPROFILE") {
                entries.push((Location::Windows, PathBuf::from(profile)));
            }
            match wsl::default_home() {
                Some((distro, home)) => entries.push((Location::Wsl { distro }, home)),
                None => incomplete = wsl::has_distro(),
            }
        }
        #[cfg(not(windows))]
        if let Some(home) = std::env::var_os("HOME") {
            entries.push((Location::Native, PathBuf::from(home)));
        }
        Homes {
            entries,
            incomplete,
        }
    }
}

#[cfg(windows)]
pub fn wsl_reachable(port: u16) -> Option<bool> {
    wsl::reachable(port)
}

#[cfg(not(windows))]
pub fn wsl_reachable(_port: u16) -> Option<bool> {
    None
}

enum Format {
    Json { container: &'static str },
    Toml,
}

impl Target {
    pub const ALL: [Target; 5] = [
        Target::ClaudeCode,
        Target::Codex,
        Target::CopilotCli,
        Target::VsCode,
        Target::Cursor,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Target::ClaudeCode => "Claude Code",
            Target::Codex => "Codex CLI",
            Target::CopilotCli => "Copilot CLI",
            Target::VsCode => "VS Code",
            Target::Cursor => "Cursor",
        }
    }

    pub fn config_hint(self) -> &'static str {
        match self {
            Target::ClaudeCode => "~/.claude.json",
            Target::Codex => "~/.codex/config.toml",
            Target::CopilotCli => "~/.copilot/mcp-config.json",
            Target::VsCode => "Code/User/mcp.json",
            Target::Cursor => "~/.cursor/mcp.json",
        }
    }

    fn format(self) -> Format {
        match self {
            Target::Codex => Format::Toml,
            Target::VsCode => Format::Json {
                container: "servers",
            },
            _ => Format::Json {
                container: "mcpServers",
            },
        }
    }

    fn config_path(self, location: &Location, home: &Path) -> PathBuf {
        match self {
            Target::ClaudeCode => home.join(".claude.json"),
            Target::Codex => home.join(".codex").join("config.toml"),
            Target::CopilotCli => home.join(".copilot").join("mcp-config.json"),
            Target::Cursor => home.join(".cursor").join("mcp.json"),
            Target::VsCode => {
                let base = match location {
                    Location::Windows => home.join("AppData").join("Roaming"),
                    Location::Native if cfg!(target_os = "macos") => {
                        home.join("Library").join("Application Support")
                    }
                    _ => home.join(".config"),
                };
                base.join("Code").join("User").join("mcp.json")
            }
        }
    }

    fn marker_paths(self, location: &Location, home: &Path) -> Vec<PathBuf> {
        let config = self.config_path(location, home);
        let mut markers = vec![config.clone()];
        match self {
            Target::ClaudeCode => markers.push(home.join(".claude")),
            _ => markers.extend(config.parent().map(Path::to_path_buf)),
        }
        markers
    }

    fn binary_names(self) -> &'static [&'static str] {
        match self {
            Target::ClaudeCode => &["claude"],
            Target::Codex => &["codex"],
            Target::CopilotCli => &["copilot"],
            Target::VsCode => &["code"],
            Target::Cursor => &["cursor", "cursor-agent"],
        }
    }

    fn is_available_in(self, location: &Location, home: &Path) -> bool {
        self.marker_paths(location, home)
            .iter()
            .any(|path| path.exists())
            || matches!(location, Location::Windows | Location::Native)
                && self.binary_names().iter().any(|name| binary_on_path(name))
    }

    fn json_entry(self, entry: &ServerEntry) -> serde_json::Value {
        match self {
            Target::ClaudeCode | Target::VsCode => entry.to_json(true, false),
            Target::CopilotCli => entry.to_json(true, true),
            _ => entry.to_json(false, false),
        }
    }

    fn read_entry(self, path: &Path, name: &str) -> Result<Option<ServerEntry>, InstallError> {
        match self.format() {
            Format::Json { container } => json_file::read_entry(path, container, name),
            Format::Toml => toml_file::read_entry(path, name),
        }
    }

    fn write_entry(self, path: &Path, name: &str, entry: &ServerEntry) -> Result<(), InstallError> {
        match self.format() {
            Format::Json { container } => {
                json_file::upsert(path, container, name, &self.json_entry(entry))
            }
            Format::Toml => toml_file::upsert(path, name, entry),
        }
    }

    /// Gives the entry `from` the name `to` and the content of `entry`.
    fn move_entry(
        self,
        path: &Path,
        from: &str,
        to: &str,
        entry: &ServerEntry,
    ) -> Result<(), InstallError> {
        match self.format() {
            Format::Json { container } => {
                json_file::rename(path, container, (from, to), &self.json_entry(entry))
            }
            Format::Toml => toml_file::rename(path, from, to, entry),
        }
    }

    fn remove_entry(self, path: &Path, name: &str) -> Result<(), InstallError> {
        match self.format() {
            Format::Json { container } => json_file::remove(path, container, name),
            Format::Toml => toml_file::remove(path, name),
        }
    }
}

fn binary_on_path(name: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|directory| {
        ["", ".exe", ".cmd"]
            .iter()
            .any(|extension| directory.join(format!("{name}{extension}")).is_file())
    })
}

/// `name` is the server's name in the config, [`SERVER_NAME`] or the one of another account.
pub fn status(target: Target, name: &str, endpoint: &McpEndpoint, homes: &Homes) -> InstallState {
    let expected = ServerEntry::expected(endpoint);
    let mut state = InstallState {
        target,
        available: false,
        installed_at: Vec::new(),
        stale: false,
    };
    for (location, home) in &homes.entries {
        state.available |= target.is_available_in(location, home);
        let path = target.config_path(location, home);
        if let Ok(Some(found)) = target.read_entry(&path, name) {
            state.stale |= found != expected;
            state.installed_at.push(location.clone());
        }
    }
    state
}

pub fn install(
    target: Target,
    name: &str,
    endpoint: &McpEndpoint,
    homes: &Homes,
) -> Result<InstallReport, InstallError> {
    let entry = ServerEntry::expected(endpoint);
    if target == Target::VsCode {
        return Ok(InstallReport::OpenUrl(deeplink::vscode(name, &entry)));
    }
    let mut written = Vec::new();
    for (location, home) in &homes.entries {
        if !target.is_available_in(location, home) {
            continue;
        }
        let _turn = one_change_at_a_time();
        target.write_entry(&target.config_path(location, home), name, &entry)?;
        written.push(location.clone());
    }
    if written.is_empty() {
        return Err(InstallError::NotAvailable(target));
    }
    Ok(InstallReport::Written(written))
}

pub fn uninstall(target: Target, name: &str, homes: &Homes) -> Result<(), InstallError> {
    for (location, home) in &homes.entries {
        let path = target.config_path(location, home);
        let _turn = one_change_at_a_time();
        target.remove_entry(&path, name)?;
    }
    Ok(())
}

/// Whether a config that is no valid JSON or TOML names one of the keys. One that cannot be read at
/// all could.
fn may_hold(path: &Path, tokens: &[String]) -> bool {
    std::fs::read(path).map_or(true, |bytes| {
        let text = String::from_utf8_lossy(&bytes);
        tokens.iter().any(|token| text.contains(token.as_str()))
    })
}

/// Writes a new address or key into the entries that hold one of `own_tokens`. An entry of this name
/// with another key is not this account's: it can be left from one that signed out. An entry from
/// when the account had the plain name gets the present one.
pub fn reinstall_all(
    name: &str,
    own_tokens: &[String],
    endpoint: &McpEndpoint,
    homes: &Homes,
) -> Vec<(Target, Result<(), InstallError>)> {
    let entry = ServerEntry::expected(endpoint);
    let own: Vec<String> = (own_tokens.iter())
        .map(|token| entry::authorization(token))
        .collect();
    let names = [name, SERVER_NAME];
    let names = if name == SERVER_NAME {
        &names[..1]
    } else {
        &names[..]
    };
    let mut results = Vec::new();
    for target in Target::ALL {
        for (location, home) in &homes.entries {
            let path = target.config_path(location, home);
            // Until the end of a move, or it could remove what another account wrote meanwhile.
            let _turn = one_change_at_a_time();
            for found_name in names {
                match target.read_entry(&path, found_name) {
                    Ok(Some(found)) if own.contains(&found.authorization) => {}
                    Ok(_) => continue,
                    Err(error) => {
                        if may_hold(&path, own_tokens) {
                            results.push((target, Err(error)));
                        }
                        break;
                    }
                }
                let result = if *found_name == name {
                    target.write_entry(&path, name, &entry)
                } else {
                    target.move_entry(&path, found_name, name, &entry)
                };
                results.push((target, result));
            }
        }
    }
    results
}
