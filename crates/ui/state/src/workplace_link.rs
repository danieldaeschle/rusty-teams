//! Sets the work location when the computer joins the organization's Wi-Fi, as desktop Teams does.

use std::sync::Arc;
use std::time::Duration;

use app_base::diagnostics::SessionDiagnostics;
use app_base::wifi::{self, Reading};
use chatsvc::workplace::{CheckIn, WifiNetwork, WorkplacePolicy, WorkplaceService};
use chrono::Utc;
use session::Session;
use store::Store;
use teams_core::WorkLocationSource;
use tokio::sync::watch;
use tokio::time::Instant;

use crate::backend::{BackendEvent, Engine, EventSender};

/// Teams waits for the network to settle.
const SETTLE: Duration = Duration::from_secs(30);
const LOOK: Duration = Duration::from_secs(5);
const RETRY: Duration = Duration::from_secs(5 * 60);
const KEEP_NETWORKS: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Workplace {
    pub policy: WorkplacePolicy,
    /// The system hides the Wi-Fi from the app.
    pub wifi_hidden: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    CheckIn(WifiNetwork),
    /// On another network: only a location that a check-in has set may go.
    CheckOut,
    Nothing,
}

fn step(reading: &Reading, networks: &[String]) -> Step {
    match reading {
        Reading::Connected(network) if networks.contains(&network.name) => {
            Step::CheckIn(WifiNetwork {
                name: network.name.clone(),
                access_point: network.access_point.clone(),
            })
        }
        Reading::Connected(_) => Step::CheckOut,
        Reading::NotConnected | Reading::NotAllowed => Step::Nothing,
    }
}

pub fn wanted(policy: WorkplacePolicy, chosen: Option<bool>) -> bool {
    policy.allowed && chosen.unwrap_or(policy.on_by_default)
}

pub(crate) async fn run(
    session: Session,
    engine: Arc<Engine>,
    store: Arc<Store>,
    activity: watch::Receiver<bool>,
    events: EventSender,
) {
    if !wifi::supported() {
        return;
    }
    let policy = loop {
        match engine.workplace_policy().await {
            Ok(policy) => break policy,
            Err(_) if events.is_closed() => return,
            Err(_) => tokio::time::sleep(RETRY).await,
        }
    };
    let mut told = Workplace {
        policy,
        wifi_hidden: false,
    };
    let _ = events.send(BackendEvent::Workplace(told));
    if !policy.allowed {
        return;
    }
    // The stored settings can predate this choice; the organization's default must not win over it.
    while engine.refresh_chat_settings().await.is_err() {
        if events.is_closed() {
            return;
        }
        tokio::time::sleep(RETRY).await;
    }
    let mut link = WorkplaceLink {
        session,
        engine,
        networks: None,
        log: events.log().clone(),
    };
    let mut changes = wifi::changes();
    let mut wakes = crate::wake::subscribe();
    let mut listening = true;
    let mut due: Option<Instant> = None;
    let mut was_wanted = false;
    loop {
        tokio::select! {
            change = changes.recv(), if listening => {
                listening = change.is_some();
                due = Some(Instant::now() + SETTLE);
            }
            Some(_) = crate::wake::next(&mut wakes) => due = Some(Instant::now() + SETTLE),
            () = tokio::time::sleep(LOOK) => {}
        }
        if events.is_closed() {
            return;
        }
        let chosen = teams_core::stored_chat_settings(&store)
            .settings()
            .update_location;
        let now_wanted = wanted(policy, chosen);
        if now_wanted && !was_wanted {
            due = Some(Instant::now());
        }
        was_wanted = now_wanted;
        if !now_wanted || !*activity.borrow() || due.is_none_or(|due| Instant::now() < due) {
            continue;
        }
        let Some(endpoint_id) = link.engine.presence_endpoint_id() else {
            continue;
        };
        let reading = wifi::read().await;
        let hidden = reading == Reading::NotAllowed;
        if hidden != told.wifi_hidden {
            told.wifi_hidden = hidden;
            let _ = events.send(BackendEvent::Workplace(told));
        }
        due = match link.apply(&reading, &endpoint_id).await {
            Ok(()) => None,
            Err(error) => {
                link.log.record(format!("work location: {error}"));
                Some(Instant::now() + RETRY)
            }
        };
    }
}

struct WorkplaceLink {
    session: Session,
    engine: Arc<Engine>,
    networks: Option<(Instant, Vec<String>)>,
    log: SessionDiagnostics,
}

impl WorkplaceLink {
    async fn apply(&mut self, reading: &Reading, endpoint_id: &str) -> Result<(), String> {
        if !matches!(reading, Reading::Connected(_)) {
            return Ok(());
        }
        let Some(base) = chatsvc::endpoints::resolve(&self.session).await.location else {
            return Err("no service address".into());
        };
        let service = WorkplaceService::new(&self.session, base);
        let known = self
            .networks
            .as_ref()
            .filter(|(read_at, _)| read_at.elapsed() < KEEP_NETWORKS);
        if known.is_none() {
            let networks = service
                .networks(endpoint_id)
                .await
                .map_err(|error| error.to_string())?;
            self.networks = Some((Instant::now(), networks));
        }
        let networks = self.networks.as_ref().map_or(&[][..], |(_, names)| names);
        match step(reading, networks) {
            Step::CheckIn(network) => {
                let result = service
                    .check_in(endpoint_id, &network, Utc::now())
                    .await
                    .map_err(|error| error.to_string())?;
                self.log.record(match result {
                    CheckIn::Building(_) => "work location: in a building",
                    CheckIn::Office => "work location: in the office",
                    CheckIn::Unknown => "work location: the place is not known",
                });
            }
            Step::CheckOut => {
                let status = self
                    .engine
                    .refresh_own_status()
                    .await
                    .map_err(|error| error.to_string())?;
                let verified = status
                    .work_location
                    .is_some_and(|location| location.source == WorkLocationSource::Verified);
                if !verified {
                    return Ok(());
                }
                service
                    .check_out(endpoint_id)
                    .await
                    .map_err(|error| error.to_string())?;
                self.log.record("work location: left the office network");
            }
            Step::Nothing => return Ok(()),
        }
        let _ = self.engine.refresh_own_status().await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use app_base::wifi::{Network, Reading};
    use chatsvc::workplace::{WifiNetwork, WorkplacePolicy};

    use super::{Step, step, wanted};

    fn on(name: &str) -> Reading {
        Reading::Connected(Network {
            name: name.into(),
            access_point: "00:01:02:03:04:05".into(),
        })
    }

    #[test]
    fn only_the_organizations_networks_check_in() {
        let networks = ["Contoso".to_owned()];
        assert_eq!(
            step(&on("Contoso"), &networks),
            Step::CheckIn(WifiNetwork {
                name: "Contoso".into(),
                access_point: "00:01:02:03:04:05".into(),
            })
        );
        assert_eq!(step(&on("Cafe"), &networks), Step::CheckOut);
        assert_eq!(step(&Reading::NotConnected, &networks), Step::Nothing);
        assert_eq!(step(&Reading::NotAllowed, &networks), Step::Nothing);
    }

    #[test]
    fn the_organization_decides_until_the_user_does() {
        let policy = |allowed, on_by_default| WorkplacePolicy {
            allowed,
            on_by_default,
        };
        assert!(!wanted(policy(true, false), None));
        assert!(wanted(policy(true, true), None));
        assert!(!wanted(policy(true, true), Some(false)));
        assert!(wanted(policy(true, false), Some(true)));
        assert!(!wanted(policy(false, true), Some(true)));
    }
}
