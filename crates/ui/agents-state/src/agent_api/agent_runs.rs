//! The agents and their runs for the `teams` command.

use gpui_kit::App;
use serde_json::{Value, json};

use crate::agents::runs::{AgentRun, RunState};
use crate::agents::runs_handle;

pub(super) fn agents(cx: &App) -> Value {
    let Some(runs) = runs_handle(cx) else {
        return json!([]);
    };
    let agents = runs.read(cx).settings().agents.iter();
    agents
        .map(|agent| json!({"id": agent.id, "name": agent.name}))
        .collect()
}

pub(super) fn runs(cx: &App) -> Value {
    let Some(runs) = runs_handle(cx) else {
        return json!([]);
    };
    let runs = runs.read(cx).recent(usize::MAX);
    runs.into_iter().map(described).collect()
}

pub(super) fn stop(run_id: u64, cx: &mut App) -> Value {
    let Some(runs) = runs_handle(cx) else {
        return Value::Null;
    };
    if !runs.read(cx).get(run_id).is_some_and(AgentRun::is_running) {
        return Value::Null;
    }
    runs.update(cx, |runs, cx| runs.stop(run_id, cx));
    json!(run_id.to_string())
}

fn described(run: &AgentRun) -> Value {
    let (state, error) = match &run.state {
        RunState::Running => ("running", None),
        RunState::Done => ("done", None),
        RunState::Failed { message, .. } => ("failed", Some(message)),
        RunState::Stopped => ("stopped", None),
    };
    let running = state == "running";
    json!({
        "id": run.id.to_string(),
        "agent": run.agent_name,
        "action": crate::agents::display_action_label(&run.action_label),
        "state": state,
        "conversation_id": run.conversation_id,
        "conversation": run.chat_title,
        "message_id": run.message_id,
        "started_at": run.started_at,
        "ended_at": run.ended_at,
        "step": running.then_some(&run.current_step),
        "error": error,
        "answer": (!run.final_text.is_empty()).then_some(&run.final_text),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents::fixtures::finished_run;

    #[test]
    fn a_run_says_how_it_ended_and_what_it_answered() {
        let done = AgentRun {
            final_text: "All green".to_owned(),
            ..finished_run(7)
        };
        let done = described(&done);
        assert_eq!((&done["id"], &done["state"]), (&json!("7"), &json!("done")));
        assert_eq!(done["answer"], "All green");
        assert!(done["step"].is_null() && done["error"].is_null());
        let failed = AgentRun {
            state: RunState::Failed {
                message: "exited 1".to_owned(),
                log: Vec::new(),
            },
            final_text: String::new(),
            ..finished_run(8)
        };
        let failed = described(&failed);
        assert_eq!(failed["error"], "exited 1");
        assert!(failed["answer"].is_null());
    }
}
