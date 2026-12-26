//! Ends an agent process that an earlier start of the app saved. It is known by its id and its
//! start alone: its handle and its job did not outlive that app.

#[cfg(any(windows, test))]
use std::collections::HashMap;
#[cfg(any(windows, test))]
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

use crate::Invocation;

/// Ends a saved process ([`crate::kill_process_started_since`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProcessStop {
    /// A command that succeeds only once what it stops has ended.
    Helper(Invocation),
    /// A process on this Windows computer.
    #[cfg(windows)]
    Windows(SavedProcess, LeftRunning),
}

impl ProcessStop {
    /// The same stop, after one that failed and left `left`. Linux, macOS and WSL need nothing of
    /// it: they find all of a process by its group or its tag, whoever is gone.
    pub fn after(self, left: LeftRunning) -> Self {
        match self {
            Self::Helper(stop) => {
                let _ = left;
                Self::Helper(stop)
            }
            #[cfg(windows)]
            Self::Windows(saved, _) => Self::Windows(saved, left),
        }
    }

    /// The same stop, for a process that was started at about `at`, by an app that had the system
    /// running already. On Windows nothing of it runs once that has started again since, whatever
    /// has its id by then.
    pub fn launched(self, at: SystemTime) -> Self {
        match self {
            Self::Helper(stop) => {
                let _ = at;
                Self::Helper(stop)
            }
            #[cfg(windows)]
            Self::Windows(saved, left) => {
                let launched = crate::invocation::file_time(at);
                Self::Windows(SavedProcess { launched, ..saved }, left)
            }
        }
    }

    /// `Ok` once the process and what it started are confirmed gone, otherwise what the next stop
    /// has to know ([`Self::after`]). A helper command gets a second attempt, for at most `retry`.
    pub async fn run(&self, retry: Duration) -> Result<(), LeftRunning> {
        match self {
            Self::Helper(stop) => {
                let ended = crate::run_stop_invocation(stop).await
                    || crate::run_stop_invocation_within(stop, retry).await;
                ended.then_some(()).ok_or_else(LeftRunning::default)
            }
            #[cfg(windows)]
            Self::Windows(saved, left) => {
                let (saved, earlier) = (saved.clone(), left.clone());
                tokio::task::spawn_blocking(move || {
                    STOPS.end(&saved, &earlier, &mut system::Windows::default())
                })
                .await
                .unwrap_or_else(|_| Err(left.clone()))
            }
        }
    }
}

/// What a failed stop on Windows left running, as far as it saw. Kept with the process it was for:
/// the next stop may come after a restart of the app, and does not find by itself what lost its
/// parent since. The default is for a process that no stop was tried on yet.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeftRunning {
    /// Those that may still run or have started something the stop did not see.
    seen: Vec<Seen>,
    /// The file time at which a stop failed without seeing what was left. Only a start of Windows
    /// since then shows that nothing is.
    unseen_since: Option<u64>,
    /// The file time at which a stop could not look at the system at all, or not tell whether the
    /// process with the id is the saved one, and knew nothing of what that started. One that finds the
    /// process itself sees as much as that one would have. When the process is gone by then, what
    /// it left cannot be found, and this counts as `unseen_since`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    not_looked_since: Option<u64>,
}

impl LeftRunning {
    /// A stop failed no later than `at`, and nothing tells what it left.
    pub fn unseen(at: SystemTime) -> Self {
        Self {
            seen: Vec::new(),
            unseen_since: Some(crate::invocation::file_time(at)),
            not_looked_since: None,
        }
    }
}

/// The processes with the ids that `ids` tells, which is asked after each look: one of them that
/// is not in the look started since.
#[cfg(windows)]
pub(crate) fn left_among(ids: impl Fn() -> Option<Vec<u32>>) -> LeftRunning {
    let mut system = system::Windows::default();
    let seen = (0..10).find_map(|_| {
        let all = system.look()?;
        let seen = ids()?
            .into_iter()
            .map(|id| holder_of(id, &all).copied())
            .collect::<Option<Vec<Seen>>>()?;
        Some(seen)
    });
    seen.map_or_else(
        || LeftRunning::unseen(SystemTime::now()),
        |seen| LeftRunning {
            seen,
            unseen_since: None,
            not_looked_since: None,
        },
    )
}

/// The stops of saved processes on Windows since the app started.
#[cfg(windows)]
static STOPS: std::sync::LazyLock<Stops> = std::sync::LazyLock::new(Stops::default);

/// What the last stop of each saved process left. A stop that was asked for while another one ran
/// was not told of it.
#[cfg(any(windows, test))]
#[derive(Default)]
struct Stops(Mutex<HashMap<SavedProcess, Arc<Mutex<LeftRunning>>>>);

#[cfg(any(windows, test))]
impl Stops {
    /// `Ok` once `saved` and what it started are gone, otherwise what is left. One stop of it runs
    /// at a time: another one meanwhile (the user's Retry) waits, and goes on with what the first
    /// one left. The first one since the app started goes on with `earlier`.
    fn end<S: System>(
        &self,
        saved: &SavedProcess,
        earlier: &LeftRunning,
        system: &mut S,
    ) -> Result<(), LeftRunning> {
        let left = locked(&self.0)
            .entry(saved.clone())
            .or_insert_with(|| Arc::new(Mutex::new(earlier.clone())))
            .clone();
        let mut left = locked(&left);
        let result = saved.end(&left, system);
        *left = result.clone().err().unwrap_or_default();
        result
    }
}

#[cfg(any(windows, test))]
fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One second in the unit of a Windows file time, 100 ns.
#[cfg(any(windows, test))]
const SECOND: u64 = 10_000_000;

/// How much a start may lie before the time it is compared with because the clock was set back.
#[cfg(any(windows, test))]
const CLOCK_MARGIN: u64 = 60 * SECOND;

/// What tells a saved process on Windows from another one that got its id since.
#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SavedMark {
    /// Its start, as a file time.
    Start(u64),
    /// Its command line names this session.
    SessionId(String),
    /// Nothing.
    Unknown,
}

#[cfg(any(windows, test))]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SavedProcess {
    pub(crate) process_id: u32,
    pub(crate) mark: SavedMark,
    /// The file time its run was started at, 0 when that is not known. It did not start before.
    pub(crate) since: u64,
    /// The file time at which the app was about to start it, 0 when that is not known. A run that
    /// was continued has a later one than `since`.
    pub(crate) launched: u64,
}

/// A process in one look at the system. Windows keeps the id of a parent that is gone, and gives
/// ids to other processes later: a process is told by its id and its start together.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
    /// The id of this app's own process.
    fn app_id(&self) -> u32;
    /// Every process that runs. `None` when the system does not tell.
    fn look(&mut self) -> Option<Vec<Seen>>;
    /// When the system started, by its clock of now.
    fn started(&mut self) -> u64;
    /// The time, by the same clock.
    fn now(&mut self) -> u64 {
        crate::invocation::file_time(SystemTime::now())
    }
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
    /// Ends the process and what it started, and what is `left` of that from an earlier stop of
    /// it. `Ok` once none of them runs, otherwise what the next stop has to know.
    fn end<S: System>(&self, left: &LeftRunning, system: &mut S) -> Result<(), LeftRunning> {
        let Some(all) = look_in_time(system) else {
            let mut left = left.clone();
            if left == LeftRunning::default() {
                left.not_looked_since = Some(system.now());
            }
            return Err(left);
        };
        // The saved process started before any earlier stop of it, and with the Windows that ran
        // when the app launched it. When Windows has started again since one of them, nothing of it
        // runs, whatever has its id now.
        let of_earlier_stop = left.seen.iter().map(|known| known.start);
        let earlier: Vec<u64> = of_earlier_stop
            .chain(left.unseen_since)
            .chain(left.not_looked_since)
            .chain([self.launched])
            .filter(|at| *at > 0)
            .collect();
        if earlier
            .iter()
            .any(|at| before_last_start(*at, &all, system))
        {
            return Ok(());
        }
        let app = system.app_id();
        let known: Vec<Seen> = left
            .seen
            .iter()
            .copied()
            .filter(|known| known.start > 0)
            // A list of what a job held may name this app.
            .filter(|known| !(is_this_app(known, app) && all.contains(known)))
            .collect();
        let unseen_since = left.unseen_since;
        let is_saved = self.is_saved(&all, system);
        let not_looked_since = left
            .not_looked_since
            .filter(|_| is_saved != Some(true))
            // It may run, and nothing is known of what it started.
            .or_else(|| (is_saved.is_none() && known.is_empty()).then(|| system.now()));
        let ended = self.end_seen(is_saved, &known, &all, system);
        if ended.is_ok() && unseen_since.is_none() && not_looked_since.is_none() {
            return Ok(());
        }
        Err(LeftRunning {
            seen: ended.err().unwrap_or_default(),
            unseen_since,
            not_looked_since,
        })
    }

    /// Whether the process itself runs. `None` when its id is in use and nothing tells by what.
    fn is_saved<S: System>(&self, all: &[Seen], system: &mut S) -> Option<bool> {
        let Some(holder) = holder_of(self.process_id, all) else {
            return Some(false);
        };
        let named = match &self.mark {
            SavedMark::Start(start) => Some(holder.start == *start),
            SavedMark::SessionId(session_id) => system.names(holder, session_id),
            SavedMark::Unknown => None,
        };
        named.or_else(|| (holder.start < self.since()).then_some(false))
    }

    /// [`Self::end`] for what this stop sees, `all` at first, and for `known`. Otherwise those of
    /// them that may still run or have started something this one did not see.
    fn end_seen<S: System>(
        &self,
        is_saved: Option<bool>,
        known: &[Seen],
        all: &[Seen],
        system: &mut S,
    ) -> Result<(), Vec<Seen>> {
        let is_saved = is_saved.ok_or(known)?;
        let saved = holder_of(self.process_id, all)
            .copied()
            .filter(|_| is_saved);
        end_tree(saved, known, all, system).map_err(|mut left| {
            // Also those that were gone before this stop: what they left is looked for only once
            // the rest has ended.
            let gone: Vec<Seen> = known
                .iter()
                .copied()
                .filter(|at| !left.contains(at))
                .collect();
            left.extend(gone);
            left
        })?;
        if is_saved && known.is_empty() {
            return Ok(());
        }
        let all = look_in_time(system).ok_or(known)?;
        // What a known one started in its last moment may run without it.
        if known.iter().any(|known| {
            let holder = holder_of(known.id, &all).filter(|holder| *holder != known);
            may_have_left(known.id, known.start, holder, &all, system.app_id())
        }) {
            return Err(known.to_vec());
        }
        if is_saved || self.nothing_left(&all, system) {
            Ok(())
        } else {
            Err(Vec::new())
        }
    }

    /// A file time the process did not start before.
    fn since(&self) -> u64 {
        match self.mark {
            SavedMark::Start(start) => start,
            _ => self.since.saturating_sub(CLOCK_MARGIN),
        }
    }

    /// For a saved process that is gone, or whose id another process has now. Nothing it may have
    /// left runs, also because Windows has started again since a known start.
    fn nothing_left<S: System>(&self, all: &[Seen], system: &mut S) -> bool {
        let since = self.since();
        let holder = holder_of(self.process_id, all);
        !may_have_left(self.process_id, since, holder, all, system.app_id())
            || (matches!(self.mark, SavedMark::Start(_)) && before_last_start(since, all, system))
    }
}

/// A look that fails is tried again while there is time.
#[cfg(any(windows, test))]
fn look_in_time<S: System>(system: &mut S) -> Option<Vec<Seen>> {
    loop {
        if let Some(all) = system.look() {
            return Some(all);
        }
        if !system.wait() {
            return None;
        }
    }
}

#[cfg(any(windows, test))]
fn holder_of(id: u32, all: &[Seen]) -> Option<&Seen> {
    all.iter().find(|process| process.id == id)
}

/// Whether a process runs that one which is gone may have started: its parent had the id `id`, and
/// it started after `since` and before `holder`, the process that has the id now. Such a process is
/// not ended, because the id may have been another program's in between, which started processes
/// of its own.
#[cfg(any(windows, test))]
fn may_have_left(id: u32, since: u64, holder: Option<&Seen>, all: &[Seen], app: u32) -> bool {
    all.iter().any(|process| {
        process.parent == id
            && process.start >= since
            && holder.is_none_or(|holder| process.start < holder.start)
            && !is_this_app(process, app)
    })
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
fn is_this_app(process: &Seen, app: u32) -> bool {
    process.id == app
}

/// Ends `saved`, those of `known` that still run, and what they started: a process whose parent is
/// in the tree, that started after that parent and, when another process has the parent's id now,
/// before that one. `Ok` once a look finds none of them, otherwise what the next stop has to know.
///
/// None is ended before those it was seen to have started, so that a process that starts meanwhile
/// is still found by its parent. `first`, the look `saved` was found by, counts as well: a parent
/// in it may be gone by the next one. Not found is a process whose parent was already gone then, and one that seems older than its parent because the clock was set back between their
/// starts.
#[cfg(any(windows, test))]
fn end_tree<S: System>(
    saved: Option<Seen>,
    known: &[Seen],
    first: &[Seen],
    system: &mut S,
) -> Result<(), Vec<Seen>> {
    struct Member<H> {
        process: Seen,
        /// Its parent's place in the tree, always before its own.
        under: Option<usize>,
        held: Option<H>,
        ended: bool,
    }
    let root = |process: Seen, held| Member {
        process,
        under: None,
        held,
        ended: false,
    };
    let mut tree: Vec<Member<S::Held>> = saved
        .map(|saved| root(saved, system.hold(&saved)))
        .into_iter()
        .collect();
    let mut in_time = true;
    let app = system.app_id();
    let mut first = Some(first.to_vec());
    loop {
        let Some(all) = first.take().or_else(|| look_in_time(system)) else {
            // Also those that have ended: what they started meanwhile was not seen.
            return Err(tree.iter().map(|member| member.process).collect());
        };
        loop {
            let next = all.iter().find_map(|process| {
                if is_this_app(process, app) || tree.iter().any(|member| member.process == *process)
                {
                    return None;
                }
                let holder = holder_of(process.parent, &all);
                let under = tree.iter().rposition(|member| {
                    // Its id was no other one's meanwhile: it is held open, or still runs.
                    (member.held.is_some() || all.contains(&member.process))
                        && member.process.id == process.parent
                        && member.process.start <= process.start
                        && holder.is_none_or(|holder| {
                            *holder == member.process || process.start < holder.start
                        })
                })?;
                Some((*process, Some(under)))
            });
            if let Some((process, under)) = next {
                let held = system.hold(&process);
                tree.push(Member {
                    under,
                    ..root(process, held)
                });
                continue;
            }
            // Those whose parent is gone come after all that are found by theirs.
            let known = known.iter().find(|known| {
                all.contains(known) && !tree.iter().any(|member| member.process == **known)
            });
            let Some(known) = known else {
                break;
            };
            tree.push(root(*known, system.hold(known)));
        }
        for member in &mut tree {
            member.ended = !all.contains(&member.process);
        }
        // One that was gone before it could be held owns nothing that runs now: its id may have
        // been another program's since. It holds the stop when something may be of it.
        let left = tree.iter().filter(
            |Member {
                 process,
                 held,
                 ended,
                 ..
             }| {
                !ended
                    || (held.is_none()
                        && may_have_left(
                            process.id,
                            process.start,
                            holder_of(process.id, &all),
                            &all,
                            app,
                        ))
            },
        );
        let left: Vec<Seen> = left.map(|member| member.process).collect();
        if left.is_empty() {
            return Ok(());
        }
        if !in_time {
            return Err(left);
        }
        let mut keeps = vec![false; tree.len()];
        for index in (0..tree.len()).rev() {
            let member = &mut tree[index];
            if !member.ended && !keeps[index] {
                if member.held.is_none() {
                    member.held = system.hold(&member.process);
                }
                member.ended = member.held.as_ref().is_some_and(|held| system.end(held));
            }
            if let Some(under) = member.under
                && !member.ended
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

        fn app_id(&self) -> u32 {
            std::process::id()
        }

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
                    let app = self.app_id();
                    let whole = all.iter().any(|process| super::is_this_app(process, app));
                    return whole.then_some(all);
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
