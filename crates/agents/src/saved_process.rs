//! Ends an agent process that an earlier start of the app saved. It is known by its id and its
//! start alone: its handle and its job did not outlive that app.

use std::time::Duration;

use crate::Invocation;

/// Ends a saved process ([`crate::kill_process_started_since`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProcessStop {
    /// A command that succeeds only once what it stops has ended.
    Helper(Invocation),
    /// A process on this Windows computer.
    #[cfg(windows)]
    Windows(SavedProcess),
}

impl ProcessStop {
    /// True once the process and what it started are confirmed gone. A helper command gets a
    /// second attempt, for at most `retry`.
    pub async fn run(&self, retry: Duration) -> bool {
        match self {
            Self::Helper(stop) => {
                crate::run_stop_invocation(stop).await
                    || crate::run_stop_invocation_within(stop, retry).await
            }
            #[cfg(windows)]
            Self::Windows(saved) => {
                let saved = saved.clone();
                tokio::task::spawn_blocking(move || saved.end(&mut system::Windows::default()))
                    .await
                    .unwrap_or(false)
            }
        }
    }
}

/// One second in the unit of a Windows file time, 100 ns.
#[cfg(any(windows, test))]
const SECOND: u64 = 10_000_000;

/// How much a start may lie before the time it is compared with because the clock was set back.
#[cfg(any(windows, test))]
const CLOCK_MARGIN: u64 = 60 * SECOND;

/// What tells a saved process on Windows from another one that got its id since.
#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SavedMark {
    /// Its start, as a file time.
    Start(u64),
    /// Its command line names this session.
    SessionId(String),
    /// Nothing.
    Unknown,
}

#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SavedProcess {
    pub(crate) process_id: u32,
    pub(crate) mark: SavedMark,
    /// The file time its run was started at, 0 when that is not known. It did not start before.
    pub(crate) since: u64,
}

/// A process in one look at the system. Windows keeps the id of a parent that is gone, and gives
/// ids to other processes later: a process is told by its id and its start together.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Seen {
    id: u32,
    parent: u32,
    start: u64,
}

/// What ending a saved process asks of the system.
#[cfg(any(windows, test))]
trait System {
    /// A process held open. Its id goes to no other one until it is dropped.
    type Held;
    /// Every process that runs. `None` when the system does not tell.
    fn look(&mut self) -> Option<Vec<Seen>>;
    /// When the system started, by its clock of now.
    fn started(&mut self) -> u64;
    /// `None` when `process` is gone or may not be ended by this app.
    fn hold(&mut self, process: &Seen) -> Option<Self::Held>;
    /// Whether the command line of `process` names `session_id`. `None` when it cannot be read.
    fn names(&mut self, process: &Seen, session_id: &str) -> Option<bool>;
    /// Ends the process and waits a moment for it. True once it has ended.
    fn end(&mut self, process: &Self::Held) -> bool;
    /// Waits before the next look. False once the time for the stop is over.
    fn wait(&mut self) -> bool;
}

#[cfg(any(windows, test))]
impl SavedProcess {
    /// Ends the process and what it started. True once none of them runs.
    fn end<S: System>(&self, system: &mut S) -> bool {
        let Some(all) = system.look() else {
            return false;
        };
        let holder = all.iter().find(|process| process.id == self.process_id);
        let is_saved = match (&self.mark, holder) {
            (_, None) => false,
            (SavedMark::Start(start), Some(holder)) => holder.start == *start,
            (SavedMark::SessionId(session_id), Some(holder)) => {
                match system.names(holder, session_id) {
                    Some(named) => named,
                    None if holder.start < self.since() => false,
                    // It may be the saved one.
                    None => return false,
                }
            }
            (SavedMark::Unknown, Some(_)) => return false,
        };
        match holder {
            Some(saved) if is_saved => end_tree(*saved, system),
            _ => self.nothing_left(&all, holder, system),
        }
    }

    /// A file time the process did not start before.
    fn since(&self) -> u64 {
        match self.mark {
            SavedMark::Start(start) => start,
            _ => self.since.saturating_sub(CLOCK_MARGIN),
        }
    }

    /// For a saved process that is gone; `holder` is the process that has its id now. Nothing is
    /// ended, because the id may have been another program's in between, which started processes
    /// of its own. False while a process runs that the saved one may have started: its parent had
    /// the id, and it started after the saved process and before `holder`. Nothing of a process
    /// with a known start is left once Windows has started again.
    fn nothing_left<S: System>(&self, all: &[Seen], holder: Option<&Seen>, system: &mut S) -> bool {
        let since = self.since();
        let may_be_left = all.iter().any(|process| {
            process.parent == self.process_id
                && process.start >= since
                && holder.is_none_or(|holder| process.start < holder.start)
                && !is_this_app(process)
        });
        !may_be_left
            || (matches!(self.mark, SavedMark::Start(_)) && before_last_start(since, all, system))
    }
}

/// Whether `start` is before Windows last started. The clock may have been set since, forward or
/// back: the time Windows gives for its start follows it, the starts of processes do not, so the
/// earlier of the two counts.
#[cfg(any(windows, test))]
fn before_last_start<S: System>(start: u64, all: &[Seen], system: &mut S) -> bool {
    let oldest = all.iter().map(|process| process.start).filter(|at| *at > 0);
    let started = oldest.fold(system.started(), u64::min);
    start < started.saturating_sub(CLOCK_MARGIN)
}

/// An agent may have started the app itself. That is the user's now, with what it started.
#[cfg(any(windows, test))]
fn is_this_app(process: &Seen) -> bool {
    process.id == std::process::id()
}

/// Ends `root` and what it started: a process whose parent is in the tree, that started after
/// that parent and, when another process has the parent's id now, before that one. True once a
/// look finds none of them.
///
/// None is ended before those it was seen to have started. So what cannot be ended keeps its
/// parents, and the next stop finds it again and fails too, instead of taking it for gone. Not
/// found is a process whose parent was already gone at the look, and one that seems older than its
/// parent because the clock was set back between their starts.
#[cfg(any(windows, test))]
fn end_tree<S: System>(root: Seen, system: &mut S) -> bool {
    struct Member<H> {
        process: Seen,
        /// Its parent's place in the tree, always before its own.
        under: Option<usize>,
        held: Option<H>,
    }
    let mut tree = vec![Member {
        process: root,
        under: None,
        held: system.hold(&root),
    }];
    let mut in_time = true;
    loop {
        let Some(all) = system.look() else {
            return false;
        };
        loop {
            let known = tree.len();
            for process in &all {
                if is_this_app(process) || tree.iter().any(|member| member.process == *process) {
                    continue;
                }
                let holder = all.iter().find(|other| other.id == process.parent);
                let under = tree.iter().rposition(|member| {
                    member.process.id == process.parent
                        && member.process.start <= process.start
                        && holder.is_none_or(|holder| {
                            *holder == member.process || process.start < holder.start
                        })
                });
                if under.is_some() {
                    tree.push(Member {
                        process: *process,
                        under,
                        held: system.hold(process),
                    });
                }
            }
            if tree.len() == known {
                break;
            }
        }
        let runs: Vec<bool> = tree
            .iter()
            .map(|member| all.contains(&member.process))
            .collect();
        if !runs.contains(&true) {
            return true;
        }
        if !in_time {
            return false;
        }
        let mut keeps = vec![false; tree.len()];
        for index in (0..tree.len()).rev() {
            let member = &mut tree[index];
            if member.held.is_none() && runs[index] {
                member.held = system.hold(&member.process);
            }
            let ended = !keeps[index]
                && (!runs[index] || member.held.as_ref().is_some_and(|held| system.end(held)));
            if let Some(under) = member.under
                && !ended
            {
                keeps[under] = true;
            }
        }
        in_time = system.wait();
    }
}

#[cfg(windows)]
mod system {
    use std::ffi::c_void;
    use std::mem::offset_of;
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::time::{Duration, Instant};

    use windows::Wdk::System::SystemInformation::{
        NtQuerySystemInformation, SystemProcessInformation,
    };
    use windows::Wdk::System::Threading::{
        NtQueryInformationProcess, ProcessCommandLineInformation,
    };
    use windows::Win32::Foundation::{
        FILETIME, HANDLE, STATUS_INFO_LENGTH_MISMATCH, WAIT_OBJECT_0,
    };
    use windows::Win32::System::SystemInformation::{GetSystemTimeAsFileTime, GetTickCount64};
    use windows::Win32::System::Threading::{
        GetProcessTimes, OpenProcess, PROCESS_ACCESS_RIGHTS, PROCESS_QUERY_LIMITED_INFORMATION,
        PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject,
    };

    use super::{Seen, System};

    /// How long a stop tries.
    const LIMIT: Duration = Duration::from_secs(5);
    const POLL: Duration = Duration::from_millis(50);
    /// How long the end of one process is waited for before the next look.
    const END_WAIT_MS: u32 = 500;

    /// The part of an entry of `SystemProcessInformation` that is read. The `windows` crate names
    /// neither the start nor the parent in its version; the layout is the one of 64-bit Windows,
    /// the only one the app is built for.
    #[repr(C)]
    struct ProcessEntry {
        next_entry: u32,
        threads: u32,
        private_working_set: i64,
        hard_faults: u32,
        threads_high: u32,
        cycle_time: u64,
        create_time: i64,
        user_time: i64,
        kernel_time: i64,
        name_length: u16,
        name_capacity: u16,
        name: *mut u16,
        priority: i32,
        id: usize,
        parent: usize,
    }

    const _: () = assert!(
        offset_of!(ProcessEntry, create_time) == 32
            && offset_of!(ProcessEntry, id) == 80
            && offset_of!(ProcessEntry, parent) == 88
    );

    #[derive(Default)]
    pub(super) struct Windows {
        first_end: Option<Instant>,
    }

    impl System for Windows {
        type Held = OwnedHandle;

        fn look(&mut self) -> Option<Vec<Seen>> {
            let entries = grown(1 << 20, |buffer, length, needed| {
                // SAFETY: `buffer` is writable for `length` bytes, and `needed` for the call.
                unsafe {
                    NtQuerySystemInformation(SystemProcessInformation, buffer, length, needed)
                }
                .0
            })?;
            let size = std::mem::size_of_val(entries.as_slice());
            let mut all = Vec::new();
            let mut offset = 0;
            while offset + size_of::<ProcessEntry>() <= size {
                // SAFETY: the entry is inside the buffer, which the call above filled.
                let entry = unsafe {
                    entries
                        .as_ptr()
                        .cast::<u8>()
                        .add(offset)
                        .cast::<ProcessEntry>()
                        .read_unaligned()
                };
                all.push(Seen {
                    id: u32::try_from(entry.id).ok()?,
                    parent: u32::try_from(entry.parent).ok()?,
                    start: u64::try_from(entry.create_time).ok()?,
                });
                if entry.next_entry == 0 {
                    // This app runs, so a list without it is not the whole one.
                    return all.iter().any(super::is_this_app).then_some(all);
                }
                offset += entry.next_entry as usize;
            }
            None
        }

        fn started(&mut self) -> u64 {
            // SAFETY: neither call takes anything.
            let (now, up) = unsafe { (GetSystemTimeAsFileTime(), GetTickCount64()) };
            ticks(now).saturating_sub(up * (super::SECOND / 1000))
        }

        fn hold(&mut self, process: &Seen) -> Option<OwnedHandle> {
            open(
                process,
                PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            )
        }

        fn names(&mut self, process: &Seen, session_id: &str) -> Option<bool> {
            let held = open(process, PROCESS_QUERY_LIMITED_INFORMATION)?;
            // A `UNICODE_STRING`, whose text follows it in the buffer.
            let line = grown(1 << 12, |buffer, length, needed| {
                // SAFETY: the handle is open, `buffer` is writable for `length` bytes, and
                // `needed` for the call.
                unsafe {
                    NtQueryInformationProcess(
                        handle(&held),
                        ProcessCommandLineInformation,
                        buffer,
                        length,
                        needed,
                    )
                }
                .0
            })?;
            // SAFETY: any bytes are valid `u16`s, and those of the buffer are aligned for them.
            let (_, units, _) = unsafe { line.align_to::<u16>() };
            let length = usize::from(*units.first()?) / 2;
            let text = units.get(8..8 + length)?;
            // An empty one tells as little as one that cannot be read.
            (!text.is_empty()).then(|| String::from_utf16_lossy(text).contains(session_id))
        }

        fn end(&mut self, process: &OwnedHandle) -> bool {
            // SAFETY: the handle is open and may end the process and wait for it. A process that
            // is ending already refuses, and is waited for all the same.
            unsafe {
                let _ = TerminateProcess(handle(process), 1);
                WaitForSingleObject(handle(process), END_WAIT_MS) == WAIT_OBJECT_0
            }
        }

        fn wait(&mut self) -> bool {
            std::thread::sleep(POLL);
            self.first_end.get_or_insert_with(Instant::now).elapsed() < LIMIT
        }
    }

    /// Opens `process` if the one that has its id is still the one that was seen.
    fn open(process: &Seen, access: PROCESS_ACCESS_RIGHTS) -> Option<OwnedHandle> {
        // SAFETY: the call takes no pointer. The handle returned is a new one.
        let held = unsafe {
            let opened = OpenProcess(access, false, process.id).ok()?;
            OwnedHandle::from_raw_handle(opened.0)
        };
        let mut created = FILETIME::default();
        let (mut exited, mut kernel, mut user) = (created, created, created);
        // SAFETY: the handle is open, and the call only fills the four times.
        unsafe {
            GetProcessTimes(
                handle(&held),
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            )
        }
        .ok()?;
        (ticks(created) == process.start).then_some(held)
    }

    fn handle(held: &OwnedHandle) -> HANDLE {
        HANDLE(held.as_raw_handle())
    }

    fn ticks(time: FILETIME) -> u64 {
        (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
    }

    /// Runs `query` with a buffer of `length` bytes, larger while it asks for that. The buffer is
    /// of `u64` so that what the system writes there is aligned.
    fn grown(
        mut length: u32,
        query: impl Fn(*mut c_void, u32, *mut u32) -> i32,
    ) -> Option<Vec<u64>> {
        for _ in 0..8 {
            let mut buffer = vec![0u64; length as usize / 8];
            let mut needed = 0;
            let status = query(buffer.as_mut_ptr().cast(), length, &mut needed);
            if status >= 0 {
                return Some(buffer);
            }
            if status != STATUS_INFO_LENGTH_MISMATCH.0 {
                return None;
            }
            // Processes may start before the next call.
            length = needed.max(length).checked_mul(2)?.next_multiple_of(8);
        }
        None
    }
}

#[cfg(test)]
mod tests;
