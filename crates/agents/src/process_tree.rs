//! What a host agent started, so that it can be ended after the agent itself has exited.

use tokio::process::Child;

/// The processes a command from [`crate::runner::command_for`] started. The command can exit and
/// leave some of them running, and they keep its session and its working folder in use. Killing
/// the command's own process does not reach them once it is gone.
pub(crate) struct ProcessTree {
    #[cfg(unix)]
    group: Option<u32>,
    #[cfg(windows)]
    job: Option<job::Job>,
}

impl ProcessTree {
    /// Call it right after the spawn: on Windows a process started before that is not held.
    pub(crate) fn of(child: &Child) -> Self {
        Self {
            #[cfg(unix)]
            group: child.id(),
            #[cfg(windows)]
            job: job::Job::holding(child),
        }
    }

    /// Ends what is left. Call it once the command itself is gone and reaped. False when
    /// something may still run. Where nothing could be held, there is nothing to tell.
    pub(crate) async fn end(&self) -> bool {
        #[cfg(unix)]
        {
            let Some(group) = self.group else {
                return true;
            };
            let invocation = crate::Invocation {
                program: "sh".to_owned(),
                args: ["-c", END_GROUP, "sh", &group.to_string()]
                    .map(String::from)
                    .to_vec(),
                cwd: None,
                stdin: None,
            };
            crate::runner::run_stop_invocation_within(&invocation, END_GROUP_LIMIT).await
        }
        #[cfg(windows)]
        {
            self.job.as_ref().is_none_or(job::Job::end)
        }
    }
}

#[cfg(unix)]
const END_GROUP_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Kills the process group `$1` whose leader is gone, and waits until it is empty.
///
/// The system gives the leader's id to a new process only once the group is empty, so a process
/// that has the id now means nothing is left, and its group is not touched. `-s`, not `-9` or
/// `-0`: dash takes no `--` after those.
#[cfg(unix)]
const END_GROUP: &str = r#"kill -s 0 "$1" 2>/dev/null && exit 0
kill -s KILL -- "-$1" 2>/dev/null || exit 0
i=0
while kill -s 0 -- "-$1" 2>/dev/null; do
  i=$((i + 1))
  [ "$i" -gt 50 ] && exit 1
  sleep 0.1
done
exit 0"#;

#[cfg(windows)]
mod job {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, TerminateJobObject,
    };
    use windows::core::PCWSTR;

    /// A job object that holds a process and everything it starts. Closing it ends nothing.
    pub(super) struct Job(OwnedHandle);

    impl Job {
        pub(super) fn holding(child: &tokio::process::Child) -> Option<Self> {
            let process = HANDLE(child.raw_handle()?);
            // SAFETY: no attributes and no name are passed. The handle returned is a new one.
            let job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.ok()?;
            // SAFETY: `job` was just created and is owned by nothing else.
            let job = Self(unsafe { OwnedHandle::from_raw_handle(job.0) });
            // SAFETY: both handles are open: `job` is owned here, `child` owns `process`.
            unsafe { AssignProcessToJobObject(job.handle(), process) }.ok()?;
            Some(job)
        }

        pub(super) fn end(&self) -> bool {
            // SAFETY: the job handle is open for as long as `self` lives.
            unsafe { TerminateJobObject(self.handle(), 1) }.is_ok()
        }

        fn handle(&self) -> HANDLE {
            HANDLE(self.0.as_raw_handle())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::process::Stdio;
    use std::time::Duration;

    use super::*;
    use crate::Invocation;
    use crate::runner::command_for;

    /// A command that starts a long-running process, says its id and exits.
    fn leaves_one_behind() -> Invocation {
        #[cfg(unix)]
        let (program, args) = ("sh", vec!["-c", "sleep 300 >/dev/null 2>&1 & echo $!"]);
        #[cfg(windows)]
        let (program, args) = (
            "powershell",
            vec![
                "-NoProfile",
                "-Command",
                "(Start-Process -WindowStyle Hidden -PassThru ping -ArgumentList '-n','300','127.0.0.1').Id",
            ],
        );
        Invocation {
            program: program.to_owned(),
            args: args.into_iter().map(String::from).collect(),
            cwd: None,
            stdin: None,
        }
    }

    async fn runs(process_id: &str) -> bool {
        assert!(
            process_id
                .chars()
                .all(|character| character.is_ascii_digit())
        );
        #[cfg(unix)]
        let (program, script) = ("sh", format!("kill -s 0 {process_id}"));
        #[cfg(windows)]
        let (program, script) = (
            "powershell",
            format!(
                "if (Get-Process -Id {process_id} -ErrorAction SilentlyContinue) {{ exit 0 }} else {{ exit 1 }}"
            ),
        );
        #[cfg(unix)]
        let flags = ["-c"].as_slice();
        #[cfg(windows)]
        let flags = ["-NoProfile", "-Command"].as_slice();
        tokio::process::Command::new(program)
            .args(flags)
            .arg(script)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await
            .is_ok_and(|status| status.success())
    }

    #[tokio::test]
    async fn what_a_command_left_running_is_ended_after_it_exited() {
        let mut command = command_for(&leaves_one_behind());
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let child = command.spawn().expect("the command starts");
        let tree = ProcessTree::of(&child);
        #[cfg(windows)]
        assert!(tree.job.is_some(), "the command is held in a job");
        let output = tokio::time::timeout(Duration::from_secs(60), child.wait_with_output())
            .await
            .expect("the command exits")
            .expect("its output");
        let left = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        assert!(!left.is_empty(), "the command names what it left running");
        assert!(runs(&left).await, "it outlives the command");

        assert!(tree.end().await);

        for _ in 0..50 {
            if !runs(&left).await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("process {left} still runs");
    }
}
