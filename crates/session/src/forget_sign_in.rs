//! Removes a dead Teams login from the page, so Teams goes to the Microsoft sign-in by itself.

/// Page script. Only when Teams web itself says its user has to sign in again, it removes the
/// dead login (the msal entries and all `tmp.auth.v1.` state) and leaves the page, so Teams can
/// not write it back. Else Teams stays on its cached chats, also after the Microsoft login.
/// Returns whether it removed something. A healthy login is never touched.
const SCRIPT: &str = include_str!("../assets/forget_sign_in.js");

/// Where the page goes after the old login is gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AfterForget {
    /// An empty page, for a browser that restarts anyway.
    Blank,
    /// Teams again on the same host, which then opens the Microsoft sign-in.
    Teams,
}

pub fn forget_sign_in_script(after: AfterForget) -> String {
    let next = match after {
        AfterForget::Blank => "'about:blank'",
        AfterForget::Teams => "location.origin + '/'",
    };
    SCRIPT
        .replace("__ASKS_FOR_SIGN_IN__", crate::ASKS_FOR_SIGN_IN_SCRIPT)
        .replace("__NEXT__", next)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_leaves_the_page_and_spares_a_healthy_login() {
        let blank = forget_sign_in_script(AfterForget::Blank);
        let teams = forget_sign_in_script(AfterForget::Teams);
        assert!(blank.contains("location.replace('about:blank')"));
        assert!(teams.contains("location.replace(location.origin + '/')"));
        for script in [blank, teams] {
            assert!(!script.contains("__NEXT__"));
            let asks = script.find("if (!asks) return false").unwrap();
            assert!(asks < script.find("removeItem").unwrap());
            assert!(!script.contains("__ASKS_FOR_SIGN_IN__"));
            assert!(script.contains(crate::ASKS_FOR_SIGN_IN_SCRIPT));
        }
    }
}
