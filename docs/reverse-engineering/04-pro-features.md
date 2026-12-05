# 04 — What the Pro License Gates

The reference application is free for personal use; a Pro license
(activated against `account.listary.com`, per-device limit) unlocks a small
set of features and commercial use. listary-reimpl is independent software:
it implements these features as ordinary features and contains no license,
activation or device-limit logic of any kind.

## Gating mechanism

- `ProService.IsPro` is the single switch; the license check itself is not
  of interest here and is not documented further.
- UI gating: `ProBadge` controls wrap option-page sections with a
  `FeatureType`. Clicking a gated control opens the upgrade page instead.
- Search gating: the query parser marks a search as a *Pro search* when it
  uses **folder parts** (`proj\ src\ main`) or a **search filter**
  (`doc: report`, custom filters). Results are still computed and shown, but
  executing one (open file / open folder) is replaced by an upsell action
  that opens the upgrade page.

## Gated features

| Feature | Where |
| --- | --- |
| Folder-part (path) search: `a\ b\ name` | Query parser → `IsProSearchResult` |
| Search filters in the query (`doc:`, `pic:`, `video:`, `audio:`, `folder:`, `file:`, custom) | Query parser → `IsProSearchResult` |
| Custom search filters (create/edit) | File Search options, `FeatureType = custom_search_filter` |
| Custom actions | `ProFeatureCustomActions` |
| Dark theme | Appearance options, `FeatureType = theme_dark` |
| Follow-Windows theme | Appearance options, `FeatureType = theme_system` |
| Custom index options (extra folders and index settings) | File Search options, `FeatureType = custom_index_option` |
| Commercial use | License terms (text only) |

The search window's status bar also carries a Pro button
(`file_search_window_status_bar`): an upgrade link, not a feature.

In listary-reimpl all of the above are available by default.
