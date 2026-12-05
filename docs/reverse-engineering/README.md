# Reverse-Engineering Workflow & Clean-Room Rules

The goal is behavioural compatibility, so most knowledge comes from
observing the reference application and measuring it, not from reading its
code. Everything runs headlessly from WSL2 against the Windows host.

## Tools

| Tool | Use |
| --- | --- |
| [`scripts/ilspy-dump.sh`](../../scripts/ilspy-dump.sh) | Decompile a .NET assembly with `ilspycmd` into `re-cache/ilspy/<name>/` |
| [`tools/ilspy/decrypt-strings.ps1`](../../tools/ilspy/decrypt-strings.ps1) + [`inline_strings.py`](../../tools/ilspy/inline_strings.py) | Collect every obfuscated string id, decrypt them by invoking the obfuscator's own decryptor through reflection, and inline the literals into a readable copy (`re-cache/ilspy/Listary.inlined/`) |
| [`tools/proto/dump-descriptor.ps1`](../../tools/proto/dump-descriptor.ps1) + [`descriptor_to_proto.py`](../../tools/proto/descriptor_to_proto.py) | Run a protobuf `*Reflection` static constructor and render its `FileDescriptorProto` as `.proto` |
| [`oracle/`](../../oracle) (`lr-oracle`) | Drive the installed `listary_engine.dll` through its uniffi C ABI |
| [`scripts/oracle-diff.sh`](../../scripts/oracle-diff.sh) + [`tools/oracle/`](../../tools/oracle) | Generate a synthetic corpus, run the same queries through both engines, compare every match and score |

Obfuscation notes: ILSpy prints private-use identifier characters as
`_EXXXX`; reflection needs the real character (``). PowerShell does
not apply `Listary.exe.config` binding redirects, so assemblies are resolved
by simple name from a compiled C# `AssemblyResolve` handler (a scriptblock
handler deadlocks the host when the CLR loader calls it).

## Clean-room policy

- Raw decompiler output, decrypted strings, recovered `.proto` files and
  analyzer databases stay in the gitignored `re-cache/`.
- Committed notes describe interfaces, formats, measured behaviour and test
  vectors in our own words. Code is written from these notes.
- The reference's data files are never copied into the repository. Where
  exact parity needs one (the pinyin table), our tools read the user's
  installed copy in place, behind an explicit option.
- Licensing, activation and telemetry are documented so we know what not to
  build; they are never reimplemented, patched or bypassed. Volume handles
  and other privileged resources are obtained the documented Win32 way.
- The oracle indexes only a generated corpus in a temp directory with its
  own work directory, so the user's real profile and index are untouched.

## Notes

1. [01-engine-api.md](01-engine-api.md) — engine object, uniffi ABI, records, gRPC schema, behaviour
2. [02-string-matching.md](02-string-matching.md) — keyword/fuzzy/pinyin scoring, measured
3. [03-telemetry.md](03-telemetry.md) — analytics and crash reporting (not reimplemented)
4. [04-pro-features.md](04-pro-features.md) — what the Pro license gates
5. [05-query-and-settings.md](05-query-and-settings.md) — query grammar, settings files
6. [06-file-apps-and-search-window.md](06-file-apps-and-search-window.md) — file-app plugin interface and the five shipped adapters; the standalone search window
7. [07-actions-and-dialog-bar.md](07-actions-and-dialog-bar.md) — the launcher's action mode and the search bar under file dialogs
8. [08-lessons-learned.md](08-lessons-learned.md) — retrospective: what worked, what cost time, a checklist for the next reimplementation
