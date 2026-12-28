use std::fs::{self, File};
use std::io::Read as _;
use std::path::{Path, PathBuf};

use crate::i18n::tr_with;
use crate::views::attachment_tray::{MAX_FILE_BYTES, display_name};

pub const MAX_UPLOAD_FILES: usize = 5000;
const MAX_UPLOAD_DEPTH: usize = 32;
/// Written by the system into almost every folder. SharePoint refuses some of them.
const SYSTEM_FILES: [&str; 3] = [".DS_Store", "Thumbs.db", "desktop.ini"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderFile {
    /// The folders below the uploaded one, empty for a file directly in it.
    pub folders: Vec<String>,
    pub name: String,
    pub source: FileSource,
}

/// Read when it is its turn: a folder can hold more than fits into memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileSource {
    root: PathBuf,
    path: PathBuf,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderTree {
    pub name: String,
    /// Parents come before their children.
    pub folders: Vec<Vec<String>>,
    pub files: Vec<FolderFile>,
    /// Links, empty files, files over the limit and what cannot be read.
    pub left_out: usize,
}

/// Lists a folder without following links.
pub fn folder_tree(root: &Path) -> Result<FolderTree, String> {
    let unreadable = || tr_with("attachments.read_failed", &[("name", &display_name(root))]);
    let is_folder = fs::symlink_metadata(root).is_ok_and(|metadata| metadata.is_dir());
    let name = root.file_name().and_then(|name| name.to_str());
    let (true, Some(name)) = (is_folder, name) else {
        return Err(unreadable());
    };
    let canonical = fs::canonicalize(root).map_err(|_| unreadable())?;
    // A link put in its place after the check above leads somewhere else.
    let parent = root
        .parent()
        .and_then(|parent| fs::canonicalize(parent).ok());
    let same_name = (canonical.file_name().and_then(|found| found.to_str()))
        .is_some_and(|found| found.to_lowercase() == name.to_lowercase());
    if parent.is_none() || canonical.parent() != parent.as_deref() || !same_name {
        return Err(unreadable());
    }
    let mut tree = FolderTree {
        name: name.to_owned(),
        folders: Vec::new(),
        files: Vec::new(),
        left_out: 0,
    };
    list(&canonical, &canonical, &[], &mut tree).map_err(|_| unreadable())?;
    if tree.files.len() > MAX_UPLOAD_FILES {
        return Err(tr_with(
            "shared_tab.folder_too_many_files",
            &[("count", &MAX_UPLOAD_FILES.to_string())],
        ));
    }
    Ok(tree)
}

fn list(
    root: &Path,
    folder: &Path,
    above: &[String],
    tree: &mut FolderTree,
) -> std::io::Result<()> {
    let mut entries: Vec<_> = fs::read_dir(folder)?.flatten().collect();
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        if tree.files.len() > MAX_UPLOAD_FILES {
            break;
        }
        let name = entry.file_name();
        let (Some(name), Ok(metadata)) = (name.to_str(), fs::symlink_metadata(entry.path())) else {
            tree.left_out += 1;
            continue;
        };
        if metadata.is_dir() && above.len() < MAX_UPLOAD_DEPTH {
            let mut folders = above.to_vec();
            folders.push(name.to_owned());
            tree.folders.push(folders.clone());
            if list(root, &entry.path(), &folders, tree).is_err() {
                tree.folders.pop();
                tree.left_out += 1;
            }
        } else if metadata.is_file() && (1..=MAX_FILE_BYTES).contains(&metadata.len()) {
            if SYSTEM_FILES.contains(&name) {
                continue;
            }
            tree.files.push(FolderFile {
                folders: above.to_vec(),
                name: name.to_owned(),
                source: FileSource {
                    root: root.to_owned(),
                    path: entry.path(),
                    size: metadata.len(),
                },
            });
        } else {
            tree.left_out += 1;
        }
    }
    Ok(())
}

impl FileSource {
    /// Looks at the file it has open: the path could lead out of the folder by now.
    pub fn read(&self) -> Result<Vec<u8>, String> {
        let unreadable = || {
            tr_with(
                "attachments.read_failed",
                &[("name", &display_name(&self.path))],
            )
        };
        let file = File::open(&self.path).map_err(|_| unreadable())?;
        let inside = mcp::opened_path(&file).is_ok_and(|path| path.starts_with(&self.root));
        if !inside || !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
            return Err(unreadable());
        }
        let mut bytes = Vec::new();
        file.take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| unreadable())?;
        if bytes.is_empty() || bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(unreadable());
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_keeps_its_tree_and_leaves_out_empty_and_system_files() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().join("Docs");
        fs::create_dir_all(root.join("Sub/Empty")).unwrap();
        fs::write(root.join("top.txt"), b"hello").unwrap();
        fs::write(root.join("Sub/nested.txt"), b"world").unwrap();
        fs::write(root.join("empty.txt"), b"").unwrap();
        fs::write(root.join("Thumbs.db"), b"x").unwrap();

        let tree = folder_tree(&root).unwrap();
        assert_eq!(tree.name, "Docs");
        assert_eq!(tree.folders, [vec!["Sub"], vec!["Sub", "Empty"]]);
        let files: Vec<_> = (tree.files.iter())
            .map(|file| (file.folders.join("/"), file.name.as_str()))
            .collect();
        assert_eq!(
            files,
            [("Sub".into(), "nested.txt"), (String::new(), "top.txt")]
        );
        assert_eq!(tree.left_out, 1);
        assert_eq!(tree.files[0].source.read().unwrap(), b"world");
        assert!(folder_tree(&root.join("top.txt")).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn links_are_left_out_also_when_they_replace_a_file_later() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let outside = directory.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("secret.txt"), b"secret").unwrap();
        let root = directory.path().join("Docs");
        fs::create_dir_all(root.join("Sub")).unwrap();
        fs::write(root.join("Sub/secret.txt"), b"mine").unwrap();
        symlink(outside.join("secret.txt"), root.join("file")).unwrap();
        symlink(&outside, root.join("folder")).unwrap();

        let tree = folder_tree(&root).unwrap();
        assert_eq!((tree.files.len(), tree.left_out), (1, 2));
        assert_eq!(tree.files[0].source.read().unwrap(), b"mine");

        use std::os::unix::fs::PermissionsExt as _;
        let locked = root.join("Locked");
        fs::create_dir(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let as_root = fs::read_dir(&locked).is_ok();
        let tree_with_locked = folder_tree(&root).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
        if !as_root {
            assert_eq!(tree_with_locked.folders, [vec!["Sub"]]);
            assert_eq!(tree_with_locked.left_out, 3);
        }

        fs::remove_dir_all(root.join("Sub")).unwrap();
        symlink(&outside, root.join("Sub")).unwrap();
        assert!(tree.files[0].source.read().is_err());
    }
}
