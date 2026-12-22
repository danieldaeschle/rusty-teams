//! Decides that Teams sign-in is finished only when the page holds a fresh access token for
//! the chat service (IC3).
//!
//! Local storage key names that contain `accesstoken` or `refreshtoken` are not enough: a wiped
//! cache still has those names, and treating them as success restarts Chromium and drops the
//! encryption cookie. Merely decrypting sealed entries is not enough either once the encryption
//! cookie persists across restarts, because an expired session still unseals its old entries.
//! Any fresh token is not enough either: one old service token still valid made the check
//! pass before Teams had its own tokens after a new sign-in.

use std::sync::LazyLock;
use std::time::{Duration, Instant};

use serde_json::Value;

/// Page script. Returns `{opened, freshResources, asksForSignIn, hasOlder}`. `opened` counts sealed
/// entries decrypted with the `msal.cache.encryption` cookie. `freshResources` lists the origins (never the
/// tokens) of bearer access tokens whose `expiresOn` is still in the future, in the clear or opened.
/// `asksForSignIn` is Teams web's own state after a failed renewal of the active account: an access
/// token issued before it can still be valid for hours while the page already shows "We need you to
/// sign in again". The record of an org whose tenant login fails (a guest org that asks for MFA)
/// does not count, else the sign-in window never closes for a user with such an org.
/// `hasOlder` says there are valid ones from before `since_ms`, the moment the sign-in window
/// opened (0 when it did not). Those are no proof of the new sign-in: an hour old IC3 token hid
/// the window before Teams had stored the new login.
pub(crate) fn page_expression(since_ms: u64) -> String {
    static EXPRESSION: LazyLock<String> = LazyLock::new(|| {
        PAGE_TEMPLATE
            .replace("__UNSEAL__", session::UNSEAL_SCRIPT)
            .replace("__ASKS_FOR_SIGN_IN__", session::ASKS_FOR_SIGN_IN_SCRIPT)
    });
    EXPRESSION.replace("__SINCE__", &since_ms.to_string())
}

const PAGE_TEMPLATE: &str = r#"(async () => {
  const sealed = [];
  const plain = [];
  const asksForSignIn = (__ASKS_FOR_SIGN_IN__)();
  for (let index = 0; index < localStorage.length; index++) {
    const key = localStorage.key(index);
    let entry;
    try { entry = JSON.parse(localStorage.getItem(key)); } catch (error) { continue; }
    if (!entry || typeof entry !== 'object') continue;
    if (entry.id && entry.nonce && entry.data) sealed.push([key, entry]);
    else plain.push(entry);
  }
  const unsealEntries = __UNSEAL__;
  const openedEntries = (await unsealEntries(sealed, new Map())).map(([key, entry]) => entry);
  const now = Date.now();
  const fresh = (entry) => entry && entry.credentialType === 'AccessToken' && (!entry.tokenType || entry.tokenType === 'Bearer') && Number(entry.expiresOn) * 1000 > now && typeof entry.secret === 'string' && entry.secret.length > 0;
  const origin = (scope) => { try { return new URL(scope).origin; } catch (error) { return null; } };
  const since = __SINCE__;
  const valid = plain.concat(openedEntries).filter(fresh);
  const recent = valid.filter((entry) => since === 0 || Number(entry.cachedAt) * 1000 >= since);
  const freshResources = [...new Set(recent
    .flatMap((entry) => String(entry.target || '').split(' ').map(origin).filter(Boolean)))];
  return {opened: openedEntries.length, freshResources, asksForSignIn, hasOlder: recent.length < valid.length};
})()"#;

/// Without an IC3 token after this long, other fresh tokens are enough. Normaly Teams has it
/// within a minute, a cloud with an other chat host would else never finish sign-in.
pub(crate) const IC3_GRACE: Duration = Duration::from_secs(180);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PageTokens {
    /// A fresh IC3 token: Teams is signed in.
    Ic3,
    /// Fresh tokens, but none for IC3 (yet), or only ones from before the sign-in window.
    OnlyOther,
    None,
}

/// What the page report holds. Key names, expired entries and a malformed report count as none,
/// and so does every token while Teams web itself asks to sign in again.
pub(crate) fn page_tokens(value: &Value) -> PageTokens {
    if value.get("asksForSignIn").and_then(Value::as_bool) == Some(true) {
        return PageTokens::None;
    }
    let resources = value
        .get("freshResources")
        .and_then(Value::as_array)
        .map(|resources| {
            resources
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let has_older = value.get("hasOlder").and_then(Value::as_bool) == Some(true);
    if resources.contains(&session::IC3) {
        PageTokens::Ic3
    } else if resources.is_empty() && !has_older {
        PageTokens::None
    } else {
        PageTokens::OnlyOther
    }
}

/// Longest pause between two checks that still counts as one wait. The caller checks every
/// half second while it waits, a longer pause means it stopped checking (the login page was
/// open), so the grace starts over. Else a slow MFA sign-in uses up the grace in advance.
/// Well above the 5s probe timeout, so a slow browser does not restart the wait each check.
pub(crate) const MAX_CHECK_GAP: Duration = Duration::from_secs(20);

/// How long only other tokens are seen, over checks that follow each other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct OtherWait {
    since: Instant,
    last: Instant,
}

/// Ready on an IC3 token, or on other fresh tokens once they are there for `IC3_GRACE`
/// without a pause longer than `MAX_CHECK_GAP`. `wait` is kept by the caller.
pub(crate) fn sign_in_ready(
    tokens: PageTokens,
    wait: &mut Option<OtherWait>,
    now: Instant,
) -> bool {
    match tokens {
        PageTokens::Ic3 => {
            *wait = None;
            true
        }
        PageTokens::None => {
            *wait = None;
            false
        }
        PageTokens::OnlyOther => {
            let since = match *wait {
                Some(w) if now.saturating_duration_since(w.last) <= MAX_CHECK_GAP => w.since,
                _ => now,
            };
            *wait = Some(OtherWait { since, last: now });
            now.saturating_duration_since(since) >= IC3_GRACE
        }
    }
}

/// Removes stale MSAL cache entries and Teams auth-error records from `localStorage` on
/// `teams.cloud.microsoft` without touching Microsoft's sign-in cookies (`ESTSAUTHPERSISTENT`).
///
/// When every 24-hour refresh token has expired, Teams keeps rendering cached chats with an
/// auth-error flag (`tmp.auth.v1.*.UserAuthState`) instead of redirecting to
/// `login.microsoftonline.com`. Clearing those stale entries forces a top-level OAuth authorize
/// on the next load, which renews silently when the sign-in cookie is still valid or shows the
/// real Microsoft sign-in prompt when interaction (e.g. MFA) is required.
pub(crate) const CLEAR_STALE_AUTH_EXPRESSION: &str = r#"(() => {
  let removed = 0;
  const keys = [];
  for (let index = 0; index < localStorage.length; index++) {
    const key = localStorage.key(index);
    if (key) keys.push(key);
  }
  for (const key of keys) {
    if (key.startsWith('tmp.auth.v1.') || key.startsWith('msal.') || key.endsWith('active-account-filters')) {
      localStorage.removeItem(key);
      removed++;
      continue;
    }
    let entry;
    try { entry = JSON.parse(localStorage.getItem(key)); } catch (error) { continue; }
    if (!entry || typeof entry !== 'object') continue;
    const isMsal = entry.credentialType === 'AccessToken'
      || entry.credentialType === 'RefreshToken'
      || entry.credentialType === 'IdToken'
      || entry.credentialType === 'Account'
      || typeof entry.homeAccountId === 'string'
      || (entry.id && entry.nonce && entry.data);
    if (isMsal) {
      localStorage.removeItem(key);
      removed++;
    }
  }
  return removed;
})()"#;

/// Scope the guest-org probe asks Graph for. A leftover token for another resource does not
/// satisfy that call, which is why a guest sign-in must not treat every fresh realm token as done.
pub(crate) const GUEST_GRAPH_SCOPE: &str = "User.ReadBasic.All";

/// Page script for a guest sign-in. Returns `{guestReady}`. A fresh bearer access token of `realm`
/// counts only when its `target` grants `GUEST_GRAPH_SCOPE`, or when `cachedAt` is at or after
/// `since_ms` (written during this sign-in). Expired tokens, home tokens and older tokens for
/// another scope do not count.
pub(crate) fn guest_page_expression(realm: &str, since_ms: u64) -> String {
    let realm =
        serde_json::to_string(&realm.to_ascii_lowercase()).unwrap_or_else(|_| "\"\"".into());
    GUEST_PAGE_TEMPLATE
        .replace("__UNSEAL__", session::UNSEAL_SCRIPT)
        .replace("__REALM__", &realm)
        .replace("__SINCE__", &since_ms.to_string())
        .replace("__SCOPE__", GUEST_GRAPH_SCOPE)
}

const GUEST_PAGE_TEMPLATE: &str = r#"(async () => {
  const sealed = [];
  const plain = [];
  for (let index = 0; index < localStorage.length; index++) {
    const key = localStorage.key(index);
    let entry;
    try { entry = JSON.parse(localStorage.getItem(key)); } catch (error) { continue; }
    if (!entry || typeof entry !== 'object') continue;
    if (entry.id && entry.nonce && entry.data) sealed.push([key, entry]);
    else plain.push(entry);
  }
  const unsealEntries = __UNSEAL__;
  const openedEntries = (await unsealEntries(sealed, new Map())).map(([key, entry]) => entry);
  const now = Date.now();
  const realm = __REALM__;
  const since = __SINCE__;
  const scope = "__SCOPE__".toLowerCase();
  const wanted = "https://graph.microsoft.com/" + scope;
  const normalize = (value) => value.toLowerCase().replace(/\/\/+(?=[^/]*$)/, '/');
  const covers = (value, name) => value === name || value === name + '.all';
  const grants = (target) => String(target || '').split(' ').some((part) => {
    const name = normalize(part);
    return covers(name, wanted) || covers(part.toLowerCase(), scope);
  });
  const counts = (entry) => entry && entry.credentialType === 'AccessToken'
    && String(entry.realm || '').toLowerCase() === realm
    && (!entry.tokenType || entry.tokenType === 'Bearer')
    && Number(entry.expiresOn) * 1000 > now
    && typeof entry.secret === 'string' && entry.secret.length > 0
    && (grants(entry.target) || (since > 0 && Number(entry.cachedAt) * 1000 >= since));
  return {guestReady: plain.some(counts) || openedEntries.some(counts)};
})()"#;

/// What the guest page report says. A missing or old-style report is not ready.
pub(crate) fn guest_sign_in_ready(value: &Value) -> bool {
    value
        .get("guestReady")
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

/// Documents the page-script rule for unit tests: the refused Graph scope, or a token cached at or
/// after this sign-in started. Does not execute the JavaScript; `grants` / `normalize` live only in
/// the script string.
#[cfg(test)]
pub(crate) fn guest_token_counts(
    grants_scope: bool,
    cached_at_ms: Option<u64>,
    since_ms: u64,
) -> bool {
    grants_scope || (since_ms > 0 && cached_at_ms.is_some_and(|cached_at| cached_at >= since_ms))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const IC3: &str = session::IC3;

    #[test]
    fn ic3_is_a_canonical_origin() {
        // the page reports URL origins, so the constant must be one too
        assert_eq!(
            url::Url::parse(IC3).unwrap().origin().ascii_serialization(),
            IC3
        );
    }

    #[test]
    fn key_names_without_a_usable_token_are_none() {
        let report = json!({"opened": 0, "freshResources": [], "keyNames": true});
        assert_eq!(page_tokens(&report), PageTokens::None);
        assert_eq!(
            page_tokens(&json!({"opened": 3, "freshResources": []})),
            PageTokens::None
        );
    }

    #[test]
    fn the_page_script_uses_the_shared_sign_in_check() {
        let expression = page_expression(0);
        assert!(expression.contains(session::ASKS_FOR_SIGN_IN_SCRIPT));
        assert!(!expression.contains("__ASKS_FOR_SIGN_IN__"));
        assert!(!expression.contains("__UNSEAL__"));
    }

    #[test]
    fn a_fresh_ic3_token_does_not_count_while_teams_asks_to_sign_in_again() {
        let report = json!({"opened": 20, "freshResources": [IC3], "asksForSignIn": true});
        assert_eq!(page_tokens(&report), PageTokens::None);
        let report = json!({"opened": 20, "freshResources": [IC3], "asksForSignIn": false});
        assert_eq!(page_tokens(&report), PageTokens::Ic3);
    }

    #[test]
    fn a_token_from_before_the_window_waits_like_other_tokens() {
        assert_eq!(
            page_tokens(&json!({"opened": 3, "freshResources": [], "hasOlder": true})),
            PageTokens::OnlyOther
        );
        assert_eq!(
            page_tokens(&json!({"opened": 3, "freshResources": [IC3], "hasOlder": true})),
            PageTokens::Ic3
        );
        assert_eq!(
            page_tokens(&json!({"opened": 0, "freshResources": [], "hasOlder": false})),
            PageTokens::None
        );
        assert!(page_expression(1234).contains("const since = 1234;"));
    }

    #[test]
    fn a_fresh_ic3_token_is_ic3_plain_or_sealed() {
        assert_eq!(
            page_tokens(&json!({"opened": 0, "freshResources": [IC3]})),
            PageTokens::Ic3
        );
        assert_eq!(
            page_tokens(
                &json!({"opened": 2, "freshResources": ["https://graph.microsoft.com", IC3]})
            ),
            PageTokens::Ic3
        );
    }

    #[test]
    fn other_services_or_a_look_alike_are_only_other() {
        // the case after a new sign-in: webshell still valid, ic3 long expired
        assert_eq!(
            page_tokens(
                &json!({"opened": 19, "freshResources": ["https://webshell.suite.office.com"]})
            ),
            PageTokens::OnlyOther
        );
        assert_eq!(
            page_tokens(
                &json!({"opened": 1, "freshResources": ["https://ic3.teams.office.com.evil.example"]})
            ),
            PageTokens::OnlyOther
        );
    }

    #[test]
    fn a_missing_or_old_style_report_is_none() {
        for report in [
            json!({}),
            json!(null),
            json!({"opened": 1, "freshAccess": true}),
            json!({"opened": 1, "freshResources": IC3}),
            json!({"opened": 1, "freshResources": [null, 3]}),
        ] {
            assert_eq!(page_tokens(&report), PageTokens::None, "{report}");
        }
    }

    /// Checks `OnlyOther` every half second from `from` until `until`, the last result.
    fn poll_other(wait: &mut Option<OtherWait>, from: Instant, until: Instant) -> bool {
        let step = Duration::from_millis(500);
        let mut now = from;
        let mut ready = sign_in_ready(PageTokens::OnlyOther, wait, now);
        while now + step <= until {
            now += step;
            ready = sign_in_ready(PageTokens::OnlyOther, wait, now);
        }
        ready
    }

    #[test]
    fn ic3_is_ready_at_once_and_other_tokens_only_after_the_grace() {
        let start = Instant::now();
        let mut wait = None;
        assert!(!sign_in_ready(PageTokens::OnlyOther, &mut wait, start));
        assert!(!poll_other(
            &mut wait,
            start,
            start + IC3_GRACE - Duration::from_secs(1)
        ));
        assert!(poll_other(&mut wait, start, start + IC3_GRACE));
        // no tokens resets the clock
        assert!(!sign_in_ready(
            PageTokens::None,
            &mut wait,
            start + IC3_GRACE
        ));
        assert!(!sign_in_ready(
            PageTokens::OnlyOther,
            &mut wait,
            start + IC3_GRACE * 2
        ));
        assert!(sign_in_ready(PageTokens::Ic3, &mut wait, start));
        assert_eq!(wait, None);
    }

    #[test]
    fn a_gap_between_checks_starts_the_grace_again() {
        // old webshell token seen, then the login page, the user takes longer than the grace
        let start = Instant::now();
        let mut wait = None;
        assert!(!sign_in_ready(PageTokens::OnlyOther, &mut wait, start));
        let back = start + IC3_GRACE + Duration::from_secs(60);
        assert!(!sign_in_ready(PageTokens::OnlyOther, &mut wait, back));
        assert!(!poll_other(
            &mut wait,
            back,
            back + IC3_GRACE - Duration::from_secs(1)
        ));
        assert!(poll_other(&mut wait, back, back + IC3_GRACE));
    }

    #[test]
    fn a_short_gap_keeps_the_wait() {
        let start = Instant::now();
        let mut wait = None;
        assert!(!poll_other(
            &mut wait,
            start,
            start + IC3_GRACE - MAX_CHECK_GAP
        ));
        assert!(sign_in_ready(
            PageTokens::OnlyOther,
            &mut wait,
            start + IC3_GRACE
        ));
    }

    #[test]
    fn a_guest_realm_and_its_start_go_into_the_script() {
        let script = guest_page_expression("AAAA-01", 1_700_000_000_000);
        assert!(script.contains(r#"const realm = "aaaa-01";"#));
        assert!(script.contains("const since = 1700000000000;"));
        assert!(script.contains("User.ReadBasic.All"));
        assert!(!script.contains("__REALM__"));
        assert!(!script.contains("__SINCE__"));
    }

    #[test]
    fn a_guest_report_counts_only_guest_ready() {
        assert!(guest_sign_in_ready(&json!({"guestReady": true})));
        assert!(!guest_sign_in_ready(&json!({"guestReady": false})));
        assert!(!guest_sign_in_ready(&json!({"freshAccess": true})));
        assert!(!guest_sign_in_ready(&json!({})));
    }

    #[test]
    fn a_leftover_guest_token_of_another_scope_does_not_count() {
        let since = 1_700_000_000_000;
        assert!(!guest_token_counts(false, Some(since - 60_000), since));
        assert!(!guest_token_counts(false, None, since));
        assert!(!guest_token_counts(false, Some(since), 0));
        assert!(guest_token_counts(true, Some(since - 60_000), since));
        assert!(guest_token_counts(false, Some(since), since));
        assert!(guest_token_counts(false, Some(since + 1_000), since));
    }
}
