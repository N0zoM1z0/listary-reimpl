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
