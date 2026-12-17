use std::time::Duration;

use agents::{AgentSettings, Invocation};

use super::runs::AgentRun;
use crate::runtime;

/// How long the second attempt of a stop may take: a distro or PowerShell may still be starting.
const RETRY_TIMEOUT: Duration = Duration::from_secs(30);

/// The command that ends the process `run` started, whatever became of its agent since: inside
/// the distro for a WSL launch, by process id otherwise. `None` when there is nothing to stop.
pub fn launch_stop(settings: &AgentSettings, run: &AgentRun) -> Option<Invocation> {
    let launch_id = run.launch_session_id.as_ref().unwrap_or(&run.session_id);
    let in_distro = match &run.launched_as {
        Some(launched) => {
            agents::wsl_run_stop_invocation(&launched.environment, launched.acp, launch_id)
        }
        // Saved before launches were recorded: a CLI run of the agent it names.
        None => settings
            .agents
            .iter()
            .find(|agent| agent.id == run.agent_id)
            .and_then(|agent| {
                agents::wsl_run_stop_invocation(&agent.environment, false, launch_id)
            }),
    };
    in_distro.or_else(|| {
        run.process_id
            .and_then(|process_id| agents::kill_process_invocation(process_id, launch_id))
    })
}

/// True when the stop, if one is needed, confirmed that the process is gone.
pub async fn execute(stop: Option<Invocation>) -> bool {
    let Some(stop) = stop else {
        return true;
    };
    runtime::spawn(async move {
        agents::run_stop_invocation(&stop).await
            || agents::run_stop_invocation_within(&stop, RETRY_TIMEOUT).await
    })
    .await
    .unwrap_or(false)
}
