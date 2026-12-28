use std::collections::HashMap;

use chrono::{Duration, Utc};
use teams_core::{DriveEntry, DriveItemVersion, DrivePermission, ShareLinkScope, ShareLinkType};

const DEMO_SITE: &str = "https://demo.sharepoint.example/sites/demo";
const AUTHORS: [&str; 4] = [
    "Mara Lindqvist",
    "Jonas Ortega",
    "Priya Nair",
    "Tobias Klein",
];
const ROOT_FILES: [(&str, u64); 6] = [
    ("Roadmap-Q4.pptx", 3_412_000),
    ("Release-Checklist-Q4.xlsx", 48_213),
    ("Rollout-Plan.pdf", 2_306_867),
    ("Postmortem-Draft.docx", 91_400),
    ("Screenshots.zip", 12_880_000),
    ("Staging-dashboard.png", 48_200),
];
const SPEC_FILES: [(&str, u64); 2] = [("API-Design.pdf", 812_000), ("Data-model.xlsx", 64_300)];
const NOTE_FILES: [(&str, u64); 2] = [
    ("Weekly-sync-notes.docx", 38_900),
    ("Retro-2026-10.pdf", 205_000),
];
const YEAR_FILES: [(&str, u64); 1] = [("Settings-spec-v3.docx", 120_500)];

#[derive(Default)]
pub struct DemoLibrary {
    children: HashMap<String, Vec<DriveEntry>>,
    versions: HashMap<String, Vec<DriveItemVersion>>,
    next_id: u64,
}

impl DemoLibrary {
    pub fn root(&mut self, channel_id: &str, channel_name: &str) -> DriveEntry {
        let root_id = format!("{channel_id}-root");
        if !self.children.contains_key(&root_id) {
            self.fill(&root_id);
        }
        self.entry(&root_id, channel_name, Some(0), 0)
    }

    pub fn children(&self, folder_id: &str) -> Vec<DriveEntry> {
        self.children
            .get(folder_id)
            .map(|entries| {
                entries
                    .iter()
                    .map(|entry| DriveEntry {
                        child_count: entry.child_count.map(|_| {
                            self.children
                                .get(&entry.id)
                                .map_or(0, |inner| inner.len() as u64)
                        }),
                        parent_item_id: Some(folder_id.to_owned()),
                        e_tag: Some("demo-version".into()),
                        ..entry.clone()
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn create_folder(&mut self, parent_id: &str, name: &str) -> DriveEntry {
        let mut name = name.to_owned();
        let taken = |library: &Self, name: &str| {
            library.children.get(parent_id).is_some_and(|entries| {
                entries
                    .iter()
                    .any(|entry| entry.name.eq_ignore_ascii_case(name))
            })
        };
        let base = name.clone();
        let mut number = 1;
        while taken(self, &name) {
            number += 1;
            name = format!("{base} {number}");
        }
        let id = self.new_id(parent_id);
        let entry = self.entry(&id, &name, Some(0), 0);
        self.children
            .entry(parent_id.to_owned())
            .or_default()
            .push(entry.clone());
        self.children.insert(id, Vec::new());
        entry
    }

    pub fn find_item(&self, parent_id: &str, name: &str) -> Option<DriveEntry> {
        self.children
            .get(parent_id)?
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(name))
            .cloned()
    }

    pub fn add_file(&mut self, parent_id: &str, name: &str, size: u64) -> DriveEntry {
        let id = self.new_id(parent_id);
        let entry = self.entry(&id, name, None, size);
        self.children
            .entry(parent_id.to_owned())
            .or_default()
            .push(entry.clone());
        entry
    }

    pub fn add_file_copy(&mut self, parent_id: &str, name: &str, size: u64) -> DriveEntry {
        let mut candidate = name.to_owned();
        if let Some(entries) = self.children.get(parent_id) {
            let mut number = 1usize;
            while entries
                .iter()
                .any(|entry| entry.name.eq_ignore_ascii_case(&candidate))
            {
                candidate = match name.rfind('.') {
                    Some(dot) if dot > 0 => format!("{} {number}{}", &name[..dot], &name[dot..]),
                    _ => format!("{name} {number}"),
                };
                number += 1;
            }
        }
        self.add_file(parent_id, &candidate, size)
    }

    pub fn replace_file(
        &mut self,
        parent_id: &str,
        item_id: &str,
        etag: Option<&str>,
        size: u64,
    ) -> bool {
        let Some(entries) = self.children.get_mut(parent_id) else {
            return false;
        };
        let Some(entry) = entries
            .iter_mut()
            .find(|entry| entry.id == item_id && !entry.is_folder())
        else {
            return false;
        };
        if etag.is_some() && entry.e_tag.as_deref() != etag {
            return false;
        }
        entry.size = size;
        entry.modified_at = Some(Utc::now());
        entry.e_tag = Some(format!(
            "\"demo-etag-{}\"",
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        true
    }

    pub fn item_versions(&mut self, parent_id: &str, item_id: &str) -> Vec<DriveItemVersion> {
        let entries = self.children.get(parent_id).into_iter().flatten();
        let Some(entry) = entries
            .filter(|entry| !entry.is_folder())
            .find(|entry| entry.id == item_id)
        else {
            return Vec::new();
        };
        let modified = entry.modified_at.unwrap_or_else(Utc::now);
        let version = |id: &str, modified_at, modified_by, size| DriveItemVersion {
            id: id.into(),
            modified_at: Some(modified_at),
            modified_by,
            size: Some(size),
            download_url: None,
        };
        let versions = || {
            vec![
                version("2.0", modified, entry.modified_by.clone(), entry.size),
                version(
                    "1.0",
                    modified - Duration::days(3),
                    Some(AUTHORS[0].to_owned()),
                    entry.size / 2 + 1,
                ),
            ]
        };
        self.versions
            .entry(item_id.to_owned())
            .or_insert_with(versions)
            .clone()
    }

    pub fn restore_item_version(
        &mut self,
        parent_id: &str,
        item_id: &str,
        version_id: &str,
    ) -> bool {
        let mut versions = self.item_versions(parent_id, item_id);
        let Some(earlier) = versions.iter().find(|version| version.id == version_id) else {
            return false;
        };
        let restored = DriveItemVersion {
            id: format!("{}.0", versions.len() + 1),
            modified_at: Some(Utc::now()),
            ..earlier.clone()
        };
        let entries = self.children.get_mut(parent_id).into_iter().flatten();
        for entry in entries.filter(|entry| entry.id == item_id) {
            entry.modified_at = restored.modified_at;
            entry.size = restored.size.unwrap_or(entry.size);
            entry.e_tag = Some(format!("\"demo-version-{}\"", restored.id));
        }
        versions.insert(0, restored);
        self.versions.insert(item_id.to_owned(), versions);
        true
    }

    pub fn create_sharing_link(
        &mut self,
        item_id: &str,
        link_type: ShareLinkType,
        scope: ShareLinkScope,
    ) -> DrivePermission {
        self.next_id += 1;
        let id = format!("{item_id}-link-{}", self.next_id);
        let role = match link_type {
            ShareLinkType::View => "read",
            ShareLinkType::Edit => "write",
        };
        DrivePermission {
            id: id.clone(),
            roles: vec![role.into()],
            link_type: Some(link_type.as_str().into()),
            link_scope: Some(scope.as_str().into()),
            link_url: Some(format!(
                "{DEMO_SITE}/_layouts/15/guestaccess.aspx?share={id}"
            )),
            granted_to: Vec::new(),
            inherited: false,
        }
    }

    pub fn rename_item(&mut self, parent_id: &str, item_id: &str, name: &str) -> bool {
        let Some(entries) = self.children.get_mut(parent_id) else {
            return false;
        };
        if entries
            .iter()
            .any(|entry| entry.id != item_id && entry.name.eq_ignore_ascii_case(name))
        {
            return false;
        }
        let Some(entry) = entries.iter_mut().find(|entry| entry.id == item_id) else {
            return false;
        };
        entry.name = name.to_owned();
        entry.web_url = format!("{DEMO_SITE}/{item_id}/{name}");
        entry.modified_at = Some(Utc::now());
        true
    }

    pub fn set_folder_color(&mut self, parent_id: &str, item_id: &str, color: u8) -> bool {
        let entry = (self.children.get_mut(parent_id))
            .and_then(|entries| entries.iter_mut().find(|entry| entry.id == item_id));
        entry.is_some_and(|entry| {
            entry.folder_color = Some(color);
            true
        })
    }

    pub fn delete_item(&mut self, parent_id: &str, item_id: &str) -> bool {
        let Some(entries) = self.children.get_mut(parent_id) else {
            return false;
        };
        let Some(index) = entries.iter().position(|entry| entry.id == item_id) else {
            return false;
        };
        let entry = entries.remove(index);
        if entry.is_folder() {
            self.remove_subtree(&entry.id);
        }
        true
    }

    pub fn move_item(&mut self, parent_id: &str, item_id: &str, destination_id: &str) -> bool {
        if parent_id == destination_id || item_id == destination_id {
            return false;
        }
        if self.is_descendant(item_id, destination_id) {
            return false;
        }
        let Some(source_name) = self
            .children
            .get(parent_id)
            .and_then(|entries| entries.iter().find(|e| e.id == item_id))
            .map(|e| e.name.clone())
        else {
            return false;
        };
        if self.find_item(destination_id, &source_name).is_some() {
            return false;
        }
        let Some(entries) = self.children.get_mut(parent_id) else {
            return false;
        };
        let Some(index) = entries.iter().position(|entry| entry.id == item_id) else {
            return false;
        };
        let mut entry = entries.remove(index);
        entry.parent_item_id = Some(destination_id.to_owned());
        entry.modified_at = Some(Utc::now());
        self.children
            .entry(destination_id.to_owned())
            .or_default()
            .push(entry);
        true
    }

    pub fn copy_item(&mut self, parent_id: &str, item_id: &str, destination_id: &str) -> bool {
        if item_id == destination_id || self.is_descendant(item_id, destination_id) {
            return false;
        }
        let Some(source) = self
            .children
            .get(parent_id)
            .and_then(|entries| entries.iter().find(|e| e.id == item_id))
            .cloned()
        else {
            return false;
        };
        if self.find_item(destination_id, &source.name).is_some() {
            return false;
        }
        let copied = self.clone_subtree(&source, destination_id);
        self.children
            .entry(destination_id.to_owned())
            .or_default()
            .push(copied);
        true
    }

    fn is_descendant(&self, ancestor_id: &str, target_id: &str) -> bool {
        let Some(entries) = self.children.get(ancestor_id) else {
            return false;
        };
        entries.iter().any(|entry| {
            entry.id == target_id || (entry.is_folder() && self.is_descendant(&entry.id, target_id))
        })
    }

    fn clone_subtree(&mut self, source: &DriveEntry, destination_id: &str) -> DriveEntry {
        let new_id = self.new_id(destination_id);
        let mut cloned = DriveEntry {
            id: new_id.clone(),
            web_url: format!("{DEMO_SITE}/{new_id}/{}", source.name),
            parent_item_id: Some(destination_id.to_owned()),
            modified_at: Some(Utc::now()),
            ..source.clone()
        };
        if source.is_folder() {
            let children = self.children.get(&source.id).cloned().unwrap_or_default();
            let cloned_children: Vec<DriveEntry> = children
                .iter()
                .map(|child| self.clone_subtree(child, &new_id))
                .collect();
            cloned.child_count = Some(cloned_children.len() as u64);
            self.children.insert(new_id, cloned_children);
        }
        cloned
    }

    fn remove_subtree(&mut self, id: &str) {
        if let Some(children) = self.children.remove(id) {
            for entry in children.into_iter().filter(DriveEntry::is_folder) {
                self.remove_subtree(&entry.id);
            }
        }
    }

    fn new_id(&mut self, parent_id: &str) -> String {
        self.next_id += 1;
        format!("{parent_id}-{}", self.next_id)
    }

    fn entry(&self, id: &str, name: &str, child_count: Option<u64>, size: u64) -> DriveEntry {
        let age = Duration::hours(3 + (id.len() as i64 * 37) % 400);
        DriveEntry {
            drive_id: "demo-drive".to_owned(),
            id: id.to_owned(),
            name: name.to_owned(),
            web_url: format!("{DEMO_SITE}/{id}/{name}"),
            size,
            modified_at: Some(Utc::now() - age),
            modified_by: Some(AUTHORS[id.len() % AUTHORS.len()].to_owned()),
            child_count,
            download_url: None,
            parent_item_id: None,
            e_tag: None,
            folder_color: None,
        }
    }

    fn fill(&mut self, root_id: &str) {
        let specs = format!("{root_id}-specs");
        let notes = format!("{root_id}-notes");
        let year = format!("{specs}-2026");
        let mut spec_folder = self.entry(&specs, "Specs", Some(0), 0);
        spec_folder.folder_color = Some(5);
        let mut note_folder = self.entry(&notes, "Meeting notes", Some(0), 0);
        note_folder.folder_color = Some(10);
        let year_folder = self.entry(&year, "2026", Some(0), 0);
        let files = |library: &Self, parent: &str, list: &[(&str, u64)]| -> Vec<DriveEntry> {
            list.iter()
                .map(|(name, size)| library.entry(&format!("{parent}-{name}"), name, None, *size))
                .collect()
        };
        let mut root = vec![spec_folder, note_folder];
        root.extend(files(self, root_id, &ROOT_FILES));
        let mut spec_children = vec![year_folder];
        spec_children.extend(files(self, &specs, &SPEC_FILES));
        let note_children = files(self, &notes, &NOTE_FILES);
        let year_children = files(self, &year, &YEAR_FILES);
        self.children.insert(root_id.to_owned(), root);
        self.children.insert(specs, spec_children);
        self.children.insert(notes, note_children);
        self.children.insert(year, year_children);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_restored_version_is_the_newest_and_the_others_stay() {
        let mut demo = DemoLibrary::default();
        let root = demo.root("channel", "General");
        let file = |demo: &mut DemoLibrary| {
            let mut entries = demo.children(&root.id).into_iter();
            entries.find(|entry| !entry.is_folder()).unwrap()
        };
        let before = file(&mut demo);
        let versions = demo.item_versions(&root.id, &before.id);
        assert!(demo.restore_item_version(&root.id, &before.id, "1.0"));
        assert!(!demo.restore_item_version(&root.id, &before.id, "9.0"));
        let after = demo.item_versions(&root.id, &before.id);
        assert_eq!(after[0].id, "3.0");
        assert_eq!(after[1..], versions);
        assert_eq!(Some(file(&mut demo).size), versions[1].size);
    }

    #[test]
    fn folder_color_demo_has_two_distinct_existing_colors_and_plain_files() {
        let mut demo = DemoLibrary::default();
        let root = demo.root("channel", "General");
        let entries = demo.children(&root.id);
        assert!(
            entries
                .iter()
                .any(|e| e.name == "Specs" && e.folder_color == Some(5))
        );
        assert!(
            entries
                .iter()
                .any(|e| e.name == "Meeting notes" && e.folder_color == Some(10))
        );
        assert!(
            entries
                .iter()
                .filter(|e| !e.is_folder())
                .all(|e| e.folder_color.is_none())
        );
    }

    #[test]
    fn library_rename_preserves_id_and_delete_removes_only_the_selected_subtree() {
        let mut library = DemoLibrary::default();
        let root = library.root("channel", "General");
        let folder = library
            .children(&root.id)
            .into_iter()
            .find(DriveEntry::is_folder)
            .unwrap();
        let children = library.children(&folder.id);
        assert!(!children.is_empty());
        assert!(library.rename_item(&root.id, &folder.id, "Renamed"));
        assert!(
            library
                .children(&root.id)
                .iter()
                .any(|entry| entry.id == folder.id && entry.name == "Renamed")
        );
        assert_eq!(library.children(&folder.id), children);
        assert!(!library.delete_item(&root.id, &root.id));
        assert!(library.delete_item(&root.id, &folder.id));
        assert!(library.children(&folder.id).is_empty());
        assert!(!library.children(&root.id).is_empty());
    }

    #[test]
    fn the_demo_library_has_folders_files_and_a_nested_folder() {
        let mut library = DemoLibrary::default();
        let root = library.root("demo-channel-1-1", "General");
        let entries = library.children(&root.id);
        assert_eq!(entries.iter().filter(|entry| entry.is_folder()).count(), 2);
        assert_eq!(entries.iter().filter(|entry| !entry.is_folder()).count(), 6);
        let specs = entries.iter().find(|entry| entry.name == "Specs").unwrap();
        assert_eq!(specs.child_count, Some(3));
        let inner = library.children(&specs.id);
        assert!(
            inner
                .iter()
                .any(|entry| entry.is_folder() && entry.child_count == Some(1))
        );
    }

    #[test]
    fn new_folders_get_a_free_name_and_uploads_show_up() {
        let mut library = DemoLibrary::default();
        let root = library.root("demo-channel-1-1", "General");
        let first = library.create_folder(&root.id, "Specs");
        assert_eq!(first.name, "Specs 2");
        library.add_file(&first.id, "a.pdf", 10);
        let listed = library.children(&root.id);
        let created = listed.iter().find(|entry| entry.id == first.id).unwrap();
        assert_eq!(created.child_count, Some(1));
    }

    #[test]
    fn move_and_copy_items_between_folders_respect_conflicts_and_cycles() {
        let mut library = DemoLibrary::default();
        let root = library.root("demo-channel-1-1", "General");
        let entries = library.children(&root.id);
        let specs = entries.iter().find(|e| e.name == "Specs").unwrap().clone();
        let notes = entries
            .iter()
            .find(|e| e.name == "Meeting notes")
            .unwrap()
            .clone();
        let file = entries.iter().find(|e| !e.is_folder()).unwrap().clone();

        // Copy file into Specs
        assert!(library.copy_item(&root.id, &file.id, &specs.id));
        assert!(library.find_item(&root.id, &file.name).is_some());
        assert!(library.find_item(&specs.id, &file.name).is_some());

        // Copy same file again into Specs fails with conflict
        assert!(!library.copy_item(&root.id, &file.id, &specs.id));

        // Move file into Meeting notes
        assert!(library.move_item(&root.id, &file.id, &notes.id));
        assert!(library.find_item(&root.id, &file.name).is_none());
        assert!(library.find_item(&notes.id, &file.name).is_some());

        // Cannot move a folder into itself or its descendant
        let year = library
            .children(&specs.id)
            .into_iter()
            .find(|e| e.name == "2026")
            .unwrap();
        assert!(!library.move_item(&root.id, &specs.id, &specs.id));
        assert!(!library.move_item(&root.id, &specs.id, &year.id));
    }

    #[test]
    fn demo_create_sharing_link() {
        let mut demo = DemoLibrary::default();
        let root = demo.root("c", "General");
        let file = demo
            .children(&root.id)
            .into_iter()
            .find(|e| !e.is_folder())
            .unwrap();
        let created =
            demo.create_sharing_link(&file.id, ShareLinkType::View, ShareLinkScope::Organization);
        assert_eq!(created.link_type.as_deref(), Some("view"));
        assert_eq!(created.link_scope.as_deref(), Some("organization"));
        assert!(created.link_url.is_some());
    }
}
