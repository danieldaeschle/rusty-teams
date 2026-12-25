use chatsvc::{PinnedApp, rail_keys_from_pinned};

use crate::engine::SyncEngine;
use crate::error::Result;
use crate::remote::Remote;

pub const META_RAIL_ORDER: &str = "appearance.rail_order";

const TEAMS_KEYS: [&str; 5] = ["activity", "chat", "teams", "calendar", "calls"];
const LOCAL_ONLY_KEYS: [&str; 1] = ["agents"];

/// Combines the account's pinned app order with local-only tabs such as `agents`.
/// Missing Teams tabs keep their default relative place; `agents` keeps its local position.
pub fn merge_rail_order(saved_local: Option<&str>, pinned: &[PinnedApp]) -> Option<String> {
    let account_keys = rail_keys_from_pinned(pinned);
    if account_keys.is_empty() {
        return None;
    }

    let mut order: Vec<&'static str> = Vec::with_capacity(TEAMS_KEYS.len() + LOCAL_ONLY_KEYS.len());
    for key in account_keys {
        if !order.contains(&key) {
            order.push(key);
        }
    }
    for (index, key) in TEAMS_KEYS.iter().enumerate() {
        if !order.contains(key) {
            order.insert(index.min(order.len()), *key);
        }
    }

    let local_tokens: Vec<&str> = saved_local
        .unwrap_or_default()
        .split(',')
        .filter(|token| !token.is_empty())
        .collect();
    for key in LOCAL_ONLY_KEYS {
        if let Some(local_index) = local_tokens.iter().position(|token| *token == key) {
            order.insert(local_index.min(order.len()), key);
        } else {
            order.push(key);
        }
    }

    Some(order.join(","))
}

impl<R: Remote> SyncEngine<R> {
    pub async fn refresh_app_bar_order(&self) -> Result<Option<String>> {
        let pinned = self.remote.app_bar_pinned().await?;
        let current = self.store.meta(META_RAIL_ORDER)?;
        let Some(updated) = merge_rail_order(current.as_deref(), &pinned) else {
            return Ok(None);
        };
        if current.as_deref() == Some(updated.as_str()) {
            return Ok(None);
        }
        self.store.set_meta(META_RAIL_ORDER, &updated)?;
        Ok(Some(updated))
    }
}

#[cfg(test)]
mod tests {
    use chatsvc::app_bar::{
        ACTIVITY_APP_ID, CALENDAR_APP_ID, CALLS_APP_ID, CHAT_APP_ID, FILES_APP_ID, TEAMS_APP_ID,
    };

    use super::*;

    fn pinned(ids: &[&str]) -> Vec<PinnedApp> {
        ids.iter()
            .enumerate()
            .map(|(index, id)| PinnedApp {
                app_id: (*id).to_owned(),
                order: index as i64 + 1,
            })
            .collect()
    }

    #[test]
    fn account_order_sets_the_rail_when_no_local_order_exists() {
        let account = pinned(&[
            CALLS_APP_ID,
            ACTIVITY_APP_ID,
            FILES_APP_ID,
            CHAT_APP_ID,
            TEAMS_APP_ID,
            CALENDAR_APP_ID,
        ]);
        assert_eq!(
            merge_rail_order(None, &account).as_deref(),
            Some("calls,activity,chat,teams,calendar,agents")
        );
    }

    #[test]
    fn agents_keeps_its_local_position_when_account_order_updates() {
        let account = pinned(&[
            CALLS_APP_ID,
            ACTIVITY_APP_ID,
            CHAT_APP_ID,
            TEAMS_APP_ID,
            CALENDAR_APP_ID,
        ]);
        assert_eq!(
            merge_rail_order(Some("activity,agents,chat,teams,calendar,calls"), &account)
                .as_deref(),
            Some("calls,agents,activity,chat,teams,calendar")
        );
    }

    #[test]
    fn empty_account_apps_leave_local_order_untouched() {
        assert_eq!(
            merge_rail_order(Some("chat,activity"), &pinned(&[FILES_APP_ID])),
            None
        );
    }
}
