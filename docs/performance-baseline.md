# Performance Baseline

## Reference (Listary 6.3.6.99, measured on the development machine)

| Metric | Value |
| --- | ---: |
| `Listary.exe` private bytes (steady state, ~1.1 M entries) | ~803 MB |
| `Listary.Service.exe` private bytes | ~17.5 MB |
| On-disk index (RocksDB + WAL + `DiskIndex.db`) | ~500 MB |
| Engine query latency on an 8 k-entry folder index | 0.7–10 ms |
| Folder indexer, 8 001 entries, cold / warm cache | 88 s / 4.8 s |

## listary-reimpl

`lr bench` over a 1 050 963-entry snapshot (`/usr` + a source tree, Linux,
release build, 4 worker threads, `tools/bench/queries.txt`, 5 rounds each):

| Metric | Keyword | Fuzzy |
| --- | ---: | ---: |
| p50 | 6.9 ms | 8.5 ms |
| p90 | 14.7 ms | 23.0 ms |
| p99 | 19.1 ms | 29.3 ms |

Typing simulation (`lr bench --typing`, each keystroke refines the previous
keystroke's matches): first keystroke p50 14.7 ms / p99 20.1 ms; following
keystrokes p50 1.6 ms / p90 12.5 ms / p99 16.6 ms (keyword), p50 4.8 ms /
p99 14.6 ms (fuzzy).

Worst cases are 1–2 letter queries matching most of the index (`a`: 597 k
matches). Index footprint for the same 1.05 M entries: **43 MiB** in memory,
43 MiB snapshot, snapshot load 80–110 ms, process RSS 47 MB while indexing.

Synthetic 8 001-entry corpus (Windows): 0.3 MiB in memory, indexed in 5.5 s
over a cold `/mnt/c` cache.

Search window (`--screenshot-search` on Windows over the same 1.05 M-entry
snapshot, query → every match listed and sorted):

| Query | Results | Relevance | Name | Folder | Date |
| --- | ---: | ---: | ---: | ---: | ---: |
| `a` | 596 883 | 100 ms | 334 ms | 390 ms | 185 ms |
| `py` | 113 932 | 21 ms | | | |
| `lib` | 20 480 | 9 ms | | | 12 ms |
| `report` | 970 | 10 ms | | | |

Process with the window open on that index and 597 k results: 79 MB peak
working set, 51 MB private.

Live system volume (Windows 11, `lr index --ntfs C:` through `lr-service`,
2026-12-05): 1 369 600 MFT records (0 corrupt) → 597 164 entries in
2 172 ms; 29.0 MiB in memory; snapshot written in 74 ms. The reference
keeps ~500 MB of index on disk for the same machine.

Launcher UI on that machine (`--screenshot-launcher`, the real window,
1.75× DPI, C: index; `LR_TRACE=1` prints the steps):

| Step | Time |
| --- | ---: |
| hotkey → window positioned | 15–25 ms |
| hotkey → results applied | 45–100 ms |
| frame (software Direct2D) | 2–10 ms |
| enter action mode (→) | 3–5 ms |
| Windows context menu, cold / warm (background thread) | 5–6 s / ~0.8 s |
| every icon of a result page (background threads) | 0.3–0.7 s |

Double-click menu (`--selftest-dialog`, `LR_TRACE=1`): double-click on
empty space → menu drawn in 80–95 ms once the app has warmed up (UI
Automation hit test ~10 ms, entries ~20–30 ms from the cached folder
list, window ~15 ms, first paint ~40 ms). Cold, before these fixes:
0.75–2.5 s (UI Automation start-up, asking Explorer for open folders,
reading special-folder icons, and taking the foreground — the menu now
never activates, like the system's menus).

Software rendering instead of a Direct3D device: 56 MB instead of 83 MB
peak private memory with the 597 k-entry index (same frame times).

## Targets

| Metric | Target |
| --- | ---: |
| Private memory, ~1–2 M entries | < 80 MB |
| On-disk index | < 60 MB |
| Keystroke → results (p99, incremental) | < 16 ms |
| Hotkey → visible window | < 30 ms |
| Cold start → tray | < 150 ms |

## Search window scrolling (`--perf-search --query sora --filter pic`)

441 results, 28 rows a page, 150 % scale. The list view's own drawing cost
~1.5 ms a row in GDI (themed row backgrounds, measuring and ellipsis of
every cell on every paint): a full repaint took 46–53 ms, so dragging the
scroll bar ran at ~12 frames a second and felt sticky. Rows are now drawn
through `NM_CUSTOMDRAW` (one fill, one icon, one `ExtTextOutW` a cell;
texts cut to the column width once and kept):

| | before | after |
| --- | ---: | ---: |
| full list paint (`WM_PRINTCLIENT`) | 46–50 ms | 6–12 ms |
| page step (scroll + draw) p50 | 74–92 ms | 30–35 ms |
| list paint per page step | 49–59 ms | 12 ms |
| 1-row step paint | 4.6–5.4 ms | 0.6–1.1 ms |

The window under test is layered (transparent, click-through), which
adds to the page-step frames; the paint figures are the control's own.

Folder sizes (added later) are walked on a background-priority thread for
the rows in view only (2 s / 200 k entries per folder, then shown as a
lower bound "> …"; cached 5 minutes); a walk stops when its row leaves the
view, and arriving sizes repaint the list at most every 80 ms. With them
(`--query sora`, 595 files and folders): page step p50 32–34 ms, p95
43–45 ms; without the coalescing and the in-view check it was p50 55 ms,
p95 136 ms.

Idle cost of the running app (60 s, nothing used): 0 ms CPU.

## Memory by part (`--perf-memory`, Windows, 1.06 M-entry index)

Each step as the running app goes through it; private bytes / threads.

| Step | Private | Threads |
| --- | ---: | ---: |
| index snapshot loaded | +51.8 MB | 0 |
| first file created after start | +1.5 MB (was +24.7 MB) | 0 |
| launcher window + dialog bar | +6.3 MB | +7 |
| UI Automation | +1.2 MB | +5 |
| context menu handlers (shell extensions) | +5.8 MB | +8 |
| launcher search + icons | +8.1 MB | 0 |
| double-click menu | +8.4 MB | +5 |
| search window, every match of `a` | +4.3 MB | +6 |
| total after all of it, then 60 s idle | 81.6 MB | 27 |

Repeating menus, launcher searches and search-window queries five times
each leaves private bytes flat (no leak). The threads that come and go are
the system thread pool's (14 of them leave after a minute idle).

The index columns are exactly full after loading a snapshot; with `Vec`'s
doubling the first file created after start doubled every column (+25 MB
of commit, +50 MB once the name bytes doubled too). They now grow in
steps of 1/16.
