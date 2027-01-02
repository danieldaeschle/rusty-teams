//! Tells the app when a theme file changed, without polling.
//!
//! The directories to watch come from [`super::custom::watch_targets`]. A directory that does
//! not exist yet is covered by its nearest existing parent, and [`ThemeWatcher::retarget`] moves
//! the watch once the directory appears or is made again. Directories are watched, not files, because editors
//! and desktops replace a file (or the folder holding it) instead of writing into it.

use std::path::PathBuf;

use futures_channel::mpsc::{UnboundedReceiver, UnboundedSender, unbounded};
use futures_util::StreamExt;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};

pub struct ThemeWatcher {
    sender: UnboundedSender<()>,
    changes: UnboundedReceiver<()>,
    watcher: Option<RecommendedWatcher>,
}

impl ThemeWatcher {
    pub fn new() -> Self {
        let (sender, changes) = unbounded();
        Self {
            sender,
            changes,
            watcher: None,
        }
    }

    /// Watches `targets` instead of what was watched before. Call it after every change: a
    /// folder that was deleted and made again is a new folder to the file system, and a target
    /// that could not be watched is tried again.
    pub fn retarget(&mut self, targets: Vec<PathBuf>) {
        // A stopped filesystem watcher can still deliver a queued callback.
        // Only the new watcher may send to the receiver we read after this call.
        let (sender, changes) = unbounded();
        self.sender = sender.clone();
        self.changes = changes;
        let handler = move |event: notify::Result<notify::Event>| {
            if event.is_ok_and(|event| !event.kind.is_access()) {
                let _ = sender.unbounded_send(());
            }
        };
        self.watcher = notify::recommended_watcher(handler)
            .ok()
            .map(|mut watcher| {
                for target in &targets {
                    if let Err(error) = watcher.watch(target, RecursiveMode::NonRecursive) {
                        log::warn!("cannot watch {}: {error}", target.display());
                    }
                }
                watcher
            });
    }

    /// Waits for a change. `false` when the watcher can never report again.
    pub async fn changed(&mut self) -> bool {
        self.changes.next().await.is_some()
    }

    /// Drops the changes reported so far, once a burst of them has been taken in one go.
    pub fn settle(&mut self) {
        while self.changes.try_recv().is_ok() {}
    }
}

impl Default for ThemeWatcher {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use futures_util::FutureExt;

    use super::*;

    /// As long as a change may take on a busy computer.
    const LATEST: Duration = Duration::from_secs(5);
    /// When a change is expected not to come.
    const SOON: Duration = Duration::from_secs(1);

    fn wait_for_change(watcher: &mut ThemeWatcher, at_most: Duration) -> bool {
        let started = Instant::now();
        while started.elapsed() < at_most {
            std::thread::sleep(Duration::from_millis(20));
            if watcher.changed().now_or_never() == Some(true) {
                return true;
            }
        }
        false
    }

    /// macOS can still report that the watched folder itself was just made.
    fn wait_until_quiet(watcher: &mut ThemeWatcher) {
        while wait_for_change(watcher, SOON) {}
    }

    #[test]
    fn a_new_or_replaced_file_in_the_watched_folder_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let mut watcher = ThemeWatcher::new();
        watcher.retarget(vec![dir.path().to_owned()]);
        wait_until_quiet(&mut watcher);
        std::fs::write(dir.path().join("a.toml"), "x").unwrap();
        assert!(wait_for_change(&mut watcher, LATEST));
        watcher.settle();

        let replacement = dir.path().join("a.toml.tmp");
        std::fs::write(&replacement, "y").unwrap();
        std::fs::rename(&replacement, dir.path().join("a.toml")).unwrap();
        assert!(wait_for_change(&mut watcher, LATEST));
    }

    #[test]
    fn a_replaced_subfolder_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("theme")).unwrap();
        let mut watcher = ThemeWatcher::new();
        watcher.retarget(vec![dir.path().to_owned()]);
        std::fs::create_dir(dir.path().join("next")).unwrap();
        watcher.settle();
        std::fs::remove_dir_all(dir.path().join("theme")).unwrap();
        std::fs::rename(dir.path().join("next"), dir.path().join("theme")).unwrap();
        assert!(wait_for_change(&mut watcher, LATEST));
    }

    #[test]
    fn retarget_ignores_queued_notifications_from_the_previous_watcher() {
        let mut watcher = ThemeWatcher::new();
        let old_sender = watcher.sender.clone();
        old_sender.unbounded_send(()).unwrap();
        watcher.retarget(Vec::new());

        assert!(old_sender.unbounded_send(()).is_err());
        assert_eq!(watcher.changed().now_or_never(), None);
        watcher.sender.unbounded_send(()).unwrap();
        assert_eq!(watcher.changed().now_or_never(), Some(true));
    }

    #[test]
    fn retargeting_moves_the_watch() {
        let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut watcher = ThemeWatcher::new();
        watcher.retarget(vec![first.path().to_owned()]);
        watcher.retarget(vec![second.path().to_owned()]);
        wait_until_quiet(&mut watcher);
        std::fs::write(first.path().join("a.toml"), "x").unwrap();
        assert!(!wait_for_change(&mut watcher, SOON));
        std::fs::write(second.path().join("a.toml"), "x").unwrap();
        assert!(wait_for_change(&mut watcher, LATEST));
    }
}
