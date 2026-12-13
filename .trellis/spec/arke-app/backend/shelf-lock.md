# Shelf Password Lock

> Executable contracts for the shelf's password (`crates/app/src/shelf.rs`,
> `crates/app/src/shelf_lock.rs`, `workspace_shelf.rs`). Learned from
> `.trellis/tasks/12-11-shelf-lock/`.

## 1. Scope / Trigger

- Trigger: any change to how the shelf is locked, unlocked, stored, or how its
  sealed state gates UI. Applies to `shelf.rs` (`LockConfig`, `ShelfStore`),
  `shelf_lock.rs` (dialog), and the gating sites in `workspace_shelf.rs`,
  `workspace_rail.rs`, `explorer_shelf.rs`, `workspace.rs`.

## 2. Signatures

```rust
// shelf.rs
struct LockConfig { salt: String /*b64 16B*/, hash: String /*b64 32B*/, iterations: u32 }
fn make_lock_config(password: &str) -> LockConfig;   // random salt, SHA256^N(salt‖password)
fn verify_lock(config: &LockConfig, password: &str) -> bool; // constant-time compare

// ShelfStore (global, observed by every Workspace)
fn locked(&self) -> bool;                            // session state, never saved
fn lock_config(&self) -> Option<&LockConfig>;
fn set_lock(&mut self, config: LockConfig, lock_now: bool, cx: &mut Context<Self>);
fn remove_lock(&mut self, cx: &mut Context<Self>);
fn lock(&mut self, cx: &mut Context<Self>);
fn unlock(&mut self, cx: &mut Context<Self>);
fn reset(&mut self, cx: &mut Context<Self>);         // clears items AND lock; files untouched
fn auto_lock_serial(&self) -> u64;                   // bumped by each idle auto-lock seal

// shelf_lock.rs
enum ShelfLockMode { Unlock { wrong: bool, busy: bool }, Set, Change, Remove, Reset }
enum ShelfLockEvent { Unlock(String), Set(String), Change(String), Remove, Reset, Closed }
```

## 3. Contracts

- **UI gate only**: item paths stay plaintext in `%APPDATA%\Xarke\shelf.json`
  (version 2, optional `lock`). Never describe or implement it as encryption;
  the dialog's intro text says the paths remain readable.
- **Startup sealed**: `locked` is session-only. `finish_loading` sets
  `locked = lock.is_some()`, so every start with a saved password begins
  sealed; unlocking in one window unlocks every window (store is global and
  observed).
- **`edited` vs `lock_edited`**: pre-load item changes (`edited`) drop the
  file's items; a pre-load password change (`lock_edited`) keeps the file's
  items and wins over the file's lock. `reset` sets both. Do not reuse one
  flag for the other.
- **Saves wait for the read**: `schedule_save` is a no-op until `loaded`;
  `finish_loading` saves once if `edited || lock_edited`. A pre-load save must
  never overwrite the file with the in-memory (empty) shelf.
- **Threaded verification**: password hashing/verification run on
  `spawn_thread` + flume. The result applies only if the workspace's
  `shelf_lock` slot still holds the same dialog entity id
  (`workspace.rs::on_shelf_lock`); Esc/veil cancel the dialog, so a late
  correct answer unlocks nothing.
- **Sealed gates (all required)**: `render_shelf` draws the placeholder only
  (no item rows, count, action buttons, or header drag-out); `can_drop` on the
  sidebar row and the rail refuses while locked; `add_paths_to_shelf` and
  `shelf_to_here` early-return with `shelf.locked_notice`; the shelf menu
  offers only Unlock; the rail badge is hidden; `ShelfStore::{add, remove,
  clear}` refuse while locked as a store-level backstop.
- **Broken lock entry**: a `lock` value that fails to parse seals the shelf
  with a config nothing verifies against (broken ≠ absent) — a hand-edited
  file must not silently open.
- **Reset**: Forgot password clears items + password (saved immediately) and
  leaves the target files untouched; it is the only in-app recovery.
- **Unlock gesture setting** (`Settings::shelf_unlock_gesture`,
  `workspace_shelf.rs::click_shelf_row`): while locked, `Off` (default) makes
  a row click toggle as before; `Double`/`Triple` make clicks below the count
  inert (no toggle, no hint) and open the password dialog directly once
  `event.click_count() >= N` (without expanding the placeholder). Keyboard/
  screen-reader activation, the right-click "Unlock…" entry and the
  placeholder's Unlock button are exempt (explicit actions). The dialog's
  veil ignores cancel presses with `click_count > 1` so the tail of the
  opening gesture cannot close it; a single outside click still cancels.
- **Idle auto-lock** (`Settings::shelf_idle_lock`,
  `ShelfStore::{note_input, arm_idle}`, `Workspace::{shelf_input,
  shelf_rearm_idle}`): while unlocked with a password and a delay chosen, the
  store keeps a deadline (`last_input + delay`); every key/mouse/wheel input
  in any window pushes it, and when it is reached the timer seals the shelf
  exactly like "Lock now". Manual lock, password removal, reset, or setting
  `Off` stop it; unlocking and settings changes re-arm it. Time comes from
  `cx.background_executor().now()`, so tests jump the clock with
  `advance_clock` instead of waiting minutes.
- **Unlock expands the group**: a successful verify calls
  `Workspace::open_shelf` (the same path as a row click: item recheck plus the drop-in
  cue) in the window whose dialog asked for the password, so the unlocked items
  appear without another click. A wrong password, Escape, or a late result leaves
  the group's open/closed state alone; other windows stay as the user left them
  (only that window expands).
- **Idle seal folds the group**: `idle_fired` bumps `auto_lock_serial`
  before `lock`, so the store's notify carries it. Every `Workspace` keeps the
  count it has folded for and, on a higher one,
  `fold_shelf_after_auto_lock` closes the shelf's group to its heading
  (`close_shelf`, the chevron's usual cue). The padlock row must not be left
  open on an unattended screen. Manual "Lock now", setting a password and a
  startup-sealed shelf don't bump the count: the group's open/closed state is
  theirs to set, the padlock row answers that click, and unlocking opens it.

## 4. Validation & Error Matrix

| Condition | Result |
| --- | --- |
| Password set before the file read lands | File items merge; lock and sealed state kept; one save after load |
| Wrong password | Dialog stays, inline error, input cleared, store still locked |
| Verify result after Esc | Dropped by entity-id check; shelf stays sealed |
| Set/Change with mismatched entries | Inline mismatch error, nothing emitted |
| Old `shelf.json` without `lock` | Loads unlocked with no password |
| Drops/Ctrl+Shift+A/Copy here while locked | Refused (`can_drop`), or notice `shelf.locked_notice` |
| Remove password / Reset | Saved promptly; next start follows the new state |
| Several Enter presses during a check | First result applies; after close, later results find no slot |

## 5. Tests

- `shelf.rs` unit tests: hash round-trip/wrong password, file round-trip with
  `iterations` in JSON and no plaintext password, broken-lock sealing, old
  file without lock, change/remove keeping items.
- `tests_shelf_lock.rs` (GPUI): sealed start from a stored password; sealed
  UI (no rows/count/actions, unlock + forgot links only); add/copy refused
  with the notice; wrong-then-right unlock; unlocking a folded shelf expands its
  items at once (`unlocking_expands_the_folded_shelf`); late result after Escape
  unlocks nothing; lock now; change (old rejected after reload); remove; forgot
  reset keeps disk files; password set before the file arrives keeps items;
  gesture Off/Double/Triple row clicks, the opening click's tail not closing
  the dialog, explicit entries and unlocked rows unaffected by the gesture,
  and the Settings row listing all three choices; idle auto-lock: moved
  deadline under input then self-sealing, end-to-end unlock→idle lock,
  arming/stopping by the setting, the input hooks, and the five Settings
  choices; the idle seal folding the open group (heading stays, no item or
  padlock row) and a click on the folded heading opening the padlock again,
  while "Lock now" leaves the padlock row in sight.

## 6. Wrong vs Correct

Wrong: storing the lock state or relying on a single `edited` flag for both
item and lock changes; applying a threaded verify result without checking the
dialog is still open; writing the shelf file before the background read lands.

Correct: session-only `locked`, separate `lock_edited`, entity-id-guarded
results, saves deferred until `finish_loading`.