//! Decides that Teams sign-in is finished only when the page holds a fresh access token for
//! the chat service (IC3).
//!
//! Local storage key names that contain `accesstoken` or `refreshtoken` are not enough: a wiped
//! cache still has those names, and treating them as success restarts Chromium and drops the
//! encryption cookie. Merely decrypting sealed entries is not enough either once the encryption
//! cookie persists across restarts, because an expired session still unseals its old entries.
//! And any fresh token is not enough: one service token that is still valid (webshell for
//! example) made the check pass before Teams got its own tokens after a new sign-in, the
//! browser restarted headless and the cache stayed full of expired tokens.

use std::sync::LazyLock;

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

/// True when the page holds a valid access token for IC3, plain or decrypted from a sealed
/// entry. Teams always fetches that one after sign-in and the app can not work without it.
/// Key names, expired entries and tokens for other services are ignored on purpose.
pub(crate) fn sign_in_ready_from_page(value: &Value) -> bool {
    value
        .get("freshResources")
        .and_then(Value::as_array)
        .is_some_and(|resources| {
            resources
                .iter()
                .any(|resource| resource.as_str() == Some(session::IC3))
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn key_names_without_a_usable_token_are_not_ready() {
        let report = json!({"opened": 0, "freshResources": [], "keyNames": true});
        assert!(!sign_in_ready_from_page(&report));
    }

    #[test]
    fn opened_sealed_entries_without_a_fresh_access_token_are_not_ready() {
        assert!(!sign_in_ready_from_page(
            &json!({"opened": 3, "freshResources": []})
        ));
    }

    #[test]
    fn a_fresh_ic3_token_is_ready_plain_or_sealed() {
        assert!(sign_in_ready_from_page(
            &json!({"opened": 0, "freshResources": ["https://ic3.teams.office.com"]})
        ));
        assert!(sign_in_ready_from_page(&json!({
            "opened": 2,
            "freshResources": ["https://graph.microsoft.com", "https://ic3.teams.office.com"]
        })));
    }

    #[test]
    fn a_fresh_token_for_an_other_service_alone_is_not_ready() {
        // the case after a new sign-in: webshell still valid, ic3 long expired
        assert!(!sign_in_ready_from_page(&json!({
            "opened": 19,
            "freshResources": ["https://webshell.suite.office.com"]
        })));
        assert!(!sign_in_ready_from_page(
            &json!({"opened": 1, "freshResources": ["https://ic3.teams.office.com.evil.example"]})
        ));
    }

    #[test]
    fn a_missing_or_old_style_report_is_not_ready() {
        assert!(!sign_in_ready_from_page(&json!({})));
        assert!(!sign_in_ready_from_page(&json!(null)));
        assert!(!sign_in_ready_from_page(
            &json!({"opened": 1, "freshAccess": true})
        ));
        assert!(!sign_in_ready_from_page(
            &json!({"opened": 1, "freshResources": "https://ic3.teams.office.com"})
        ));
    }
}
