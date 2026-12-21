//! Start flags that act once at start. A restart (update, sign-out, sign-in browser change)
//! keeps the other flags of the process but must not repeat these.
use std::ffi::OsString;

use crate::orgs::{OPEN_CONVERSATION_FLAG, OPEN_LINK_FLAG, REFUSED_ORG_FLAG};

pub const JOIN_FLAG: &str = "--join";
pub const HANG_UP_FLAG: &str = "--hang-up";
pub const ADMIT_ALL_FLAG: &str = "--admit-all";
pub const UNMUTE_FLAG: &str = "--unmute";
pub const CALL_FLAG: &str = "--call";

const ONE_SHOT_WITH_VALUE: [&str; 9] = [
    "--query",
    "--type",
    "--open",
    "--open-channel",
    OPEN_CONVERSATION_FLAG,
    OPEN_LINK_FLAG,
    REFUSED_ORG_FLAG,
    JOIN_FLAG,
    CALL_FLAG,
];
const ONE_SHOT: [&str; 5] = [
    "--switcher",
    "--reply-last",
    HANG_UP_FLAG,
    ADMIT_ALL_FLAG,
    UNMUTE_FLAG,
];

/// `current` without its one-shot flags.
pub fn restart_arguments(current: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    let mut arguments = Vec::new();
    let mut current = current.into_iter();
    while let Some(argument) = current.next() {
        if ONE_SHOT_WITH_VALUE.iter().any(|flag| argument == *flag) {
            current.next();
            continue;
        }
        if ONE_SHOT.iter().any(|flag| argument == *flag) {
            continue;
        }
        arguments.push(argument);
    }
    arguments
}

/// This process's own arguments for the process that replaces it.
pub fn current_restart_arguments() -> Vec<OsString> {
    restart_arguments(std::env::args_os().skip(1))
}

/// Restart arguments, plus a message link still waiting for its chat.
pub fn restart_arguments_with_link(open_link: Option<&str>) -> Vec<OsString> {
    let mut arguments = current_restart_arguments();
    if let Some(link) = open_link.filter(|link| !link.is_empty()) {
        arguments.push(OPEN_LINK_FLAG.into());
        arguments.push(link.into());
    }
    arguments
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[test]
    fn a_restart_drops_every_one_shot_flag() {
        let current = arguments(&[
            "--demo",
            REFUSED_ORG_FLAG,
            "bbbb-02",
            OPEN_LINK_FLAG,
            "msteams:/l/message/19:old/1",
            JOIN_FLAG,
            "https://teams.microsoft.com/l/meetup-join/x",
            "--switcher",
            "--query",
            "standup",
            HANG_UP_FLAG,
            "--database",
            "cache.sqlite3",
            "--autostart",
        ]);
        assert_eq!(
            restart_arguments(current),
            arguments(&["--demo", "--database", "cache.sqlite3", "--autostart"])
        );
    }

    #[test]
    fn a_restart_keeps_a_pending_message_link() {
        let mut kept = restart_arguments(arguments(&["--demo", OPEN_LINK_FLAG, "old"]));
        kept.push(OPEN_LINK_FLAG.into());
        kept.push("msteams:/l/message/19:a/1".into());
        assert_eq!(
            kept,
            arguments(&["--demo", OPEN_LINK_FLAG, "msteams:/l/message/19:a/1"])
        );
        assert_eq!(
            restart_arguments_with_link(None),
            current_restart_arguments()
        );
    }
}
