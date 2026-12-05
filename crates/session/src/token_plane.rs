//! Token audiences and transport rules per Teams context (ADR 0027).

use crate::scope::{IC3, PRESENCE, SPACES, Scope};

/// Consumer (MSA) authority. `login.live.com` may appear in redirects; do not use it as authority.
pub const CONSUMERS_AUTHORITY: &str = "https://login.microsoftonline.com/consumers";
/// Well-known Microsoft consumer tenant.
pub const CONSUMER_TENANT_ID: &str = "9188040d-6c67-4c5b-b112-36a304b66dad";

/// Where API calls run for a context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenTransport {
    /// Work default: Rust may hold short-lived bearers ([`crate::native::NativeHttp`]).
    NativeHttp,
    /// Personal: requests stay inside the `teams.live.com` page; no consumer tokens in Rust.
    PageFetch,
}

/// Transport rule and work resource scopes for a context.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TokenPlane {
    pub transport: TokenTransport,
}

impl TokenPlane {
    pub fn work() -> Self {
        Self {
            transport: TokenTransport::NativeHttp,
        }
    }

    pub fn personal() -> Self {
        Self {
            transport: TokenTransport::PageFetch,
        }
    }

    pub fn allows_native_http(self) -> bool {
        matches!(self.transport, TokenTransport::NativeHttp)
    }

    /// Work IC3 chat scope. Personal messaging uses SkypeToken / msgapi after research — not this.
    pub fn work_chat_scope() -> Scope {
        Scope::new(IC3, "Teams.AccessAsUser.All")
    }

    pub fn work_spaces_scope() -> Scope {
        Scope::new(SPACES, "authorization.readwrite")
    }

    pub fn work_presence_scope() -> Scope {
        Scope::new(PRESENCE, ".default")
    }

    pub fn graph_user_scope() -> Scope {
        Scope::graph("User.ReadBasic.All")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn personal_never_uses_native_http() {
        assert!(!TokenPlane::personal().allows_native_http());
        assert!(TokenPlane::work().allows_native_http());
        assert!(CONSUMERS_AUTHORITY.ends_with("/consumers"));
        assert_eq!(CONSUMER_TENANT_ID.len(), 36);
    }

    #[test]
    fn work_chat_still_targets_ic3() {
        assert!(
            TokenPlane::work_chat_scope()
                .to_string()
                .starts_with("https://ic3.teams.office.com/")
        );
    }
}
