pub(super) fn user_agent(os: &str) -> String {
    format!("teams-{os}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_http_identity_matches_the_target() {
        for (os, expected) in [
            ("linux", "teams-linux"),
            ("macos", "teams-macos"),
            ("windows", "teams-windows"),
        ] {
            assert_eq!(user_agent(os), expected);
        }
    }
}
