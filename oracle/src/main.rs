//! `lr-oracle` — run queries through the reference `listary_engine.dll`.
//!
//! ```text
//! lr-oracle --corpus <folder> --queries <file> --work <dir>
//!           [--dll <listary_engine.dll>] [--fuzzy] [-n N] [--combined]
//! ```
//!
//! The engine indexes `--corpus` as a custom folder index (no NTFS volume
//! access, no elevation) with its saved index and log under `--work`, so the
//! user's real Listary profile is never touched. One JSON object per query
//! goes to stdout in the same shape as `lr batch`.

#[allow(dead_code)] // general-purpose wire codec; not every helper is used yet
mod codec;
#[cfg(windows)]
mod engine;

#[cfg(not(windows))]
fn main() {
    eprintln!("lr-oracle drives a Windows DLL; build it with --target x86_64-pc-windows-gnu");
    std::process::exit(2);
}

#[cfg(windows)]
fn main() {
    if let Err(e) = run() {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

#[cfg(windows)]
fn run() -> Result<(), String> {
    use std::time::Instant;
    let args: Vec<String> = std::env::args().skip(1).collect();
    let get = |f: &str| args.iter().position(|a| a == f).and_then(|i| args.get(i + 1)).cloned();
    let has = |f: &str| args.iter().any(|a| a == f);
    let dll = get("--dll").unwrap_or_else(|| r"C:\Program Files\Listary\listary_engine.dll".into());
    let corpus = get("--corpus").ok_or("missing --corpus")?;
    let queries = get("--queries").ok_or("missing --queries")?;
    let work = get("--work").ok_or("missing --work")?;
    let n: u64 = get("-n").map(|v| v.parse().map_err(|_| "bad -n")).transpose()?.unwrap_or(20);
    let fuzzy = has("--fuzzy");
    let combined = has("--combined");

    std::fs::create_dir_all(&work).map_err(|e| format!("{work}: {e}"))?;
    let index_dir = format!(r"{work}\index");
    let log = format!(r"{work}\engine.log");
    let e = engine::Engine::load(&dll, "lr-oracle", Some(&log))?;
    eprintln!("engine version {}", e.version()?);

    let t0 = Instant::now();
    eprintln!("start...");
    let infos = e.start(&index_dir, std::slice::from_ref(&corpus))?;
    eprintln!("started: {infos:?}");
    // Poll until every indexer is ready (state 1) or errored (2).
    let mut infos = infos;
    let deadline = Instant::now() + std::time::Duration::from_secs(120);
    while infos.iter().any(|i| i.state == 0 || i.is_updating) {
        if Instant::now() > deadline {
            return Err(format!("indexers not ready: {infos:?}"));
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
        infos = e.indexer_infos()?;
    }
    for i in &infos {
        eprintln!(
            "indexer {} state={} items={} err={:?} ({:.0} ms)",
            i.id,
            i.state,
            i.item_count,
            i.error,
            t0.elapsed().as_secs_f64() * 1e3
        );
    }

    let text = std::fs::read_to_string(&queries).map_err(|err| format!("{queries}: {err}"))?;
    for (qi, q) in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')).enumerate() {
        let session = format!("lr-oracle-{qi}");
        e.open_session(&session)?;
        let req = engine::SearchRequest {
            session_id: &session,
            request_id: Some(&session),
            query: q,
            fuzzy,
            max_results: 100_000,
            only_search_in_paths: &[],
            search_for_folders: true,
            search_for_files: true,
            search_for_low_priority_files: false,
            date_modified_start: 0,
            date_modified_end: u32::MAX,
            file_extensions: &[],
            only_match_base_name: false,
            combined_score: combined,
        };
        let t = Instant::now();
        let (sid, total) = e.search(&req)?;
        // The engine returns nothing when offset + length exceeds the total.
        let details = if total == 0 { Vec::new() } else { e.results(&sid, 1, true, 0, n.min(total))? };
        let ms = t.elapsed().as_secs_f64() * 1e3;
        e.release_session(&session)?;

        let mut line = String::from("{\"query\":");
        codec_json::str(q, &mut line);
        line.push_str(&format!(",\"total\":{total},\"ms\":{ms:.3},\"results\":["));
        for (i, d) in details.iter().enumerate() {
            if i > 0 {
                line.push(',');
            }
            line.push_str("{\"path\":");
            codec_json::str(&d.path, &mut line);
            line.push_str(&format!(
                ",\"is_folder\":{},\"match_score\":{},\"combined_score\":{},\"priority\":{},\"last_write_time\":{}}}",
                d.is_folder, d.match_score, d.combined_score, d.priority, d.last_write_time
            ));
        }
        line.push_str("]}");
        println!("{line}");
    }
    e.shutdown()?;
    Ok(())
}

#[cfg(windows)]
mod codec_json {
    pub fn str(s: &str, out: &mut String) {
        out.push('"');
        for c in s.chars() {
            match c {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
                c => out.push(c),
            }
        }
        out.push('"');
    }
}
