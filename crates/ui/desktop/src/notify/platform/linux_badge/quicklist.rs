//! Flat com.canonical.dbusmenu for the Ubuntu Dock launcher quicklist.
use std::collections::HashMap;

use zbus::zvariant::{ObjectPath, OwnedValue, Value};
use zbus::{
    Connection, fdo,
    object_server::{InterfaceRef, SignalEmitter},
};

use super::super::MeetingShortcut;

pub(super) const PATH: ObjectPath<'static> =
    ObjectPath::from_static_str_unchecked("/org/rustyteams/UpNext");
pub type Menu = (String, Vec<MeetingShortcut>);
type Properties = HashMap<&'static str, Value<'static>>;
type Layout = (i32, Properties, Vec<Value<'static>>);

#[derive(Default)]
pub(super) struct Quicklist {
    revision: u32,
    last_id: i32,
    rows: Vec<(i32, String, Option<u64>)>,
}

impl Quicklist {
    pub(super) async fn install(
        connection: &Connection,
        initial: Menu,
    ) -> Option<InterfaceRef<Self>> {
        let mut menu = Self::default();
        menu.set(initial);
        let server = connection.object_server();
        server.at(PATH, menu).await.ok()?;
        server.interface(PATH).await.ok()
    }

    pub(super) async fn replace(handle: &InterfaceRef<Self>, menu: Menu) {
        let revision = handle.get_mut().await.set(menu);
        if let Err(error) = Self::layout_updated(handle.signal_emitter(), revision, 0).await {
            log::debug!("dock menu refresh unavailable: {error}");
        }
    }

    fn set(&mut self, (heading, meetings): Menu) -> u32 {
        self.revision = self.revision.wrapping_add(1);
        self.rows.clear();
        if !meetings.is_empty() {
            // Never recycle a row's ID for its replacement: a dock can send a
            // click from the previous layout after the calendar has changed.
            let rows = std::iter::once((heading, None))
                .chain(meetings.into_iter().map(|m| (m.label, Some(m.key))));
            for (label, key) in rows {
                self.last_id = self.last_id.checked_add(1).unwrap_or(1);
                self.rows.push((self.last_id, label, key));
            }
        }
        self.revision
    }

    fn properties(&self, id: i32, names: &[String]) -> Option<Properties> {
        let mut props = Properties::new();
        if id == 0 {
            props.insert("children-display", Value::from("submenu"));
        } else {
            let (_, label, key) = self.rows.iter().find(|row| row.0 == id)?;
            props.insert("label", Value::from(label.clone()));
            props.insert("enabled", Value::Bool(key.is_some()));
            props.insert("visible", Value::Bool(true));
        }
        props.retain(|name, _| names.is_empty() || names.iter().any(|n| n == name));
        Some(props)
    }

    fn click(&self, id: i32, event: &str) -> Option<u64> {
        self.rows
            .iter()
            .find(|row| row.0 == id && event == "clicked")?
            .2
    }
}

#[zbus::interface(name = "com.canonical.dbusmenu")]
impl Quicklist {
    #[zbus(property)]
    fn version(&self) -> u32 {
        3
    }

    fn get_layout(
        &self,
        parent: i32,
        depth: i32,
        names: Vec<String>,
    ) -> fdo::Result<(u32, Layout)> {
        let props = self
            .properties(parent, &names)
            .ok_or_else(|| fdo::Error::InvalidArgs("unknown menu item".into()))?;
        let mut children = Vec::new();
        if parent == 0 && depth != 0 {
            for (id, _, _) in &self.rows {
                if let Some(props) = self.properties(*id, &names) {
                    children.push(Value::from((*id, props, Vec::<Value>::new())));
                }
            }
        }
        Ok((self.revision, (parent, props, children)))
    }

    fn get_group_properties(&self, ids: Vec<i32>, names: Vec<String>) -> Vec<(i32, Properties)> {
        std::iter::once(0)
            .chain(self.rows.iter().map(|r| r.0))
            .filter(|id| ids.is_empty() || ids.contains(id))
            .filter_map(|id| Some((id, self.properties(id, &names)?)))
            .collect()
    }

    fn about_to_show(&self, _id: i32) -> bool {
        false
    }

    fn about_to_show_group(&self, ids: Vec<i32>) -> (Vec<i32>, Vec<i32>) {
        let missing = ids
            .into_iter()
            .filter(|id| *id != 0 && !self.rows.iter().any(|r| r.0 == *id))
            .collect();
        (Vec::new(), missing)
    }

    fn event(&self, id: i32, event: &str, _data: OwnedValue, _timestamp: u32) {
        if let Some(key) = self.click(id, event) {
            crate::single_instance::deliver_in_background(&format!("meeting-shortcut {key}"));
        }
    }

    fn event_group(&self, events: Vec<(i32, String, OwnedValue, u32)>) -> Vec<i32> {
        let mut missing = Vec::new();
        for (id, event, data, timestamp) in events {
            if id != 0 && !self.rows.iter().any(|row| row.0 == id) {
                missing.push(id);
            } else {
                self.event(id, &event, data, timestamp);
            }
        }
        missing
    }

    #[zbus(signal)]
    async fn layout_updated(
        emitter: &SignalEmitter<'_>,
        revision: u32,
        parent: i32,
    ) -> zbus::Result<()>;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meeting(key: u64, label: &str) -> MeetingShortcut {
        MeetingShortcut {
            key,
            label: label.into(),
        }
    }

    #[test]
    fn dock_shows_localized_heading_and_only_public_labels() {
        let mut menu = Quicklist::default();
        menu.set((
            "À suivre".into(),
            vec![meeting(41, "Now - Dev_ops"), meeting(42, "14:00 - Meeting")],
        ));
        let (_, (_, _, children)) = menu.get_layout(0, -1, vec![]).unwrap();
        assert_eq!(children.len(), 3);
        let props = menu.get_group_properties(vec![1, 2, 3], vec![]);
        assert_eq!(props[0].1["label"], Value::from("À suivre"));
        assert_eq!(props[0].1["enabled"], Value::Bool(false));
        assert_eq!(props[1].1["label"], Value::from("Now - Dev_ops"));
        assert_eq!(props[2].1["label"], Value::from("14:00 - Meeting"));
        assert_eq!(menu.click(1, "clicked"), None);
        assert_eq!(menu.click(2, "hovered"), None);
        assert_eq!(menu.click(2, "clicked"), Some(41));
        assert_eq!(menu.click(3, "clicked"), Some(42));
        assert_eq!(menu.properties(2, &["label".into()]).unwrap().len(), 1);
    }

    #[test]
    fn refresh_discards_stale_clicks_and_clears_the_entire_section() {
        let mut menu = Quicklist::default();
        let first = menu.set(("Up next".into(), vec![meeting(7, "A")]));
        let old = menu.rows[1].0;
        assert_ne!(menu.set(("Up next".into(), vec![meeting(8, "B")])), first);
        assert_eq!(menu.click(old, "clicked"), None);
        assert_eq!(menu.click(menu.rows[1].0, "clicked"), Some(8));
        menu.set(Menu::default());
        let (_, (_, _, children)) = menu.get_layout(0, -1, vec![]).unwrap();
        assert!(children.is_empty());
        assert!(menu.get_layout(old, 0, vec![]).is_err());
    }
}
