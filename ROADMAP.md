# Roadmap

Strategy: measure the reference, build OS-independent cores first and
verify them differentially, then wrap them in a native Windows shell.
Each phase ends with a gate that is checked by a tool, not by eye.

## P0 — Harness and baseline

- [x] Workspace, MIT license, clean-room `.gitignore` (no vendor files, no user data).
- [x] Pin the reference binaries (`docs/binary-inventory.md`).
- [x] Headless .NET decompilation (`scripts/ilspy-dump.sh`) and string decryption through the obfuscator's own decryptor.
- [x] Recover the engine's protobuf schema and uniffi ABI (`docs/reverse-engineering/01-engine-api.md`).
- [x] `lr-oracle`: drive the installed engine DLL; synthetic corpus generator; `compare.py`; `scripts/oracle-diff.sh`.
- [x] Document telemetry (not implemented) and Pro gating (implemented as normal features).
- [x] Baseline numbers (`docs/performance-baseline.md`).

**Gate:** `scripts/oracle-diff.sh` runs end to end. ✔

## P1 — Index

- [x] `FileTable` columnar store, folder scanner, snapshots with checksum and pinyin-table fingerprint.
- [x] Priority rules (folder, attribute, extension, name regex).
- [ ] `lr-ntfs`: NTFS volume enumeration, MFT enumeration (`FSCTL_ENUM_USN_DATA` + `$MFT` record reads for timestamps), USN journal tail with resume cursor.
- [ ] `lr-service`: elevated named-pipe broker for read-only volume handles.
- [ ] Folder watcher (`ReadDirectoryChangesW`) for custom folder indexes.

**Gate:** full-volume index matches `dir /s` counts; memory < 80 MB per ~1–2 M entries; resume after restart without a full rescan.

## P2 — Matching and ranking

- [x] Keyword, fuzzy and pinyin matchers; prefilter masks; score upper-bound pruning.
- [x] Measured scoring model (`docs/reverse-engineering/02-string-matching.md`): keyword 35/35, fuzzy 33/35 queries identical to the reference.
- [x] Query grammar: folder parts, drive roots, filter keywords.
- [ ] Search filters, history-based boost in the combined score, incremental refinement while typing.

**Gate:** `scripts/oracle-diff.sh --listary-table` keyword 100 %, fuzzy ≥ 90 %. ✔ (keyword 100 %, fuzzy 94 %)

## P3 — Launcher UI

- [ ] Tray icon, single instance, global hotkey (double Ctrl, configurable chord).
- [ ] Search bar: native edit (IME-safe), custom-drawn result list, keyboard navigation.
- [ ] Sources: files (index), applications (Start Menu / Desktop shortcuts, UWP apps), commands, web searches, folders history.
- [ ] Actions: open, open folder & select, copy path, run as administrator, shell context menu.
- [ ] Icons via the shell image list with an in-memory cache.

**Gate:** hotkey → window < 30 ms, keystroke → frame < 16 ms (p99) on the 1 M-entry snapshot.

## P4 — Quick Switch and file-manager integration

- [ ] Detect common file dialogs and Explorer windows out of process (WinEvent hooks).
- [ ] Quick Switch: jump a file dialog to the folder of the active / recent Explorer window; menu of open folders, favorites, history.
- [ ] Type-to-search in Explorer and file dialogs; navigate the dialog/Explorer to a chosen result.

**Gate:** scripted test opens a Notepad "Save As" dialog and navigates it to a target folder.

## P5 — Settings, migration, extensibility

- [ ] `lr-settings`: settings model with defaults (filters, web searches, commands, favorites, hotkeys, priorities, custom indexes), JSON storage.
- [ ] Read-only import of the reference `Preferences.json` diff format and history files.
- [ ] Options window.
- [ ] Plugin interface for file-manager adapters (UI Automation based).

**Gate:** importing a reference profile reproduces its favorites, filters, custom commands and web searches.
