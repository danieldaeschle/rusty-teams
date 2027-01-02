mod callback;
mod event;
mod host;
mod liveness;
mod native;
pub mod proxy;
mod runner;

use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use futures_util::Stream;
use session::{App, Session};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::task::JoinHandle;

pub use callback::{CallbackReplier, TrouterCallback};
pub use event::{
    EventKind, MessageEvent, PresenceUpdate, RealtimeEvent, StatusEvent, StatusKind,
    SuggestedRepliesEvent, TrouterEndpoint, TypingEvent, decode_payload,
};
pub use host::{DEFAULT_TROUTER_HOST, PERSONAL_TROUTER_HOST, is_trouter_host};
pub use liveness::{Confirmed, Liveness};
pub use runner::wait_pending_cleanup;

use crate::error::Result;
use native::NativeTrouter;
use runner::{Runner, attach};

const STOP_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone)]
pub struct RealtimeConfig {
    pub app: App,
    pub host: Option<String>,
    pub default_host: String,
    pub discover_host: bool,
    pub ensure_interval: Duration,
    pub navigation_settle: Duration,
    pub max_reattach_backoff: Duration,
    pub instance: InstanceNames,
    pub forward_callbacks: bool,
    pub ringable: bool,
    pub initially_active: bool,
    pub native: bool,
    /// Wakes the native reconnect backoff early, e.g. from the banner's Retry action.
    pub retry: Option<Arc<Notify>>,
    /// Keeps the native client trying while Microsoft refuses the login, for a caller that does
    /// not start a new client itself. Otherwise the refusal ends the event stream.
    pub outlast_refused_login: bool,
}

/// Page globals of one Trouter client; a second client in the same tab needs its own names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceNames {
    pub global: String,
    pub binding: String,
    pub endpoint_storage_key: String,
}

impl Default for InstanceNames {
    fn default() -> Self {
        InstanceNames {
            global: runner::DEFAULT_GLOBAL_NAME.to_owned(),
            binding: runner::DEFAULT_BINDING_NAME.to_owned(),
            endpoint_storage_key: runner::DEFAULT_EPID_KEY.to_owned(),
        }
    }
}

impl Default for RealtimeConfig {
    fn default() -> Self {
        RealtimeConfig {
            app: App::Teams,
            host: None,
            default_host: DEFAULT_TROUTER_HOST.to_owned(),
            discover_host: true,
            ensure_interval: Duration::from_secs(30),
            navigation_settle: Duration::from_millis(1500),
            max_reattach_backoff: Duration::from_secs(30),
            instance: InstanceNames::default(),
            forward_callbacks: false,
            ringable: false,
            initially_active: false,
            native: std::env::var_os("TEAMS_PAGE_TROUTER").is_none(),
            retry: None,
            outlast_refused_login: false,
        }
    }
}

pub struct Realtime {
    host: String,
    registrar: String,
    events: mpsc::UnboundedReceiver<RealtimeEvent>,
    callbacks: Option<mpsc::UnboundedReceiver<TrouterCallback>>,
    replier: CallbackReplier,
    activity: watch::Sender<bool>,
    resend: Arc<Notify>,
    stop: Option<oneshot::Sender<oneshot::Sender<()>>>,
    task: Option<JoinHandle<()>>,
    liveness: Liveness,
    native: bool,
}

impl RealtimeConfig {
    /// Teams Free realtime: page-fetch only, in-page SkypeToken, no work auth or host discovery.
    pub fn personal() -> Self {
        RealtimeConfig {
            app: App::Personal,
            default_host: PERSONAL_TROUTER_HOST.to_owned(),
            discover_host: false,
            native: false,
            initially_active: true,
            instance: InstanceNames {
                global: "__chatsvcPersonalTrouter".to_owned(),
                binding: "__chatsvcPersonalRealtime".to_owned(),
                endpoint_storage_key: "__chatsvcPersonalEpid".to_owned(),
            },
            ..RealtimeConfig::default()
        }
    }
}

impl Realtime {
    /// Works on a parked tab (same origin, localStorage readable); the CDP attachment keeps the tab of a work account from being parked.
    pub async fn start(session: &Session) -> Result<Realtime> {
        Self::start_with(session, RealtimeConfig::default()).await
    }

    pub async fn start_with(session: &Session, config: RealtimeConfig) -> Result<Realtime> {
        let session = session.clone();
        let (host, registrar) = host::resolve(&session, &config).await;
        let (output, events) = mpsc::unbounded_channel();
        let (callback_output, callbacks) = mpsc::unbounded_channel();
        let (reply_sender, replies) = mpsc::unbounded_channel();
        let (activity, activity_receiver) = watch::channel(config.initially_active);
        let resend = Arc::new(Notify::new());
        let (stop, stop_receiver) = oneshot::channel();
        let pipes = runner::CallbackPipes {
            output: callback_output,
            replies,
        };
        // Personal must never touch the work IC3 token, even when TEAMS_PAGE_TROUTER is unset.
        log::info!(
            "realtime: starting trouter host {host}, registrar host {}",
            crate::endpoints::registrar_host(&registrar)
        );
        let native = config.native && config.app != App::Personal;
        let liveness = if native {
            Liveness::checked()
        } else {
            Liveness::default()
        };
        let task = if native {
            let mut trouter = NativeTrouter::new(
                session,
                config,
                host.clone(),
                registrar.clone(),
                output,
                pipes,
                activity_receiver,
                resend.clone(),
                liveness.clone(),
            );
            trouter.token().await?;
            tokio::spawn(trouter.run(stop_receiver))
        } else {
            let script = runner::PageScript::new(&config);
            let attached = attach(&session, &script, config.app).await?;
            let mut runner = Runner::new(
                session,
                config,
                script,
                host.clone(),
                registrar.clone(),
                output,
                pipes,
                activity_receiver,
                resend.clone(),
            );
            if let Err(error) = runner.ensure().await {
                attached.shutdown().await;
                return Err(error.into());
            }
            tokio::spawn(runner.run(attached, stop_receiver))
        };
        Ok(Realtime {
            host,
            registrar,
            events,
            callbacks: Some(callbacks),
            replier: CallbackReplier {
                sender: reply_sender,
            },
            activity,
            resend,
            stop: Some(stop),
            task: Some(task),
            liveness,
            native,
        })
    }

    /// Checks that the socket still delivers; see [`Liveness::confirm`].
    pub fn liveness(&self) -> Liveness {
        self.liveness.clone()
    }

    pub fn host(&self) -> &str {
        &self.host
    }

    pub fn registrar(&self) -> &str {
        &self.registrar
    }

    pub async fn recv(&mut self) -> Option<RealtimeEvent> {
        self.events.recv().await
    }

    /// Callbacks only flow when `forward_callbacks` is set; the receiver can be taken once.
    pub fn take_callbacks(&mut self) -> Option<mpsc::UnboundedReceiver<TrouterCallback>> {
        self.callbacks.take()
    }

    pub fn callback_replier(&self) -> CallbackReplier {
        self.replier.clone()
    }

    pub fn set_activity(&self, active: bool) {
        self.activity.send_replace(active);
    }

    pub fn resend_activity(&self) {
        self.resend.notify_one();
    }

    /// Requests socket closure and registration cleanup. Native cleanup may
    /// finish asynchronously after the wait expires. The page runner must finish
    /// before a replacement can safely install its browser binding.
    pub async fn stop(self) {
        self.stop_within(STOP_TIMEOUT).await;
    }

    async fn stop_within(mut self, limit: Duration) {
        if let Some(stop) = self.stop.take() {
            let (done, _finished) = oneshot::channel();
            let _ = stop.send(done);
        }
        if let Some(mut task) = self.task.take() {
            if self.native {
                // The native runner owns its endpoint and can finish teardown after stop returns.
                let _ = tokio::time::timeout(limit, &mut task).await;
            } else {
                // Do not release a page attachment while it can still mutate the shared binding.
                let _ = task.await;
            }
        }
    }
}

impl Drop for Realtime {
    fn drop(&mut self) {
        if !self.native
            && let Some(task) = self.task.take()
        {
            drop(self.stop.take());
            runner::track_pending_cleanup(task);
        }
    }
}

impl Stream for Realtime {
    type Item = RealtimeEvent;

    fn poll_next(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
    ) -> Poll<Option<RealtimeEvent>> {
        self.events.poll_recv(context)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn stop_returns_at_deadline_but_retains_deferred_cleanup() {
        let (_output, events) = mpsc::unbounded_channel();
        let (_callback_output, callbacks) = mpsc::unbounded_channel();
        let (reply_sender, _replies) = mpsc::unbounded_channel();
        let (activity, _activity_receiver) = watch::channel(false);
        let resend = Arc::new(Notify::new());
        let (stop, mut stop_receiver) = oneshot::channel::<oneshot::Sender<()>>();
        let (release, cleanup) = oneshot::channel();
        let (cleaned, finished) = oneshot::channel();
        let task = tokio::spawn(async move {
            let done = (&mut stop_receiver).await.unwrap();
            cleanup.await.unwrap();
            let _ = done.send(());
            cleaned.send(()).unwrap();
        });
        let realtime = Realtime {
            host: String::new(),
            registrar: String::new(),
            events,
            callbacks: Some(callbacks),
            replier: CallbackReplier {
                sender: reply_sender,
            },
            activity,
            resend,
            stop: Some(stop),
            task: Some(task),
            liveness: Liveness::default(),
            native: true,
        };
        tokio::time::timeout(
            Duration::from_secs(2),
            realtime.stop_within(Duration::from_millis(50)),
        )
        .await
        .expect("stop returned promptly while cleanup was pending");
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(2), finished)
            .await
            .expect("deferred cleanup ran")
            .unwrap();
    }
}
