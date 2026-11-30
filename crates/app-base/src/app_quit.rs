//! Whether the app itself asked to quit or restart.
//!
//! On macOS a quit can also start outside the app: the Dock menu, an Apple Event, or a
//! log out, restart or shutdown. The app tells them apart by this flag, which the
//! platform wrapper in [`crate::zoom`] sets on every quit and restart the app requests.

use std::sync::atomic::{AtomicBool, Ordering};

static REQUESTED: AtomicBool = AtomicBool::new(false);

/// Notes that the app asked to quit or restart. A quit is never taken back.
pub fn mark() {
    REQUESTED.store(true, Ordering::SeqCst);
}

/// True once the app asked to quit or restart.
pub fn requested() -> bool {
    REQUESTED.load(Ordering::SeqCst)
}
