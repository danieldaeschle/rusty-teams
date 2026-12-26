use std::time::Duration;

use agents::{AgentBackend, AgentProfile};
use chrono::{TimeZone, Utc};
use gpui_kit::App;

use super::runs::{AgentRun, RunState};

pub fn finished_run(id: u64) -> AgentRun {
    AgentRun {
        id,
        action_id: "answer-this".to_owned(),
        action_label: "Answer this".to_owned(),
        agent_id: "claude".to_owned(),
        agent_name: "Claude Code".to_owned(),
        conversation_id: "19:chat".to_owned(),
        message_id: format!("m{id}"),
        chat_title: "Ops".to_owned(),
        sender_name: "Ada".to_owned(),
        session_id: format!("session-{id}"),
        working_dir: "~".to_owned(),
        extra: String::new(),
        state: RunState::Done,
        current_step: "Done".to_owned(),
        steps: vec![(Duration::from_secs(3), "Read a.rs".to_owned())],
        final_text: "ok".to_owned(),
        started_at: Utc.with_ymd_and_hms(2026, 10, 1, 9, 0, 0).unwrap(),
        ended_at: Some(Utc.with_ymd_and_hms(2026, 10, 1, 9, 1, 0).unwrap()),
        expanded: false,
        dismissed: false,
        process_id: None,
        process_identity: None,
        pending_prompt: None,
        sent_to: None,
        launch_session_id: None,
        api_destination: None,
        launched_as: None,
        native_session_id: None,
        unconfirmed_stop: false,
        stop_left: None,
        failed_by_stop: false,
        ended_with: None,
        renamed_from: Vec::new(),
        ended_wakeup: None,
        while_unread: Default::default(),
        stop_asked: false,
        unaccepted_prompt: None,
        pending_revisions: Vec::new(),
        launched: true,
    }
}

/// Chooses the user's own chat agent for "Write with", or Copilot again.
pub fn write_with_test_agent(own: bool, cx: &mut App) {
    let mut agent = AgentProfile::ollama();
    agent.backend = AgentBackend::OpenAi {
        base_url: "http://127.0.0.1:11434/v1".to_owned(),
        model: "demo".to_owned(),
        api_key: String::new(),
    };
    super::runs_handle(cx).unwrap().update(cx, |runs, cx| {
        runs.update_settings(
            |settings| {
                settings.write_with = if own { agent.id.clone() } else { String::new() };
                settings.agents.retain(|known| known.id != agent.id);
                settings.agents.push(agent);
            },
            cx,
        )
    });
}
