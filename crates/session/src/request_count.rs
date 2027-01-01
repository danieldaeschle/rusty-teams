//! Requests sent through [`crate::Session`], counted by endpoint family for a periodic
//! diagnostics line. A family names a service and a kind of route, never an ID, a tenant or a
//! query value.

use std::sync::atomic::{AtomicU64, Ordering};

/// Checked in order: the first marker found in the URL names the family.
const FAMILIES: [(&str, &str); 17] = [
    ("/conversationFolders", "csa folders"),
    ("/pinnedChannels", "csa pinned channels"),
    ("/api/csa/", "csa other"),
    ("48%3Anotifications", "chatsvc activity feed"),
    ("/users/ME/properties", "chatsvc user properties"),
    ("/messages", "messages"),
    ("/users/ME/conversations?", "chatsvc chat list"),
    ("/users/ME/drafts", "chatsvc drafts"),
    ("/consumptionhorizons", "chatsvc read receipts"),
    ("/v1/threads/", "chatsvc threads"),
    ("/properties?name=consumptionhorizon", "chatsvc read marks"),
    ("/properties?name=rclch", "chatsvc read marks"),
    ("/rcmetadata", "chatsvc post metadata"),
    ("/properties?name=", "chatsvc conversation settings"),
    ("/v1/users/ME/conversations/", "chatsvc conversations"),
    ("/api/chatsvc/", "chatsvc other"),
    ("graph.microsoft.com", "graph other"),
];
const OTHER: &str = "other";

static COUNTS: [AtomicU64; FAMILIES.len() + 1] = [const { AtomicU64::new(0) }; FAMILIES.len() + 1];

fn family_index(url: &str) -> usize {
    FAMILIES
        .iter()
        .position(|(marker, _)| url.contains(marker))
        .unwrap_or(FAMILIES.len())
}

fn family_name(index: usize) -> &'static str {
    FAMILIES.get(index).map_or(OTHER, |(_, name)| name)
}

pub(crate) fn note(url: &str) {
    COUNTS[family_index(url)].fetch_add(1, Ordering::Relaxed);
}

/// Requests sent since the last call, by family, most first; families without any are left out.
/// Counts every attempt, retries included, for the whole process.
pub fn take_request_counts() -> Vec<(&'static str, u64)> {
    let mut counts: Vec<(&'static str, u64)> = COUNTS
        .iter()
        .enumerate()
        .map(|(index, count)| (family_name(index), count.swap(0, Ordering::Relaxed)))
        .filter(|(_, count)| *count > 0)
        .collect();
    counts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    counts
}

#[cfg(test)]
mod tests {
    use super::*;

    const CSA: &str = "https://teams.cloud.microsoft/api/csa/emea/api/v1/teams/users/me";
    const CHATSVC: &str = "https://teams.cloud.microsoft/api/chatsvc/emea/v1/users/ME";

    fn family(url: &str) -> &'static str {
        family_name(family_index(url))
    }

    #[test]
    fn sync_routes_get_their_own_family() {
        assert_eq!(
            family(&format!(
                "{CSA}/conversationFolders?supportsAdditionalSystemGeneratedFolders=true"
            )),
            "csa folders"
        );
        assert_eq!(
            family(&format!("{CSA}/pinnedChannels")),
            "csa pinned channels"
        );
        assert_eq!(
            family(&format!("{CSA}/chats/19%3Aa%40thread.v2")),
            "csa other"
        );
        assert_eq!(
            family(&format!(
                "{CHATSVC}/conversations?view=msnp24Equivalent&pageSize=50"
            )),
            "chatsvc chat list"
        );
        assert_eq!(
            family(&format!(
                "{CHATSVC}/conversations/19%3Aa%40thread.v2/messages?pageSize=20"
            )),
            "messages"
        );
        assert_eq!(
            family(&format!(
                "{CHATSVC}/conversations/48%3Anotifications/messages"
            )),
            "chatsvc activity feed"
        );
        assert_eq!(
            family(&format!("{CHATSVC}/properties?name=appConsumptionHorizon")),
            "chatsvc user properties"
        );
        assert_eq!(
            family(&format!(
                "{CHATSVC}/conversations/19%3Aa%40thread.v2/properties?name=favorite"
            )),
            "chatsvc conversation settings"
        );
        assert_eq!(
            family(&format!(
                "{CHATSVC}/conversations/19%3Aa%40thread.tacv2/properties?name=rclch"
            )),
            "chatsvc read marks"
        );
        assert_eq!(
            family(&format!(
                "{CHATSVC}/conversations/19%3Aa%40thread.tacv2/rcmetadata/1791368000000"
            )),
            "chatsvc post metadata"
        );
        assert_eq!(
            family(&format!(
                "{CHATSVC}/conversations/19%3Aa%40thread.v2?view=msnp24Equivalent"
            )),
            "chatsvc conversations"
        );
        assert_eq!(
            family(
                "https://teams.cloud.microsoft/api/chatsvc/emea/v1/threads/19%3Aa/consumptionhorizons"
            ),
            "chatsvc read receipts"
        );
        assert_eq!(
            family(&format!("{CHATSVC}/drafts?pageSize=200")),
            "chatsvc drafts"
        );
        assert_eq!(family("https://graph.microsoft.com/v1.0/me"), "graph other");
        assert_eq!(
            family("https://presence.teams.microsoft.com/v1/me"),
            "other"
        );
    }
}
