# Reference Binary Inventory

All observations are pinned to **Listary 6.3.6.99** (`FileVersion 6.3.6.99`,
installed under `C:\Program Files\Listary`). No vendor binary or data file is
stored in this repository.

## Components

| File | Kind | Bytes | SHA-256 | Role |
| --- | --- | ---: | --- | --- |
| `Listary.exe` | .NET Framework 4.8 WPF, obfuscated | 2,133,552 | `ce5b60c88ca197cbabe4382dfeef100769261a5930abb26cb5c275f382d6eb01` | UI and all product logic |
| `listary_engine.dll` | PE32+ x64, **Rust** (`listary-core`, rustc nightly-2025-07-06), uniffi 0.28 | 14,463,536 | `ba8d80eb567eb8c3d3d6f88bddd93f32f23e2ae9fa6eed5cbb2559a41e0c5a62` | Index + search engine |
| `Listary.Service.exe` | .NET Windows service | 31,792 | `1a4e6a2624a72380c4f00f1dbc41d3ad6d890e499f9f66c7ba91bdf54fe9911e` | Elevated helper (volume handles) |
| `Listary.Common.dll` | .NET | 38,952 | `d2ac031a57d0790d5d0a87f43f0bf820ba00aadfead6d9ce718ac9becffc7b0e` | Shared helpers, hotkey parsing, service defines |
| `Listary.Interop.dll` | .NET | 62,000 | `d4434b658bf7735483b034bffa65d9df7d0ec021c4813a5ecbc7bf3fabebdb90` | Shell interop (`OpenFolderAndSelect`, app activation) |
| `Listary.FileAppPlugin.dll` | .NET | 21,552 | `3572da3682644627d29f6a3689f9cc1f6122951bf715536948e739c6e70f4e3d` | File-manager plugin contract |
| `Listary.FileAppPlugin.Host.dll` | .NET | 30,768 | `fdfbd456fc314327fdf52bb914cb75bc64e0969d2267df16d4bdf835e26b09bc` | Plugin host |
| `ListaryHookHost32.exe` | PE32 native | 110,120 | `63320b342b4309e1d6ac2e4f1ac07c279469889765e213cdc9760ef9ae309426` | Loads the 32-bit hook |
| `ListaryHookHost64.exe` | PE32+ native | 137,776 | `ee708d3e98b7f73e35379b803bf829608086f5a0f116e33e29f98e13bce6beda` | Loads the 64-bit hook |
| `Hooks/ListaryHook32-6.1.10.1.dll` | PE32 native | 232,000 | `13a2e98e6881a9be70291ad2c63d2ce7a912ec831123533d8d60bca4de16f7fa` | Injected hook (`InstallHook`, `RemoveHook`, `HookShellWindow`, `CreateHookHelper`) |
| `Hooks/ListaryHook64-6.1.10.1.dll` | PE32+ native | 289,856 | `25afebf27fe48ce938dfc08cd6137132e46e275ba6ea76db8f26ae46554e3207` | Same, 64-bit |
| `cnmatch.bin` | data | 62,269 | `3afab3fbe804f02bef9bb1d99295447f347d8b5d3e944276b68102ccaaf82997` | Pinyin table of the C# launcher matcher |
| `FileAppPlugins/*` | .NET + FlaUI | — | — | UI Automation adapters: Files, OneCommander, WPS file dialog, WinRAR extract dialog, Explzh |

`Listary.pdb` ships next to `Listary.exe`; the managed code is name-obfuscated
(private-use identifiers rendered as `_EXXXX` by ILSpy) and string literals are
encrypted (`_E1EF._E070(id)`), see `docs/reverse-engineering/README.md`.

## Engine export surface (`listary_engine.dll`)

106 exports, all uniffi scaffolding: `ffi_listary_engine_rustbuffer_*`,
`ffi_listary_engine_rust_future_{poll,complete,cancel,free}_*`,
`uniffi_listary_engine_fn_*` and their `*_checksum_*` companions. The single
object `ListaryEngine` has a constructor and 21 methods; see
[01-engine-api.md](reverse-engineering/01-engine-api.md).

Source paths left in the binary map its module layout:

```text
listary-core/src/
  db/            builder, file_db, hard_link, priority, read_only, serialize,
                 snapshot, transaction, writer            (RocksDB + rkyv)
  indexer/       mod, folder/{id_pool, schedule, watcher}, ntfs/{list_nfts_volumes,
                 mft_reader, volume_change, volume_monitor_thread}
  indexed_search/{path_filter, score_based_searcher, service}
  string_matcher/{bm_searcher, fuzzy_pinyin_searcher, fuzzy_string_matcher,
                 keyword_string_matcher, pinyin_searcher}
  fuzzy/position_bitmap, pinyin/, unicode/, ffi/, utils/
```

Third-party crates (versions as linked): tokio 1.46, rayon 1.10, rkyv 0.7,
rust-rocksdb (git), notify 8, regex 1.10, aho-corasick 1.1, dashmap 5,
sentry 0.41, reqwest 0.12, hyper 1.4, uniffi_core 0.28, windows 0.56.

## Runtime footprint (measured on the reference machine, ~1.1 M indexed entries)

| Process | Private bytes |
| --- | ---: |
| `Listary.exe` | ~803 MB |
| `Listary.Service.exe` | ~17.5 MB |
| `ListaryHookHost32/64.exe` | ~1.3 MB each |

On-disk profile cache (`%APPDATA%\Listary\UserProfile\Cache\<machine>\`):
RocksDB `Index/` (~450 MB including write-ahead logs) and `DiskIndex.db`
(~47 MB, magic `SDRL`).
