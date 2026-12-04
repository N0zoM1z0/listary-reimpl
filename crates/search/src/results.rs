//! Result pages (the reference engine's `get_search_results`).

use crate::scan::Hit;
use lr_core::Priority;
use lr_index::FileTable;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SortBy {
    /// Keep the ranking order of the search.
    NoSort,
    #[default]
    Score,
    FileName,
    LastWriteTime,
}

/// One rendered hit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResultDetail {
    pub path: String,
    pub file_name: String,
    pub is_folder: bool,
    /// Unix seconds.
    pub last_write_time: u32,
    pub match_score: i32,
    pub combined_score: u64,
    pub priority: Priority,
}

/// Sort `hits` (in place) and render `len` of them starting at `offset`.
pub fn page(table: &FileTable, hits: &mut [Hit], sort: SortBy, descending: bool, offset: usize, len: usize) -> Vec<ResultDetail> {
    match sort {
        SortBy::NoSort | SortBy::Score => {
            // Hits arrive best first; `descending == false` flips it.
            if !descending && sort == SortBy::Score {
                hits.reverse();
            }
        }
        SortBy::FileName => {
            hits.sort_by(|a, b| {
                let o = cmp_name(table.name(a.id), table.name(b.id));
                if descending { o.reverse() } else { o }
            });
        }
        SortBy::LastWriteTime => {
            hits.sort_by(|a, b| {
                let o = table.mtime(a.id).cmp(&table.mtime(b.id));
                if descending { o.reverse() } else { o }
            });
        }
    }
    hits.iter()
        .skip(offset)
        .take(len)
        .map(|h| ResultDetail {
            path: table.path(h.id),
            file_name: table.name(h.id).to_string(),
            is_folder: table.is_dir(h.id),
            last_write_time: table.mtime(h.id),
            match_score: h.score,
            combined_score: h.combined,
            priority: table.priority(h.id),
        })
        .collect()
}

/// Case-insensitive name order (ASCII fast path, char-wise otherwise).
fn cmp_name(a: &str, b: &str) -> std::cmp::Ordering {
    if a.is_ascii() && b.is_ascii() {
        return a.bytes().map(|c| c.to_ascii_lowercase()).cmp(b.bytes().map(|c| c.to_ascii_lowercase()));
    }
    a.chars().map(lr_matcher::fold::fold).cmp(b.chars().map(lr_matcher::fold::fold))
}
