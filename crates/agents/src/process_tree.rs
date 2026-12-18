//! What a host agent started, so that it can be ended after the agent itself has exited.

use tokio::process::Child;

/// The processes a command from [`crate::runner::command_for`] started. The command can exit and
/// leave some of them running, and they keep its session and its working folder in use. Killing
/// the command's own process does not reach them once it is gone.
///
/// Not reached: a process that left on purpose, with a session of its own (`setsid`) on Linux and
/// macOS. On Windows nothing leaves the job.
pub(crate) struct ProcessTree {
    #[cfg(unix)]
    group: Option<u32>,
    #[cfg(windows)]
    job: job::Held,
}

impl ProcessTree {
    /// Call it right after the spawn: on Windows a process started before that is not held.
    ///
    /// `ends_with_app`: what is held does not outlive this app (Windows only). Without it a
    /// later start of the app could not find what a command left behind after it exited, and
    /// would open its session beside that. Elsewhere the process group is still known then
    /// (`kill_process_invocation`).
    pub(crate) fn of(child: &Child, ends_with_app: bool) -> Self {
        #[cfg(unix)]
        let _ = ends_with_app;
        Self {
            #[cfg(unix)]
            group: child.id(),
            #[cfg(windows)]
            job: job::Held::of(child, ends_with_app),
        }
    }

    /// Ends what is left. Call it once the command itself is gone and reaped. False when
    /// something may still run, or when that cannot be told.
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
            // Twice, like the stop inside a WSL distribution: a "no" is kept for good.
            crate::runner::run_stop_invocation_within(&invocation, END_GROUP_LIMIT).await
                || crate::runner::run_stop_invocation_within(&invocation, END_GROUP_LIMIT).await
        }
        #[cfg(windows)]
        {
            self.job.end()
        }
    }
}

#[cfg(unix)]
const END_GROUP_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Kills the process group `$1` whose leader is gone, and waits until nothing of it runs.
///
/// The system gives the leader's id to a new process only once the group is empty, so a process
/// that has the id now means nothing is left, and its group is not touched. `-s`, not `-9` or
/// `-0`: dash takes no `--` after those.
///
/// What is left is read from `ps`, not from a signal to the group: a signal also reaches a
/// process that has ended and was not collected yet, which no kill removes, and it reaches none
/// that belongs to another user (one started with `sudo`), which would read as an empty group.
/// Only without a usable `ps` is the signal asked.
#[cfg(unix)]
const END_GROUP: &str = r#"left() {
  list=$(ps -A -o pgid= -o stat= 2>/dev/null)
  if [ -z "$list" ]; then
    kill -s 0 -- "-$1" 2>/dev/null
    return
  fi
  while read -r group state; do
    [ "$group" = "$1" ] || continue
    case "$state" in
      Z*) ;;
      *) return 0 ;;
    esac
  done <<LIST
$list
LIST
  return 1
}
if kill -s 0 "$1" 2>/dev/null || ps -p "$1" >/dev/null 2>&1; then exit 0; fi
kill -s KILL -- "-$1" 2>/dev/null
i=0
while left "$1"; do
  i=$((i + 1))
  [ "$i" -gt 50 ] && exit 1
  sleep 0.1
done
exit 0"#;

#[cfg(windows)]
mod job {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};

    use windows::Win32::Foundation::{HANDLE, WAIT_OBJECT_0};
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
        SetInformationJobObject, TerminateJobObject,
    };
    use windows::Win32::System::Threading::WaitForSingleObject;
    use windows::core::PCWSTR;

    /// What became of the try to hold a process.
    pub(super) enum Held {
        Job(Job),
        /// The process had ended before it could be held: so soon it started nothing.
        Nothing,
        /// It runs and is not held: what it starts cannot be found once it is gone.
        Unknown,
    }

    impl Held {
        pub(super) fn of(child: &tokio::process::Child, ends_with_app: bool) -> Self {
            let Some(process) = child.raw_handle().map(HANDLE) else {
                // Collected already.
                return Self::Nothing;
            };
            match Job::holding(process, ends_with_app) {
                Some(job) => Self::Job(job),
                // SAFETY: `child` owns `process`, which is open.
                None if unsafe { WaitForSingleObject(process, 0) } == WAIT_OBJECT_0 => {
                    Self::Nothing
                }
                None => Self::Unknown,
            }
        }

        pub(super) fn end(&self) -> bool {
            match self {
                Self::Job(job) => job.end(),
                Self::Nothing => true,
                Self::Unknown => false,
            }
        }

        #[cfg(test)]
        pub(super) fn is_job(&self) -> bool {
            matches!(self, Self::Job(_))
        }
    }

    /// A job object that holds a process and everything it starts.
    pub(super) struct Job(OwnedHandle);

    impl Job {
        fn holding(process: HANDLE, ends_with_app: bool) -> Option<Self> {
            // SAFETY: no attributes and no name are passed. The handle returned is a new one.
            let job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.ok()?;
            // SAFETY: `job` was just created and is owned by nothing else.
            let job = Self(unsafe { OwnedHandle::from_raw_handle(job.0) });
            if ends_with_app {
                // The system closes the handle when this app ends, however it ends. A job
                // without the limit still holds the process, so a failure here is not one.
                let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                // SAFETY: `limits` lives for the call and is as long as the size passed.
                let _ = unsafe {
                    SetInformationJobObject(
                        job.handle(),
                        JobObjectExtendedLimitInformation,
                        (&raw const limits).cast(),
                        size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                    )
                };
            }
            // SAFETY: both handles are open: `job` is owned here, the caller's child owns
            // `process`.
            unsafe { AssignProcessToJobObject(job.handle(), process) }.ok()?;
            Some(job)
        }

        fn end(&self) -> bool {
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

    /// Runs the command to its end. Returns its id, its tree and the id of what it left running.
    async fn left_behind() -> (u32, ProcessTree, String) {
        let mut command = command_for(&leaves_one_behind());
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let child = command.spawn().expect("the command starts");
        let process_id = child.id().expect("the command has an id");
        let tree = ProcessTree::of(&child, true);
        #[cfg(windows)]
        assert!(tree.job.is_job(), "the command is held in a job");
        let output = tokio::time::timeout(Duration::from_secs(60), child.wait_with_output())
            .await
            .expect("the command exits")
            .expect("its output");
        let left = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        assert!(!left.is_empty(), "the command names what it left running");
        assert!(runs(&left).await, "it outlives the command");
        (process_id, tree, left)
    }

    async fn assert_ends(process_id: &str) {
        for _ in 0..50 {
            if !runs(process_id).await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("process {process_id} still runs");
    }

    #[tokio::test]
    async fn what_a_command_left_running_is_ended_after_it_exited() {
        let (_, tree, left) = left_behind().await;
        assert!(tree.end().await);
        assert_ends(&left).await;
        // Nothing is left now, which is no failure.
        assert!(tree.end().await);
    }

    /// The tree is gone with the app that held it. The stop of a later start still reaches the
    /// group.
    #[cfg(unix)]
    #[tokio::test]
    async fn what_an_earlier_start_of_the_app_left_is_ended_through_its_group() {
        use crate::invocation::{ProcessMark, kill_process_invocation};

        let (process_id, _tree, left) = left_behind().await;
        let stop = kill_process_invocation(process_id, ProcessMark::Identity("as saved"))
            .expect("a stop for the saved process");
        assert!(crate::runner::run_stop_invocation(&stop).await);
        assert_ends(&left).await;
    }
}
