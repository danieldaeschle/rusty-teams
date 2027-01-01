//! Keeps the feature crates apart: an edit in one rebuilds every crate that depends on it.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

/// Below the features; every feature crate may use these.
const SHARED: &[&str] = &[
    "app-agents-state",
    "app-base",
    "app-call-model",
    "app-demo",
    "app-desktop",
    "app-state",
    "app-ui-kit",
    "app-widgets",
];

/// `app-base` is what every app crate builds on, so it knows nothing of Teams or of agents.
const NOT_IN_BASE: &[&str] = &[
    "agent-source",
    "agents",
    "browser",
    "calling",
    "chatsvc",
    "graph",
    "mcp",
    "session",
    "teams-core",
    "webview",
];

/// Each feature crate and the other feature crates it may use. The state crate of a feature is only
/// for the crates that show it: what everybody uses rebuilds everybody.
const FEATURES: &[(&str, &[&str])] = &[
    ("app-viewers", &[]),
    ("app-cards", &["app-viewers"]),
    ("app-people", &[]),
    ("app-agents", &[]),
    ("app-calendar", &["app-calendar-state", "app-people"]),
    ("app-calendar-state", &[]),
    ("app-composer", &["app-cards", "app-people", "app-viewers"]),
    (
        "app-conversation",
        &[
            "app-agents",
            "app-cards",
            "app-composer",
            "app-people",
            "app-viewers",
        ],
    ),
    (
        "app-call",
        &["app-conversation", "app-people", "app-viewers"],
    ),
    ("app-notify", &["app-calendar-state"]),
    ("app-sidebar", &["app-agents", "app-people"]),
    (
        "app-settings",
        &[
            "app-agents",
            "app-calendar-state",
            "app-notify",
            "app-people",
        ],
    ),
];

fn ui_folder() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../ui")
}

/// `app-call` lives in `crates/ui/call`.
fn crate_folder(name: &str) -> std::path::PathBuf {
    match name.strip_prefix("app-") {
        Some(folder) => ui_folder().join(folder),
        None => Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join(name),
    }
}

/// The `app-*` crates a manifest names, in any dependency table.
fn app_dependencies(name: &str) -> BTreeSet<String> {
    let mut found = dependencies(name);
    found.retain(|dependency| dependency.starts_with("app-"));
    found
}

fn dependencies(name: &str) -> BTreeSet<String> {
    let manifest = crate_folder(name).join("Cargo.toml");
    let text = fs::read_to_string(&manifest).expect("read manifest");
    let mut in_dependencies = false;
    let mut found = BTreeSet::new();
    for line in text.lines() {
        if line.starts_with('[') {
            in_dependencies = line.ends_with("dependencies]");
        } else if in_dependencies && line.starts_with(|first: char| first.is_ascii_lowercase()) {
            let end = line.find(['.', ' ', '=']).unwrap_or(line.len());
            found.insert(line[..end].to_owned());
        }
    }
    found
}

#[test]
fn feature_crates_use_only_the_listed_feature_crates() {
    let mut problems = Vec::new();
    for (name, allowed) in FEATURES {
        for dependency in app_dependencies(name) {
            if !SHARED.contains(&dependency.as_str()) && !allowed.contains(&dependency.as_str()) {
                problems.push(format!("{name} must not depend on {dependency}"));
            }
        }
    }
    for name in SHARED {
        for dependency in app_dependencies(name) {
            if !SHARED.contains(&dependency.as_str()) {
                problems.push(format!(
                    "{name} is below the features, not above {dependency}"
                ));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "move the shared part to app-widgets, or go through views/app_hooks.rs:\n{}",
        problems.join("\n")
    );
}

#[test]
fn the_base_knows_no_service() {
    let found: Vec<String> = dependencies("app-base")
        .into_iter()
        .filter(|dependency| {
            NOT_IN_BASE.contains(&dependency.as_str()) || dependency.starts_with("app-")
        })
        .collect();
    assert!(found.is_empty(), "app-base must not depend on {found:?}");
}

/// What lives directly in `crates/`, except `app`, also works without a window, so it does not build GPUI.
#[test]
fn only_the_app_crates_know_gpui() {
    let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut names: Vec<String> = fs::read_dir(folder)
        .expect("read crates directory")
        .map(|entry| entry.expect("directory entry"))
        .filter(|entry| entry.path().join("Cargo.toml").is_file())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name != "app")
        .collect();
    names.sort();
    assert!(names.iter().any(|name| name == "agent-source"));
    let problems: Vec<String> = names
        .iter()
        .flat_map(|name| {
            dependencies(name)
                .into_iter()
                .filter(|dependency| {
                    // `reqwest_client` is GPUI's under another name.
                    dependency.starts_with("gpui")
                        || dependency.starts_with("app-")
                        || dependency == "reqwest_client"
                })
                .map(move |dependency| format!("{name} must not depend on {dependency}"))
        })
        .collect();
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    assert!(
        !dependencies("agent-source").contains("calling"),
        "calling brings libwebrtc: ask the app through AppParts"
    );
}

/// A glob hides what a crate needs from the ones below it.
#[test]
fn no_crate_root_imports_a_whole_crate() {
    let mut globs = Vec::new();
    let folders = fs::read_dir(ui_folder())
        .expect("read ui directory")
        .map(|entry| entry.expect("directory entry").path())
        .chain([crate_folder("app")]);
    for folder in folders {
        for file in ["src/lib.rs", "src/main.rs", "src/views/mod.rs"] {
            let path = folder.join(file);
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            for line in text.lines() {
                let import = line
                    .trim_start_matches("pub ")
                    .trim_start_matches("pub(crate) ");
                if (import.starts_with("use state::*") || import.starts_with("use app_"))
                    && import.ends_with("::*;")
                {
                    globs.push(format!("{}: {line}", path.display()));
                }
            }
        }
    }
    assert!(
        globs.is_empty(),
        "name the modules instead:\n{}",
        globs.join("\n")
    );
}

#[test]
fn every_app_crate_has_a_layer() {
    let known: BTreeSet<&str> = SHARED
        .iter()
        .copied()
        .chain(FEATURES.iter().map(|(name, _)| *name))
        .chain(["app"])
        .collect();
    let unknown: Vec<String> = fs::read_dir(ui_folder())
        .expect("read crates directory")
        .map(|entry| entry.expect("directory entry"))
        .filter(|entry| entry.path().join("Cargo.toml").is_file())
        .map(|entry| format!("app-{}", entry.file_name().to_string_lossy()))
        .filter(|name| !known.contains(name.as_str()))
        .collect();
    assert!(
        unknown.is_empty(),
        "add these crates to a layer in crate_layers.rs: {unknown:?}"
    );
}
