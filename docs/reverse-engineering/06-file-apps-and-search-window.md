# File-app plugins and the search window

## File-app plugins

The reference loads adapters for file managers and dialogs it cannot drive
through `IShellWindows` from `FileAppPlugins/<Id>/`. Each folder holds a
`ListaryPluginManifest.json` and a .NET Framework assembly; four of the five
use FlaUI (UI Automation 3).

Manifest fields: `ManifestVersion` (1), `Id`, `PluginType`
(`"FileAppPlugin"`), `PluginVersion`, `DisplayName`, `Authors`,
`Description`, `Homepage`, `Icon`, `Api` (`"NetFramework"`), `ApiVersion`
(1), `Entry` (assembly file name).

### Interface (`Listary.FileAppPlugin.dll`)

| Member | Meaning |
| --- | --- |
| `IsOpenedFolderProvider` | Its windows' folders are offered like open Explorer folders (Quick Switch menu, auto switch source) |
| `IsQuickSwitchTarget` | Its windows are targets like the common file dialog (Ctrl+G, auto switch, file picks) |
| `IsSharedAcrossApplications` | One plugin instance serves several processes (all shipped plugins: false) |
| `SearchBarType` | `Floating` (over the window) or `Fixed` (docked, dialog style) |
| `Initialize(host)` | Host services: logger, `SendMessage`, `SendCopyData`, `PostMessage` |
| `BindFileWindow(hwnd)` | Returns an `IFileWindow` (`Handle`, `GetCurrentTab()`) or null |

A tab (`IFileTab`) implements any of `IGetFolder.GetCurrentFolder()`,
`IOpenFolder.OpenFolder(path)`, `IOpenFile.OpenFile(path)`,
`IOpenFolderAndSelectFile`, and the window may implement `IGetFileTabs`.

### Shipped plugins (6.3.6)

| Id (version) | Binds when | Folder / navigation | Role |
| --- | --- | --- | --- |
| `Files` (0.3.0) | process `Files.exe`, UIA name `Files` or containing `- Files` | Child `Microsoft.UI.Content.DesktopChildSiteBridge`, then (directly or under `InputSiteWindowClass`) text boxes with AutomationId `CurrentPathGet` (read) and `CurrentPathSet` (write = navigate) | folder provider, floating |
| `OneCommander` (0.1.0) | process `OneCommander.exe`, UIA name `OneCommander` | `CurrentPathGet` / `CurrentPathSet` as direct children of the window | folder provider, floating |
| `WPS.FileDialog` (0.1.1) | process `wps.exe`, `et.exe`, `wpp.exe` or `wpspdf.exe`, UIA class `KcfdFileDialog` | First descendant `KcfdFilterWidget`; among its `KcfdComboBox` children the first holding a `QLineEdit` or `kd::KDTextField`; set its text, focus it, press Enter (100 ms settle). Used for folders and files | Quick Switch target, fixed |
| `WinRAR.ExtractDialog` (0.1.1) | `#32770` of a process ending in `\WinRAR.exe` whose control 12320 is a `SysTabControl32` | First child `#32770` (General page): combo 101 → edit 1001 holds the path; set it, then `BM_CLICK` (posted) on button 102 ("Display") | Quick Switch target, fixed |
| `Explzh` (0.2.0) | `#32770` of `\Explzh.exe` with control 1292 = `SysTabControl32`, or with control 1230 | Tabbed dialog: edit 1314. Extract dialog: edit 1001, then `BM_CLICK` on 1230 | Quick Switch target, fixed |

The tab objects are rebuilt per request (`GetCurrentTab`), so control
lookups run every time; failures are logged and reported as "no folder".

### listary-reimpl

`crates/app/src/fileapps.rs` implements the same five adapters natively
(no plugin loading). Differences on purpose:

- Detection is cheap (process name, class, title, control ids) and cached
  per window, so it can run inside the keyboard hook. Only the WPS check
  needs UIA; it runs once in the background and reports the dialog
  afterwards (auto switch still fires).
- UIA runs on its own MTA thread (`uia.rs`) with connection / transaction
  timeouts; callers wait at most 1.5–3 s, so a hung app cannot freeze the
  UI or the hook.
- Cross-process `WM_GETTEXT` / `WM_SETTEXT` use `SendMessageTimeout`
  (`SMTO_ABORTIFHUNG`).
- The WPS adapter sends Enter only while the dialog is the foreground
  window, so a synthesised key can never reach another application.
- Each adapter can be switched off (`file_apps` in `settings.json`).

Verified against stand-in windows that reproduce the control paths above
(`tools/fixtures/fileapps/WpfFixture.cs`, `crates/app/examples/fixture_dialogs.rs`,
`scripts/selftest-fileapps.sh`); not yet against the real applications.

## Search window ("FileSearchWindow")

Settings section `FileSearchWindow`: `Columns` (list of `Id` + optional
`Width`; defaults `FileName`, `Path`, `DateModified`), `WindowWidth`,
`WindowHeight`, `ShowPreview`, `PreviewWidth`, `SideBarWidth`.

Ways in:

- global hotkey `Hotkey.ShowFileSearchWindowHotkey`;
- pressing the launcher hotkey again while the launcher shows a query, when
  `PressShowListaryHotkeyAgainBehavior = SwitchToFileSearch` (the query moves
  over);
- the launcher's last result "More results for “{query}”";
- the `listary://show-file-search-window` URL.

Window behaviour:

- Sidebar: "All" plus the search filters (first six, "show all" expands),
  date filters (all, 1, 7, 30, 365 days), and an advanced "search
  low-priority files" switch. The typed query keeps its own syntax.
- Columns sort by score (default, descending), file name or date modified,
  ascending or descending.
- Results are a lazy list: the total comes from the search summary, rows
  are fetched in pages of 100 behind a 10 ms debounce as they scroll into
  view.
- Preview pane (toggled by `OpenPreviewHotkey`): shell thumbnail, name,
  path, size, created and modified times.
- Enter opens, a context command shows the shell menu, Esc closes; the
  title is `{query} - Listary`; the status bar shows the item count.
- Opening, closing, filtering and sorting are reported to analytics (see
  [03-telemetry.md](03-telemetry.md)); not reimplemented.

listary-reimpl (`crates/app/src/searchwin.rs`, `filesearch.rs`) keeps that
model and adds a Folder sort and a lazily read Size column (sizes are not
indexed), live refresh while the index changes, drag-and-drop out of the
list, and folders-first name ordering.
