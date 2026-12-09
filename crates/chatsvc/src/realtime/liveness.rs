//! Lets a caller check that a Trouter socket still delivers before it relies on it.
//!
//! A socket can die without a close (a network change leaves it half open). The silence limit
//! notices that only after a while; a call that hands out the socket's address in that time never
//! hears back. `confirm` asks the socket to prove itself now: a frame that arrives proves it, a
//! ping that gets no answer makes it reconnect, and the new connection proves itself.

use std::sync::Arc;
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
    /// Kept apart from `count`: a later proof of the new socket must not hide the reconnect.
    reconnects: u64,
}

#[derive(Debug)]
struct Shared {
    probe: Notify,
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
                proof: watch::channel(Proof::default()).0,
            })),
        }
    }

    /// Asks the socket to prove it delivers, and waits up to `wait` for the answer.
    pub async fn confirm(&self, wait: Duration) -> Confirmed {
        let Some(shared) = &self.shared else {
            return Confirmed::Unsupported;
        };
        let mut proof = shared.proof.subscribe();
        let before = *proof.borrow_and_update();
        shared.probe.notify_one();
        let proven =
            tokio::time::timeout(wait, proof.wait_for(|proof| proof.count > before.count)).await;
        match proven {
            Ok(Ok(proof)) if proof.reconnects > before.reconnects => Confirmed::Reconnected,
            Ok(Ok(_)) => Confirmed::Alive,
            _ => Confirmed::Unconfirmed,
        }
    }

    /// Resolves when a caller asked for proof; never for an unchecked client.
    pub(super) async fn asked(&self) {
        match &self.shared {
            Some(shared) => shared.probe.notified().await,
            None => std::future::pending().await,
        }
    }

    /// The socket proved it delivers; `reconnected` when it is a new connection.
    pub(super) fn prove(&self, reconnected: bool) {
        if let Some(shared) = &self.shared {
            shared.proof.send_modify(|proof| {
                proof.count += 1;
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
            socket.prove(false);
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
            socket.prove(true);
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
            socket.prove(true);
            socket.prove(false);
        });
        assert_eq!(
            liveness.confirm(Duration::from_secs(5)).await,
            Confirmed::Reconnected
        );
    }

    #[tokio::test]
    async fn an_old_proof_does_not_count_and_silence_runs_out() {
        let liveness = Liveness::checked();
        liveness.prove(false);
        assert_eq!(
            liveness.confirm(Duration::from_millis(50)).await,
            Confirmed::Unconfirmed
        );
    }

    #[tokio::test]
    async fn the_in_page_client_cannot_be_checked() {
        assert_eq!(
            Liveness::default().confirm(Duration::from_secs(5)).await,
            Confirmed::Unsupported
        );
    }
}
