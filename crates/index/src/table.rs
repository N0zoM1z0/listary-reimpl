//! Columnar file table.
//!
//! One entry per file or folder, struct-of-arrays so a scan touches only the
//! columns it needs (the mask column first, names only for survivors):
//!
//! | column     | type  | bytes/entry |
//! | ---------- | ----- | ----------: |
//! | `mask`     | u32   | 4           |
//! | `parent`   | u32   | 4           |
//! | `name_off` | u32   | 4           |
//! | `name_len` | u16   | 2           |
//! | `flags`    | u16   | 2           |
//! | `attrs`    | u32   | 4           |
//! | `mtime`    | u32   | 4           |
//! | `priority` | u8    | 1           |
//! | names      | UTF-8 | ~len        |
//!
//! ~25 bytes + name per entry, versus hundreds in a key-value store.
//! Roots (volumes, custom folders) are entries with `parent == NO_PARENT`
//! whose name is their full path (`C:`, `D:\Projects`).

use lr_core::{FileAttributes, Priority};
use lr_matcher::mask::name_mask;

pub type EntryId = u32;
pub const NO_PARENT: EntryId = u32::MAX;

/// Entry flag bits (`flags` column).
pub mod flag {
    pub const DIR: u16 = 1 << 0;
    pub const ASCII: u16 = 1 << 1;
    pub const ROOT: u16 = 1 << 2;
    pub const DELETED: u16 = 1 << 3;
}

/// Path separator used when joining entry names.
#[cfg(windows)]
pub const SEP: char = '\\';
#[cfg(not(windows))]
pub const SEP: char = '/';

#[derive(Default, Clone)]
pub struct FileTable {
    pub(crate) mask: Vec<u32>,
    pub(crate) parent: Vec<EntryId>,
    pub(crate) name_off: Vec<u32>,
    pub(crate) name_len: Vec<u16>,
    pub(crate) flags: Vec<u16>,
    pub(crate) attrs: Vec<u32>,
    pub(crate) mtime: Vec<u32>,
    pub(crate) priority: Vec<u8>,
    pub(crate) names: Vec<u8>,
    pub(crate) free: Vec<EntryId>,
    /// Bytes of `names` no longer referenced (renames, deletions).
    pub(crate) dead_name_bytes: usize,
}

/// One entry as plain data.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EntryInfo<'a> {
    pub name: &'a str,
    pub parent: EntryId,
    pub attrs: FileAttributes,
    pub mtime: u32,
    pub is_dir: bool,
    pub priority: Priority,
}

/// Make room for `extra` more items in steps of 1/16 of the column (at
/// least 4096) instead of `Vec`'s doubling: a loaded snapshot's columns are
/// exactly full, and the first file created after start would otherwise
/// double every column — ~25 MB of commit for a million entries, ~50 MB
/// once the name bytes double too. Still geometric, so building stays
/// amortised O(1).
fn grow<T>(v: &mut Vec<T>, extra: usize) {
    if v.len() + extra > v.capacity() {
        v.reserve_exact((v.capacity() / 16).max(4096).max(extra));
    }
}

impl FileTable {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_capacity(entries: usize, name_bytes: usize) -> Self {
        FileTable {
            mask: Vec::with_capacity(entries),
            parent: Vec::with_capacity(entries),
            name_off: Vec::with_capacity(entries),
            name_len: Vec::with_capacity(entries),
            flags: Vec::with_capacity(entries),
            attrs: Vec::with_capacity(entries),
            mtime: Vec::with_capacity(entries),
            priority: Vec::with_capacity(entries),
            names: Vec::with_capacity(name_bytes),
            ..Default::default()
        }
    }

    /// Slots in the table (live + deleted).
    #[inline]
    pub fn slots(&self) -> usize {
        self.mask.len()
    }

    /// Live entries.
    pub fn len(&self) -> usize {
        self.slots() - self.free.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Add a root entry (volume or indexed folder); `path` is its full path.
    pub fn add_root(&mut self, path: &str, mtime: u32) -> EntryId {
        let path = path.trim_end_matches(['\\', '/']);
        self.insert(NO_PARENT, path, FileAttributes(FileAttributes::DIRECTORY), mtime, flag::ROOT)
    }

    /// Add a child entry.
    pub fn push(&mut self, parent: EntryId, name: &str, attrs: FileAttributes, mtime: u32) -> EntryId {
        debug_assert!(parent == NO_PARENT || (parent as usize) < self.slots());
        self.insert(parent, name, attrs, mtime, 0)
    }

    fn insert(&mut self, parent: EntryId, name: &str, attrs: FileAttributes, mtime: u32, extra: u16) -> EntryId {
        let name = truncate_name(name);
        let off = self.names.len() as u32;
        grow(&mut self.names, name.len());
        self.names.extend_from_slice(name.as_bytes());
        let mut flags = extra;
        if attrs.is_dir() {
            flags |= flag::DIR;
        }
        if name.is_ascii() {
            flags |= flag::ASCII;
        }
        let mask = name_mask(name);
        if let Some(id) = self.free.pop() {
            let i = id as usize;
            self.mask[i] = mask;
            self.parent[i] = parent;
            self.name_off[i] = off;
            self.name_len[i] = name.len() as u16;
            self.flags[i] = flags;
            self.attrs[i] = attrs.0;
            self.mtime[i] = mtime;
            self.priority[i] = Priority::Normal as u8;
            id
        } else {
            let id = self.slots() as EntryId;
            grow(&mut self.mask, 1);
            grow(&mut self.parent, 1);
            grow(&mut self.name_off, 1);
            grow(&mut self.name_len, 1);
            grow(&mut self.flags, 1);
            grow(&mut self.attrs, 1);
            grow(&mut self.mtime, 1);
            grow(&mut self.priority, 1);
            self.mask.push(mask);
            self.parent.push(parent);
            self.name_off.push(off);
            self.name_len.push(name.len() as u16);
            self.flags.push(flags);
            self.attrs.push(attrs.0);
            self.mtime.push(mtime);
            self.priority.push(Priority::Normal as u8);
            id
        }
    }

    /// Delete an entry. Children must be removed by the caller (indexers
    /// receive per-entry deletions from the change journal).
    pub fn remove(&mut self, id: EntryId) {
        let i = id as usize;
        if self.flags[i] & flag::DELETED != 0 {
            return;
        }
        self.dead_name_bytes += self.name_len[i] as usize;
        self.flags[i] = flag::DELETED;
        // An empty mask fails every non-empty query's prefilter; scans still
        // check `DELETED` for the match-all (empty) query.
        self.mask[i] = 0;
        self.parent[i] = NO_PARENT;
        self.name_len[i] = 0;
        self.free.push(id);
    }

    /// Rename and/or move an entry.
    pub fn rename(&mut self, id: EntryId, new_parent: EntryId, new_name: &str) {
        let i = id as usize;
        let new_name = truncate_name(new_name);
        if self.name(id) != new_name {
            self.dead_name_bytes += self.name_len[i] as usize;
            self.name_off[i] = self.names.len() as u32;
            grow(&mut self.names, new_name.len());
            self.names.extend_from_slice(new_name.as_bytes());
            self.name_len[i] = new_name.len() as u16;
            self.mask[i] = name_mask(new_name);
            self.flags[i] = (self.flags[i] & !flag::ASCII) | if new_name.is_ascii() { flag::ASCII } else { 0 };
        }
        self.parent[i] = new_parent;
    }

    /// Re-parent an entry without touching its name.
    pub fn set_parent(&mut self, id: EntryId, parent: EntryId) {
        self.parent[id as usize] = parent;
    }

    /// Live children of `dir` (linear scan of the parent column).
    pub fn children(&self, dir: EntryId) -> Vec<EntryId> {
        self.parent
            .iter()
            .enumerate()
            .filter(|&(i, &p)| p == dir && self.flags[i] & flag::DELETED == 0)
            .map(|(i, _)| i as EntryId)
            .collect()
    }

    /// Child of `dir` named `name` (case-insensitive), if any.
    pub fn child(&self, dir: EntryId, name: &str) -> Option<EntryId> {
        self.parent
            .iter()
            .enumerate()
            .find(|&(i, &p)| p == dir && self.flags[i] & flag::DELETED == 0 && eq_name(self.name(i as EntryId), name))
            .map(|(i, _)| i as EntryId)
    }

    pub fn set_meta(&mut self, id: EntryId, attrs: FileAttributes, mtime: u32) {
        let i = id as usize;
        self.attrs[i] = attrs.0;
        self.mtime[i] = mtime;
        let dir = if attrs.is_dir() { flag::DIR } else { 0 };
        self.flags[i] = (self.flags[i] & !flag::DIR) | dir;
    }

    #[inline]
    pub fn is_live(&self, id: EntryId) -> bool {
        self.flags[id as usize] & flag::DELETED == 0
    }

    #[inline]
    pub fn name(&self, id: EntryId) -> &str {
        let i = id as usize;
        let off = self.name_off[i] as usize;
        let bytes = &self.names[off..off + self.name_len[i] as usize];
        // SAFETY: only `&str` slices are ever appended to `names`, and every
        // (offset, len) pair points at the start/end of one such slice.
        unsafe { std::str::from_utf8_unchecked(bytes) }
    }

    #[inline]
    pub fn parent(&self, id: EntryId) -> EntryId {
        self.parent[id as usize]
    }

    #[inline]
    pub fn mask(&self, id: EntryId) -> u32 {
        self.mask[id as usize]
    }

    #[inline]
    pub fn masks(&self) -> &[u32] {
        &self.mask
    }

    #[inline]
    pub fn flags(&self, id: EntryId) -> u16 {
        self.flags[id as usize]
    }

    #[inline]
    pub fn is_dir(&self, id: EntryId) -> bool {
        self.flags[id as usize] & flag::DIR != 0
    }

    #[inline]
    pub fn is_root(&self, id: EntryId) -> bool {
        self.flags[id as usize] & flag::ROOT != 0
    }

    #[inline]
    pub fn attrs(&self, id: EntryId) -> FileAttributes {
        FileAttributes(self.attrs[id as usize])
    }

    #[inline]
    pub fn mtime(&self, id: EntryId) -> u32 {
        self.mtime[id as usize]
    }

    #[inline]
    pub fn priority(&self, id: EntryId) -> Priority {
        Priority::from_u8(self.priority[id as usize]).unwrap_or_default()
    }

    pub fn set_priority(&mut self, id: EntryId, p: Priority) {
        self.priority[id as usize] = p as u8;
    }

    pub fn info(&self, id: EntryId) -> EntryInfo<'_> {
        EntryInfo {
            name: self.name(id),
            parent: self.parent(id),
            attrs: self.attrs(id),
            mtime: self.mtime(id),
            is_dir: self.is_dir(id),
            priority: self.priority(id),
        }
    }

    /// Ids of live entries.
    pub fn live_ids(&self) -> impl Iterator<Item = EntryId> + '_ {
        (0..self.slots() as EntryId).filter(|&id| self.is_live(id))
    }

    /// Root entries.
    pub fn roots(&self) -> impl Iterator<Item = EntryId> + '_ {
        self.live_ids().filter(|&id| self.is_root(id))
    }

    /// Full path of an entry.
    pub fn path(&self, id: EntryId) -> String {
        let mut s = String::new();
        self.path_into(id, &mut s);
        s
    }

    /// Write the full path of `id` into `out` (cleared first).
    pub fn path_into(&self, id: EntryId, out: &mut String) {
        out.clear();
        let mut chain = [0 as EntryId; 128];
        let mut depth = 0;
        let mut cur = id;
        while cur != NO_PARENT && depth < chain.len() {
            chain[depth] = cur;
            depth += 1;
            cur = self.parent(cur);
        }
        for (i, &e) in chain[..depth].iter().rev().enumerate() {
            if i > 0 {
                out.push(SEP);
            }
            out.push_str(self.name(e));
        }
    }

    /// Path of the folder containing `id` (empty for roots).
    pub fn parent_path(&self, id: EntryId) -> String {
        match self.parent(id) {
            NO_PARENT => String::new(),
            p => self.path(p),
        }
    }

    /// Whether `ancestor` is `id` or one of its ancestors.
    #[inline]
    pub fn is_within(&self, id: EntryId, ancestor: EntryId) -> bool {
        let mut cur = id;
        let mut guard = 0;
        while cur != NO_PARENT && guard < 128 {
            if cur == ancestor {
                return true;
            }
            cur = self.parent(cur);
            guard += 1;
        }
        false
    }

    /// Resolve a full path to an entry (case-insensitive, linear in the
    /// number of entries: meant for rule setup, not per-keystroke work).
    pub fn find_path(&self, path: &str) -> Option<EntryId> {
        let path = path.trim_end_matches(['\\', '/']);
        let root = self.roots().filter(|&r| starts_with_path(path, self.name(r))).max_by_key(|&r| self.name(r).len())?;
        let rest = path[self.name(root).len()..].trim_start_matches(['\\', '/']);
        let mut cur = root;
        for comp in rest.split(['\\', '/']).filter(|c| !c.is_empty()) {
            cur = self.child(cur, comp)?;
        }
        Some(cur)
    }

    /// Heap bytes held by the table.
    pub fn memory_bytes(&self) -> usize {
        self.mask.capacity() * 4
            + self.parent.capacity() * 4
            + self.name_off.capacity() * 4
            + self.name_len.capacity() * 2
            + self.flags.capacity() * 2
            + self.attrs.capacity() * 4
            + self.mtime.capacity() * 4
            + self.priority.capacity()
            + self.names.capacity()
            + self.free.capacity() * 4
    }

    /// Recompute the prefilter masks (all entries, or only non-ASCII names,
    /// whose masks depend on the pinyin table).
    pub fn recompute_masks(&mut self, include_ascii: bool) {
        for i in 0..self.slots() {
            let f = self.flags[i];
            if f & flag::DELETED != 0 || (!include_ascii && f & flag::ASCII != 0) {
                continue;
            }
            self.mask[i] = name_mask(self.name(i as EntryId));
        }
    }

    /// Rewrite the name arena without dead bytes when it pays off.
    pub fn compact_names(&mut self) {
        if self.dead_name_bytes < self.names.len() / 4 {
            return;
        }
        let mut names = Vec::with_capacity(self.names.len() - self.dead_name_bytes);
        for i in 0..self.slots() {
            let off = self.name_off[i] as usize;
            let len = self.name_len[i] as usize;
            self.name_off[i] = names.len() as u32;
            names.extend_from_slice(&self.names[off..off + len]);
        }
        self.names = names;
        self.dead_name_bytes = 0;
    }

    /// Release excess capacity after a bulk build.
    pub fn shrink_to_fit(&mut self) {
        self.mask.shrink_to_fit();
        self.parent.shrink_to_fit();
        self.name_off.shrink_to_fit();
        self.name_len.shrink_to_fit();
        self.flags.shrink_to_fit();
        self.attrs.shrink_to_fit();
        self.mtime.shrink_to_fit();
        self.priority.shrink_to_fit();
        self.names.shrink_to_fit();
        self.free.shrink_to_fit();
    }
}

/// Windows file names compare case-insensitively.
fn eq_name(a: &str, b: &str) -> bool {
    a.len() == b.len() && (a.eq_ignore_ascii_case(b) || a.to_lowercase() == b.to_lowercase())
}

fn starts_with_path(path: &str, prefix: &str) -> bool {
    path.len() >= prefix.len()
        && path.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
        && (path.len() == prefix.len() || matches!(path.as_bytes()[prefix.len()], b'\\' | b'/'))
}

/// Names longer than `u16::MAX` bytes cannot exist on NTFS; clamp anyway.
fn truncate_name(name: &str) -> &str {
    if name.len() <= u16::MAX as usize {
        return name;
    }
    let mut end = u16::MAX as usize;
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> (FileTable, EntryId, EntryId, EntryId) {
        let mut t = FileTable::new();
        let root = t.add_root("C:", 0);
        let users = t.push(root, "Users", FileAttributes(FileAttributes::DIRECTORY), 1);
        let file = t.push(users, "报告.docx", FileAttributes(FileAttributes::ARCHIVE), 2);
        (t, root, users, file)
    }

    #[test]
    fn paths_and_lookup() {
        let (t, root, users, file) = sample();
        assert_eq!(t.path(file), format!("C:{SEP}Users{SEP}报告.docx"));
        assert_eq!(t.find_path("c:\\users"), Some(users));
        assert_eq!(t.find_path("C:/Users/报告.docx"), Some(file));
        assert!(t.is_within(file, root));
        assert!(!t.is_within(users, file));
        assert!(t.is_dir(users) && !t.is_dir(file));
        assert_eq!(t.flags(file) & flag::ASCII, 0);
    }

    #[test]
    fn remove_rename_reuse() {
        let (mut t, root, users, file) = sample();
        t.rename(file, root, "moved.txt");
        assert_eq!(t.path(file), format!("C:{SEP}moved.txt"));
        t.remove(users);
        assert_eq!(t.len(), 2);
        let again = t.push(root, "Again", FileAttributes(FileAttributes::DIRECTORY), 3);
        assert_eq!(again, users, "freed slot is reused");
        t.compact_names();
        assert_eq!(t.name(file), "moved.txt");
        assert_eq!(t.name(again), "Again");
    }
}
