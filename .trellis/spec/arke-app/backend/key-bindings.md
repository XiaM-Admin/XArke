# Key Bindings and Windows Shifted Keys

## 1. Scope / Trigger

Registering a shortcut whose key changes character under Shift: digits (`1` → `!`), `=` → `+`,
`-` → `_` and the other `VK_OEM_*` keys. Shift+letter keys (`ctrl-shift-f`) are unaffected, and
named keys (`f11`, `escape`) never change.

## 2. Signatures

- `KeyBinding::new(keys, action, context)` parses with `DummyKeyboardMapper`
  (`third_party/gpui-pre/src/keymap/binding.rs`): the binding keeps `shift` and the base key, e.g.
  `ctrl-shift-=` stays `Ctrl+Shift` + `=`.
- `KeyBinding::load(keys, Box<dyn Action>, context, false, None, cx)` runs the app's
  `PlatformKeyboardMapper` (`third_party/gpui-pre-windows/src/keyboard.rs`). On Windows
  `Ctrl+Shift` + `=` becomes `Ctrl` + `+` inside, while the displayed chord stays
  `Ctrl+Shift` + `=`; the platform reports Shift+= as `+` anyway (`get_keystroke_key` drops the
  shift for `need_to_convert_to_shifted_key` keys).
- `Keystroke::parse` and `App::simulate_keystrokes` in tests do not map anything: the test
  platform returns `DummyKeyboardMapper`.

## 3. Contracts

- Keys whose shifted character differs from the base character must be bound with
  `KeyBinding::load(..., cx)` and the same context predicate the `.on_action` handler uses
  (`FileList`, `Explorer`). Today: the view modes `ctrl-shift-6/1/2/3/4` (`Explorer`) and Quick
  Look's `ctrl-shift-=` / `ctrl-shift--` (`Explorer`), all in `crates/app/src/explorer.rs`.
- `KeyBinding::load` takes `false` for `use_key_equivalents` (that is a macOS feature).
- Do not replace a `load` binding with a raw binding for the character Windows types (`ctrl-+`,
  `ctrl-_`): one `load` binding follows the user's active layout, two spellings drift apart. It is
  fine to *keep* the `load` binding and add raw `KeyBinding::new` fallbacks for event shapes the
  mapper never produces (`ctrl-shift-+` / `ctrl-shift--` from the numeric keypad, which keeps
  Shift down) or leaves unmapped (tests, unusual layouts). Quick Look's rotate keys do this on
  Windows only.

## 4. Validation & Error Matrix

| Symptom | Cause | Fix |
| --- | --- | --- |
| Simulated `ctrl-shift-X` test passes, the real key does nothing | `KeyBinding::new` skipped the platform mapper | `KeyBinding::load` |
| Shortcut works only on a US layout | Raw character binding instead of `load` | `KeyBinding::load` |

## 5. Good / Base / Bad Cases

- Good: `("ctrl-shift-=", "Explorer", Box::new(LookRotateRight))` in the `KeyBinding::load`
  batch (with a raw Windows fallback for the keypad / unmapped events).
- Base: `ctrl-shift-f`, `alt-up`, `f11` — `KeyBinding::new` is correct for letters and named
  keys.
- Bad: `KeyBinding::new("ctrl-shift-=", LookRotateRight, Some("Explorer"))` — green in tests,
  dead on Windows, because the app receives `Ctrl` + `+` and never `Ctrl+Shift` + `=`.

## 6. Tests Required

- App tests can only prove the action; they cannot reproduce the Windows event shape. After
  touching a shifted-punctuation binding, probe the layout with Win32 `MapVirtualKeyW` +
  `ToUnicode` (`0xBB` is `=` / `+`, `0xBD` is `-` / `_`) or try the shortcut in the running app.
- Keep `tests_quick_look` (`ctrl-shift-=`, `ctrl-shift--`) and `tests_folder_views`
  (`ctrl-shift-2`, `ctrl-shift-6`) green: `load` with the dummy mapper still matches those
  simulated keystrokes.

## 7. Wrong vs Correct

Wrong:

```rust
KeyBinding::new("ctrl-shift-=", LookRotateRight, list),
KeyBinding::new("ctrl-shift--", LookRotateLeft, list),
```

Correct:

```rust
let context = gpui::KeyBindingContextPredicate::parse("Explorer")
    .ok()
    .map(std::rc::Rc::new);
KeyBinding::load("ctrl-shift-=", Box::new(LookRotateRight), context, false, None, cx)
```

## 8. Plugin command shortcuts

- Enabled plugins contribute commands with stable id `plugin:<plugin_id>:<command_id>`. They are
  dispatched through the single parameterized action `workspace::RunPluginCommand { plugin_id,
  command_id }` (no static action per command).
- Overrides live in `Settings::shortcuts` under that stable id and are bound in the `"Workspace"`
  context by `commands::rebuild`; plugin install / enable / disable / uninstall calls
  `commands::refresh(cx)` (also via the Settings › Plugins listeners and install/uninstall
  dialogs) so bindings follow the current enabled plugin set.
- Disabling or uninstalling removes the command from palette and active bindings but keeps the
  stored override in `Settings::shortcuts`. `tests_plugins_ext.rs` covers recording, persistence
  and disable; existing shortcut tests must stay green.
