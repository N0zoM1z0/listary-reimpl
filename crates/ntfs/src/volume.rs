//! An NTFS volume inside a [`FileTable`]: initial build from the MFT, live
//! updates from the USN journal, and the resume state persisted next to the
//! index snapshot.

use crate::mft::{MftEntry, ROOT_RECORD, is_user_visible};
use crate::usn::{self, UsnRecord};
use lr_core::FileAttributes;
use lr_core::time::filetime_to_unix;
use lr_index::{EntryId, FileTable, NO_PARENT};
use std::io::{self, Read, Write};
use std::path::Path;

const NONE: EntryId = u32::MAX;

/// Per-volume bookkeeping: MFT record number → table entry, plus the USN
/// cursor to resume from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VolumeIndex {
    /// Root path as shown in results, e.g. `C:`.
    pub root_path: String,
    pub root: EntryId,
    map: Vec<EntryId>,
    pub journal_id: u64,
    pub next_usn: i64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ApplyStats {
    pub created: u32,
    pub deleted: u32,
    pub renamed: u32,
    pub updated: u32,
}

impl VolumeIndex {
    /// Insert every user-visible MFT entry under a new root `root_path`.
    /// Entries whose parent is unknown (orphans, metadata) are dropped.
    pub fn build(table: &mut FileTable, root_path: &str, entries: impl IntoIterator<Item = MftEntry>) -> VolumeIndex {
        let mut b = VolumeBuilder::new(table, root_path);
        for e in entries {
            b.add(e);
        }
        b.finish()
    }

    #[inline]
    pub fn get(&self, record: u64) -> Option<EntryId> {
        self.map.get(record as usize).copied().filter(|&e| e != NONE)
    }

    fn set(&mut self, record: u64, id: EntryId) {
        let i = record as usize;
        if i >= self.map.len() {
            self.map.resize(i + 1, NONE);
        }
        self.map[i] = id;
    }

    fn clear(&mut self, record: u64) {
        if let Some(slot) = self.map.get_mut(record as usize) {
            *slot = NONE;
        }
    }

    /// Entries tracked for this volume (the root included).
    pub fn len(&self) -> usize {
        self.map.iter().filter(|&&e| e != NONE).count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Apply one journal record. Deletions of directories arrive after the
    /// deletions of their children, creations of parents before children.
    pub fn apply(&mut self, table: &mut FileTable, r: &UsnRecord, stats: &mut ApplyStats) {
        if r.usn >= self.next_usn {
            self.next_usn = r.usn + 1;
        }
        if r.record < crate::mft::FIRST_USER_RECORD && r.record != ROOT_RECORD {
            return;
        }
        let mtime = filetime_to_unix(r.timestamp);
        if r.reason & usn::REASON_FILE_DELETE != 0 {
            if let Some(id) = self.get(r.record) {
                if id != self.root {
                    table.remove(id);
                    stats.deleted += 1;
                }
                self.clear(r.record);
            }
            return;
        }
        let Some(parent) = self.get(r.parent) else { return };
        if r.reason & usn::REASON_RENAME_OLD_NAME != 0 && r.reason & usn::REASON_RENAME_NEW_NAME == 0 {
            return; // the matching NEW_NAME record carries the destination
        }
        match self.get(r.record) {
            Some(id) => {
                if r.reason & usn::REASON_RENAME_NEW_NAME != 0 {
                    table.rename(id, parent, &r.name);
                    stats.renamed += 1;
                }
                table.set_meta(id, FileAttributes(r.attributes), mtime);
                stats.updated += 1;
            }
            None if r.reason & (usn::REASON_FILE_CREATE | usn::REASON_RENAME_NEW_NAME) != 0 => {
                let id = table.push(parent, &r.name, FileAttributes(r.attributes), mtime);
                self.set(r.record, id);
                stats.created += 1;
            }
            None => {}
        }
    }

    // ---- persistence (`<snapshot>.<letter>.lrvol`) ----

    pub fn save(&self, path: &Path) -> io::Result<()> {
        let tmp = path.with_extension("tmp");
        {
            let mut w = io::BufWriter::new(std::fs::File::create(&tmp)?);
            w.write_all(b"LRVS")?;
            w.write_all(&1u32.to_le_bytes())?;
            w.write_all(&(self.root_path.len() as u32).to_le_bytes())?;
            w.write_all(self.root_path.as_bytes())?;
            w.write_all(&self.root.to_le_bytes())?;
            w.write_all(&self.journal_id.to_le_bytes())?;
            w.write_all(&self.next_usn.to_le_bytes())?;
            w.write_all(&(self.map.len() as u64).to_le_bytes())?;
            for &e in &self.map {
                w.write_all(&e.to_le_bytes())?;
            }
            w.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        }
        std::fs::rename(tmp, path)
    }

    pub fn load(path: &Path) -> io::Result<VolumeIndex> {
        let mut r = io::BufReader::new(std::fs::File::open(path)?);
        let mut b4 = [0u8; 4];
        let mut b8 = [0u8; 8];
        r.read_exact(&mut b4)?;
        if &b4 != b"LRVS" {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "not a volume state file"));
        }
        r.read_exact(&mut b4)?;
        if u32::from_le_bytes(b4) != 1 {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "unsupported volume state version"));
        }
        r.read_exact(&mut b4)?;
        let mut name = vec![0u8; u32::from_le_bytes(b4) as usize];
        r.read_exact(&mut name)?;
        let root_path = String::from_utf8(name).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        r.read_exact(&mut b4)?;
        let root = u32::from_le_bytes(b4);
        r.read_exact(&mut b8)?;
        let journal_id = u64::from_le_bytes(b8);
        r.read_exact(&mut b8)?;
        let next_usn = i64::from_le_bytes(b8);
        r.read_exact(&mut b8)?;
        let n = u64::from_le_bytes(b8) as usize;
        let mut map = vec![0u32; n];
        let mut raw = vec![0u8; n * 4];
        r.read_exact(&mut raw)?;
        for (i, c) in raw.chunks_exact(4).enumerate() {
            map[i] = u32::from_le_bytes(c.try_into().unwrap());
        }
        Ok(VolumeIndex { root_path, root, map, journal_id, next_usn })
    }
}

/// Streaming construction of a [`VolumeIndex`] (feed it from
/// [`crate::mft::MftReader::for_each`] without buffering the volume).
pub struct VolumeBuilder<'a> {
    table: &'a mut FileTable,
    vi: VolumeIndex,
    pending: Vec<(EntryId, u64)>,
}

impl<'a> VolumeBuilder<'a> {
    pub fn new(table: &'a mut FileTable, root_path: &str) -> Self {
        let root = table.add_root(root_path, 0);
        let mut vi = VolumeIndex { root_path: root_path.trim_end_matches(['\\', '/']).to_string(), root, ..Default::default() };
        vi.set(ROOT_RECORD, root);
        VolumeBuilder { table, vi, pending: Vec::new() }
    }

    pub fn add(&mut self, e: MftEntry) {
        if !is_user_visible(&e) {
            return;
        }
        if e.record == ROOT_RECORD {
            let root = self.vi.root;
            self.table.set_meta(root, FileAttributes(e.attributes | FileAttributes::DIRECTORY), filetime_to_unix(e.modified));
            return;
        }
        let id = self.table.push(NO_PARENT, &e.name, FileAttributes(e.attributes), filetime_to_unix(e.modified));
        self.vi.set(e.record, id);
        self.pending.push((id, e.parent));
    }

    pub fn finish(mut self) -> VolumeIndex {
        let table = self.table;
        let vi = &mut self.vi;
        let root = vi.root;
        for (id, parent_record) in std::mem::take(&mut self.pending) {
            match vi.get(parent_record) {
                Some(p) if p != id => table.set_parent(id, p),
                _ => table.remove(id),
            }
        }
        // Entries below dropped ones are unreachable from the root: drop them.
        let mut changed = true;
        while changed {
            changed = false;
            for i in 0..vi.map.len() {
                let id = vi.map[i];
                if id == NONE || id == root {
                    continue;
                }
                let p = table.parent(id);
                if !table.is_live(id) || p == NO_PARENT || !table.is_live(p) {
                    if table.is_live(id) {
                        table.remove(id);
                    }
                    vi.map[i] = NONE;
                    changed = true;
                }
            }
        }
        vi.map.shrink_to_fit();
        table.shrink_to_fit();
        self.vi
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::usn::*;

    fn entry(record: u64, parent: u64, name: &str, dir: bool) -> MftEntry {
        MftEntry { record, parent, name: name.into(), attributes: if dir { 0x10 } else { 0x20 }, modified: 0 }
    }

    #[test]
    fn build_and_apply() {
        let mut t = FileTable::new();
        let entries = vec![
            entry(5, 5, ".", true),
            entry(3, 5, "$Volume", false),
            entry(40, 5, "Users", true),
            entry(41, 40, "report.docx", false),
            entry(42, 999, "orphan.txt", false),
        ];
        let mut vi = VolumeIndex::build(&mut t, "C:", entries);
        assert_eq!(t.len(), 3); // root, Users, report.docx
        let sep = lr_index::SEP;
        assert_eq!(t.path(vi.get(41).unwrap()), format!("C:{sep}Users{sep}report.docx"));

        let mut st = ApplyStats::default();
        let rec = |record, parent, reason, name: &str| UsnRecord { record, parent, usn: 10, timestamp: 0, reason, attributes: 0x20, name: name.into() };
        vi.apply(&mut t, &rec(50, 40, REASON_FILE_CREATE, "新建.txt"), &mut st);
        vi.apply(&mut t, &rec(41, 40, REASON_RENAME_OLD_NAME, "report.docx"), &mut st);
        vi.apply(&mut t, &rec(41, 5, REASON_RENAME_NEW_NAME, "final.docx"), &mut st);
        vi.apply(&mut t, &rec(50, 40, REASON_FILE_DELETE, "新建.txt"), &mut st);
        assert_eq!((st.created, st.renamed, st.deleted), (1, 1, 1));
        assert_eq!(t.path(vi.get(41).unwrap()), format!("C:{sep}final.docx"));
        assert!(vi.get(50).is_none());
        assert_eq!(vi.next_usn, 11);

        let path = std::env::temp_dir().join(format!("lr-vol-{}.lrvol", std::process::id()));
        vi.save(&path).unwrap();
        assert_eq!(VolumeIndex::load(&path).unwrap(), vi);
        std::fs::remove_file(path).unwrap();
    }
}
