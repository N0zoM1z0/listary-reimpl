//! `lr` — headless index / search / benchmark tool.
//!
//! ```text
//! lr index <folder>... -o <snapshot> [--skip <name>]...
//! lr info <snapshot>
//! lr search <snapshot> <query> [--fuzzy] [-n N] [--ext e1;e2] [--in <folder>]
//!                              [--files|--folders] [--low] [--json]
//! lr bench <snapshot> <queries.txt> [--fuzzy] [-n N] [--rounds R] [--threads T]
//! ```
//!
//! `--json` prints one JSON object per hit (consumed by the oracle diff
//! tooling). Queries go through the same parser as the UI (`doc\ report`,
//! `c:\ notes`).

mod json;

use lr_index::{FileTable, ScanOptions, scan_folder};
use lr_matcher::MatcherKind;
use lr_search::{SearchParams, SortBy, default_threads, page, parse, search};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    // `--pinyin-table <cnmatch.bin>` (or LR_PINYIN_TABLE) switches to the
    // reference application's reading table, read in place.
    let table = match args.iter().position(|a| a == "--pinyin-table") {
        Some(i) if i + 1 < args.len() => {
            let p = args.remove(i + 1);
            args.remove(i);
            Some(p)
        }
        _ => std::env::var("LR_PINYIN_TABLE").ok(),
    };
    if let Some(p) = table {
        match std::fs::read(&p).map_err(|e| e.to_string()).and_then(|b| lr_matcher::pinyin::PinyinTable::from_listary_table(&b).map_err(|e| e.to_string())) {
            Ok(t) => {
                lr_matcher::pinyin::PinyinTable::install(t);
            }
            Err(e) => {
                eprintln!("error: {p}: {e}");
                return ExitCode::FAILURE;
            }
        }
    }
    let result = match args.first().map(String::as_str) {
        Some("index") => cmd_index(&args[1..]),
        Some("info") => cmd_info(&args[1..]),
        Some("search") => cmd_search(&args[1..]),
        Some("bench") => cmd_bench(&args[1..]),
        Some("batch") => cmd_batch(&args[1..]),
        Some("import-listary") => cmd_import(&args[1..]),
        _ => {
            eprintln!("{}", USAGE);
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

const USAGE: &str = "usage: (global option: --pinyin-table <cnmatch.bin>)
  lr index <folder>... -o <snapshot> [--skip <name>]... [--ntfs X:]...
  lr info <snapshot>
  lr search <snapshot> <query> [--fuzzy] [-n N] [--ext e1;e2] [--in <folder>] [--files|--folders] [--low] [--json]
  lr bench <snapshot> <queries.txt> [--fuzzy] [-n N] [--rounds R] [--threads T] [--typing]
  lr batch <snapshot> <queries.txt> [--fuzzy] [-n N]    (JSON lines, oracle format)
  lr import-listary [<Listary Settings dir>] [--save]  (read-only import; --save writes our settings)";

type R = Result<(), String>;

/// Minimal flag parser: positionals plus `--flag [value]`.
struct Args {
    positional: Vec<String>,
    flags: Vec<(String, Option<String>)>,
}

const VALUE_FLAGS: &[&str] = &["-o", "-n", "--skip", "--ext", "--in", "--rounds", "--threads", "--ntfs"];

impl Args {
    fn parse(raw: &[String]) -> Result<Args, String> {
        let mut a = Args { positional: Vec::new(), flags: Vec::new() };
        let mut it = raw.iter();
        while let Some(s) = it.next() {
            if s.starts_with('-') && s.len() > 1 {
                if VALUE_FLAGS.contains(&s.as_str()) {
                    let v = it.next().ok_or_else(|| format!("{s} needs a value"))?;
                    a.flags.push((s.clone(), Some(v.clone())));
                } else {
                    a.flags.push((s.clone(), None));
                }
            } else {
                a.positional.push(s.clone());
            }
        }
        Ok(a)
    }
    fn has(&self, f: &str) -> bool {
        self.flags.iter().any(|(k, _)| k == f)
    }
    fn get(&self, f: &str) -> Option<&str> {
        self.flags.iter().rev().find(|(k, _)| k == f).and_then(|(_, v)| v.as_deref())
    }
    fn all(&self, f: &str) -> Vec<String> {
        self.flags.iter().filter(|(k, _)| k == f).filter_map(|(_, v)| v.clone()).collect()
    }
    fn num(&self, f: &str, default: usize) -> Result<usize, String> {
        self.get(f).map_or(Ok(default), |v| v.parse().map_err(|_| format!("{f}: not a number: {v}")))
    }
}

fn load(path: &str) -> Result<(FileTable, f64), String> {
    let t0 = Instant::now();
    let t = FileTable::load(&PathBuf::from(path)).map_err(|e| format!("{path}: {e}"))?;
    Ok((t, t0.elapsed().as_secs_f64() * 1e3))
}

fn cmd_index(raw: &[String]) -> R {
    let a = Args::parse(raw)?;
    let out = a.get("-o").ok_or("missing -o <snapshot>")?;
    let volumes = a.all("--ntfs");
    if a.positional.is_empty() && volumes.is_empty() {
        return Err("no folders or --ntfs volumes given".into());
    }
    let opts = ScanOptions { skip_dirs: a.all("--skip") };
    let mut t = FileTable::new();
    let t0 = Instant::now();
    for v in &volumes {
        index_ntfs(&mut t, v, std::path::Path::new(out))?;
    }
    for folder in &a.positional {
        let (_, s) = scan_folder(&mut t, &PathBuf::from(folder), &opts).map_err(|e| format!("{folder}: {e}"))?;
        eprintln!("{folder}: {} files, {} folders, {} unreadable", s.files, s.dirs, s.errors);
    }
    let scan_ms = t0.elapsed().as_secs_f64() * 1e3;
    t.shrink_to_fit();
    let t1 = Instant::now();
    t.save(&PathBuf::from(out)).map_err(|e| e.to_string())?;
    let size = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    eprintln!(
        "{} entries in {scan_ms:.0} ms; {:.1} MiB in memory; snapshot {:.1} MiB written in {:.0} ms",
        t.len(),
        t.memory_bytes() as f64 / 1048576.0,
        size as f64 / 1048576.0,
        t1.elapsed().as_secs_f64() * 1e3
    );
    Ok(())
}

/// Index an NTFS volume from its MFT and store the journal cursor next to
/// the snapshot (`<snapshot>.<letter>.lrvol`).
#[cfg(windows)]
fn index_ntfs(t: &mut FileTable, volume: &str, snapshot: &std::path::Path) -> R {
    let letter = volume.chars().next().filter(char::is_ascii_alphabetic).ok_or("--ntfs expects a drive letter")?.to_ascii_uppercase();
    let t0 = Instant::now();
    let file = lr_ntfs::win::open_volume(letter).map_err(|e| format!("{letter}: {e}"))?;
    let journal = lr_ntfs::win::query_journal(&file).map_err(|e| format!("{letter}: USN journal: {e}"))?;
    let mut reader = lr_ntfs::mft::MftReader::open(&file).map_err(|e| format!("{letter}: {e}"))?;
    let mut b = lr_ntfs::volume::VolumeBuilder::new(t, &format!("{letter}:"));
    let summary = reader.for_each(|e| b.add(e)).map_err(|e| format!("{letter}: {e}"))?;
    let mut vi = b.finish();
    vi.journal_id = journal.journal_id;
    vi.next_usn = journal.next_usn;
    let state = snapshot.with_extension(format!("{letter}.lrvol"));
    vi.save(&state).map_err(|e| format!("{}: {e}", state.display()))?;
    eprintln!(
        "{letter}: {} entries from {} MFT records ({} corrupt) in {:.0} ms",
        vi.len(),
        summary.records,
        summary.corrupt,
        t0.elapsed().as_secs_f64() * 1e3
    );
    Ok(())
}

#[cfg(not(windows))]
fn index_ntfs(_t: &mut FileTable, _volume: &str, _snapshot: &std::path::Path) -> R {
    Err("--ntfs is only available on Windows".into())
}

fn cmd_info(raw: &[String]) -> R {
    let a = Args::parse(raw)?;
    let path = a.positional.first().ok_or("missing <snapshot>")?;
    let (t, ms) = load(path)?;
    let dirs = t.live_ids().filter(|&i| t.is_dir(i)).count();
    println!("entries: {} ({} folders, {} files)", t.len(), dirs, t.len() - dirs);
    println!("roots:");
    for r in t.roots() {
        println!("  {}", t.name(r));
    }
    println!("memory: {:.1} MiB, load: {ms:.1} ms", t.memory_bytes() as f64 / 1048576.0);
    Ok(())
}

/// Build engine parameters from a user query string.
fn params_from(a: &Args, query: &str) -> Result<SearchParams, String> {
    let kind = if a.has("--fuzzy") { MatcherKind::Fuzzy } else { MatcherKind::Keyword };
    let q = parse(query);
    let mut only_in_paths = a.all("--in");
    if let Some(d) = &q.drive_root {
        only_in_paths.push(d.clone());
    }
    Ok(SearchParams {
        query: q.name_query,
        kind,
        max_results: a.num("-n", 20)?,
        only_in_paths,
        folder_parts: q.folder_parts.into_iter().map(|g| g.into_iter().map(|s| (s, MatcherKind::Keyword)).collect()).collect(),
        search_files: !a.has("--folders"),
        search_folders: !a.has("--files"),
        include_low_priority: a.has("--low"),
        extensions: a.get("--ext").map(|e| e.split(';').map(str::to_string).collect()).unwrap_or_default(),
        ..Default::default()
    })
}

fn cmd_search(raw: &[String]) -> R {
    let a = Args::parse(raw)?;
    let (path, query) = match &a.positional[..] {
        [p, q, ..] => (p, q),
        _ => return Err("usage: lr search <snapshot> <query>".into()),
    };
    let (t, load_ms) = load(path)?;
    let params = params_from(&a, query)?;
    lr_matcher::warm_up();
    let threads = a.num("--threads", default_threads())?;
    let t0 = Instant::now();
    let mut out = search(&t, &params, threads, None);
    let search_ms = t0.elapsed().as_secs_f64() * 1e3;
    let n = out.hits.len();
    let details = page(&t, &mut out.hits, SortBy::Score, true, 0, n);
    if a.has("--json") {
        for d in &details {
            println!("{}", json::detail(d));
        }
    } else {
        for d in &details {
            println!("{:>7}  {}{}", d.match_score, d.path, if d.is_folder { "\\" } else { "" });
        }
    }
    eprintln!("{} of {} matches; search {search_ms:.2} ms (load {load_ms:.0} ms, {threads} threads)", n, out.total);
    Ok(())
}

fn cmd_bench(raw: &[String]) -> R {
    let a = Args::parse(raw)?;
    let (path, qfile) = match &a.positional[..] {
        [p, q, ..] => (p, q),
        _ => return Err("usage: lr bench <snapshot> <queries.txt>".into()),
    };
    let (t, load_ms) = load(path)?;
    let queries: Vec<String> = std::fs::read_to_string(qfile)
        .map_err(|e| format!("{qfile}: {e}"))?
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
        .collect();
    let rounds = a.num("--rounds", 5)?;
    let threads = a.num("--threads", default_threads())?;
    lr_matcher::warm_up();
    if a.has("--typing") {
        return bench_typing(&t, &a, &queries, threads, load_ms);
    }
    let mut samples: Vec<f64> = Vec::new();
    println!("{:<24} {:>9} {:>10} {:>10}", "query", "matches", "best ms", "median ms");
    for q in &queries {
        let params = params_from(&a, q)?;
        let mut times = Vec::with_capacity(rounds);
        let mut total = 0;
        for _ in 0..rounds {
            let t0 = Instant::now();
            let out = search(&t, &params, threads, None);
            times.push(t0.elapsed().as_secs_f64() * 1e3);
            total = out.total;
        }
        times.sort_by(f64::total_cmp);
        println!("{:<24} {:>9} {:>10.2} {:>10.2}", truncate(q, 24), total, times[0], times[times.len() / 2]);
        samples.extend(times);
    }
    samples.sort_by(f64::total_cmp);
    let pct = |p: f64| samples[((samples.len() - 1) as f64 * p) as usize];
    println!(
        "\n{} entries, load {load_ms:.0} ms, {threads} threads: p50 {:.2} ms, p90 {:.2} ms, p99 {:.2} ms, max {:.2} ms",
        t.len(),
        pct(0.5),
        pct(0.9),
        pct(0.99),
        samples[samples.len() - 1]
    );
    Ok(())
}

/// Run raw name queries (no query-syntax parsing, like the oracle) and
/// print one JSON line per query in the oracle's format.
fn cmd_batch(raw: &[String]) -> R {
    let a = Args::parse(raw)?;
    let (path, qfile) = match &a.positional[..] {
        [p, q, ..] => (p, q),
        _ => return Err("usage: lr batch <snapshot> <queries.txt>".into()),
    };
    let (t, _) = load(path)?;
    let n = a.num("-n", 20)?;
    let kind = if a.has("--fuzzy") { MatcherKind::Fuzzy } else { MatcherKind::Keyword };
    lr_matcher::warm_up();
    let text = std::fs::read_to_string(qfile).map_err(|e| format!("{qfile}: {e}"))?;
    for q in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
        let params = SearchParams { query: q.to_string(), kind, max_results: n, ..Default::default() };
        let t0 = Instant::now();
        let mut out = search(&t, &params, default_threads(), None);
        let ms = t0.elapsed().as_secs_f64() * 1e3;
        let len = out.hits.len();
        let details = page(&t, &mut out.hits, SortBy::Score, true, 0, len);
        let mut line = String::from("{\"query\":");
        json::escape(q, &mut line);
        line.push_str(&format!(",\"total\":{},\"ms\":{ms:.3},\"results\":[", out.total));
        for (i, d) in details.iter().enumerate() {
            if i > 0 {
                line.push(',');
            }
            line.push_str("{\"path\":");
            json::escape(&d.path, &mut line);
            line.push_str(&format!(
                ",\"is_folder\":{},\"match_score\":{},\"combined_score\":{},\"priority\":{}}}",
                d.is_folder, d.match_score, d.combined_score, d.priority as u8
            ));
        }
        line.push_str("]}");
        println!("{line}");
    }
    Ok(())
}

/// Import a Listary profile into our settings (the profile is only read).
fn cmd_import(raw: &[String]) -> R {
    let a = Args::parse(raw)?;
    let dir = match a.positional.first() {
        Some(d) => PathBuf::from(d),
        None => PathBuf::from(std::env::var_os("APPDATA").ok_or("APPDATA not set; pass the Settings directory")?)
            .join(r"Listary\UserProfile\Settings"),
    };
    let store = lr_settings::Store::default_location();
    let mut settings = store.load_settings().map_err(|e| e.to_string())?;
    let mut history = store.load_history().map_err(|e| e.to_string())?;
    let r = lr_settings::import::import_listary(&dir, &mut settings, &mut history).map_err(|e| e.to_string())?;
    println!(
        "settings {}, search filters {}, web searches {}, commands {}, favorites {}, folder priorities {}, history paths {}",
        r.settings, r.search_filters, r.web_searches, r.commands, r.favorites, r.folder_priorities, r.history_paths
    );
    for n in &r.notes {
        println!("note: {n}");
    }
    if a.has("--save") {
        store.save_settings(&settings).map_err(|e| e.to_string())?;
        store.save_history(&history).map_err(|e| e.to_string())?;
        println!("saved to {}", store.dir().display());
    }
    Ok(())
}

/// Simulate typing each query one char at a time; each keystroke refines
/// the previous keystroke's matches when the query only grew.
fn bench_typing(t: &FileTable, a: &Args, queries: &[String], threads: usize, load_ms: f64) -> R {
    let mut samples: Vec<f64> = Vec::new();
    let mut first: Vec<f64> = Vec::new();
    for q in queries.iter().filter(|q| !q.contains(['\\', '/', ':'])) {
        let chars: Vec<char> = q.chars().collect();
        let mut prev: Option<(String, Vec<lr_index::EntryId>)> = None;
        for k in 1..=chars.len() {
            let typed: String = chars[..k].iter().collect();
            let params = SearchParams { query: typed.clone(), ..params_from(a, &typed)? };
            let t0 = Instant::now();
            let subset = prev.as_ref().filter(|(p, _)| typed.starts_with(p.as_str())).map(|(_, ids)| ids.as_slice());
            let (_, ids) = lr_search::search_ex(t, &params, threads, None, subset, true);
            let ms = t0.elapsed().as_secs_f64() * 1e3;
            if k == 1 {
                first.push(ms);
            } else {
                samples.push(ms);
            }
            prev = Some((typed, ids.unwrap_or_default()));
        }
    }
    let pct = |v: &mut Vec<f64>, p: f64| {
        v.sort_by(f64::total_cmp);
        v.get(((v.len().max(1) - 1) as f64 * p) as usize).copied().unwrap_or(0.0)
    };
    println!("{} entries, load {load_ms:.0} ms, {threads} threads", t.len());
    println!("first keystroke:      p50 {:.2} ms, p99 {:.2} ms (n={})", pct(&mut first, 0.5), pct(&mut first, 0.99), first.len());
    println!("following keystrokes: p50 {:.2} ms, p90 {:.2} ms, p99 {:.2} ms (n={})", pct(&mut samples, 0.5), pct(&mut samples, 0.9), pct(&mut samples, 0.99), samples.len());
    Ok(())
}

fn truncate(s: &str, n: usize) -> String {
    if s.chars().count() <= n { s.to_string() } else { s.chars().take(n - 1).chain(['…']).collect() }
}
