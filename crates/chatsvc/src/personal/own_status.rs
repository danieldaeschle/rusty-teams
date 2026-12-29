//! The own status of a Teams Free account (#984).
//!
//! Teams web writes it to `teams.live.com/ups/global/v1` with the same bodies a work account uses.
//! The page script adds the SkypeToken and the bearer of the middle tier.

use std::sync::atomic::{AtomicUsize, Ordering};

use chrono::Utc;
use serde_json::Value;
use session::{ApiResponse, Request, Scope, Session};

use super::cookie_fetch::PersonalCookieTransport;
use super::presence::{
    CONSUMER_CLIENT_TYPE, CONSUMER_CLIENT_TYPE_HEADER, accounts_of, mri_for_user_id,
};
use crate::cards::CardTransport;
use crate::error::Result;
use crate::messages::MessageTransport;
use crate::presence::{
    ENDPOINT_ID_HEADER, PresenceEndpoint, PresenceService, PresenceStatus, parse_status,
};

const PERSONAL_PRESENCE_BASE: &str = "https://teams.live.com/ups/global/v1";
/// Same-origin consumer UPS proxies. `global` answers 404 (via `behavioroverride: redirectAs404`)
/// for accounts homed in a specific region, so fallback probes each region directly while keeping
/// the `teams.live.com/ups/` origin restriction intact.
const PERSONAL_PRESENCE_BASES: [&str; 4] = [
    PERSONAL_PRESENCE_BASE,
    "https://teams.live.com/ups/noam/v1",
    "https://teams.live.com/ups/emea/v1",
    "https://teams.live.com/ups/apac/v1",
];
/// Index of the UPS base that last succeeded, tried first next time.
static ANSWERING_BASE: AtomicUsize = AtomicUsize::new(0);

/// Adds what Teams web sends with every request to the consumer presence service.
pub struct PersonalPresenceTransport<T> {
    inner: T,
    endpoint_id: Option<String>,
}

impl<T: MessageTransport> CardTransport for PersonalPresenceTransport<T> {
    async fn send(&self, mut request: Request, _scope: Scope) -> Result<ApiResponse> {
        let mut add = |name: &str, value: &str| {
            let present = request.headers.iter().any(|(sent, _)| sent == name);
            if !present {
                request.headers.push((name.to_owned(), value.to_owned()));
            }
        };
        add(CONSUMER_CLIENT_TYPE_HEADER, CONSUMER_CLIENT_TYPE);
        add("x-ms-client-type", "cdlworker");
        add("behavioroverride", "redirectAs404");
        if let Some(endpoint_id) = &self.endpoint_id {
            add(ENDPOINT_ID_HEADER, endpoint_id);
        }
        send_with_region_fallback(&self.inner, request, &ANSWERING_BASE).await
    }
}

async fn send_with_region_fallback<T: MessageTransport>(
    inner: &T,
    request: Request,
    answering_base: &AtomicUsize,
) -> Result<ApiResponse> {
    let Some(suffix) = request
        .url
        .strip_prefix(PERSONAL_PRESENCE_BASE)
        .filter(|rest| rest.is_empty() || rest.starts_with('/'))
    else {
        return inner.send(request).await;
    };
    let first_index = answering_base.load(Ordering::Relaxed) % PERSONAL_PRESENCE_BASES.len();
    let mut last_miss = None;
    for step in 0..PERSONAL_PRESENCE_BASES.len() {
        let index = (first_index + step) % PERSONAL_PRESENCE_BASES.len();
        let candidate = Request {
            url: format!("{}{suffix}", PERSONAL_PRESENCE_BASES[index]),
            ..request.clone()
        };
        let answer = match inner.send(candidate).await {
            Ok(answer) => answer,
            Err(error) => {
                // Match the 5xx/status-0 rule: preserve an earlier 404 on non-DELETE requests so
                // report_with_recovery can still recreate the missing endpoint; propagate Err for
                // DELETE so retirement keeps retrying.
                if request.method != session::Method::Delete
                    && let Some(first_404) = last_miss
                {
                    return Ok(first_404);
                }
                return Err(error);
            }
        };
        if answer.is_success() {
            answering_base.store(index, Ordering::Relaxed);
            return Ok(answer);
        }
        // Only retry other regions on 404 (redirectAs404 / wrong region, or DELETE after another
        // session updated the shared cache); keep the cached region on transient errors
        // (401/429/5xx) and avoid duplicating non-idempotent requests on status 0.
        if answer.status != 404 {
            // For non-DELETE requests, preserve the original 404 if a later regional probe hits
            // status 0 or 5xx so callers like Link::report_with_recovery still see the missing
            // resource. For DELETE, return the later outage so Link::retire_endpoints keeps
            // retrying until every region confirms 404.
            if request.method != session::Method::Delete
                && let Some(first_404) = last_miss
                && (answer.status == 0 || answer.status >= 500)
            {
                return Ok(first_404);
            }
            return Ok(answer);
        }
        last_miss.get_or_insert(answer);
    }
    answering_base.store(0, Ordering::Relaxed);
    Ok(last_miss.expect("at least one presence base was tried"))
}

/// `endpoint_id` is the one of the live connection, once there is one.
pub fn presence_service(
    session: &Session,
    endpoint_id: Option<String>,
) -> PresenceService<PersonalPresenceTransport<PersonalCookieTransport>> {
    presence_service_with(PersonalCookieTransport::new(session), endpoint_id)
}

pub fn presence_service_with<T: MessageTransport>(
    inner: T,
    endpoint_id: Option<String>,
) -> PresenceService<PersonalPresenceTransport<T>> {
    let endpoint = PresenceEndpoint {
        base: PERSONAL_PRESENCE_BASE.to_owned(),
        resource: super::PERSONAL_ORIGIN.to_owned(),
    };
    PresenceService::at(PersonalPresenceTransport { inner, endpoint_id }, endpoint)
}

pub async fn own_status(session: &Session, user_id: &str) -> Result<PresenceStatus> {
    let transport = PersonalCookieTransport::new(session);
    let accounts = accounts_of(&transport, &[user_id.to_owned()]).await?;
    parse_status(
        &Value::Array(accounts),
        &mri_for_user_id(user_id),
        Utc::now(),
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use serde_json::json;

    use super::*;

    struct RegionTransport {
        home_fragment: &'static str,
        status_on_miss: u16,
        seen: Mutex<Vec<Request>>,
    }

    impl MessageTransport for RegionTransport {
        async fn send(&self, request: Request) -> Result<ApiResponse> {
            let matched = request.url.contains(self.home_fragment);
            self.seen.lock().unwrap().push(request);
            Ok(ApiResponse {
                status: if matched { 200 } else { self.status_on_miss },
                retry_after: None,
                body: json!(null),
            })
        }
    }

    #[tokio::test]
    async fn redirects_as_404_fall_back_to_regional_ups_proxy_and_remember_it() {
        let answering_base = AtomicUsize::new(0);
        let transport = RegionTransport {
            home_fragment: "/ups/emea/v1/",
            status_on_miss: 404,
            seen: Mutex::new(Vec::new()),
        };
        let body = json!({ "availability": "Busy" });
        let request = Request::with_body(
            session::Method::Put,
            "https://teams.live.com/ups/global/v1/me/forceavailability/",
            body.clone(),
        );

        let first = send_with_region_fallback(&transport, request.clone(), &answering_base)
            .await
            .unwrap();
        assert_eq!(first.status, 200);
        let seen = transport.seen.lock().unwrap().clone();
        let urls: Vec<&str> = seen.iter().map(|entry| entry.url.as_str()).collect();
        assert_eq!(
            urls,
            vec![
                "https://teams.live.com/ups/global/v1/me/forceavailability/",
                "https://teams.live.com/ups/noam/v1/me/forceavailability/",
                "https://teams.live.com/ups/emea/v1/me/forceavailability/",
            ]
        );
        for sent in &seen {
            assert_eq!(sent.method, session::Method::Put);
            assert_eq!(sent.body.as_ref(), Some(&body));
        }

        transport.seen.lock().unwrap().clear();
        let second = send_with_region_fallback(&transport, request, &answering_base)
            .await
            .unwrap();
        assert_eq!(second.status, 200);
        let urls: Vec<String> = transport
            .seen
            .lock()
            .unwrap()
            .iter()
            .map(|entry| entry.url.clone())
            .collect();
        assert_eq!(
            urls,
            vec!["https://teams.live.com/ups/emea/v1/me/forceavailability/"]
        );
    }

    #[tokio::test]
    async fn delete_also_falls_back_when_shared_cache_points_to_another_region() {
        let answering_base = AtomicUsize::new(1); // points at noam
        let transport = RegionTransport {
            home_fragment: "/ups/emea/v1/",
            status_on_miss: 404,
            seen: Mutex::new(Vec::new()),
        };
        let request = Request {
            method: session::Method::Delete,
            ..Request::get("https://teams.live.com/ups/global/v1/me/endpoints/ep-1")
        };
        let answer = send_with_region_fallback(&transport, request, &answering_base)
            .await
            .unwrap();
        assert_eq!(answer.status, 200);
        let urls: Vec<String> = transport
            .seen
            .lock()
            .unwrap()
            .iter()
            .map(|entry| entry.url.clone())
            .collect();
        assert_eq!(
            urls,
            vec![
                "https://teams.live.com/ups/noam/v1/me/endpoints/ep-1",
                "https://teams.live.com/ups/emea/v1/me/endpoints/ep-1",
            ]
        );
    }

    #[tokio::test]
    async fn non_redirect_error_stops_without_probing_other_regions() {
        let answering_base = AtomicUsize::new(0);
        let transport = RegionTransport {
            home_fragment: "/ups/emea/v1/",
            status_on_miss: 401,
            seen: Mutex::new(Vec::new()),
        };
        let request = Request::with_body(
            session::Method::Put,
            "https://teams.live.com/ups/global/v1/me/forceavailability/",
            json!({ "availability": "Busy" }),
        );

        let answer = send_with_region_fallback(&transport, request, &answering_base)
            .await
            .unwrap();
        assert_eq!(answer.status, 401);
        let urls: Vec<String> = transport
            .seen
            .lock()
            .unwrap()
            .iter()
            .map(|entry| entry.url.clone())
            .collect();
        assert_eq!(
            urls,
            vec!["https://teams.live.com/ups/global/v1/me/forceavailability/"]
        );
    }

    #[tokio::test]
    async fn later_probe_outage_preserves_original_404() {
        struct OutageAfter404(Mutex<usize>);
        impl MessageTransport for OutageAfter404 {
            async fn send(&self, _request: Request) -> Result<ApiResponse> {
                let mut count = self.0.lock().unwrap();
                *count += 1;
                let status = if *count == 1 { 404 } else { 503 };
                Ok(ApiResponse {
                    status,
                    retry_after: None,
                    body: json!(null),
                })
            }
        }
        let answering_base = AtomicUsize::new(0);
        let request = Request::with_body(
            session::Method::Put,
            "https://teams.live.com/ups/global/v1/me/forceavailability/",
            json!({ "availability": "Busy" }),
        );
        let answer = send_with_region_fallback(&OutageAfter404(Mutex::new(0)), request, &answering_base)
            .await
            .unwrap();
        assert_eq!(answer.status, 404);
    }

    #[tokio::test]
    async fn delete_keeps_later_outage_so_retries_continue() {
        struct OutageAfter404(Mutex<usize>);
        impl MessageTransport for OutageAfter404 {
            async fn send(&self, _request: Request) -> Result<ApiResponse> {
                let mut count = self.0.lock().unwrap();
                *count += 1;
                let status = if *count == 1 { 404 } else { 503 };
                Ok(ApiResponse {
                    status,
                    retry_after: None,
                    body: json!(null),
                })
            }
        }
        let answering_base = AtomicUsize::new(0);
        let request = Request {
            method: session::Method::Delete,
            ..Request::get("https://teams.live.com/ups/global/v1/me/endpoints/ep-1")
        };
        let answer = send_with_region_fallback(&OutageAfter404(Mutex::new(0)), request, &answering_base)
            .await
            .unwrap();
        assert_eq!(answer.status, 503);
    }

    #[tokio::test]
    async fn later_probe_transport_error_preserves_original_404() {
        struct ErrorAfter404(Mutex<usize>);
        impl MessageTransport for ErrorAfter404 {
            async fn send(&self, _request: Request) -> Result<ApiResponse> {
                let mut count = self.0.lock().unwrap();
                *count += 1;
                if *count == 1 {
                    Ok(ApiResponse {
                        status: 404,
                        retry_after: None,
                        body: json!(null),
                    })
                } else {
                    Err(crate::error::Error::UnexpectedAnswer("simulated transport error".into()))
                }
            }
        }
        let answering_base = AtomicUsize::new(0);
        let request = Request::with_body(
            session::Method::Put,
            "https://teams.live.com/ups/global/v1/me/forceavailability/",
            json!({ "availability": "Busy" }),
        );
        let answer =
            send_with_region_fallback(&ErrorAfter404(Mutex::new(0)), request, &answering_base)
                .await
                .unwrap();
        assert_eq!(answer.status, 404);
    }
}
