//! Experimental Android entrypoint for Rusty Teams Mobile (Part of #791).
//!
//! Planned vertical slice:
//! 1. Sign-in
//! 2. Chat list
//! 3. Read & reply
//!
//! Kept strictly opt-in under `mobile/android/` while evaluating
//! `gpui-mobile` (`gpui-pre-mobile`) alongside the shared Rust logic crates.

/// Returns the current experimental milestone identifier.
pub fn experimental_milestone() -> &'static str {
    "android-scaffold-v0"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn milestone_is_non_empty() {
        assert_eq!(experimental_milestone(), "android-scaffold-v0");
    }
}
