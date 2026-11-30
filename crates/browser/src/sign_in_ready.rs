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

/// Page script. Returns `{opened, freshResources}`. `opened` counts sealed entries decrypted with
/// the `msal.cache.encryption` cookie. `freshResources` lists the origins (never the tokens) of
/// bearer access tokens whose `expiresOn` is still in the future, in the clear or opened.
pub(crate) static PAGE_EXPRESSION: LazyLock<String> =
    LazyLock::new(|| PAGE_TEMPLATE.replace("__UNSEAL__", session::UNSEAL_SCRIPT));

const PAGE_TEMPLATE: &str = r#"(async () => {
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
  const fresh = (entry) => entry && entry.credentialType === 'AccessToken' && (!entry.tokenType || entry.tokenType === 'Bearer') && Number(entry.expiresOn) * 1000 > now && typeof entry.secret === 'string' && entry.secret.length > 0;
  const origin = (scope) => { try { return new URL(scope).origin; } catch (error) { return null; } };
  const freshResources = [...new Set(plain.concat(openedEntries).filter(fresh)
    .flatMap((entry) => String(entry.target || '').split(' ').map(origin).filter(Boolean)))];
  return {opened: openedEntries.length, freshResources};
})()"#;

/// Without an IC3 token after this long, other fresh tokens are enough. Normaly Teams has it
/// within a minute, a cloud with an other chat host would else never finish sign-in.
pub(crate) const IC3_GRACE: Duration = Duration::from_secs(180);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PageTokens {
    /// A fresh IC3 token: Teams is signed in.
    Ic3,
    /// Fresh tokens, but none for IC3 (yet).
    OnlyOther,
    None,
}

/// What the page report holds. Key names, expired entries and a malformed report count as none.
pub(crate) fn page_tokens(value: &Value) -> PageTokens {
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
    if resources.contains(&session::IC3) {
        PageTokens::Ic3
    } else if resources.is_empty() {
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
}
