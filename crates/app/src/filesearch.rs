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
///
/// Name and folder sorts run on packed keys (folder rank, folders first,
/// eight folded name bytes at a time, MSD style), so half a million results
/// sort in tens of milliseconds without comparing whole strings.
pub fn sort_ids(table: &FileTable, ids: &mut [EntryId], key: SortKey, descending: bool) {
    match key {
        SortKey::Score => return,
        SortKey::Name => sort_by_keys(table, ids, |_| 0),
        SortKey::Path => {
            // Rank every distinct parent folder by its folded path.
            let mut parents: Vec<EntryId> = ids.iter().map(|&id| table.parent(id)).collect();
            parents.sort_unstable();
            parents.dedup();
            let mut named: Vec<(String, EntryId)> = parents.into_iter().map(|p| (folded(&table.path(p)), p)).collect();
            named.sort_unstable();
            let mut rank = vec![0u32; table.slots()];
            for (i, (_, p)) in named.into_iter().enumerate() {
                rank[p as usize] = i as u32;
            }
            sort_by_keys(table, ids, |id| rank[table.parent(id) as usize]);
        }
        SortKey::Modified => ids.sort_by_key(|&id| table.mtime(id)),
    }
    if descending {
        ids.reverse();
    }
}

/// Sort by (group, folders first, folded name, id).
fn sort_by_keys(table: &FileTable, ids: &mut [EntryId], group: impl Fn(EntryId) -> u32) {
    let mut keys: Vec<(u32, bool, u128, EntryId)> = ids
        .iter()
        .map(|&id| {
            let name = table.name(id);
            (group(id), !table.is_dir(id), (name_chunk(name, 0) as u128) << 64 | name_chunk(name, 1) as u128, id)
        })
        .collect();
    keys.sort_unstable();
    let mut i = 0;
    while i < keys.len() {
        let mut j = i + 1;
        while j < keys.len() && keys[j].0 == keys[i].0 && keys[j].1 == keys[i].1 && keys[j].2 == keys[i].2 {
            j += 1;
        }
        // A chunk ending in a 0 byte means the names ended: they are equal.
        if j - i > 1 && keys[i].2 & 0xFF != 0 {
            let mut run: Vec<(u64, EntryId)> = keys[i..j].iter().map(|k| (0, k.3)).collect();
            refine(table, &mut run, 2);
            for (k, r) in keys[i..j].iter_mut().zip(run) {
                k.3 = r.1;
            }
        }
        i = j;
    }
    for (slot, k) in ids.iter_mut().zip(keys) {
        *slot = k.3;
    }
}

/// Order a run of names that agree on their first `depth` chunks.
fn refine(table: &FileTable, run: &mut [(u64, EntryId)], depth: usize) {
    for e in run.iter_mut() {
        e.0 = name_chunk(table.name(e.1), depth);
    }
    run.sort_unstable();
    let mut i = 0;
    while i < run.len() {
        let mut j = i + 1;
        while j < run.len() && run[j].0 == run[i].0 {
            j += 1;
        }
        if j - i > 1 && run[i].0 & 0xFF != 0 && depth < 64 {
            refine(table, &mut run[i..j], depth + 1);
        }
        i = j;
    }
}

/// Bytes `8*depth .. 8*depth+8` of the folded name, big-endian, zero padded:
/// compares like the folded strings themselves (UTF-8 byte order is code
/// point order, and names never contain NUL).
fn name_chunk(name: &str, depth: usize) -> u64 {
    let mut out = [0u8; 8];
    let skip = depth * 8;
    if name.is_ascii() {
        for (d, b) in out.iter_mut().zip(name.bytes().skip(skip)) {
            *d = b.to_ascii_lowercase();
        }
    } else {
        let mut pos = 0;
        let mut buf = [0u8; 4];
        'outer: for c in name.chars().map(lr_matcher::fold::fold) {
            for &b in c.encode_utf8(&mut buf).as_bytes() {
                if pos >= skip + 8 {
                    break 'outer;
                }
                if pos >= skip {
                    out[pos - skip] = b;
                }
                pos += 1;
            }
        }
    }
    u64::from_be_bytes(out)
}

fn folded(s: &str) -> String {
    if s.is_ascii() {
        s.to_ascii_lowercase()
    } else {
        s.chars().map(lr_matcher::fold::fold).collect()
    }
}

/// Reference order for the packed sorts (tests).
#[cfg(test)]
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
    fn packed_sorts_match_plain_comparisons() {
        let mut t = FileTable::new();
        let r = t.add_root("C:", 0);
        let mut ids = Vec::new();
        let names = ["Zeta.txt", "alpha.txt", "ALPHA-long-name-1.txt", "alpha-long-name-2.txt", "Élan.md", "elan.md", "报告.docx", "报告2.docx", "a", "B", "alpha.txt"];
        for (i, folder) in ["src", "Docs", "docs-archive", "Ärger"].iter().enumerate() {
            let f = t.push(r, folder, FileAttributes(FileAttributes::DIRECTORY), i as u32);
            ids.push(f);
            for (j, n) in names.iter().enumerate() {
                ids.push(t.push(f, n, FileAttributes(FileAttributes::ARCHIVE), (i * 100 + j) as u32));
            }
        }
        let plain_name = |a: &EntryId, b: &EntryId| t.is_dir(*b).cmp(&t.is_dir(*a)).then_with(|| cmp_folded(t.name(*a), t.name(*b))).then(a.cmp(b));
        let mut want = ids.clone();
        want.sort_by(plain_name);
        let mut got = ids.clone();
        sort_ids(&t, &mut got, SortKey::Name, false);
        assert_eq!(got, want);
        let mut want = ids.clone();
        want.sort_by(|a, b| folded(&t.path(t.parent(*a))).cmp(&folded(&t.path(t.parent(*b)))).then_with(|| plain_name(a, b)));
        let mut got = ids.clone();
        sort_ids(&t, &mut got, SortKey::Path, false);
        assert_eq!(got, want);
    }

    /// `LR_BENCH_INDEX=build/linux.lrix cargo test --release -p lr-app bench_sorts -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn bench_sorts() {
        let Ok(p) = std::env::var("LR_BENCH_INDEX") else { return };
        let t = FileTable::load(std::path::Path::new(&p)).unwrap();
        let s = Settings::default();
        let h = History::default();
        let c = AtomicBool::new(false);
        let text = std::env::var("LR_BENCH_QUERY").unwrap_or_else(|_| "a".into());
        for sort in [SortKey::Score, SortKey::Name, SortKey::Path, SortKey::Modified] {
            let q = WindowQuery { text: text.clone(), sort, descending: false, ..Default::default() };
            let t0 = std::time::Instant::now();
            let r = run(&t, &s, &h, &q, 0, 4, &c);
            println!("{sort:?}: {} results in {:.1} ms", r.ids.len(), t0.elapsed().as_secs_f64() * 1e3);
        }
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
