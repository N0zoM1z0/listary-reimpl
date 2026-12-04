# Feature Inventory (parity matrix)

Status of listary-reimpl against the features of Listary 6.3.6. "Verified"
names the tool or test that checks the behaviour.

| Area | Feature | Status | Verified by |
| --- | --- | --- | --- |
| **Index** | NTFS volumes from the MFT | done | `crates/ntfs/tests/image.rs` (mkntfs image); live volumes need `lr-service` or elevation |
| | Live updates from the USN journal, resume after restart | done | `volume::tests::build_and_apply`; live test pending elevation |
| | Elevated helper for volume handles | done (`lr-service`, read-only, client-bound) | error paths checked unelevated |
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
| | Ranking with usage history (frecency + previous picks) | done | `history::tests` |
| | Open, reveal (Ctrl+Enter), run as admin (Shift+Enter), copy path (Ctrl+Shift+C) | done | manual |
| | Shell context menu (→ or right click) | done | manual |
| | Light / dark / follow-Windows theme (dark is Pro in the reference) | done | `--screenshot --dark` |
| **File managers** | Quick Switch menu in file dialogs (Ctrl+G) | done | `--selftest-quickswitch` |
| | Auto Quick Switch for new dialogs | done | same navigation path |
| | Type-to-search in Explorer / file dialogs | done | manual |
| | Open folder results in the window the launcher was summoned over | done | manual |
| | Third-party file managers (Total Commander, Directory Opus, configurable) | done (command-line templates) | `model::tests::integration_templates` |
| | UI Automation adapters (Files, OneCommander, WPS, WinRAR, Explzh) | not done | — |
| **Settings** | Options window, `settings.json`, history file | done | `Store` tests |
| | Read-only import of a Listary profile | done | `import::tests`, real profile import |
| | Standalone file-search window with columns | not done | — |
| | Preview pane | not done | — |
| **Not implemented on purpose** | License / activation / device limit | — | — |
| | RudderStack analytics, Sentry crash reports, auto-updater | — | — |
