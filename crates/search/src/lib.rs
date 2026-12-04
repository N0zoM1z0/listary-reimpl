//! Search over a [`lr_index::FileTable`].
//!
//! * [`query::parse`] turns the text typed by the user into a name query,
//!   folder parts, a drive restriction and filter keywords.
//! * [`scan::search`] runs a parallel, prefiltered scan and returns the best
//!   hits plus the total match count.
//! * [`results`] renders and re-sorts hits page by page (the reference
//!   engine's `get_search_results`).

pub mod query;
pub mod results;
pub mod scan;

pub use query::{ParsedQuery, parse};
pub use results::{ResultDetail, SortBy, page};
pub use scan::{Hit, ScoreBy, SearchOutcome, SearchParams, search, search_ex};

/// Default worker count: a few threads are plenty for in-memory scans and
/// keep the machine responsive.
pub fn default_threads() -> usize {
    std::thread::available_parallelism().map(|n| n.get().div_ceil(2)).unwrap_or(2).clamp(1, 4)
}
