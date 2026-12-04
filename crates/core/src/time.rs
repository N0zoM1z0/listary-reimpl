//! Timestamp conversions.
//!
//! NTFS stores times as FILETIME (100 ns ticks since 1601-01-01 UTC). The
//! index keeps modification times as `u32` Unix seconds, which is what the
//! date-range filters of the reference engine API use and halves the column.

/// FILETIME ticks between 1601-01-01 and 1970-01-01.
pub const FILETIME_UNIX_EPOCH: u64 = 116_444_736_000_000_000;
const TICKS_PER_SEC: u64 = 10_000_000;

/// Convert FILETIME ticks to Unix seconds, saturating into `u32`.
#[inline]
pub const fn filetime_to_unix(ft: u64) -> u32 {
    if ft <= FILETIME_UNIX_EPOCH {
        return 0;
    }
    let secs = (ft - FILETIME_UNIX_EPOCH) / TICKS_PER_SEC;
    if secs > u32::MAX as u64 { u32::MAX } else { secs as u32 }
}

#[inline]
pub const fn unix_to_filetime(secs: u32) -> u64 {
    secs as u64 * TICKS_PER_SEC + FILETIME_UNIX_EPOCH
}

/// Unix seconds from a `SystemTime`, saturating into `u32`.
pub fn system_time_to_unix(t: std::time::SystemTime) -> u32 {
    match t.duration_since(std::time::UNIX_EPOCH) {
        Ok(d) => d.as_secs().min(u32::MAX as u64) as u32,
        Err(_) => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let secs = 1_733_300_000;
        assert_eq!(filetime_to_unix(unix_to_filetime(secs)), secs);
        assert_eq!(filetime_to_unix(0), 0);
    }
}
