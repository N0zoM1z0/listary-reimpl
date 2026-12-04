# 01 — Engine API (`listary_engine.dll`)

The engine is a Rust library exposed to the C# front end through
**uniffi 0.28** (contract version 26). The C# bindings are generated code
(uniffi-bindgen-cs style); the same interface also exists as a gRPC service
(`minicore.IndexedSearchService`, protobuf schema embedded in `Listary.exe`),
whose messages mirror the uniffi records field for field.

## Object and methods

```text
constructor ListaryEngine.new(user_id: String, log_file: Option<String>)
get_version() -> u32                                  (top-level function; 1)

method                     args                        returns           future
start                      StartParams                 IndexerInfos      rust_buffer
restart                    StartParams                 IndexerInfos      rust_buffer
add_indexes                AddIndexesParams            IndexerInfos      rust_buffer
remove_indexes             Vec<String> (indexer ids)   IndexerInfos      rust_buffer
wait_for_indexers          Vec<String>                 IndexerInfos      rust_buffer
get_indexer_infos          —                           IndexerInfos      rust_buffer
poll_indexer               String id                   bool              i8
rebuild_indexer            String id                   bool              i8
get_indexer_diagnostics    Option<String> file_path    String            rust_buffer
open_session               String session_id           bool              i8
search                     SearchParams                SearchSummary     rust_buffer
get_search_results         ResultsParams               SearchResults     rust_buffer
release_session            String session_id           ()                void
cancel_request             String request_id           ()                (sync)
echo                       String                      String            (sync)
get_process_info           —                           ProcessInfo{pid}  (sync)
shutdown                   —                           ()                (sync)
test_error / test_panic / test_server_error            ()                void
```

`user_id` is the device id described in [03-telemetry.md](03-telemetry.md);
`log_file` receives the engine's `tracing` log.

## Calling convention (uniffi 0.28)

- `RustBuffer { capacity: u64, len: u64, data: *mut u8 }`,
  `ForeignBytes { len: i32, data: *const u8 }`,
  `RustCallStatus { code: i8, error_buf: RustBuffer }` (0 ok, 1 error, 2 panic).
- Arguments are lowered into buffers allocated by the DLL
  (`ffi_listary_engine_rustbuffer_from_bytes`); buffers it returns are freed
  with `ffi_listary_engine_rustbuffer_free`.
- Every method takes a **cloned** object handle
  (`uniffi_listary_engine_fn_clone_listaryengine`) that it consumes.
- Async methods return a future handle (`u64`). Drive it with
  `rust_future_poll_<T>(handle, callback, data)`; the callback receives
  `0` (ready) or `1` (poll again). Then `rust_future_complete_<T>` and
  `rust_future_free_<T>`.
- Wire format: big-endian integers, `bool` as one byte, strings
  `i32 len + UTF-8` inside compound values but raw bytes as a top-level
  argument, `Option` = `0|1` byte + value, `Vec` = `i32 count` + items,
  enums = 1-based `i32` index (+ fields), records = fields in declaration
  order.
- Errors (`code == 1`) carry an enum with three variants, each a message
  string.

## Records (declaration order = wire order)

```text
StartParams        { saved_index_path: String, indexes: Indexes, priority_rules: PriorityRules }
AddIndexesParams   { indexes: Indexes, priority_rules: PriorityRules }
Indexes            { ntfs_volume_indexes: Vec<NtfsVolumeIndex>, custom_folder_indexes: Vec<CustomFolderIndex> }
NtfsVolumeIndex    { force_rebuild_index: bool, volume_name: String,
                     volume_handle: u64, async_volume_handle: u64, volume_mft_data_handle: u64 }
CustomFolderIndex  { force_rebuild_index: bool, path: String, update_type: UpdateType,
                     update_interval: u32 (s), update_time_of_day: u32 (s), update_day_of_week: u32, watch: bool }
PriorityRules      { search_folder_rules, search_attribute_rules, search_name_regex_rules, search_extension_rules,
                     sort_folder_rules, sort_attribute_rules, sort_name_regex_rules, sort_extension_rules }
  FolderRule { priority, folder: String }   AttributeRule { priority, attribute: u32 }
  NameRegexRule { priority, regex: String, apply_to_folders: bool, apply_to_files: bool }
  ExtensionRule { priority, extension: String }
IndexerInfo        { id: String, state: Building|Ready|Error, is_updating: bool,
                     error_message: Option<String>, last_change_time: u32, item_count: u32 }
SearchParams       { session_id: String, request_id: Option<String>, query: String,
                     string_matcher_type: Keyword|Fuzzy, max_results: i64,
                     only_search_in_paths: Vec<String>, folder_parts: Vec<OrderedFolderParts>,
                     search_for_folders: bool, search_for_files: bool, search_for_low_priority_files: bool,
                     date_modified_start: u32, date_modified_end: u32 (Unix s; 0 / u32::MAX = open),
                     file_extensions: Vec<String>, only_match_base_name: bool, score_by: MatchScore|Combined }
OrderedFolderParts { parts: Vec<StringMatch { query: String, string_matcher_type }> }
SearchSummary      { session_id: String, total_count: u64 }
ResultsParams      { session_id: String, sort_by: NoSort|Score|FileName|LastWriteTime,
                     sort_descending: bool, pagination: { offset: u64, length: u64 } }
SearchResults      { details: Vec<Detail> }
Detail             { path: String, is_folder: bool, file_name: String, last_write_time: u64 (Unix ms),
                     match_score: i32, combined_score: u64, priority: Priority, indexer_type: Ntfs|Folder }
Priority           Ignored | Low | Normal | InternalHigh | High
```

## Observed behaviour

- Indexer ids: `CustomFolderIndexer/<path>` for folders (the NTFS form is
  built by the front end from the volume name).
- `start` returns immediately with indexers in `Building`; poll
  `get_indexer_infos` until `Ready`. `wait_for_indexers` blocks for indexers
  that keep watching.
- The index root itself is a searchable entry whose name is its full path.
- `get_search_results` returns **nothing** (and logs a warning) when
  `offset + length` exceeds `total_count`; callers must clamp.
- `combined_score` = `(match_score + 2^23) << 32 | boost`, boost being 0
  without history; `last_write_time` is in milliseconds.
- Folder indexing of an 8 001-entry tree took 4.8–88 s cold (throttled
  walk); NTFS volumes come from the MFT (`mft_reader`) and the USN journal
  (`volume_monitor_thread`).

## NTFS volume handles

The engine never opens volumes itself: the front end passes three raw
handle values per volume (`GENERIC_READ | GENERIC_WRITE` on `\\.\X:`, the
same with `FILE_FLAG_OVERLAPPED` for asynchronous USN reads, and
`X:\$MFT::$DATA` with `FILE_READ_ATTRIBUTES`).

They come from `Listary.Service` (service `ListaryServiceV2`, running as
SYSTEM), which exposes a WCF `net.pipe://localhost/Listary/ListaryService`
endpoint with `CreateFile(target_pid, path, access, flags)`: it opens the
path itself and `DuplicateHandle`s the result into the target process
(`DUPLICATE_SAME_ACCESS`). The endpoint does not restrict the path, the
access mask or the caller. This keeps the UI unelevated.

Our `lr-service` keeps the same split but only brokers volume and `$MFT`
handles, read access only, and only to the process that asks (checked with
`GetNamedPipeClientProcessId`).
