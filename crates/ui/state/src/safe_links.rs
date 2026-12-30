use std::time::Duration;

use chrono::{DateTime, Utc};
use gpui_kit::Context;
use teams_core::SafeLinksPolicy;

use crate::account_context::TeamsContext;
use crate::app_state::AppState;
use crate::runtime;

const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// An answer without an end of its own: Safe Links is off, or the server named none.
const KEPT_WITHOUT_END: chrono::Duration = chrono::Duration::hours(1);

/// After a failed read links open at once for a while, instead of each waiting for the next try.
const PAUSE_AFTER_FAILURE: chrono::Duration = chrono::Duration::minutes(5);

pub struct SafeLinks {
    policy: Option<(SafeLinksPolicy, DateTime<Utc>)>,
    paused_until: Option<DateTime<Utc>>,
    session_id: String,
}

impl Default for SafeLinks {
    fn default() -> Self {
        Self {
            policy: None,
            paused_until: None,
            session_id: uuid::Uuid::new_v4().to_string(),
        }
    }
}

impl SafeLinks {
    fn keep(&mut self, policy: SafeLinksPolicy, now: DateTime<Utc>) {
        let end = policy.expires.unwrap_or(now + KEPT_WITHOUT_END);
        self.policy = Some((policy, end));
        self.paused_until = None;
    }

    fn read_failed(&mut self, now: DateTime<Utc>) {
        self.paused_until = Some(now + PAUSE_AFTER_FAILURE);
    }

    /// Whether a link has to wait for the policy.
    fn needs_read(&self, now: DateTime<Utc>) -> bool {
        self.policy_at(now).is_none() && self.paused_until.is_none_or(|end| now >= end)
    }

    fn policy_at(&self, now: DateTime<Utc>) -> Option<&SafeLinksPolicy> {
        let (policy, end) = self.policy.as_ref()?;
        (now < *end).then_some(policy)
    }

    fn address(&self, link: &str, now: DateTime<Utc>) -> String {
        let locale = app_base::ui_locale::active_language();
        self.policy_at(now)
            .and_then(|policy| policy.check_page(link, &locale, &self.session_id))
            .unwrap_or_else(|| link.to_owned())
    }
}

impl AppState {
    pub(crate) fn refresh_safe_links(&mut self, cx: &mut Context<Self>) {
        self.read_safe_links(cx, |_, _| {});
    }

    /// Opens a web link in the browser, through the check page when the organization uses Safe
    /// Links. As in Teams, the link opens as it is when the policy cannot be read.
    pub fn open_checked_link(&mut self, link: &str, cx: &mut Context<Self>) {
        if !teams_core::link_needs_check(link) || !self.safe_links.needs_read(Utc::now()) {
            self.open_with_policy(link, cx);
            return;
        }
        let link = link.to_owned();
        self.read_safe_links(cx, move |state, cx| state.open_with_policy(&link, cx));
    }

    fn open_with_policy(&mut self, link: &str, cx: &mut Context<Self>) {
        let browser = crate::external_browser::load(&self.store);
        let address = self.safe_links.address(link, Utc::now());
        crate::external_browser::open_url_for_browser(cx, &browser, &address);
    }

    fn read_safe_links(
        &mut self,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Context<Self>) + 'static,
    ) {
        let engine = self
            .engine
            .clone()
            .filter(|_| self.mode.context != TeamsContext::Personal);
        let Some(engine) = engine else {
            then(self, cx);
            return;
        };
        let read = runtime::spawn(async move {
            tokio::time::timeout(READ_TIMEOUT, engine.safe_links_policy()).await
        });
        cx.spawn(async move |this, cx| {
            let policy = match read.await {
                Ok(Ok(Ok(policy))) => Some(policy),
                Ok(Ok(Err(error))) => {
                    log::warn!("cannot read the safe links policy: {error}");
                    None
                }
                Ok(Err(_)) | Err(_) => {
                    log::warn!("the safe links policy did not arrive in time");
                    None
                }
            };
            this.update(cx, |state, cx| {
                match policy {
                    Some(policy) => state.safe_links.keep(policy, Utc::now()),
                    None => state.safe_links.read_failed(Utc::now()),
                }
                then(state, cx);
            })
            .ok();
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINK: &str = "https://fabrikam.example/";

    fn policy(enabled: bool) -> SafeLinksPolicy {
        let body = serde_json::json!({
            "isATPSafelinksEnabled": enabled,
            "cookie": "p=1; expires=Wed, 30 Dec 2026 10:00:00 GMT; path=/",
            "webAffinitizedUrl": "https://safelinks.example/",
        });
        SafeLinksPolicy::parse(&body, "https://teams.cloud.microsoft/api/mt/emea/").unwrap()
    }

    #[test]
    fn a_link_goes_through_the_check_only_while_the_policy_holds() {
        let end = policy(true).expires.unwrap();
        let before = end - chrono::Duration::minutes(1);
        let mut links = SafeLinks::default();
        assert_eq!(links.address(LINK, before), LINK);
        links.keep(policy(true), before);
        assert!(links.address(LINK, before).contains("atp-safelinks.html"));
        assert!(links.policy_at(end).is_none());
        links.keep(policy(false), before);
        assert_eq!(links.address(LINK, before), LINK);
    }

    #[test]
    fn after_a_failed_read_links_do_not_wait_for_some_minutes() {
        let now = Utc::now();
        let mut links = SafeLinks::default();
        assert!(links.needs_read(now));
        links.read_failed(now);
        assert!(!links.needs_read(now + chrono::Duration::minutes(4)));
        assert!(links.needs_read(now + chrono::Duration::minutes(5)));
    }

    #[test]
    fn an_answer_without_an_end_is_kept_for_an_hour() {
        let mut links = SafeLinks::default();
        let off = serde_json::json!({"isATPSafelinksEnabled": false});
        let now = Utc::now();
        links.keep(SafeLinksPolicy::parse(&off, "").unwrap(), now);
        assert!(
            links
                .policy_at(now + chrono::Duration::minutes(59))
                .is_some()
        );
        assert!(
            links
                .policy_at(now + chrono::Duration::minutes(61))
                .is_none()
        );
    }
}
