use std::any::Any;
use std::cell::Cell;
use std::collections::VecDeque;
use std::marker::PhantomData;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread::{self, JoinHandle};

/// Maximum total threads used for CPU matte/compositing work (caller + workers).
const MAX_THREADS: usize = 4;

thread_local! {
    static IN_POOL: Cell<bool> = const { Cell::new(false) };
}

struct PoolGuard;

impl Drop for PoolGuard {
    fn drop(&mut self) {
        IN_POOL.with(|flag| flag.set(false));
    }
}

struct BatchState {
    remaining: usize,
    panic: Option<Box<dyn Any + Send + 'static>>,
}

struct Batch {
    state: Mutex<BatchState>,
    done: Condvar,
}

impl Batch {
    fn new() -> Self {
        Batch {
            state: Mutex::new(BatchState {
                remaining: 0,
                panic: None,
            }),
            done: Condvar::new(),
        }
    }

    fn add_one(&self) {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remaining += 1;
    }

    fn record_panic(&self, payload: Box<dyn Any + Send + 'static>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if state.panic.is_none() {
            state.panic = Some(payload);
        }
    }

    fn finish_one(&self, panic: Option<Box<dyn Any + Send + 'static>>) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(payload) = panic
            && state.panic.is_none()
        {
            state.panic = Some(payload);
        }
        state.remaining -= 1;
        if state.remaining == 0 {
            self.done.notify_all();
        }
    }
}

struct Job {
    run: Box<dyn FnOnce() + Send + 'static>,
    batch: Arc<Batch>,
}

struct Queue {
    jobs: VecDeque<Job>,
    closed: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    available: Condvar,
}

/// Persistent scoped worker pool for CPU background blur (`matte` and `composite`),
/// avoiding per-frame OS thread creation while keeping borrowed slices sound.
pub(crate) struct BlurPool {
    shared: Arc<Shared>,
    workers: Vec<JoinHandle<()>>,
}

impl BlurPool {
    pub(crate) fn new(worker_count: usize) -> Self {
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue {
                jobs: VecDeque::new(),
                closed: false,
            }),
            available: Condvar::new(),
        });
        let mut workers = Vec::with_capacity(worker_count);
        for index in 0..worker_count {
            let shared = Arc::clone(&shared);
            if let Ok(handle) = thread::Builder::new()
                .name(format!("blur-worker-{index}"))
                .spawn(move || worker_loop(shared))
            {
                workers.push(handle);
            }
        }
        BlurPool { shared, workers }
    }

    pub(crate) fn parallelism(&self) -> usize {
        self.workers.len() + 1
    }

    pub(crate) fn scope<'env, F, R>(&self, f: F) -> R
    where
        F: for<'scope> FnOnce(&Scope<'scope, 'env>) -> R,
    {
        let batch = Arc::new(Batch::new());
        let guard = BatchGuard {
            pool: self,
            batch: &batch,
        };
        let scope = Scope {
            pool: self,
            batch: &batch,
            _marker: PhantomData,
            _scope: PhantomData,
        };
        let result = f(&scope);
        drop(guard);
        if let Some(payload) = batch
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .panic
            .take()
        {
            resume_unwind(payload);
        }
        result
    }

    fn wait_and_help(&self, batch: &Arc<Batch>) {
        // Help execute any unstarted jobs belonging to this batch so the caller
        // contributes a thread of parallelism and never stalls waiting for workers.
        loop {
            let next = {
                let mut queue = self
                    .shared
                    .queue
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                queue
                    .jobs
                    .iter()
                    .rposition(|job| Arc::ptr_eq(&job.batch, batch))
                    .and_then(|pos| queue.jobs.remove(pos))
            };
            match next {
                Some(job) => run_job(job),
                None => break,
            }
        }
        let mut state = batch
            .state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while state.remaining > 0 {
            state = batch
                .done
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
}

impl Drop for BlurPool {
    fn drop(&mut self) {
        {
            let mut queue = self
                .shared
                .queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            queue.closed = true;
        }
        self.shared.available.notify_all();
        for worker in self.workers.drain(..) {
            let _ = worker.join();
        }
    }
}

struct BatchGuard<'a> {
    pool: &'a BlurPool,
    batch: &'a Arc<Batch>,
}

impl Drop for BatchGuard<'_> {
    fn drop(&mut self) {
        self.pool.wait_and_help(self.batch);
    }
}

/// Jobs cannot borrow a value created inside the scope callback, because that
/// value would be dropped before the batch guard joins the jobs.
///
/// ```compile_fail,E0373
/// # mod blur_pool {
/// #     include!(concat!(env!("CARGO_MANIFEST_DIR"), "/src/blur_pool.rs"));
/// # }
/// let pool = blur_pool::BlurPool::new(1);
/// pool.scope(|scope| {
///     let local = String::from("callback-local");
///     scope.spawn(|| assert_eq!(local.len(), 14));
/// });
/// ```
pub(crate) struct Scope<'scope, 'env: 'scope> {
    pool: &'scope BlurPool,
    batch: &'scope Arc<Batch>,
    _marker: PhantomData<&'scope mut &'env ()>,
    _scope: PhantomData<&'scope mut &'scope ()>,
}

impl<'scope, 'env> Scope<'scope, 'env> {
    pub(crate) fn spawn<F>(&self, f: F)
    where
        F: FnOnce() + Send + 'scope,
    {
        if IN_POOL.with(Cell::get) || self.pool.workers.is_empty() {
            if let Err(payload) = catch_unwind(AssertUnwindSafe(f)) {
                self.batch.record_panic(payload);
            }
            return;
        }
        self.batch.add_one();
        let boxed: Box<dyn FnOnce() + Send + 'scope> = Box::new(f);
        // SAFETY: `BatchGuard::drop` unconditionally waits until `batch.remaining == 0`
        // before `scope` returns or unwinds, and `run_job` drops the closure before
        // decrementing `remaining`. Scope is invariant in both lifetimes, so jobs
        // cannot borrow callback-local values that drop before the batch is joined.
        let erased: Box<dyn FnOnce() + Send + 'static> = unsafe { std::mem::transmute(boxed) };
        {
            let mut queue = self
                .pool
                .shared
                .queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            queue.jobs.push_back(Job {
                run: erased,
                batch: Arc::clone(self.batch),
            });
        }
        self.pool.shared.available.notify_one();
    }
}

fn run_job(job: Job) {
    let Job { run, batch } = job;
    let result = {
        IN_POOL.with(|flag| flag.set(true));
        let _guard = PoolGuard;
        catch_unwind(AssertUnwindSafe(run))
    };
    batch.finish_one(result.err());
}

fn worker_loop(shared: Arc<Shared>) {
    loop {
        let job = {
            let mut queue = shared
                .queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            loop {
                if let Some(job) = queue.jobs.pop_front() {
                    break job;
                }
                if queue.closed {
                    return;
                }
                queue = shared
                    .available
                    .wait(queue)
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
            }
        };
        run_job(job);
    }
}

fn global() -> &'static BlurPool {
    static POOL: OnceLock<BlurPool> = OnceLock::new();
    POOL.get_or_init(|| {
        let total = thread::available_parallelism()
            .map_or(1, usize::from)
            .min(MAX_THREADS);
        BlurPool::new(total.saturating_sub(1))
    })
}

pub(crate) fn parallelism() -> usize {
    global().parallelism()
}

pub(crate) fn scope<'env, F, R>(f: F) -> R
where
    F: for<'scope> FnOnce(&Scope<'scope, 'env>) -> R,
{
    global().scope(f)
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[test]
    fn parallel_scope_matches_sequential_output() {
        let pool = BlurPool::new(3);
        let input: Vec<u32> = (0..1024).collect();
        let expected: Vec<u32> = input.iter().map(|&x| x.wrapping_mul(31) ^ 0x5a5a).collect();
        let mut actual = vec![0u32; input.len()];
        pool.scope(|scope| {
            for (chunk_idx, out) in actual.chunks_mut(128).enumerate() {
                let src = &input[chunk_idx * 128..chunk_idx * 128 + out.len()];
                scope.spawn(move || {
                    for (dst, &val) in out.iter_mut().zip(src) {
                        *dst = val.wrapping_mul(31) ^ 0x5a5a;
                    }
                });
            }
        });
        assert_eq!(actual, expected);
    }

    #[test]
    fn nested_scopes_never_deadlock() {
        let pool = BlurPool::new(2);
        let counter = AtomicUsize::new(0);
        pool.scope(|outer| {
            for _ in 0..8 {
                outer.spawn(|| {
                    pool.scope(|inner| {
                        for _ in 0..4 {
                            inner.spawn(|| {
                                counter.fetch_add(1, Ordering::Relaxed);
                            });
                        }
                    });
                });
            }
        });
        assert_eq!(counter.load(Ordering::Relaxed), 32);
    }

    #[test]
    fn panicking_job_propagates_and_keeps_pool_healthy() {
        let pool = BlurPool::new(2);
        let completed = AtomicUsize::new(0);
        let caught = catch_unwind(AssertUnwindSafe(|| {
            let completed = &completed;
            pool.scope(|scope| {
                for index in 0..6 {
                    scope.spawn(move || {
                        if index == 2 {
                            panic!("boom");
                        }
                        completed.fetch_add(1, Ordering::Relaxed);
                    });
                }
            });
        }));
        assert!(caught.is_err());
        assert_eq!(completed.load(Ordering::Relaxed), 5);

        // Workers survive and continue running subsequent scopes cleanly.
        let mut after = [0usize; 4];
        pool.scope(|scope| {
            for (index, slot) in after.iter_mut().enumerate() {
                scope.spawn(move || *slot = index + 10);
            }
        });
        assert_eq!(after, [10, 11, 12, 13]);
    }

    #[test]
    fn zero_worker_pool_runs_inline() {
        let pool = BlurPool::new(0);
        assert_eq!(pool.parallelism(), 1);
        let mut values = [0usize; 4];
        pool.scope(|scope| {
            for (index, slot) in values.iter_mut().enumerate() {
                scope.spawn(move || *slot = index * 2);
            }
        });
        assert_eq!(values, [0, 2, 4, 6]);
    }
}
