use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use serde_json::Value;
use session::App;

pub(crate) const SLEEP_AFTER: Duration = Duration::from_secs(180);
/// The answer to a token lookup. A page that has no token, or whose script threw, answers too, and
/// a request through the page usually follows.
pub(crate) fn found_token(answer: &Value) -> bool {
    answer.get("exceptionDetails").is_none()
        && answer
            .pointer("/result/value")
            .is_some_and(|value| !value.is_null() && value["noToken"] != true)
}

pub(crate) const BACKGROUND_SLEEP_AFTER: Duration = Duration::from_secs(15);

/// What keeps the web views running; any of these blocks closing them.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Activity {
    pub restarting: bool,
    pub all_parked: bool,
    pub login_pending: bool,
    pub held: bool,
    pub in_flight: bool,
    pub dialogs_open: bool,
    pub subscribed: bool,
}

/// Names a protocol call without its content: the method, or for a script the host and first path segments it fetches.
pub(crate) fn call_label(method: &str, params: &serde_json::Value) -> String {
    if method != "Runtime.evaluate" {
        return method.to_owned();
    }
    let expression = params
        .get("expression")
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default();
    if let Some(start) = expression.find("\"url\":\"https://") {
        let rest = &expression[start + "\"url\":\"https://".len()..];
        let end = rest.find(['"', '?', '\\']).unwrap_or(rest.len());
        return rest[..end].split('/').take(3).collect::<Vec<_>>().join("/");
    }
    if expression.contains("return token;") {
        return token_lookup_label(expression);
    }
    "script".to_owned()
}

/// "token lookup" with the resource host and scope name the lookup asks for, and "forced" for a
/// refresh-token grant. The arguments are the last object in the expression.
fn token_lookup_label(expression: &str) -> String {
    let field = |name: &str| {
        let key = format!("\"{name}\":\"");
        let start = expression.rfind(&key)? + key.len();
        let rest = &expression[start..];
        Some(&rest[..rest.find('"')?])
    };
    let mut label = "token lookup".to_owned();
    if let (Some(resource), Some(scope)) = (field("resource"), field("scope")) {
        let host = resource
            .trim_start_matches("https://")
            .trim_end_matches('/');
        label.push_str(&format!(" {host}/{scope}"));
    }
    if expression.contains("\"forceRefresh\":true") {
        label.push_str(" forced");
    }
    label
}

#[derive(Debug, Default)]
pub(crate) struct CallTally {
    counts: HashMap<String, u32>,
}

impl CallTally {
    pub(crate) fn note(&mut self, label: String) {
        *self.counts.entry(label).or_default() += 1;
    }

    pub(crate) fn summary(&mut self) -> String {
        let mut counts: Vec<(String, u32)> = self.counts.drain().collect();
        counts.sort_by(|first, second| second.1.cmp(&first.1).then_with(|| first.0.cmp(&second.0)));
        counts
            .iter()
            .take(8)
            .map(|(label, count)| format!("{label} x{count}"))
            .collect::<Vec<_>>()
            .join(", ")
    }
}

pub(crate) fn blocker(activity: Activity) -> Option<&'static str> {
    [
        (activity.restarting, "restarting"),
        (!activity.all_parked, "an app is not parked"),
        (activity.login_pending, "sign-in pending"),
        (activity.held, "an app is held"),
        (activity.in_flight, "a protocol call is running"),
        (activity.dialogs_open, "a dialog is open"),
        (activity.subscribed, "a tab subscriber is attached"),
    ]
    .into_iter()
    .find_map(|(blocked, reason)| blocked.then_some(reason))
}

/// The web views close once both apps are parked and idle, and come back on the next protocol call, at the park page.
#[derive(Debug)]
pub(crate) struct Sleep<C> {
    asleep: bool,
    last_use: Instant,
    loading: HashSet<App>,
    queued: HashMap<App, Vec<C>>,
    generation: u64,
    background_wake: bool,
    background_in_flight: usize,
    background_grace_until: Option<(u64, Instant)>,
}

impl<C> Default for Sleep<C> {
    fn default() -> Self {
        Sleep {
            asleep: false,
            last_use: Instant::now(),
            loading: HashSet::new(),
            queued: HashMap::new(),
            generation: 0,
            background_wake: false,
            background_in_flight: 0,
            background_grace_until: None,
        }
    }
}

impl<C> Sleep<C> {
    #[cfg(windows)]
    pub(crate) fn touch(&mut self, now: Instant) {
        self.last_use = now;
    }

    #[cfg(windows)]
    pub(crate) fn asleep(&self) -> bool {
        self.asleep
    }

    #[cfg(test)]
    pub(crate) fn should_sleep(&self, activity: Activity, now: Instant) -> bool {
        self.quiet(now) && blocker(activity).is_none()
    }

    /// Answers whether the views have been idle long enough to close.
    pub(crate) fn quiet(&self, now: Instant) -> bool {
        !self.asleep && self.loading.is_empty() && now.duration_since(self.last_use) >= SLEEP_AFTER
    }

    pub(crate) fn fall_asleep(&mut self) {
        self.asleep = true;
        self.background_wake = false;
        self.background_in_flight = 0;
        self.background_grace_until = None;
    }

    /// Answers whether the views have to be created now.
    pub(crate) fn wake(&mut self, apps: &[App]) -> bool {
        if !self.asleep {
            return false;
        }
        self.asleep = false;
        self.generation += 1;
        self.background_wake = false;
        self.background_in_flight = 0;
        self.background_grace_until = None;
        self.loading = apps.iter().copied().collect();
        true
    }

    /// Wakes a sleeping session for an isolated background token lookup.
    /// Does not opt an already-awake session into the shorter sleep timeout.
    pub(crate) fn wake_for_background_token(&mut self, apps: &[App]) -> bool {
        if !self.asleep {
            return false;
        }
        self.asleep = false;
        self.generation += 1;
        self.background_wake = true;
        self.background_in_flight = 0;
        self.background_grace_until = None;
        self.loading = apps.iter().copied().collect();
        true
    }

    /// Tracks an in-flight background token lookup so bursts coalesce before arming the grace timer.
    pub(crate) fn note_background_call_started(&mut self) {
        if self.background_wake {
            self.background_in_flight += 1;
            self.background_grace_until = None;
        }
    }

    /// Marks one background token lookup finished. Returns the wake generation to arm the
    /// one-shot grace timer when the last lookup succeeds and no queued work remains.
    pub(crate) fn note_background_call_finished(
        &mut self,
        succeeded: bool,
        now: Instant,
    ) -> Option<u64> {
        if !self.background_wake {
            return None;
        }
        self.background_in_flight = self.background_in_flight.saturating_sub(1);
        if !succeeded {
            self.cancel_background_sleep();
            return None;
        }
        if self.background_in_flight == 0
            && self.loading.is_empty()
            && self.queued.values().all(Vec::is_empty)
        {
            self.background_grace_until = Some((self.generation, now + BACKGROUND_SLEEP_AFTER));
            return Some(self.generation);
        }
        None
    }

    /// Invalidates any pending background fast-sleep grace period and reverts to the normal timeout.
    pub(crate) fn cancel_background_sleep(&mut self) {
        if self.background_wake || self.background_grace_until.is_some() {
            self.generation += 1;
        }
        self.background_wake = false;
        self.background_in_flight = 0;
        self.background_grace_until = None;
    }

    /// How long `generation` still has to wait. `None` when it is over or no longer counts.
    pub(crate) fn background_sleep_wait(&self, generation: u64, now: Instant) -> Option<Duration> {
        let (armed, deadline) = self.background_grace_until?;
        (armed == generation)
            .then(|| deadline.saturating_duration_since(now))
            .filter(|wait| !wait.is_zero())
    }

    /// Answers whether the short background-wake grace period for `generation` has elapsed
    /// with no pending loads, queued commands, or in-flight background lookups.
    pub(crate) fn background_sleep_ready(&self, generation: u64, now: Instant) -> bool {
        !self.asleep
            && self.background_wake
            && self.loading.is_empty()
            && self.queued.values().all(Vec::is_empty)
            && self.background_in_flight == 0
            && matches!(
                self.background_grace_until,
                Some((armed, deadline)) if armed == generation && now >= deadline
            )
    }

    /// A call for an app that is still loading its page waits; `Some` hands it back to run now.
    pub(crate) fn admit(&mut self, app: App, command: C) -> Option<C> {
        if self.loading.contains(&app) {
            self.queued.entry(app).or_default().push(command);
            None
        } else {
            Some(command)
        }
    }

    pub(crate) fn loaded(&mut self, app: App) -> Vec<C> {
        self.loading.remove(&app);
        self.queued.remove(&app).unwrap_or_default()
    }

    pub(crate) fn reset(&mut self) -> Vec<C> {
        self.asleep = false;
        self.cancel_background_sleep();
        self.loading.clear();
        self.queued
            .drain()
            .flat_map(|(_, commands)| commands)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn idle() -> Activity {
        Activity {
            all_parked: true,
            ..Activity::default()
        }
    }

    #[test]
    fn parked_idle_views_sleep_after_the_quiet_period() {
        let sleep: Sleep<u32> = Sleep::default();
        let start = sleep.last_use;
        assert!(!sleep.should_sleep(idle(), start + SLEEP_AFTER - Duration::from_secs(1)));
        assert!(sleep.should_sleep(idle(), start + SLEEP_AFTER));
    }

    #[test]
    fn a_running_app_a_login_or_any_user_keeps_them_awake() {
        let sleep: Sleep<u32> = Sleep::default();
        let later = sleep.last_use + SLEEP_AFTER;
        assert!(!sleep.should_sleep(
            Activity {
                all_parked: false,
                ..idle()
            },
            later
        ));
        for blocked in [
            Activity {
                login_pending: true,
                ..idle()
            },
            Activity {
                held: true,
                ..idle()
            },
            Activity {
                in_flight: true,
                ..idle()
            },
            Activity {
                dialogs_open: true,
                ..idle()
            },
            Activity {
                subscribed: true,
                ..idle()
            },
            Activity {
                restarting: true,
                ..idle()
            },
        ] {
            assert!(!sleep.should_sleep(blocked, later), "{blocked:?}");
        }
    }

    #[test]
    fn calls_are_named_by_what_they_fetch() {
        let fetch = serde_json::json!({"expression": "(async () => {})({\"requests\":[{\"method\":\"GET\",\"url\":\"https://teams.cloud.microsoft/api/csa/emea/api/v1/x?y=1\"}]})"});
        assert_eq!(
            call_label("Runtime.evaluate", &fetch),
            "teams.cloud.microsoft/api/csa"
        );
        let token = serde_json::json!({"expression": "x; return token;"});
        assert_eq!(call_label("Runtime.evaluate", &token), "token lookup");
        let scoped = serde_json::json!({"expression": "(async ({resource, scope}) => { return token; })({\"forceRefresh\":false,\"resource\":\"https://ic3.teams.office.com\",\"scope\":\"Teams.AccessAsUser.All\"})"});
        assert_eq!(
            call_label("Runtime.evaluate", &scoped),
            "token lookup ic3.teams.office.com/Teams.AccessAsUser.All"
        );
        let forced = serde_json::json!({"expression": "return token;})({\"forceRefresh\":true,\"resource\":\"https://graph.microsoft.com\",\"scope\":\"User.Read\"})"});
        assert_eq!(
            call_label("Runtime.evaluate", &forced),
            "token lookup graph.microsoft.com/User.Read forced"
        );
        assert_eq!(
            call_label("Page.reload", &serde_json::Value::Null),
            "Page.reload"
        );
        let mut tally = CallTally::default();
        tally.note("b".into());
        tally.note("a".into());
        tally.note("a".into());
        assert_eq!(tally.summary(), "a x2, b x1");
        assert_eq!(tally.summary(), "");
    }

    #[test]
    fn the_first_blocker_is_named() {
        assert_eq!(blocker(idle()), None);
        assert_eq!(
            blocker(Activity {
                held: true,
                dialogs_open: true,
                ..idle()
            }),
            Some("an app is held")
        );
    }

    #[test]
    fn calls_wait_for_the_page_after_waking_and_run_in_order() {
        let mut sleep = Sleep::default();
        sleep.fall_asleep();
        assert!(sleep.wake(&App::ALL));
        assert!(!sleep.wake(&App::ALL));
        assert_eq!(sleep.admit(App::Teams, 1), None);
        assert_eq!(sleep.admit(App::Teams, 2), None);
        assert!(!sleep.should_sleep(idle(), sleep.last_use + SLEEP_AFTER));
        assert_eq!(sleep.loaded(App::Teams), vec![1, 2]);
        assert_eq!(sleep.admit(App::Teams, 4), Some(4));
        sleep.fall_asleep();
        assert!(sleep.wake(&App::ALL));
        assert_eq!(sleep.admit(App::Teams, 3), None);
        assert_eq!(sleep.reset(), vec![3]);
        assert_eq!(sleep.admit(App::Teams, 5), Some(5));
    }

    #[test]
    fn background_token_wake_sleeps_after_short_grace_period() {
        let mut sleep: Sleep<u32> = Sleep::default();
        sleep.fall_asleep();
        let now = sleep.last_use;

        assert!(sleep.wake_for_background_token(&App::ALL));
        assert_eq!(sleep.admit(App::Teams, 1), None);
        assert_eq!(sleep.loaded(App::Teams), vec![1]);
        sleep.note_background_call_started();

        let armed = sleep
            .note_background_call_finished(true, now)
            .expect("grace timer armed after last lookup");
        assert!(
            !sleep.background_sleep_ready(
                armed,
                now + BACKGROUND_SLEEP_AFTER - Duration::from_secs(1)
            )
        );
        assert!(sleep.background_sleep_ready(armed, now + BACKGROUND_SLEEP_AFTER));
        assert!(blocker(idle()).is_none());
    }

    #[test]
    fn a_timer_that_comes_too_early_waits_for_the_rest() {
        let mut sleep: Sleep<u32> = Sleep::default();
        sleep.fall_asleep();
        let now = sleep.last_use;
        assert!(sleep.wake_for_background_token(&App::ALL));
        assert_eq!(sleep.loaded(App::Teams), Vec::<u32>::new());
        sleep.note_background_call_started();
        let armed = sleep.note_background_call_finished(true, now).unwrap();
        let early = now + Duration::from_secs(5);
        assert_eq!(
            sleep.background_sleep_wait(armed, early),
            Some(BACKGROUND_SLEEP_AFTER - Duration::from_secs(5))
        );
        assert_eq!(
            sleep.background_sleep_wait(armed, now + BACKGROUND_SLEEP_AFTER),
            None
        );
        assert_eq!(sleep.background_sleep_wait(armed + 1, early), None);
    }

    #[test]
    fn only_an_answer_with_a_token_counts() {
        let answer = |value: Value| json!({"result": {"value": value}});
        assert!(found_token(&answer(json!("the token"))));
        assert!(!found_token(&answer(json!({"noToken": true}))));
        assert!(!found_token(&answer(Value::Null)));
        assert!(!found_token(
            &json!({"result": {"type": "object"}, "exceptionDetails": {}})
        ));
        assert!(!found_token(&Value::Null));
    }

    #[test]
    fn concurrent_background_lookups_coalesce_before_arming_timer() {
        let mut sleep: Sleep<u32> = Sleep::default();
        sleep.fall_asleep();
        let now = sleep.last_use;

        assert!(sleep.wake_for_background_token(&App::ALL));
        sleep.note_background_call_started();
        sleep.note_background_call_started();
        assert_eq!(sleep.loaded(App::Teams), Vec::<u32>::new());

        assert_eq!(sleep.note_background_call_finished(true, now), None);
        let armed = sleep
            .note_background_call_finished(true, now + Duration::from_secs(2))
            .expect("arms only when burst finishes");
        assert!(!sleep.background_sleep_ready(armed, now + BACKGROUND_SLEEP_AFTER));
        assert!(
            sleep.background_sleep_ready(
                armed,
                now + Duration::from_secs(2) + BACKGROUND_SLEEP_AFTER
            )
        );
    }

    #[test]
    fn normal_interaction_invalidates_stale_background_sleep_timer() {
        let mut sleep: Sleep<u32> = Sleep::default();
        sleep.fall_asleep();
        let now = sleep.last_use;

        assert!(sleep.wake_for_background_token(&App::ALL));
        sleep.note_background_call_started();
        assert_eq!(sleep.loaded(App::Teams), Vec::<u32>::new());
        let stale_generation = sleep
            .note_background_call_finished(true, now)
            .expect("grace timer armed");

        // Intervening normal request cancels fast-sleep.
        sleep.cancel_background_sleep();
        assert!(!sleep.background_sleep_ready(stale_generation, now + BACKGROUND_SLEEP_AFTER));
        assert!(!sleep.should_sleep(idle(), now + BACKGROUND_SLEEP_AFTER));
    }

    #[test]
    fn already_awake_session_keeps_normal_timeout_on_background_lookup() {
        let mut sleep: Sleep<u32> = Sleep::default();
        let now = sleep.last_use;
        assert!(!sleep.wake_for_background_token(&App::ALL));
        sleep.note_background_call_started();
        assert_eq!(sleep.note_background_call_finished(true, now), None);
    }
}
