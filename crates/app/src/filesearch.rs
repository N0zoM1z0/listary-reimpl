//! The search window's query pipeline (portable part): the typed query
//! plus the sidebar's type / date filters, every match (no top-K cap), and
//! the column sorts. Rendering lives in `searchwin`.

use crate::items::{apply_filter, file_params, restrict_age};
use lr_index::{EntryId, FileTable};
use lr_matcher::MatcherKind;
use lr_search::{SearchParams, search_ex};
use lr_settings::{History, Settings};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortKey {
    /// Match quality plus usage history (the launcher's order).
    #[default]
    Score,
    Name,
    /// Containing folder, then name.
    Path,
    Modified,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct WindowQuery {
    pub text: String,
    /// Sidebar type filter: id of one of `Settings::search_filters`.
    pub filter: Option<String>,
    /// Sidebar age filter: modified within this many days.
    pub modified_days: Option<u32>,
    pub include_low_priority: bool,
    pub sort: SortKey,
    /// Score: best first when true. Others: Z→A / newest first when true.
    pub descending: bool,
}

impl WindowQuery {
    /// Nothing to show (the window displays its welcome tip).
    pub fn is_blank(&self) -> bool {
        self.text.trim().is_empty() && self.filter.is_none() && self.modified_days.is_none()
    }
}

#[derive(Debug, Default)]
#[cfg_attr(not(windows), allow(dead_code))]
pub struct WindowResults {
    /// Every match, in display order.
    pub ids: Vec<EntryId>,
    pub cancelled: bool,
}

/// Search parameters for a window query (`None` = blank query).
pub fn window_params(q: &WindowQuery, settings: &Settings, now: u64) -> Option<SearchParams> {
    if q.is_blank() {
        return None;
    }
    let mut params = file_params(&q.text, settings, now).unwrap_or_else(|| SearchParams {
        kind: if settings.search.fuzzy { MatcherKind::Fuzzy } else { MatcherKind::Keyword },
        ..Default::default()
    });
    params.max_results = 0;
    params.include_low_priority |= q.include_low_priority;
    if let Some(f) = q.filter.as_deref().and_then(|id| settings.search_filters.iter().find(|f| f.id == id)) {
        apply_filter(&mut params, f, now);
    }
    if let Some(days) = q.modified_days {
        restrict_age(&mut params, days, now);
    }
    Some(params)
}

/// Run `q` over `table` and sort every match.
pub fn run(table: &FileTable, settings: &Settings, history: &History, q: &WindowQuery, now: u64, threads: usize, cancel: &AtomicBool) -> WindowResults {
    let Some(params) = window_params(q, settings, now) else { return WindowResults::default() };
    let (outcome, _) = search_ex(table, &params, threads, Some(cancel), None, false);
    if outcome.cancelled {
        return WindowResults { ids: Vec::new(), cancelled: true };
    }
    let mut hits = outcome.hits;
    match q.sort {
        SortKey::Score => {
            // Hits arrive best first by match score; lift the ones the user
            // opened before, like the launcher does. The boost is computed per
            // history entry (a few thousand) instead of per hit.
            let boosts = history_boosts(table, history, &params.query, now);
            if settings.search.use_combined_score && !boosts.is_empty() {
                hits.sort_by_cached_key(|h| std::cmp::Reverse((h.score as i64 + (1 << 23)) << 32 | *boosts.get(&h.id).unwrap_or(&0) as i64));
            }
            if !q.descending {
                hits.reverse();
            }
            WindowResults { ids: hits.into_iter().map(|h| h.id).collect(), cancelled: false }
        }
        _ => {
            let mut ids: Vec<EntryId> = hits.into_iter().map(|h| h.id).collect();
            if cancel.load(Ordering::Relaxed) {
                return WindowResults { ids: Vec::new(), cancelled: true };
            }
            sort_ids(table, &mut ids, q.sort, q.descending);
            WindowResults { ids, cancelled: false }
        }
    }
}

/// Usage boost per entry for paths in the history.
fn history_boosts(table: &FileTable, history: &History, query: &str, now: u64) -> HashMap<EntryId, u32> {
    let mut out = HashMap::new();
    for p in &history.paths {
        if let Some(id) = table.find_path(&p.path) {
            let b = history.boost(&p.path, now).saturating_add(history.pick_boost(query, &p.path, now));
            if b > 0 {
                out.insert(id, b);
            }
        }
    }
    for p in history.picks.iter().filter(|p| p.query.eq_ignore_ascii_case(query)) {
        if let Some(id) = table.find_path(&p.target) {
            out.entry(id).or_insert_with(|| history.boost(&p.target, now).saturating_add(history.pick_boost(query, &p.target, now)));
        }
    }
    out
}

/// Sort ids by a column. Folders come before files for name / path sorts.
pub fn sort_ids(table: &FileTable, ids: &mut [EntryId], key: SortKey, descending: bool) {
    use std::cmp::Ordering as O;
    let dir_first = |a: EntryId, b: EntryId| table.is_dir(b).cmp(&table.is_dir(a));
    match key {
        SortKey::Score => {}
        SortKey::Name => {
            ids.sort_by_cached_key(|&id| (!table.is_dir(id), folded(table.name(id))));
            if descending {
                ids.reverse();
            }
        }
        SortKey::Path => {
            // One folded path string per distinct parent folder.
            let mut parents: HashMap<EntryId, String> = HashMap::new();
            for &id in ids.iter() {
                let p = table.parent(id);
                parents.entry(p).or_insert_with(|| folded(&table.path(p)));
            }
            ids.sort_by(|&a, &b| {
                let o = parents[&table.parent(a)].cmp(&parents[&table.parent(b)]).then_with(|| dir_first(a, b)).then_with(|| cmp_folded(table.name(a), table.name(b)));
                if descending { o.reverse() } else { o }
            });
        }
        SortKey::Modified => {
            ids.sort_by(|&a, &b| {
                let o = table.mtime(a).cmp(&table.mtime(b)).then(O::Equal);
                if descending { o.reverse() } else { o }
            });
        }
    }
}

fn folded(s: &str) -> String {
    if s.is_ascii() {
        s.to_ascii_lowercase()
    } else {
        s.chars().map(lr_matcher::fold::fold).collect()
    }
}

fn cmp_folded(a: &str, b: &str) -> std::cmp::Ordering {
    if a.is_ascii() && b.is_ascii() {
        return a.bytes().map(|c| c.to_ascii_lowercase()).cmp(b.bytes().map(|c| c.to_ascii_lowercase()));
    }
    a.chars().map(lr_matcher::fold::fold).cmp(b.chars().map(lr_matcher::fold::fold))
}

/// Human-readable size like Explorer: three significant digits, truncated,
/// 1024 based (`208 bytes`, `1.79 MB`, `14.0 MB`, `871 KB`).
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["KB", "MB", "GB", "TB", "PB"];
    if bytes < 1000 {
        return format!("{bytes} bytes");
    }
    let mut v = bytes as f64 / 1024.0;
    let mut u = 0;
    while v >= 1000.0 && u < UNITS.len() - 1 {
        v /= 1024.0;
        u += 1;
    }
    let trunc = |v: f64, d: i32| (v * 10f64.powi(d)).floor() / 10f64.powi(d);
    if v < 10.0 {
        format!("{:.2} {}", trunc(v, 2), UNITS[u])
    } else if v < 100.0 {
        format!("{:.1} {}", trunc(v, 1), UNITS[u])
    } else {
        format!("{:.0} {}", v.floor(), UNITS[u])
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lr_core::FileAttributes;

    fn table() -> FileTable {
        let mut t = FileTable::new();
        let r = t.add_root("C:", 0);
        let docs = t.push(r, "docs", FileAttributes(FileAttributes::DIRECTORY), 100);
        let pics = t.push(r, "pics", FileAttributes(FileAttributes::DIRECTORY), 100);
        t.push(docs, "Report 2026.docx", FileAttributes(FileAttributes::ARCHIVE), 1_000);
        t.push(docs, "report-old.txt", FileAttributes(FileAttributes::ARCHIVE), 500);
        t.push(pics, "report.png", FileAttributes(FileAttributes::ARCHIVE), 2_000);
        t.push(pics, "reports", FileAttributes(FileAttributes::DIRECTORY), 50);
        t
    }

    fn names(t: &FileTable, r: &WindowResults) -> Vec<String> {
        r.ids.iter().map(|&id| t.name(id).to_string()).collect()
    }

    #[test]
    fn blank_query_shows_nothing_but_filters_alone_list() {
        let t = table();
        let s = Settings::default();
        let h = History::default();
        let c = AtomicBool::new(false);
        let mut q = WindowQuery::default();
        assert!(run(&t, &s, &h, &q, 10_000, 1, &c).ids.is_empty());
        // "Pictures" alone lists every picture.
        q.filter = s.search_filters.iter().find(|f| f.keyword == "pic").map(|f| f.id.clone());
        assert_eq!(names(&t, &run(&t, &s, &h, &q, 10_000, 1, &c)), vec!["report.png"]);
    }

    #[test]
    fn sorts_and_filters() {
        let t = table();
        let s = Settings::default();
        let h = History::default();
        let c = AtomicBool::new(false);
        let mut q = WindowQuery { text: "report".into(), descending: false, sort: SortKey::Name, ..Default::default() };
        // Folders first, then case-insensitive names.
        assert_eq!(names(&t, &run(&t, &s, &h, &q, 10_000, 1, &c)), vec!["reports", "Report 2026.docx", "report-old.txt", "report.png"]);
        q.sort = SortKey::Modified;
        q.descending = true;
        assert_eq!(names(&t, &run(&t, &s, &h, &q, 10_000, 1, &c))[0], "report.png");
        q.sort = SortKey::Path;
        q.descending = false;
        assert_eq!(names(&t, &run(&t, &s, &h, &q, 10_000, 1, &c)), vec!["Report 2026.docx", "report-old.txt", "reports", "report.png"]);
        // Age filter: modified within 1 day of now = 86 400 + 1 500.
        q.modified_days = Some(1);
        let r = run(&t, &s, &h, &q, 86_400 + 1_500, 1, &c);
        assert_eq!(names(&t, &r), vec!["report.png"]);
        // Type filter: documents.
        q.modified_days = None;
        q.filter = s.search_filters.iter().find(|f| f.keyword == "doc").map(|f| f.id.clone());
        let mut got = names(&t, &run(&t, &s, &h, &q, 10_000, 1, &c));
        got.sort();
        assert_eq!(got, vec!["Report 2026.docx", "report-old.txt"]);
    }

    #[test]
    fn score_order_uses_history() {
        let mut t = table();
        let docs = t.find_path("C:\\docs").unwrap();
        t.push(docs, "notes-a.md", FileAttributes(FileAttributes::ARCHIVE), 700);
        t.push(docs, "notes-b.md", FileAttributes(FileAttributes::ARCHIVE), 700);
        let s = Settings::default();
        let mut h = History::default();
        let c = AtomicBool::new(false);
        let q = WindowQuery { text: "notes".into(), descending: true, ..Default::default() };
        assert_eq!(names(&t, &run(&t, &s, &h, &q, 10_000, 1, &c)), vec!["notes-a.md", "notes-b.md"]);
        // Equal match scores: usage history decides (the launcher's order).
        h.record_open("C:\\docs\\notes-b.md", false, 9_000);
        assert_eq!(names(&t, &run(&t, &s, &h, &q, 10_000, 1, &c)), vec!["notes-b.md", "notes-a.md"]);
        let q = WindowQuery { descending: false, ..q };
        assert_eq!(names(&t, &run(&t, &s, &h, &q, 10_000, 1, &c)), vec!["notes-a.md", "notes-b.md"]);
    }

    #[test]
    fn sizes() {
        assert_eq!(format_size(0), "0 bytes");
        assert_eq!(format_size(999), "999 bytes");
        assert_eq!(format_size(1536), "1.50 KB");
        assert_eq!(format_size(1_880_872), "1.79 MB");
        assert_eq!(format_size(10 * 1024 * 1024 + 1), "10.0 MB");
        assert_eq!(format_size(871 * 1024 + 500), "871 KB");
        assert_eq!(format_size(1000 * 1024), "0.97 MB");
        assert_eq!(format_size(3 * 1024u64.pow(3)), "3.00 GB");
    }
}
