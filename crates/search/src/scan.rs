//! Parallel index scan.
//!
//! Per entry, cheapest test first: deleted/kind/priority flags, the 32-bit
//! char-class mask, date and extension filters, then the name matcher, and
//! the ancestor-based path filters only for entries whose name matched.
//! Each worker keeps a bounded candidate buffer, so memory stays at
//! `O(threads * max_results)` however many entries match.

use lr_core::Priority;
use lr_index::{EntryId, FileTable, flag};
use lr_matcher::{Matcher, MatcherKind};
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ScoreBy {
    /// Rank by name match quality.
    #[default]
    MatchScore,
    /// Rank by priority, then match quality, then recency.
    Combined,
}

/// Mirrors the reference engine's search request.
#[derive(Clone, Debug)]
pub struct SearchParams {
    pub query: String,
    pub kind: MatcherKind,
    /// Keep at most this many hits (0 = all).
    pub max_results: usize,
    /// Only entries below one of these folders (empty = everywhere).
    pub only_in_paths: Vec<String>,
    /// Ordered folder-part groups that must match the entry's ancestors.
    pub folder_parts: Vec<Vec<(String, MatcherKind)>>,
    pub search_folders: bool,
    pub search_files: bool,
    pub include_low_priority: bool,
    /// Inclusive Unix-seconds range on the modification time.
    pub modified_range: Option<(u32, u32)>,
    /// Allowed extensions without the dot (empty = any).
    pub extensions: Vec<String>,
    pub score_by: ScoreBy,
}

impl Default for SearchParams {
    fn default() -> Self {
        SearchParams {
            query: String::new(),
            kind: MatcherKind::Keyword,
            max_results: 0,
            only_in_paths: Vec::new(),
            folder_parts: Vec::new(),
            search_folders: true,
            search_files: true,
            include_low_priority: false,
            modified_range: None,
            extensions: Vec::new(),
            score_by: ScoreBy::MatchScore,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Hit {
    pub id: EntryId,
    pub score: i32,
    pub combined: u64,
}

#[derive(Clone, Debug, Default)]
pub struct SearchOutcome {
    /// Every matching entry, before the `max_results` cap.
    pub total: usize,
    /// Best hits, best first.
    pub hits: Vec<Hit>,
    pub cancelled: bool,
}

/// Provisional combined score: priority, then match score, then recency
/// (~4 minute buckets). To be calibrated against the reference engine.
#[inline]
pub fn combined_score(priority: Priority, score: i32, mtime: u32) -> u64 {
    let s = (score as i64 - i32::MIN as i64) as u64; // 0..2^32
    (priority as u64) << 56 | s << 24 | (mtime >> 8) as u64
}

struct Compiled<'a> {
    table: &'a FileTable,
    params: &'a SearchParams,
    matcher: Matcher,
    path_roots: Vec<EntryId>,
    folder_parts: Vec<Vec<Matcher>>,
    extensions: Vec<String>,
}

/// Run a search over `table` with up to `threads` workers.
pub fn search(table: &FileTable, params: &SearchParams, threads: usize, cancel: Option<&AtomicBool>) -> SearchOutcome {
    search_ex(table, params, threads, cancel, None, false).0
}

/// [`search`] over all entries or only `subset`, optionally returning every
/// matching id (for incremental refinement: when the user extends the
/// query, the new matches are a subset of the previous ones).
pub fn search_ex(
    table: &FileTable,
    params: &SearchParams,
    threads: usize,
    cancel: Option<&AtomicBool>,
    subset: Option<&[EntryId]>,
    collect: bool,
) -> (SearchOutcome, Option<Vec<EntryId>>) {
    let mut path_roots = Vec::new();
    for p in &params.only_in_paths {
        if let Some(id) = table.find_path(p) {
            path_roots.push(id);
        }
    }
    if !params.only_in_paths.is_empty() && path_roots.is_empty() {
        return (SearchOutcome::default(), collect.then(Vec::new));
    }
    let c = Compiled {
        table,
        params,
        matcher: Matcher::new(&params.query, params.kind),
        path_roots,
        folder_parts: params
            .folder_parts
            .iter()
            .map(|g| g.iter().map(|(q, k)| Matcher::new(q, *k)).collect())
            .collect(),
        extensions: params.extensions.iter().map(|e| e.trim_start_matches('.').to_ascii_lowercase()).collect(),
    };

    let n = subset.map_or(table.slots(), <[EntryId]>::len);
    let threads = threads.clamp(1, 64).min(n / 4096 + 1);
    let chunk = n.div_ceil(threads).max(1);
    let parts: Vec<Part> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..threads)
            .map(|t| {
                let c = &c;
                let lo = (t * chunk).min(n);
                let hi = ((t + 1) * chunk).min(n);
                s.spawn(move || match subset {
                    Some(ids) => c.scan(ids[lo..hi].iter().map(|&i| i as usize), cancel, collect),
                    None => c.scan(lo..hi, cancel, collect),
                })
            })
            .collect();
        handles.into_iter().map(|h| h.join().expect("search worker panicked")).collect()
    });

    let mut total = 0;
    let mut cancelled = false;
    let mut hits = Vec::new();
    let mut matched = collect.then(Vec::new);
    for part in parts {
        total += part.total;
        cancelled |= part.cancelled;
        hits.extend(part.hits);
        if let Some(m) = matched.as_mut() {
            m.extend(part.matched);
        }
    }
    finish(&mut hits, params);
    (SearchOutcome { total, hits, cancelled }, matched)
}

/// One worker's share of a scan.
struct Part {
    total: usize,
    hits: Vec<Hit>,
    cancelled: bool,
    matched: Vec<EntryId>,
}

type Key = (i64, u64);

#[inline]
fn key_of(score_by: ScoreBy, score: i32, combined: u64) -> Key {
    match score_by {
        ScoreBy::MatchScore => (score as i64, combined),
        ScoreBy::Combined => (combined as i64, score as u64),
    }
}

/// Sort best-first and apply the cap. Returns the key of the worst kept hit
/// when the cap is reached (the pruning threshold).
fn finish(hits: &mut Vec<Hit>, params: &SearchParams) -> Option<Key> {
    let key = |h: &Hit| key_of(params.score_by, h.score, h.combined);
    let cap = params.max_results;
    if cap > 0 && hits.len() > cap {
        hits.select_nth_unstable_by(cap - 1, |a, b| key(b).cmp(&key(a)).then(a.id.cmp(&b.id)));
        hits.truncate(cap);
    }
    hits.sort_unstable_by(|a, b| key(b).cmp(&key(a)).then(a.id.cmp(&b.id)));
    (cap > 0 && hits.len() == cap).then(|| key(&hits[cap - 1]))
}

impl Compiled<'_> {
    fn scan(&self, ids: impl Iterator<Item = usize>, cancel: Option<&AtomicBool>, collect: bool) -> Part {
        let t = self.table;
        let p = self.params;
        let cap = p.max_results;
        let masks = t.masks();
        let empty = self.matcher.is_empty();
        let mut out = Vec::new();
        let mut total = 0;
        // Entries of one folder are usually adjacent: cache the path verdict.
        let mut cached_parent = PathCache::new();
        let mut threshold: Option<Key> = None;
        let mut matched = Vec::new();

        for (n, i) in ids.enumerate() {
            if n & 0xFFFF == 0 && cancel.is_some_and(|c| c.load(Ordering::Relaxed)) {
                return Part { total, hits: out, cancelled: true, matched };
            }
            let id = i as EntryId;
            let mask = masks[i];
            let flags = t.flags(id);
            // Roots are searchable too; their name is their full path
            // (reference behaviour).
            if flags & flag::DELETED != 0 {
                continue;
            }
            let is_dir = flags & flag::DIR != 0;
            if (is_dir && !p.search_folders) || (!is_dir && !p.search_files) {
                continue;
            }
            if !empty && !self.matcher.may_match(mask) {
                continue;
            }
            let prio = t.priority(id);
            if prio == Priority::Ignored || (prio == Priority::Low && !p.include_low_priority) {
                continue;
            }
            if let Some((a, b)) = p.modified_range {
                let m = t.mtime(id);
                if m < a || m > b {
                    continue;
                }
            }
            let name = t.name(id);
            if !self.extensions.is_empty() && (is_dir || !self.extension_ok(name)) {
                continue;
            }
            // Once the top-K is full, a candidate whose best possible key
            // cannot beat the worst kept hit is only counted, never scored.
            if let Some(th) = threshold {
                let n_chars = if flags & flag::ASCII != 0 { name.len() } else { name.chars().count() };
                let bound = self.matcher.upper_bound(n_chars);
                if key_of(p.score_by, bound, combined_score(prio, bound, t.mtime(id))) <= th {
                    if self.matcher.is_match(name) && self.path_ok_cached(t.parent(id), &mut cached_parent) {
                        total += 1;
                        if collect {
                            matched.push(id);
                        }
                    }
                    continue;
                }
            }
            let Some(score) = self.matcher.score(name) else { continue };
            if !self.path_ok_cached(t.parent(id), &mut cached_parent) {
                continue;
            }
            total += 1;
            if collect {
                matched.push(id);
            }
            out.push(Hit { id, score, combined: combined_score(prio, score, t.mtime(id)) });
            if cap > 0 && out.len() >= cap.saturating_mul(2).max(64) {
                threshold = finish(&mut out, p);
            }
        }
        Part { total, hits: out, cancelled: false, matched }
    }

    #[inline]
    fn path_ok_cached(&self, parent: EntryId, cache: &mut PathCache) -> bool {
        if self.path_roots.is_empty() && self.folder_parts.is_empty() {
            return true;
        }
        if parent != cache.last.0 {
            let v = self.folder_state(parent, cache);
            let within = self.path_roots.is_empty() || v & WITHIN != 0;
            let parts = self.folder_parts.iter().enumerate().all(|(g, group)| progress(v, g) as usize >= group.len());
            cache.last = (parent, within && parts);
        }
        cache.last.1
    }

    fn extension_ok(&self, name: &str) -> bool {
        match name.rsplit_once('.') {
            Some((_, ext)) => self.extensions.iter().any(|e| e.eq_ignore_ascii_case(ext)),
            None => false,
        }
    }

    /// Folder-filter state of `dir`: the `WITHIN` bit (inside one of the
    /// `only_in_paths` folders) plus, per folder-part group, how many parts
    /// its ancestors (itself included) have matched in order. Greedy
    /// advancing is exact for ordered-subsequence matching, so the state
    /// composes from the parent's and is memoised per folder.
    fn folder_state(&self, dir: EntryId, cache: &mut PathCache) -> u64 {
        let t = self.table;
        let mut chain: Vec<EntryId> = Vec::new();
        let mut cur = dir;
        let mut state = 0u64;
        while cur != lr_index::NO_PARENT {
            if let Some(&v) = cache.state.get(&cur) {
                state = v;
                break;
            }
            chain.push(cur);
            cur = t.parent(cur);
            if chain.len() > 256 {
                break;
            }
        }
        for &d in chain.iter().rev() {
            if self.path_roots.contains(&d) {
                state |= WITHIN;
            }
            if t.is_root(d) {
                for comp in t.name(d).split(['\\', '/']).filter(|c| !c.is_empty()) {
                    state = self.advance(state, comp);
                }
            } else {
                state = self.advance(state, t.name(d));
            }
            cache.state.insert(d, state);
        }
        state
    }

    #[inline]
    fn advance(&self, mut state: u64, name: &str) -> u64 {
        for (g, group) in self.folder_parts.iter().enumerate().take(MAX_GROUPS) {
            let k = progress(state, g) as usize;
            if k < group.len().min(255) && group[k].is_match(name) {
                state += 1 << (8 * g);
            }
        }
        state
    }
}

const WITHIN: u64 = 1 << 63;
/// Folder-part groups tracked per query (8 bits of progress each).
const MAX_GROUPS: usize = 7;

#[inline]
fn progress(state: u64, group: usize) -> u64 {
    if group >= MAX_GROUPS { u64::MAX } else { state >> (8 * group) & 0xFF }
}

/// Per-worker memo for the path filters.
struct PathCache {
    last: (EntryId, bool),
    state: std::collections::HashMap<EntryId, u64>,
}

impl PathCache {
    fn new() -> Self {
        PathCache { last: (lr_index::NO_PARENT, false), state: std::collections::HashMap::new() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lr_core::FileAttributes;

    fn table() -> FileTable {
        let d = FileAttributes(FileAttributes::DIRECTORY);
        let f = FileAttributes(FileAttributes::ARCHIVE);
        let mut t = FileTable::new();
        let r = t.add_root("C:", 0);
        let proj = t.push(r, "proj", d, 0);
        let src = t.push(proj, "src", d, 0);
        t.push(src, "main.rs", f, 100);
        t.push(src, "lib.rs", f, 200);
        let docs = t.push(r, "docs", d, 0);
        t.push(docs, "main.md", f, 300);
        t.push(docs, "Annual Report 2024.docx", f, 400);
        for i in 0..10_000 {
            t.push(docs, &format!("noise{i}.txt"), f, 0);
        }
        t
    }

    fn names(t: &FileTable, o: &SearchOutcome) -> Vec<String> {
        o.hits.iter().map(|h| t.name(h.id).to_string()).collect()
    }

    #[test]
    fn basic_and_filters() {
        let t = table();
        let base = SearchParams { query: "main".into(), ..Default::default() };
        let o = search(&t, &base, 4, None);
        assert_eq!(o.total, 2);

        let o = search(&t, &SearchParams { extensions: vec!["rs".into()], ..base.clone() }, 2, None);
        assert_eq!(names(&t, &o), vec!["main.rs"]);

        let parts = vec![vec![("proj".to_string(), MatcherKind::Keyword)]];
        let o = search(&t, &SearchParams { folder_parts: parts, ..base.clone() }, 1, None);
        assert_eq!(names(&t, &o), vec!["main.rs"]);

        let o = search(&t, &SearchParams { only_in_paths: vec!["C:\\docs".into()], ..base.clone() }, 3, None);
        assert_eq!(names(&t, &o), vec!["main.md"]);

        let o = search(&t, &SearchParams { modified_range: Some((250, 1000)), ..base }, 3, None);
        assert_eq!(names(&t, &o), vec!["main.md"]);
    }

    #[test]
    fn cap_keeps_best_and_counts_all() {
        let t = table();
        let p = SearchParams { query: "noise".into(), max_results: 5, ..Default::default() };
        let o = search(&t, &p, 4, None);
        assert_eq!(o.total, 10_000);
        assert_eq!(o.hits.len(), 5);
        // shortest names score highest: noise0..noise9
        assert!(names(&t, &o).iter().all(|n| n.len() == "noise0.txt".len()));
    }

    #[test]
    fn pruning_matches_full_sort() {
        let mut t = table();
        let r = t.roots().next().unwrap();
        for i in 0..3000 {
            let name = format!("{}{}.dat", ["alpha_", "nose_", "n_o_i_s_e", "xnoise", "Noise Floor "][i % 5], i);
            t.push(r, &name, FileAttributes(FileAttributes::ARCHIVE), i as u32);
        }
        for kind in [MatcherKind::Fuzzy, MatcherKind::Keyword] {
            for score_by in [ScoreBy::MatchScore, ScoreBy::Combined] {
                for q in ["noise", "nf", "n", "se1"] {
                    let full = SearchParams { query: q.into(), kind, score_by, ..Default::default() };
                    let mut all = search(&t, &full, 3, None);
                    all.hits.truncate(25);
                    let capped = search(&t, &SearchParams { max_results: 25, ..full }, 3, None);
                    assert_eq!(capped.total, all.total, "{q} {kind:?}");
                    assert_eq!(capped.hits, all.hits, "{q} {kind:?} {score_by:?}");
                }
            }
        }
    }

    #[test]
    fn incremental_subset_equals_full() {
        let t = table();
        for kind in [MatcherKind::Keyword, MatcherKind::Fuzzy] {
            let p1 = SearchParams { query: "no".into(), kind, max_results: 20, ..Default::default() };
            let (_, ids) = search_ex(&t, &p1, 3, None, None, true);
            let ids = ids.unwrap();
            for q in ["noi", "nois", "noise1", "noise 9"] {
                let p2 = SearchParams { query: q.into(), ..p1.clone() };
                let full = search(&t, &p2, 3, None);
                let (sub, _) = search_ex(&t, &p2, 3, None, Some(&ids), false);
                assert_eq!(sub.total, full.total, "{q} {kind:?}");
                assert_eq!(sub.hits, full.hits, "{q} {kind:?}");
            }
        }
    }

    #[test]
    fn fuzzy_and_pinyin() {
        let mut t = table();
        let r = t.roots().next().unwrap();
        t.push(r, "中国地图.png", FileAttributes(FileAttributes::ARCHIVE), 0);
        let p = SearchParams { query: "zgdt".into(), kind: MatcherKind::Fuzzy, ..Default::default() };
        assert_eq!(names(&t, &search(&t, &p, 2, None)), vec!["中国地图.png"]);
        let p = SearchParams { query: "ar2024".into(), kind: MatcherKind::Fuzzy, ..Default::default() };
        assert_eq!(names(&t, &search(&t, &p, 2, None)), vec!["Annual Report 2024.docx"]);
    }
}
