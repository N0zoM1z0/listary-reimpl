# 08 — Lessons Learned (reusable for the next reimplementation)

A retrospective of what worked, what cost time, and what to do first next
time. Most of it applies to any "rebuild a Windows desktop app from its
behaviour" project: a .NET/WPF front end, a native engine, shell hooks and a
privileged service.

## 1. Strategy: three kinds of evidence, in this order

1. **Observe and measure the running reference.** Behaviour is the
   specification. Settings it writes, files it keeps, windows it creates
   (class names, timings, placement), what a click does. This is what users
   compare against.
2. **Drive its native engine as an oracle.** Where exact parity matters
   (match scores, result order), call the reference's own engine on a
   synthetic corpus and diff every result (§3). That settles questions
   reading code cannot settle cheaply.
3. **Read the decompiled front end for structure.** Models, defaults, ids,
   which component owns a feature, what is gated. Read it to know *what*
   to build and *which names and ids* to keep, not *how* to write it.

Decompiled code answers "what are the parts and their defaults"; the oracle
answers "what exactly does it compute"; observation answers "what does the
user see and when". Mixing them up wastes time. For example, reading UI code
to infer scoring was slower and less exact than the oracle. Conversely, the
oracle cannot tell you that a menu header carries a ☆ button.

## 2. .NET front end: get to greppable text fast

The front end was obfuscated (string encryption, private-use Unicode
identifiers). What paid off:

- **Decrypt strings with the obfuscator's own decryptor**, invoked by
  reflection from PowerShell (`tools/ilspy/decrypt-strings.ps1`). Then
  inline the literals into a copy of the decompiled tree
  (`inline_strings.py` → `re-cache/ilspy/Listary.inlined/`). After that,
  plain `grep` works for almost everything. This one step made every later
  question a 10-second search.
- ILSpy prints private-use identifier characters as `_EXXXX`; reflection
  needs the real character. Keep a helper to convert both ways.
- PowerShell does not apply the app's `.exe.config` binding redirects.
  Resolve assemblies by simple name from a **compiled C#**
  `AssemblyResolve` handler: a scriptblock handler deadlocks when the CLR
  loader calls it.
- **Embedded protobuf schemas**: run the generated `*Reflection` static
  constructor and render its `FileDescriptorProto` back to `.proto`
  (`tools/proto/`). The gRPC schema mirrored the engine's uniffi records
  field by field, a free cross-check of the ABI notes.
- **BAML is greppable with `strings`.** Without a BAML decompiler,
  `strings -n 3 view.baml` still yields control names, bindings, resource
  keys and attached properties. It answered real questions in seconds:
  - which option sections are Pro-gated (`ProBadge` + `FeatureType`:
    `theme_dark`, `theme_system`, `custom_index_option`, …);
  - that the result list is a virtualising `ListBox`, which fixes the
    wheel behaviour;
  - what the add-favorite window contains.
- Find features by **localisation keys** (`LocKey.*`) and **default-item
  GUIDs**. They survive obfuscation and lead straight to the model that owns
  the feature, e.g. `FavoriteFolderMenuItem` defaults with their GUIDs and
  shell paths.
- Look for **enums of "kinds"** (`SpecialMenuItemType`, `MenuType`,
  `BuiltinCommandType`, `SearchBarType`). They list a subsystem's whole
  feature surface in a few lines.

## 3. The native engine as a differential oracle

The engine is a Rust DLL behind a **uniffi** C ABI. Driving it directly
(`oracle/`, `scripts/oracle-diff.sh`) gave exact parity on matching and
scoring:

- Learn the binding generator's ABI once and keep notes
  ([01-engine-api.md](01-engine-api.md)). For uniffi 0.28:
  - Buffers are allocated and freed by the DLL.
  - Object handles are cloned and the clone is consumed by every call.
  - Async methods return futures you poll with a callback.
  - The wire format is big-endian, length-prefixed.
  - Strings are raw at top level but length-prefixed inside records.

  Each of these cost an hour when unknown.
- **Generate the corpus; never index real data.** A synthetic tree (ASCII,
  digits, separators, camelCase, Han characters, pinyin traps) in a temp
  directory, with the engine's own work directory also in temp. The user's
  profile stays untouched and the run is reproducible.
- **Compare every match and every score**, not just the top result. The
  findings that mattered were all small:
  - positions are UTF-8 byte offsets, so a Han char moves by 3;
  - the acronym walk skips the char after a separator;
  - the engine embeds its own pinyin table (`夹` never matches `g`).
- Expect **API quirks**: `get_search_results` silently returns nothing
  when `offset + length` exceeds the total. Note them next to the ABI.
- When the reference's data differs from its own data (the C# pinyin table
  vs the engine's embedded one), say so in the notes. Then choose
  deliberately and offer an opt-in (`--pinyin-table`) that reads the user's
  installed copy in place, rather than copying it into the repo.

## 4. Settings and data formats: keep the reference's ids

- Settings lists were stored as a **diff against built-in defaults**
  (`Insertions` / `Updates` / `Deletions` / `Moves`, keyed by GUID). Ship
  the same defaults with the **same GUIDs**, and an imported profile's
  deletions and renames apply as-is (search filters, favorites).
  Discovering this early would have saved a later fix for favorites.
- Flat `Section.Key` settings are cheap to import. Import read-only, never
  write back to the reference's files.
- Defaults are part of behaviour. The favorites menu looked empty until we
  shipped the reference's default places (Quick Access, This PC, Documents).
  Settings written before a default existed need a one-time seeding flag.

## 5. Behavioural findings about Windows that the decompiled code did not show

These came from watching real windows. They will recur in any shell-integration
project.

- **File dialogs take the foreground before they are built.** Classifying a
  `#32770` once at `EVENT_SYSTEM_FOREGROUND` misses browsers' upload dialogs:
  the shell view and file-name box arrive later. Re-check for a few seconds.
- **A browser upload is an in-process `IFileOpenDialog`.** To test it end to
  end:
  - Use a throwaway browser profile.
  - WebDriver BiDi clicks and script `click()` do *not* open the picker. One
    real key press does, sent with `SendInput` only after re-checking that
    the test window is in front.
  - Read the outcome from the page title.
- **A file dialog's current folder** is in its address toolbar caption
  (`"Address: C:\…"`, localised prefix): split at `": "`. Places that are not
  folders (This PC, libraries) give no path.
- **Shell places**:
  - Windows 11 no longer parses `::{679f85cb-…}` (Quick Access, now Home).
    `shell:::{CLSID}` works everywhere.
  - A common file dialog cannot show Home at all ("catastrophic failure").
  - Probe such behaviour with side-effect-free APIs (`SHParseDisplayName`,
    PowerShell `Shell.Application.NameSpace(...)`), never by driving real
    dialogs on the user's desktop.
- **Empty space vs an item in Explorer's view**: hit-test the view window
  itself, MSAA `accHitTest` on `AccessibleObjectFromWindow(view,
  OBJID_CLIENT)`: `CHILDID_SELF` means empty space (what the reference's
  hook does). Not UIA `ElementFromPoint`: it hit-tests the whole desktop
  and on Windows 11 can answer with an invisible WinUI popup host above
  the view ("主机弹出窗口", a Pane) that clicks go through, so a
  double-click on a folder looked like one on empty space. Ask *at the
  first click*, before a double-click on a folder has navigated away. The
  first query into a process is the slow one, so pre-connect when an
  Explorer window comes to the front.
- **Popup menus from a background process**:
  - Taking the foreground costs ~200 ms and can fail. Show the menu without
    activating it, read keys from the low-level keyboard hook, and close it
    on an outside click from the mouse hook or on a foreground change, like
    the system's menus.
  - A close that arrives through a *sent* message does not wake
    `GetMessage`, so post a `WM_NULL` to wake the menu loop.
- **Context menus are slow because of shell extensions.**
  `QueryContextMenu` took 5–6 s cold (antivirus, archivers). Build the menu
  on a dedicated STA thread with its own message loop, fill dynamic
  submenus with `IContextMenu3::HandleMenuMsg2(WM_INITMENUPOPUP)`, and warm
  it up in the background after start.
- **Privileged volume access**: the reference's SYSTEM service hands out
  duplicated handles over a named pipe with no restriction on path, access
  or caller. Keep the split (unelevated UI, small broker), but restrict it
  to read-only volume and `$MFT` handles for the calling process only.

## 6. Measure before changing anything

Every performance fix that stuck started with a harness that printed numbers.
Guesses were wrong about half the time.

- **Build timing modes into the app** (`--perf-search`, `--perf-memory`,
  `--perf-events`, `LR_TRACE=1` step traces, `--screenshot-*`).
  - They run before the single-instance check, use scratch stores and
    transparent windows, and leave the user's running instance alone.
  - They stay in the code and get reused.
- Examples where measuring changed the conclusion:
  - **"Sticky" scroll bar**: our callbacks cost < 1 ms a frame, but the
    list view's own GDI drawing cost ~1.5 ms a row. Custom-drawing the rows
    made full repaints 4–8× cheaper. Toggling parts off one at a time
    (text, icons, double buffering) and painting into a memory DC with
    `WM_PRINTCLIENT` isolated the cause without a visible window.
  - **"Idle CPU 10 %"**: a per-thread CPU sample showed it was user
    activity. A counting probe showed the suspected global WinEvent hook
    cost nothing. No change needed.
  - **"Memory grows to 120 MB"**:
    - A step-by-step private-bytes harness showed no leak: repeats stayed
      flat.
    - It also showed that the first file created after start doubled every
      index column (`Vec` growth, +25–50 MB of commit). Small geometric
      growth fixed it.
    - Threads that "leak" are often the system thread pool. Idle a minute,
      then count again.
  - **First double-click slow (0.75–2.5 s)**: traced to UIA start-up,
    asking Explorer for open folders, reading icons and taking the
    foreground. Each was warmed, cached or removed: 80–95 ms.
- **Sample the real process read-only**: per-thread CPU and private bytes
  with `Get-Process`, modules with their paths. For Windows UI, a
  layered alpha-0, click-through window *on* a monitor paints normally and
  can be captured with `PrintWindow`. An off-screen window does not paint.

## 7. Working on someone's live desktop

The reference and our app both run on the user's machine while we work.

- Announce any test that shows windows. Never "probe" behaviour that may
  raise error boxes on their screen. Use pure APIs or pure functions instead.
- Never send unknown command-line flags to a build that might forward them
  to the running instance (single-instance wake-ups).
- Kill only processes you started, by their path. A piped `| head` on
  Windows leaves the child running and holding the exe.
- Keep user data out of logs, notes and commits (user names in paths,
  host names, emails). Grep the staged diff before every commit.

## 8. Clean-room hygiene that held up

- `re-cache/` (decompiled code, decrypted strings, recovered `.proto`,
  analyzer databases) is gitignored. Notes in `docs/reverse-engineering/`
  describe interfaces, formats, measured behaviour and test vectors in our
  own words.
- Vendor binaries and data files are never committed (`.gitignore` covers
  `*.exe *.dll *.bin …`). Parity data is read from the user's install,
  behind an explicit option.
- Licensing, activation and telemetry are **documented, not built**.
  Knowing exactly what is sent ([03-telemetry.md](03-telemetry.md)) and what
  is gated ([04-pro-features.md](04-pro-features.md)) is enough to state
  the difference, and gated features become ordinary features.

## 9. Checklist for the next project

1. Inventory the install: processes, services, DLLs (native vs managed),
   data and settings locations, plugin folders and manifests.
2. Decompile the managed parts. Decrypt and inline strings until `grep`
   works. Dump embedded schemas. Run `strings` over BAML.
3. List the feature surface from enums, `LocKey`s, default-item GUIDs and
   gating badges. Write the feature inventory before writing code.
4. Find the native engine's ABI. Build the oracle on a synthetic corpus and
   a differential test before the matcher.
5. Record settings formats, including the diff-against-defaults scheme.
   Keep the ids.
6. Document telemetry and licensing first, so they are never accidentally
   rebuilt.
7. For every UI behaviour, write down what is observed (class names,
   timings, placement, keys), then build self-tests that reproduce it
   (fixture dialogs, a browser upload page, stand-in windows for
   third-party apps).
8. Add timing and memory harnesses as soon as there is a UI. Keep them in
   the code.
