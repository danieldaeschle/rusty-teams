use std::fs;
use std::path::{Path, PathBuf};

use percent_encoding::percent_decode_str;
use serde_json::Value;

use super::*;

fn fixture(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/install")
        .join(name);
    fs::read_to_string(path).unwrap()
}

fn endpoint(token: &str) -> McpEndpoint {
    McpEndpoint {
        url: "http://127.0.0.1:8765/mcp".to_string(),
        token: token.to_string(),
    }
}

fn homes_in(directory: &Path) -> Homes {
    Homes {
        entries: vec![(Location::Native, directory.to_path_buf())],
        incomplete: false,
    }
}

fn config(target: Target, directory: &Path) -> PathBuf {
    target.config_path(&Location::Native, directory)
}

fn seed(target: Target, directory: &Path, contents: &str) -> PathBuf {
    let path = config(target, directory);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(&path, contents).unwrap();
    path
}

/// Marks the agent as installed in the fake home: most targets with their config
/// directory, Claude Code with ~/.claude. Without one of these install() falls
/// back to the agent's binary on the host's PATH, and the test would depend on
/// what happens to be installed on the machine running it.
fn make_available(target: Target, home: &Path) {
    fs::create_dir_all(config(target, home).parent().unwrap()).unwrap();
    fs::create_dir_all(home.join(".claude")).unwrap();
}

fn backup_of(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap().to_os_string();
    name.push(".bak-rusty-teams");
    path.with_file_name(name)
}

#[test]
fn install_into_missing_file_creates_it() {
    for target in [
        Target::ClaudeCode,
        Target::Codex,
        Target::CopilotCli,
        Target::Cursor,
    ] {
        let directory = tempfile::tempdir().unwrap();
        let home = directory.path();
        make_available(target, home);
        let homes = homes_in(home);
        let report = install(target, SERVER_NAME, &endpoint("one"), &homes).unwrap();
        assert_eq!(report, InstallReport::Written(vec![Location::Native]));
        let state = status(target, SERVER_NAME, &endpoint("one"), &homes);
        assert_eq!(state.installed_at, vec![Location::Native]);
        assert!(!state.stale);
    }
}

#[test]
fn install_without_agent_is_not_available() {
    let directory = tempfile::tempdir().unwrap();
    let homes = Homes {
        entries: vec![(
            Location::Wsl {
                distro: "Ubuntu".to_string(),
            },
            directory.path().to_path_buf(),
        )],
        incomplete: false,
    };
    let result = install(Target::Cursor, SERVER_NAME, &endpoint("one"), &homes);
    assert!(matches!(
        result,
        Err(InstallError::NotAvailable(Target::Cursor))
    ));
    assert!(!status(Target::Cursor, SERVER_NAME, &endpoint("one"), &homes).available);
}

#[test]
fn install_json_keeps_unrelated_keys_and_order() {
    let directory = tempfile::tempdir().unwrap();
    let path = seed(
        Target::ClaudeCode,
        directory.path(),
        &fixture("claude_with_keys.json"),
    );
    install(
        Target::ClaudeCode,
        SERVER_NAME,
        &endpoint("one"),
        &homes_in(directory.path()),
    )
    .unwrap();
    let text = fs::read_to_string(&path).unwrap();
    let value: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(value["numStartups"], 12);
    assert_eq!(value["mcpServers"]["other"]["command"], "npx");
    assert_eq!(value["mcpServers"]["teams"]["type"], "http");
    assert_eq!(
        value["mcpServers"]["teams"]["headers"]["Authorization"],
        "Bearer one"
    );
    let num_startups = text.find("numStartups").unwrap();
    let theme = text.find("\"theme\"").unwrap();
    let servers = text.find("mcpServers").unwrap();
    let projects = text.find("projects").unwrap();
    assert!(num_startups < theme && theme < servers && servers < projects);
    assert!(text.find("\"other\"").unwrap() < text.find("\"teams\"").unwrap());
}

#[test]
fn install_toml_keeps_comments() {
    let directory = tempfile::tempdir().unwrap();
    let path = seed(
        Target::Codex,
        directory.path(),
        &fixture("codex_with_comments.toml"),
    );
    install(
        Target::Codex,
        SERVER_NAME,
        &endpoint("one"),
        &homes_in(directory.path()),
    )
    .unwrap();
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains("# my codex settings"));
    assert!(text.contains("model = \"gpt-5\"  # default model"));
    assert!(text.contains("[mcp_servers.teams]"));
    assert!(text.contains("tool_timeout_sec = 300"));
    assert!(text.contains("http_headers = { Authorization = \"Bearer one\" }"));
}

#[test]
fn install_twice_changes_nothing() {
    for target in [Target::ClaudeCode, Target::Codex, Target::CopilotCli] {
        let directory = tempfile::tempdir().unwrap();
        let fixture_name = match target {
            Target::Codex => "codex_with_comments.toml",
            _ => "claude_with_keys.json",
        };
        let path = seed(target, directory.path(), &fixture(fixture_name));
        let homes = homes_in(directory.path());
        install(target, SERVER_NAME, &endpoint("one"), &homes).unwrap();
        let first = fs::read_to_string(&path).unwrap();
        install(target, SERVER_NAME, &endpoint("one"), &homes).unwrap();
        assert_eq!(first, fs::read_to_string(&path).unwrap());
    }
}

#[test]
fn token_change_is_stale_until_reinstall() {
    for target in [Target::ClaudeCode, Target::Codex, Target::Cursor] {
        let directory = tempfile::tempdir().unwrap();
        let homes = homes_in(directory.path());
        make_available(target, directory.path());
        install(target, SERVER_NAME, &endpoint("one"), &homes).unwrap();
        assert!(status(target, SERVER_NAME, &endpoint("two"), &homes).stale);
        let results = reinstall_all(SERVER_NAME, &["one".into()], &endpoint("two"), &homes);
        assert!(results.iter().all(|(_, result)| result.is_ok()));
        let state = status(target, SERVER_NAME, &endpoint("two"), &homes);
        assert!(!state.stale);
        assert_eq!(state.installed_at, vec![Location::Native]);
    }
}

#[test]
fn uninstall_removes_only_teams() {
    let directory = tempfile::tempdir().unwrap();
    let homes = homes_in(directory.path());
    let json_path = seed(
        Target::ClaudeCode,
        directory.path(),
        &fixture("claude_with_keys.json"),
    );
    let toml_path = seed(
        Target::Codex,
        directory.path(),
        &fixture("codex_with_comments.toml"),
    );
    for target in [Target::ClaudeCode, Target::Codex] {
        install(target, SERVER_NAME, &endpoint("one"), &homes).unwrap();
        uninstall(target, SERVER_NAME, &homes).unwrap();
        assert!(
            status(target, SERVER_NAME, &endpoint("one"), &homes)
                .installed_at
                .is_empty()
        );
    }
    let value: Value = serde_json::from_str(&fs::read_to_string(&json_path).unwrap()).unwrap();
    assert_eq!(value["mcpServers"]["other"]["command"], "npx");
    assert!(value["mcpServers"].get("teams").is_none());
    let toml_text = fs::read_to_string(&toml_path).unwrap();
    assert!(toml_text.contains("[mcp_servers.other]"));
    assert!(toml_text.contains("# my codex settings"));
    assert!(!toml_text.contains("teams"));
}

#[test]
fn malformed_file_is_refused_and_untouched() {
    for (target, name) in [
        (Target::ClaudeCode, "malformed.json"),
        (Target::Codex, "malformed.toml"),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let original = fixture(name);
        let path = seed(target, directory.path(), &original);
        let homes = homes_in(directory.path());
        let result = install(target, SERVER_NAME, &endpoint("one"), &homes);
        assert!(matches!(result, Err(InstallError::Malformed { .. })));
        assert!(matches!(
            uninstall(target, SERVER_NAME, &homes),
            Err(InstallError::Malformed { .. })
        ));
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert!(!backup_of(&path).exists());
    }
}

#[test]
fn backup_is_created_once_with_original_content() {
    let directory = tempfile::tempdir().unwrap();
    let original = fixture("claude_with_keys.json");
    let path = seed(Target::ClaudeCode, directory.path(), &original);
    let homes = homes_in(directory.path());
    install(Target::ClaudeCode, SERVER_NAME, &endpoint("one"), &homes).unwrap();
    install(Target::ClaudeCode, SERVER_NAME, &endpoint("two"), &homes).unwrap();
    assert_eq!(fs::read_to_string(backup_of(&path)).unwrap(), original);
}

#[cfg(unix)]
fn sibling_of(path: &Path, prefix: &str, suffix: &str) -> PathBuf {
    let name = format!(
        "{prefix}{}{suffix}",
        path.file_name().unwrap().to_str().unwrap()
    );
    path.with_file_name(name)
}

#[cfg(unix)]
#[test]
fn install_does_not_write_through_a_planted_link() {
    let directory = tempfile::tempdir().unwrap();
    let path = seed(
        Target::ClaudeCode,
        directory.path(),
        &fixture("claude_with_keys.json"),
    );
    let sentinel = directory.path().join("sentinel");
    fs::write(&sentinel, "untouched").unwrap();
    let elsewhere = directory.path().join("elsewhere");
    std::os::unix::fs::symlink(&sentinel, sibling_of(&path, ".", ".rusty-teams.tmp")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, backup_of(&path)).unwrap();
    install(
        Target::ClaudeCode,
        SERVER_NAME,
        &endpoint("one"),
        &homes_in(directory.path()),
    )
    .unwrap();
    assert_eq!(fs::read_to_string(&sentinel).unwrap(), "untouched");
    assert!(!elsewhere.exists());
    assert!(fs::read_to_string(&path).unwrap().contains("one"));
}

#[cfg(unix)]
#[test]
fn install_makes_a_readable_config_private() {
    use std::os::unix::fs::PermissionsExt;
    let directory = tempfile::tempdir().unwrap();
    let path = seed(
        Target::ClaudeCode,
        directory.path(),
        &fixture("claude_with_keys.json"),
    );
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    install(
        Target::ClaudeCode,
        SERVER_NAME,
        &endpoint("one"),
        &homes_in(directory.path()),
    )
    .unwrap();
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&path), 0o600);
    assert_eq!(mode(&backup_of(&path)), 0o600);
}

#[test]
fn vscode_install_returns_deeplink_that_round_trips() {
    let directory = tempfile::tempdir().unwrap();
    let report = install(
        Target::VsCode,
        SERVER_NAME,
        &endpoint("tok en&1"),
        &homes_in(directory.path()),
    )
    .unwrap();
    let InstallReport::OpenUrl(url) = report else {
        panic!("expected a deeplink");
    };
    let encoded = url.strip_prefix("vscode:mcp/install?").unwrap();
    assert!(!encoded.contains(['{', '"', ' ', '&']));
    let decoded = percent_decode_str(encoded).decode_utf8().unwrap();
    let value: Value = serde_json::from_str(&decoded).unwrap();
    assert_eq!(value["name"], "teams");
    assert_eq!(value["type"], "http");
    assert_eq!(value["url"], "http://127.0.0.1:8765/mcp");
    assert_eq!(value["headers"]["Authorization"], "Bearer tok en&1");
}

#[test]
fn vscode_status_reads_servers_key() {
    let directory = tempfile::tempdir().unwrap();
    seed(
        Target::VsCode,
        directory.path(),
        r#"{"servers":{"teams":{"type":"http","url":"http://127.0.0.1:8765/mcp","headers":{"Authorization":"Bearer one"}}}}"#,
    );
    let state = status(
        Target::VsCode,
        SERVER_NAME,
        &endpoint("one"),
        &homes_in(directory.path()),
    );
    assert!(state.available);
    assert_eq!(state.installed_at, vec![Location::Native]);
    assert!(!state.stale);
}

#[test]
fn wsl_output_decodes_utf16_with_bom() {
    let text = "Ubuntu\r\ndocker-desktop\r\n";
    let mut bytes = vec![0xff, 0xfe];
    bytes.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
    assert_eq!(wsl::decode_output(&bytes), text);
    let without_bom: Vec<u8> = text.encode_utf16().flat_map(u16::to_le_bytes).collect();
    assert_eq!(wsl::decode_output(&without_bom), text);
    assert_eq!(wsl::decode_output(b"plain\n"), "plain\n");
}

#[test]
fn wsl_default_distro_skips_docker_and_markers() {
    assert_eq!(
        wsl::default_distro("docker-desktop\r\nUbuntu-24.04 (Default)\r\nDebian\r\n"),
        Some("Ubuntu-24.04".to_string())
    );
    assert_eq!(
        wsl::default_distro("Ubuntu\r\nDebian\r\n"),
        Some("Ubuntu".to_string())
    );
    assert_eq!(wsl::default_distro("\r\n"), None);
}

#[test]
fn wsl_unc_home_is_built_from_distro_and_linux_home() {
    assert_eq!(
        wsl::unc_home("Ubuntu", "/home/daniel\n").to_string_lossy(),
        "\\\\wsl.localhost\\Ubuntu\\home\\daniel"
    );
}

#[test]
fn wslconfig_mirrored_mode_is_detected() {
    assert!(wsl::wslconfig_is_mirrored(
        "[wsl2]\nmemory=8GB\nNetworkingMode = Mirrored\n"
    ));
    assert!(!wsl::wslconfig_is_mirrored("[wsl2]\nnetworkingMode=nat\n"));
    assert!(!wsl::wslconfig_is_mirrored(
        "[wsl2]\n# networkingMode=mirrored\n"
    ));
}

#[test]
fn an_entry_with_the_key_of_another_account_is_left_alone() {
    let directory = tempfile::tempdir().unwrap();
    let homes = homes_in(directory.path());
    for target in [Target::ClaudeCode, Target::Codex, Target::Cursor] {
        make_available(target, directory.path());
        install(target, SERVER_NAME, &endpoint("signed out"), &homes).unwrap();
        assert!(reinstall_all(SERVER_NAME, &["two".into()], &endpoint("three"), &homes).is_empty());
        assert!(!status(target, SERVER_NAME, &endpoint("signed out"), &homes).stale);
    }
}

#[test]
fn the_server_of_another_account_stands_beside_the_first_one() {
    const OTHER: &str = "teams-account-2";
    let directory = tempfile::tempdir().unwrap();
    let homes = homes_in(directory.path());
    for target in [Target::ClaudeCode, Target::Codex, Target::Cursor] {
        make_available(target, directory.path());
        install(target, SERVER_NAME, &endpoint("one"), &homes).unwrap();
        install(target, OTHER, &endpoint("two"), &homes).unwrap();
        assert!(!status(target, SERVER_NAME, &endpoint("one"), &homes).stale);
        assert!(!status(target, OTHER, &endpoint("two"), &homes).stale);
    }
    // A new key of one account leaves the entry of the other one alone.
    reinstall_all(OTHER, &["two".into()], &endpoint("three"), &homes);
    for target in [Target::ClaudeCode, Target::Codex, Target::Cursor] {
        assert!(!status(target, SERVER_NAME, &endpoint("one"), &homes).stale);
        assert!(!status(target, OTHER, &endpoint("three"), &homes).stale);
        uninstall(target, OTHER, &homes).unwrap();
        let left = |name, token| status(target, name, &endpoint(token), &homes).installed_at;
        assert!(left(OTHER, "three").is_empty());
        assert!(!left(SERVER_NAME, "one").is_empty());
    }
}

#[test]
fn an_entry_under_the_plain_name_moves_to_the_name_of_its_account() {
    const OTHER: &str = "teams-account-2";
    let directory = tempfile::tempdir().unwrap();
    let homes = homes_in(directory.path());
    for target in [Target::ClaudeCode, Target::Codex, Target::Cursor] {
        make_available(target, directory.path());
        install(target, SERVER_NAME, &endpoint("two"), &homes).unwrap();
        let own = ["one".to_owned(), "two".to_owned()];
        let results = reinstall_all(OTHER, &own, &endpoint("three"), &homes);
        assert_eq!(results.len(), 1);
        assert!(results[0].1.is_ok());
        let state = |name| status(target, name, &endpoint("three"), &homes);
        assert!(state(SERVER_NAME).installed_at.is_empty());
        assert_eq!(state(OTHER).installed_at, [Location::Native]);
        assert!(!state(OTHER).stale);
    }
}

#[test]
fn accounts_that_write_one_config_at_once_lose_no_entry() {
    const ACCOUNTS: usize = 8;
    let directory = tempfile::tempdir().unwrap();
    let homes = homes_in(directory.path());
    for target in [Target::ClaudeCode, Target::Codex] {
        make_available(target, directory.path());
        let start = std::sync::Barrier::new(ACCOUNTS);
        std::thread::scope(|scope| {
            for account in 0..ACCOUNTS {
                let (start, homes) = (&start, &homes);
                scope.spawn(move || {
                    let name = format!("teams-{account}");
                    start.wait();
                    for _ in 0..10 {
                        install(target, &name, &endpoint(&name), homes).unwrap();
                        uninstall(target, &name, homes).unwrap();
                        install(target, &name, &endpoint(&name), homes).unwrap();
                    }
                });
            }
        });
        for account in 0..ACCOUNTS {
            let name = format!("teams-{account}");
            let state = status(target, &name, &endpoint(&name), &homes);
            assert_eq!(state.installed_at, [Location::Native], "{target:?} {name}");
            assert!(!state.stale);
        }
    }
}

#[test]
fn a_broken_config_counts_only_when_it_names_the_key() {
    let directory = tempfile::tempdir().unwrap();
    let homes = homes_in(directory.path());
    let update = || reinstall_all(SERVER_NAME, &["own-key".into()], &endpoint("new"), &homes);
    seed(Target::Codex, directory.path(), "not [ valid");
    assert!(update().is_empty());
    seed(Target::Codex, directory.path(), "not [ valid own-key");
    let results = update();
    assert_eq!(results.len(), 1);
    assert!(matches!(results[0].1, Err(InstallError::Malformed { .. })));
}

#[test]
fn an_entry_written_during_a_move_stays() {
    const OTHER: &str = "teams-account-2";
    let directory = tempfile::tempdir().unwrap();
    let homes = homes_in(directory.path());
    let target = Target::Codex;
    make_available(target, directory.path());
    for _ in 0..50 {
        install(target, SERVER_NAME, &endpoint("two"), &homes).unwrap();
        let start = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                start.wait();
                reinstall_all(OTHER, &["two".into()], &endpoint("two"), &homes);
            });
            scope.spawn(|| {
                start.wait();
                install(target, SERVER_NAME, &endpoint("one"), &homes).unwrap();
            });
        });
        let state = status(target, SERVER_NAME, &endpoint("one"), &homes);
        assert_eq!(state.installed_at, [Location::Native]);
        assert!(!state.stale);
    }
}

#[test]
fn a_moved_codex_entry_keeps_what_the_user_added() {
    let directory = tempfile::tempdir().unwrap();
    let homes = homes_in(directory.path());
    make_available(Target::Codex, directory.path());
    install(Target::Codex, SERVER_NAME, &endpoint("two"), &homes).unwrap();
    let path = config(Target::Codex, directory.path());
    let added = "enabled_tools = [\"list_chats\"]\n";
    let key = "http_headers = { ";
    let text = fs::read_to_string(&path).unwrap();
    let head = "[mcp_servers.teams]\n";
    assert!(text.contains(head));
    assert!(text.contains(key), "{text}");
    let text = text.replace(head, &format!("{head}{added}"));
    let text = text.replace(key, &format!("{key}X-Own = \"kept\", "));
    fs::write(&path, text).unwrap();

    let results = reinstall_all("teams-other", &["two".into()], &endpoint("new"), &homes);
    assert!(results.len() == 1 && results[0].1.is_ok());
    let text = fs::read_to_string(&path).unwrap();
    assert!(text.contains(added), "{text}");
    assert!(text.contains("X-Own = \"kept\""), "{text}");
    assert!(!text.contains(head), "{text}");
    assert!(!status(Target::Codex, "teams-other", &endpoint("new"), &homes).stale);
}

#[test]
fn the_registry_tells_whether_wsl_has_a_distro() {
    let line = |name: &str| {
        format!("HKEY_CURRENT_USER\\Lxss\\{{1}}\r\n    DistributionName    REG_SZ    {name}\r\n")
    };
    assert!(wsl::lists_a_distro(&line("Ubuntu")));
    assert!(!wsl::lists_a_distro(&line("docker-desktop")));
    assert!(!wsl::lists_a_distro(""));
}

#[test]
fn a_moved_json_entry_keeps_what_the_user_added() {
    let directory = tempfile::tempdir().unwrap();
    let homes = homes_in(directory.path());
    for target in [Target::ClaudeCode, Target::CopilotCli, Target::Cursor] {
        make_available(target, directory.path());
        install(target, SERVER_NAME, &endpoint("two"), &homes).unwrap();
        let path = config(target, directory.path());
        let mut json: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        json["mcpServers"][SERVER_NAME]["tools"] = serde_json::json!(["read_messages"]);
        json["mcpServers"][SERVER_NAME]["headers"]["X-Own"] = "kept".into();
        fs::write(&path, json.to_string()).unwrap();

        reinstall_all("teams-other", &["two".into()], &endpoint("new"), &homes);
        let json: Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        let moved = &json["mcpServers"]["teams-other"];
        assert_eq!(moved["tools"], serde_json::json!(["read_messages"]));
        assert_eq!(moved["headers"]["X-Own"], "kept");
        assert!(json["mcpServers"].get(SERVER_NAME).is_none());
        assert!(!status(target, "teams-other", &endpoint("new"), &homes).stale);
    }
}
