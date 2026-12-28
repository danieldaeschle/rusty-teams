use std::fs;
use std::path::{Path, PathBuf};

pub const MAX_UPLOAD_FILES: usize = 500;
pub const MAX_UPLOAD_DEPTH: usize = 32;
pub const MAX_UPLOAD_FILE_BYTES: u64 = 250 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderUploadFile {
    /// Relative directory segments under the uploaded root folder (`[]` for files directly in the root).
    pub rel_dir: Vec<String>,
    pub name: String,
    pub path: PathBuf,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderUploadTree {
    pub root_name: String,
    pub canonical_root: PathBuf,
    /// Relative directory paths (excluding root itself), ordered parent-before-child.
    pub dirs: Vec<Vec<String>>,
    pub files: Vec<FolderUploadFile>,
    pub skipped: Vec<String>,
}

fn valid_segment(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
}

/// Walks `root` without following symlinks and verifies every entry resolves inside `canonical_root`.
pub fn collect_folder_upload(root: &Path) -> Result<FolderUploadTree, String> {
    let root_meta = fs::symlink_metadata(root).map_err(|e| e.to_string())?;
    if root_meta.file_type().is_symlink() {
        return Err("symbolic links cannot be uploaded as folders".into());
    }
    if !root_meta.is_dir() {
        return Err("selected path is not a folder".into());
    }
    let root_name = root
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| valid_segment(name))
        .ok_or_else(|| "invalid folder name".to_owned())?
        .to_owned();
    let canonical_root = fs::canonicalize(root).map_err(|e| e.to_string())?;

    let mut dirs = Vec::new();
    let mut files = Vec::new();
    let mut skipped = Vec::new();
    walk_dir(
        &canonical_root,
        root,
        &[],
        0,
        &mut dirs,
        &mut files,
        &mut skipped,
    )?;

    Ok(FolderUploadTree {
        root_name,
        canonical_root,
        dirs,
        files,
        skipped,
    })
}

fn walk_dir(
    canonical_root: &Path,
    dir: &Path,
    rel_dir: &[String],
    depth: usize,
    dirs: &mut Vec<Vec<String>>,
    files: &mut Vec<FolderUploadFile>,
    skipped: &mut Vec<String>,
) -> Result<(), String> {
    if depth > MAX_UPLOAD_DEPTH {
        return Err(format!("folder nesting exceeds {MAX_UPLOAD_DEPTH} levels"));
    }
    let canonical_dir = fs::canonicalize(dir).map_err(|e| e.to_string())?;
    if !canonical_dir.starts_with(canonical_root) {
        return Err("folder resolves outside the selected root".into());
    }
    let mut entries: Vec<_> = fs::read_dir(&canonical_dir)
        .map_err(|e| e.to_string())?
        .filter_map(|res| res.ok())
        .collect();
    entries.sort_by_key(|entry| entry.file_name());

    for entry in entries {
        let entry_path = entry.path();
        let display = entry.file_name().to_string_lossy().into_owned();
        if !valid_segment(&display) {
            skipped.push(display);
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&entry_path) else {
            skipped.push(display);
            continue;
        };
        if meta.file_type().is_symlink() {
            skipped.push(display);
            continue;
        }
        if meta.is_dir() {
            let mut next_rel = rel_dir.to_vec();
            next_rel.push(display);
            dirs.push(next_rel.clone());
            walk_dir(
                canonical_root,
                &entry_path,
                &next_rel,
                depth + 1,
                dirs,
                files,
                skipped,
            )?;
        } else if meta.is_file() {
            if files.len() >= MAX_UPLOAD_FILES {
                return Err(format!(
                    "folder contains more than {MAX_UPLOAD_FILES} files"
                ));
            }
            let Ok(canonical_file) = fs::canonicalize(&entry_path) else {
                skipped.push(display);
                continue;
            };
            if !canonical_file.starts_with(canonical_root) {
                skipped.push(display);
                continue;
            }
            let size = meta.len();
            if size == 0 || size > MAX_UPLOAD_FILE_BYTES {
                skipped.push(display);
                continue;
            }
            files.push(FolderUploadFile {
                rel_dir: rel_dir.to_vec(),
                name: display,
                path: canonical_file,
                size,
            });
        } else {
            skipped.push(display);
        }
    }
    Ok(())
}

/// Re-verifies that `path` is a regular non-symlink file inside `canonical_root` before reading.
pub fn read_folder_upload_file(canonical_root: &Path, path: &Path) -> Result<Vec<u8>, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| e.to_string())?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err("refused to read non-regular or symlinked file".into());
    }
    let canonical = fs::canonicalize(path).map_err(|e| e.to_string())?;
    if !canonical.starts_with(canonical_root) {
        return Err("refused to read file outside the selected folder".into());
    }
    if meta.len() == 0 || meta.len() > MAX_UPLOAD_FILE_BYTES {
        return Err("file is empty or exceeds size limit".into());
    }
    fs::read(&canonical).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collects_nested_folders_and_empty_subfolders() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("Docs");
        fs::create_dir_all(root.join("Sub/Empty")).unwrap();
        fs::write(root.join("top.txt"), b"hello").unwrap();
        fs::write(root.join("Sub/nested.txt"), b"world").unwrap();
        fs::write(root.join("empty.txt"), b"").unwrap();

        let tree = collect_folder_upload(&root).unwrap();
        assert_eq!(tree.root_name, "Docs");
        assert_eq!(
            tree.dirs,
            vec![
                vec!["Sub".to_owned()],
                vec!["Sub".to_owned(), "Empty".to_owned()],
            ]
        );
        assert_eq!(tree.files.len(), 2);
        assert_eq!(tree.files[0].rel_dir, vec!["Sub".to_owned()]);
        assert_eq!(tree.files[0].name, "nested.txt");
        assert_eq!(tree.files[1].rel_dir, Vec::<String>::new());
        assert_eq!(tree.files[1].name, "top.txt");
        assert_eq!(tree.skipped, vec!["empty.txt".to_owned()]);

        let bytes = read_folder_upload_file(&tree.canonical_root, &tree.files[0].path).unwrap();
        assert_eq!(bytes, b"world");
    }

    #[cfg(unix)]
    #[test]
    fn skips_symlinks_pointing_outside_selected_folder() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let outside = dir.path().join("secret.txt");
        fs::write(&outside, b"secret").unwrap();
        let outside_dir = dir.path().join("outside_dir");
        fs::create_dir_all(&outside_dir).unwrap();
        fs::write(outside_dir.join("leak.txt"), b"leak").unwrap();

        let root = dir.path().join("UploadRoot");
        fs::create_dir_all(&root).unwrap();
        fs::write(root.join("ok.txt"), b"ok").unwrap();
        symlink(&outside, root.join("link_file.txt")).unwrap();
        symlink(&outside_dir, root.join("link_dir")).unwrap();

        let tree = collect_folder_upload(&root).unwrap();
        assert_eq!(tree.files.len(), 1);
        assert_eq!(tree.files[0].name, "ok.txt");
        assert!(tree.dirs.is_empty());
        assert_eq!(
            tree.skipped,
            vec!["link_dir".to_owned(), "link_file.txt".to_owned()]
        );
        assert!(read_folder_upload_file(&tree.canonical_root, &outside).is_err());
    }
}
