use chatsvc::PinnedApp;
use chatsvc::app_bar::{
    ACTIVITY_APP_ID, CALENDAR_APP_ID, CALLS_APP_ID, CHAT_APP_ID, CHAT_COMBINED_APP_ID, TEAMS_APP_ID,
};

use crate::engine::SyncEngine;
use crate::error::Result;
use crate::remote::Remote;

pub const META_RAIL_ORDER: &str = "appearance.rail_order";
/// The order the account had when it was last read.
const META_ACCOUNT_ORDER: &str = "appearance.rail_order_account";

const TEAMS_KEYS: [&str; 5] = ["activity", "chat", "teams", "calendar", "calls"];
const LOCAL_ONLY_KEYS: [&str; 1] = ["agents"];

fn rail_key_for_app_id(app_id: &str) -> Option<&'static str> {
    if app_id.eq_ignore_ascii_case(ACTIVITY_APP_ID) {
        Some("activity")
    } else if app_id.eq_ignore_ascii_case(CHAT_APP_ID)
        || app_id.eq_ignore_ascii_case(CHAT_COMBINED_APP_ID)
    {
        Some("chat")
    } else if app_id.eq_ignore_ascii_case(TEAMS_APP_ID) {
        Some("teams")
    } else if app_id.eq_ignore_ascii_case(CALENDAR_APP_ID) {
        Some("calendar")
    } else if app_id.eq_ignore_ascii_case(CALLS_APP_ID) {
        Some("calls")
    } else {
        None
    }
}

fn rail_keys_from_pinned(pinned: &[PinnedApp]) -> Vec<&'static str> {
    let mut keys = Vec::new();
    for app in pinned {
        if let Some(key) = rail_key_for_app_id(&app.app_id)
            && !keys.contains(&key)
        {
            keys.push(key);
        }
    }
    keys
}

/// Combines the account's pinned app order with local-only tabs such as `agents`.
/// Missing Teams tabs keep their default relative place; `agents` keeps its local position.
pub fn merge_rail_order(saved_local: Option<&str>, pinned: &[PinnedApp]) -> Option<String> {
    let account_keys = rail_keys_from_pinned(pinned);
    if account_keys.is_empty() {
        return None;
    }

    let mut order: Vec<&'static str> = Vec::with_capacity(TEAMS_KEYS.len() + LOCAL_ONLY_KEYS.len());
    order.extend(account_keys);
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

/// Reorders the pinned apps to match `desired_visible_keys` while keeping every app that
/// Rusty Teams does not show (or currently hides) in its original place.
pub fn reorder_pinned_apps(pinned: &[PinnedApp], desired_visible_keys: &[&str]) -> Vec<PinnedApp> {
    let is_movable = |app: &PinnedApp| {
        rail_key_for_app_id(&app.app_id).is_some_and(|key| desired_visible_keys.contains(&key))
    };
    let mut by_key: Vec<(&'static str, Vec<PinnedApp>)> = Vec::new();
    for app in pinned {
        if is_movable(app)
            && let Some(key) = rail_key_for_app_id(&app.app_id)
        {
            if let Some((_, list)) = by_key.iter_mut().find(|(known, _)| *known == key) {
                list.push(app.clone());
            } else {
                by_key.push((key, vec![app.clone()]));
            }
        }
    }

    let mut reordered_known: Vec<PinnedApp> = Vec::new();
    for key in desired_visible_keys {
        if let Some(pos) = by_key.iter().position(|(known, _)| known == key) {
            reordered_known.extend(by_key.remove(pos).1);
        }
    }
    for (_, remaining) in by_key {
        reordered_known.extend(remaining);
    }

    let mut next_known = reordered_known.into_iter();
    let mut result = Vec::with_capacity(pinned.len());
    for app in pinned {
        if is_movable(app) {
            if let Some(replacement) = next_known.next() {
                result.push(replacement);
            }
        } else {
            result.push(app.clone());
        }
    }
    result.extend(next_known);
    for (index, app) in result.iter_mut().enumerate() {
        app.order = (index + 1) as f64;
    }
    result
}

fn teams_keys_from_order(rail_order: &str) -> Vec<&'static str> {
    let mut keys = Vec::new();
    for token in rail_order.split(',') {
        if let Some(&key) = TEAMS_KEYS.iter().find(|known| **known == token)
            && !keys.contains(&key)
        {
            keys.push(key);
        }
    }
    keys
}

impl<R: Remote> SyncEngine<R> {
    /// Takes over the order of the account when it changed there.
    pub async fn refresh_app_bar_order(&self) -> Result<Option<String>> {
        let before = self.store.meta(META_RAIL_ORDER)?;
        let pinned = self.remote.app_bar_pinned().await?;
        let account = rail_keys_from_pinned(&pinned).join(",");
        let known = self.store.meta(META_ACCOUNT_ORDER)?;
        if account.is_empty() || known.as_deref() == Some(account.as_str()) {
            return Ok(None);
        }
        // Sorted here while the account was read: that is the newer choice.
        if self.store.meta(META_RAIL_ORDER)? != before {
            return Ok(None);
        }
        let current = self.store.meta(META_RAIL_ORDER)?;
        let sorted_here = known.is_none() && current.is_some();
        let updated = merge_rail_order(current.as_deref(), &pinned)
            .filter(|updated| !sorted_here && current.as_deref() != Some(updated.as_str()));
        if let Some(updated) = &updated {
            self.store.set_meta(META_RAIL_ORDER, updated)?;
        }
        // Last, so an order that was not saved is taken over at the next start.
        self.store.set_meta(META_ACCOUNT_ORDER, &account)?;
        Ok(updated)
    }

    /// Writes the local rail order back to Teams while keeping unshown and hidden pinned apps in place.
    pub async fn save_app_bar_order(
        &self,
        rail_order: &str,
        visible_keys: &[String],
    ) -> Result<bool> {
        let mut desired = teams_keys_from_order(rail_order);
        if !visible_keys.is_empty() {
            desired.retain(|key| visible_keys.iter().any(|visible| visible == key));
        }
        if desired.is_empty() {
            return Ok(false);
        }
        let pinned = self.remote.app_bar_pinned_strict().await?;
        let current_visible: Vec<&'static str> = rail_keys_from_pinned(&pinned)
            .into_iter()
            .filter(|key| desired.contains(key))
            .collect();
        let desired_pinned: Vec<&'static str> = desired
            .iter()
            .copied()
            .filter(|key| current_visible.contains(key))
            .collect();
        if current_visible == desired_pinned {
            return Ok(false);
        }
        let updated = reorder_pinned_apps(&pinned, &desired);
        self.remote.save_app_bar_pinned(&updated).await?;
        let account = rail_keys_from_pinned(&updated).join(",");
        if !account.is_empty() {
            self.store.set_meta(META_ACCOUNT_ORDER, &account)?;
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use chatsvc::app_bar::FILES_APP_ID;

    use super::*;

    fn pinned(ids: &[&str]) -> Vec<PinnedApp> {
        ids.iter()
            .enumerate()
            .map(|(index, id)| PinnedApp {
                app_id: (*id).to_owned(),
                order: (index + 1) as f64,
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
    fn chat_variants_deduplicate_to_first_seen_position() {
        let account = pinned(&[CHAT_COMBINED_APP_ID, ACTIVITY_APP_ID, CHAT_APP_ID]);
        assert_eq!(
            merge_rail_order(None, &account).as_deref(),
            Some("chat,activity,teams,calendar,calls,agents")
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

    #[test]
    fn reorder_pinned_apps_preserves_other_apps_in_their_slots() {
        let current = pinned(&[
            ACTIVITY_APP_ID,
            FILES_APP_ID,
            CHAT_APP_ID,
            TEAMS_APP_ID,
            "custom-app-id",
            CALENDAR_APP_ID,
            CALLS_APP_ID,
        ]);
        let updated = reorder_pinned_apps(
            &current,
            &["calls", "activity", "chat", "teams", "calendar"],
        );
        let ids: Vec<_> = updated.iter().map(|app| app.app_id.as_str()).collect();
        let orders: Vec<_> = updated.iter().map(|app| app.order).collect();
        assert_eq!(
            ids,
            [
                CALLS_APP_ID,
                FILES_APP_ID,
                ACTIVITY_APP_ID,
                CHAT_APP_ID,
                "custom-app-id",
                TEAMS_APP_ID,
                CALENDAR_APP_ID,
            ]
        );
        assert_eq!(orders, [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0]);
    }

    #[test]
    fn reorder_pinned_apps_keeps_hidden_teams_app_in_its_slot() {
        let current = pinned(&[
            ACTIVITY_APP_ID,
            CHAT_APP_ID,
            TEAMS_APP_ID,
            CALENDAR_APP_ID,
            CALLS_APP_ID,
        ]);
        // Combined chat view hides `teams`, so only the visible keys move.
        let updated = reorder_pinned_apps(&current, &["calls", "activity", "chat", "calendar"]);
        let ids: Vec<_> = updated.iter().map(|app| app.app_id.as_str()).collect();
        assert_eq!(
            ids,
            [
                CALLS_APP_ID,
                ACTIVITY_APP_ID,
                TEAMS_APP_ID,
                CHAT_APP_ID,
                CALENDAR_APP_ID,
            ]
        );
    }
}
