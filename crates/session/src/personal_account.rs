//! Detects when Microsoft refuses work-only Teams resources for a personal (MSA) account.

/// True when a token or refresh failure means the IC3 / work Teams path rejected a consumer account.
///
/// Matches the `AADSTS9002332` refusal from the IC3 Gateway (`/consumers` is not served). That is a
/// permanent account-kind mismatch for the current work-account client, not a missing sign-in.
pub fn is_consumer_token_refused(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    lower.contains("aadsts9002332")
        || lower.contains("do not use the /consumers endpoint")
        || (lower.contains("azure active directory users only") && lower.contains("consumers"))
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
    fn detects_consumers_wording_without_the_aadsts_code() {
        assert!(is_consumer_token_refused(
            "Application 'ic3' is configured for use by Azure Active Directory users only. \
             Please do not use the /consumers endpoint to serve this request."
        ));
    }
}
