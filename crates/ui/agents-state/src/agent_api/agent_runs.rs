//! The agents and their runs for the `teams` command.

use gpui_kit::{App, Entity};
use serde_json::{Value, json};

use crate::agents::runs::{AgentRun, AgentRunsEvent, RunState, StartRequest};
use crate::agents::runs_handle;
use crate::app_state::{AppState, selection_for_or_store};

pub(super) fn agents(cx: &App) -> Value {
    let Some(runs) = runs_handle(cx) else {
        return json!([]);
    };
    let settings = runs.read(cx).settings();
    let actions = |agent_id: &str| -> Value {
        let of_agent = (settings.actions.iter()).filter(|action| action.agent_id == agent_id);
        of_agent
            .map(|action| {
                let title = crate::agents::display_action_label(&action.label);
                json!({"id": action.id, "title": title})
            })
            .collect()
    };
    let agents = settings.agents.iter();
    agents
        .map(|agent| json!({"id": agent.id, "name": agent.name, "actions": actions(&agent.id)}))
        .collect()
}

/// Shows the message and the start dialog for it. Nothing runs before the user starts it there.
pub(super) fn ask_to_run(app: &Entity<AppState>, request: StartRequest, cx: &mut App) -> Value {
    let Some(runs) = runs_handle(cx) else {
        return Value::Null;
    };
    let actions = &runs.read(cx).settings().actions;
    if !actions.iter().any(|action| action.id == request.action_id) {
        return Value::Null;
    }
    app.update(cx, |state, cx| {
        let selection =
            selection_for_or_store(&state.sidebar, &state.store, &request.conversation_id);
        if let Some(selection) = selection {
            state.open_message(selection, request.message_id.clone(), cx);
        }
    });
    runs.update(cx, |_, cx| cx.emit(AgentRunsEvent::StartRequested(request)));
    json!("opened")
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
