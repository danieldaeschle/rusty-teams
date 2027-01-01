//! Keeps an org that is not open in the window live for notifications, like Teams does for other orgs:
//! its own realtime socket, and a toast for every new chat message from someone else.
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use app_base::diagnostics::SessionDiagnostics;
use app_base::orgs::Org;
use chatsvc::{
    ChatListing, Confirmed, Conversations, EventKind, Realtime, RealtimeConfig, RealtimeEvent,
    messages::MessageTransport,
};
use serde_json::Value;
use session::Session;
use tokio::sync::{Notify, broadcast};
use tokio::time::Instant;

use crate::backend::{BackendEvent, EventSender};

const RETRY: Duration = Duration::from_secs(30);
/// First backoff when the org refuses to renew the session (multi-factor sign-in, revoked consent,
/// or a proxy blocking tokens). Longer than the managed browser's 180 s idle sleep window so a
/// refused secondary org does not keep resetting park/sleep timers right after startup.
const REFUSED_RETRY: Duration = Duration::from_secs(5 * 60);
/// How often a due retry looks whether the browser is awake. Shorter than the 180 s it stays awake
/// after the last use, so no waking is missed. Looking costs no request.
const RESTING_CHECK: Duration = Duration::from_secs(60);
/// Refused retries double from [`REFUSED_RETRY`] up to this cap.
const REFUSED_RETRY_MAX: Duration = Duration::from_secs(30 * 60);
/// Other failures double the wait too, but only up to this: each start looks up a token in the tab.
const OTHER_RETRY_MAX: Duration = Duration::from_secs(5 * 60);
/// The log gets the first other failure and then every 2nd (about every 10 minutes once the
/// wait is at its cap), so a change of cause still shows.
const LOG_EVERY: u32 = 2;
const PREVIEW_CHARS: usize = 200;
/// A chat can be muted or unmuted in another client. Asked only when a message comes.
const MUTES_KEPT: Duration = Duration::from_secs(60);
/// Chats only, like the default Teams settings for other orgs; channel posts and system threads stay quiet.
const CHANNEL_SUFFIX: &str = "@thread.tacv2";
const SYSTEM_PREFIX: &str = "48:";
const MESSAGE_TYPES: [&str; 2] = ["RichText/Html", "Text"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrgMessage {
    pub org: Org,
    pub conversation_id: String,
    pub message_id: String,
    pub chat_title: String,
    pub sender_name: String,
    pub preview: String,
    pub direct: bool,
}

/// Which chats of the org are muted, and when each was last looked up.
#[derive(Default)]
struct Mutes(HashMap<String, (bool, Instant)>);

impl Mutes {
    async fn is_muted<T: MessageTransport>(
        &mut self,
        conversations: &Conversations<T>,
        conversation_id: &str,
    ) -> bool {
        let known = self.0.get(conversation_id).copied();
        let states = match known {
            Some((muted, at)) if at.elapsed() < MUTES_KEPT => return muted,
            // The chat just got a message, so it is among the latest.
            Some(_) => conversations.recent_conversation_states().await,
            None => conversations.conversation_states().await,
        };
        if known.is_none() && states.is_err() {
            return false;
        }
        let now = Instant::now();
        // A failed read, or one without this chat, keeps the old value and waits as well.
        let muted = known.is_some_and(|(muted, _)| muted);
        self.0.insert(conversation_id.to_owned(), (muted, now));
        let states = states.unwrap_or_default().into_iter();
        self.0
            .extend(states.map(|state| (state.id, (state.muted, now))));
        self.0[conversation_id].0
    }
}

pub(crate) async fn watch(
    session: Session,
    org: Org,
    me: Option<String>,
    own_elsewhere: Vec<String>,
    events: EventSender,
) {
    watch_with_wake(
        session,
        org,
        me,
        own_elsewhere,
        events,
        crate::wake::subscribe(),
    )
    .await;
}

async fn watch_with_wake(
    session: Session,
    org: Org,
    me: Option<String>,
    own_elsewhere: Vec<String>,
    events: EventSender,
    mut wake_rx: broadcast::Receiver<crate::wake::WakeEvent>,
) {
    let me = match me {
        Some(me) => Some(me),
        None => own_object_id(&session, events.log()).await,
    };
    let own_ids: Vec<String> = me
        .into_iter()
        .chain(own_elsewhere)
        .filter(|user_id| !user_id.is_empty())
        .collect();
    let listing = ChatListing::new(&session);
    let conversations = Conversations::new(&session);
    let retry = Arc::new(Notify::new());
    let mut mutes = Mutes::default();
    let mut failures = Failures::default();
    // Whether the app was told this org needs sign-in; failures of another kind in between
    // must not leave the sign on.
    let mut told_sign_in = false;
    // same for the sign that the proxy blocks this org
    let mut told_blocked = false;
    loop {
        let skip_reason = retry_skip_reason(told_blocked, told_sign_in);
        if should_skip_while_resting(skip_reason, session.transport().resting()) {
            tokio::time::sleep(RESTING_CHECK).await;
            continue;
        }
        let config = RealtimeConfig {
            retry: Some(retry.clone()),
            ..RealtimeConfig::default()
        };
        let (start, woke) =
            crate::live_backoff::noticing_resume(Realtime::start_with(&session, config)).await;
        match start {
            Ok(mut realtime) => {
                if std::mem::take(&mut told_blocked)
                    && events
                        .send(BackendEvent::OrgLiveBlocked {
                            org_id: org.id.clone(),
                            blocked: false,
                        })
                        .is_err()
                {
                    return;
                }
                if std::mem::take(&mut told_sign_in)
                    && events
                        .send(BackendEvent::OrgSignIn {
                            org_id: org.id.clone(),
                            needed: false,
                        })
                        .is_err()
                {
                    return;
                }
                if let Some(tries) = failures.recovered() {
                    events.record(format!(
                        "orgs: live updates for another org work again after {tries} failed tries"
                    ));
                }
                let liveness = realtime.liveness();
                let mut probe_task: Option<crate::wake::AbortOnDrop> = None;
                let mut wake_open = true;
                // Ignore wake events queued while this fresh connection was starting.
                while wake_rx.try_recv().is_ok() {}
                loop {
                    let event = tokio::select! {
                        event = realtime.recv() => event,
                        wake = crate::wake::next(&mut wake_rx), if wake_open => {
                            let Some(wake_event) = wake else {
                                wake_open = false;
                                continue;
                            };
                            if probe_task.as_ref().is_some_and(|task| !task.is_finished()) {
                                events.record("wake: guest org probe skipped (already in flight)");
                                continue;
                            }
                            let liveness = liveness.clone();
                            let retry = retry.clone();
                            let events = events.clone();
                            probe_task = Some(crate::wake::AbortOnDrop(tokio::spawn(async move {
                                let started = Instant::now();
                                let outcome =
                                    liveness.confirm_after_wake(crate::wake::CONFIRM_WAIT).await;
                                events.record(format!(
                                    "wake: guest org probe {outcome:?} in {}ms (source={})",
                                    started.elapsed().as_millis(),
                                    wake_event.source
                                ));
                                if outcome == Confirmed::Unsupported {
                                    retry.notify_one();
                                }
                            })));
                            continue;
                        }
                    };
                    let Some(event) = event else { break };
                    let RealtimeEvent::Message(event) = event else {
                        continue;
                    };
                    let (EventKind::NewMessage, Some(conversation_id), Some(message_id)) =
                        (event.kind, event.conversation_id, event.message_id)
                    else {
                        continue;
                    };
                    if !is_chat(&conversation_id) {
                        continue;
                    }
                    if mutes.is_muted(&conversations, &conversation_id).await {
                        continue;
                    }
                    let Ok(message) = listing.message(&conversation_id, &message_id).await else {
                        continue;
                    };
                    let conversation = listing.conversation(&conversation_id).await.ok();
                    let parsed = org_message(
                        &org,
                        &own_ids,
                        &conversation_id,
                        &message_id,
                        &message,
                        conversation.as_ref(),
                    );
                    if let Some(parsed) = parsed
                        && events.send(BackendEvent::OrgMessage(parsed)).is_err()
                    {
                        drop(probe_task);
                        return;
                    }
                }
                drop(probe_task);
            }
            Err(error) => {
                if matches!(&error, chatsvc::Error::Session(inner) if inner.account_removed()) {
                    events.record(format!(
                        "orgs: the account is no longer in another org, stopped watching it: {error}"
                    ));
                    let _ = events.send(BackendEvent::OrgGone(org.id.clone()));
                    return;
                }
                if woke && !told_blocked && !told_sign_in {
                    failures = Failures::default();
                }
                let refused = crate::backend::live_start_refused(&error);
                let blocked = crate::backend::live_start_blocked_by_proxy(&error);
                if blocked != told_blocked
                    && events
                        .send(BackendEvent::OrgLiveBlocked {
                            org_id: org.id.clone(),
                            blocked,
                        })
                        .is_err()
                {
                    return;
                }
                told_blocked = blocked;
                if refused
                    && !std::mem::replace(&mut told_sign_in, true)
                    && events
                        .send(BackendEvent::OrgSignIn {
                            org_id: org.id.clone(),
                            needed: true,
                        })
                        .is_err()
                {
                    return;
                }
                // the proxy lets it not trough soon either, so it waits as long as a refusal
                if let Some(tries) = failures.failed(refused || blocked) {
                    events.record(format!(
                        "orgs: live updates for another org failed (try {tries}, next in {} s): {error}",
                        failures.wait().as_secs()
                    ));
                }
            }
        }
        let skip_reason = retry_skip_reason(told_blocked, told_sign_in);
        let wait = crate::live_backoff::jittered(failures.wait());
        if wait_for_org_retry(events.log(), wait, skip_reason, &mut wake_rx).await {
            failures.resumed();
        }
    }
}

fn retry_skip_reason(told_blocked: bool, told_sign_in: bool) -> Option<&'static str> {
    if told_blocked {
        Some("blocked")
    } else if told_sign_in {
        Some("sign-in required")
    } else {
        None
    }
}

/// A secondary org that already refused token renewal or is blocked by a proxy must not wake a
/// managed browser that the host intentionally put to sleep (`Transport::resting`).
fn should_skip_while_resting(skip_reason: Option<&str>, resting: bool) -> bool {
    skip_reason.is_some() && resting
}

/// Waits between guest-org reconnect attempts. Blocked or sign-in-required orgs keep their full
/// backoff on wake so short sleeps do not hammer refused tenants.
async fn wait_for_org_retry(
    log: &SessionDiagnostics,
    wait: Duration,
    skip_reason: Option<&'static str>,
    wake_rx: &mut broadcast::Receiver<crate::wake::WakeEvent>,
) -> bool {
    let sleep = async {
        if skip_reason.is_some() {
            tokio::time::sleep(wait).await;
            false
        } else {
            crate::live_backoff::sleep_noticing_resume(wait).await
        }
    };
    tokio::pin!(sleep);
    let mut wake_open = true;
    loop {
        tokio::select! {
            resumed = &mut sleep => return resumed,
            wake = crate::wake::next(wake_rx), if wake_open => {
                let Some(event) = wake else {
                    wake_open = false;
                    continue;
                };
                if let Some(reason) = skip_reason {
                    log.record(format!(
                        "wake: guest org retry skipped ({reason}, source={})",
                        event.source
                    ));
                    continue;
                }
                log.record(format!(
                    "wake: guest org retry triggered (source={})",
                    event.source
                ));
                return true;
            }
        }
    }
}

/// Failed starts in a row, by kind.
#[derive(Debug, Default)]
struct Failures {
    refused: u32,
    other: u32,
}

impl Failures {
    /// Counts a failure; the number of tries in a row when it should be logged. A refused
    /// session is logged every time: its wait grows, so that stays rare.
    fn failed(&mut self, refused: bool) -> Option<u32> {
        if refused {
            self.other = 0;
            self.refused += 1;
            Some(self.refused)
        } else {
            self.refused = 0;
            self.other += 1;
            (self.other == 1 || self.other % LOG_EVERY == 0).then_some(self.other)
        }
    }

    /// After a resume from system sleep the wait starts over. One failure stays counted, so a start
    /// that works now is still logged as a recovery; another failure waits twice the base.
    fn resumed(&mut self) {
        self.other = self.other.min(1);
        self.refused = self.refused.min(1);
    }

    /// The failed tries before a start that works, if there were any.
    fn recovered(&mut self) -> Option<u32> {
        let tries = self.refused + self.other;
        *self = Failures::default();
        (tries > 0).then_some(tries)
    }

    fn wait(&self) -> Duration {
        if self.refused == 0 {
            return crate::live_backoff::doubling(RETRY, OTHER_RETRY_MAX, self.other);
        }
        crate::live_backoff::doubling(REFUSED_RETRY, REFUSED_RETRY_MAX, self.refused)
    }
}

/// My user id in every org of the account. A chat that a guest org lists can carry what I wrote
/// under my home id, so a watch needs more than my id in its own org.
pub(crate) async fn own_ids(
    home: &Session,
    tenants: &[chatsvc::Tenant],
    log: &SessionDiagnostics,
) -> Vec<String> {
    let mut user_ids: Vec<String> = tenants
        .iter()
        .filter_map(|tenant| tenant.user_id.clone())
        .collect();
    let home_is_known = tenants
        .iter()
        .any(|tenant| tenant.home && tenant.user_id.is_some());
    if !home_is_known && let Some(home_id) = own_object_id(home, log).await {
        user_ids.push(home_id);
    }
    user_ids
}

pub(crate) async fn own_object_id(session: &Session, log: &SessionDiagnostics) -> Option<String> {
    match graph::Graph::new(session.clone()).me().await {
        Ok(user) => Some(user.id.to_ascii_lowercase()),
        Err(error) => {
            log.record(format!("orgs: own id in another org not read: {error}"));
            None
        }
    }
}

fn is_chat(conversation_id: &str) -> bool {
    !conversation_id.starts_with(SYSTEM_PREFIX) && !conversation_id.ends_with(CHANNEL_SUFFIX)
}

fn org_message(
    org: &Org,
    own_ids: &[String],
    conversation_id: &str,
    message_id: &str,
    message: &Value,
    conversation: Option<&Value>,
) -> Option<OrgMessage> {
    let message_type = message["messagetype"].as_str()?;
    if !MESSAGE_TYPES.contains(&message_type) {
        return None;
    }
    let from = message["from"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if own_ids.iter().any(|mine| from.ends_with(mine.as_str())) {
        return None;
    }
    let sender_name = message["imdisplayname"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let text = store::plain_text(message["content"].as_str().unwrap_or_default());
    let preview: String = text.trim().chars().take(PREVIEW_CHARS).collect();
    if preview.is_empty() {
        return None;
    }
    let properties = conversation.map(|conversation| &conversation["threadProperties"]);
    let topic = properties
        .and_then(|properties| properties["topic"].as_str())
        .map(str::trim)
        .filter(|topic| !topic.is_empty());
    let direct = properties
        .and_then(|properties| properties["uniquerosterthread"].as_str())
        .is_some_and(|flag| flag == "true")
        || conversation_id.ends_with("@unq.gbl.spaces");
    Some(OrgMessage {
        org: org.clone(),
        conversation_id: conversation_id.to_owned(),
        message_id: message_id.to_owned(),
        chat_title: topic.unwrap_or(&sender_name).to_owned(),
        sender_name,
        preview,
        direct,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::{Cell, RefCell};

    /// Answers every request with these chats, muted or not. `None` refuses.
    #[derive(Default)]
    struct Listed {
        chats: RefCell<Option<Vec<(&'static str, bool)>>>,
        requests: Cell<usize>,
    }

    impl MessageTransport for &Listed {
        async fn send(&self, _: session::Request) -> chatsvc::Result<session::ApiResponse> {
            self.requests.set(self.requests.get() + 1);
            let chats = self.chats.borrow();
            let listed = chats.iter().flatten().map(
                |(id, muted)| json!({"id": id, "properties": {"alerts": (!muted).to_string()}}),
            );
            Ok(session::ApiResponse {
                status: if chats.is_some() { 200 } else { 500 },
                body: json!({"conversations": listed.collect::<Vec<_>>()}),
                retry_after: None,
            })
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_chat_muted_in_another_client_goes_quiet() {
        let listed = Listed::default();
        listed.chats.replace(Some(vec![("19:a", false)]));
        let conversations = Conversations::with_transport(&listed, "emea");
        let mut mutes = Mutes::default();
        assert!(!mutes.is_muted(&conversations, "19:a").await);
        listed.chats.replace(Some(vec![("19:a", true)]));
        assert!(!mutes.is_muted(&conversations, "19:a").await);
        assert_eq!(listed.requests.get(), 1);
        tokio::time::advance(MUTES_KEPT).await;
        assert!(mutes.is_muted(&conversations, "19:a").await);
        assert_eq!(listed.requests.get(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn a_chat_that_a_refresh_did_not_list_is_looked_up_again() {
        let listed = Listed::default();
        (listed.chats).replace(Some(vec![("19:a", false), ("19:b", false)]));
        let conversations = Conversations::with_transport(&listed, "emea");
        let mut mutes = Mutes::default();
        assert!(!mutes.is_muted(&conversations, "19:b").await);
        tokio::time::advance(MUTES_KEPT).await;
        listed.chats.replace(Some(vec![("19:a", false)]));
        assert!(!mutes.is_muted(&conversations, "19:a").await);
        listed.chats.replace(Some(vec![("19:b", true)]));
        assert!(mutes.is_muted(&conversations, "19:b").await);
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_look_at_the_muted_chats_waits_and_keeps_the_old_value() {
        let listed = Listed::default();
        listed.chats.replace(Some(vec![("19:a", true)]));
        let conversations = Conversations::with_transport(&listed, "emea");
        let mut mutes = Mutes::default();
        assert!(mutes.is_muted(&conversations, "19:a").await);
        tokio::time::advance(MUTES_KEPT).await;
        listed.chats.replace(None);
        for _ in 0..3 {
            assert!(mutes.is_muted(&conversations, "19:a").await);
        }
        assert_eq!(listed.requests.get(), 2);
        // Nothing is known of this chat, so the next message asks again.
        assert!(!mutes.is_muted(&conversations, "19:new").await);
        listed.chats.replace(Some(vec![("19:new", true)]));
        assert!(mutes.is_muted(&conversations, "19:new").await);
        tokio::time::advance(MUTES_KEPT).await;
        listed.chats.replace(Some(vec![("19:a", false)]));
        assert!(!mutes.is_muted(&conversations, "19:a").await);
    }

    #[test]
    fn a_refused_session_is_asked_less_and_less_often() {
        let mut failures = Failures::default();
        assert_eq!(failures.failed(true), Some(1));
        assert_eq!(failures.wait(), REFUSED_RETRY);
        assert!(
            REFUSED_RETRY > Duration::from_secs(180),
            "first refused wait must exceed the 180 s managed-browser sleep window"
        );
        let mut waits = Vec::new();
        for try_number in 2..=6 {
            assert_eq!(failures.failed(true), Some(try_number));
            waits.push(failures.wait());
        }
        assert_eq!(waits[0], REFUSED_RETRY * 2);
        assert_eq!(waits[1], REFUSED_RETRY * 4);
        assert!(waits.windows(2).all(|pair| pair[0] <= pair[1]));
        // Try 4 hits the 30-minute cap (5 m -> 10 m -> 20 m -> 30 m).
        assert_eq!(waits[2], REFUSED_RETRY_MAX);
        assert_eq!(*waits.last().unwrap(), REFUSED_RETRY_MAX);
    }

    #[test]
    fn refused_or_blocked_org_does_not_wake_resting_browser() {
        assert_eq!(retry_skip_reason(false, false), None);
        assert_eq!(retry_skip_reason(false, true), Some("sign-in required"));
        assert_eq!(retry_skip_reason(true, false), Some("blocked"));
        assert_eq!(retry_skip_reason(true, true), Some("blocked"));

        assert!(!should_skip_while_resting(None, false));
        assert!(!should_skip_while_resting(None, true));
        assert!(!should_skip_while_resting(Some("sign-in required"), false));
        assert!(should_skip_while_resting(Some("sign-in required"), true));
        assert!(should_skip_while_resting(Some("blocked"), true));
    }

    #[test]
    fn other_failures_back_off_to_five_minutes_and_are_logged_now_and_then() {
        let mut failures = Failures::default();
        assert_eq!(failures.recovered(), None);
        assert_eq!(failures.wait(), RETRY);
        failures.failed(false);
        assert_eq!(failures.wait(), RETRY);
        failures.failed(false);
        assert_eq!(failures.wait(), RETRY * 2);
        let logged: Vec<u32> = (3..=9).filter_map(|_| failures.failed(false)).collect();
        assert_eq!(logged, [4, 6, 8]);
        assert_eq!(failures.wait(), OTHER_RETRY_MAX);
        assert_eq!(failures.recovered(), Some(9));
        assert_eq!(failures.wait(), RETRY, "a start that works starts over");
    }

    #[test]
    fn a_resume_from_sleep_starts_the_wait_over() {
        let mut failures = Failures::default();
        for _ in 0..6 {
            failures.failed(false);
        }
        assert_eq!(failures.wait(), OTHER_RETRY_MAX);
        failures.resumed();
        assert_eq!(failures.wait(), RETRY);
        failures.failed(false);
        assert_eq!(failures.wait(), RETRY * 2);
    }

    #[test]
    fn a_change_of_kind_starts_over() {
        let mut failures = Failures::default();
        for _ in 0..5 {
            failures.failed(true);
        }
        assert!(failures.wait() > RETRY * 2);
        assert_eq!(failures.failed(false), Some(1));
        assert_eq!(failures.wait(), RETRY);
        assert_eq!(failures.failed(true), Some(1));
    }

    fn org() -> Org {
        Org {
            id: "bbbb".into(),
            name: "Guest Org".into(),
            guest: true,
            member: false,
        }
    }

    fn own_ids() -> Vec<String> {
        vec!["me-1".to_owned(), "me-at-home".to_owned()]
    }

    fn message(from: &str, kind: &str, content: &str) -> Value {
        json!({"messagetype": kind, "from": format!("https://x/v1/users/ME/contacts/8:orgid:{from}"), "imdisplayname": "Ann Example", "content": content})
    }

    #[test]
    fn a_chat_message_from_someone_else_becomes_a_toast_with_the_topic() {
        let parsed = org_message(
            &org(),
            &own_ids(),
            "19:abc@thread.v2",
            "1",
            &message("ann-2", "RichText/Html", "<p>Hello <b>there</b></p>"),
            Some(&json!({"threadProperties": {"topic": "Release"}})),
        )
        .unwrap();
        assert_eq!(parsed.chat_title, "Release");
        assert_eq!(parsed.sender_name, "Ann Example");
        assert!(parsed.preview.starts_with("Hello"));
        assert!(!parsed.direct);
    }

    #[test]
    fn own_messages_control_messages_and_channels_stay_quiet() {
        let own = message("ME-1", "RichText/Html", "hi");
        assert_eq!(
            org_message(&org(), &own_ids(), "19:a@thread.v2", "1", &own, None),
            None
        );
        let own_under_my_home_id = message("me-at-home", "RichText/Html", "hi");
        assert_eq!(
            org_message(
                &org(),
                &own_ids(),
                "19:a@thread.v2",
                "1",
                &own_under_my_home_id,
                None
            ),
            None
        );
        assert!(
            org_message(
                &org(),
                &["me-1".to_owned()],
                "19:a@thread.v2",
                "1",
                &own_under_my_home_id,
                None
            )
            .is_some(),
            "the id in the watched org alone does not cover it"
        );
        let control = message("ann-2", "ThreadActivity/AddMember", "x");
        assert_eq!(
            org_message(&org(), &own_ids(), "19:a@thread.v2", "1", &control, None),
            None
        );
        assert!(!is_chat("19:general@thread.tacv2"));
        assert!(!is_chat("48:notifications"));
        assert!(is_chat("19:a_b@unq.gbl.spaces"));
    }

    #[tokio::test(start_paused = true)]
    async fn wake_recovers_guest_org_unless_blocked_or_sign_in_required() {
        let (wake_tx, mut wake_rx) = broadcast::channel(4);

        // Normal backoff wakes immediately.
        let started = Instant::now();
        wake_tx
            .send(crate::wake::WakeEvent {
                source: crate::wake::WakeSource::Logind,
                gap: None,
            })
            .unwrap();
        assert!(
            wait_for_org_retry(
                &Default::default(),
                Duration::from_secs(300),
                None,
                &mut wake_rx
            )
            .await
        );
        assert_eq!(started.elapsed(), Duration::ZERO);

        // Blocked org ignores wake and waits out the full backoff.
        let started = Instant::now();
        wake_tx
            .send(crate::wake::WakeEvent {
                source: crate::wake::WakeSource::Clock,
                gap: Some(Duration::from_secs(120)),
            })
            .unwrap();
        assert!(
            !wait_for_org_retry(
                &Default::default(),
                Duration::from_secs(60),
                Some("blocked"),
                &mut wake_rx
            )
            .await
        );
        assert_eq!(started.elapsed(), Duration::from_secs(60));

        // Sign-in-required org also ignores wake and waits out the full backoff.
        let started = Instant::now();
        wake_tx
            .send(crate::wake::WakeEvent {
                source: crate::wake::WakeSource::Win32,
                gap: None,
            })
            .unwrap();
        assert!(
            !wait_for_org_retry(
                &Default::default(),
                Duration::from_secs(60),
                Some("sign-in required"),
                &mut wake_rx,
            )
            .await
        );
        assert_eq!(started.elapsed(), Duration::from_secs(60));

        // Dropped wake sender disables the wake arm without spinning.
        drop(wake_tx);
        let (_, mut closed_rx) = broadcast::channel::<crate::wake::WakeEvent>(1);
        let started = Instant::now();
        assert!(
            !wait_for_org_retry(
                &Default::default(),
                Duration::from_secs(5),
                None,
                &mut closed_rx
            )
            .await
        );
        assert_eq!(started.elapsed(), Duration::from_secs(5));
    }

    #[tokio::test(start_paused = true)]
    async fn watch_does_not_wake_resting_browser_after_refusal() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

        struct RestingRefused {
            resting: Arc<AtomicBool>,
            opens: Arc<AtomicUsize>,
            requests: Arc<AtomicUsize>,
        }

        impl session::Transport for RestingRefused {
            fn check(&self) -> session::BoxFuture<'_, session::Result<()>> {
                Box::pin(async { Ok(()) })
            }

            fn open(
                &self,
                _: session::App,
                with_events: bool,
            ) -> session::BoxFuture<'_, session::Result<Option<session::OpenedTab>>> {
                self.opens.fetch_add(1, Ordering::SeqCst);
                let requests = self.requests.clone();
                Box::pin(async move {
                    let mut tab = session::TabChannel::new(with_events);
                    tokio::spawn(async move {
                        while let Some(call) = tab.commands.recv().await {
                            requests.fetch_add(1, Ordering::SeqCst);
                            let value = json!({
                                "noToken": true,
                                "refreshError": "invalid_grant: AADSTS50158: External security challenge not satisfied",
                            });
                            call.respond(Ok(json!({ "result": { "value": value } })));
                        }
                    });
                    Ok(Some((tab.control, tab.events)))
                })
            }

            fn wake(&self, _: session::App) -> session::BoxFuture<'_, session::Result<()>> {
                Box::pin(async { Ok(()) })
            }

            fn diagnose(
                &self,
                _: &'static [session::App],
            ) -> session::BoxFuture<'_, session::Result<session::Diagnosis>> {
                Box::pin(async { Ok(session::Diagnosis::default()) })
            }

            fn resting(&self) -> bool {
                self.resting.load(Ordering::SeqCst)
            }
        }

        let resting = Arc::new(AtomicBool::new(false));
        let opens = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(AtomicUsize::new(0));
        let session = Session::with_transport(
            Arc::new(RestingRefused {
                resting: resting.clone(),
                opens: opens.clone(),
                requests: requests.clone(),
            }),
            session::SessionConfig::default(),
        )
        .await
        .expect("session");
        let (events_tx, mut events_rx) = EventSender::test_channel();
        let (_wake_tx, wake_rx) = broadcast::channel(4);

        let task = tokio::spawn(watch_with_wake(
            session,
            org(),
            Some("me-1".to_owned()),
            Vec::new(),
            events_tx,
            wake_rx,
        ));

        let first = events_rx.recv().await.expect("sign-in event");
        assert!(matches!(
            first,
            BackendEvent::OrgSignIn { ref org_id, needed: true } if org_id == "bbbb"
        ));
        assert_eq!(opens.load(Ordering::SeqCst), 1);
        let requests_after_first = requests.load(Ordering::SeqCst);
        assert!(requests_after_first >= 1);

        // Browser falls asleep; advancing two hours must not wake it for the refused org.
        resting.store(true, Ordering::SeqCst);
        for _ in 0..8 {
            tokio::time::advance(Duration::from_secs(15 * 60)).await;
            tokio::task::yield_now().await;
        }
        assert_eq!(
            opens.load(Ordering::SeqCst),
            1,
            "refused org watcher must not reopen a resting browser"
        );
        assert_eq!(
            requests.load(Ordering::SeqCst),
            requests_after_first,
            "refused org watcher must not query tokens while the browser is resting"
        );

        // Once the browser is awake again, the next retry runs normally.
        resting.store(false, Ordering::SeqCst);
        tokio::time::advance(REFUSED_RETRY_MAX + Duration::from_secs(60)).await;
        for _ in 0..20 {
            tokio::task::yield_now().await;
            if requests.load(Ordering::SeqCst) > requests_after_first {
                break;
            }
        }
        assert!(
            requests.load(Ordering::SeqCst) > requests_after_first,
            "watcher should resume retrying once the browser is awake again"
        );

        task.abort();
    }
}
