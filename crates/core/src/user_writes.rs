use std::sync::atomic::{AtomicU64, Ordering};

/// The user's writes to one part of the sidebar state, which a refresh also reads from the server.
/// A refresh whose read overlapped a write answers with the state from before it, and the app has
/// already shown the user's change, so the refresh must drop its answer.
#[derive(Default)]
pub(crate) struct UserWrites {
    /// Bumped when a write starts and when it ends.
    changes: AtomicU64,
    in_flight: AtomicU64,
    /// Woken when the last running write ends.
    idle: tokio::sync::Notify,
}

impl UserWrites {
    /// Taken before a read, for `none_since` after it.
    pub(crate) fn mark(&self) -> u64 {
        self.changes.load(Ordering::SeqCst)
    }

    /// No write started, ended or is still running since `mark`.
    pub(crate) fn none_since(&self, mark: u64) -> bool {
        self.in_flight.load(Ordering::SeqCst) == 0 && self.changes.load(Ordering::SeqCst) == mark
    }

    /// Returns once no write is running.
    pub(crate) async fn idle(&self) {
        loop {
            let notified = self.idle.notified();
            tokio::pin!(notified);
            // Registered before the check, so a write ending in between still wakes it.
            notified.as_mut().enable();
            if self.in_flight.load(Ordering::SeqCst) == 0 {
                return;
            }
            notified.await;
        }
    }

    /// A write that lasts until the returned value is dropped, failed or not.
    pub(crate) fn begin(&self) -> UserWrite<'_> {
        self.in_flight.fetch_add(1, Ordering::SeqCst);
        self.changes.fetch_add(1, Ordering::SeqCst);
        UserWrite { writes: self }
    }
}

pub(crate) struct UserWrite<'a> {
    writes: &'a UserWrites,
}

impl Drop for UserWrite<'_> {
    fn drop(&mut self) {
        self.writes.changes.fetch_add(1, Ordering::SeqCst);
        if self.writes.in_flight.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.writes.idle.notify_waiters();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::UserWrites;

    #[test]
    fn a_read_is_stale_once_a_write_overlaps_it() {
        let writes = UserWrites::default();
        let mark = writes.mark();
        assert!(writes.none_since(mark));

        let write = writes.begin();
        assert!(!writes.none_since(mark), "a write started during the read");
        let during = writes.mark();
        assert!(!writes.none_since(during), "a write still running");
        drop(write);
        assert!(!writes.none_since(during), "a write ended during the read");

        let after = writes.mark();
        assert!(
            writes.none_since(after),
            "a write that ended before the read"
        );
    }
}
