//! Lets a caller check that a Trouter socket still delivers before it relies on it.
//!
//! A socket can die without a close (a network change leaves it half open). The silence limit
//! notices that only after a while; a call that hands out the socket's address in that time never
//! hears back. `confirm` asks the socket to prove itself now: a frame that arrives proves it, a
//! ping that gets no answer makes it reconnect, and the new connection proves itself.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::{Notify, watch};

/// What `confirm` found out.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Confirmed {
    /// The socket answered.
    Alive,
    /// The socket did not answer and a new one connected. Its address is new.
    Reconnected,
    /// Neither happened in time.
    Unconfirmed,
    /// This Trouter client cannot be checked (the in-page one).
    Unsupported,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct Proof {
    count: u64,
    /// Only incremented by a real server frame after a probe or by a new connection;
    /// cached `FRESH_FRAME` checks increment `count` alone so they cannot satisfy wake probes.
    fresh_count: u64,
    /// Kept apart from `count`: a later proof of the new socket must not hide the reconnect.
    reconnects: u64,
}

#[derive(Debug)]
struct Shared {
    probe: Notify,
    /// When set, the next probe must send a real round-trip frame instead of trusting `last_frame`
    /// (needed after wake on OSes where monotonic time pauses during suspend).
    force_probe: AtomicBool,
    proof: watch::Sender<Proof>,
}

/// A handle to check one Trouter connection; cheap to clone.
#[derive(Debug, Clone, Default)]
pub struct Liveness {
    shared: Option<Arc<Shared>>,
}

impl Liveness {
    pub(super) fn checked() -> Liveness {
        Liveness {
            shared: Some(Arc::new(Shared {
                probe: Notify::new(),
                force_probe: AtomicBool::new(false),
                proof: watch::channel(Proof::default()).0,
            })),
        }
    }

    /// Asks the socket to prove it delivers, and waits up to `wait` for the answer.
    pub async fn confirm(&self, wait: Duration) -> Confirmed {
        self.confirm_with(wait, false).await
    }

    /// Like [`confirm`](Self::confirm), but always sends a probe round-trip instead of accepting
    /// a recently received frame timestamp (which may predate sleep on paused monotonic clocks).
    pub async fn confirm_after_wake(&self, wait: Duration) -> Confirmed {
        self.confirm_with(wait, true).await
    }

    async fn confirm_with(&self, wait: Duration, force: bool) -> Confirmed {
        let Some(shared) = &self.shared else {
            return Confirmed::Unsupported;
        };
        let mut proof = shared.proof.subscribe();
        let before = *proof.borrow_and_update();
        if force {
            shared.force_probe.store(true, Ordering::Release);
        }
        shared.probe.notify_one();
        let proven = tokio::time::timeout(
            wait,
            proof.wait_for(|proof| {
                if force {
                    proof.fresh_count > before.fresh_count
                } else {
                    proof.count > before.count
                }
            }),
        )
        .await;
        match proven {
            Ok(Ok(proof)) if proof.reconnects > before.reconnects => Confirmed::Reconnected,
            Ok(Ok(_)) => Confirmed::Alive,
            _ => Confirmed::Unconfirmed,
        }
    }

    /// Resolves when a caller asked for proof; returns whether a real round-trip probe is forced.
    /// Never resolves for an unchecked client.
    pub(super) async fn asked(&self) -> bool {
        match &self.shared {
            Some(shared) => {
                shared.probe.notified().await;
                shared.force_probe.swap(false, Ordering::AcqRel)
            }
            None => std::future::pending().await,
        }
    }

    /// The socket proved it delivers; `reconnected` when it is a new connection, `fresh` when
    /// proven by a server frame received after a probe (rather than a cached `last_frame` check).
    pub(super) fn prove(&self, reconnected: bool, fresh: bool) {
        if let Some(shared) = &self.shared {
            shared.proof.send_modify(|proof| {
                proof.count += 1;
                if reconnected || fresh {
                    proof.fresh_count += 1;
                }
                if reconnected {
                    proof.reconnects += 1;
                }
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_answer_after_the_question_confirms_the_socket() {
        let liveness = Liveness::checked();
        let socket = liveness.clone();
        tokio::spawn(async move {
            socket.asked().await;
            socket.prove(false, false);
        });
        assert_eq!(
            liveness.confirm(Duration::from_secs(5)).await,
            Confirmed::Alive
        );
    }

    #[tokio::test]
    async fn a_new_connection_reports_that_its_address_changed() {
        let liveness = Liveness::checked();
        let socket = liveness.clone();
        tokio::spawn(async move {
            socket.asked().await;
            socket.prove(true, true);
        });
        assert_eq!(
            liveness.confirm(Duration::from_secs(5)).await,
            Confirmed::Reconnected
        );
    }

    #[tokio::test]
    async fn a_reconnect_is_reported_even_when_the_new_socket_proves_itself_again() {
        let liveness = Liveness::checked();
        let socket = liveness.clone();
        tokio::spawn(async move {
            socket.asked().await;
            socket.prove(true, true);
            socket.prove(false, false);
        });
        assert_eq!(
            liveness.confirm(Duration::from_secs(5)).await,
            Confirmed::Reconnected
        );
    }

    #[tokio::test]
    async fn an_old_proof_does_not_count_and_silence_runs_out() {
        let liveness = Liveness::checked();
        liveness.prove(false, true);
        assert_eq!(
            liveness.confirm(Duration::from_millis(50)).await,
            Confirmed::Unconfirmed
        );
    }

    #[tokio::test]
    async fn cached_frame_proof_does_not_satisfy_confirm_after_wake() {
        let liveness = Liveness::checked();
        let socket = liveness.clone();
        tokio::spawn(async move {
            assert!(socket.asked().await);
            // An earlier plain check publishing a cached-frame proof must not satisfy wake.
            socket.prove(false, false);
            tokio::time::sleep(Duration::from_millis(20)).await;
            socket.prove(false, true);
        });
        assert_eq!(
            liveness.confirm_after_wake(Duration::from_secs(2)).await,
            Confirmed::Alive
        );
    }

    #[tokio::test]
    async fn the_in_page_client_cannot_be_checked() {
        assert_eq!(
            Liveness::default().confirm(Duration::from_secs(5)).await,
            Confirmed::Unsupported
        );
        assert_eq!(
            Liveness::default()
                .confirm_after_wake(Duration::from_secs(5))
                .await,
            Confirmed::Unsupported
        );
    }

    #[tokio::test]
    async fn confirm_after_wake_sets_force_and_preserves_it_until_consumed() {
        let liveness = Liveness::checked();
        let socket = liveness.clone();
        let task = tokio::spawn(async move { socket.asked().await });
        tokio::task::yield_now().await;
        assert_eq!(
            liveness.confirm_after_wake(Duration::from_millis(20)).await,
            Confirmed::Unconfirmed
        );
        assert!(task.await.unwrap(), "wake probe must request force=true");
        // A plain confirm afterward must not inherit the consumed force flag.
        let socket = liveness.clone();
        let plain = tokio::spawn(async move {
            let force = socket.asked().await;
            socket.prove(false, false);
            force
        });
        assert_eq!(
            liveness.confirm(Duration::from_secs(2)).await,
            Confirmed::Alive
        );
        assert!(!plain.await.unwrap());
    }
}
