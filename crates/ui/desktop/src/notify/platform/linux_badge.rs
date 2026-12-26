//! Unity-compatible docks track a launcher entry for the lifetime of its D-Bus sender.

use std::collections::HashMap;

use futures_util::StreamExt;
use tokio::sync::watch;
use zbus::{Connection, fdo::DBusProxy, zvariant::Value};

use app_base::linux_desktop::DESKTOP_ID;

mod quicklist;
use quicklist::{Menu, Quicklist};

pub struct LauncherBadge {
    counts: watch::Sender<usize>,
    meetings: watch::Sender<Menu>,
}

impl LauncherBadge {
    pub fn start(initial: usize) -> Self {
        let (counts, receiver) = watch::channel(initial);
        let (meetings, menus) = watch::channel(Menu::default());
        let id = std::env::var("FLATPAK_ID").ok().filter(|id| !id.is_empty());
        let uri = launcher_uri(id.as_deref(), store::account::process().name());
        app_base::runtime::handle().spawn(async move {
            if let Err(error) = publish(&uri, receiver, menus).await {
                log::debug!("launcher badge unavailable: {error}");
            }
        });
        Self { counts, meetings }
    }

    pub fn set_meetings(&self, menu: Menu) {
        self.meetings.send_if_modified(|old| {
            if *old == menu {
                return false;
            }
            *old = menu;
            true
        });
    }

    pub fn set_count(&self, count: usize) {
        self.counts.send_if_modified(|previous| {
            if *previous == count {
                return false;
            }
            *previous = count;
            true
        });
    }
}

fn launcher_uri(flatpak_id: Option<&str>, account: Option<&str>) -> String {
    let id = store::account::scoped_for(flatpak_id.unwrap_or(DESKTOP_ID), account);
    format!("application://{id}.desktop")
}

fn properties(count: usize) -> HashMap<&'static str, Value<'static>> {
    HashMap::from([
        ("count", Value::I64(count as i64)),
        ("count-visible", Value::Bool(count != 0)),
    ])
}

async fn publish(
    uri: &str,
    mut counts: watch::Receiver<usize>,
    mut menus: watch::Receiver<Menu>,
) -> zbus::Result<()> {
    let connection = Connection::session().await?;
    // Ubuntu Dock looks up the menu on the sender of the badge signal.
    let initial = menus.borrow_and_update().clone();
    let menu = Quicklist::install(&connection, initial).await;
    let bus = DBusProxy::new(&connection).await?;
    // The dock can start after us or restart without the unread count changing.
    let mut owners = bus
        .receive_name_owner_changed_with_args(&[(0, "com.canonical.Unity")])
        .await
        .ok();
    loop {
        let count = *counts.borrow_and_update();
        let mut update = properties(count);
        if menu.is_some() {
            update.insert("quicklist", Value::ObjectPath(quicklist::PATH));
        }
        connection
            .emit_signal(
                None::<()>,
                "/com/canonical/Unity/LauncherEntry",
                "com.canonical.Unity.LauncherEntry",
                "Update",
                &(uri, update),
            )
            .await?;
        tokio::select! {
            result = counts.changed() => if result.is_err() { break },
            result = menus.changed() => {
                if result.is_err() { break }
                if let Some(menu) = &menu {
                    let latest = menus.borrow_and_update().clone();
                    Quicklist::replace(menu, latest).await;
                }
            },
            // Some session buses allow updates but restrict name monitoring.
            Some(_) = async { owners.as_mut()?.next().await } => {},
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launcher_follows_the_desktop_file_and_keeps_accounts_separate() {
        assert_eq!(
            launcher_uri(None, None),
            "application://rusty-teams.desktop"
        );
        assert_eq!(
            launcher_uri(None, Some("work")),
            "application://rusty-teams-work.desktop"
        );
        assert_eq!(
            launcher_uri(Some("org.example.Teams"), None),
            "application://org.example.Teams.desktop"
        );
    }

    #[test]
    fn counts_above_nine_still_update_and_zero_hides_the_badge() {
        let (sender, mut receiver) = watch::channel(10);
        let badge = LauncherBadge {
            counts: sender,
            meetings: watch::channel(Menu::default()).0,
        };
        badge.set_count(10);
        assert!(!receiver.has_changed().unwrap());
        badge.set_count(11);
        assert!(receiver.has_changed().unwrap());
        let update = properties(*receiver.borrow_and_update());
        assert_eq!(update["count"], Value::I64(11));
        assert_eq!(update["count-visible"], Value::Bool(true));
        badge.set_count(0);
        let clear = properties(*receiver.borrow_and_update());
        assert_eq!(clear["count"], Value::I64(0));
        assert_eq!(clear["count-visible"], Value::Bool(false));
    }
}
