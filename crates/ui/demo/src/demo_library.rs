use std::collections::HashMap;

use chrono::{Duration, Utc};
use teams_core::{DriveEntry, DriveFolder, LibraryConflict, LibraryTransfer, LibraryUpload};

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

#[derive(Clone, Default)]
pub struct DemoLibrary {
    children: HashMap<String, Vec<DriveEntry>>,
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

    pub fn ensure_folder(&mut self, parent: &str, name: &str) -> Option<DriveFolder> {
        if !self.children.contains_key(parent) {
            return None;
        }
        if let Some(entry) = self
            .children(parent)
            .into_iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(name))
        {
            return entry.is_folder().then(|| entry.folder());
        }
        Some(self.create_folder(parent, name).folder())
    }

    pub fn transfer_item(
        &mut self,
        parent: &str,
        id: &str,
        destination: &str,
        action: LibraryTransfer,
    ) -> bool {
        if parent == destination || id == destination || !self.children.contains_key(destination) {
            return false;
        }
        let Some(entry) = self
            .children(parent)
            .into_iter()
            .find(|entry| entry.id == id)
        else {
            return false;
        };
        if self.conflict(destination, &entry.name).is_some()
            || self.contains_folder(id, destination)
        {
            return false;
        }
        match action {
            LibraryTransfer::Move => {
                let entries = self.children.get_mut(parent).unwrap();
                let index = entries.iter().position(|entry| entry.id == id).unwrap();
                let item = entries.remove(index);
                self.children.get_mut(destination).unwrap().push(item);
            }
            LibraryTransfer::Copy => self.copy_subtree(&entry, destination),
        }
        true
    }

    fn contains_folder(&self, parent: &str, target: &str) -> bool {
        parent == target
            || self
                .children(parent)
                .iter()
                .filter(|entry| entry.is_folder())
                .any(|entry| self.contains_folder(&entry.id, target))
    }

    fn copy_subtree(&mut self, entry: &DriveEntry, parent: &str) {
        if entry.is_folder() {
            let copied = self.create_folder(parent, &entry.name);
            for child in self.children(&entry.id) {
                self.copy_subtree(&child, &copied.id);
            }
        } else {
            self.add_file(parent, &entry.name, entry.size);
        }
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

    pub fn conflict(&self, parent_id: &str, name: &str) -> Option<LibraryConflict> {
        let entry = self
            .children
            .get(parent_id)?
            .iter()
            .find(|entry| entry.name.eq_ignore_ascii_case(name))?;
        let mut body = serde_json::json!({
            "id": entry.id, "name": entry.name,
            "eTag": format!("{:?}:{}", entry.modified_at, entry.size)
        });
        if !entry.is_folder() {
            body["file"] = serde_json::json!({});
        }
        serde_json::from_value(body).ok()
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

    fn remove_subtree(&mut self, id: &str) {
        if let Some(children) = self.children.remove(id) {
            for entry in children.into_iter().filter(DriveEntry::is_folder) {
                self.remove_subtree(&entry.id);
            }
        }
    }

    pub fn upload_file(
        &mut self,
        parent_id: &str,
        name: &str,
        size: u64,
        decision: &LibraryUpload,
    ) -> bool {
        match decision {
            LibraryUpload::Create if self.conflict(parent_id, name).is_none() => {
                self.add_file(parent_id, name, size);
                true
            }
            LibraryUpload::KeepBoth => {
                for number in 0..50 {
                    let candidate = if number == 0 {
                        name.to_owned()
                    } else if let Some(dot) = name.rfind('.').filter(|dot| *dot > 0) {
                        format!("{} {number}{}", &name[..dot], &name[dot..])
                    } else {
                        format!("{name} {number}")
                    };
                    if self.conflict(parent_id, &candidate).is_none() {
                        self.add_file(parent_id, &candidate, size);
                        return true;
                    }
                }
                false
            }
            LibraryUpload::Replace(item)
                if item.can_replace() && self.conflict(parent_id, name).as_ref() == Some(item) =>
            {
                let Some(entry) = self.children.get_mut(parent_id).and_then(|entries| {
                    entries
                        .iter_mut()
                        .find(|entry| entry.id == item.id && !entry.is_folder())
                }) else {
                    return false;
                };
                entry.size = size;
                entry.modified_at = Some(Utc::now());
                true
            }
            _ => false,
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
        }
    }

    fn fill(&mut self, root_id: &str) {
        let specs = format!("{root_id}-specs");
        let notes = format!("{root_id}-notes");
        let year = format!("{specs}-2026");
        let spec_folder = self.entry(&specs, "Specs", Some(0), 0);
        let note_folder = self.entry(&notes, "Meeting notes", Some(0), 0);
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
    fn moves_keep_identity_and_copies_create_new_nested_items() {
        let mut library = DemoLibrary::default();
        let root = library.root("channel", "General");
        let entries = library.children(&root.id);
        let specs = entries.iter().find(|entry| entry.name == "Specs").unwrap();
        let notes = entries
            .iter()
            .find(|entry| entry.name == "Meeting notes")
            .unwrap();
        let child = library
            .children(&specs.id)
            .into_iter()
            .find(DriveEntry::is_folder)
            .unwrap();
        assert!(!library.transfer_item(&root.id, &specs.id, &child.id, LibraryTransfer::Move));
        assert!(library.transfer_item(&root.id, &specs.id, &notes.id, LibraryTransfer::Copy));
        let copy = library
            .children(&notes.id)
            .into_iter()
            .find(|entry| entry.name == "Specs")
            .unwrap();
        assert_ne!(copy.id, specs.id);
        assert_eq!(
            library.children(&copy.id).len(),
            library.children(&specs.id).len()
        );
        assert!(!library.transfer_item(&root.id, &specs.id, &notes.id, LibraryTransfer::Move));
        let file = entries.iter().find(|entry| !entry.is_folder()).unwrap();
        assert!(library.transfer_item(&root.id, &file.id, &notes.id, LibraryTransfer::Move));
        assert!(
            library
                .children(&notes.id)
                .iter()
                .any(|entry| entry.id == file.id)
        );
    }

    #[test]
    fn library_actions_keep_identity_and_require_an_explicit_conflict_choice() {
        let mut library = DemoLibrary::default();
        let root = library.root("channel", "General");
        let entry = library.add_file(&root.id, "report.docx", 5);
        let conflict = library.conflict(&root.id, "REPORT.docx").unwrap();
        assert!(!library.upload_file(&root.id, "report.docx", 10, &LibraryUpload::Create));
        assert!(library.upload_file(
            &root.id,
            "report.docx",
            10,
            &LibraryUpload::Replace(conflict.clone())
        ));
        assert!(!library.upload_file(
            &root.id,
            "report.docx",
            20,
            &LibraryUpload::Replace(conflict)
        ));
        assert!(library.upload_file(&root.id, "report.docx", 10, &LibraryUpload::KeepBoth));
        let entries = library.children(&root.id);
        assert_eq!(
            entries
                .iter()
                .find(|item| item.id == entry.id)
                .unwrap()
                .size,
            10
        );
        assert!(
            entries
                .iter()
                .any(|item| item.name == "report 1.docx" && item.id != entry.id)
        );
        assert!(library.rename_item(&root.id, &entry.id, "renamed.docx"));
        assert!(!library.rename_item(&root.id, &entry.id, "report 1.docx"));
        assert!(!library.delete_item(&root.id, &root.id));
        assert!(library.delete_item(&root.id, &entry.id));
        assert!(
            !library
                .children(&root.id)
                .iter()
                .any(|item| item.id == entry.id)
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
}
