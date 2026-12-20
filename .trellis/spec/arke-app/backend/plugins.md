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

## Tests (`tests_plugins.rs`, `tests_official_plugins.rs`)

Defaults and settings round trip/export-import (including preserved legacy/unknown keys), the
Settings page built-in switches, migration banner visibility/button GPUI tests, preview
off/on behaviour, the guard that legacy built-in menu entries/switches are retired, and the real
official `.xarke-plugin` end-to-end tests for Compress Excel and Convert Image.