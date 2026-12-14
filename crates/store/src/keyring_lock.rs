//! One keyring access at a time across the process.
//!
//! The calendar sources load together, and each may read or write a secret. On a locked
//! Secret Service or keychain, two accesses in flight at once can show two unlock prompts;
//! an access that waits for the first one finds the keyring already unlocked.

use std::sync::{Mutex, MutexGuard};

static KEYRING: Mutex<()> = Mutex::new(());

/// Wait for the keyring turn. Call only on the blocking pool (`spawn_blocking`): the wait
/// can last as long as another caller's unlock prompt. Never across an await.
pub fn keyring_lock() -> MutexGuard<'static, ()> {
    KEYRING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// The keyring turn if it is free, else `None`. For sync, UI-thread and runtime-worker
/// callers, which must never wait out a prompt: they go ahead without the turn, at the
/// cost of a possible second prompt.
pub fn try_keyring_lock() -> Option<MutexGuard<'static, ()>> {
    match KEYRING.try_lock() {
        Ok(guard) => Some(guard),
        Err(std::sync::TryLockError::Poisoned(poisoned)) => Some(poisoned.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::{keyring_lock, try_keyring_lock};

    #[test]
    fn concurrent_accesses_never_overlap() {
        let inside = AtomicUsize::new(0);
        let most = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    let _turn = keyring_lock();
                    let now = inside.fetch_add(1, Ordering::SeqCst) + 1;
                    most.fetch_max(now, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(50));
                    inside.fetch_sub(1, Ordering::SeqCst);
                });
            }
        });
        assert_eq!(most.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_taken_turn_never_blocks_the_try() {
        let _turn = keyring_lock();
        let other_got_it =
            std::thread::scope(|scope| scope.spawn(|| try_keyring_lock().is_some()).join());
        assert!(!other_got_it.unwrap());
    }
}
