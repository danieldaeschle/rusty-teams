//! Detects when Microsoft refuses work-only Teams resources for a personal (MSA) account,
//! and reads the signed-in personal account name from the Teams Free page cache.

use std::sync::LazyLock;

use serde_json::Value;

use crate::session::TOKEN_CACHE_SCRIPT;
use crate::token_plane::CONSUMER_TENANT_ID;

/// Home tenant and any guest tenant realms already cached in the Teams page's MSAL storage.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TenantHints {
    pub home_tenant: Option<String>,
    pub guest_tenants: Vec<String>,
}

impl TenantHints {
    pub fn is_consumer_home(&self) -> bool {
        self.home_tenant
            .as_deref()
            .is_some_and(|tenant| tenant.eq_ignore_ascii_case(CONSUMER_TENANT_ID))
    }
}

/// Reads the signed-in account's home tenant and any guest tenant realms cached on the Teams
/// page without touching or returning any bearer tokens.
pub static TENANT_HINTS_EXPRESSION: LazyLock<String> =
    LazyLock::new(|| TENANT_HINTS_TEMPLATE.replace("__TOKEN_CACHE__", &TOKEN_CACHE_SCRIPT));

const TENANT_HINTS_TEMPLATE: &str = r#"(async () => {
  const readTokenCache = __TOKEN_CACHE__;
  let activeHome = null;
  const homes = new Set();
  const entries = [];
  const consumer = "9188040d-6c67-4c5b-b112-36a304b66dad";
  const isTenantId = (value) => typeof value === 'string' && /^[0-9a-f-]+$/i.test(value);
  for (const [key, entry] of await readTokenCache(new Map())) {
    if (key.endsWith('active-account-filters') && entry.homeAccountId) activeHome = entry.homeAccountId;
    if (typeof entry.homeAccountId === 'string' && entry.homeAccountId.includes('.')) {
      homes.add(entry.homeAccountId);
    }
    entries.push(entry);
  }
  const homeId = activeHome || (homes.size === 1 ? Array.from(homes)[0] : null);
  const rawHomeTenant = homeId && homeId.includes('.') ? homeId.split('.')[1].toLowerCase() : null;
  const homeTenant = isTenantId(rawHomeTenant) ? rawHomeTenant : null;
  const realms = [];
  for (const entry of entries) {
    if (!homeId || entry.homeAccountId !== homeId) continue;
    if (isTenantId(entry.realm)) {
      const realm = entry.realm.toLowerCase();
      if (!realms.includes(realm)) realms.push(realm);
    }
  }
  const guestTenants = realms.filter((realm) => realm !== consumer && realm !== homeTenant);
  return {homeTenant, guestTenants};
})()"#;

pub fn parse_tenant_hints(value: &Value) -> TenantHints {
    let home_tenant = value
        .get("homeTenant")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|tenant| !tenant.is_empty())
        .map(str::to_ascii_lowercase);
    let guest_tenants = value
        .get("guestTenants")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(|tenant| tenant.trim().to_ascii_lowercase())
                .filter(|tenant| {
                    !tenant.is_empty()
                        && !tenant.eq_ignore_ascii_case(CONSUMER_TENANT_ID)
                        && home_tenant
                            .as_deref()
                            .is_none_or(|home| !tenant.eq_ignore_ascii_case(home))
                })
                .collect()
        })
        .unwrap_or_default();
    TenantHints {
        home_tenant,
        guest_tenants,
    }
}

/// Personal ready check and account name from the Teams Free page's MSAL cache. Bearers never
/// leave the page; only a fresh `auth.fl.teams` token and, when the cache names one, the signed-in
/// account name come back.
pub static PERSONAL_SIGN_IN_EXPRESSION: LazyLock<String> =
    LazyLock::new(|| SIGN_IN_TEMPLATE.replace("__TOKEN_CACHE__", &TOKEN_CACHE_SCRIPT));

const SIGN_IN_TEMPLATE: &str = r#"(async () => {
  const readTokenCache = __TOKEN_CACHE__;
  const now = Date.now();
  let activeHome = null;
  const accounts = [];
  const plainNames = new Map();
  const tokens = [];
  const add = (value, homeAccountId) => {
    if (typeof value !== 'string') return;
    const trimmed = value.trim();
    if (!trimmed) return;
    if (!trimmed.includes('@')) {
      if (homeAccountId && !plainNames.get(homeAccountId)) plainNames.set(homeAccountId, trimmed);
      return;
    }
    if (accounts.some((seen) => seen.name.toLowerCase() === trimmed.toLowerCase())) return;
    accounts.push({name: trimmed, home: homeAccountId || null});
  };
  const fromClaims = (claims, home) => {
    if (!claims || typeof claims !== 'object') return;
    add(claims.preferred_username, home);
    add(claims.upn, home);
    add(claims.email, home);
    add(claims.unique_name, home);
  };
  for (const [key, entry] of await readTokenCache(new Map())) {
    if (key.endsWith('active-account-filters') && entry.homeAccountId) activeHome = entry.homeAccountId;
    if (typeof entry.username === 'string' && entry.homeAccountId && !plainNames.has(entry.homeAccountId)) {
      plainNames.set(entry.homeAccountId, '');
    }
    add(entry.username, entry.homeAccountId);
    add(entry.preferred_username, entry.homeAccountId);
    add(entry.upn, entry.homeAccountId);
    add(entry.email, entry.homeAccountId);
    fromClaims(entry.claims, entry.homeAccountId);
    fromClaims(entry.idTokenClaims, entry.homeAccountId);
    if (entry.credentialType !== 'AccessToken') continue;
    if (entry.tokenType && entry.tokenType !== 'Bearer') continue;
    if (typeof entry.secret !== 'string' || !entry.secret) continue;
    if (Number(entry.expiresOn) * 1000 <= now) continue;
    if (/auth\.fl\.teams\.microsoft\.com/i.test(entry.target || '')) {
      tokens.push(entry.homeAccountId || null);
    }
  }
  // An account made with a Skype name or a phone number has no email address. It goes by that
  // name then, or by its id when the cache names nothing.
  for (const [home, name] of plainNames) {
    if (!accounts.some((entry) => entry.home === home)) accounts.push({name: name || home, home});
  }
  // Bind the name and the ready token to the same account. A token seen before the
  // active-account record must not mark another identity ready.
  if (activeHome) {
    const active = accounts.find((entry) => entry.home === activeHome);
    if (!active) return {ready: false, account: null};
    return {ready: tokens.some((home) => home === activeHome), account: active.name};
  }
  const homes = [];
  for (const account of accounts) {
    if (account.home && !homes.includes(account.home)) homes.push(account.home);
  }
  for (const home of tokens) {
    if (home && !homes.includes(home)) homes.push(home);
  }
  if (homes.length > 1) return {ready: false, account: null};
  const home = homes.length === 1 ? homes[0] : null;
  const named = home
    ? accounts.find((entry) => entry.home === home)
    : (accounts.length === 1 ? accounts[0] : null);
  if (accounts.length > 1 && !named) return {ready: false, account: null};
  // A token without a home account id does not prove the named account is ready.
  const ready = tokens.some((tokenHome) => (home ? tokenHome === home : !tokenHome));
  return {ready, account: named ? named.name : null};
})()"#;

/// What the Teams Free page reports about its session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PersonalSignIn {
    pub ready: bool,
    pub account: Option<String>,
}

/// The account name only when the page is ready for that same account. A name without a
/// matching fresh token stays unnamed so the handoff keeps waiting instead of switching early.
pub fn ready_personal_account(sign_in: &PersonalSignIn) -> Option<String> {
    if !sign_in.ready {
        return None;
    }
    sign_in
        .account
        .as_deref()
        .map(str::trim)
        .filter(|account| !account.is_empty())
        .map(str::to_owned)
}

/// How the destination Teams Free profile compares with the account saved at the handoff.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersonalAccountCheck {
    Match,
    Mismatch,
    Unverified,
}

/// Whether an account name in the handoff names the same Microsoft account. Names compare
/// case-insensitively, as Microsoft does.
pub fn personal_accounts_match(expected: &str, actual: &str) -> bool {
    expected.trim().eq_ignore_ascii_case(actual.trim())
}

/// Compares the account the handoff expects with what the personal page reports. With no
/// expected name the path is explicit (for example `--personal`) and no check is required;
/// otherwise a missing name or a not-ready page stays unverified instead of being accepted.
pub fn check_personal_account(
    expected: Option<&str>,
    sign_in: &PersonalSignIn,
) -> PersonalAccountCheck {
    let Some(expected) = expected
        .map(str::trim)
        .filter(|expected| !expected.is_empty())
    else {
        return PersonalAccountCheck::Match;
    };
    if !sign_in.ready {
        return PersonalAccountCheck::Unverified;
    }
    match sign_in
        .account
        .as_deref()
        .map(str::trim)
        .filter(|account| !account.is_empty())
    {
        Some(actual) if personal_accounts_match(expected, actual) => PersonalAccountCheck::Match,
        Some(_) => PersonalAccountCheck::Mismatch,
        None => PersonalAccountCheck::Unverified,
    }
}

pub fn parse_personal_sign_in(value: &Value) -> PersonalSignIn {
    if let Some(ready) = value.as_bool() {
        return PersonalSignIn {
            ready,
            account: None,
        };
    }
    PersonalSignIn {
        ready: value.get("ready").and_then(Value::as_bool).unwrap_or(false),
        account: value
            .get("account")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|account| !account.is_empty())
            .map(str::to_owned),
    }
}

/// Where Microsoft holds up a personal account until its owner accepts updated terms of use. Other
/// pages of that host, e.g. a password reset, are ones the user opened in the sign-in window.
const TERMS_PAGES: &str = "https://account.live.com/tou/";

/// Detail of the [`LoginRequired`](crate::Error::LoginRequired) error for
/// [`Transport::os_sso_took_personal_account`](crate::Transport::os_sso_took_personal_account).
pub const OS_SSO_TOOK_PERSONAL_ACCOUNT: &str =
    "OS single sign-on took a personal Microsoft account";

/// True when `url` asks a personal Microsoft account to accept updated terms of use.
pub fn is_personal_terms_page(url: &str) -> bool {
    url.starts_with(TERMS_PAGES)
}

/// True when a token or refresh failure means the IC3 / work Teams path rejected a consumer account.
///
/// Matches the `AADSTS9002332` refusal from the IC3 Gateway (`/consumers` is not served). That is a
/// permanent account-kind mismatch for the current work-account client, not a missing sign-in.
/// A personal account that OS single sign-on took and that never got as far as a token counts too.
pub fn is_consumer_token_refused(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    lower.contains("aadsts9002332")
        || lower.contains("do not use the /consumers endpoint")
        || (lower.contains("azure active directory users only") && lower.contains("consumers"))
        || detail.contains(OS_SSO_TOOK_PERSONAL_ACCOUNT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_the_ic3_consumer_refusal() {
        let detail = "token refresh failed in teams: invalid_request: AADSTS9002332: \
            Application '39aaf054-81a5-48c7-a4f8-0293012095b9'(IC3 Gateway) is configured for use by \
            Azure Active Directory users only. Please do not use the /consumers endpoint to serve this request.";
        assert!(is_consumer_token_refused(detail));
    }

    #[test]
    fn ignores_ordinary_login_and_grant_failures() {
        assert!(!is_consumer_token_refused("sign in in the browser window"));
        assert!(!is_consumer_token_refused(
            "the Teams web app is not granted https://ic3.teams.office.com/Teams.AccessAsUser.All"
        ));
        assert!(!is_consumer_token_refused(
            "invalid_grant: AADSTS70043: The refresh token has expired"
        ));
    }

    #[test]
    fn detects_the_terms_page_of_a_personal_account() {
        assert!(is_personal_terms_page(
            "https://account.live.com/tou/accrue?mkt=EN-US"
        ));
        for other_url in [
            "http://account.live.com/tou/accrue",
            "https://account.live.com/ResetPassword.aspx",
            "https://account.live.com.evil.example/tou/accrue",
            "https://login.live.com/oauth20_authorize.srf",
            "https://login.microsoftonline.com/common/oauth2/v2.0/authorize",
            "https://teams.cloud.microsoft/",
        ] {
            assert!(!is_personal_terms_page(other_url), "{other_url}");
        }
    }

    #[test]
    fn detects_consumers_wording_without_the_aadsts_code() {
        assert!(is_consumer_token_refused(
            "Application 'ic3' is configured for use by Azure Active Directory users only. \
             Please do not use the /consumers endpoint to serve this request."
        ));
    }

    #[test]
    fn a_personal_sign_in_report_distinguishes_missing_and_different_accounts() {
        let sign_in = |ready, account: Option<&str>| PersonalSignIn {
            ready,
            account: account.map(str::to_owned),
        };
        assert_eq!(
            parse_personal_sign_in(
                &serde_json::json!({"ready": true, "account": " Ada@Example.Test "})
            ),
            sign_in(true, Some("Ada@Example.Test"))
        );
        assert_eq!(
            parse_personal_sign_in(&Value::Bool(true)),
            sign_in(true, None)
        );
        assert_eq!(
            parse_personal_sign_in(&serde_json::json!({"ready": true, "account": " "})),
            sign_in(true, None)
        );
        assert_eq!(
            check_personal_account(None, &sign_in(true, Some("b@example.test"))),
            PersonalAccountCheck::Match
        );
        assert_eq!(
            check_personal_account(
                Some("A@example.test"),
                &sign_in(true, Some("a@example.test"))
            ),
            PersonalAccountCheck::Match
        );
        assert_eq!(
            check_personal_account(
                Some("a@example.test"),
                &sign_in(true, Some("b@example.test"))
            ),
            PersonalAccountCheck::Mismatch
        );
        assert_eq!(
            check_personal_account(Some("a@example.test"), &sign_in(true, None)),
            PersonalAccountCheck::Unverified
        );
        assert_eq!(
            check_personal_account(
                Some("a@example.test"),
                &sign_in(false, Some("a@example.test"))
            ),
            PersonalAccountCheck::Unverified
        );
    }

    #[test]
    fn the_personal_sign_in_expression_reports_ready_and_account() {
        assert!(PERSONAL_SIGN_IN_EXPRESSION.contains("auth\\.fl\\.teams\\.microsoft\\.com"));
        assert!(PERSONAL_SIGN_IN_EXPRESSION.contains("AccessToken"));
        assert!(PERSONAL_SIGN_IN_EXPRESSION.contains("expiresOn"));
        assert!(PERSONAL_SIGN_IN_EXPRESSION.contains("username"));
        assert!(PERSONAL_SIGN_IN_EXPRESSION.contains("active-account-filters"));
        assert!(PERSONAL_SIGN_IN_EXPRESSION.contains("homeAccountId"));
    }

    /// Teams Free seals its token cache too (#1897).
    #[test]
    fn a_sealed_token_cache_is_a_sign_in() {
        let script = format!(
            r#"{page}
            const entries = [
              ['token', {{credentialType: 'AccessToken', tokenType: 'Bearer', secret: 't', homeAccountId: 'home-a',
                expiresOn: String(Date.now() / 1000 + 3600), target: 'https://auth.fl.teams.microsoft.com/.default'}}],
              ['account', {{username: 'ada@example.test', homeAccountId: 'home-a'}}],
            ];
            sealedPage(entries).then(() => {expression})
              .then((value) => process.stdout.write(JSON.stringify(value)));"#,
            page = include_str!("../tests/sealed_page.js"),
            expression = *PERSONAL_SIGN_IN_EXPRESSION,
        );
        let output = std::process::Command::new("node")
            .args(["-e", &script])
            .output()
            .expect("node runs the Teams Free page probe");
        let report = String::from_utf8_lossy(&output.stdout);
        let report = serde_json::from_str(&report).unwrap_or(Value::Null);
        assert_eq!(
            ready_personal_account(&parse_personal_sign_in(&report)).as_deref(),
            Some("ada@example.test"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn the_page_report_binds_ready_to_the_active_account() {
        let report = |entries: &str| {
            let script = format!(
                "const store = new Map({entries});
                 global.localStorage = {{
                   get length() {{ return store.size; }},
                   key(i) {{ return [...store.keys()][i]; }},
                   getItem(k) {{ return store.get(k) ?? null; }}
                 }};
                 Promise.resolve({expression}).then((value) => {{
                   process.stdout.write(JSON.stringify(value));
                 }});",
                expression = *PERSONAL_SIGN_IN_EXPRESSION,
            );
            let output = std::process::Command::new("node")
                .args(["-e", &script])
                .output()
                .expect("node runs the Teams Free page probe");
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
            parse_personal_sign_in(&serde_json::from_slice(&output.stdout).unwrap())
        };
        let fresh = (std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs()
            + 3600)
            .to_string();
        let token = |home: &str| {
            format!(
                r#"{{"credentialType":"AccessToken","tokenType":"Bearer","secret":"t","expiresOn":"{fresh}","target":"https://auth.fl.teams.microsoft.com","homeAccountId":"{home}"}}"#
            )
        };
        let account =
            |name: &str, home: &str| format!(r#"{{"username":"{name}","homeAccountId":"{home}"}}"#);

        // An account made with a Skype name has no email address, and one may have no name at all.
        for (entry, expected) in [
            (account("live:ada.example", "home-a"), "live:ada.example"),
            (account("", "home-a"), "home-a"),
        ] {
            for active in [
                r#",["msal.active-account-filters", "{\"homeAccountId\":\"home-a\"}"]"#,
                "",
            ] {
                let skype = report(&format!(
                    r#"[["token-a", {}], ["account-a", {}]{active}]"#,
                    serde_json::to_string(&token("home-a")).unwrap(),
                    serde_json::to_string(&entry).unwrap(),
                ));
                assert_eq!(ready_personal_account(&skype).as_deref(), Some(expected));
            }
        }
        let email_wins = report(&format!(
            r#"[["token-a", {}], ["account-a", {}], ["claims-a", {}]]"#,
            serde_json::to_string(&token("home-a")).unwrap(),
            serde_json::to_string(&account("live:ada.example", "home-a")).unwrap(),
            serde_json::to_string(&account("ada@example.test", "home-a")).unwrap(),
        ));
        assert_eq!(
            ready_personal_account(&email_wins).as_deref(),
            Some("ada@example.test")
        );

        // Token A is stored before the active-account record for B, and B has no fresh token.
        let mixed = report(&format!(
            r#"[
              ["token-a", {}],
              ["account-a", {}],
              ["account-b", {}],
              ["msal.active-account-filters", "{{\"homeAccountId\":\"home-b\"}}"]
            ]"#,
            serde_json::to_string(&token("home-a")).unwrap(),
            serde_json::to_string(&account("ada@example.test", "home-a")).unwrap(),
            serde_json::to_string(&account("bea@example.test", "home-b")).unwrap(),
        ));
        assert_eq!(
            mixed,
            PersonalSignIn {
                ready: false,
                account: Some("bea@example.test".into())
            }
        );
        assert_eq!(
            check_personal_account(Some("bea@example.test"), &mixed),
            PersonalAccountCheck::Unverified
        );
        assert_eq!(ready_personal_account(&mixed), None);

        let matched = report(&format!(
            r#"[
              ["token-b", {}],
              ["account-b", {}],
              ["msal.active-account-filters", "{{\"homeAccountId\":\"home-b\"}}"]
            ]"#,
            serde_json::to_string(&token("home-b")).unwrap(),
            serde_json::to_string(&account("bea@example.test", "home-b")).unwrap(),
        ));
        assert_eq!(
            check_personal_account(Some("bea@example.test"), &matched),
            PersonalAccountCheck::Match
        );
        assert_eq!(
            ready_personal_account(&matched).as_deref(),
            Some("bea@example.test")
        );

        let ambiguous = report(&format!(
            r#"[
              ["token-a", {}],
              ["account-a", {}],
              ["token-b", {}],
              ["account-b", {}]
            ]"#,
            serde_json::to_string(&token("home-a")).unwrap(),
            serde_json::to_string(&account("ada@example.test", "home-a")).unwrap(),
            serde_json::to_string(&token("home-b")).unwrap(),
            serde_json::to_string(&account("bea@example.test", "home-b")).unwrap(),
        ));
        assert_eq!(
            ambiguous,
            PersonalSignIn {
                ready: false,
                account: None
            }
        );

        // No active-account record, one named account, and a fresh token with no home id.
        let unkeyed = report(&format!(
            r#"[
              ["token", {}],
              ["account-a", {}]
            ]"#,
            serde_json::to_string(&serde_json::json!({
                "credentialType": "AccessToken",
                "tokenType": "Bearer",
                "secret": "t",
                "expiresOn": fresh,
                "target": "https://auth.fl.teams.microsoft.com"
            }))
            .unwrap(),
            serde_json::to_string(&account("ada@example.test", "home-a")).unwrap(),
        ));
        assert_eq!(
            unkeyed,
            PersonalSignIn {
                ready: false,
                account: Some("ada@example.test".into())
            }
        );
        assert_eq!(
            check_personal_account(Some("ada@example.test"), &unkeyed),
            PersonalAccountCheck::Unverified
        );
    }

    #[test]
    fn parses_consumer_home_and_guest_realms() {
        let parsed = parse_tenant_hints(&serde_json::json!({
            "homeTenant": "9188040D-6C67-4C5B-B112-36A304B66DAD",
            "guestTenants": [
                "AAAA-0001",
                "9188040d-6c67-4c5b-b112-36a304b66dad",
                "bbbb-0002",
                ""
            ]
        }));
        assert!(parsed.is_consumer_home());
        assert_eq!(
            parsed.guest_tenants,
            vec!["aaaa-0001".to_owned(), "bbbb-0002".to_owned()]
        );
    }

    #[test]
    fn work_home_is_not_consumer_home() {
        let parsed = parse_tenant_hints(&serde_json::json!({
            "homeTenant": "aaaa-0001",
            "guestTenants": ["aaaa-0001", "bbbb-0002"]
        }));
        assert!(!parsed.is_consumer_home());
        assert_eq!(parsed.guest_tenants, vec!["bbbb-0002".to_owned()]);
    }
}
