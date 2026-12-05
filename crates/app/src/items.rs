//! Launcher result items and the query pipeline that produces them.
//!
//! Sources, in display order: exact command / web-search keywords, the
//! "current folder" actions, applications (Start Menu shortcuts), favorites
//! and recent folders, then files from the index. File ranking uses the
//! match score plus the usage-history boost (frecency and earlier picks for
//! the same query), packed like the reference's combined score.

use lr_index::FileTable;
use lr_matcher::{Matcher, MatcherKind};
use lr_search::{SearchParams, parse, search_ex};
use lr_settings::{History, Settings};
use std::ops::Range;
use std::sync::atomic::AtomicBool;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    App,
    File,
    Folder,
    Command,
    Web,
    Favorite,
    Recent,
    /// An action on a file / folder (action mode).
    Action,
    /// A non-selectable group title (action mode).
    Header,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    pub kind: Kind,
    pub title: String,
    pub subtitle: String,
    /// What executing the item opens (path, URL, program).
    pub target: String,
    pub args: String,
    pub run_as_admin: bool,
    /// Built-in command id (`options`, `rebuild`, ...).
    pub builtin: Option<String>,
    /// Byte ranges of `title` to highlight.
    pub highlight: Vec<Range<usize>>,
    pub score: i64,
    /// Symbol drawn instead of a shell icon (Segoe MDL2 Assets).
    pub glyph: Option<&'static str>,
}

impl Item {
    pub(crate) fn new(kind: Kind, title: impl Into<String>, subtitle: impl Into<String>, target: impl Into<String>) -> Item {
        Item {
            kind,
            title: title.into(),
            subtitle: subtitle.into(),
            target: target.into(),
            args: String::new(),
            run_as_admin: false,
            builtin: None,
            highlight: Vec::new(),
            score: 0,
            glyph: None,
        }
    }

    #[cfg_attr(not(windows), allow(dead_code))] // used by the Windows UI modules
    pub fn is_path(&self) -> bool {
        matches!(self.kind, Kind::File | Kind::Folder | Kind::App | Kind::Favorite | Kind::Recent)
    }

    /// A file or folder result for `path` (used outside the launcher).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn path_item(kind: Kind, name: &str, path: &str) -> Item {
        Item::new(kind, name, "", path)
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn is_folder(&self) -> bool {
        matches!(self.kind, Kind::Folder | Kind::Favorite | Kind::Recent)
    }

    /// Rows the selection can land on.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn selectable(&self) -> bool {
        self.kind != Kind::Header
    }
}

/// Everything a query needs besides the text.
pub struct Context<'a> {
    pub files: &'a FileTable,
    pub apps: &'a FileTable,
    pub settings: &'a Settings,
    pub history: &'a History,
    /// Folder of the window the launcher was invoked over (Explorer / file dialog).
    pub current_folder: Option<&'a str>,
    pub threads: usize,
    pub now: u64,
    /// Changes whenever the file index changes (invalidates [`FileCache`]).
    pub index_generation: u64,
}

/// Matches of the previous keystroke, reused when the query only grew.
#[derive(Default)]
pub struct FileCache {
    query: String,
    kind: Option<MatcherKind>,
    generation: u64,
    flags: (bool, bool, bool),
    ids: Vec<lr_index::EntryId>,
}

pub struct Results {
    pub items: Vec<Item>,
    pub total_files: usize,
}

pub fn run(query: &str, ctx: &Context<'_>, cancel: &AtomicBool, cache: &mut FileCache) -> Results {
    let mut items = Vec::new();
    let trimmed = query.trim_start();
    if trimmed.is_empty() {
        recent(ctx, &mut items);
        return Results { items, total_files: 0 };
    }
    keyword_items(trimmed, ctx, &mut items);
    apps(trimmed, ctx, &mut items);
    favorites(trimmed, ctx, &mut items);
    let total_files = files(trimmed, ctx, cancel, cache, &mut items);
    // A Start Menu shortcut found as an app is not listed again as a file.
    let app_targets: Vec<String> = items.iter().filter(|i| i.kind == Kind::App).map(|i| i.target.to_lowercase()).collect();
    if !app_targets.is_empty() {
        items.retain(|i| i.kind != Kind::File || !app_targets.contains(&i.target.to_lowercase()));
    }
    let shown = items.iter().filter(|i| matches!(i.kind, Kind::File | Kind::Folder)).count();
    if total_files > shown {
        // The reference's "More results for …": every match, in the search window.
        let mut it = Item::new(Kind::Command, format!("Show all {total_files} results"), "in the search window   ·   or press the launcher hotkey again", "");
        it.builtin = Some("search_window".into());
        it.args = query.trim().to_string();
        items.push(it);
    }
    Results { items, total_files }
}

/// `keyword rest` → web search / command items.
fn keyword_items(q: &str, ctx: &Context<'_>, out: &mut Vec<Item>) {
    let (kw, rest) = match q.split_once(' ') {
        Some((k, r)) => (k, r.trim()),
        None => (q, ""),
    };
    if let Some(w) = ctx.settings.web_search(kw) {
        let has_query = w.url.contains("{query}");
        if !has_query || !rest.is_empty() {
            let url = w.url.replace("{query}", &percent_encode(rest));
            let title = if has_query { format!("Search {} for \"{}\"", w.title, rest) } else { w.title.clone() };
            let mut it = Item::new(Kind::Web, title, url.clone(), url);
            it.score = i64::MAX - 2;
            out.push(it);
        }
    }
    if let Some(c) = ctx.settings.command(kw) {
        let mut it = Item::new(Kind::Command, c.title.clone(), format!("{} {}", c.path, c.parameters).trim().to_string(), crate::portable::expand_env(&c.path));
        it.args = crate::portable::expand_env(&c.parameters.replace("{query}", rest));
        it.run_as_admin = c.run_as_admin;
        it.builtin = c.builtin.clone();
        if let Some(b) = &c.builtin {
            it.subtitle = match b.as_str() {
                "mkdir" | "touch" | "parent" => ctx.current_folder.unwrap_or("(no current folder)").to_string(),
                _ => "built-in".into(),
            };
            it.args = rest.to_string();
        }
        it.score = i64::MAX - 1;
        out.push(it);
    }
}

fn apps(q: &str, ctx: &Context<'_>, out: &mut Vec<Item>) {
    let m = Matcher::new(q, MatcherKind::Fuzzy);
    let t = ctx.apps;
    let mut scored: Vec<(i64, lr_index::EntryId, Vec<Range<usize>>)> = Vec::new();
    for id in t.live_ids() {
        if t.is_dir(id) || t.is_root(id) || !m.may_match(t.mask(id)) {
            continue;
        }
        let name = display_name(t.name(id));
        if let Some(hit) = m.find(name) {
            if hit.score <= 1 {
                continue;
            }
            let path = t.path(id);
            let boost = ctx.history.boost(&path, ctx.now) + ctx.history.pick_boost(q, &path, ctx.now);
            scored.push(((hit.score as i64) << 20 | boost as i64, id, hit.ranges));
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0));
    let mut seen: Vec<String> = Vec::new();
    for (score, id, ranges) in scored {
        let name = display_name(t.name(id)).to_string();
        if seen.iter().any(|s| s.eq_ignore_ascii_case(&name)) {
            continue; // same shortcut in the user and the common Start Menu
        }
        seen.push(name.clone());
        let path = t.path(id);
        let mut it = Item::new(Kind::App, name, path.clone(), path);
        it.highlight = ranges;
        it.score = score;
        out.push(it);
        if seen.len() >= 3 {
            break;
        }
    }
}

/// App display name: shortcut file name without `.lnk` / `.url` / `.exe`.
pub fn display_name(name: &str) -> &str {
    for ext in [".lnk", ".url", ".exe", ".appref-ms"] {
        if name.len() > ext.len() && name[name.len() - ext.len()..].eq_ignore_ascii_case(ext) {
            return &name[..name.len() - ext.len()];
        }
    }
    name
}

fn favorites(q: &str, ctx: &Context<'_>, out: &mut Vec<Item>) {
    let m = Matcher::new(q, MatcherKind::Fuzzy);
    for f in &ctx.settings.favorites {
        let name = f.display_name();
        if let Some(hit) = m.find(&name) {
            let mut it = Item::new(Kind::Favorite, name, f.path.clone(), lr_settings::model::shell_form(&f.path));
            it.highlight = hit.ranges;
            it.score = hit.score as i64;
            out.push(it);
        }
    }
}

fn recent(ctx: &Context<'_>, out: &mut Vec<Item>) {
    // The user's own favorites (the built-in places are in the menus).
    for f in ctx.settings.favorites.iter().filter(|f| !f.is_default()) {
        out.push(Item::new(Kind::Favorite, f.display_name(), f.path.clone(), lr_settings::model::shell_form(&f.path)));
    }
    for p in ctx.history.recent_folders(8) {
        let name = p.path.rsplit(['\\', '/']).find(|s| !s.is_empty()).unwrap_or(&p.path).to_string();
        out.push(Item::new(Kind::Recent, name, p.path.clone(), p.path.clone()));
    }
}

/// Search parameters for a file query: name part, folder parts (`a\\ b\\ x`),
/// drive roots (`c:\\ x`) and filter keywords (`doc: x`). `None` when there
/// is nothing to search for.
pub fn file_params(q: &str, settings: &Settings, now: u64) -> Option<SearchParams> {
    let parsed = parse(q);
    let s = &settings.search;
    let kind = if s.fuzzy { MatcherKind::Fuzzy } else { MatcherKind::Keyword };
    let mut params = SearchParams {
        query: parsed.name_query.clone(),
        kind,
        max_results: (s.max_results as usize).max(10) * 2,
        folder_parts: parsed.folder_parts.iter().map(|g| g.iter().map(|p| (p.clone(), MatcherKind::Keyword)).collect()).collect(),
        include_low_priority: s.include_low_priority,
        ..Default::default()
    };
    if let Some(d) = &parsed.drive_root {
        params.only_in_paths.push(d.trim_end_matches('\\').to_string());
    }
    for f in parsed.filters.iter().filter_map(|k| settings.filter(k)) {
        apply_filter(&mut params, f, now);
    }
    if params.query.trim().is_empty() && params.folder_parts.is_empty() && parsed.filters.is_empty() {
        return None;
    }
    Some(params)
}

/// Narrow `params` by a search filter (kind, extensions, folders, extra query, age).
pub fn apply_filter(params: &mut SearchParams, f: &lr_settings::model::SearchFilter, now: u64) {
    params.search_files &= f.search_for_files;
    params.search_folders &= f.search_for_folders;
    if !f.extensions.is_empty() {
        params.extensions = f.extensions.split(';').map(str::trim).filter(|e| !e.is_empty()).map(str::to_string).collect();
    }
    params.only_in_paths.extend(f.search_in_folders.split(';').map(str::trim).filter(|p| !p.is_empty()).map(str::to_string));
    if !f.extra_query.is_empty() {
        params.query = format!("{} {}", f.extra_query, params.query).trim().to_string();
    }
    if let Some(days) = f.modified_within_days {
        restrict_age(params, days, now);
    }
}

/// Keep only entries modified within the last `days` days.
pub fn restrict_age(params: &mut SearchParams, days: u32, now: u64) {
    let now = now.min(u32::MAX as u64) as u32;
    let from = now.saturating_sub(days.saturating_mul(86_400));
    params.modified_range = Some(match params.modified_range {
        Some((a, b)) => (a.max(from), b),
        None => (from, u32::MAX),
    });
}

/// File search with filters (`doc: x`), folder parts and the history boost.
fn files(q: &str, ctx: &Context<'_>, cancel: &AtomicBool, cache: &mut FileCache, out: &mut Vec<Item>) -> usize {
    let s = &ctx.settings.search;
    let Some(params) = file_params(q, ctx.settings, ctx.now) else { return 0 };
    let kind = params.kind;
    // Plain name queries can refine the previous keystroke's matches.
    let plain = params.folder_parts.is_empty() && params.only_in_paths.is_empty() && params.extensions.is_empty() && params.modified_range.is_none();
    let flags = (params.search_files, params.search_folders, params.include_low_priority);
    let reuse = plain
        && cache.kind == Some(kind)
        && cache.generation == ctx.index_generation
        && cache.flags == flags
        && !cache.query.is_empty()
        && params.query.starts_with(&cache.query);
    let subset = reuse.then_some(cache.ids.as_slice());
    let (outcome, matched) = search_ex(ctx.files, &params, ctx.threads, Some(cancel), subset, plain);
    if let Some(ids) = matched.filter(|_| !outcome.cancelled) {
        *cache = FileCache { query: params.query.clone(), kind: Some(kind), generation: ctx.index_generation, flags, ids };
    } else if !plain {
        *cache = FileCache::default();
    }
    let t = ctx.files;
    let mut hits: Vec<(i64, lr_index::EntryId, String)> = outcome
        .hits
        .iter()
        .map(|h| {
            let path = t.path(h.id);
            let boost = if s.use_combined_score {
                ctx.history.boost(&path, ctx.now) as i64 + ctx.history.pick_boost(q, &path, ctx.now) as i64
            } else {
                0
            };
            ((h.score as i64 + (1 << 23)) << 32 | boost, h.id, path)
        })
        .collect();
    hits.sort_by(|a, b| b.0.cmp(&a.0));
    hits.truncate(s.max_results as usize);
    let m = Matcher::new(&params.query, kind);
    for (score, id, path) in hits {
        let name = t.name(id).to_string();
        let parent = t.parent_path(id);
        let kind = if t.is_dir(id) { Kind::Folder } else { Kind::File };
        let mut it = Item::new(kind, name.clone(), parent, path);
        it.highlight = m.find(&name).map(|h| h.ranges).unwrap_or_default();
        it.score = score;
        out.push(it);
    }
    outcome.total
}

// ---------------------------------------------------------------- actions

/// What an action item does (`Item::builtin` carries `act:<id>`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(windows), allow(dead_code))]
pub enum ActionId {
    OpenFolder,
    Copy,
    Cut,
    CopyPath,
    CopyName,
    RunAsAdmin,
    /// `Settings::actions[i]`.
    Custom(usize),
    /// A Windows context-menu command (offset from the first command id).
    Shell(u32),
}

impl ActionId {
    fn encode(self) -> String {
        match self {
            ActionId::OpenFolder => "act:open_folder".into(),
            ActionId::Copy => "act:copy".into(),
            ActionId::Cut => "act:cut".into(),
            ActionId::CopyPath => "act:copy_path".into(),
            ActionId::CopyName => "act:copy_name".into(),
            ActionId::RunAsAdmin => "act:admin".into(),
            ActionId::Custom(i) => format!("act:custom:{i}"),
            ActionId::Shell(c) => format!("act:shell:{c}"),
        }
    }

    #[cfg_attr(not(windows), allow(dead_code))]
    pub fn decode(s: &str) -> Option<ActionId> {
        let rest = s.strip_prefix("act:")?;
        Some(match rest {
            "open_folder" => ActionId::OpenFolder,
            "copy" => ActionId::Copy,
            "cut" => ActionId::Cut,
            "copy_path" => ActionId::CopyPath,
            "copy_name" => ActionId::CopyName,
            "admin" => ActionId::RunAsAdmin,
            _ => {
                if let Some(i) = rest.strip_prefix("custom:") {
                    ActionId::Custom(i.parse().ok()?)
                } else {
                    ActionId::Shell(rest.strip_prefix("shell:")?.parse().ok()?)
                }
            }
        })
    }
}

/// Extensions that "Run as administrator" makes sense for.
const RUNNABLE: [&str; 9] = ["exe", "lnk", "bat", "cmd", "msi", "ps1", "com", "msc", "appref-ms"];

/// The action list for `target` (the reference's action mode): built-in
/// actions, the user's actions, then the Windows context menu (`shell`:
/// `None` while it is still loading). `query` filters by title.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn action_items(target: &Item, settings: &Settings, shell: Option<&[(String, u32)]>, query: &str) -> Vec<Item> {
    let ext = target.target.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    let runnable = target.kind == Kind::App || (!target.is_folder() && RUNNABLE.contains(&ext.as_str()));
    let mut built: Vec<(ActionId, String, &'static str, &'static str)> = vec![
        (ActionId::OpenFolder, "Open containing folder".into(), "Ctrl+Enter", "\u{E838}"),
        (ActionId::Copy, "Copy".into(), "", "\u{E8C8}"),
        (ActionId::Cut, "Cut".into(), "", "\u{E8C6}"),
        (ActionId::CopyPath, "Copy path".into(), "Ctrl+Shift+C", "\u{E71B}"),
        (ActionId::CopyName, if target.is_folder() { "Copy folder name".into() } else { "Copy file name".into() }, "", "\u{E8AC}"),
    ];
    if runnable {
        built.push((ActionId::RunAsAdmin, "Run as administrator".into(), "Shift+Enter", "\u{E7EF}"));
    }
    for (i, a) in settings.actions.iter().enumerate().filter(|(_, a)| a.enabled) {
        built.push((ActionId::Custom(i), a.title.clone(), "", "\u{E756}"));
    }
    let q = query.trim();
    let m = (!q.is_empty()).then(|| Matcher::new(q, MatcherKind::Fuzzy));
    let make = |id: ActionId, title: String, hint: &str, glyph: &'static str| -> Option<Item> {
        let highlight = match &m {
            Some(m) => m.find(&title)?.ranges,
            None => Vec::new(),
        };
        let mut it = Item::new(Kind::Action, title, hint, target.target.clone());
        it.builtin = Some(id.encode());
        it.glyph = Some(glyph);
        it.highlight = highlight;
        Some(it)
    };
    let mut out: Vec<Item> = built.into_iter().filter_map(|(id, t, h, g)| make(id, t, h, g)).collect();
    match shell {
        None => {
            out.push(Item::new(Kind::Header, "Context menu", "", ""));
            if m.is_none() {
                out.push(Item::new(Kind::Header, "Loading…", "", ""));
            }
        }
        Some(entries) => {
            let found: Vec<Item> = entries.iter().filter_map(|(t, c)| make(ActionId::Shell(*c), t.clone(), "", "\u{E712}")).collect();
            if !found.is_empty() {
                out.push(Item::new(Kind::Header, "Context menu", "", ""));
                out.extend(found);
            }
        }
    }
    out
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            b' ' => out.push_str("%20"),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use lr_core::FileAttributes;

    #[test]
    fn actions() {
        let s = Settings::default();
        let file = Item::new(Kind::File, "setup.exe", r"C:\dl", r"C:\dl\setup.exe");
        let titles = |v: &[Item]| v.iter().map(|i| i.title.clone()).collect::<Vec<_>>();
        let all = action_items(&file, &s, None, "");
        assert_eq!(titles(&all)[..6], ["Open containing folder", "Copy", "Cut", "Copy path", "Copy file name", "Run as administrator"]);
        assert!(all.iter().any(|i| i.title == "Edit with VS Code"));
        assert_eq!(all.last().unwrap().kind, Kind::Header); // "Loading…"
        for it in all.iter().filter(|i| i.kind == Kind::Action) {
            assert_eq!(ActionId::decode(it.builtin.as_deref().unwrap()).map(|a| a.encode()), it.builtin);
        }
        // Folders: no "Run as administrator"; the context menu fills in later.
        let folder = Item::new(Kind::Folder, "docs", r"C:\", r"C:\docs");
        let shell = vec![("Open in Terminal".to_string(), 7u32), ("Properties".to_string(), 9)];
        let v = action_items(&folder, &s, Some(&shell), "");
        assert!(!v.iter().any(|i| i.title == "Run as administrator"));
        assert_eq!(titles(&v)[v.len() - 3..], ["Context menu", "Open in Terminal", "Properties"]);
        // Typing filters every group.
        let v = action_items(&folder, &s, Some(&shell), "prop");
        assert_eq!(titles(&v), ["Context menu", "Properties"]);
        assert_eq!(ActionId::decode(v[1].builtin.as_deref().unwrap()), Some(ActionId::Shell(9)));
        let v = action_items(&folder, &s, Some(&shell), "cp");
        assert!(titles(&v).contains(&"Copy path".to_string()));
    }

    #[test]
    fn pipeline() {
        let mut files = FileTable::new();
        let r = files.add_root("C:", 0);
        let docs = files.push(r, "docs", FileAttributes(FileAttributes::DIRECTORY), 0);
        files.push(docs, "Annual Report.docx", FileAttributes(FileAttributes::ARCHIVE), 0);
        files.push(docs, "report.png", FileAttributes(FileAttributes::ARCHIVE), 0);
        let mut apps = FileTable::new();
        let sm = apps.add_root("C:\\Start Menu", 0);
        apps.push(sm, "Visual Studio Code.lnk", FileAttributes(FileAttributes::ARCHIVE), 0);
        let settings = Settings::default();
        let history = History::default();
        let ctx = Context { files: &files, apps: &apps, settings: &settings, history: &history, current_folder: None, threads: 1, now: 0, index_generation: 0 };
        let cancel = AtomicBool::new(false);
        let mut cache = FileCache::default();

        let r = run("vsc", &ctx, &cancel, &mut cache);
        assert_eq!(r.items[0].kind, Kind::App);
        assert_eq!(r.items[0].title, "Visual Studio Code");

        let r = run("doc: report", &ctx, &cancel, &mut cache);
        let titles: Vec<&str> = r.items.iter().filter(|i| i.kind == Kind::File).map(|i| i.title.as_str()).collect();
        assert_eq!(titles, vec!["Annual Report.docx"]);

        let r = run("g rust lang", &ctx, &cancel, &mut cache);
        assert_eq!(r.items[0].kind, Kind::Web);
        assert!(r.items[0].target.ends_with("q=rust%20lang"));

        let r = run("cmd", &ctx, &cancel, &mut cache);
        assert_eq!(r.items[0].kind, Kind::Command);

        // Incremental: "rep" then "repo" reuses the cached matches.
        let a = run("rep", &ctx, &cancel, &mut cache);
        let b = run("repo", &ctx, &cancel, &mut cache);
        let fresh = run("repo", &ctx, &cancel, &mut FileCache::default());
        assert!(a.total_files >= b.total_files);
        assert_eq!(b.items, fresh.items);
    }
}
