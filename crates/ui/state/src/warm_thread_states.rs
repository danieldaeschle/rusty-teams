use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::StreamExt;
use futures_util::stream;
use store::Sidebar;

use crate::app_state::AppState;
use crate::runtime;

/// As many reads of a channel's thread states at once as Teams web would start, and no more: the
/// first start has no cursor, so every channel is read in full.
const CONCURRENCY: usize = 4;
/// A pass over all channels leaves one read less than this old alone. The sidebar syncs often, and
/// a read from the stored cursor only returns what changed.
const PASS_MIN_AGE: Duration = Duration::from_secs(600);

/// Whether a pass over the channels is running, so a second sidebar sync does not start another.
#[derive(Default)]
pub(crate) struct WarmThreadStates {
    running: Arc<AtomicBool>,
}

/// Clears the running flag when dropped.
struct PassRunning(Arc<AtomicBool>);

impl Drop for PassRunning {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

/// The channels worth reading: not those of a hidden team, and not hidden ones.
fn channel_ids(sidebar: &Sidebar) -> Vec<String> {
    sidebar
        .teams
        .iter()
        .filter(|team| !team.hidden)
        .flat_map(|team| {
            team.channels
                .iter()
                .filter(|channel| !team.hidden_channel_ids.contains(&channel.id))
        })
        .map(|channel| channel.id.clone())
        .collect()
}

/// Runs `read` for every id, `limit` at a time. One that fails or finds nothing does not stop the
/// others: `read` has no result to look at.
async fn read_all<F, Fut>(ids: Vec<String>, limit: usize, read: F)
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = ()>,
{
    stream::iter(ids)
        .map(read)
        .buffer_unordered(limit)
        .collect::<Vec<()>>()
        .await;
}

impl AppState {
    /// Reads the follow and read state of the threads of every channel once the sidebar is known,
    /// as Teams web does at start, so the state of a channel is there before it is opened.
    pub(crate) fn warm_thread_states(&mut self) {
        let Some(engine) = self.engine.clone().filter(|_| !self.mode.demo) else {
            return;
        };
        let ids = channel_ids(&self.sidebar);
        if ids.is_empty() || self.warm_thread_states.running.swap(true, Ordering::AcqRel) {
            return;
        }
        let pass = PassRunning(self.warm_thread_states.running.clone());
        runtime::handle().spawn(async move {
            // Cleared when the task ends, also when it panics or the runtime drops it.
            let _pass = pass;
            read_all(ids, CONCURRENCY, |channel_id| {
                let engine = engine.clone();
                async move { engine.read_thread_states(&channel_id, PASS_MIN_AGE).await }
            })
            .await;
        });
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    use store::{ChannelRecord, Sidebar, SidebarTeam, TeamRecord};

    use super::*;

    fn team(id: &str, hidden: bool, channels: &[&str], hidden_channels: &[&str]) -> SidebarTeam {
        SidebarTeam {
            access: Default::default(),
            team: TeamRecord {
                id: id.to_owned(),
                name: id.to_owned(),
            },
            channels: channels
                .iter()
                .map(|channel| ChannelRecord {
                    id: (*channel).to_owned(),
                    team_id: id.to_owned(),
                    name: (*channel).to_owned(),
                    membership_type: None,
                    last_message_at: None,
                    unread: false,
                })
                .collect(),
            hidden,
            rights: Default::default(),
            hidden_channel_ids: hidden_channels.iter().map(|id| (*id).to_owned()).collect(),
            threaded_channel_ids: Vec::new(),
            notifications: Default::default(),
            mentions: Default::default(),
        }
    }

    #[test]
    fn every_channel_of_a_shown_team_is_read_except_the_hidden_ones() {
        let sidebar = Sidebar {
            teams: vec![
                team("t1", false, &["a", "b", "c"], &["b"]),
                team("t2", true, &["d"], &[]),
                team("t3", false, &["e"], &[]),
            ],
            ..Default::default()
        };
        assert_eq!(channel_ids(&sidebar), ["a", "c", "e"]);
    }

    #[tokio::test]
    async fn at_most_the_limit_run_at_once_and_each_channel_is_read_once() {
        let ids: Vec<String> = (0..10).map(|n| format!("c{n}")).collect();
        let running = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let seen = Arc::new(Mutex::new(Vec::new()));
        read_all(ids, 4, |id| {
            let (running, peak, seen) = (running.clone(), peak.clone(), seen.clone());
            async move {
                let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                peak.fetch_max(now, Ordering::SeqCst);
                tokio::task::yield_now().await;
                tokio::task::yield_now().await;
                running.fetch_sub(1, Ordering::SeqCst);
                seen.lock().unwrap().push(id);
            }
        })
        .await;
        assert_eq!(peak.load(Ordering::SeqCst), 4);
        let mut seen = seen.lock().unwrap().clone();
        seen.sort();
        let mut expected: Vec<String> = (0..10).map(|n| format!("c{n}")).collect();
        expected.sort();
        assert_eq!(seen, expected);
    }

    #[test]
    fn the_running_flag_is_cleared_when_the_pass_ends_or_panics() {
        let flag = Arc::new(AtomicBool::new(true));
        drop(PassRunning(flag.clone()));
        assert!(!flag.load(Ordering::Acquire));
        flag.store(true, Ordering::Release);
        let guard = PassRunning(flag.clone());
        let panicked = std::panic::catch_unwind(move || {
            let _guard = guard;
            panic!("a read failed hard");
        });
        assert!(panicked.is_err());
        assert!(
            !flag.load(Ordering::Acquire),
            "a panic must not block later passes"
        );
    }
}
