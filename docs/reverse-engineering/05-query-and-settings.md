# 05 — Query Grammar and Settings Files

## Query grammar (file search box)

Tokens are separated by spaces, tabs, `\`, `/` and `:`.

| Form | Meaning |
| --- | --- |
| `word` | name keyword (all keywords must match, any order) |
| `a\b\ name` | ordered folder-part group: ancestors must match `a` then `b` |
| `x:\ name` | restrict to drive `x:\` |
| `kw: name` | apply search filter with keyword `kw` |

A run of several separators closes a folder-part group, so `docs\ 2024
work/ plan` has groups `[docs]`, `[work]` and keywords `2024 plan`.
Implementation: `crates/search/src/query.rs`.

Default search filters (keyword → effect):

| Keyword | Effect |
| --- | --- |
| `folder` | folders only |
| `file` | files only |
| `doc` | files with document/source extensions (`c;chm;cpp;…;pdf;…;txt;…;xlsx;xml`) |
| `pic` | image extensions (`ani;bmp;gif;ico;jpe;jpeg;jpg;pcx;png;psd;svg;tga;tif;tiff;webp;wmf`) |
| `video` | video extensions (`3g2;3gp;…;mkv;mov;mp4;…;webm;wmv`) |
| `audio` | audio extensions (`aac;ac3;…;flac;…;mp3;…;wav;wma;xm`) |

A filter has: name, keyword, search for files/folders, optional
`;`-separated folders to search in, `;`-separated extensions, an optional
extra query prepended to the user's query, and an optional modified-date
range relative to now.

## Launcher keywords (defaults)

- Web searches: `g` (Google), `b`/`bing`, `wiki`, `youtube`, `amazon`,
  `ebay`, `imdb`, `maps`, `so` (Stack Overflow via Google), plus site links
  `gmail`, `twitter`, `facebook`. URL templates use `{query}`.
- Commands: `cmd`, `cmda` (elevated), `psh`, `psha` (PowerShell, elevated),
  `notepad`, `hosts`, `connections`, `uninstall`, `reboot`, `shutdown`,
  `mkdir`, `touch`, `opt` (options), `rebuild` (rebuild index), `..`.

## Settings files

`%APPDATA%\Listary\UserProfile\Settings\` (timestamped backups
`<Name>-YYYYMMDDhhmmss.json` are kept next to each file):

- `Preferences.json` — sections `AppConfigs` (per file-manager type:
  `DirectoryOpus`, `WindowsExplorer`, `FileDialog`, `FolderDialog`, `Desktop`,
  `TotalCommander`, `FreeCommander`, `XYplorer`, `xplorer2`, `Bandizip`,
  `AutoCAD`, `Explzh`, `Files`, `OneCommander`, `WinRAR.ExtractDialog`,
  `WPS.FileDialog`; plus `PathConfigs`), `Menus.Favorites`,
  `DiskSearch.{FolderPriority, FileNamePriority, SearchFilter}`,
  `FileSearchWindow` (columns, window/preview/sidebar sizes), `Commands`,
  `WebSearch`, `Actions`, `AutoUpdate`, `Settings` (flat `Section.Key`
  values such as `General.EnableAnalytics`,
  `Hotkey.PressShowListaryHotkeyAgainBehavior`), `Extensions`.
- List-valued sections are stored as a **diff against the built-in
  defaults**: `{ "Deletions": [...], "Moves": [...], "Insertions": [...],
  "Updates": [...] }`, items identified by GUID `Id`.
- `PathHistory.json`, `SearchHistory.json` — `{ "Version", "Data" }`,
  history used for ranking and the recent-folders menus.

Cache: `%APPDATA%\Listary\UserProfile\Cache\<machine>\` holds the engine's
RocksDB index (`Index/`), `DiskIndex.db` (magic `SDRL`, per-volume records
starting with the volume GUID path) and the logs.

listary-reimpl keeps its own settings (`lr-settings`) and can import the
reference's `Preferences.json` / history files read-only.
