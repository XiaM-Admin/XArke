# Built-in Feature Plugins

> Optional built-in features with an on/off switch in Settings › Plugins. Distinct from the
> VLC/PDFium engine packs (`capability-packs.md`), which are downloaded runtimes.

## Registry (`crates/app/src/plugins.rs`)

- `PluginId` is the four built-in plugins: `VideoPreview`, `PdfPreview`, `CompressExcel`,
  `ConvertImage`, each with a stable string `key()` stored in settings.
- `PLUGINS` lists every plugin in Settings order with its locale keys (`plugins.*`) and icon.
- `enabled(id, &Settings)` is the single query used by previews, the context menu and the
  Settings page; code never compares key strings itself.
- `set_enabled(id, on, &mut Settings)` adds/removes only that key.

## Settings (`settings.rs`)

- `Settings::plugins_disabled: Vec<String>` holds disabled plugin keys. Empty (the default)
  means every plugin is on, so older settings files and newly added plugins start enabled.
- Unknown keys stay in the list untouched. The field is part of normal settings export/import.

## Settings › Plugins (`workspace_plugins.rs`)

- A category between Keyboard shortcuts and About (`PLUGINS = 7`, `ABOUT = 8` in
  `workspace_settings.rs`). Rows are searchable through `search::page(PLUGINS)`.
- One `card` per plugin with a `switch` (`plugin-<key>` debug selector) that calls `set_enabled`.

## Feature gates

- Video / PDF preview (`explorer_preview.rs`, `explorer_pdf_pane.rs`): `start_preview`
  short-circuits a disabled video/PDF item to `PreviewBody::Nothing` (large icon and details,
  no poster/PDF render, no engine pack download). `Explorer::preview_plugins` tracks both
  switches; `on_settings_changed` reloads the current video/PDF preview and restarts/stops the
  video player when either changes. Thumbnails and Merge PDF are not gated.
- Compress Excel / Convert image (`explorer_menu.rs`): the context menu omits the entries while
  the plugin is off; the menu commands and `start_compress_excel` / `start_convert` re-check so
  an already-open dialog or a stale menu runs nothing. `menu_hidden` (Settings › Context menu)
  still applies on top when the plugin is on.

## Tests (`tests_plugins.rs`)

Defaults and settings round trip/export-import, the Settings page switches, and each plugin's
off/on behaviour in previews and menus.