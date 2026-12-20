# Built-in Feature Plugins

> Optional built-in features with an on/off switch in Settings › Plugins. Distinct from the
> VLC/PDFium engine packs (`capability-packs.md`), which are downloaded runtimes, and from the
> cloud WASM plugin platform (`crates/plugins/`, `tools/xtask/src/plugins.rs`,
> `crates/app/src/workspace_plugins.rs`).

## Registry (`crates/app/src/plugins.rs`)

- `PluginId` is the two remaining built-in plugins: `VideoPreview` and `PdfPreview`, each with a
  stable string `key()` stored in settings.
- `CompressExcel` and `ConvertImage` were retired as built-ins and migrated to official cloud
  WASM plugins (`official.compress-excel`, `official.convert-image` under `plugins/`). Their old
  keys (`compress_excel`, `convert_image`) are still understood by the migration banner but are
  no longer `PluginId` variants or `PLUGINS` entries.
- `PLUGINS` lists every built-in plugin in Settings order with its locale keys (`plugins.*`) and
  icon.
- `enabled(id, &Settings)` is the single query used by previews and the Settings page; code never
  compares key strings itself. `set_enabled(id, on, &mut Settings)` adds/removes only that key.

## Settings (`settings.rs`)

- `Settings::plugins_disabled: Vec<String>` holds disabled plugin keys. Empty (the default)
  means every plugin is on, so older settings files and newly added plugins start enabled.
- Unknown keys, including retired `compress_excel` / `convert_image`, stay in the list untouched.
  The field is part of normal settings export/import (`parse_settings` and `parse_export`).
- `Settings::plugin_migration_dismissed: bool` (`#[serde(default)]`, default `false`) remembers
  that the old-user migration banner was dismissed.

## Settings › Plugins (`workspace_plugins.rs`)

- A category between Keyboard shortcuts and About (`PLUGINS = 7`, `ABOUT = 8` in
  `workspace_settings.rs`). Rows are searchable through `search::page(PLUGINS)`.
- One `card` per built-in plugin with a `switch` (`plugin-<key>` debug selector) that calls
  `set_enabled`.
- **Migration banner** at the top (`plugin-migration-banner`): shown while
  `plugin_migration_dismissed == false`, the old built-in switch is not disabled in
  `plugins_disabled`, and the corresponding official plugin is not installed. Recommendations are
  computed by `migration_recommendations(settings, installed_ids)` (empty `plugins_disabled`
  recommends both; a `plugins_disabled` entry containing `compress_excel` skips Compress Excel).
  Buttons: `plugin-migration-install` queues missing official plugins from the market (one-click
  install via the existing consent/install flow; when offline/not in the market it sets
  `plugins.migration_offline`), `plugin-migration-import` opens local `.xarke-plugin` browse, and
  `plugin-migration-dismiss` writes `plugin_migration_dismissed = true`.
- Locale keys: `plugins.migration_title`, `plugins.migration_compress`,
  `plugins.migration_convert`, `plugins.migration_offline`, `plugins.migration_install`,
  `plugins.migration_import`, `plugins.migration_dismiss` in all 7 languages.

## Feature gates

- Video / PDF preview (`explorer_preview.rs`, `explorer_pdf_pane.rs`): `start_preview`
  short-circuits a disabled video/PDF item to `PreviewBody::Nothing` (large icon and details,
  no poster/PDF render, no engine pack download). `Explorer::preview_plugins` tracks both
  switches; `on_settings_changed` reloads the current video/PDF preview and restarts/stops the
  video player when either changes. Thumbnails and Merge PDF are not gated.
- Compress Excel / Convert image: the context menu entries and dialogs are gone from app code;
  they are provided only by installed/enabled official plugins through `PluginService`, with
  `menu_hidden` (Settings › Context menu) still applying to plugin actions.

## Cloud WASM extension point B: columns, badges, properties metadata

- **Manifest (`crates/plugins/src/manifest.rs`)**: `ColumnContribution` gains optional
  `default_width` (48..=1200), `align` (`left`/`right`), `sort` (`text`/`number`/`timestamp`),
  `extensions` whitelist (empty = all) and `target` (`files`/`folders`/`both`, default `files`).
  `Contributions` adds `badges: Vec<BadgeContribution>` (id, optional label, extensions, target)
  and `properties: Option<PropertiesContribution>` (optional label, extensions, target). All new
  fields are `#[serde(default)]`; `Contributions::validate` rejects empty ids/labels, column/badge
  id collisions (shared namespace), out-of-range widths and malformed extensions. Matching helpers
  live in `ext.rs` (`column_matches`, `badge_matches`, `properties_matches`, `matching_*`).
- **WIT (`wit/v1/columns.wit`)**: existing `evaluate-columns` / `get-properties` are unchanged.
  New records `badge { text, tone, tooltip }`, `cell-value { display, sort, badge }` and export
  `evaluate-cells(files, col-ids) -> result<list<list<cell-value>>, string>`. `world guest` is
  untouched, so the official plugins need no stub changes. `runtime.rs` calls these exports through
  the same epoch timeout / cancellation / circuit-breaker path (`evaluate_cells`,
  `evaluate_columns`, `get_properties`), decoding record fields by WIT kebab-case names.
- **Cache (`crates/plugins/src/cache.rs`)**: `CellKey` is `(path, mtime, size, plugin_id,
  plugin_version, col_id)`; `CellCache<V>` is a bounded LRU-approximate cache; `BatchGeneration` /
  `BatchToken` invalidate stale `(generation, version)` batches so switching folders or refreshing
  cancels old work.
- **App (`crates/app`)**: `ColKey::{Builtin(Col), Plugin { plugin_id, column_id }}` serializes
  plugin columns as `"plugin:<plugin-id>:<column-id>"`. Built-in `column_order` strings stay
  compatible; plugin widths/hidden keys live in `Settings::plugin_column_widths` and
  `Settings::plugin_columns_hidden` (`#[serde(default)]`), surviving plugin uninstall/disable.
  `PluginService` exposes `revision()` / `bump_revision()` (install, uninstall, rollback, enable
  toggle and dev mount) plus `contributions()`, `evaluate_cells_blocking()` and
  `get_properties_blocking()`.
- **Details view (`explorer_plugin_columns.rs`, `explorer_details.rs`, `explorer_menu.rs`,
  `explorer_view.rs`)**: active plugin columns are declared columns matching the current folder
  (or any when empty); Name stays first. Headers use plugin label/default width/alignment, support
  drag reorder, resize persistence, visibility toggle in the header menu and click / Shift+click
  sorting (numeric/timestamp default descending, text ascending; unevaluated rows stably last).
  `before_render` syncs declarations and requests only the visible range + ~64 prefetch entries,
  batched per plugin on background threads with a 2 s timeout; failures show `—` and log, loading
  shows `…`. Badges render from the same cached cells using manifest tone mapped to `theme.rs`
  tokens (neutral/info/success/warning/error + tooltip).
- **Properties (`properties.rs`)**: on open, background queries matching plugins'
  `get-properties` with a 1.5 s timeout and appends read-only metadata cards grouped by plugin name;
  timeout/errors never affect native properties.
- **Tests**: `crates/plugins` manifest/ext/cache unit tests plus WAT component integration
  (`evaluate_cells_returns_display_sort_and_badge`, `get_properties_returns_key_value_pairs`);
  app `tests_plugin_columns.rs` covers async fill, sort, badge, header-menu visibility, width
  persistence, disable/uninstall hiding with built-in parity, and properties metadata; existing
  column/properties tests remain unchanged.

## Tests (`tests_plugins.rs`, `tests_official_plugins.rs`)

Defaults and settings round trip/export-import (including preserved legacy/unknown keys), the
Settings page built-in switches, migration banner visibility/button GPUI tests, preview
off/on behaviour, the guard that legacy built-in menu entries/switches are retired, and the real
official `.xarke-plugin` end-to-end tests for Compress Excel and Convert Image.