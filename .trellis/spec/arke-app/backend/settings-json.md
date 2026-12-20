# Settings JSON & Migrations

> Executable conventions for evolving `settings.json` (`crates/app/src/settings.rs`):
> adding a field, retyping one, or retiring an old key. Learned from the
> empty-double-click-action task (`.trellis/tasks/12-01-empty-double-click-action/`) and the
> custom-terminal-program task (`.trellis/tasks/12-02-custom-terminal-program/`).

## Scenario: Adding or migrating a setting

### 1. Scope / Trigger

- Trigger: any change to the `Settings` struct's serialized shape, a new settings enum, or a
  legacy-key migration. Keep this spec in sync.
- Applies to `crates/app/src/settings.rs` (`Settings`, `parse_settings_with`, `parse_export`,
  `migrate_*`) and the Settings UI/locales that render the field.

### 2. Signatures

```rust
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum EmptyDoubleClickAction {
    GoUp,
    // ...
    /// Last: `serde(other)` is only allowed on the last unit variant; unknown values fall here.
    #[default]
    #[serde(other)]
    None,
}

fn parse_settings_with(/* ... */) -> Option<Settings>   // settings.json load; runs migrations
pub(crate) fn parse_export(bytes: &[u8]) -> Result<Settings, BackupError> // backup import; runs migrations too

impl Settings {
    fn migrate_<name>(&mut self, bytes: &[u8]); // one migration per retired key
}
```

### 3. Contracts

- **Container default**: `Settings` derives `Deserialize` with `#[serde(default)]`; adding a field
  never breaks old files. Retired keys are simply absent from the struct and disappear on the next
  save — no explicit key removal needed.
- **Forward compatibility**: an enum value written by a NEWER version must not fail the whole file.
  Get that with `#[serde(other)]` on exactly one `unit` variant, and that variant must be LAST in
  the declaration (serde derive rejects it anywhere else). `#[default]` usually sits on it too.
- **Enum order ≠ UI order**: `None` last is a serde requirement; the Settings dropdown order comes
  from the `choice(...)` options array in `workspace_settings.rs`.
- **Migration pattern** (see `migrate_single_window`, `migrate_empty_double_click`):
  1. Cheap byte pre-check `bytes.windows(OLD.len()).any(|w| w == OLD.as_bytes())` — current files
     never pay for a raw JSON parse.
  2. Parse raw `serde_json::Value::Object`, apply only when the old key is present AND the new key
     is absent (a file written after the rename wins over the legacy key).
  3. Express old value → new value semantics explicitly (e.g. `double_click_up: true` → `GoUp`,
     `false`/absent → `None`).
- **Both entry points**: every migration runs in `parse_settings_with` AND `parse_export`. Backups
  are old `settings.json` files; migrating only one path silently drops the user's setting on
  import. `parse_export` strips the BOM before passing bytes to serde and to migrations.
- **Unknown enum value** loads as the `None`/default variant; broken JSON still fails the file
  (`parse_export` → `BackupError::Broken`).
- **Plugin column layout fields**: `plugin_column_widths: BTreeMap<String, u16>` and
  `plugin_columns_hidden: Vec<String>` use `"plugin:<plugin-id>:<column-id>"` keys and
  `#[serde(default)]`; old files load empty, unknown/uninstalled keys are preserved, and built-in
  `column_order` entries keep their original strings (plugin keys in `column_order` are skipped by
  legacy parsing).

- **Plugin search toggle & plugin command shortcuts**: `plugin_search_enabled: bool`
  (`#[serde(default)]`, default `true`) controls whether plugin search providers join whole-PC
  search. `shortcuts: BTreeMap<String, Vec<String>>` also stores plugin command overrides under
  `"plugin:<plugin-id>:<command-id>"`; disabling/uninstalling a plugin never deletes these
  entries, and older settings files without either field load with defaults unchanged.

- **Plugin panel state (extension point D)**: `plugin_panel_open: bool` (default `false`),
  `plugin_panel_active: Option<String>` (key `"<plugin-id>:<panel-id>"`, default `None`) and
  `plugin_panel_width: f32` (default `0.0` = use built-in default width) all carry
  `#[serde(default)]`. Old files load closed/None/0; unknown keys survive a parse/export round
  trip; `plugin_panel_state_defaults_and_round_trips` covers both `parse_settings` and
  `parse_export`.

- **External command settings are use-time validated**: `external_copy`, `external_preview` and
  `terminal_program` are plain `String`s; parse them with `external::Command::parse` only when the
  action runs, never at load. An unusable value must load and export unchanged (fixing it is the
  user's job), and the failure policy is per setting: copy falls back to Arke's own copy, preview
  falls back to Quick Look, terminal deliberately falls back to NOTHING and shows
  `error.terminal_failed` (the user replaced the default on purpose).

### 4. Validation & Error Matrix

| Input | Result |
|---|---|
| `"empty_double_click": "made_up_later"` | loads, value = `None` (serde other) |
| `"empty_double_click": "paste"` + `"double_click_up": true` | `Paste` (new key wins) |
| `"double_click_up": true` only | `GoUp` (migration, both parse paths) |
| `"double_click_up": false` or absent | `None` |
| `"terminal_program": "term.exe {bogus}"` | loads and exports unchanged; the error appears only when Open in Terminal runs |
| malformed JSON | `parse_settings` → defaults; `parse_export` → `BackupError::Broken` |

### 5. Good / Base / Bad Cases

- Good: new enum with `#[default] #[serde(other)] None` last + migration in both parse paths +
  tests for every row of the matrix above.
- Base: a brand-new field with a `bool`/`String` serializer default — no migration needed.
- Bad: `#[serde(other)]` on a non-last or non-unit variant (compile error); migration called only
  from `parse_settings_with`; relying on serde to drop an old key that is still a struct field.

### 6. Tests Required

In `settings::tests`: default value; full round-trip of every enum variant (serialize → file →
deserialize); unknown string → default variant; legacy key → new value through BOTH
`parse_settings` and `parse_export`; new key wins over legacy; re-serialized JSON contains the old
key nowhere. UI-facing additions also need the locale test (`ui_text_comes_from_locales`) and a
Settings-control test only when the control's wiring is non-obvious. External command settings
additionally need a use-time test: an unusable template loads/round-trips unchanged and fails only
when its action runs (`external.rs` unit tests + the GPUI tests in `tests_external.rs`).

### 7. Wrong vs Correct

#### Wrong

```rust
#[serde(rename_all = "snake_case")]
pub(crate) enum EmptyDoubleClickAction {
    #[serde(other)]
    None, // not last: serde derive errors out
    GoUp,
}
```

#### Correct

```rust
#[serde(rename_all = "snake_case")]
pub(crate) enum EmptyDoubleClickAction {
    GoUp,
    #[default]
    #[serde(other)]
    None, // last unit variant
}
```
