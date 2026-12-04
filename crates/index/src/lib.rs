//! In-memory file index.
//!
//! [`FileTable`] is the single source of truth for indexed entries; indexers
//! (folder scanner here, NTFS MFT/USN reader in `lr-ntfs`) write into it and
//! the search crate scans it. See `table.rs` for the memory layout.

pub mod priority;
pub mod scan;
pub mod snapshot;
pub mod table;

pub use scan::{ScanOptions, ScanStats, scan_folder};
pub use table::{EntryId, EntryInfo, FileTable, NO_PARENT, SEP, flag};
