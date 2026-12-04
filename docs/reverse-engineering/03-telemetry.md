# 03 — Telemetry (documented, not reimplemented)

listary-reimpl sends nothing anywhere. This note records what the reference
application collects so the difference is explicit.

## Device id

`DeviceIdHelper` builds `win-v1-` + SHA-1 hex of
`cpuId + "+" + diskSerialNumber + "+" + machineGuid + "+" + windowsUsername`
(WMI `Win32_Processor.ProcessorId`, the system disk serial, the
`MachineGuid` registry value and the Windows user name). The same id is used
as the analytics user id, the Sentry user id, and the `user_id` passed to
the engine constructor.

## Product analytics (RudderStack)

- Client: `RudderStack` .NET SDK, data plane `https://a.listary.com`,
  batching (flush after 20 events or on a timer, up to 10 000 queued).
- Gated by **`General.EnableAnalytics`** (default `true`, a checkbox in
  General options). When disabled, `Track` is skipped; `Identify` is still
  called once at startup.
- `Identify` traits: `os_version`, `locale`, `app_version`, `is_pro`,
  `is_pro_checked`, `is_analytics_enabled`, `main_hotkey`,
  `file_search_hotkey`, `total_memory` (MB), `cpu_cores`,
  `screen_resolution`, `screen_dpi`; for licensed users also `pro_email` and
  `pro_user` (and a `Group` call keyed by the license email).
- `Track` events (property names in parentheses):

| Event | Properties |
| --- | --- |
| `feature_show_search_bar` | `trigger_type` (`hotkey` / `type_in_list`) |
| `search_bar_close` | — |
| `feature_execute_search_item` | `source_type`, `index`, `query_len`, `item_type` |
| `feature_show_popup_menu` | `source_type` |
| `feature_execute_menu_item` | `menu_type`, `task_type`, `item_type` |
| `feature_auto_quick_switch` | — |
| `file_search_window_open` / `_close` / `_sort` / `_filter` | `filter_category`, `filter_key` (filter) |
| `conversion_show_pro_page`, `conversion_click_pro_link` | — |
| `pro_activate_license`, `pro_upgrade_window_open`, `pro_invalid_license_window_open` | — |
| `tutorial_open`, `tutorial_close`, `tutorial_feedback` | `tutorial_is_helpful` |

Query text and file paths are not part of the events (only `query_len` and
item types).

## Crash reporting (Sentry)

- Front end: Sentry .NET SDK, self-hosted endpoint on `sentry.dreambig.work`,
  `Environment = "beta"`, `Release = "listary@<version>"`, user id = device
  id, global mode, no automatic session tracking. Initialised
  unconditionally (not tied to `EnableAnalytics`); unhandled exceptions are
  reported by an app-level handler.
- Engine: the Rust engine links `sentry 0.41` with the `tracing` and
  `panic` integrations, so panics and error-level events of the engine are
  reported too, tagged with the same user id.

## Update checks

`AutoUpdater.NET` polls `https://dl.listary.com/auto_update_v2.xml`
(`/beta/auto_update_beta_v2.xml` with beta updates enabled). Not
reimplemented; updates of listary-reimpl come from its own releases.
