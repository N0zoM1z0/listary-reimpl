//! Portable recursive folder scanner (custom folder indexes, non-NTFS
//! volumes, and every non-Windows test host).
//!
//! Single-threaded on purpose: it is I/O bound, and NTFS volumes use the
//! much faster MFT reader instead. Symlinks/junctions are recorded but not
//! followed.

use crate::table::{EntryId, FileTable};
use lr_core::FileAttributes;
use lr_core::time::system_time_to_unix;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default)]
pub struct ScanOptions {
    /// Folder names to skip entirely (case-insensitive), e.g. `.git`.
    pub skip_dirs: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScanStats {
    pub files: u64,
    pub dirs: u64,
    /// Directories that could not be read (permissions, races).
    pub errors: u64,
}

/// Index everything below `root` into `table` under a new root entry.
pub fn scan_folder(table: &mut FileTable, root: &Path, opts: &ScanOptions) -> std::io::Result<(EntryId, ScanStats)> {
    let meta = fs::metadata(root)?;
    let root_str = root.to_string_lossy();
    let root_id = table.add_root(&root_str, meta.modified().map(system_time_to_unix).unwrap_or(0));
    let mut stats = ScanStats::default();
    let mut stack: Vec<(EntryId, PathBuf)> = vec![(root_id, root.to_path_buf())];

    while let Some((dir_id, dir_path)) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir_path) else {
            stats.errors += 1;
            continue;
        };
        for entry in rd.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            let Ok(ft) = entry.file_type() else { continue };
            let md = entry.metadata().ok();
            let mtime = md.as_ref().and_then(|m| m.modified().ok()).map(system_time_to_unix).unwrap_or(0);
            let attrs = attributes(&name, ft, md.as_ref());
            let id = table.push(dir_id, &name, attrs, mtime);
            if ft.is_dir() && !ft.is_symlink() {
                stats.dirs += 1;
                if !opts.skip_dirs.iter().any(|s| s.eq_ignore_ascii_case(&name)) {
                    stack.push((id, entry.path()));
                }
            } else {
                stats.files += 1;
            }
        }
    }
    Ok((root_id, stats))
}

#[cfg(windows)]
fn attributes(_name: &str, ft: fs::FileType, md: Option<&fs::Metadata>) -> FileAttributes {
    use std::os::windows::fs::MetadataExt;
    match md {
        Some(m) => FileAttributes(m.file_attributes()),
        None if ft.is_dir() => FileAttributes(FileAttributes::DIRECTORY),
        None => FileAttributes(FileAttributes::ARCHIVE),
    }
}

#[cfg(not(windows))]
fn attributes(name: &str, ft: fs::FileType, _md: Option<&fs::Metadata>) -> FileAttributes {
    let mut a = if ft.is_dir() { FileAttributes::DIRECTORY } else { FileAttributes::ARCHIVE };
    if name.starts_with('.') {
        a |= FileAttributes::HIDDEN;
    }
    if ft.is_symlink() {
        a |= FileAttributes::REPARSE_POINT;
    }
    FileAttributes(a)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_tree() {
        let dir = std::env::temp_dir().join(format!("lr-scan-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("a/b")).unwrap();
        fs::create_dir_all(dir.join(".git/objects")).unwrap();
        fs::write(dir.join("a/b/hello.txt"), b"x").unwrap();
        fs::write(dir.join("中文.md"), b"x").unwrap();

        let mut t = FileTable::new();
        let opts = ScanOptions { skip_dirs: vec![".git".into()] };
        let (root, stats) = scan_folder(&mut t, &dir, &opts).unwrap();
        assert_eq!(stats, ScanStats { files: 2, dirs: 3, errors: 0 });
        let hello = t.find_path(&dir.join("a/b/hello.txt").to_string_lossy()).unwrap();
        assert!(t.is_within(hello, root));
        assert!(t.attrs(t.find_path(&dir.join(".git").to_string_lossy()).unwrap()).is_dir());
        fs::remove_dir_all(&dir).unwrap();
    }
}
