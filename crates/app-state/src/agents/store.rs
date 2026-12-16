use std::sync::Mutex;

use agents::{AgentSettings, SETTINGS_KEY};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use store::Store;

use super::runs::AgentRun;

const RUNS_KEY: &str = "agents.runs";
const PANEL_SESSIONS_KEY: &str = "agents.panel_sessions";
pub const RUNS_HISTORY_LIMIT: usize = 50;
pub const PANEL_SESSIONS_LIMIT: usize = 50;
pub const PANEL_TURNS_LIMIT: usize = 50;

static PANEL_SESSIONS_LOCK: Mutex<()> = Mutex::new(());

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedPanelTurn {
    pub prompt: String,
    pub answer: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedPanelSession {
    pub conversation_id: String,
    pub agent_id: String,
    pub session_id: Option<String>,
    #[serde(default)]
    pub context_sent: bool,
    pub turns: Vec<SavedPanelTurn>,
    pub updated_at: DateTime<Utc>,
}

pub fn load_panel_sessions(store: &Store) -> Vec<SavedPanelSession> {
    store
        .meta(PANEL_SESSIONS_KEY)
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

pub fn save_panel_sessions(store: &Store, sessions: &[SavedPanelSession]) {
    let mut trimmed: Vec<SavedPanelSession> = sessions
        .iter()
        .cloned()
        .map(|mut session| {
            if session.turns.len() > PANEL_TURNS_LIMIT {
                let drop_count = session.turns.len() - PANEL_TURNS_LIMIT;
                session.turns.drain(..drop_count);
            }
            session
        })
        .collect();
    trimmed.sort_by(|left, right| right.updated_at.cmp(&left.updated_at));
    trimmed.truncate(PANEL_SESSIONS_LIMIT);
    if let Ok(json) = serde_json::to_string(&trimmed) {
        let _ = store.set_meta(PANEL_SESSIONS_KEY, &json);
    }
}

pub fn find_panel_session(
    store: &Store,
    conversation_id: &str,
    agent_id: &str,
) -> Option<SavedPanelSession> {
    load_panel_sessions(store)
        .into_iter()
        .find(|session| session.conversation_id == conversation_id && session.agent_id == agent_id)
}

pub fn upsert_panel_session(store: &Store, updated: SavedPanelSession) {
    let _guard = PANEL_SESSIONS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut sessions = load_panel_sessions(store);
    sessions.retain(|session| {
        !(session.conversation_id == updated.conversation_id
            && session.agent_id == updated.agent_id)
    });
    sessions.push(updated);
    save_panel_sessions(store, &sessions);
}

pub fn delete_panel_session(store: &Store, conversation_id: &str, agent_id: &str) {
    let _guard = PANEL_SESSIONS_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut sessions = load_panel_sessions(store);
    let before = sessions.len();
    sessions.retain(|session| {
        !(session.conversation_id == conversation_id && session.agent_id == agent_id)
    });
    if sessions.len() != before {
        save_panel_sessions(store, &sessions);
    }
}

pub fn load_settings(store: &Store) -> AgentSettings {
    store
        .meta(SETTINGS_KEY)
        .ok()
        .flatten()
        .and_then(|json| AgentSettings::from_json(&json).ok())
        .unwrap_or_default()
}

pub fn save_settings(store: &Store, settings: &AgentSettings) {
    let _ = store.set_meta(SETTINGS_KEY, &settings.to_json());
}

pub fn load_runs(store: &Store) -> Vec<AgentRun> {
    store
        .meta(RUNS_KEY)
        .ok()
        .flatten()
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default()
}

pub fn save_runs(store: &Store, runs: &[AgentRun]) {
    let finished = runs.iter().filter(|run| run.is_finished()).count();
    let mut skipped = finished.saturating_sub(RUNS_HISTORY_LIMIT);
    let kept: Vec<&AgentRun> = runs
        .iter()
        .filter(|run| {
            if skipped > 0 && run.is_finished() {
                skipped -= 1;
                return false;
            }
            true
        })
        .collect();
    if let Ok(json) = serde_json::to_string(&kept) {
        let _ = store.set_meta(RUNS_KEY, &json);
    }
}

#[cfg(test)]
mod tests {
    use agents::AgentAction;

    use super::*;
    use crate::agents::fixtures::finished_run;

    #[test]
    fn settings_round_trip_and_default_when_missing() {
        let store = Store::open_in_memory().unwrap();
        assert_eq!(load_settings(&store), AgentSettings::default());
        let mut settings = AgentSettings::default();
        settings.actions.push(AgentAction::build_this("copilot"));
        settings.actions[0].label = "Ask".to_owned();
        save_settings(&store, &settings);
        assert_eq!(load_settings(&store), settings);
    }

    #[test]
    fn broken_settings_json_falls_back_to_defaults() {
        let store = Store::open_in_memory().unwrap();
        store.set_meta(SETTINGS_KEY, "{not json").unwrap();
        assert_eq!(load_settings(&store), AgentSettings::default());
    }

    #[test]
    fn runs_round_trip_and_keep_the_last_fifty_finished() {
        let store = Store::open_in_memory().unwrap();
        assert!(load_runs(&store).is_empty());
        let runs: Vec<AgentRun> = (0..60).map(finished_run).collect();
        save_runs(&store, &runs);
        let loaded = load_runs(&store);
        assert_eq!(loaded.len(), RUNS_HISTORY_LIMIT);
        assert_eq!(loaded[0].id, 10);
        assert_eq!(loaded[49], runs[59]);
    }

    #[test]
    fn running_runs_are_persisted_and_load_as_interrupted() {
        let store = Store::open_in_memory().unwrap();
        let mut running = finished_run(1);
        running.state = crate::agents::runs::RunState::Running;
        running.ended_at = None;
        save_runs(&store, &[running, finished_run(2)]);
        let stored = load_runs(&store);
        assert_eq!(stored.len(), 2);
        assert!(stored[0].is_running());
    }

    #[test]
    fn panel_sessions_round_trip_upsert_cap_and_delete() {
        let store = Store::open_in_memory().unwrap();
        assert!(find_panel_session(&store, "chat-1", "claude").is_none());

        let first = SavedPanelSession {
            conversation_id: "chat-1".to_owned(),
            agent_id: "claude".to_owned(),
            session_id: Some("sid-1".to_owned()),
            context_sent: true,
            turns: vec![SavedPanelTurn {
                prompt: "Summarize".to_owned(),
                answer: "Done".to_owned(),
            }],
            updated_at: Utc::now(),
        };
        upsert_panel_session(&store, first.clone());
        assert_eq!(
            find_panel_session(&store, "chat-1", "claude"),
            Some(first.clone())
        );

        let mut updated = first;
        updated.turns.push(SavedPanelTurn {
            prompt: "Follow up".to_owned(),
            answer: "More".to_owned(),
        });
        upsert_panel_session(&store, updated.clone());
        assert_eq!(
            find_panel_session(&store, "chat-1", "claude")
                .unwrap()
                .turns
                .len(),
            2
        );

        delete_panel_session(&store, "chat-1", "claude");
        assert!(find_panel_session(&store, "chat-1", "claude").is_none());
    }
}
