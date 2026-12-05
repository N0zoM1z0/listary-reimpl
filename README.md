# listary-reimpl

An independent, high-performance **Rust** reimplementation of the
[Listary](https://www.listary.com/) file search and launcher for Windows.

This is a *reimplementation*, not a reconstruction: the goal is feature and
behaviour parity with Listary 6.3 while being much lighter and faster, not
byte-for-byte equivalence. The reference install is studied for behaviour,
data formats and interfaces; all code here is written from those
specifications.

> Not affiliated with or endorsed by Bopsoft. "Listary" names the reference
> application this project is compatible with.

## Download

Windows x64 builds are on the
[Releases](https://github.com/N0zoM1z0/listary-reimpl/releases) page: unzip
and run `listary-reimpl.exe` (see [usage](docs/usage.md)). Tags `v*` are
built and published by GitHub Actions.

## Why

The reference application is a .NET Framework 4.8 WPF front end over a Rust
search engine (`listary_engine.dll`, exposed through uniffi), plus native
shell hooks and a .NET Windows service. On a typical developer machine it
holds ~800 MB of private memory and a ~500 MB on-disk index. Almost all of
that is the managed UI layer and the RocksDB-backed index, not the search
itself.

listary-reimpl keeps everything native and in one process:

| | Reference 6.3.6 | Target |
| --- | ---: | ---: |
| Private memory (~1–2 M files) | ~803 MB | < 80 MB |
| On-disk index | ~500 MB | < 60 MB |
| Keystroke → frame (p99) | TBD | < 16 ms |

Measured so far (`docs/performance-baseline.md`): the system volume of the
development machine (597 k entries) indexes from the MFT in **2.2 s** into
**29 MiB**; 1.05 M entries take **43 MiB** in memory and on disk; while typing, each further keystroke
refines the previous matches in **1.6 ms** (p50) over the whole index.
Scores match the reference engine exactly in keyword mode and on 33/35 fuzzy
queries (`scripts/oracle-diff.sh`).

What is there: the launcher (double Ctrl), a standalone search window with
filters and preview, Quick Switch for file dialogs, Explorer, command-line
file managers and built-in adapters for Files, OneCommander, WPS, WinRAR and
Explzh, NTFS indexing from the MFT with live USN updates, and read-only
import of an existing Listary profile.

## Workspace

```text
crates/
  core/      lr-core      shared types: attributes, priorities, time, errors
  matcher/   lr-matcher   keyword / fuzzy / pinyin matchers + prefilter masks
  index/     lr-index     columnar in-memory file table, folder scan, snapshots
  search/    lr-search    query parser, pruned parallel scan, incremental refinement
  ntfs/      lr-ntfs      MFT reader, USN journal, volume handles (Windows parts)
  service/   lr-service   elevated read-only volume-handle broker (Windows)
  settings/  lr-settings  settings, usage history, Listary profile import
  app/       lr-app       the desktop app `listary-reimpl.exe` (Win32 + Direct2D)
  cli/       lr-cli       `lr` tool: index, search, batch, bench, import
oracle/                   differential harness driving the reference engine DLL
tools/
  ilspy/  ida/  proto/   reverse-engineering helpers (outputs stay in re-cache/)
scripts/                 WSL2 wrappers (ilspy dump, headless IDA, Windows builds)
docs/                    architecture, binary inventory, RE specifications
```

Status per phase: [ROADMAP.md](ROADMAP.md); per feature:
[docs/feature-inventory.md](docs/feature-inventory.md); how to build and use
it: [docs/usage.md](docs/usage.md).

## Usage

```bash
lr index /data D:\Projects -o index.lrix      # build a snapshot
lr search index.lrix "annual report"           # keyword search (query syntax: a\ b\ name, x:\, doc:)
lr search index.lrix vsc --fuzzy               # fuzzy / acronym / pinyin search
lr bench index.lrix tools/bench/queries.txt    # latency percentiles
```

## Documentation

- [Usage](docs/usage.md) — build, keys, query syntax, NTFS broker, settings
- [Roadmap](ROADMAP.md) — phases P0–P5 and their gates
- [Feature inventory](docs/feature-inventory.md) — parity matrix
- [Architecture](docs/architecture.md) — process model, crates, data layout
- [Binary inventory](docs/binary-inventory.md) — pinned reference build
- [Performance baseline](docs/performance-baseline.md)
- [Reverse-engineering notes](docs/reverse-engineering/README.md) — engine API, scoring model, telemetry, Pro gating, query grammar and settings, file-app plugins and the search window

## Build

```bash
cargo test --workspace                          # OS-independent crates, any host
cargo build --release --target x86_64-pc-windows-gnu   # Windows binaries from WSL2
```

## Clean-room boundary

- No vendor binaries, decompiler output, analyzer databases or user data are
  committed. Raw analysis output stays in the gitignored `re-cache/`.
- `docs/reverse-engineering/` holds specifications written in our own words:
  interfaces, data formats, behaviour and test vectors.
- Licensing, activation and telemetry of the reference application are
  documented for completeness but never reimplemented, patched or bypassed.

## License

[MIT](LICENSE)
