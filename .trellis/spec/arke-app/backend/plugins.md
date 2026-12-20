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

## Cloud WASM extension point C: search, commands, filters, text extractors

- **Manifest (`crates/plugins/src/manifest.rs`)**: `SearchContribution` accepts structured
  `providers: Vec<SearchProviderContribution>` (`id`, `label`/`title`, `prefix: Option<String>`
  such as `"demo:"`, `global: bool` default `true`, `extensions` whitelist) and structured or
  legacy `commands: Vec<CommandContribution>` (`Detailed { id, label/title, description,
  changes_files }` or plain string id). `Contributions` adds `filters: Vec<FilterContribution>`
  (`id`, `label`/`title`, `description`, `extensions`, `target`) and
  `text_extractors: Vec<TextExtractorContribution>` (`id`, `label`/`title`, non-empty
  `extensions`). All new fields are `#[serde(default)]`; `Contributions::validate` rejects empty
  or duplicate ids, empty labels, invalid prefixes (empty/over 32 bytes/whitespace) and empty
  extractor extensions. Pure matchers live in `ext.rs`: `provider_prefix_text`,
  `filter_matches`, `matching_filters`, `text_extractor_matches`, `matching_text_extractors`.
- **WIT (`wit/v1/search.wit`)**: existing exports keep their signatures; new record
  `search-hit { title, subtitle, icon, kind, path: option<string>, action-id: option<string>,
  payload: option<string> }`, `query-hits(text, scope) -> result<list<search-hit>, string>` and
  `run-command-context(cmd-id, dir, selected, surface) -> result<string, string>`. `world guest`
  is untouched. `runtime.rs` adds `query_hits` (500 ms timeout), `run_command`,
  `run_command_context`, `match_filter` / `match_filter_batch` and `extract_text` (1 s timeout,
  4 MiB output cap) over the same epoch timeout / cancellation / circuit-breaker path.
- **Global search (`plugin_search.rs`, `explorer_scope.rs`, `explorer_view.rs`)**: input with a
  provider `prefix` routes only to matching providers; otherwise all `global = true` providers
  run alongside Everything/built-in index. Queries run on background threads (500 ms per source,
  max 50 hits per source); a generation serial plus `Arc<AtomicBool>` cancel discards stale
  results and interrupts old WASM on every keystroke. `kind = "path"` navigates/selects the local
  path (stat on a worker thread); `kind = "action"` calls `run-command-context` with surface
  `"search"` and shows a notice. Errors/timeouts/disabled plugins are skipped silently and never
  affect existing search. `Settings::plugin_search_enabled` (`#[serde(default)]`, default `true`)
  toggles plugin providers; the switch lives in Settings › Plugins (`plugin-search-enabled`).
- **Commands & shortcuts (`commands.rs`, `palette.rs`, `workspace.rs`,
  `workspace_shortcuts.rs`)**: enabled plugins' commands join the palette with stable id
  `plugin:<plugin_id>:<command_id>`, label, source plugin tag, fuzzy/pinyin search and
  `recent_commands`. Dispatch uses one parameterized GPUI action
  `workspace::RunPluginCommand { plugin_id, command_id }`; execution passes current directory,
  selected paths and surface (`file-list` / `workspace` / `search`). `changes_files: true`
  commands stay out of the integration API safe list. Settings › Keyboard shortcuts lists plugin
  rows and stores overrides in `Settings::shortcuts` under the same stable id (existing
  `BTreeMap<String, Vec<String>>` unchanged). Install / enable / disable / uninstall call
  `commands::refresh(cx)` to rebuild bindings; disabling/uninstalling removes the command from
  palette and active bindings while keeping stored overrides.
- **Directory filters (`explorer_filters.rs`)**: plugin filters render as chips
  (`plugin-filter-<stable id>`) in the search panel. Active chips evaluate in the background with
  `match-filter` batches (500 ms timeout, generation cancel); entries not matching the filter's
  extensions/target pass through, failures/timeouts keep all, and results combine orthogonally
  with name/pinyin filtering.
- **Text extractors (`crates/core/src/content.rs`, `explorer_filters.rs`)**: content search adds
  local files within 4 MiB whose extension matches a plugin `text_extractor` though built-in
  `worth_reading` rejects them; the worker calls `extract-text` (1 s timeout, 4 MiB output cap)
  and matches with `ContentMatcher::find_in_text`; failures are ignored.
- **Tests**: `crates/plugins` manifest/ext/runtime unit tests and WAT integration
  (`search_interface_roundtrips_dynamic_vals`, `search_missing_export_is_reported`); app
  `tests_plugins_ext.rs` covers prefix + Enter path/action, rapid typing cancellation, palette
  command + context, shortcut recording/persistence and disable behavior, filter chips, text
  extraction and broken-plugin degradation.

## Extension point D: side panels & declarative UI tree (`ui.rs`, `plugin_ui.rs`)

- **Manifest (`crates/plugins/src/manifest.rs`)**: `UiContribution { id, title }` adds
  `#[serde(default)] icon: Option<String>`, `dock: Dock` (`left` / `right`, default `right`) and
  `order: i32`. `Contributions::validate` enforces unique non-empty ids, non-empty titles (≤128
  chars) and icon safety: names must be in `ALLOWED_ICON_NAMES`; inline SVG is sanitized by
  `ui::sanitize_icon` (tag/attribute whitelist, ≤16 KiB, no script/event/links/style/url()/text).
- **WIT & runtime (`crates/plugins/src/ui.rs`, `runtime.rs`)**: contract `arke:plugin/ui@1.0.0`
  keeps the existing JSON-in/JSON-out `render-panel(panel-id, ctx)` and
  `handle-event(panel-id, event)` signatures; `world guest` is untouched. `LoadedPlugin` exposes
  `render_panel` / `handle_event` with `UI_CALL_TIMEOUT` (2 s), cancellation and the same epoch /
  circuit-breaker path as other dynamic calls.
- **UI protocol (`crates/plugins/src/ui.rs`)**: `parse_ui_tree` / `parse_ui_response` accept a
  node-table `UiTree { version: 1, roots, nodes }` with controlled components only (layout/info:
  `Column`, `Row`, `Section`, `Divider`, `Spacer`, `Text`, `Icon`, `Badge`, `KeyValue`,
  `Progress`, `EmptyState`, `CodeBlock`; interactive: `Button`, `TextInput`, `Toggle`, `Select`,
  `List`, `Tree`) and reject unknown components/fields. Limits: ≤2000 nodes, depth ≤16, ≤512 KiB
  JSON, ≤32 intents, no index out-of-range/cycles/unreachable nodes. `UiEvent { widget_id, kind,
  payload }` kinds: `click`, `input`, `toggle`, `select`, `list_select`, `tree_select`. Host
  intents `UiIntent`: `navigate_to { path }`, `select_files { paths }`, `notify { message }`,
  `copy_text { text }`.
- **App rendering & lifecycle (`crates/app/src/plugin_ui.rs`, `workspace*.rs`,
  `settings.rs`, `plugin_ui::svg_cache`, `assets.rs`)**: panel entries render in the full sidebar
  footer (`plugin-panel-entry:<plugin>:<panel>`) and collapsed rail
  (`plugin-panel-rail:<plugin>:<panel>`). The open panel docks on the right auxiliary area with a
  `Splitter` handle (`plugin-panel-edge`), width clamped 200–640 and persisted via
  `Settings::plugin_panel_{open,active,width}`. Activation is lazy: `render-panel` is only
  called while the panel is open and visible; closing cancels the in-flight call, drops the
  session and stops context pushes. Context `{ dir, selected, dark, theme }` is computed from the
  active tab and pushed with a 100 ms throttle; render/event calls time out after 2 s and can be
  cancelled. Widget state (`TextInput` entity/cursor, list/tree `UniformListScrollHandle`,
  debounce 200 ms) is kept per `(plugin_id, panel_id, widget_id)`. Bad trees, traps and timeouts
  stay inside the panel as an error card with a reload button (`plugin-panel-error`,
  `plugin-panel-reload:<plugin>:<panel>`); the main UI and other panels are unaffected. All
  styling uses `theme.rs` tokens and all new copy lives under `plugin_panel.*` in all 7 locales.
- **Intents**: `NavigateTo` and `SelectFiles` validate paths first (absolute, no `..`/NUL,
  remote schemes allowed without traversal); `SelectFiles` navigates the active tab to the common
  parent and selects the files; `Notify` shows the explorer notice; `CopyText` writes the
  clipboard.
- **Tests**: `crates/plugins/tests/integration.rs` (`ui_panel_round_trip_and_validation`,
  `manifest_ui_contribution_validation_and_legacy_compat`) and ui.rs unit tests cover parsing
  limits, icon sanitizing, events and intents; `crates/app/src/tests_plugin_panel.rs` covers
  entries in sidebar/rail, lazy activation, component render, all event kinds, intent handling
  (navigate/select/notify/copy), settings persistence, throttled context refresh, error cards
  (bad tree/trap/timeout) and no-plugin regression.

## Extension point E: lifecycle hooks, pure-data theme / icon packs, SDK

- **Manifest (`crates/plugins/src/manifest.rs`)**: `Permissions::hooks: bool` (deny by default);
  `Contributions::hooks: Vec<String>` events from the whitelist `HOOK_EVENTS` (`on_startup`,
  `on_dir_changed`, `on_selection_changed`, `on_files_created`, `on_files_renamed`,
  `on_files_deleted`, `on_files_copied`; duplicates rejected). Declaring any hook without
  `permissions.hooks = true` fails `Manifest::validate`. `PluginMeta::kind: PluginKind` (`logic`
  default, `theme`, `icon-pack`); data-only kinds accept no `plugin.wasm` (`Manifest::is_data_only`).
- **Runtime (`crates/plugins/src/runtime.rs`)**: `HOOKS_INTERFACE = "arke:plugin/hooks@1.0.0"`,
  `HOOK_CALL_TIMEOUT = 1s`; `LoadedPlugin::on_event` is a unit-return dynamic call
  (`invoke_export_unit` → `invoke_export_inner(..., result_count = 0)`) sharing the epoch
  timeout / cancel / circuit-breaker path.
- **Pure-data assets (`crates/plugins/src/theme.rs`)**: `load_theme_package` / `parse_theme_package`
  parse `assets/theme.json` (`light` / `dark` `ThemeSection` patches over the host baseline;
  required `surface`, `ink`, `signal`, `on_signal`; WCAG contrast minimums `ink/surface ≥ 4.5`,
  `on_signal/signal ≥ 3.0`, `signal/surface ≥ 3.0`, `ink/ground ≥ 3.0`; unknown fields rejected).
  `load_icon_pack` / `parse_icon_pack` read `assets/icons.json` (`extensions` + `names` → `assets/`
  relative SVG paths; traversal/absolute paths rejected; `ui::sanitize_svg_icon` whitelist,
  ≤16 KiB; broken/missing/malicious entries become warnings and are skipped).
- **Hook bus (`crates/app/src/plugin_hooks.rs`, held by `PluginService::hooks`)**:
  `HookBus::start` spawns the `arke-plugin-hooks` dispatcher thread over a `flume::bounded(256)`
  channel (full → drop oldest via `try_recv` + `dropped` counter). `emit_hook` is non-blocking;
  `on_dir_changed` / `on_selection_changed` are trailing-throttled over 100 ms (first event
  immediate, window events coalesce into one trailing send with the latest payload). The
  dispatcher re-checks `permissions.hooks` + subscription from the on-disk manifest, caches one
  `LoadedPlugin` per `(id, version)` (so the breaker persists across events), calls `on_event`
  with 1 s timeout and records `HookDelivery { plugin_id, event, ok }`; failures log `warn!` and
  never touch file-op or navigation results. `PluginService::init` enqueues `on_startup`.
- **Emission points**: `Explorer::render` calls `plugin_hook_tick` after `before_render`
  (compares `(dir, sorted selection names)` against the last frame; first frame is the baseline,
  transitions emit dir / selection events); `explorer_ops::emit_op_hook` in `handle_op_finished`
  maps successful `Ok(OpOutcome::Done)` verbs: `op.new_folder` / `op.new_file` →
  `on_files_created`, `op.rename` → `on_files_renamed`, `op.recycle` / `op.delete_permanently` →
  `on_files_deleted`, `op.copy` → `on_files_copied`.
- **Theme / icon pack in the app (`crates/app/src/plugin_theme.rs`, `theme.rs`, `assets.rs`,
  `explorer_view.rs`, `workspace_settings.rs`, `settings.rs`)**: `Settings::plugin_theme:
  Option<String>` (`#[serde(default)]`) is the active theme-pack plugin id; `plugin_theme::sync`
  (keyed by `(setting, plugin revision)`, called from `workspace::apply_theme` and after
  install / uninstall / enable / rollback / dev mount) loads the enabled `kind = "theme"` package
  into `theme::set_plugin_palette` (`PLUGIN_PALETTE` override consulted by `p()`; missing
  sections inherit `LIGHT` / `DARK`; change bumps `LOOK`). A missing, disabled or broken pack
  clears the setting and falls back to the default theme. Enabled `kind = "icon-pack"` plugins
  are merged into an extension / filename → sanitized SVG registry served through the
  `pluginicon/<hash>.svg` `AssetSource` route; `explorer_view::plain_visual` uses
  `plugin_theme::icon_for_entry` before `kind_icon`, unmapped/corrupt items fall back to the
  default icon. Settings › Appearance shows a `Plugin themes` card (`plugin-theme-<ix>` rows,
  `settings.plugin_themes*` locale keys in all 7 languages) only when theme packs are enabled.
- **Data-only installs (`crates/app/src/plugins.rs`, `tools/xtask/src/plugins.rs`)**:
  `load_for_call` rejects data-only plugins with a clear `InvalidComponent` ("纯数据插件…没有可执行组件");
  `register_dev_dir_blocking` accepts them without `plugin.wasm` after validating the assets.
  `xtask plugin-validate` validates theme / icon-pack assets instead of compiling wasm and
  `plugin-pack` omits `plugin.wasm` for them.
- **SDK & examples (`crates/plugin-sdk`, `plugins/examples/`)**: `arke-plugin-sdk` is a root
  workspace guest-only crate (`wit-bindgen` + `serde_json`, no `wasmtime`); it embeds a byte-equal
  copy of `crates/plugins/wit/v1` (equality test) and generates bindings for the new `world full`
  (added in `world.wit`; `world guest` and `world plugin` unchanged). Exports: `export_plugin!`,
  `PreviewBuilder`, `UiTreeBuilder` + `NodeId` + `UiIntent` + `parse_ui_event`, `FormBuilder` +
  `form_value`/`form_flag`/`form_i64`, error helpers; `crates/plugins/tests/sdk_contract.rs`
  proves SDK JSON parses through the host `parse_ui_tree` / `parse_ui_response`. `plugins/examples/`
  holds wasm examples `actions-demo`, `columns-demo`, `hooks-demo`, `preview-demo`,
  `search-demo`, `ui-demo` (members of the `plugins/` workspace, each with a built `plugin.wasm`)
  and pure-data `theme-ocean` / `icon-pack`. Developer guide: `docs/plugin-development.md`.
- **Tests**: `crates/plugins` manifest hook/kind unit tests, `theme.rs` palette/contrast/icon-pack
  sanitization tests and WAT integration (`hooks_on_event_dynamic_call_round_trip`,
  `hooks_on_event_hits_timeout_and_opens_breaker`); app unit tests in `plugin_hooks.rs`
  (drop-oldest bounded queue, trailing throttle coalescing) and
  `crates/app/src/tests_plugin_extras.rs` (startup/navigation/selection delivery + throttle,
  file-op events, slow hook non-blocking + breaker, permission/subscription gating, theme pack
  local-zip install → settings list → live switch → uninstall fallback, icon pack override /
  fallback / dev-dir mount without wasm). Settings round trip:
  `settings::tests::plugin_theme_defaults_and_round_trips`.

## Tests (`tests_plugins.rs`, `tests_official_plugins.rs`)

Defaults and settings round trip/export-import (including preserved legacy/unknown keys), the
Settings page built-in switches, migration banner visibility/button GPUI tests, preview
off/on behaviour, the guard that legacy built-in menu entries/switches are retired, and the real
official `.xarke-plugin` end-to-end tests for Compress Excel and Convert Image.