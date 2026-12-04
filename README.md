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

Already measured (`docs/performance-baseline.md`): 1.05 M entries take
**43 MiB** in memory and on disk; keyword queries run at p50 6.9 ms over the
whole index. Scores match the reference engine exactly in keyword mode and
on 33/35 fuzzy queries (`scripts/oracle-diff.sh`).

## Workspace

```text
crates/
  core/      lr-core     shared types: attributes, priorities, time, errors
  matcher/   lr-matcher  keyword / fuzzy / pinyin matchers + prefilter masks
  index/     lr-index    columnar in-memory file table, folder scan, snapshots
  search/    lr-search   query parser, pruned parallel scan, result pages
  cli/       lr-cli      `lr` tool: index, search, batch, bench
oracle/                  differential harness driving the reference engine DLL
tools/
  ilspy/  ida/  proto/   reverse-engineering helpers (outputs stay in re-cache/)
scripts/                 WSL2 wrappers (ilspy dump, headless IDA, Windows builds)
docs/                    architecture, binary inventory, RE specifications
```

More crates (ntfs, service, settings, app) land as the roadmap
progresses; see [ROADMAP.md](ROADMAP.md) and [docs/architecture.md](docs/architecture.md).

## Usage

```bash
lr index /data D:\Projects -o index.lrix      # build a snapshot
lr search index.lrix "annual report"           # keyword search (query syntax: a\ b\ name, x:\, doc:)
lr search index.lrix vsc --fuzzy               # fuzzy / acronym / pinyin search
lr bench index.lrix tools/bench/queries.txt    # latency percentiles
```

## Documentation

- [Roadmap](ROADMAP.md) — phases P0–P5 and their gates
- [Architecture](docs/architecture.md) — process model, crates, data layout
- [Binary inventory](docs/binary-inventory.md) — pinned reference build
- [Performance baseline](docs/performance-baseline.md)
- [Reverse-engineering notes](docs/reverse-engineering/README.md) — engine API, scoring model, telemetry, Pro gating, query grammar and settings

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
