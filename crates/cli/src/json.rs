//! Tiny JSON writer for result lines (no serde needed for flat objects).

use lr_search::ResultDetail;
use std::fmt::Write;

pub fn escape(s: &str, out: &mut String) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

pub fn detail(d: &ResultDetail) -> String {
    let mut s = String::with_capacity(d.path.len() + 128);
    s.push_str("{\"path\":");
    escape(&d.path, &mut s);
    s.push_str(",\"file_name\":");
    escape(&d.file_name, &mut s);
    let _ = write!(
        s,
        ",\"is_folder\":{},\"last_write_time\":{},\"match_score\":{},\"combined_score\":{},\"priority\":\"{}\"}}",
        d.is_folder,
        d.last_write_time,
        d.match_score,
        d.combined_score,
        d.priority.as_str()
    );
    s
}
