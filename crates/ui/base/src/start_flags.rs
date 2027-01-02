//! Start flags that act once at start. A restart (update, sign-out, sign-in browser change)
//! keeps the other flags of the process but must not repeat these.
use std::ffi::OsString;

use crate::link_handler::HANDLED_LINK_FLAG;
use crate::orgs::{OPEN_CONVERSATION_FLAG, OPEN_LINK_FLAG, REFUSED_ORG_FLAG};

pub const JOIN_FLAG: &str = "--join";
pub const HANG_UP_FLAG: &str = "--hang-up";
pub const ADMIT_ALL_FLAG: &str = "--admit-all";
pub const UNMUTE_FLAG: &str = "--unmute";
pub const CALL_FLAG: &str = "--call";
pub const TENANT_FLAG: &str = "--tenant";

const ONE_SHOT_WITH_VALUE: [&str; 10] = [
    "--query",
    "--type",
    "--open",
    "--open-channel",
    OPEN_CONVERSATION_FLAG,
    OPEN_LINK_FLAG,
    HANDLED_LINK_FLAG,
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

/// Flags the startup parser consumes together with the next argument as their value. Kept
/// out of the context-switch filter so an option-looking value (`--personal`, `--endpoint`)
/// stays a value instead of being mistaken for a flag.
const RETAINED_WITH_VALUE: [&str; 2] = [store::account::ACCOUNT_FLAG, "--demo-sync"];

/// A meeting link another app started this one with. A restart passes on a link that is still
/// waiting with [`OPEN_LINK_FLAG`].
fn is_opened_link(argument: &OsString) -> bool {
    argument.to_str().is_some_and(|argument| {
        ["msteams:", "web+msteams:", "https://teams."]
            .iter()
            .any(|start| argument.starts_with(start))
    })
}

/// `current` without its one-shot flags.
pub fn restart_arguments(current: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    let mut arguments = Vec::new();
    let mut current = current.into_iter();
    while let Some(argument) = current.next() {
        if ONE_SHOT_WITH_VALUE.iter().any(|flag| argument == *flag) {
            current.next();
            continue;
        }
        if ONE_SHOT.iter().any(|flag| argument == *flag) || is_opened_link(&argument) {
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

/// Arguments for a relaunch that reads its Teams context from the persisted account context.
///
/// `--personal` is dropped because it would override that context. One-shot flags and their
/// values are dropped here. `--endpoint` (or `--chrome-approval`) is kept only when the switch continues an automatic
/// account handoff on the browser the user pointed the app at; an explicit "switch account"
/// drops it so the cold-start email prompt is not bypassed. `--database` is dropped only when
/// `drop_database` is set: Work and Personal keep separate caches, but a same-context retry
/// such as turning OS single sign-on off must keep the file the user named.
pub fn context_switch_arguments(
    current: impl IntoIterator<Item = OsString>,
    keep_endpoint: bool,
    drop_database: bool,
) -> Vec<OsString> {
    let mut arguments = Vec::new();
    let mut current = current.into_iter();
    while let Some(argument) = current.next() {
        if ONE_SHOT_WITH_VALUE.iter().any(|flag| argument == *flag) {
            current.next();
            continue;
        }
        if ONE_SHOT.iter().any(|flag| argument == *flag) || is_opened_link(&argument) {
            continue;
        }
        if argument == "--personal" {
            continue;
        }
        // The tenant belongs to the account that the next start may replace.
        if argument == TENANT_FLAG {
            let value = current.next();
            if !drop_database {
                arguments.push(argument);
                arguments.extend(value);
            }
            continue;
        }
        // Work and Personal keep separate caches. A custom Work database must not follow the
        // automatic Personal successor, or Teams Free would write into the Work file.
        if argument == "--database" {
            let value = current.next();
            if !drop_database {
                arguments.push(argument);
                if let Some(value) = value {
                    arguments.push(value);
                }
            }
            continue;
        }
        if argument == "--chrome-approval" {
            if keep_endpoint {
                arguments.push(argument);
            }
            continue;
        }
        if argument == "--endpoint" || argument == "--chrome-user-data" {
            let value = current.next();
            if keep_endpoint {
                arguments.push(argument);
                if let Some(value) = value {
                    arguments.push(value);
                }
            }
            continue;
        }
        if RETAINED_WITH_VALUE.iter().any(|flag| argument == *flag) {
            arguments.push(argument);
            if let Some(value) = current.next() {
                arguments.push(value);
            }
            continue;
        }
        arguments.push(argument);
    }
    arguments
}

/// [`context_switch_arguments`] for this process.
pub fn current_context_switch_arguments(keep_endpoint: bool, drop_database: bool) -> Vec<OsString> {
    context_switch_arguments(std::env::args_os().skip(1), keep_endpoint, drop_database)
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
    fn a_restart_does_not_open_the_link_of_the_start_again() {
        let started = [
            "--endpoint",
            "http://127.0.0.1:9222",
            "msteams:/meet/123?p=abc",
            "--read-only",
        ];
        let kept = arguments(&["--endpoint", "http://127.0.0.1:9222", "--read-only"]);
        assert_eq!(restart_arguments(arguments(&started)), kept);
        assert_eq!(
            context_switch_arguments(arguments(&started), true, false),
            kept
        );
    }

    #[test]
    fn a_context_switch_keeps_process_flags_and_drops_the_context_override() {
        let current = arguments(&[
            "--account",
            "work",
            "--personal",
            "--read-only",
            "--database",
            "/tmp/cache.sqlite3",
            "--endpoint",
            "http://127.0.0.1:9222",
            "--query",
            "standup",
        ]);
        assert_eq!(
            context_switch_arguments(current.clone(), true, true),
            arguments(&[
                "--account",
                "work",
                "--read-only",
                "--endpoint",
                "http://127.0.0.1:9222",
            ])
        );
        assert_eq!(
            context_switch_arguments(current, false, true),
            arguments(&["--account", "work", "--read-only",])
        );
    }

    #[test]
    fn only_a_restart_of_the_same_account_keeps_the_tenant() {
        let current = arguments(&["--tenant", "aaaa-01", "--read-only"]);
        assert_eq!(
            context_switch_arguments(current.clone(), true, false),
            current
        );
        assert_eq!(
            context_switch_arguments(current, false, true),
            arguments(&["--read-only"])
        );
    }

    #[test]
    fn a_same_context_retry_keeps_the_custom_database() {
        let current = arguments(&[
            "--account",
            "work",
            "--database",
            "/tmp/cache.sqlite3",
            "--endpoint",
            "http://127.0.0.1:9222",
        ]);
        assert_eq!(
            context_switch_arguments(current, true, false),
            arguments(&[
                "--account",
                "work",
                "--database",
                "/tmp/cache.sqlite3",
                "--endpoint",
                "http://127.0.0.1:9222",
            ])
        );
        // Keeping --database still binds an option-looking path as its value.
        assert_eq!(
            context_switch_arguments(
                arguments(&["--database", "--personal", "--read-only"]),
                true,
                false
            ),
            arguments(&["--database", "--personal", "--read-only"])
        );
    }

    #[test]
    fn a_context_switch_does_not_filter_values_that_look_like_flags() {
        let current = arguments(&[
            "--type",
            "--personal",
            "--read-only",
            "--database",
            "--endpoint",
            "--demo-sync",
            "--personal",
        ]);
        assert_eq!(
            context_switch_arguments(current, true, true),
            arguments(&["--read-only", "--demo-sync", "--personal",])
        );
        // Dropping --database at the switch still consumes its value, even when that value
        // looks like --endpoint.
        assert_eq!(
            context_switch_arguments(
                arguments(&[
                    "--database",
                    "--endpoint",
                    "--endpoint",
                    "http://127.0.0.1:9222"
                ]),
                false,
                true
            ),
            arguments(&[])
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
