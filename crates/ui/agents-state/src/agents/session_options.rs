use std::collections::HashSet;
use std::ffi::OsStr;
use std::path::{Component, Path, PathBuf, Prefix};

use agents::{DesktopSession, Environment, RunningSession};
use app_base::ui_locale::{tr, tr_with};
use chrono::{DateTime, Datelike, Local, Utc};
use mcp::install::{Homes, Location};

use super::message_context;
use super::runs::{AgentRun, InboxTarget, RunState};
use crate::agent_api::agent_homes;
use crate::app_state::AppState;
use crate::notice::truncated;

pub const SESSION_LIMIT: usize = 10;
const LABEL_CHARS: usize = 60;
const WEEK_DAYS: i64 = 7;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionOption {
    pub session_id: String,
    pub working_dir: String,
    pub label: String,
    pub meta: String,
    pub running: bool,
    pub inbox: Option<InboxTarget>,
}

pub fn relative_age(now: DateTime<Utc>, then: DateTime<Utc>) -> String {
    let age = now - then;
    if age.num_minutes() < 1 {
        tr("agent_run.age_now")
    } else if age.num_hours() < 1 {
        tr_with(
            "agent_run.age_minutes",
            &[("n", &age.num_minutes().to_string())],
        )
    } else if age.num_days() < 1 {
        tr_with(
            "agent_run.age_hours",
            &[("n", &age.num_hours().to_string())],
        )
    } else if age.num_days() < WEEK_DAYS {
        let weekday = then.with_timezone(&Local).weekday();
        crate::format::weekday_name(weekday, crate::format::WeekdayWidth::Short)
    } else {
        crate::format::day_month_label(then.with_timezone(&Local).date_naive())
    }
}

fn run_meta(run: &AgentRun, now: DateTime<Utc>) -> String {
    let age = relative_age(now, run.ended_at.unwrap_or(run.started_at));
    match run.state {
        RunState::Running => tr("agents.panel.running"),
        RunState::Done => tr_with("agent_run.meta_done", &[("age", age.as_str())]),
        RunState::Failed { .. } => tr_with("agent_run.meta_failed", &[("age", age.as_str())]),
        RunState::Stopped => tr_with("agent_run.meta_stopped", &[("age", age.as_str())]),
    }
}

pub fn run_options(runs: &[&AgentRun], state: &AppState, now: DateTime<Utc>) -> Vec<SessionOption> {
    let mut seen = HashSet::new();
    runs.iter()
        .filter(|run| {
            !run.session_id.is_empty()
                && (run.launched || run.sent_to.is_some())
                && seen.insert(run.session_id.clone())
        })
        .take(SESSION_LIMIT)
        .map(|run| {
            let message =
                message_context::message_line(state, &run.conversation_id, &run.message_id)
                    .unwrap_or_else(|| run.chat_title.clone());
            SessionOption {
                session_id: run.session_id.clone(),
                working_dir: run.working_dir.clone(),
                label: format!(
                    "{} - {}",
                    run.action_label,
                    truncated(&message, LABEL_CHARS)
                ),
                meta: run_meta(run, now),
                running: run.is_running(),
                // Without its folder, a send after the session ends would resume it under the
                // default Claude folder.
                inbox: run.session_folder_inbox().cloned(),
            }
        })
        .collect()
}

pub fn merged_options(
    desktop: &[DesktopSession],
    registries: &[Registry],
    known_session_ids: &HashSet<String>,
    now: DateTime<Utc>,
) -> Vec<SessionOption> {
    let mut seen = known_session_ids.clone();
    let mut entries: Vec<(SessionOption, i64)> = Vec::new();
    for (session, registry) in running_in(registries) {
        if !seen.insert(session.session_id.clone()) {
            continue;
        }
        let desktop_session = desktop
            .iter()
            .find(|candidate| candidate.session_id == session.session_id);
        let title = desktop_session
            .map(|candidate| candidate.title.clone())
            .filter(|title| !title.is_empty())
            .or_else(|| session.name.clone())
            .unwrap_or_else(|| session.session_id.clone());
        let working_dir = desktop_session
            .map(|candidate| candidate.working_dir.clone())
            .filter(|working_dir| !working_dir.is_empty())
            .unwrap_or_else(|| session.working_dir.clone());
        entries.push((
            SessionOption {
                session_id: session.session_id.clone(),
                working_dir,
                label: truncated(&title, LABEL_CHARS),
                meta: tr("agents.panel.running"),
                running: true,
                inbox: Some(registry.inbox(session)),
            },
            desktop_session.map_or(0, |candidate| candidate.last_activity_millis),
        ));
    }
    for session in desktop {
        if !seen.insert(session.session_id.clone()) {
            continue;
        }
        let activity = DateTime::<Utc>::from_timestamp_millis(session.last_activity_millis);
        entries.push((
            SessionOption {
                session_id: session.session_id.clone(),
                working_dir: session.working_dir.clone(),
                label: truncated(&session.title, LABEL_CHARS),
                meta: activity.map_or_else(
                    || tr("agent_run.idle"),
                    |activity| {
                        tr_with(
                            "agent_run.idle_age",
                            &[("age", relative_age(now, activity).as_str())],
                        )
                    },
                ),
                running: false,
                inbox: None,
            },
            session.last_activity_millis,
        ));
    }
    entries.sort_by(|left, right| {
        right
            .0
            .running
            .cmp(&left.0.running)
            .then(right.1.cmp(&left.1))
    });
    entries
        .into_iter()
        .take(SESSION_LIMIT)
        .map(|(option, _)| option)
        .collect()
}

fn pick_home<'a>(environment: &Environment, homes: &'a Homes) -> Option<&'a PathBuf> {
    homes
        .entries
        .iter()
        .find(|(location, _)| match (environment, location) {
            (Environment::Host, Location::Windows | Location::Native) => true,
            (
                Environment::Wsl {
                    distro: Some(wanted),
                },
                Location::Wsl { distro },
            ) => wanted == distro,
            (Environment::Wsl { distro: None }, Location::Wsl { .. }) => true,
            (Environment::Wsl { .. }, Location::Native) => true,
            _ => false,
        })
        .map(|(_, home)| home)
}

/// `.claude/sessions` first, then `<folder>/sessions` for each session folder of the settings.
/// `~` and relative folders start from the environment's home; a WSL agent's `/…` lands in its
/// distro, as joining a rooted path to `\\wsl.localhost\<distro>\…` keeps that prefix.
fn registry_dirs(
    environment: &Environment,
    homes: &Homes,
    session_folders: &[String],
) -> Vec<PathBuf> {
    let Some(home) = pick_home(environment, homes) else {
        return Vec::new();
    };
    let mut dirs = vec![home.join(".claude").join("sessions")];
    let folders = session_folders
        .iter()
        .map(|folder| folder.trim())
        .filter(|folder| !folder.is_empty());
    for folder in folders {
        // Delivery goes through the agent's distro, so its folders have to be in there.
        if matches!(environment, Environment::Wsl { .. }) && leaves_distro(Path::new(folder), home)
        {
            continue;
        }
        let folder = match folder.strip_prefix('~') {
            Some(rest) if rest.is_empty() || rest.starts_with(['/', '\\']) => {
                home.join(rest.trim_start_matches(['/', '\\']))
            }
            _ => home.join(folder),
        };
        let sessions_dir = folder.join("sessions");
        if !dirs.contains(&sessions_dir) {
            dirs.push(sessions_dir);
        }
    }
    dirs
}

/// Whether `folder` is a Windows path to anywhere but the WSL distro that `home` is in.
fn leaves_distro(folder: &Path, home: &Path) -> bool {
    matches!(folder.components().next(), Some(Component::Prefix(_)))
        && !wsl_distro(folder)
            .zip(wsl_distro(home))
            .is_some_and(|(folder, home)| folder.eq_ignore_ascii_case(home))
}

/// The distro of a `\\wsl.localhost\<distro>\…` path, or of the older `\\wsl$\<distro>\…`.
fn wsl_distro(path: &Path) -> Option<&OsStr> {
    let Component::Prefix(prefix) = path.components().next()? else {
        return None;
    };
    match prefix.kind() {
        Prefix::UNC(server, distro)
            if server.eq_ignore_ascii_case("wsl.localhost")
                || server.eq_ignore_ascii_case("wsl$") =>
        {
            Some(distro)
        }
        _ => None,
    }
}

fn desktop_dir() -> Option<PathBuf> {
    std::env::var_os("APPDATA").map(|appdata| PathBuf::from(appdata).join("Claude"))
}

/// The sessions running from one registry folder; a message to one of them needs that folder.
pub struct Registry {
    pub sessions_dir: PathBuf,
    pub running: Vec<RunningSession>,
    pub from_settings: bool,
}

impl Registry {
    fn inbox(&self, session: &RunningSession) -> InboxTarget {
        InboxTarget {
            session: session.clone(),
            sessions_dir: self.sessions_dir.clone(),
            in_session_folder: self.from_settings,
        }
    }
}

#[derive(Default)]
pub struct SessionLoad {
    pub desktop: Vec<DesktopSession>,
    pub registries: Vec<Registry>,
}

fn running_in(registries: &[Registry]) -> impl Iterator<Item = (&RunningSession, &Registry)> {
    registries.iter().flat_map(|registry| {
        registry
            .running
            .iter()
            .map(move |session| (session, registry))
    })
}

pub fn load_sessions(
    environment: &Environment,
    demo: bool,
    session_folders: &[String],
) -> SessionLoad {
    // The demo shows no real sessions: a typed folder could lead out of its home.
    let session_folders = if demo { &[] } else { session_folders };
    let sessions_dirs = registry_dirs(environment, &agent_homes(demo), session_folders);
    if sessions_dirs.is_empty() {
        return SessionLoad::default();
    }
    SessionLoad {
        desktop: if demo {
            Vec::new()
        } else {
            desktop_dir()
                .map(|directory| agents::desktop_sessions(&directory))
                .unwrap_or_default()
        },
        registries: sessions_dirs
            .into_iter()
            .enumerate()
            .map(|(index, sessions_dir)| Registry {
                running: agents::running_sessions(&sessions_dir),
                sessions_dir,
                from_settings: index > 0,
            })
            .collect(),
    }
}

pub fn attach_inboxes(options: &mut [SessionOption], load: &SessionLoad) {
    for option in options.iter_mut().filter(|option| !option.running) {
        if let Some((session, registry)) = running_in(&load.registries)
            .find(|(session, _)| session.session_id == option.session_id)
        {
            option.running = true;
            option.meta = tr("agents.panel.running");
            option.inbox = Some(registry.inbox(session));
        }
    }
}

pub fn default_wsl_distro(demo: bool) -> Option<String> {
    agent_homes(demo)
        .entries
        .into_iter()
        .find_map(|(location, _)| match location {
            Location::Wsl { distro } => Some(distro),
            _ => None,
        })
}

#[cfg(test)]
mod tests {
    use chrono::TimeZone;

    use super::*;

    #[test]
    fn relative_age_uses_minutes_hours_weekday_and_date() {
        let now = Utc.with_ymd_and_hms(2026, 10, 13, 12, 0, 0).unwrap();
        let ago = |seconds: i64| relative_age(now, now - chrono::Duration::seconds(seconds));
        assert_eq!(ago(20), "now");
        assert_eq!(ago(5 * 60), "5m");
        assert_eq!(ago(3 * 3600), "3h");
        assert_eq!(ago(2 * 86400).len(), 3);
        assert!(ago(10 * 86400).contains(char::is_whitespace));
    }

    #[test]
    fn runs_that_never_created_a_session_are_left_out() {
        let state = AppState::new(
            std::sync::Arc::new(store::Store::open_in_memory().unwrap()),
            crate::app_state::Mode::default(),
        );
        let mut created = crate::agents::fixtures::finished_run(1);
        created.launched = true;
        let mut never_started = crate::agents::fixtures::finished_run(2);
        never_started.launched = false;
        let mut sent = crate::agents::fixtures::finished_run(3);
        sent.launched = false;
        sent.sent_to = Some(crate::agents::runs::SessionTarget {
            session_id: sent.session_id.clone(),
            working_dir: "~".to_owned(),
            inbox: None,
        });
        let options = run_options(&[&created, &never_started, &sent], &state, Utc::now());
        let ids: Vec<&str> = options
            .iter()
            .map(|option| option.session_id.as_str())
            .collect();
        assert_eq!(ids, ["session-1", "session-3"]);
    }

    #[test]
    fn a_recent_session_keeps_its_folder_only_when_it_came_from_a_session_folder() {
        let state = AppState::new(
            std::sync::Arc::new(store::Store::open_in_memory().unwrap()),
            crate::app_state::Mode::default(),
        );
        let sent = |id: u64, sessions_dir: &str, in_session_folder: bool| {
            let mut run = crate::agents::fixtures::finished_run(id);
            run.launched = false;
            run.sent_to = Some(crate::agents::runs::SessionTarget {
                session_id: run.session_id.clone(),
                working_dir: "~".to_owned(),
                inbox: Some(crate::agents::runs::InboxTarget {
                    session: running(&run.session_id),
                    sessions_dir: PathBuf::from(sessions_dir),
                    in_session_folder,
                }),
            });
            run
        };
        let claude = sent(1, "/home/x/.claude/sessions", false);
        let work = sent(2, "/home/x/.claude-work/sessions", true);
        let options = run_options(&[&claude, &work], &state, Utc::now());
        assert_eq!(inbox_dir(&options[0]), None);
        assert_eq!(
            inbox_dir(&options[1]),
            Some(Path::new("/home/x/.claude-work/sessions"))
        );
    }

    #[test]
    fn the_home_matches_the_agent_environment() {
        let homes = Homes {
            entries: vec![
                (Location::Windows, PathBuf::from(r"C:\Users\dd")),
                (
                    Location::Wsl {
                        distro: "Ubuntu".to_owned(),
                    },
                    PathBuf::from(r"\\wsl.localhost\Ubuntu\home\daniel"),
                ),
            ],
        };
        let wsl = |distro: Option<&str>| Environment::Wsl {
            distro: distro.map(str::to_owned),
        };
        assert_eq!(
            pick_home(&Environment::Host, &homes),
            Some(&PathBuf::from(r"C:\Users\dd"))
        );
        assert!(pick_home(&wsl(None), &homes).is_some());
        assert!(pick_home(&wsl(Some("Ubuntu")), &homes).is_some());
        assert_eq!(pick_home(&wsl(Some("Debian")), &homes), None);
    }

    fn desktop(session_id: &str, last_activity_millis: i64) -> DesktopSession {
        DesktopSession {
            session_id: session_id.to_owned(),
            working_dir: format!("/srv/{session_id}"),
            title: format!("Title {session_id}"),
            last_activity_millis,
        }
    }

    fn running(session_id: &str) -> RunningSession {
        RunningSession {
            session_id: session_id.to_owned(),
            name: Some(format!("Name {session_id}")),
            working_dir: "/registry".to_owned(),
            socket_path: Some("/run/s.sock".to_owned()),
            process_id: 7,
        }
    }

    fn registry(sessions_dir: &str, running: Vec<RunningSession>) -> Registry {
        Registry {
            sessions_dir: PathBuf::from(sessions_dir),
            running,
            from_settings: false,
        }
    }

    fn ids(options: &[SessionOption]) -> Vec<&str> {
        options
            .iter()
            .map(|option| option.session_id.as_str())
            .collect()
    }

    fn inbox_dir(option: &SessionOption) -> Option<&Path> {
        option
            .inbox
            .as_ref()
            .map(|inbox| inbox.sessions_dir.as_path())
    }

    #[test]
    fn the_registries_are_claude_then_each_session_folder_of_the_settings() {
        let home = PathBuf::from("/home/x");
        let homes = Homes {
            entries: vec![(Location::Native, home.clone())],
        };
        let folders = [
            "~/.claude-work",
            " /srv/claude ",
            "",
            "~/.claude",
            "~/.claude-work",
            "profiles/b",
            "~//c",
        ]
        .map(str::to_owned);
        assert_eq!(
            registry_dirs(&Environment::Host, &homes, &folders),
            [
                home.join(".claude/sessions"),
                home.join(".claude-work/sessions"),
                PathBuf::from("/srv/claude/sessions"),
                home.join("profiles/b/sessions"),
                home.join("c/sessions"),
            ]
        );
        assert_eq!(
            registry_dirs(&Environment::Host, &homes, &[]),
            [home.join(".claude/sessions")]
        );
        let none = Homes {
            entries: Vec::new(),
        };
        assert!(registry_dirs(&Environment::Host, &none, &folders).is_empty());
    }

    #[test]
    fn a_running_session_keeps_the_registry_it_came_from() {
        let options = merged_options(
            &[],
            &[
                registry("/home/x/.claude/sessions", vec![running("default")]),
                Registry {
                    from_settings: true,
                    ..registry("/home/x/.claude-op/sessions", vec![running("op")])
                },
            ],
            &HashSet::new(),
            Utc::now(),
        );
        assert_eq!(ids(&options), ["default", "op"]);
        assert_eq!(
            inbox_dir(&options[0]),
            Some(Path::new("/home/x/.claude/sessions"))
        );
        assert_eq!(
            inbox_dir(&options[1]),
            Some(Path::new("/home/x/.claude-op/sessions"))
        );
        let in_session_folder: Vec<bool> = options
            .iter()
            .filter_map(|option| option.inbox.as_ref())
            .map(|inbox| inbox.in_session_folder)
            .collect();
        assert_eq!(in_session_folder, [false, true]);
    }

    #[cfg(windows)]
    #[test]
    fn a_linux_folder_of_a_wsl_agent_stays_in_its_distro() {
        let home = PathBuf::from(r"\\wsl.localhost\Ubuntu\home\x");
        let homes = Homes {
            entries: vec![(
                Location::Wsl {
                    distro: "Ubuntu".to_owned(),
                },
                home,
            )],
        };
        let wsl = Environment::Wsl {
            distro: Some("Ubuntu".to_owned()),
        };
        assert_eq!(
            registry_dirs(&wsl, &homes, &["/home/x/.claude-work".to_owned()])[1],
            PathBuf::from(r"\\wsl.localhost\Ubuntu\home\x\.claude-work\sessions")
        );
        let windows_folders = [
            r"\\wsl.localhost\Debian\home\x\.claude".to_owned(),
            r"C:\Users\x\.claude-work".to_owned(),
            r"\\wsl.localhost\Ubuntu\home\x\.claude-b".to_owned(),
            r"\\wsl$\ubuntu\home\x\.claude-c".to_owned(),
        ];
        assert_eq!(
            registry_dirs(&wsl, &homes, &windows_folders)[1..],
            [
                PathBuf::from(r"\\wsl.localhost\Ubuntu\home\x\.claude-b\sessions"),
                PathBuf::from(r"\\wsl$\ubuntu\home\x\.claude-c\sessions"),
            ]
        );
    }

    #[test]
    fn running_sessions_come_first_then_the_newest_activity() {
        let options = merged_options(
            &[
                desktop("old", 1_000),
                desktop("live", 500),
                desktop("new", 9_000),
            ],
            &[registry(
                "/sessions",
                vec![running("live"), running("registry-only")],
            )],
            &HashSet::new(),
            Utc::now(),
        );
        assert_eq!(ids(&options), ["live", "registry-only", "new", "old"]);
        assert!(options[0].running && options[0].inbox.is_some());
        assert_eq!(options[0].label, "Title live");
        assert_eq!(options[0].working_dir, "/srv/live");
        assert_eq!(options[1].label, "Name registry-only");
        assert_eq!(options[1].working_dir, "/registry");
        assert!(!options[2].running && options[2].inbox.is_none());
    }

    #[test]
    fn known_run_ids_are_excluded_and_the_limit_applies() {
        let sessions: Vec<DesktopSession> = (0..15)
            .map(|index| desktop(&format!("s{index}"), index))
            .collect();
        let known = HashSet::from(["s14".to_owned(), "live".to_owned()]);
        let options = merged_options(
            &sessions,
            &[registry("/sessions", vec![running("live")])],
            &known,
            Utc::now(),
        );
        assert_eq!(options.len(), SESSION_LIMIT);
        assert_eq!(options[0].session_id, "s13");
        assert!(!ids(&options).contains(&"live"));
    }

    #[test]
    fn a_session_known_to_the_registry_gets_an_inbox_on_a_run_option() {
        let option = |session_id: &str, running: bool| SessionOption {
            session_id: session_id.to_owned(),
            working_dir: "/repo".to_owned(),
            label: String::new(),
            meta: String::new(),
            running,
            inbox: None,
        };
        let mut options = vec![
            option("a", false),
            option("b", false),
            option("c", true),
            option("op", false),
        ];
        let load = SessionLoad {
            desktop: Vec::new(),
            registries: vec![
                registry("/sessions", vec![running("a"), running("c")]),
                registry("/op/sessions", vec![running("op")]),
            ],
        };
        attach_inboxes(&mut options, &load);
        let inboxes: Vec<Option<&Path>> = options.iter().map(inbox_dir).collect();
        assert_eq!(
            inboxes,
            [
                Some(Path::new("/sessions")),
                None,
                None,
                Some(Path::new("/op/sessions"))
            ]
        );
        assert!(options[0].running && options[3].running);
    }
}
