//! Start flags that act once at start. A restart (update, org switch, sign-in browser change)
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

/// `current` without its one-shot flags, plus `added` for the next start.
pub fn restart_arguments<'a>(
    current: impl IntoIterator<Item = OsString>,
    added: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Vec<OsString> {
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
    for (flag, value) in added {
        arguments.push(flag.into());
        arguments.push(value.into());
    }
    arguments
}

/// This process's own arguments for the process that replaces it.
pub fn current_restart_arguments<'a>(
    added: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Vec<OsString> {
    restart_arguments(std::env::args_os().skip(1), added)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(values: &[&str]) -> Vec<OsString> {
        values.iter().map(OsString::from).collect()
    }

    #[test]
    fn a_restart_keeps_the_flags_and_replaces_the_open_target() {
        let current = arguments(&["--endpoint", "x", OPEN_CONVERSATION_FLAG, "19:old"]);
        assert_eq!(
            restart_arguments(current, Some((OPEN_CONVERSATION_FLAG, "19:new"))),
            arguments(&["--endpoint", "x", OPEN_CONVERSATION_FLAG, "19:new"])
        );
    }

    #[test]
    fn a_restart_carries_the_open_target_and_a_pending_link() {
        let current = arguments(&[
            "--endpoint",
            "x",
            OPEN_LINK_FLAG,
            "msteams:/l/message/19:old/1",
        ]);
        let added = [
            (OPEN_CONVERSATION_FLAG, "19:new"),
            (OPEN_LINK_FLAG, "msteams:/l/message/19:new/2"),
        ];
        assert_eq!(
            restart_arguments(current, added),
            arguments(&[
                "--endpoint",
                "x",
                OPEN_CONVERSATION_FLAG,
                "19:new",
                OPEN_LINK_FLAG,
                "msteams:/l/message/19:new/2",
            ])
        );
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
            restart_arguments(current, None),
            arguments(&["--demo", "--database", "cache.sqlite3", "--autostart"])
        );
    }
}
