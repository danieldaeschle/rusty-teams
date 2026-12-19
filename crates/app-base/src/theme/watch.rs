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
        let sender = self.sender.clone();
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
    use std::time::Duration;

    use futures_util::FutureExt;

    use super::*;

    fn wait_for_change(watcher: &mut ThemeWatcher) -> bool {
        for _ in 0..50 {
            std::thread::sleep(Duration::from_millis(100));
            if watcher.changed().now_or_never().is_some() {
                return true;
            }
        }
        false
    }

    #[test]
    fn a_new_or_replaced_file_in_the_watched_folder_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let mut watcher = ThemeWatcher::new();
        watcher.retarget(vec![dir.path().to_owned()]);
        std::fs::write(dir.path().join("a.toml"), "x").unwrap();
        assert!(wait_for_change(&mut watcher));
        watcher.settle();

        let replacement = dir.path().join("a.toml.tmp");
        std::fs::write(&replacement, "y").unwrap();
        std::fs::rename(&replacement, dir.path().join("a.toml")).unwrap();
        assert!(wait_for_change(&mut watcher));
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
        assert!(wait_for_change(&mut watcher));
    }

    #[test]
    fn retargeting_moves_the_watch() {
        let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let mut watcher = ThemeWatcher::new();
        watcher.retarget(vec![first.path().to_owned()]);
        watcher.retarget(vec![second.path().to_owned()]);
        std::fs::write(first.path().join("a.toml"), "x").unwrap();
        assert!(!wait_for_change(&mut watcher));
        std::fs::write(second.path().join("a.toml"), "x").unwrap();
        assert!(wait_for_change(&mut watcher));
    }
}
