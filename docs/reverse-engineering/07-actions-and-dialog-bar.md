# Action mode and the file-dialog search bar

## Action mode (→ on a result)

The reference does not pop up the Explorer context menu for →. The
launcher switches into a search mode titled "Action" (cue banner: search
actions) that lists, for the selected path:

1. **Actions** (settings section `Actions`, a default-items list with
   stable GUIDs, built-in and custom entries):

   | Id | Type | Default hotkey |
   | --- | --- | --- |
   | `44eca225-98f6-489c-b97a-03163e83ce7e` | `OpenContainingFolderAction` | Ctrl+Enter |
   | `81927428-1534-44c4-88aa-f119f682339d` | `CopyAction` (the file itself) | Ctrl+C |
   | `284ecbe8-1ef2-49c9-bd93-f7025519402b` | `CutAction` | — |
   | `35c0504f-b1a8-4c82-8e32-aa1e68520972` | `CopyPathAction` | Ctrl+Shift+C (also in file managers) |
   | `afc47971-acaa-4731-bd26-0cd85109bee0` | custom "Edit with Code": `code "{action_path}"` | Ctrl+Alt+C (file managers) |

   `CopyFileNameAction` exists as a type without a default entry. Custom
   actions are `Path` + `Parameter` with `{action_path}`.
2. A group **"Context menu"**: the Explorer context menu of the item,
   loaded asynchronously (a `Task`) and appended when ready; separators
   are dropped, submenus open as nested modes.

Typing filters both groups (keyword prefix or the title matcher). The
search window shows the same actions in a native menu, merged above the
Explorer context menu.

listary-reimpl (`items::action_items`, `app.rs` action mode,
`shellmenu.rs`): the same groups; built-ins Open containing folder, Copy,
Cut, Copy path, Copy file / folder name, Run as administrator (programs);
user actions from `actions` in `settings.json` (`{action_path}`,
`{action_folder}`). The context menu is built and invoked on a dedicated
STA thread with a message loop, flattened as `Parent › Child` (dynamic
submenus filled through `IContextMenu3::HandleMenuMsg2(WM_INITMENUPOPUP)`),
so the UI never waits for shell extensions. On the development machine a
cold context menu takes 5–6 s (`QueryContextMenu` loading extensions, the
read itself < 0.2 s); once the extensions are loaded ~0.7 s. The handlers
are therefore loaded in the background 2 s after the launcher is first
used. Access keys are stripped (`&Open`, `打开(&O)`).

## File-dialog search bar ("fixed search bar")

For windows whose adapter has `SearchBarType.Fixed` — the common file
dialog, WPS, WinRAR, Explzh — the reference attaches a
`FixedSearchBarViewModel` window ("file_dialog" search bar):

- placement: top edge at the dialog's bottom edge, centred horizontally;
  re-placed when the dialog moves;
- shown (without activation) while the dialog or the bar is active; hidden
  150 ms after both lost the foreground;
- a search field: results open folders in the dialog (`IOpenFolder`) and
  put files into it (`IOpenFile`);
- a toolbar menu (`MenuType.Toolbar`): **Favorites** (defaults Quick
  Access, This PC, My Documents), **History** (`FileDialogHistory`: group
  "Folder" = the 10 most recent folders, group "File" = the 10 files last
  picked in dialogs of the same program, keyed by its executable name),
  **Commands**;
- paths delivered into a dialog are recorded with the program's name.

listary-reimpl (`dialogbar.rs`): the same placement and visibility rules
(above the dialog / inside its lower edge when the screen ends), never
activated by clicks (`WM_MOUSEACTIVATE` → `MA_NOACTIVATE`), follows the
dialog through an out-of-context `EVENT_OBJECT_LOCATIONCHANGE` hook on the
dialog's thread. The search field opens the launcher bound to the dialog;
★ favorites plus Desktop / Downloads / Documents / Pictures, 🕒 recent
folders and files picked in this program (`History::dialog_files`), 📂
folders open in Explorer / adapted file apps (the Ctrl+G list) instead of
Commands. Verified with `--selftest-dialog`: an `IFileOpenDialog` in a
second process (what browsers show for `<input type=file>`) returns the
file picked through the bar.

Timing: a file dialog — browsers' upload dialogs in particular — takes the
foreground while it is still being built; its shell view and file-name
box appear a moment later. A single classification at
`EVENT_SYSTEM_FOREGROUND` therefore misses it. listary-reimpl re-checks a
foreground `#32770` every 100 ms for up to 3 s (`quickswitch::recheck`),
which also makes auto Quick Switch work for those dialogs.

## File managers: floating search bar and double-click menu

For `SearchBarType.Floating` windows (Explorer, Files, OneCommander) the
reference shows `FileManagerSearchWindow`, a one-line search bar placed
with its bottom-right corner at the bottom-right of the window
(`PlacementBounds.BottomRight − size`), activated, results popping up from
it. Typing a character in the item view (`EnableInstantTypeSearch`) opens
it with that character; Tab / Space do not start it.

A double-click on empty space of the item view (`EnableMouseDoubleClick`,
default on) — and a middle click (`EnableMouseMiddleClick`) — open the
**popup menu** (`MenuType.Popup`): Favorites (inline), History ▸,
currently opened folders, Open PowerShell, Commands ▸, Options. It is a
menu, not a search box.

How the reference tells empty space from an item (`ListaryHook64`, injected
into Explorer): a `WH_GETMESSAGE` hook sees `WM_LBUTTONDOWN` /
`WM_LBUTTONDBLCLK` before Explorer handles them. A double-click is a real
`WM_LBUTTONDBLCLK`, or two presses within `GetDoubleClickTime()` (and at
least 2 ms apart) less than 10 px apart (|dx| + |dy|). The window must
have a `SHELLDLL_DefView` ancestor. At that second press it asks
`AccessibleObjectFromWindow(view, OBJID_CLIENT)` →
`IAccessible::accHitTest(screen point)`; only `VT_I4 CHILDID_SELF` (the
view itself) is empty space, and then it posts `0x80CD` to Listary, which
raises the list's double-click event → `ShowMenu(MenuType.Popup)`.

listary-reimpl: the same corner placement for the one-line bar
(`Layout::compact`, query line at the bottom, results above, no footer;
also used over the dialog bar's search field), and the double-click menu
with "Search…" added at its top. The double-click is seen by a low-level
mouse hook that only reports presses on a shell item view; whether the
first click hit empty space is asked of the view window at once (MSAA
`accHitTest` → `CHILDID_SELF`, as the reference) so a double-click on a
folder, which navigates, is never mistaken for one on empty space. One
difference: in Details view the left padding of a row (left of its
accessible rectangle, 25 px at 175 %) counts as the row, not as empty
space. Middle clicks are left to Explorer (new tab).

## Favorites

The reference keeps favorites as menu items (`Menus.Favorites`, saved as a
diff against the defaults): `FavoriteFolderMenuItem { Id, Name, Path }`.
Defaults (`DefaultName` localised): Quick Access
`::{679f85cb-0220-4080-b29b-5540cc05aab6}` (Windows 10+, inserted first),
This PC `::{20d04fe0-3aea-1069-a2d8-08002b30309d}`, My Documents
`::{450d8fba-ad25-11d0-98a8-0800361b1103}`. A `::` path is shown as a
plain entry; any other path as an expandable folder.

Wherever the Favorites list is included in a menu (popup, toolbar), a group
header titled "Favorite" comes first; when the menu has a "current folder"
provider its command icon is `StarOutline` and clicking it asks
`AddFavoriteWindow` (Name, Path; name defaults to the folder's display
name) and appends the folder. The Options page "Menu"
(`FavoritesOptionsViewModel`) edits the tree: add folder / command /
submenu, remove, drag to reorder.

listary-reimpl (`favorites.rs`): the same defaults and ids (so an imported
profile's deletions and renames of them apply) plus Desktop and Downloads
(`shell:Desktop`, `shell:Downloads`); settings written before favorites
had defaults get them once (`favorites_seeded`). Names left empty take the
shell's localised name (此电脑, 文档…); places backed by a folder take the
folder's own name and expand into subfolders. The title's button is ☆
(add, with a name dialog) or ★ when the folder is a favorite already
(rename / remove). Options → "Edit favorites…" manages the list.

Windows 11 no longer parses `::{679f85cb-…}` on its own (Quick Access is
now Home); every shell API and Explorer accept `shell:::{CLSID}`, so `::`
paths are used in that form. A common file dialog cannot show Home at all
— navigating it there brings up "catastrophic failure" — so Home is left
out of the menus shown over dialogs and `dialog_navigate` refuses it. The
current folder of a file dialog is read from its address bar (a toolbar
captioned "Address: C:\\…", localised), which also gives dialogs the menu's
PowerShell / Copy path entries.

## Mouse wheel in the result list

The reference's `SearchItemList` is a virtualising WPF `ListBox`: the
wheel scrolls the view by items (`SystemParameters.WheelScrollLines`, 3 by
default) without touching the selection; hovering selects only when the
mouse really moves. listary-reimpl scrolls one row per notch (finer for a
list of eight rows), adds up partial deltas from precision touchpads, keeps
the selection and highlights the row under the mouse.
