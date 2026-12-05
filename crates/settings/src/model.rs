//! Settings model and built-in defaults.
//!
//! Items that the reference application also ships (search filters, web
//! searches, favorites) keep its stable GUIDs so imported diffs (`Updates`,
//! `Deletions`) apply to the same defaults.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub hotkeys: Hotkeys,
    pub appearance: Appearance,
    pub search: SearchSettings,
    pub index: IndexSettings,
    pub quick_switch: QuickSwitchSettings,
    pub search_filters: Vec<SearchFilter>,
    pub web_searches: Vec<WebSearch>,
    pub commands: Vec<Command>,
    /// Folders shown first in the Listary menus (double-click, the file
    /// dialog bar's ★, Ctrl+G) and found by name in the launcher.
    pub favorites: Vec<Favorite>,
    /// The default favorites have been added (settings written before they
    /// existed get them once).
    #[serde(default)]
    pub favorites_seeded: bool,
    /// Third-party file managers Quick Switch and type-to-search can drive.
    pub integrations: Vec<FileManagerIntegration>,
    /// Built-in adapters for file apps without a command line (UI Automation / dialog controls).
    pub file_apps: FileAppSettings,
    /// User actions offered for a file or folder (→ in the launcher, right
    /// click in the search window), after the built-in ones.
    pub actions: Vec<ActionCommand>,
    pub search_window: SearchWindowSettings,
}

/// A user action run on the selected path: `path` is the program,
/// `parameters` may use `{action_path}` (the file or folder) and
/// `{action_folder}` (its folder).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActionCommand {
    pub id: String,
    pub title: String,
    pub path: String,
    #[serde(default)]
    pub parameters: String,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub run_as_admin: bool,
}

/// The reference's default user action (same id, so imports line up).
pub fn default_actions() -> Vec<ActionCommand> {
    vec![ActionCommand {
        id: "afc47971-acaa-4731-bd26-0cd85109bee0".into(),
        title: "Edit with VS Code".into(),
        path: "code".into(),
        parameters: "\"{action_path}\"".into(),
        enabled: true,
        run_as_admin: false,
    }]
}

/// Expand `{action_path}` / `{action_folder}` in an action's parameters.
pub fn expand_action(parameters: &str, path: &str) -> String {
    let folder = path.trim_end_matches('\\').rsplit_once(['\\', '/']).map_or("", |(d, _)| d);
    parameters.replace("{action_path}", path).replace("{action_folder}", folder)
}

/// Built-in file-app adapters (the reference's `FileAppPlugins`), each can be turned off.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct FileAppSettings {
    /// Files (files.community), via UI Automation.
    pub files: bool,
    /// OneCommander, via UI Automation.
    pub one_commander: bool,
    /// WPS Office's own file dialog, via UI Automation.
    pub wps_file_dialog: bool,
    /// WinRAR's "Extraction path and options" dialog.
    pub winrar_extract_dialog: bool,
    /// Explzh's extract / settings dialogs.
    pub explzh: bool,
}

impl Default for FileAppSettings {
    fn default() -> Self {
        FileAppSettings { files: true, one_commander: true, wps_file_dialog: true, winrar_extract_dialog: true, explzh: true }
    }
}

/// Standalone file search window (`FileSearchWindow` in the reference).
/// Sizes are in pixels at 96 DPI; 0 means "default".
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchWindowSettings {
    pub width: u32,
    pub height: u32,
    pub show_preview: bool,
    pub preview_width: u32,
    pub sidebar_width: u32,
    /// Column widths (`FileName`, `Path`, `DateModified`, `Size`); 0 = fit
    /// the name and folder columns to the window.
    pub columns: Vec<ColumnSetting>,
    /// Keep matching while the index changes (re-run the query on index updates).
    pub live_update: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ColumnSetting {
    pub id: String,
    pub width: u32,
}

impl Default for SearchWindowSettings {
    fn default() -> Self {
        SearchWindowSettings {
            width: 1180,
            height: 700,
            show_preview: true,
            preview_width: 280,
            sidebar_width: 170,
            columns: ["FileName:0", "Path:0", "DateModified:135", "Size:80"]
                .iter()
                .map(|c| {
                    let (id, w) = c.split_once(':').unwrap();
                    ColumnSetting { id: id.into(), width: w.parse().unwrap() }
                })
                .collect(),
            live_update: true,
        }
    }
}

impl SearchWindowSettings {
    /// Width of column `id` (96 DPI), falling back to the default.
    pub fn column_width(&self, id: &str) -> u32 {
        self.columns
            .iter()
            .chain(SearchWindowSettings::default().columns.iter())
            .find(|c| c.id == id)
            .map_or(120, |c| c.width)
    }
}

/// A file manager driven through its command line.
///
/// `navigate` is a command line template: `{path}` is the folder to open,
/// `{exe}` the full path of the window's process executable and `{exe_dir}`
/// its directory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileManagerIntegration {
    pub name: String,
    /// Top-level window class of the file manager.
    pub window_class: String,
    pub navigate: String,
    #[serde(default = "yes")]
    pub enabled: bool,
}

pub fn default_integrations() -> Vec<FileManagerIntegration> {
    vec![
        FileManagerIntegration {
            name: "Total Commander".into(),
            window_class: "TTOTAL_CMD".into(),
            navigate: r#""{exe}" /O /S /L="{path}""#.into(),
            enabled: true,
        },
        FileManagerIntegration {
            name: "Directory Opus".into(),
            window_class: "dopus.lister".into(),
            navigate: r#""{exe_dir}\dopusrt.exe" /acmd Go "{path}""#.into(),
            enabled: true,
        },
    ]
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Hotkeys {
    /// Main launcher hotkey: `"DoubleCtrl"` or a chord such as `"Alt+Space"`.
    pub show_launcher: String,
    /// Global hotkey for the standalone search window (empty = none).
    pub show_file_search: String,
    /// Pressing the launcher hotkey again while the launcher shows a query
    /// moves that query to the search window (the reference's
    /// `PressShowListaryHotkeyAgainBehavior = SwitchToFileSearch`).
    pub again_opens_search_window: bool,
    /// Jump the active file dialog to the current Explorer folder.
    pub quick_switch: String,
    /// Ignore double Ctrl while a full-screen app is in the foreground.
    pub disable_double_ctrl_in_fullscreen: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Theme {
    #[default]
    Light,
    Dark,
    /// Follow the Windows app theme.
    System,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Appearance {
    pub theme: Theme,
    pub hide_when_losing_focus: bool,
    /// Remembered launcher position (screen pixels), if moved.
    pub launcher_position: Option<(i32, i32)>,
    pub max_visible_results: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SearchSettings {
    /// Fuzzy instead of keyword matching for file names.
    pub fuzzy: bool,
    pub max_results: u32,
    pub include_low_priority: bool,
    /// Rank by priority + history instead of the raw match score.
    pub use_combined_score: bool,
    pub search_threads: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct IndexSettings {
    /// Index NTFS volumes from the MFT (needs `lr-service` when unelevated).
    pub ntfs: bool,
    /// Drive letters excluded from NTFS indexing.
    pub disabled_volumes: Vec<char>,
    pub custom_folders: Vec<CustomFolder>,
    pub folder_priorities: Vec<FolderPriority>,
    pub name_priorities: Vec<NamePriority>,
    /// Folder names never descended into by the folder scanner.
    pub skip_folder_names: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomFolder {
    pub path: String,
    /// Keep it current with change notifications.
    #[serde(default = "yes")]
    pub watch: bool,
    /// Full rescan interval in minutes (0 = never).
    #[serde(default)]
    pub rescan_minutes: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PriorityLevel {
    Ignored,
    Low,
    Normal,
    High,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FolderPriority {
    pub folder: String,
    pub priority: PriorityLevel,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamePriority {
    /// File-name regular expression.
    pub regex: String,
    pub priority: PriorityLevel,
    #[serde(default = "yes")]
    pub apply_to_files: bool,
    #[serde(default)]
    pub apply_to_folders: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct QuickSwitchSettings {
    pub enabled: bool,
    /// Jump a newly opened file dialog to the most recent Explorer folder.
    pub auto_switch: bool,
    /// Type in Explorer / file dialogs to search.
    pub type_to_search: bool,
    /// A search bar with favorites / history under every file dialog
    /// (the reference's file-dialog search bar).
    pub dialog_bar: bool,
    /// Double-click empty space in a folder (Explorer, file dialogs): the
    /// Listary menu (search, favorites, history, open folders).
    pub double_click_menu: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchFilter {
    pub id: String,
    pub name: String,
    pub keyword: String,
    #[serde(default = "yes")]
    pub search_for_files: bool,
    #[serde(default = "yes")]
    pub search_for_folders: bool,
    /// `;`-separated extensions without dots.
    #[serde(default)]
    pub extensions: String,
    /// `;`-separated folders to restrict to.
    #[serde(default)]
    pub search_in_folders: String,
    /// Prepended to the user's query.
    #[serde(default)]
    pub extra_query: String,
    /// Only items modified within this many days.
    #[serde(default)]
    pub modified_within_days: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WebSearch {
    pub id: String,
    pub keyword: String,
    pub title: String,
    /// Template with `{query}`; a URL without it is a plain site link.
    pub url: String,
    #[serde(default = "yes")]
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Command {
    pub keyword: String,
    pub title: String,
    /// Program or document to start; `{query}` in `parameters` is replaced.
    pub path: String,
    #[serde(default)]
    pub parameters: String,
    #[serde(default)]
    pub working_directory: String,
    #[serde(default)]
    pub run_as_admin: bool,
    /// Built-in action instead of a program (`options`, `rebuild`, `mkdir`, `touch`, `parent`).
    #[serde(default)]
    pub builtin: Option<String>,
}

/// A favorite folder. `path` is a file-system path or a shell location
/// (`::{CLSID}` as the reference stores This PC / Quick Access, or
/// `shell:Downloads`); an empty `name` means the shell's own (localised)
/// name.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Favorite {
    pub id: String,
    #[serde(default)]
    pub name: String,
    pub path: String,
}

pub const QUICK_ACCESS: &str = "::{679f85cb-0220-4080-b29b-5540cc05aab6}";
pub const THIS_PC: &str = "::{20d04fe0-3aea-1069-a2d8-08002b30309d}";
pub const MY_DOCUMENTS: &str = "::{450d8fba-ad25-11d0-98a8-0800361b1103}";

/// The reference's default favorites (same ids, so its `Deletions` /
/// `Updates` apply on import) plus Desktop and Downloads.
pub fn default_favorites() -> Vec<Favorite> {
    let f = |id: &str, path: &str| Favorite { id: id.into(), name: String::new(), path: path.into() };
    vec![
        f("75864775-974b-4763-a9ce-3a3560323666", QUICK_ACCESS),
        f("ffab8ecb-899a-47c0-9c0d-0bc3f7f26d6c", THIS_PC),
        f("lr-fav-desktop", "shell:Desktop"),
        f("4a57b0a8-7b52-45d1-8008-7b3f2fe387e3", MY_DOCUMENTS),
        f("lr-fav-downloads", "shell:Downloads"),
    ]
}

impl Favorite {
    /// A shell location rather than a plain path.
    pub fn is_shell(&self) -> bool {
        is_shell_path(&self.path)
    }

    /// One of the built-in defaults.
    pub fn is_default(&self) -> bool {
        default_favorites().iter().any(|d| d.id.eq_ignore_ascii_case(&self.id))
    }

    /// The name to show: the user's, else a built-in name for the known
    /// shell locations (the app replaces these with the shell's localised
    /// names), else the last path component.
    pub fn display_name(&self) -> String {
        if !self.name.is_empty() {
            return self.name.clone();
        }
        let p = self.path.to_ascii_lowercase();
        let known = [(QUICK_ACCESS, "Quick Access"), (THIS_PC, "This PC"), (MY_DOCUMENTS, "Documents"), ("shell:desktop", "Desktop"), ("shell:downloads", "Downloads")];
        if let Some((_, n)) = known.iter().find(|(k, _)| *k == p) {
            return n.to_string();
        }
        let trimmed = self.path.trim_end_matches(['\\', '/']);
        match trimmed.rsplit(['\\', '/']).next() {
            Some(last) if !last.is_empty() && !trimmed.ends_with(':') => last.to_string(),
            _ => self.path.clone(),
        }
    }
}

/// `::{CLSID}…` or `shell:…`.
pub fn is_shell_path(path: &str) -> bool {
    path.starts_with("::") || path.get(..6).is_some_and(|p| p.eq_ignore_ascii_case("shell:"))
}

/// The form of a shell place every shell API and Explorer accept:
/// `::{CLSID}` (as the reference stores them) → `shell:::{CLSID}` (Windows
/// 11 no longer parses `::{…}` for Quick Access / Home).
pub fn shell_form(path: &str) -> String {
    if path.starts_with("::") { format!("shell:{path}") } else { path.to_string() }
}

fn yes() -> bool {
    true
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            hotkeys: Hotkeys::default(),
            appearance: Appearance::default(),
            search: SearchSettings::default(),
            index: IndexSettings::default(),
            quick_switch: QuickSwitchSettings::default(),
            search_filters: default_filters(),
            web_searches: default_web_searches(),
            commands: default_commands(),
            favorites: default_favorites(),
            favorites_seeded: true,
            integrations: default_integrations(),
            file_apps: FileAppSettings::default(),
            actions: default_actions(),
            search_window: SearchWindowSettings::default(),
        }
    }
}

impl Default for Hotkeys {
    fn default() -> Self {
        Hotkeys {
            show_launcher: "DoubleCtrl".into(),
            show_file_search: String::new(),
            again_opens_search_window: true,
            quick_switch: "Ctrl+G".into(),
            disable_double_ctrl_in_fullscreen: true,
        }
    }
}

impl Default for Appearance {
    fn default() -> Self {
        Appearance { theme: Theme::System, hide_when_losing_focus: true, launcher_position: None, max_visible_results: 9 }
    }
}

impl Default for SearchSettings {
    fn default() -> Self {
        SearchSettings { fuzzy: false, max_results: 50, include_low_priority: false, use_combined_score: true, search_threads: 4 }
    }
}

impl Default for IndexSettings {
    fn default() -> Self {
        IndexSettings {
            ntfs: true,
            disabled_volumes: Vec::new(),
            custom_folders: Vec::new(),
            folder_priorities: Vec::new(),
            name_priorities: Vec::new(),
            skip_folder_names: vec!["$Recycle.Bin".into(), "System Volume Information".into()],
        }
    }
}

impl Default for QuickSwitchSettings {
    fn default() -> Self {
        QuickSwitchSettings { enabled: true, auto_switch: true, type_to_search: true, dialog_bar: true, double_click_menu: true }
    }
}

fn filter(id: &str, name: &str, keyword: &str, files: bool, folders: bool, extensions: &str) -> SearchFilter {
    SearchFilter {
        id: id.into(),
        name: name.into(),
        keyword: keyword.into(),
        search_for_files: files,
        search_for_folders: folders,
        extensions: extensions.into(),
        search_in_folders: String::new(),
        extra_query: String::new(),
        modified_within_days: None,
    }
}

/// Expand a [`FileManagerIntegration::navigate`] template.
pub fn expand_navigate(template: &str, path: &str, exe: &str) -> String {
    let exe_dir = exe.rsplit_once(['\\', '/']).map_or("", |(d, _)| d);
    template.replace("{exe_dir}", exe_dir).replace("{exe}", exe).replace("{path}", path.trim_end_matches('\\'))
}

pub fn default_filters() -> Vec<SearchFilter> {
    vec![
        filter("7b3543f0-36aa-4065-afa5-ebf4bf68be93", "Folder", "folder", false, true, ""),
        filter("1d14bae5-efbb-43f8-a360-cb787fed0990", "File", "file", true, false, ""),
        filter(
            "588a96b5-b583-41a0-8c8b-6f7f9557c079",
            "Document",
            "doc",
            true,
            false,
            "c;chm;cpp;cs;csv;cxx;doc;docm;docx;dot;dotm;dotx;go;h;hpp;htm;html;hxx;ini;java;js;json;lua;md;mdb;mht;mhtml;odp;ods;odt;pdf;potm;potx;ppam;pps;ppsm;ppsx;ppt;pptm;pptx;py;rs;rtf;sldm;sldx;thmx;toml;ts;txt;vsd;wpd;wps;wri;xlam;xls;xlsb;xlsm;xlsx;xltm;xltx;xml;yaml;yml",
        ),
        filter(
            "bf00a6f1-77d6-435c-b526-3fff6489bc36",
            "Picture",
            "pic",
            true,
            false,
            "ani;avif;bmp;gif;heic;ico;jpe;jpeg;jpg;pcx;png;psd;raw;svg;tga;tif;tiff;webp;wmf",
        ),
        filter(
            "d44bbf81-ec87-4dce-8451-eab928f1c0c8",
            "Video",
            "video",
            true,
            false,
            "3g2;3gp;3gp2;3gpp;asf;avi;bik;divx;f4v;flv;m2ts;m2v;m4v;mkv;mov;mp4;mpe;mpeg;mpg;mts;ogm;ogv;rm;rmvb;swf;ts;vob;webm;wmv",
        ),
        filter(
            "01a1d833-d8c2-42ab-bc8d-9b14eb6aab01",
            "Audio",
            "audio",
            true,
            false,
            "aac;ac3;aif;aifc;aiff;amr;ape;au;cda;dts;fla;flac;m4a;mid;midi;mka;mp2;mp3;mpa;ogg;opus;ra;rmi;snd;wav;wma",
        ),
    ]
}

fn web(id: &str, keyword: &str, title: &str, url: &str) -> WebSearch {
    WebSearch { id: id.into(), keyword: keyword.into(), title: title.into(), url: url.into(), enabled: true }
}

pub fn default_web_searches() -> Vec<WebSearch> {
    vec![
        web("web-google", "g", "Google", "https://www.google.com/search?q={query}"),
        web("web-bing", "b", "Bing", "https://www.bing.com/search?q={query}"),
        web("web-baidu", "bd", "Baidu", "https://www.baidu.com/s?wd={query}"),
        web("web-wikipedia", "wiki", "Wikipedia", "https://en.wikipedia.org/wiki/Special:Search/{query}"),
        web("web-youtube", "youtube", "YouTube", "https://www.youtube.com/results?search_query={query}"),
        web("web-github", "gh", "GitHub", "https://github.com/search?q={query}"),
        web("web-stackoverflow", "so", "Stack Overflow", "https://stackoverflow.com/search?q={query}"),
        web("web-maps", "maps", "Google Maps", "https://maps.google.com/?q={query}"),
        web("web-amazon", "amazon", "Amazon", "https://www.amazon.com/s?k={query}"),
    ]
}

fn cmd(keyword: &str, title: &str, path: &str, parameters: &str, admin: bool) -> Command {
    Command {
        keyword: keyword.into(),
        title: title.into(),
        path: path.into(),
        parameters: parameters.into(),
        working_directory: String::new(),
        run_as_admin: admin,
        builtin: None,
    }
}

fn builtin(keyword: &str, title: &str, action: &str) -> Command {
    Command { builtin: Some(action.into()), ..cmd(keyword, title, "", "", false) }
}

pub fn default_commands() -> Vec<Command> {
    vec![
        cmd("cmd", "Command Prompt", "cmd.exe", "", false),
        cmd("cmda", "Command Prompt (Administrator)", "cmd.exe", "", true),
        cmd("psh", "PowerShell", "powershell.exe", "", false),
        cmd("psha", "PowerShell (Administrator)", "powershell.exe", "", true),
        cmd("notepad", "Notepad", "notepad.exe", "", false),
        cmd("hosts", "Edit hosts file", "notepad.exe", r"%SystemRoot%\System32\drivers\etc\hosts", true),
        cmd("connections", "Network Connections", "control.exe", "ncpa.cpl", false),
        cmd("uninstall", "Uninstall a Program", "control.exe", "appwiz.cpl", false),
        cmd("reboot", "Restart Computer", "shutdown.exe", "/r /t 0", false),
        cmd("shutdown", "Shut Down Computer", "shutdown.exe", "/s /t 0", false),
        builtin("opt", "listary-reimpl Options", "options"),
        builtin("rebuild", "Rebuild File Index", "rebuild"),
        builtin("mkdir", "New Folder in Current Folder", "mkdir"),
        builtin("touch", "New File in Current Folder", "touch"),
        builtin("..", "Parent Folder", "parent"),
    ]
}

impl Settings {
    /// Add the default favorites to settings written before they existed
    /// (once; removing them later sticks). True when something changed.
    pub fn seed_favorites(&mut self) -> bool {
        if self.favorites_seeded {
            return false;
        }
        let mut defaults: Vec<Favorite> = default_favorites().into_iter().filter(|d| !self.favorites.iter().any(|f| f.id.eq_ignore_ascii_case(&d.id) || f.path.eq_ignore_ascii_case(&d.path))).collect();
        defaults.append(&mut self.favorites);
        self.favorites = defaults;
        self.favorites_seeded = true;
        true
    }

    pub fn filter(&self, keyword: &str) -> Option<&SearchFilter> {
        self.search_filters.iter().find(|f| f.keyword.eq_ignore_ascii_case(keyword))
    }

    pub fn web_search(&self, keyword: &str) -> Option<&WebSearch> {
        self.web_searches.iter().find(|w| w.enabled && w.keyword.eq_ignore_ascii_case(keyword))
    }

    pub fn integration(&self, window_class: &str) -> Option<&FileManagerIntegration> {
        self.integrations.iter().find(|i| i.enabled && i.window_class.eq_ignore_ascii_case(window_class))
    }

    pub fn command(&self, keyword: &str) -> Option<&Command> {
        self.commands.iter().find(|c| c.keyword.eq_ignore_ascii_case(keyword))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeds_default_favorites_once() {
        let mut s: Settings = serde_json::from_str(r#"{ "favorites": [{ "id": "x", "name": "Work", "path": "D:\\Work" }] }"#).unwrap();
        assert!(!s.favorites_seeded);
        assert!(s.seed_favorites());
        assert_eq!(s.favorites.len(), default_favorites().len() + 1);
        assert_eq!(s.favorites.last().unwrap().name, "Work");
        assert_eq!(s.favorites[1].display_name(), "This PC");
        // Removing a default sticks.
        s.favorites.remove(0);
        assert!(!s.seed_favorites());
        assert_eq!(Settings::default().favorites.len(), default_favorites().len());
        let f = Favorite { id: "y".into(), name: String::new(), path: "D:\\Work\\Shots\\".into() };
        assert_eq!(f.display_name(), "Shots");
        let root = Favorite { id: "z".into(), name: String::new(), path: "E:\\".into() };
        assert_eq!(root.display_name(), "E:\\");
    }

    #[test]
    fn action_placeholders() {
        assert_eq!(expand_action("\"{action_path}\" -g", r"C:\a b\c.txt"), r#""C:\a b\c.txt" -g"#);
        assert_eq!(expand_action("{action_folder}", r"C:\a b\c.txt"), r"C:\a b");
        assert_eq!(expand_action("{action_folder}", r"D:\x\"), "D:");
        assert_eq!(Settings::default().actions[0].path, "code");
    }

    #[test]
    fn integration_templates() {
        let s = Settings::default();
        let tc = s.integration("ttotal_cmd").unwrap();
        assert_eq!(expand_navigate(&tc.navigate, r"D:\Work\", r"C:\TC\TOTALCMD64.EXE"), r#""C:\TC\TOTALCMD64.EXE" /O /S /L="D:\Work""#);
        let dopus = s.integration("dopus.lister").unwrap();
        assert_eq!(expand_navigate(&dopus.navigate, r"D:\Work", r"C:\GPSoftware\Directory Opus\dopus.exe"), r#""C:\GPSoftware\Directory Opus\dopusrt.exe" /acmd Go "D:\Work""#);
    }
}
