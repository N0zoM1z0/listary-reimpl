# Using listary-reimpl

## Build

From WSL2 (or any Linux with mingw-w64) for Windows:

```bash
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu -p lr-app -p lr-service -p lr-cli
# target/x86_64-pc-windows-gnu/release/{listary-reimpl,lr-service,lr}.exe
```

## Run

`listary-reimpl.exe` starts in the notification area. Press **Ctrl twice**
to open the launcher (`--show` opens it right away).

| Key | Action |
| --- | --- |
| type | search apps, files, folders; `g text` web search; `cmd` commands |
| ↑ ↓ PgUp PgDn | move the selection |
| Enter | open |
| Ctrl+Enter | open the containing folder with the item selected |
| Shift+Enter | run as administrator |
| → (at the end of the query) / right click | actions for the item (see below) |
| Tab | complete into the selected folder (`C:\path\` + keep typing) |
| Ctrl+Shift+C | copy the selected path |
| Ctrl+Backspace | delete the previous word |
| Esc | clear the query, then hide |

**Actions (→).** The launcher lists what can be done with the selected
file or folder: open containing folder, copy / cut the file, copy its path
or name, run as administrator, your own actions (`actions` in
`settings.json`, e.g. `code "{action_path}"`), then the Windows context
menu (read in the background, submenus as `Open with › Notepad`). Type to
filter, Enter runs, ← / Esc goes back.

Query syntax: `proj\ src\ main` (folder parts), `c:\ notes` (one drive),
`doc: report` (search filters: `folder file doc pic video audio` and your
own).

In Explorer or a file dialog, just start typing to search: a one-line
search bar opens in the window's bottom-right corner, results open above
it; folder results open in that window. **Double-click empty space** in a
folder for the Listary menu: Search…, Favorites, History, open folders,
Open PowerShell here, Copy folder path. Folders in these menus expand into
their subfolders (hover or →), so you can walk down a tree; ↑ ↓, Enter,
← / Esc and first letters work as in any menu. The dialog bar's ★ 🕒 📂
and Ctrl+G use the same menus.

**Favorites** come first in those menus: Quick Access (Home), This PC,
Desktop, Documents, Downloads to begin with, then your own. The ☆ on the
right of the menu's "Favorites" title adds the folder the menu was opened
over (you name it); ★ there means it is a favorite already — click it to
rename or remove it. Options → "Edit favorites…" (the Options window and these dialogs follow
the light / dark theme) adds folders, renames,
removes, reorders and restores the defaults. Favorites are also found by
name in the launcher. File dialogs cannot show Quick Access / Home, so it
is left out of the menus over them.

In the launcher the mouse wheel scrolls the list one row per notch
(touchpad scrolling adds up to rows); the selection stays where it is,
and the row under the mouse is the one a click opens.

**File dialogs** (a browser's upload dialog, Open / Save As of any program):
a search bar sits under the dialog. Its search field finds files anywhere:
a folder result moves the dialog there, a file result is put into the
dialog and confirmed — the browser uploads it. ★ favorites (☆ on the
title adds the dialog's folder), 🕒 recent folders and the files last picked in this program, 📂
folders open in Explorer. (Options → "Search bar under file dialogs".) In a file dialog **Ctrl+G** shows open Explorer folders,
favorites and recent folders; new file dialogs jump to the current Explorer
folder automatically (Options → "Jump new file dialogs…").

## Search window

All matches in one resizable window, with filters and a preview. Open it
from the tray ("Search window"), with its own hotkey (Options → "Search
window hotkey", e.g. `Ctrl+Alt+F`), by pressing the launcher hotkey again
while the launcher shows a query, or with the launcher's last result "Show
all N results".

Folders show their total size too, worked out in the background for the
rows in view ("> 12.3 GB" when a very large folder was only partly
counted). Dark mode covers the column titles.

| Key / action | Effect |
| --- | --- |
| type | search (same syntax as the launcher) |
| ↓ / PgDn in the query box | into the list; typing in the list continues the query |
| Enter / double click | open |
| Ctrl+Enter | show in folder |
| Shift+Enter | run as administrator |
| Ctrl+C | copy the path |
| right click / Apps key | our actions, then the Windows context menu |
| drag a row | drop the file into Explorer, an editor, a mail… |
| click a column header | sort by it; again reverses; a third time returns to relevance |
| F3 | preview pane on / off (drag its edge to resize) |
| F5 | search again |
| Ctrl+F / Ctrl+L | back to the query box |
| Esc | in the query box: clear it, then close; in the list: close |

The sidebar narrows by type (your search filters), date modified and
low-priority files; a type or date alone lists everything that matches it.
Sizes, per-file icons and thumbnails are read in the background for the
rows on screen. Window size, columns and the preview width are remembered.

## File apps without a command line

Besides Explorer, the common file dialog and command-line file managers,
listary-reimpl drives these directly (each can be switched off under
`file_apps` in `settings.json`, or in Options):

| App | What works |
| --- | --- |
| Files, OneCommander | their folders appear in Ctrl+G menus and auto switch; launcher folder results open in them |
| WPS Office file dialog | Ctrl+G, auto switch, file results fill the dialog |
| WinRAR extract dialog, Explzh dialogs | Ctrl+G and auto switch set the extraction folder |

## Fast NTFS indexing (optional, one-time, elevated)

Without help the app indexes drives by walking folders (slow, low priority).
For the MFT + USN journal path install the volume broker once from an
**elevated** prompt:

```bat
lr-service.exe install      :: registers and starts "lr-volume-broker" (LocalSystem)
lr-service.exe uninstall    :: removes it again
```

The service only answers "give me a read-only handle to volume X:" for the
process asking, nothing else. Alternatively run the app itself elevated.

## Files

`%APPDATA%\listary-reimpl\`: `settings.json`, `history.json`, `index.lrix`
(+ `index.<X>.lrvol` journal cursors per volume), `app.log`.

Options (tray → Options…) cover the common switches; everything else is in
`settings.json` (tray → Open settings file), including search filters, web
searches, commands, favorites, priorities, custom folders and file-manager
integrations:

```json
"integrations": [
  { "name": "Total Commander", "window_class": "TTOTAL_CMD", "navigate": "\"{exe}\" /O /S /L=\"{path}\"" }
]
```

Tray → "Import Listary settings" merges an existing Listary profile
(favorites, search filters, web searches, custom commands, folder
priorities, hotkeys, path history). The Listary profile is only read.

## Tools

```bash
lr index <folders...> [--ntfs X:] -o index.lrix   # build a snapshot
lr search index.lrix "query" [--fuzzy]            # one query
lr bench index.lrix tools/bench/queries.txt [--typing]
lr import-listary [--save]                        # profile import from the CLI
listary-reimpl.exe --screenshot out.png --query "text" [--dark]   # offscreen render
listary-reimpl.exe --screenshot-launcher out.png --query "text" [--dark] [--index snapshot]   # the real window, invisible
listary-reimpl.exe --screenshot-search out.png --query "text" [--sort name|path|date] [--filter pic] [--days 7] [--dark] [--index snapshot]
listary-reimpl.exe --selftest-quickswitch <folder>               # Quick Switch check
scripts/selftest-fileapps.sh                      # file-app adapters against stand-in windows
listary-reimpl.exe --selftest-dialog              # file dialog integration end to end (upload flow)
listary-reimpl.exe --selftest-browser             # the same in a real Firefox (separate profile; presses Space once in its window)
LR_TRACE=1 listary-reimpl.exe …                   # print UI step timings
scripts/oracle-diff.sh [--listary-table]          # parity against the reference engine
```
