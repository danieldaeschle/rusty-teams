//! Native `POST /api/authsvc/v1.0/authz` lookup and cache for Work `SkypeToken` consumers.
//!
//! Replaces the per-call page-JS `skype_token.js` fetch when `Session::is_native()` is enabled
//! and `endpoints::resolve` has confirmed the session's Teams origin, so AMS uploads/downloads
//! and pinned-post requests do not wake the managed browser tab.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Weak};
use std::time::{Duration, Instant};

use serde_json::Value;
use session::{ApiResponse, App, Method, Request, SPACES, Scope, Session};
use tokio::sync::Mutex;

use crate::error::{Error, Result};

const EXPIRY_MARGIN: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AuthzInfo {
    pub skype_token: String,
    pub expires_at: Instant,
    pub chat_service: Option<String>,
}

type CacheKey = (u64, u64);

#[derive(Default)]
struct AuthzCache {
    entries: Mutex<HashMap<CacheKey, AuthzInfo>>,
    /// One in-flight `authz` request per session/epoch (`Weak` so idle keys are pruned automatically).
    gates: Mutex<HashMap<CacheKey, Weak<Mutex<()>>>>,
}

impl AuthzCache {
    async fn gate_for(&self, key: CacheKey) -> Arc<Mutex<()>> {
        let mut gates = self.gates.lock().await;
        gates.retain(|_, weak| weak.strong_count() > 0);
        if let Some(existing) = gates.get(&key).and_then(Weak::upgrade) {
            return existing;
        }
        let gate = Arc::new(Mutex::new(()));
        gates.insert(key, Arc::downgrade(&gate));
        gate
    }

    async fn get_or_fetch<F, Fut>(&self, key: CacheKey, now: Instant, fetch: F) -> Result<AuthzInfo>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<AuthzInfo>>,
    {
        if let Some(cached) = self.valid(key, now).await {
            return Ok(cached);
        }
        let gate = self.gate_for(key).await;
        let _turn = gate.lock().await;
        // Another caller waiting on the same key may have populated the cache while we waited.
        let now = Instant::now();
        if let Some(cached) = self.valid(key, now).await {
            return Ok(cached);
        }
        let fresh = fetch().await?;
        let mut entries = self.entries.lock().await;
        entries.retain(|_, entry| now + EXPIRY_MARGIN < entry.expires_at);
        entries.insert(key, fresh.clone());
        Ok(fresh)
    }

    async fn valid(&self, key: CacheKey, now: Instant) -> Option<AuthzInfo> {
        let guard = self.entries.lock().await;
        let entry = guard.get(&key)?;
        (now + EXPIRY_MARGIN < entry.expires_at).then(|| entry.clone())
    }

    /// Removes the cached entry only if it still holds `rejected_token`, so a late 401
    /// from an older request cannot evict a freshly fetched token.
    async fn invalidate(&self, key: CacheKey, rejected_token: &str) {
        let mut entries = self.entries.lock().await;
        if entries
            .get(&key)
            .is_some_and(|entry| entry.skype_token == rejected_token)
        {
            entries.remove(&key);
        }
        let now = Instant::now();
        entries.retain(|_, entry| now + EXPIRY_MARGIN < entry.expires_at);
    }
}

static CACHE: LazyLock<AuthzCache> = LazyLock::new(AuthzCache::default);
/// Part of the key, so a token asked for before the sign-in ran out is never used after it.
static SIGN_INS: AtomicU64 = AtomicU64::new(0);

fn cache_key(session: &Session) -> CacheKey {
    let (id, epoch) = session.cache_key();
    (id, epoch + SIGN_INS.load(Ordering::Acquire))
}

/// The app needs a new sign-in, which can be another user on the same browser.
pub fn forget_skype_tokens() {
    SIGN_INS.fetch_add(1, Ordering::AcqRel);
}

/// Returns `(skype_token, chat_service)` for AMS and pinned-post requests, posting only
/// to the validated `authz_urls` of the session's Teams cloud.
pub(crate) async fn skype_token(
    session: &Session,
    authz_urls: &[String],
) -> Result<(String, Option<String>)> {
    let key = cache_key(session);
    let info = CACHE
        .get_or_fetch(key, Instant::now(), || fetch_authz(session, authz_urls))
        .await?;
    Ok((info.skype_token, info.chat_service))
}

pub(crate) async fn invalidate(session: &Session, rejected_token: &str) {
    CACHE.invalidate(cache_key(session), rejected_token).await;
}

async fn fetch_authz(session: &Session, authz_urls: &[String]) -> Result<AuthzInfo> {
    if authz_urls.is_empty() {
        return Err(Error::UnexpectedAnswer("no validated authz origin".into()));
    }
    let scope = Scope::new(SPACES, "authorization.readwrite");
    // Attach the bearer on an anonymous request so a 401 stays visible here. A
    // non-anonymous 401 makes Session reload the browser before the commercial
    // fallback (`teams.microsoft.com`) can run.
    let response = with_fresh_bearer_after_401(
        |force_refresh| session.access_token(App::Teams, &scope, force_refresh),
        |bearer| {
            let scope = &scope;
            async move {
                walk_authz_urls(authz_urls, |url| {
                    let (url, bearer) = (url.to_owned(), bearer.clone());
                    async move { post_authz(session, &url, scope, &bearer).await }
                })
                .await
            }
        },
    )
    .await?;
    if !(200..300).contains(&response.status) {
        return Err(Error::UnexpectedAnswer(format!(
            "authz failed with HTTP {}",
            response.status
        )));
    }
    parse_authz(&response.body, Instant::now())
}

async fn post_authz(
    session: &Session,
    url: &str,
    scope: &Scope,
    bearer: &str,
) -> Result<ApiResponse> {
    let mut request = Request::get(url);
    request.method = Method::Post;
    request.anonymous = true;
    request
        .headers
        .push(("Authorization".to_owned(), format!("Bearer {bearer}")));
    Ok(session.batch(&[request], scope).await?.remove(0))
}

/// Runs the walk again with a replaced bearer when one of its hosts refused the first one and
/// none gave tokens, whichever host that was.
async fn with_fresh_bearer_after_401<T, TokenFut, W, WalkFut>(
    token: T,
    walk: W,
) -> Result<ApiResponse>
where
    T: Fn(bool) -> TokenFut,
    TokenFut: Future<Output = session::Result<String>>,
    W: Fn(String) -> WalkFut,
    WalkFut: Future<Output = Result<Walked>>,
{
    let first = walk(token(false).await?).await?;
    if (200..300).contains(&first.response.status) || !first.refused {
        return Ok(first.response);
    }
    Ok(walk(token(true).await?).await?.response)
}

struct Walked {
    response: ApiResponse,
    /// A host answered 401, even if a later one did not answer at all.
    refused: bool,
}

/// Posts each permitted authz URL until one succeeds or the status is not a fallback case.
/// Every fallback answer replaces the previous one, so a later 500 is what the caller reports.
async fn walk_authz_urls<F, Fut>(urls: &[String], mut post: F) -> Result<Walked>
where
    F: FnMut(&str) -> Fut,
    Fut: Future<Output = Result<ApiResponse>>,
{
    let Some((first, fallbacks)) = urls.split_first() else {
        return Err(Error::UnexpectedAnswer("no validated authz origin".into()));
    };
    let mut response = post(first).await?;
    let mut refused = response.status == 401;
    for url in fallbacks {
        if !matches!(response.status, 0 | 401) {
            break;
        }
        response = post(url).await?;
        refused |= response.status == 401;
    }
    Ok(Walked { response, refused })
}

fn parse_authz(body: &Value, now: Instant) -> Result<AuthzInfo> {
    let tokens = body
        .get("tokens")
        .ok_or_else(|| Error::UnexpectedAnswer("authz response missing tokens".into()))?;
    let skype_token = tokens
        .get("skypeToken")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| Error::UnexpectedAnswer("authz response missing skypeToken".into()))?
        .to_owned();
    let expires_in = tokens
        .get("expiresIn")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        })
        .unwrap_or(0);
    let chat_service = body
        .get("regionGtms")
        .and_then(|g| g.get("chatService"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    Ok(AuthzInfo {
        skype_token,
        expires_at: now + Duration::from_secs(expires_in),
        chat_service,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use serde_json::json;

    use super::*;

    fn sample_info(token: &str, ttl_secs: u64) -> AuthzInfo {
        AuthzInfo {
            skype_token: token.to_owned(),
            expires_at: Instant::now() + Duration::from_secs(ttl_secs),
            chat_service: Some("https://eu.ng.msg.teams.microsoft.com".into()),
        }
    }

    #[test]
    fn parses_authz_tokens_and_chat_service() {
        let now = Instant::now();
        let info = parse_authz(
            &json!({
                "tokens": { "skypeToken": "sk-1", "expiresIn": 3600 },
                "regionGtms": {
                    "chatService": "https://eu.ng.msg.teams.microsoft.com"
                }
            }),
            now,
        )
        .unwrap();
        assert_eq!(info.skype_token, "sk-1");
        assert_eq!(info.expires_at, now + Duration::from_secs(3600));
        assert_eq!(
            info.chat_service.as_deref(),
            Some("https://eu.ng.msg.teams.microsoft.com")
        );
    }

    #[test]
    fn rejects_tokenless_responses_and_parses_string_expires_in() {
        let now = Instant::now();
        let string_exp = parse_authz(
            &json!({ "tokens": { "skypeToken": "sk-2", "expiresIn": "1800" } }),
            now,
        )
        .unwrap();
        assert_eq!(string_exp.expires_at, now + Duration::from_secs(1800));
        // Region-only responses without a skypeToken must be rejected so they are never cached.
        assert!(
            parse_authz(
                &json!({ "regionGtms": { "unifiedPresence": "https://presence.teams.microsoft.com" } }),
                now,
            )
            .is_err()
        );
        assert!(parse_authz(&json!({ "tokens": {} }), now).is_err());
        assert!(parse_authz(&json!({}), now).is_err());
    }

    #[tokio::test]
    async fn concurrent_callers_share_one_authz_fetch_and_invalidation_is_token_scoped() {
        let cache = Arc::new(AuthzCache::default());
        let calls = Arc::new(AtomicUsize::new(0));

        let f1 = {
            let cache = cache.clone();
            let calls = calls.clone();
            tokio::spawn(async move {
                cache
                    .get_or_fetch((1, 0), Instant::now(), || async move {
                        tokio::time::sleep(Duration::from_millis(30)).await;
                        let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                        Ok(sample_info(&format!("sk-{n}"), 3600))
                    })
                    .await
                    .unwrap()
            })
        };
        let f2 = {
            let cache = cache.clone();
            let calls = calls.clone();
            tokio::spawn(async move {
                cache
                    .get_or_fetch((1, 0), Instant::now(), || async move {
                        let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                        Ok(sample_info(&format!("sk-{n}"), 3600))
                    })
                    .await
                    .unwrap()
            })
        };
        let (a, b) = tokio::join!(f1, f2);
        assert_eq!(a.unwrap().skype_token, "sk-1");
        assert_eq!(b.unwrap().skype_token, "sk-1");
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Separate session/epoch key does not reuse (1, 0).
        let next_epoch = cache
            .get_or_fetch((1, 1), Instant::now(), || async {
                let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(sample_info(&format!("sk-{n}"), 3600))
            })
            .await
            .unwrap();
        assert_eq!(next_epoch.skype_token, "sk-2");
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        // Stale invalidation with a non-matching token does NOT evict sk-1.
        cache.invalidate((1, 0), "sk-stale").await;
        let still_cached = cache
            .get_or_fetch((1, 0), Instant::now(), || async {
                panic!("should not refetch")
            })
            .await
            .unwrap();
        assert_eq!(still_cached.skype_token, "sk-1");

        // Matching invalidation forces a fresh fetch.
        cache.invalidate((1, 0), "sk-1").await;
        let refreshed = cache
            .get_or_fetch((1, 0), Instant::now(), || async {
                let n = calls.fetch_add(1, Ordering::SeqCst) + 1;
                Ok(sample_info(&format!("sk-{n}"), 3600))
            })
            .await
            .unwrap();
        assert_eq!(refreshed.skype_token, "sk-3");
    }

    #[tokio::test]
    async fn failed_fetch_does_not_poison_cache_and_expired_entries_are_pruned() {
        let cache = AuthzCache::default();
        let err = cache
            .get_or_fetch((10, 0), Instant::now(), || async {
                Err(Error::UnexpectedAnswer("authz failed with HTTP 500".into()))
            })
            .await;
        assert!(err.is_err());

        let recovered = cache
            .get_or_fetch((10, 0), Instant::now(), || async {
                Ok(sample_info("sk-recovered", 3600))
            })
            .await
            .unwrap();
        assert_eq!(recovered.skype_token, "sk-recovered");

        let short = cache
            .get_or_fetch((11, 0), Instant::now(), || async {
                Ok(sample_info("expiring-soon", 30))
            })
            .await
            .unwrap();
        assert_eq!(short.skype_token, "expiring-soon");

        let next = cache
            .get_or_fetch((12, 0), Instant::now(), || async {
                Ok(sample_info("fresh", 3600))
            })
            .await
            .unwrap();
        assert_eq!(next.skype_token, "fresh");
        assert!(!cache.entries.lock().await.contains_key(&(11, 0)));
        let _ = cache.gate_for((13, 0)).await;
        assert_eq!(cache.gates.lock().await.len(), 1);
    }

    fn answer(status: u16) -> ApiResponse {
        ApiResponse {
            status,
            body: json!({}),
            retry_after: None,
        }
    }

    #[tokio::test]
    async fn primary_401_tries_the_fallback_and_keeps_the_fallback_status() {
        let urls = vec![
            "https://teams.cloud.microsoft/api/authsvc/v1.0/authz".into(),
            "https://teams.microsoft.com/api/authsvc/v1.0/authz".into(),
        ];
        let calls = AtomicUsize::new(0);
        let ok = walk_authz_urls(&urls, |url| {
            let n = calls.fetch_add(1, Ordering::SeqCst);
            let url = url.to_owned();
            async move {
                if n == 0 {
                    assert!(url.contains("teams.cloud.microsoft"));
                    Ok(answer(401))
                } else {
                    assert!(url.contains("teams.microsoft.com"));
                    Ok(answer(200))
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(ok.response.status, 200);
        assert_eq!(calls.load(Ordering::SeqCst), 2);

        let failed = walk_authz_urls(&urls, |url| {
            let url = url.to_owned();
            async move {
                if url.contains("teams.cloud.microsoft") {
                    Ok(answer(401))
                } else {
                    Ok(answer(500))
                }
            }
        })
        .await
        .unwrap();
        assert_eq!(failed.response.status, 500);
    }

    #[tokio::test]
    async fn a_refused_bearer_is_replaced_once_whichever_host_refused_it() {
        let urls = [
            "https://primary/authz".to_owned(),
            "https://fallback/authz".to_owned(),
        ];
        for (primary, fallback, asks) in [
            (401, 0, vec![false, true]),
            (0, 401, vec![false, true]),
            (401, 401, vec![false, true]),
            (0, 0, vec![false]),
            (500, 200, vec![false]),
            (401, 200, vec![false]),
        ] {
            let asked = std::sync::Mutex::new(Vec::new());
            let urls = &urls;
            let answered = with_fresh_bearer_after_401(
                |force_refresh| {
                    asked.lock().unwrap().push(force_refresh);
                    let bearer = if force_refresh { "fresh" } else { "old" };
                    async move { Ok(bearer.to_owned()) }
                },
                |bearer| async move {
                    walk_authz_urls(urls, |url| {
                        let status = match (bearer.as_str(), url.contains("primary")) {
                            ("fresh", _) => 200,
                            (_, true) => primary,
                            (_, false) => fallback,
                        };
                        async move { Ok(answer(status)) }
                    })
                    .await
                },
            )
            .await
            .unwrap();
            assert_eq!(*asked.lock().unwrap(), asks, "{primary} {fallback}");
            assert_eq!(
                answered.status == 200,
                asks.len() == 2 || (primary, fallback) == (401, 200)
            );
        }
    }
}
