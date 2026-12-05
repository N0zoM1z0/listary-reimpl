//! Platform-independent helpers (tested on any host).
#![cfg_attr(not(windows), allow(dead_code))] // used by the Windows UI modules

/// Unix seconds now.
pub fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Expand `%VAR%` references (e.g. `%SystemRoot%`).
pub fn expand_env(s: &str) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('%') {
        out.push_str(&rest[..i]);
        let tail = &rest[i + 1..];
        match tail.find('%') {
            Some(j) => {
                let name = &tail[..j];
                match std::env::var(name) {
                    Ok(v) if !name.is_empty() => out.push_str(&v),
                    _ => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = &tail[j + 1..];
            }
            None => {
                out.push('%');
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out
}

/// Byte ranges of `s` → UTF-16 ranges (DirectWrite indexes UTF-16).
pub fn utf16_ranges(s: &str, ranges: &[std::ops::Range<usize>]) -> Vec<(u32, u32)> {
    let to16 = |b: usize| s[..b.min(s.len())].encode_utf16().count() as u32;
    ranges.iter().map(|r| (to16(r.start), to16(r.end) - to16(r.start))).collect()
}


/// `597164` → `597,164`.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn group_digits(n: usize) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}
