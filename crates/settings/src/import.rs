//! Read-only import of a Listary profile (`%APPDATA%\Listary\UserProfile\Settings`).
//!
//! List sections there are diffs against built-in defaults:
//! `{ "Deletions": [...], "Moves": [...], "Insertions": [...], "Updates": [{ "Id", "UpdatedProperties" }] }`.
//! Our defaults use the same ids for the items both applications ship, so
//! updates and deletions of default search filters carry over; inserted
//! items are imported as they are. Property names are matched
//! case-insensitively. Nothing is ever written back to the profile.

use crate::history::History;
use crate::model::*;
use serde_json::Value;
use std::path::Path;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportReport {
    pub settings: usize,
    pub search_filters: usize,
    pub web_searches: usize,
    pub commands: usize,
    pub favorites: usize,
    pub folder_priorities: usize,
    pub history_paths: usize,
    pub notes: Vec<String>,
}

#[derive(Debug)]
pub struct ImportError(pub String);

impl std::fmt::Display for ImportError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ImportError {}

fn read_json(path: &Path) -> Result<Value, ImportError> {
    let text = std::fs::read_to_string(path).map_err(|e| ImportError(format!("{}: {e}", path.display())))?;
    serde_json::from_str(text.trim_start_matches('\u{feff}')).map_err(|e| ImportError(format!("{}: {e}", path.display())))
}

/// Case-insensitive member lookup.
fn get<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    v.as_object()?.iter().find(|(k, _)| k.eq_ignore_ascii_case(key)).map(|(_, v)| v)
}

fn get_str(v: &Value, key: &str) -> Option<String> {
    get(v, key).and_then(Value::as_str).map(str::to_string)
}

fn get_bool(v: &Value, key: &str) -> Option<bool> {
    get(v, key).and_then(Value::as_bool)
}

fn path_of<'a>(v: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter().try_fold(v, |cur, k| get(cur, k))
}

/// Diff sections: insertions, updates by id, deleted ids.
struct Diff<'a> {
    insertions: Vec<&'a Value>,
    updates: Vec<(String, &'a Value)>,
    deletions: Vec<String>,
}

fn diff(v: Option<&Value>) -> Diff<'_> {
    let arr = |k| v.and_then(|v| get(v, k)).and_then(Value::as_array).map(|a| a.iter().collect::<Vec<_>>()).unwrap_or_default();
    Diff {
        insertions: arr("Insertions"),
        updates: arr("Updates")
            .into_iter()
            .filter_map(|u| Some((get_str(u, "Id")?.to_lowercase(), get(u, "UpdatedProperties")?)))
            .collect(),
        deletions: arr("Deletions")
            .into_iter()
            .filter_map(|d| d.as_str().map(str::to_string).or_else(|| get_str(d, "Id")))
            .map(|s| s.to_lowercase())
            .collect(),
    }
}

/// `"1.00:00:00"` / `"7.00:00:00"` (.NET TimeSpan) → whole days.
fn timespan_days(s: &str) -> Option<u32> {
    let (days, _) = s.split_once('.')?;
    days.parse().ok()
}

fn apply_filter_props(f: &mut SearchFilter, p: &Value) {
    if let Some(s) = get_str(p, "Name") {
        f.name = s;
    }
    if let Some(s) = get_str(p, "Keyword") {
        f.keyword = s;
    }
    if let Some(b) = get_bool(p, "SearchForFiles") {
        f.search_for_files = b;
    }
    if let Some(b) = get_bool(p, "SearchForFolders") {
        f.search_for_folders = b;
    }
    if let Some(s) = get_str(p, "Extensions") {
        f.extensions = s;
    }
    if let Some(s) = get_str(p, "SearchInFolders") {
        f.search_in_folders = s;
    }
    if let Some(s) = get_str(p, "ExtraQuery") {
        f.extra_query = s;
    }
    if let Some(s) = get_str(p, "DateModifiedRange") {
        f.modified_within_days = timespan_days(&s);
    }
}

/// Merge a Listary profile into `settings` / `history`.
pub fn import_listary(settings_dir: &Path, settings: &mut Settings, history: &mut History) -> Result<ImportReport, ImportError> {
    let mut r = ImportReport::default();
    let prefs = read_json(&settings_dir.join("Preferences.json"))?;

    // Flat `Section.Key` values.
    if let Some(flat) = get(&prefs, "Settings") {
        let mut take = |key: &str, f: &mut dyn FnMut(&Value)| {
            if let Some(v) = get(flat, key) {
                f(v);
                r.settings += 1;
            }
        };
        take("Hotkey.ShowListary", &mut |v| {
            if let Some(s) = v.as_str().filter(|s| !s.is_empty()) {
                settings.hotkeys.show_launcher = s.to_string();
            }
        });
        take("Hotkey.ShowFileSearchWindowHotkey", &mut |v| {
            if let Some(s) = v.as_str() {
                settings.hotkeys.show_file_search = s.to_string();
            }
        });
        take("Hotkey.PressShowListaryHotkeyAgainBehavior", &mut |v| {
            match v.as_str() {
                Some("hide") => settings.hotkeys.again_opens_search_window = false,
                Some("switch_to_file_search") => settings.hotkeys.again_opens_search_window = true,
                _ => {}
            }
        });
        take("Hotkey.QuickSwitch", &mut |v| {
            if let Some(s) = v.as_str().filter(|s| !s.is_empty()) {
                settings.hotkeys.quick_switch = s.to_string();
            }
        });
        take("Hotkey.DisableDoubleCtrlForFullScreenApps", &mut |v| {
            if let Some(b) = v.as_bool() {
                settings.hotkeys.disable_double_ctrl_in_fullscreen = b;
            }
        });
        take("General.EnableAutoQuickSwitch", &mut |v| {
            if let Some(b) = v.as_bool() {
                settings.quick_switch.auto_switch = b;
            }
        });
        take("General.HideWhenLosingFocus", &mut |v| {
            if let Some(b) = v.as_bool() {
                settings.appearance.hide_when_losing_focus = b;
            }
        });
        take("FileSearchWindow.ShowPreview", &mut |v| {
            if let Some(b) = v.as_bool() {
                settings.search_window.show_preview = b;
            }
        });
        for (key, field) in [
            ("FileSearchWindow.WindowWidth", 0usize),
            ("FileSearchWindow.WindowHeight", 1),
            ("FileSearchWindow.PreviewWidth", 2),
            ("FileSearchWindow.SideBarWidth", 3),
        ] {
            take(key, &mut |v| {
                let Some(n) = v.as_f64().filter(|n| *n >= 1.0 && *n < 10_000.0) else { return };
                let w = &mut settings.search_window;
                *[&mut w.width, &mut w.height, &mut w.preview_width, &mut w.sidebar_width][field] = n as u32;
            });
        }
        take("Appearance.Theme", &mut |v| {
            settings.appearance.theme = match v.as_str().or(v.as_i64().map(|i| if i == 1 { "Dark" } else { "Light" })) {
                Some(s) if s.eq_ignore_ascii_case("dark") => Theme::Dark,
                Some(s) if s.eq_ignore_ascii_case("light") => Theme::Light,
                _ => Theme::System,
            };
        });
    }

    // Search filters: defaults share ids, so updates/deletions apply.
    let d = diff(path_of(&prefs, &["DiskSearch", "SearchFilter"]));
    settings.search_filters.retain(|f| !d.deletions.contains(&f.id.to_lowercase()));
    for (id, props) in &d.updates {
        if let Some(f) = settings.search_filters.iter_mut().find(|f| f.id.eq_ignore_ascii_case(id)) {
            apply_filter_props(f, props);
            r.search_filters += 1;
        }
    }
    for item in &d.insertions {
        let mut f = SearchFilter {
            id: get_str(item, "Id").unwrap_or_default().to_lowercase(),
            name: String::new(),
            keyword: String::new(),
            search_for_files: true,
            search_for_folders: true,
            extensions: String::new(),
            search_in_folders: String::new(),
            extra_query: String::new(),
            modified_within_days: None,
        };
        apply_filter_props(&mut f, item);
        if f.keyword.is_empty() {
            r.notes.push(format!("skipped search filter without keyword ({})", f.id));
            continue;
        }
        if f.name.is_empty() {
            f.name = f.keyword.clone();
        }
        settings.search_filters.retain(|x| !x.keyword.eq_ignore_ascii_case(&f.keyword));
        settings.search_filters.push(f);
        r.search_filters += 1;
    }

    // Folder priorities.
    let d = diff(path_of(&prefs, &["DiskSearch", "FolderPriority"]));
    for item in &d.insertions {
        let folder = get_str(item, "Folder").or_else(|| get_str(item, "Path"));
        let priority = get(item, "Priority").and_then(|p| p.as_str().map(str::to_string).or_else(|| p.as_i64().map(|i| i.to_string())));
        let level = match priority.as_deref() {
            Some("Ignored") | Some("0") => PriorityLevel::Ignored,
            Some("Low") | Some("1") => PriorityLevel::Low,
            Some("High") | Some("InternalHigh") | Some("3") | Some("4") => PriorityLevel::High,
            _ => PriorityLevel::Normal,
        };
        if let Some(folder) = folder {
            settings.index.folder_priorities.push(FolderPriority { folder, priority: level });
            r.folder_priorities += 1;
        }
    }

    // Favorites: the defaults share ids, so deletions and renames apply;
    // then the user's own folders.
    let d = diff(path_of(&prefs, &["Menus", "Favorites"]));
    settings.favorites.retain(|f| !d.deletions.contains(&f.id.to_lowercase()));
    for (id, props) in &d.updates {
        if let Some(f) = settings.favorites.iter_mut().find(|f| f.id.eq_ignore_ascii_case(id)) {
            if let Some(n) = get_str(props, "Name") {
                f.name = n;
            }
            if let Some(p) = get_str(props, "Path") {
                f.path = p;
            }
        }
    }
    for item in d.insertions {
        if let Some(path) = get_str(item, "Path") {
            let name = get_str(item, "Name").filter(|n| !n.is_empty()).unwrap_or_else(|| path.rsplit(['\\', '/']).next().unwrap_or(&path).to_string());
            let id = get_str(item, "Id").unwrap_or_else(|| format!("fav-{}", settings.favorites.len()));
            if !settings.favorites.iter().any(|f| f.path.eq_ignore_ascii_case(&path)) {
                settings.favorites.push(Favorite { id, name, path });
                r.favorites += 1;
            }
        }
    }

    // Web searches.
    let d = diff(path_of(&prefs, &["WebSearch", "Items"]));
    for item in d.insertions {
        let (Some(keyword), Some(url)) = (get_str(item, "Keyword"), get_str(item, "Url")) else { continue };
        let title = get_str(item, "Title").filter(|t| !t.is_empty()).unwrap_or_else(|| keyword.clone());
        settings.web_searches.retain(|w| !w.keyword.eq_ignore_ascii_case(&keyword));
        settings.web_searches.push(WebSearch {
            id: get_str(item, "Id").unwrap_or_else(|| format!("web-{keyword}")),
            keyword,
            title,
            url,
            enabled: get_bool(item, "Enabled").unwrap_or(true),
        });
        r.web_searches += 1;
    }

    // Custom commands.
    let d = diff(path_of(&prefs, &["Commands", "Items"]));
    for item in d.insertions {
        let (Some(keyword), Some(path)) = (get_str(item, "Keyword"), get_str(item, "Path")) else { continue };
        settings.commands.retain(|c| !c.keyword.eq_ignore_ascii_case(&keyword));
        settings.commands.push(Command {
            title: get_str(item, "Title").filter(|t| !t.is_empty()).unwrap_or_else(|| keyword.clone()),
            keyword,
            path,
            parameters: get_str(item, "Parameter").unwrap_or_default(),
            working_directory: get_str(item, "WorkingDirectory").unwrap_or_default(),
            run_as_admin: get_bool(item, "RunAsAdmin").unwrap_or(false),
            builtin: None,
        });
        r.commands += 1;
    }

    // Path history (optional file).
    let ph = settings_dir.join("PathHistory.json");
    if ph.exists() {
        let v = read_json(&ph)?;
        for e in get(&v, "Data").and_then(Value::as_array).into_iter().flatten() {
            let (Some(path), Some(time)) = (get_str(e, "Path"), get_str(e, "AccessTime")) else { continue };
            let Some(secs) = parse_iso8601(&time) else { continue };
            history.record_open(&path, get_bool(e, "IsFolder").unwrap_or(false), secs);
            r.history_paths += 1;
        }
    }
    Ok(r)
}

/// Minimal ISO-8601 parser (`YYYY-MM-DDThh:mm:ss[.fff][Z|±hh:mm]`) → Unix seconds.
pub fn parse_iso8601(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || !(b[10] == b'T' || b[10] == b' ') {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, se) = (num(11..13)?, num(14..16)?, num(17..19)?);
    // Days from civil (Howard Hinnant's algorithm).
    let y2 = if mo <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let doy = (153 * (mo + if mo > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let mut secs = days * 86_400 + h * 3600 + mi * 60 + se;
    // Timezone suffix after optional fraction.
    let rest = &s[19..];
    let rest = rest.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    if let Some(tz) = rest.strip_prefix(['+', '-']) {
        let sign = if rest.starts_with('-') { -1 } else { 1 };
        let off = tz.get(0..2)?.parse::<i64>().ok()? * 3600 + tz.get(3..5).and_then(|m| m.parse::<i64>().ok()).unwrap_or(0) * 60;
        secs -= sign * off;
    }
    u64::try_from(secs).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso8601() {
        assert_eq!(parse_iso8601("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso8601("2026-12-04T19:00:00.1234567+08:00"), Some(1_796_382_000));
        assert_eq!(parse_iso8601("garbage"), None);
    }

    #[test]
    fn imports_synthetic_profile() {
        let dir = std::env::temp_dir().join(format!("lr-import-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let prefs = r#"{
          "Settings": { "Hotkey.ShowListary": "Ctrl+Alt+Space", "General.EnableAutoQuickSwitch": false, "Appearance.Theme": "Dark", "FileSearchWindow.ShowPreview": false, "FileSearchWindow.WindowWidth": 1234.0, "Hotkey.PressShowListaryHotkeyAgainBehavior": "hide" },
          "DiskSearch": {
            "SearchFilter": {
              "Deletions": ["d44bbf81-ec87-4dce-8451-eab928f1c0c8"],
              "Updates": [{ "Id": "588A96B5-B583-41A0-8C8B-6F7F9557C079", "UpdatedProperties": { "Extensions": "md;txt" } }],
              "Insertions": [{ "Id": "aaaa", "Name": "Projects", "Keyword": "proj", "SearchInFolders": "D:\\Projects", "SearchForFiles": false, "DateModifiedRange": "7.00:00:00" }],
              "Moves": []
            },
            "FolderPriority": { "Insertions": [{ "Folder": "C:\\Windows", "Priority": "Low" }] }
          },
          "Menus": { "Favorites": { "Insertions": [{ "Id": "f1", "Name": "", "Path": "D:\\Work" }], "Deletions": ["FFAB8ECB-899A-47C0-9C0D-0BC3F7F26D6C"], "Updates": [{ "Id": "75864775-974B-4763-A9CE-3A3560323666", "UpdatedProperties": { "Name": "Home" } }] } },
          "WebSearch": { "Items": { "Insertions": [{ "Keyword": "ddg", "Url": "https://duckduckgo.com/?q={query}", "Title": "DuckDuckGo" }] } },
          "Commands": { "Items": { "Insertions": [{ "Keyword": "code", "Path": "code.exe", "Parameter": "{query}" }] } }
        }"#;
        std::fs::write(dir.join("Preferences.json"), format!("\u{feff}{prefs}")).unwrap();
        std::fs::write(dir.join("PathHistory.json"), r#"{"Version":0,"Data":[{"Path":"D:\\Work","IsFolder":true,"AccessTime":"2026-12-01T10:00:00+08:00","Source":null}]}"#).unwrap();

        let mut s = Settings::default();
        let mut h = History::default();
        let r = import_listary(&dir, &mut s, &mut h).unwrap();
        assert_eq!(s.hotkeys.show_launcher, "Ctrl+Alt+Space");
        assert!(!s.quick_switch.auto_switch);
        assert_eq!(s.appearance.theme, Theme::Dark);
        assert_eq!((s.search_window.show_preview, s.search_window.width), (false, 1234));
        assert!(!s.hotkeys.again_opens_search_window);
        assert!(s.filter("video").is_none());
        assert_eq!(s.filter("doc").unwrap().extensions, "md;txt");
        let p = s.filter("proj").unwrap();
        assert_eq!((p.search_for_files, p.modified_within_days, p.search_in_folders.as_str()), (false, Some(7), "D:\\Projects"));
        // Defaults: This PC deleted, Quick Access renamed; then the user's folder.
        assert_eq!(s.favorites[0].name, "Home");
        assert!(!s.favorites.iter().any(|f| f.path == crate::model::THIS_PC));
        assert_eq!(s.favorites.last().unwrap().name, "Work");
        assert_eq!(s.web_search("ddg").unwrap().title, "DuckDuckGo");
        assert_eq!(s.command("code").unwrap().parameters, "{query}");
        assert_eq!(s.index.folder_priorities[0].priority, PriorityLevel::Low);
        assert_eq!(h.recent_folders(1)[0].path, "D:\\Work");
        assert_eq!((r.favorites, r.web_searches, r.commands, r.history_paths), (1, 1, 1, 1));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
