# Architecture

## Process model

```text
 ┌──────────────────────────── lr.exe / listary-reimpl.exe (user, unelevated) ───┐
 │  ui (Win32 + Direct2D/DirectWrite)   tray · hotkeys · search bar · menus      │
 │  app: launcher · search window · quick switch · file-app adapters · settings  │
 │  search ── index (columnar FileTable) ◄── ntfs (MFT + USN) / folder scanner   │
 └───────────────▲────────────────────────────────────────────────────────────────┘
                 │ named pipe: "give me read handles for volume X:"
 ┌───────────────┴──────── lr-service (SYSTEM, optional) ────────┐
 │ opens \\.\X: and X:\$MFT read-only, DuplicateHandle → client   │
 └────────────────────────────────────────────────────────────────┘
```

The engine runs in-process: no IPC, no serialization between UI and
search. Without the service the app falls back to folder scanning plus
`ReadDirectoryChangesW`.

## Crates

```text
lr-core      shared types: FileAttributes, Priority, time, errors
lr-matcher   fold table, pinyin table, prefilter masks, keyword/fuzzy matchers
lr-index     FileTable (struct-of-arrays), folder scanner, snapshot, priority rules
lr-search    query parser, pruned parallel scan, result pages
lr-ntfs      (Windows) volume enumeration, MFT enumeration, USN journal tail
lr-service   (Windows) elevated volume-handle broker
lr-settings  settings model, JSON storage, import of the reference profile
lr-cli       `lr` headless tool: index, search, batch, bench, import
lr-app       (Windows) the desktop application `listary-reimpl.exe`
lr-oracle    (Windows) differential harness for the reference engine
```

Everything above `lr-ntfs`/`lr-service`/`lr-app` is OS-independent and
tested on Linux; Windows crates are cross-compiled from WSL2 with
`x86_64-pc-windows-gnu`.

## App internals (`lr-app`)

```text
UI thread                         search thread             indexer threads
─────────                         ─────────────             ───────────────
wnd_proc ── EN_CHANGE ─request──► coalesce → items::run ──► reads FileTable (RwLock)
   ▲                              (apps, commands, web,       ▲
   └──── WM_APP_RESULTS ◄──────── favorites, files)            │ USN tail / folder watch
LL keyboard hook (double Ctrl, Ctrl+G, type-to-search)        │ writes, bumps generation
WinEvent hook (file dialogs → auto Quick Switch)              │
                                                              │
search window ── query ──► search-window thread ──────────────┘
   ▲ ◄── WM_SW_RESULTS ─────── (every match, sorted)
   ▲ ◄── WM_SW_META/PREVIEW ── metadata thread (STA: sizes, icons, thumbnails)
file-app adapters ──► UIA thread (MTA, connection / transaction timeouts)
action mode / search-window menu ──► shell-menu thread (STA + message loop)
icons ──► two loader threads (per extension / per path)
open, reveal, run, save history ──► launch thread
```

Searches keep the previous keystroke's matches (`FileCache`) and refine
them while the query only grows and the index generation is unchanged.
The search window lists every match through an owner-data list view: rows
are rendered from the index only when they scroll into view, and the
column sorts use packed keys (folder rank, eight folded name bytes at a
time) instead of string comparisons. Calls into other processes (UI
Automation, `WM_GETTEXT`) always run off the UI thread or with timeouts;
so do shell extensions (context menus), icon extraction and program
starts. The launcher renders with software Direct2D (no Direct3D device).
A search bar window follows file dialogs (`dialogbar.rs`); Listary-style
menus (double-click, dialog bar, Ctrl+G) are drawn by `popupmenu.rs`
(Direct2D, nested message loop like `TrackPopupMenu`).
Modal UI (context menus, tray menu) runs without holding the app state
borrow so re-entrant messages are safe.

## Data layout

`FileTable` keeps one row per file or folder in parallel columns (mask,
parent, name offset/length, flags, attributes, mtime, priority) plus one
UTF-8 name arena: ~25 bytes + name per entry. Roots are rows whose name is
a full path. A scan reads the mask column first and touches names only for
entries that can match. Snapshots write the columns back to back and load
with a few large reads; masks are rebuilt when the pinyin table changed.

## Mapping to the reference

| Reference | Replacement |
| --- | --- |
| `listary_engine.dll` (Rust, RocksDB, uniffi) | `lr-index` + `lr-search` + `lr-ntfs`, in-process |
| `Listary.exe` (WPF) | `lr-app` (Win32/Direct2D) |
| `Listary.Service.exe` (WCF, SYSTEM) | `lr-service` (named pipe, read-only volume handles) |
| `ListaryHook*.dll` + hosts (injection) | out-of-process: low-level keyboard hook + WinEvent hook + COM (`IShellWindows`), no injection |
| `FileAppPlugins/*` (.NET, FlaUI) | `fileapps.rs` + `uia.rs`: native adapters, UIA on its own thread |
| `FileSearchWindow` (WPF) | `searchwin.rs` + `filesearch.rs` |
| `cnmatch.bin` | built-in table from pinyin-data + curated heteronyms (optional: read installed `cnmatch.bin`) |
| RudderStack / Sentry / AutoUpdater | not implemented |
