//! Unity-compatible docks track a launcher entry for the lifetime of its D-Bus sender.

use std::collections::HashMap;

use futures_util::StreamExt;
use tokio::sync::watch;
use zbus::{Connection, fdo::DBusProxy, zvariant::Value};

use app_base::linux_desktop::DESKTOP_ID;

pub struct LauncherBadge(watch::Sender<usize>);

impl LauncherBadge {
    pub fn start(initial: usize) -> Self {
        let (sender, receiver) = watch::channel(initial);
        let id = std::env::var("FLATPAK_ID").ok().filter(|id| !id.is_empty());
        let uri = launcher_uri(id.as_deref(), store::account::process().name());
        app_base::runtime::handle().spawn(async move {
            if let Err(error) = publish(&uri, receiver).await {
                log::debug!("launcher badge unavailable: {error}");
            }
        });
        Self(sender)
    }

    pub fn set_count(&self, count: usize) {
        self.0.send_if_modified(|previous| {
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

async fn publish(uri: &str, mut counts: watch::Receiver<usize>) -> zbus::Result<()> {
    let connection = Connection::session().await?;
    let bus = DBusProxy::new(&connection).await?;
    // The dock can start after us or restart without the unread count changing.
    let mut owners = bus
        .receive_name_owner_changed_with_args(&[(0, "com.canonical.Unity")])
        .await
        .ok();
    loop {
        let count = *counts.borrow_and_update();
        connection
            .emit_signal(
                None::<()>,
                "/com/canonical/Unity/LauncherEntry",
                "com.canonical.Unity.LauncherEntry",
                "Update",
                &(uri, properties(count)),
            )
            .await?;
        tokio::select! {
            result = counts.changed() => if result.is_err() { break },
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
        let badge = LauncherBadge(sender);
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
