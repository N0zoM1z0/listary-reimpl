//! Priority rules (the reference engine's `PriorityRules`).
//!
//! Each entry gets one [`Priority`]; `Ignored` entries never match and
//! `Low` entries only match when a search asks for low-priority files.
//!
//! Evaluation order (most specific first; the first rule kind that applies
//! decides):
//! 1. folder rules — the deepest rule folder containing the entry
//! 2. file-name regex rules (first match, respecting files/folders flags)
//! 3. extension rules (files only, case-insensitive)
//! 4. attribute rules (first rule whose attribute bit is set)
//! 5. otherwise `Normal`

use crate::table::{EntryId, FileTable, NO_PARENT};
use lr_core::Priority;

#[derive(Clone, Debug)]
pub struct FolderRule {
    pub folder: String,
    pub priority: Priority,
}

#[derive(Clone, Debug)]
pub struct AttributeRule {
    pub attribute: u32,
    pub priority: Priority,
}

#[derive(Clone, Debug)]
pub struct NameRegexRule {
    pub regex: regex::Regex,
    pub apply_to_folders: bool,
    pub apply_to_files: bool,
    pub priority: Priority,
}

#[derive(Clone, Debug)]
pub struct ExtensionRule {
    /// Without the dot, e.g. `tmp`.
    pub extension: String,
    pub priority: Priority,
}

#[derive(Clone, Debug, Default)]
pub struct PriorityRules {
    pub folders: Vec<FolderRule>,
    pub attributes: Vec<AttributeRule>,
    pub name_regexes: Vec<NameRegexRule>,
    pub extensions: Vec<ExtensionRule>,
}

const UNKNOWN: u8 = 0xFF;
const NONE: u8 = 0xFE;

impl PriorityRules {
    pub fn is_empty(&self) -> bool {
        self.folders.is_empty() && self.attributes.is_empty() && self.name_regexes.is_empty() && self.extensions.is_empty()
    }

    /// Recompute the priority column of `table`.
    pub fn apply(&self, table: &mut FileTable) {
        let n = table.slots();
        // Folder rule inherited by each entry (NONE = no rule above it).
        let mut folder = vec![UNKNOWN; n];
        for rule in &self.folders {
            if let Some(id) = table.find_path(&rule.folder) {
                // The rule folder itself carries the rule (users ignore
                // `node_modules` *and* its contents).
                folder[id as usize] = rule.priority as u8;
            }
        }
        // Every other entry inherits from its nearest ancestor with a known
        // value, so the deepest rule folder wins.
        let mut chain: Vec<EntryId> = Vec::with_capacity(64);
        for id in 0..n as EntryId {
            if folder[id as usize] != UNKNOWN {
                continue;
            }
            chain.clear();
            let mut cur = id;
            let mut inherited = NONE;
            while cur != NO_PARENT && chain.len() < 128 {
                let v = folder[cur as usize];
                if v != UNKNOWN {
                    inherited = v;
                    break;
                }
                chain.push(cur);
                cur = table.parent(cur);
            }
            for &c in &chain {
                folder[c as usize] = inherited;
            }
        }
        for id in 0..n as EntryId {
            if !table.is_live(id) {
                continue;
            }
            let p = if folder[id as usize] < NONE {
                Priority::from_u8(folder[id as usize]).unwrap_or_default()
            } else {
                self.entry_priority(table, id)
            };
            table.set_priority(id, p);
        }
    }

    fn entry_priority(&self, table: &FileTable, id: EntryId) -> Priority {
        let name = table.name(id);
        let is_dir = table.is_dir(id);
        for r in &self.name_regexes {
            if (if is_dir { r.apply_to_folders } else { r.apply_to_files }) && r.regex.is_match(name) {
                return r.priority;
            }
        }
        if !is_dir {
            if let Some((_, ext)) = name.rsplit_once('.') {
                if let Some(r) = self.extensions.iter().find(|r| r.extension.eq_ignore_ascii_case(ext)) {
                    return r.priority;
                }
            }
        }
        let attrs = table.attrs(id);
        if let Some(r) = self.attributes.iter().find(|r| attrs.intersects(r.attribute)) {
            return r.priority;
        }
        Priority::Normal
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lr_core::FileAttributes;

    #[test]
    fn rules_apply_in_order() {
        let dir = FileAttributes(FileAttributes::DIRECTORY);
        let file = FileAttributes(FileAttributes::ARCHIVE);
        let mut t = FileTable::new();
        let root = t.add_root("C:", 0);
        let proj = t.push(root, "proj", dir, 0);
        let nm = t.push(proj, "node_modules", dir, 0);
        let deep = t.push(nm, "index.js", file, 0);
        let tmp = t.push(proj, "build.tmp", file, 0);
        let hidden = t.push(proj, "secret.txt", FileAttributes(FileAttributes::HIDDEN), 0);
        let normal = t.push(proj, "main.rs", file, 0);
        let rules = PriorityRules {
            folders: vec![FolderRule { folder: "C:\\proj\\node_modules".into(), priority: Priority::Ignored }],
            attributes: vec![AttributeRule { attribute: FileAttributes::HIDDEN, priority: Priority::Low }],
            extensions: vec![ExtensionRule { extension: "TMP".into(), priority: Priority::Low }],
            name_regexes: vec![NameRegexRule {
                regex: regex::Regex::new("^main\\.").unwrap(),
                apply_to_folders: false,
                apply_to_files: true,
                priority: Priority::High,
            }],
        };
        rules.apply(&mut t);
        assert_eq!(t.priority(nm), Priority::Ignored);
        assert_eq!(t.priority(deep), Priority::Ignored);
        assert_eq!(t.priority(tmp), Priority::Low);
        assert_eq!(t.priority(hidden), Priority::Low);
        assert_eq!(t.priority(normal), Priority::High);
        assert_eq!(t.priority(proj), Priority::Normal);
    }
}
