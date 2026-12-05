# Feature Inventory (parity matrix)

Status of listary-reimpl against the features of Listary 6.3.6. "Verified"
names the tool or test that checks the behaviour.

| Area | Feature | Status | Verified by |
| --- | --- | --- | --- |
| **Index** | NTFS volumes from the MFT | done | `crates/ntfs/tests/image.rs` (mkntfs image); live C: through `lr-service`: 597 164 entries in 2.2 s |
| | Live updates from the USN journal, resume after restart | done | `volume::tests::build_and_apply`; live tail not yet observed over time |
| | Elevated helper for volume handles | done (`lr-service`, read-only, client-bound) | installed and used for the live C: index |
| | Folder indexes (non-NTFS, custom folders) + change watching | done | `scan::tests`, app watcher |
| | Priority rules (folder, attribute, extension, name regex) | done | `priority::tests` |
| | Snapshot persistence | done | `snapshot::tests` |
| **Matching** | Keyword mode, measured scoring | done, 35/35 identical | `scripts/oracle-diff.sh` |
| | Fuzzy / acronym mode, measured scoring | done, 33/35 identical | `scripts/oracle-diff.sh`, `fuzzy::tests` |
| | Pinyin (initials, syllables, incomplete, polyphonic) | done | reference vectors in `fuzzy.rs` / `keyword.rs` |
| | Case / diacritic folding | done | `fold::tests` |
| **Query** | Folder parts `a\ b\ name`, drive `x:\` | done (free; Pro in the reference) | `query::tests`, `scan::tests` |
| | Search filters `doc:` `pic:` `video:` `audio:` `folder:` `file:` + custom | done (free; Pro in the reference) | `items::tests` |
| | Incremental refinement while typing | done | `incremental_subset_equals_full`, `lr bench --typing` |
| **Launcher** | Double-Ctrl / chord hotkey, tray, single instance | done | manual |
| | Apps from Start Menu and desktop | done | `--screenshot` |
| | Web searches with keywords (`g`, `b`, `wiki`, …) | done | `items::tests` |
| | Commands (`cmd`, `cmda`, `psh`, `hosts`, `mkdir`, `touch`, `..`, `opt`, `rebuild`, …) | done | `items::tests` |
| | Favorites, recent folders on empty query | done | `--screenshot` |
| | Mouse wheel: one row per notch, touchpad steps accumulate, selection kept | done | `--selftest-dialog` (wheel) |
| | Ranking with usage history (frecency + previous picks) | done | `history::tests` |
| | Open, reveal (Ctrl+Enter), run as admin (Shift+Enter), copy path (Ctrl+Shift+C) | done | manual |
| | Action mode (→ / right click): built-in and user actions, Windows context menu read in the background | done | `items::tests::actions`, `--screenshot-launcher --actions` |
| | Light / dark / follow-Windows theme (dark is Pro in the reference) | done | `--screenshot --dark` |
| **File managers** | Quick Switch menu in file dialogs (Ctrl+G) | done | `--selftest-quickswitch` |
| | Auto Quick Switch for new dialogs | done | same navigation path |
| | Type-to-search in Explorer / file dialogs: one-line bar in the window's corner, results above | done | `--screenshot-launcher --compact` |
| | Double-click empty space in a folder: Listary menu (search, favorites, history, open folders, PowerShell, copy path) | done | `--selftest-dialog` (empty space vs item hit test) |
| | Favorites: reference defaults (Quick Access, This PC, Documents; same ids) + Desktop, Downloads; ☆ on the menus' Favorites title adds the current folder (name dialog), ★ edits / removes; manager in Options; shell places opened by `shell:::{CLSID}` | done | `--selftest-dialog` (☆ → dialog → saved, This PC in a dialog), `model::tests::seeds_default_favorites_once`, `import::tests` |
| | Open folder results in the window the launcher was summoned over | done | manual |
| | Third-party file managers (Total Commander, Directory Opus, configurable) | done (command-line templates) | `model::tests::integration_templates` |
| | File-app adapters: Files, OneCommander (UI Automation; folders feed Quick Switch), WPS file dialog (UIA), WinRAR / Explzh extract dialogs (Win32) | done (native, no plugin host) | `scripts/selftest-fileapps.sh` against stand-in windows; real apps not tested here |
| **Settings** | Options window, `settings.json`, history file | done | `Store` tests |
| | Read-only import of a Listary profile | done | `import::tests`, real profile import |
| **Search window** | Standalone window: every match, Name / Folder / Date modified / Size columns, sort by any (size excepted), drag out, actions + context menu (read ahead in the background) | done | `--screenshot-search`, `filesearch::tests` |
| | Sidebar filters: type (search filters), date modified, low-priority files | done | `filesearch::tests` |
| | Preview pane: shell thumbnail, type, size, created / modified | done | `--screenshot-search` |
| | Ways in: global hotkey, launcher hotkey again, "Show all N results" item, tray | done | manual |
| **Not implemented on purpose** | License / activation / device limit | — | — |
| | RudderStack analytics, Sentry crash reports, auto-updater | — | — |
