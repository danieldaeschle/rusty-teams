use std::time::{Duration, SystemTime};

use agents::{AgentSettings, LeftRunning, ProcessStop};

use super::runs::AgentRun;
use crate::runtime;

/// How long the second attempt of a stop helper may take: a distro may still be starting.
const RETRY_TIMEOUT: Duration = Duration::from_secs(30);

/// The command that ends the process `run` started, whatever became of its agent since: inside
/// the distro for a WSL launch, by process id otherwise. `None` when there is nothing to stop.
pub fn launch_stop(settings: &AgentSettings, run: &AgentRun) -> Option<ProcessStop> {
    let launch_id = run.launch_session_id.as_ref().unwrap_or(&run.session_id);
    let in_distro = match &run.launched_as {
        Some(launched) => {
            let marker = launched.launch_marker.as_deref().unwrap_or(launch_id);
            agents::wsl_run_stop_invocation(&launched.environment, true, marker)
        }
        // Saved before launches were recorded and tagged: a CLI run of the agent it names.
        None => settings
            .agents
            .iter()
            .find(|agent| agent.id == run.agent_id)
            .and_then(|agent| {
                agents::wsl_run_stop_invocation(&agent.environment, false, launch_id)
            }),
    };
    in_distro.map(ProcessStop::Helper).or_else(|| {
        let mark = match &run.process_identity {
            Some(identity) => agents::ProcessMark::Identity(identity),
            // A recorded launch whose start was not told: the app ended while it was looked up,
            // or the system could not tell it. Nothing shows that the process with that id is
            // this one, and not every command line names the session (an ACP one never does).
            None if run.launched_as.is_some() => agents::ProcessMark::Unknown,
            // Saved before launches were recorded: a CLI run, found by the session on its command
            // line as before.
            None => agents::ProcessMark::SessionId(launch_id),
        };
        // Set before each launch, so nothing the process started is older.
        let since = Some(run.started_at.into());
        run.process_id
            .and_then(|process_id| agents::kill_process_started_since(process_id, mark, since))
            .map(|stop| {
                let launched = run.launched_as.as_ref().and_then(|launched| launched.at);
                let stop = stop.after(left_by_last_stop(run));
                match launched {
                    Some(at) => stop.launched(at.into()),
                    None => stop,
                }
            })
    })
}

/// What the last stop of `run` left. One that failed and did not say, as in a record of an earlier
/// version, may have left anything the process started until the run ended.
fn left_by_last_stop(run: &AgentRun) -> LeftRunning {
    match &run.stop_left {
        Some(left) => left.clone(),
        None if run.unconfirmed_stop => {
            LeftRunning::unseen(run.ended_at.map_or_else(SystemTime::now, SystemTime::from))
        }
        None => LeftRunning::default(),
    }
}

/// `Ok` when the stop, if one is needed, confirmed that the process is gone, otherwise what the
/// next one has to know.
pub async fn execute(stop: Option<ProcessStop>) -> Result<(), LeftRunning> {
    let Some(stop) = stop else {
        return Ok(());
    };
    runtime::spawn(async move { stop.run(RETRY_TIMEOUT).await })
        .await
        // It broke off, so nothing tells what it did.
        .unwrap_or_else(|_| Err(LeftRunning::unseen(SystemTime::now())))
}

#[cfg(test)]
mod tests {
    use agents::ProcessMark;

    use super::super::fixtures::finished_run;
    use super::super::runs::LaunchedAs;
    use super::*;

    #[test]
    fn a_stop_that_failed_without_a_word_left_what_nothing_can_find() {
        let mut run = finished_run(1);
        assert_eq!(left_by_last_stop(&run), LeftRunning::default());
        // Saved before that was recorded.
        run.unconfirmed_stop = true;
        let mut json = serde_json::to_value(&run).unwrap();
        json.as_object_mut().unwrap().remove("stop_left").unwrap();
        let run: AgentRun = serde_json::from_value(json).unwrap();
        let unseen = LeftRunning::unseen(run.ended_at.unwrap().into());
        assert_eq!(left_by_last_stop(&run), unseen);
        // Marked at the start of the app: its first stop is still to come.
        let run = AgentRun {
            stop_left: Some(LeftRunning::default()),
            ..run
        };
        assert_eq!(left_by_last_stop(&run), LeftRunning::default());
    }

    #[test]
    fn a_process_on_this_computer_is_known_by_its_start() {
        // Without the run's agent, which would tell whether an old record ran in WSL.
        let settings = AgentSettings {
            agents: Vec::new(),
            ..AgentSettings::default()
        };
        let stop_of = |run: &AgentRun| launch_stop(&settings, run);
        let mut run = finished_run(1);
        let since = Some(run.started_at.into());
        let expected = |mark| agents::kill_process_started_since(42, mark, since);
        assert_eq!(stop_of(&run), None);
        run.process_id = Some(42);
        // A CLI run saved before the start was recorded: its command line names the session.
        assert_eq!(
            stop_of(&run),
            expected(ProcessMark::SessionId(&run.session_id))
        );
        // The command line of an ACP run never does: such a stop must not pass as confirmed.
        run.launched_as = Some(LaunchedAs {
            environment: agents::Environment::Host,
            acp: true,
            teams_mcp: false,
            destination: None,
            launch_marker: None,
            at: None,
        });
        assert_eq!(stop_of(&run), expected(ProcessMark::Unknown));
        run.process_identity = Some("123".to_owned());
        assert_eq!(stop_of(&run), expected(ProcessMark::Identity("123")));
        // A CLI launch saved with its id but not yet its start, as when the app ended while that
        // was looked up: the id alone kills nothing, and the stop holds while a process has it.
        run.process_identity = None;
        run.launched_as = Some(LaunchedAs {
            environment: agents::Environment::Host,
            acp: false,
            teams_mcp: false,
            destination: None,
            launch_marker: None,
            at: None,
        });
        assert_eq!(stop_of(&run), expected(ProcessMark::Unknown));

        // A WSL launch with a distinct per-launch marker stops only that marker, never the
        // session id (so stopping a continuation never sweeps an earlier successful Build).
        let wsl = agents::Environment::Wsl {
            distro: Some("Ubuntu".to_owned()),
        };
        run.launched_as = Some(LaunchedAs {
            environment: wsl.clone(),
            acp: false,
            teams_mcp: true,
            destination: None,
            launch_marker: Some("launch-marker-2".to_owned()),
            at: None,
        });
        assert_eq!(
            stop_of(&run),
            agents::wsl_run_stop_invocation(&wsl, true, "launch-marker-2").map(ProcessStop::Helper)
        );
    }
}
