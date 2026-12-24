//! What a host agent started, so that it can be ended after the agent itself has exited.

use tokio::process::{Child, Command};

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
    job: Option<job::Job>,
}

impl ProcessTree {
    /// Starts `command`, one from [`crate::runner::command_for`], and holds what it starts. On
    /// Windows the process is held before it runs, so nothing it starts escapes the job.
    ///
    /// `ends_with_app`: what is held does not outlive this app (Windows only). Without it a
    /// later start of the app could not find what a command left behind after it exited, and
    /// would open its session beside that. Elsewhere nothing ends it then: the group's id may
    /// be another program's by that time (see `ProcessMark::Identity`).
    pub(crate) fn spawn(
        command: &mut Command,
        ends_with_app: bool,
    ) -> std::io::Result<(Child, Self)> {
        #[cfg(unix)]
        {
            let _ = ends_with_app;
            let child = command.spawn()?;
            let group = child.id();
            Ok((child, Self { group }))
        }
        #[cfg(windows)]
        {
            let (child, job) = job::spawn(command, ends_with_app)?;
            Ok((child, Self { job }))
        }
    }

    /// Ends what is left. Call it once the command itself is gone and reaped. False when
    /// something may still run, and on Windows when the job could not hold the process: what
    /// that started cannot be found once it is gone.
    pub(crate) async fn end(&self) -> bool {
        #[cfg(unix)]
        {
            let Some(group) = self.group else {
                return true;
            };
            let script = format!("{}\n{END_GROUP}", crate::invocation::GROUP_LEFT_FUNCTION);
            let invocation = crate::Invocation {
                program: "sh".to_owned(),
                args: ["-c", &script, "sh", &group.to_string()]
                    .map(String::from)
                    .to_vec(),
                cwd: None,
                stdin: None,
                env: Vec::new(),
            };
            // Twice, like the stop inside a WSL distribution: a "no" is kept for good.
            crate::runner::run_stop_invocation_within(&invocation, END_GROUP_LIMIT).await
                || crate::runner::run_stop_invocation_within(&invocation, END_GROUP_LIMIT).await
        }
        #[cfg(windows)]
        {
            match &self.job {
                Some(job) => job.end().await,
                None => false,
            }
        }
    }

    /// What still runs after an [`Self::end`] that failed, for a later stop. On Linux and macOS
    /// that one needs nothing: the group's id is the command's.
    pub(crate) fn left(&self) -> crate::LeftRunning {
        #[cfg(unix)]
        return crate::LeftRunning::default();
        #[cfg(windows)]
        crate::saved_process::left_among(|| self.job.as_ref()?.process_ids())
    }
}

#[cfg(unix)]
const END_GROUP_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Kills the process group `$1` whose leader is gone, and waits until nothing of it runs.
///
/// The system gives the leader's id to a new process only once the group is empty, so a process
/// that has the id now means nothing is left, and its group is not touched. What stays possible:
/// the group empties, its id goes to another program that leads a group, and that leader exits
/// before the check while its group goes on. `-s`, not `-9` or
/// `-0`: dash takes no `--` after those. What is left is told by `left`
/// (`crate::invocation::GROUP_LEFT_FUNCTION`), put before the script.
#[cfg(unix)]
const END_GROUP: &str = r#"if kill -s 0 "$1" 2>/dev/null || ps -p "$1" >/dev/null 2>&1; then exit 0; fi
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
    use std::io;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::time::Duration;

    use tokio::process::{Child, Command};
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
    };
    use windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOBOBJECT_BASIC_ACCOUNTING_INFORMATION, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JobObjectBasicAccountingInformation, JobObjectBasicProcessIdList,
        JobObjectExtendedLimitInformation, QueryInformationJobObject, SetInformationJobObject,
        TerminateJobObject,
    };
    use windows::Win32::System::Threading::{
        CREATE_SUSPENDED, OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
    };
    use windows::core::PCWSTR;

    /// How often and how many times [`Job::end`] looks whether the job is empty: five seconds,
    /// like `END_GROUP` on Linux and macOS.
    const END_POLL: Duration = Duration::from_millis(100);
    const END_POLLS: u32 = 50;

    /// Starts `command` suspended, puts it in a job and only then lets it run: a process it
    /// starts at once is in the job too. `None` for the job when the process could not be put
    /// in one; it runs all the same, unless it has to end with this app: only the job sees to
    /// that.
    pub(super) fn spawn(
        command: &mut Command,
        ends_with_app: bool,
    ) -> io::Result<(Child, Option<Job>)> {
        // Setting flags replaces those `command_for` set, so they are given again.
        command.creation_flags(crate::runner::CREATION_FLAGS | CREATE_SUSPENDED.0);
        let mut child = command.spawn()?;
        let job = Job::holding(&child, ends_with_app);
        let started = if ends_with_app && job.is_none() {
            Err(io::Error::other(
                "Windows did not let the app make sure that the agent ends with it",
            ))
        } else {
            resume(&child)
        };
        if let Err(error) = started {
            // It never ran, so it leaves nothing behind.
            let _ = child.start_kill();
            return Err(error);
        }
        Ok((child, job))
    }

    /// Lets a process run that was started suspended. A process just started has only its
    /// first thread.
    fn resume(child: &Child) -> io::Result<()> {
        let process_id = child
            .id()
            .ok_or_else(|| io::Error::other("the process has ended"))?;
        // SAFETY: no pointer is passed. The handle returned is a new one.
        let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) }?;
        // SAFETY: `snapshot` was just created and is owned by nothing else.
        let owned_snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot.0) };
        let snapshot = HANDLE(owned_snapshot.as_raw_handle());
        let mut entry = THREADENTRY32 {
            dwSize: size_of::<THREADENTRY32>() as u32,
            ..Default::default()
        };
        let mut resumed = false;
        // SAFETY: the snapshot is open, and `entry` lives for the call and says its size.
        let mut found = unsafe { Thread32First(snapshot, &raw mut entry) };
        while found.is_ok() {
            if entry.th32OwnerProcessID == process_id {
                // SAFETY: no pointer is passed. The handle returned is a new one.
                let thread =
                    unsafe { OpenThread(THREAD_SUSPEND_RESUME, false, entry.th32ThreadID) }?;
                // SAFETY: `thread` was just opened and is owned by nothing else.
                let thread = unsafe { OwnedHandle::from_raw_handle(thread.0) };
                // SAFETY: the thread handle is open.
                if unsafe { ResumeThread(HANDLE(thread.as_raw_handle())) } == u32::MAX {
                    return Err(io::Error::last_os_error());
                }
                resumed = true;
            }
            // SAFETY: as for the first entry.
            found = unsafe { Thread32Next(snapshot, &raw mut entry) };
        }
        if resumed {
            Ok(())
        } else {
            Err(io::Error::other("the thread of the process was not found"))
        }
    }

    /// A job object that holds a process and everything it starts.
    pub(super) struct Job(OwnedHandle);

    impl Job {
        pub(super) fn holding(child: &tokio::process::Child, ends_with_app: bool) -> Option<Self> {
            let process = HANDLE(child.raw_handle()?);
            // SAFETY: no attributes and no name are passed. The handle returned is a new one.
            let job = unsafe { CreateJobObjectW(None, PCWSTR::null()) }.ok()?;
            // SAFETY: `job` was just created and is owned by nothing else.
            let job = Self(unsafe { OwnedHandle::from_raw_handle(job.0) });
            if ends_with_app {
                // The system closes the handle when this app ends, however it ends.
                let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
                limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                // SAFETY: `limits` lives for the call and is as long as the size passed.
                unsafe {
                    SetInformationJobObject(
                        job.handle(),
                        JobObjectExtendedLimitInformation,
                        (&raw const limits).cast(),
                        size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                    )
                }
                .ok()?;
            }
            // SAFETY: both handles are open: `job` is owned here, `child` owns `process`.
            unsafe { AssignProcessToJobObject(job.handle(), process) }.ok()?;
            Some(job)
        }

        /// Ends every process of the job and waits until none is left. The call only starts
        /// their end: a process may still run when it returns.
        pub(super) async fn end(&self) -> bool {
            // SAFETY: the job handle is open for as long as `self` lives.
            if unsafe { TerminateJobObject(self.handle(), 1) }.is_err() {
                return false;
            }
            for _ in 0..END_POLLS {
                match self.active_processes() {
                    Some(0) => return true,
                    Some(_) => tokio::time::sleep(END_POLL).await,
                    None => return false,
                }
            }
            false
        }

        fn active_processes(&self) -> Option<u32> {
            let mut accounting = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
            // SAFETY: the job handle is open, and `accounting` lives for the call and is as long
            // as the size passed.
            unsafe {
                QueryInformationJobObject(
                    Some(self.handle()),
                    JobObjectBasicAccountingInformation,
                    (&raw mut accounting).cast(),
                    size_of::<JOBOBJECT_BASIC_ACCOUNTING_INFORMATION>() as u32,
                    None,
                )
            }
            .ok()?;
            Some(accounting.ActiveProcesses)
        }

        /// The processes of the job. `None` when the system does not tell all of them.
        pub(super) fn process_ids(&self) -> Option<Vec<u32>> {
            const LIMIT: usize = 4096;
            // A `JOBOBJECT_BASIC_PROCESS_ID_LIST` with room for more than one id: two counts of
            // 32 bits, then the ids.
            let mut list = vec![0usize; 1 + LIMIT];
            // SAFETY: the job handle is open, and `list` is writable for the size passed.
            unsafe {
                QueryInformationJobObject(
                    Some(self.handle()),
                    JobObjectBasicProcessIdList,
                    list.as_mut_ptr().cast(),
                    std::mem::size_of_val(list.as_slice()) as u32,
                    None,
                )
            }
            .ok()?;
            let counts = list[0] as u64;
            let (assigned, listed) = (counts as u32, (counts >> 32) as usize);
            (assigned as usize == listed)
                .then(|| list[1..].get(..listed))
                .flatten()?
                .iter()
                .map(|id| u32::try_from(*id).ok())
                .collect()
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
            env: Vec::new(),
        }
    }

    async fn runs(process_id: &str) -> bool {
        assert!(
            process_id
                .chars()
                .all(|character| character.is_ascii_digit())
        );
        // Its state from `ps`, not a signal: a process that has ended and was not collected yet
        // still takes one, and the new parent of an orphan may not collect it during the test.
        #[cfg(unix)]
        let (program, script) = (
            "sh",
            format!(
                r#"set -- $(ps -o stat= -p {process_id} 2>/dev/null); case "$1" in ''|Z*) exit 1 ;; esac"#
            ),
        );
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

    /// Runs the command to its end. Returns its tree and the id of what it left running.
    async fn left_behind() -> (ProcessTree, String) {
        let mut command = command_for(&leaves_one_behind());
        command
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        let (child, tree) = ProcessTree::spawn(&mut command, true).expect("the command starts");
        #[cfg(windows)]
        assert!(tree.job.is_some(), "the command is held in a job");
        let output = tokio::time::timeout(Duration::from_secs(60), child.wait_with_output())
            .await
            .expect("the command exits")
            .expect("its output");
        let left = String::from_utf8_lossy(&output.stdout).trim().to_owned();
        assert!(!left.is_empty(), "the command names what it left running");
        assert!(runs(&left).await, "it outlives the command");
        (tree, left)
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
        let (tree, left) = left_behind().await;
        assert!(tree.end().await);
        assert_ends(&left).await;
        // Nothing is left now, which is no failure.
        assert!(tree.end().await);
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_process_no_job_holds_is_not_confirmed_ended() {
        // What it started cannot be found once it is gone.
        let tree = ProcessTree { job: None };
        assert!(!tree.end().await);
        // Nor is it later, although no process has the id.
        assert!(!stop_of_a_gone_process(1, tree.left()).await);
    }

    /// The stop of a process that is gone (Windows gives out no such id), after one that left
    /// `left`. Each test has a `run` of its own: the app remembers what the stops of one left.
    #[cfg(windows)]
    async fn stop_of_a_gone_process(run: u64, left: crate::LeftRunning) -> bool {
        let since = std::time::SystemTime::now() - Duration::from_secs(run);
        crate::kill_process_started_since(u32::MAX - 1, crate::ProcessMark::Unknown, Some(since))
            .unwrap()
            .after(left)
            .run(Duration::from_secs(30))
            .await
            .is_ok()
    }

    /// What the job still held is all that tells of it after a restart of the app.
    #[cfg(windows)]
    #[tokio::test]
    async fn what_a_job_still_held_is_ended_by_a_later_stop() {
        let (tree, left) = left_behind().await;
        let saved = serde_json::to_string(&tree.left()).unwrap();
        assert!(stop_of_a_gone_process(2, crate::LeftRunning::default()).await);
        assert!(runs(&left).await, "nothing else tells of it");
        let saved = serde_json::from_str(&saved).unwrap();
        assert!(stop_of_a_gone_process(3, saved).await);
        assert_ends(&left).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_process_that_ended_and_was_not_collected_does_not_run() {
        let mut child = std::process::Command::new("sh")
            .args(["-c", "exit 0"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("the command starts");
        let process_id = child.id().to_string();
        assert_ends(&process_id).await;
        let signalled = std::process::Command::new("sh")
            .args(["-c", &format!("kill -s 0 {process_id}")])
            .stderr(Stdio::null())
            .status()
            .expect("the signal is sent");
        assert!(signalled.success(), "it was not collected yet");
        child.wait().expect("it is collected");
    }
}
