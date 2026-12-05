# Roadmap

Strategy: measure the reference, build OS-independent cores first and
verify them differentially, then wrap them in a native Windows shell.
Each phase ends with a gate checked by a tool. Feature-level status lives
in [docs/feature-inventory.md](docs/feature-inventory.md).

## P0 — Harness and baseline ✔

- [x] Workspace, MIT license, clean-room `.gitignore` (no vendor files, no user data).
- [x] Pin the reference binaries (`docs/binary-inventory.md`).
- [x] Headless .NET decompilation and string decryption through the obfuscator's own decryptor.
- [x] Recover the engine's protobuf schema and uniffi ABI (`docs/reverse-engineering/01-engine-api.md`).
- [x] `lr-oracle` drives the installed engine DLL; synthetic corpus; `compare.py`; `scripts/oracle-diff.sh`.
- [x] Telemetry documented (not implemented); Pro gating documented (implemented as normal features).
- [x] Baseline numbers (`docs/performance-baseline.md`).

**Gate:** `scripts/oracle-diff.sh` runs end to end — ✔

## P1 — Index ✔ (live-volume gate pending elevation)

- [x] Columnar `FileTable`, folder scanner, snapshots with checksum and pinyin-table fingerprint.
- [x] Priority rules (folder, attribute, extension, name regex).
- [x] `lr-ntfs`: MFT reader (any `Read + Seek`), USN record parsing and application, persisted journal cursor, volume enumeration, journal tail.
- [x] `lr-service`: LocalSystem named-pipe broker for read-only volume handles bound to the requesting process.
- [x] Folder watching (`ReadDirectoryChangesW`) for custom folder indexes.

**Gate:** MFT parsing verified on `mkntfs` images (`crates/ntfs/tests/image.rs`) ✔; 1.05 M entries in 43 MiB ✔.
Full-volume run (`lr index --ntfs C:`) needs `lr-service install` or an elevated prompt once — not yet run on the development machine.

## P2 — Matching and ranking ✔

- [x] Keyword, fuzzy and pinyin matchers; prefilter masks; score upper-bound pruning.
- [x] Measured scoring model: keyword 35/35, fuzzy 33/35 queries identical to the reference (remaining differences: the engine's embedded pinyin table).
- [x] Query grammar: folder parts, drive roots, filter keywords; search filters.
- [x] History-based boost (frecency + previous picks), combined ranking.
- [x] Incremental refinement while typing.

**Gate:** keyword 100 %, fuzzy ≥ 90 % — ✔ (100 % / 94 %)

## P3 — Launcher UI ✔

- [x] Tray icon, single instance, double-Ctrl and chord hotkeys.
- [x] Search bar: native edit (IME-safe), Direct2D/DirectWrite result list, keyboard and mouse navigation, light/dark themes, per-monitor DPI.
- [x] Sources: indexed files, Start Menu / desktop apps, commands, web searches, favorites, recent folders.
- [x] Actions: open, reveal, run as administrator, copy path, shell context menu, built-ins (`mkdir`, `touch`, `..`, `opt`, `rebuild`).
- [x] Shell icons cached by system image-list index.

**Gate:** keystroke → results on 1.05 M entries: following keystrokes p50 1.6 ms / p99 16.6 ms, first keystroke p50 14.7 ms (`lr bench --typing`) ✔; offscreen render check (`--screenshot`) ✔.

## P4 — Quick Switch and file-manager integration ✔

- [x] File dialogs and Explorer detected out of process (WinEvent hook, no injection).
- [x] Ctrl+G menu (open Explorer folders, favorites, recent folders) and auto-switch of new dialogs.
- [x] Type-to-search in Explorer / file dialogs; folder results navigate that window, file results fill the dialog.
- [x] Third-party file managers via command-line templates (Total Commander, Directory Opus, user-defined).

**Gate:** `listary-reimpl --selftest-quickswitch <folder>` opens a Save dialog and navigates it — ✔

## P5 — Settings, migration, extensibility ✔

- [x] `lr-settings`: model with defaults, JSON storage, usage history.
- [x] Read-only import of a Listary profile (diff format, history).
- [x] Options window + "Open settings file".
- [x] Extensibility: file-manager integrations as data (window class + command template).
- [x] Built-in adapters for apps without a command line: Files and OneCommander (UI Automation, their folders feed Quick Switch), WPS file dialog (UIA), WinRAR / Explzh extract dialogs (Win32 controls).
- [x] Standalone search window: every match in a virtual list, sortable columns, type / date sidebar, preview pane.

**Gate:** synthetic profile import test ✔; real profile import (1 378 history entries) ✔; `scripts/selftest-fileapps.sh` (all five adapters against stand-in windows) ✔; `--screenshot-search` over 1.05 M entries ✔.

## Next

- Run the live NTFS gate with `lr-service` installed; measure full-volume build time and memory.
- Check the file-app adapters against the real Files, OneCommander, WPS, WinRAR and Explzh (only stand-ins so far).
- Embed the engine's exact pinyin readings policy for full fuzzy parity.
