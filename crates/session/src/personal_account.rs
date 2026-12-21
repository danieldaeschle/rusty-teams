//! Detects when Microsoft refuses work-only Teams resources for a personal (MSA) account.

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
}
