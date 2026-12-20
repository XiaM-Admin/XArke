# Cloud Plugin Platform — Architecture & Contracts

The cloud plugin platform lets Arke install and run third-party WASM Component Model plugins from the
official R2 registry, custom HTTPS sources, or local sideload, plus pure-data theme / icon-pack
packages. This guide is the map of the platform contracts; per-extension details live in
[`plugins.md`](./plugins.md).

## Crates & boundaries

| Path | Role |
| --- | --- |
| `crates/plugins` (`arke-plugins`) | Host side: manifest, sandbox, wasmtime runtime, WIT bindings (`plugin` world), registry client, store, loader/watcher, UI protocol, theme/icon-pack asset validation |
| `crates/plugin-sdk` (`arke-plugin-sdk`) | Guest-side Rust SDK: embeds a byte-equal copy of `wit/v1`, `wit-bindgen` bindings for `world full`, `export_plugin!`, builders, error helpers. **Must not depend on `wasmtime` / `wasmtime-wasi`** |
| `crates/app` | `PluginService` GPUI global, settings UI (`workspace_plugins.rs`, `plugin_dialogs.rs`, `plugin_form.rs`, `plugin_ui.rs`, `plugin_theme.rs`, `plugin_hooks.rs`, `plugin_search.rs`, `explorer_plugin_columns.rs`) |
| `plugins/` | Independent Cargo workspace (not a root member) for guest crates compiled to `wasm32-wasip2`: official `compress-excel`, `convert-image`, and `examples/*`; artifacts are committed as `plugin.wasm` next to each `plugin.toml` |
| `tools/xtask` | `plugin-validate` / `plugin-pack` / `plugin-sign` / `plugin-publish` |
| `docs/plugin-development.md` | Developer guide (create → local hot-reload debug → permissions → pack/sign/publish → official / self-hosted sources) |

## WIT contract (`crates/plugins/wit/v1`, package `arke:plugin@1.0.0`)

- `world plugin` — host bindgen world (`wasmtime::component::bindgen!`), imports `host`, exports `init`.
- `world guest` — official guest world (`init` + `actions` + `preview`); **do not modify** (official
  `plugin.wasm` artifacts depend on it).
- `world full` — full extension surface (`init` + `actions` + `preview` + `columns` + `search` + `ui` +
  `hooks`), used by the SDK and examples.
- Interfaces: `types` (`file-ref`, `init-result`, `log-level`, `plugin-error`, `permission`,
  `form-field`, `progress-update`), `host` (log, notify, progress, clipboard, storage, read/write file,
  http-fetch, create-sibling, commit-atomic-replace), `actions`, `preview`, `columns`, `search`, `ui`,
  `hooks`.
- Host calls optional exports dynamically (`get_export_index` → `get_func` → `Func::call` with `Val`s);
  a missing export yields `PluginError::MissingExport`. All calls go through a per-call `Store` with
  epoch timeout, cancellation token, memory limit (`high_memory` raises 128 MiB → 512 MiB) and a
  per-plugin circuit breaker (5 consecutive failures, 30 s retry).
- Contract drift guard: `crates/plugin-sdk/src/lib.rs` test asserts every file in
  `crates/plugin-sdk/wit/v1` equals `crates/plugins/wit/v1` byte for byte. Change both together.

## Manifest, permissions, trust

- `plugin.toml` → `Manifest { plugin: PluginMeta { id, name, version, description, author,
  api_version, kind }, permissions, contributions }`. Ids are reverse-DNS lowercase
  (`^[a-z0-9][a-z0-9.-]{2,63}$` with at least one dot), `api_version` must be `"1"`.
- `PluginKind`: `logic` (default, needs `plugin.wasm`), `theme` (`assets/theme.json`), `icon-pack`
  (`assets/icons.json` + `assets/icons/*.svg`). Data-only kinds skip wasm compilation entirely.
- Permissions are deny-by-default and `deny_unknown_fields`: `fs_read_selected`, `fs_write_selected`,
  `fs_create_sibling`, `fs_read_dir`, `clipboard`, `notify`, `storage`, `net_hosts`, `high_memory`,
  `hooks`. `ScopedCap` is built per call from the manifest plus the paths the user selected.
- Trust tiers: official R2 source (`https://xarke.180402.xyz/plugins/v1`, minisign verified with
  `update_sig::keys()`), custom HTTPS sources (URL + public keys configured in Settings), local
  sideload (`.xarke-plugin` zip or dev folder, unsigned). `verify_index` / `verify_package` check
  minisign trusted comments bound to `file:registry.json schema:1` / `file:<pkg> id:<id>
  version:<ver>`, plus SHA-256 and size from the index.

## Store & registry (`crates/plugins/src/store.rs`, `registry.rs`)

- `PluginStore` root layout: `installed/<id>/<version>/` (package files, `plugin.toml` always written
  on extraction), `data/<id>` (private storage), `cache/` (registry index + downloads), atomic
  `state.json` (enabled flag, source, granted permissions, previous version for rollback, dev dir).
- `stage_package` → `install` / `rollback` / `uninstall` / `set_enabled` run under a per-id install
  lock; zip extraction enforces safe relative paths, no symlinks, ≤512 files, ≤64 MiB total, ≤16 MiB
  per file. Permission elevation requires UI consent (`plugin_dialogs.rs`).
- `RegistryClient` fetches the index (cache fallback offline), downloads `.xarke-plugin` with resume,
  fetches `.minisig` signatures and verifies packages before staging.

## Extension points (all in `crates/plugins/src/manifest.rs` `Contributions`)

| Extension | Manifest | WIT call(s) | App module |
| --- | --- | --- | --- |
| Actions + form | `actions.<id>` + `form` | `actions#run-action` | `explorer_menu.rs`, `plugin_form.rs`, `op_center` |
| Preview | `preview` | `preview#render-preview` | `explorer_preview.rs` provider pipeline |
| Columns / badges / properties | `columns`, `badges`, `properties` | `columns#evaluate-columns`, `evaluate-cells`, `get-properties` | `explorer_plugin_columns.rs`, `explorer_details.rs` |
| Search / commands / filters / extractors | `search`, `filters`, `text_extractors` | `search#query-hits`, `run-command-context`, `match-filter`, `extract-text` | `plugin_search.rs`, `commands.rs`, `explorer_filters.rs` |
| Sidebar panel | `ui` | `ui#render-panel`, `handle-event` (JSON protocol) | `plugin_ui.rs` |
| Lifecycle hooks | `hooks` (+ `permissions.hooks`) | `hooks#on-event` | `plugin_hooks.rs` (+ `explorer.rs` / `explorer_ops.rs` emit points) |
| Theme / icon pack | `kind = "theme"` / `"icon-pack"` | none (pure data) | `plugin_theme.rs`, `theme.rs`, `assets.rs` |

Validation is shared between the host, the store (on install) and xtask: `Manifest::validate` +
`Contributions::validate` + `theme::{load_theme_package, load_icon_pack}`.

## App service glue (`crates/app/src/plugins.rs`)

- `PluginService` is a GPUI `Global` holding `PluginStore`, `RegistryClient`, `LocalPluginLoader`,
  download progress, a market snapshot, a `PluginActionRef` snapshot for `MenuCommand::PluginAction`
  and the `HookBus`. `revision()` is bumped on install / uninstall / rollback / enable / dev mount;
  UI pickers observe it.
- Blocking plugin work always runs on background workers (`background_spawn` / `spawn_thread`) and
  tests call the `*_blocking` methods directly; UI threads never block on WASM.
- Locale & UI guards: all new copy lives in `crates/app/locales/app.yml` across all 7 languages; app
  non-test source has no raw CJK literals; colours only via `theme.rs` tokens; `ui_text_comes_from_locales`
  and `ui_code_uses_theme_tokens` guard these.

## xtask & release flow

- `cargo xtask plugin-validate <dir>`: parse manifest; logic plugins must have `plugin.wasm` that
  compiles with the host engine; data-only plugins validate their assets instead.
- `cargo xtask plugin-pack <dir> [--out <dir>]`: zip `plugin.toml`, `plugin.wasm` (logic only),
  optional `icon.svg` / `locales/**` / `assets/**`, write `.sha256`.
- `cargo xtask plugin-sign <pkg>`: signs with `MINISIGN_SECRET_KEY` (`file:<name> id:<id>
  version:<ver>` trusted comment).
- `cargo xtask plugin-publish [--dry-run] [--bucket <name>]`: scans `dist/plugins/packages/**`,
  writes `dist/plugins/v1/registry.json` (schema 1) + `.minisig`, prints/uploads uploads with
  `cf r2 objects put`. R2 layout: `plugins/v1/registry.json(+.minisig)` and
  `plugins/v1/packages/<id>/<version>/<pkg>(+.minisig,+.sha256)`.

## Examples & docs

- `plugins/examples/`: `actions-demo`, `columns-demo`, `hooks-demo`, `preview-demo`, `search-demo`,
  `ui-demo` (WASM, members of the `plugins/` workspace) and `theme-ocean`, `icon-pack` (pure data).
  Each wasm example must keep `plugin.wasm` in sync with its source and validate with xtask.
- `docs/plugin-development.md` is the external-facing guide (Chinese main + English quick start).

## Tests

- `crates/plugins`: manifest / ext / runtime / theme / ui unit tests and WAT integration tests under
  `crates/plugins/tests/` (dynamic calls, timeouts, breaker, hooks, UI protocol) plus
  `sdk_contract.rs` (SDK builders parse through host validators).
- `crates/plugin-sdk`: builder unit tests + WIT copy equality test.
- `crates/app`: `tests_plugins.rs`, `tests_official_plugins.rs` (real official wasm), `tests_plugins_ext.rs`,
  `tests_plugin_columns.rs`, `tests_plugin_panel.rs`, `tests_plugin_extras.rs` (hooks, theme/icon packs),
  plus `plugin_hooks::tests` (bounded queue / throttle). Run app tests with `cargo nextest`
  (`cargo test` mixes global GPUI state / type names).
- Known environment failures in full app nextest runs: `tests::chinese_file_names_sort_without_panic`,
  `win_net::tests::resolves_names_with_the_wide_api`, ~19 `win_fileops::tests::*` timeouts on a loaded
  machine; anything else is a regression.
