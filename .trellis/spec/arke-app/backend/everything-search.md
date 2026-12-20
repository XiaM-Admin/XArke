# Everything as the Whole-PC Search Backend

How `Scope::Computer` search uses voidtools Everything over its native Win32 IPC2 protocol
(`crates/app/src/everything.rs`, `crates/app/src/everything_query.rs`,
`crates/app/src/global_search.rs`), and the contracts a change must keep.

---

## Scenario: Everything answers "This PC"

### 1. Scope / Trigger

- Trigger: any change to whole-PC search backends, the Everything IPC client, the
  `GlobalSearch` state machine, or the settings that feed them.
- Non-goals: no third-party DLLs, no `es.exe` child process, no HTTP; only the documented
  `WM_COPYDATA` IPC2 and the Windows service database. `content:` stays unsupported on this
  path (`iq::without_content` drops it before translation).

### 2. Signatures

```rust
// everything.rs — one trait, two implementations (WinEverything, fake::FakeEverything)
pub(crate) trait Backend: Send + Sync {
    fn probe(&self) -> Probe;                                              // quick, never starts anything
    fn launch(&self, variant: EverythingVariant) -> Result<(), LaunchError>;
    fn query(&self, request: &QueryRequest) -> Result<Vec<EverythingItem>, QueryError>;
}

// everything_query.rs — the pure pipeline GlobalSearch::search runs on a worker thread
pub(crate) fn search(
    backend: &dyn Backend, live: LiveIpc, query: &str, limit: usize, similar: bool,
    rules: &Rules, history: Option<&FrecencySnapshot>, signals: &RankSignals,
    fs: &dyn Fs, clock: Clock, cancel: &AtomicBool,
) -> Option<SearchFound>;   // None = cancelled OR backend failed (never blocks the fallback)

// global_search.rs — state exposed to the UI
impl GlobalSearch {
    pub(crate) fn enabled(&self) -> bool;            // builtin_on || using_everything()
    pub(crate) fn using_everything(&self) -> bool;   // settings && allowed && state active
    pub(crate) fn everything_state(&self) -> EverythingState;
    pub(crate) fn everything_revision(&self) -> u32; // bumped on every state transition
}
```

- `EverythingState`: `Unavailable | InstalledOffline | Starting | LoadingDb | Ready |
  FailedCooldown`. `using_everything()` is true for `InstalledOffline..=Ready` only — never
  `Unavailable`/`FailedCooldown`, which fall back to the built-in index or the off state.
- Settings: `search_use_everything: bool` (default `true`) prefers Everything; it bypasses the
  `global_search` switch for `Scope::Computer` (Everything has its own index). With it off, the
  old `global_search` + `IndexService` behavior is untouched.
- While `using_everything()`, the built-in whole-PC `IndexService` is dropped
  (`sync_service`/`builtin_wanted`) — Arke must not walk the drives again. `local_service()`
  is then `None`; folder sizes/Properties disk-walk fallback is accepted.
- Tests inject a backend: `GlobalSearch::init_with_backend(fs, shell, roots, cache, Arc<dyn
  Backend>, cx)` (`#[cfg(test)]`) with `fake::FakeEverything`; call
  `cx.executor().allow_parking()` because the fake answers from real threads.

### 3. Contracts

IPC2 wire (all `#pragma pack(1)`; decoded with bounds-checked little-endian reads, no unsafe):

| Piece | Value |
|---|---|
| Probe | `SendMessageTimeoutW(window, WM_USER=0x0400, wParam=401 /*IS_DB_LOADED*/, …)`; non-zero return = live client; reply value 0 = database loading |
| Query send | `WM_COPYDATA` to the client window, `dwData = 18 /*QUERY2W*/` |
| QUERY2 header | 7 × `u32` = 28 B: `reply_hwnd, reply_copydata_message, search_flags=0, offset=0, max_results, request_flags, sort`; then UTF-16 NUL search text |
| `request_flags` | `FULL_PATH_AND_NAME(0x4) | SIZE(0x10) | DATE_MODIFIED(0x40) | ATTRIBUTES(0x100)` |
| LIST2 reply | 5 × `u32`: `totitems, numitems, offset, request_flags, sort`; then `numitems` × `(flags, data_offset)`; payloads in request-flag bit order |
| Item flags | `EVERYTHING_IPC_FOLDER = 0x1`; hidden attribute `0x2` inside the attributes field |
| Dates | `FILETIME` u64 (100 ns since 1601); `0`/`u64::MAX` = unknown → `modified: None` |
| Variants | V14: window class `EVERYTHING_TASKBAR_NOTIFICATION`, service `Everything`; V15a: `EVERYTHING_TASKBAR_NOTIFICATION_(1.5a)`, service `Everything (1.5a)` — probe V14 first |
| Sorts | `NAME_ASCENDING = 1`, `DATE_MODIFIED_DESCENDING = 14` (filters-only queries use 14) |

Lifecycle contracts:

- **Reply delivery**: Everything answers with `WM_COPYDATA(reply_copydata_message)` to the
  caller's message-only reply window, on the caller's thread. The reply is only handed to the
  window procedure while that thread **pumps its queue** (`PeekMessageW` + `DispatchMessageW` +
  `MsgWaitForMultipleObjects` loop). A plain sleep/poll never sees it. Timeout
  `QUERY_TIMEOUT_MS = 5000`; probe timeout `PROBE_TIMEOUT_MS = 500`.
- **Launch**: parse the exe from the service's `lpBinaryPathName`, run
  `CreateProcessW(<exe> [-instance "1.5a"] -startup, SW_HIDE | CREATE_NO_WINDOW)` — silent,
  no GUI, no UAC. `ERROR_ELEVATION_REQUIRED (740)` is reported, never worked around.
  `LAUNCH_COOLDOWN = 60 s` per variant; on failure the next variant is tried (V14 → V15a),
  each at most once per cooldown; `QueryFailed` resets the tracker and enters
  `FailedCooldown` (manual retry allowed after cooldown).
- **Readiness**: `InstalledOffline` starts on the first search (`TryStart`); `Starting` polls
  the IPC window every 100 ms up to 5 s; `LoadingDb` polls `IS_DB_LOADED` every 200 ms up to
  30 s, then leaves the answer to the next query. Every transition bumps `everything_revision`;
  `Explorer::watch_global` re-runs the pending query when `total_count()` **or**
  `everything_revision()` differs from what the last `run_global` saw.
- **UIPI**: an unelevated Arke cannot message an elevated Everything. The failed send is an
  `IpcFailed` (PRD R2: never work around it) and ends in `FailedCooldown`.
- **Query translation** (`translate`/`search_text` in `everything_query.rs`): Arke syntax is
  translated, never the other way; quoted unknown `xxx:` tokens survive as literals; types and
  extensions collapse into one deduped `ext:` term; `^foo`/`foo$` → `startwith:`/`endwith:`.
  Exclusions go out as `!"<path>\"` pre-filters **and** are re-enforced in the Rust post-pass
  (authoritative: skipped drives, excluded folders, `is_skipped_dir`, `is_named_build_dir`
  when `search_skip_build_dirs`, hidden unless shown).
- **`dm:` dates (gotcha)**: Everything 1.4 does **not** filter with FILETIME-number bounds —
  live check 2026-12-02 on 1.4.1.1015: `dm:132539424000000000..133000000000000000` → 0 items,
  `dm:2021-01-01..2022-06-18` → 22468. Emit local ISO `dm:>=YYYY-MM-DDThh:mm:ss
  dm:<YYYY-MM-DDThh:mm:ss` computed from `parsed.modified` `[lo, hi)` + `Clock::utc_offset`
  (`everything_query::local_stamp`). `hi` stays exclusive via `dm:<`.
- **Ranking & caps**: Everything returns candidates unsorted (name or date order); the Rust
  side maps them through `IndexHit::new`, `PathMatcher` (same exact/similar and Chinese pinyin
  semantics as the index, while Everything's query string itself stays passthrough with no pinyin
  expansion), adds frecent visits, and re-ranks via `rank::merge`. Caps: `MAX_RESULTS = 2500`
  (asked of Everything) and `MAX_COMPUTER_HITS = 1000` (listed; the bar then says "top hits").
  Network shares merge through the same `NetIndex` path, deduplicated case-insensitively.
- **UI**: status text `search.everything_ready/starting/loading/standby`; `index_controls`
  empty while Everything answers; Settings › Search keeps skip-build/ranking/scope active via
  `active = global_search || using_everything`, and dims the `arke-indexd` service card with
  `needs(global_search && !using_everything, …)`.

### 4. Validation & Error Matrix

| Condition | Result |
|---|---|
| No IPC window, no service | `Unavailable` → built-in fallback or "PC search is off" (per `global_search`) |
| Service installed, client not running | `InstalledOffline` → first search launches it once (`Starting`) |
| Launch needs elevation (740) | `LaunchError::ElevationRequired` → try other variant → `FailedCooldown` |
| Launch spawn error | `LaunchError::Spawn(code)` → same fallback chain |
| IPC window exists, DB loading | `LoadingDb`; searches wait (placeholder shows loading) and auto-retry on `Ready` |
| `SendMessageTimeoutW` fails (UIPI/gone) | `QueryError::IpcFailed` (timeout code only → `Timeout`) → `FailedCooldown` |
| Reply ignores/corrupts the layout | `QueryError::Decode` (bounds-checked; never panics) |
| Query cancelled or backend failed | `search(...) == None`; cancel is checked before and after the IPC call |
| `content:foo` typed | `content:` stripped for the Everything query; result area keeps the existing note |
| Everything turns off / setting off | `Unavailable`, revision bump, Explorer drops its results and falls back |

### 5. Good/Base/Bad Cases

- Good: Everything Ready on a stock PC — `global_search` off, Everything on: "This PC"
  searches answer without the "turn on PC search" gate, no walk, no service, results filtered
  and ranked like the built-in index.
- Base: Everything absent — everything behaves exactly as before the feature
  (`Unavailable`, built-in index honors `global_search`).
- Bad: bundling `Everything64.dll`/`es.exe`, lifting UAC, polling without pumping the reply
  queue, or trusting Everything's matching as the final filter.

### 6. Tests Required

Unit (`everything.rs`): `query_packet_follows_the_sdk_layout`,
`a_reply_is_picked_up_while_the_queue_runs` (pump), all `rejects_*` decode cases,
`launch_command_starts_a_hidden_client`, `launch_tracker_allows_one_attempt_per_window`,
`send_error` mappings in `errors_explain_themselves`, `the_real_backend_answers_without_starting_anything`
(hardware-optional smoke).

Unit (`everything_query.rs`): `translate_emits_modified_times_as_local_dates` (incl. exclusive
`hi`), `translate_keeps_arke_name_semantics`, `post_filter_*` (skipped/excluded/build/hidden),
`search_*` (limit, cancel, empty query, fallback).

GPUI, fake backend (never the real IPC): `global_search::tests::everything_*` (state machine)
and `tests_everything.rs` (`everything_answers_whole_pc_search_without_the_index_setting`,
`a_search_starts_everything_once_and_its_results_follow`, the loading→ready test,
`only_the_items_arke_would_list_come_from_everything`,
`the_bar_names_everything_and_offers_no_index_controls`,
`turning_the_setting_off_stops_asking_everything`, `everything_makes_search_settings_usable_without_the_switch`).
Assertion points: results' paths, caller-visible status text, `fake.launched()`/`fake.queries()`
counts, `using_everything()`/revision transitions.

### 7. Wrong vs Correct

#### Wrong — FILETIME-number `dm:` bounds

```rust
// Everything 1.4 silently filters everything out; the query returns 0 items.
terms.push(format!("dm:>={lo_ticks} dm:<{hi_ticks}"));
```

#### Correct — local ISO bounds from the parsed range

```rust
if let Some(stamp) = local_stamp(lo, utc_offset) { terms.push(format!("dm:>={stamp}")); }
if let Some(stamp) = local_stamp(hi, utc_offset) { terms.push(format!("dm:<{stamp}")); }
```

#### Wrong — waiting for the reply by sleeping on a shared slot

```rust
loop { if let Some(data) = reply.take() { return data; } std::thread::sleep(10ms); }
// The window procedure never runs: cross-thread sends need the queue pumped.
```

#### Correct — pump this thread's queue while waiting, bounded by the deadline

```rust
let queued = unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool();
if queued { unsafe { DispatchMessageW(&message) }; }
if !queued { unsafe { MsgWaitForMultipleObjects(None, false, millis, QS_ALLINPUT) }; }
```

---

## Scenario: The computer search tab ("整机搜索")

### 1. Scope / Trigger

- Trigger: any change to the whole-PC scope entry points, the search tab's creation/reuse,
  the Explorer↔Workspace event, the search panel layout on the search page, or moving such a
  tab between windows.
- The search tab is an ordinary folder-backed tab whose Explorer carries a session-only
  `computer_page` flag. It reuses the whole search pane; do not build a second search UI.

### 2. Signatures

```rust
// explorer.rs
pub(crate) enum ExplorerEvent {
    /* … */
    ComputerSearch { text: String },
    LeaveComputerSearch { scope: Scope, text: String }, // page's folder scope: back to the asker
}
impl Explorer {
    pub(crate) const fn is_computer_page(&self) -> bool;
    pub(crate) fn tab_title(&self) -> SharedString; // t!("tab.computer_search") when flagged
    pub(crate) fn reset_filter(&mut self, cx);      // computer page: clears text+query, keeps scope
}

// explorer_scope.rs — user request vs local execution
pub(crate) fn request_scope(&mut self, scope: Scope, cx) -> bool; // true = handed to Workspace
pub(crate) fn set_scope(&mut self, scope: Scope, cx);             // Computer-only on a page

// explorer_filters.rs
pub(crate) fn init_computer_page(&mut self, text: String, cx);            // seed, then enter Computer
pub(crate) fn reuse_computer_search(&mut self, text: String, window, cx); // empty text: focus only
pub(crate) fn resume_folder_search(&mut self, text: String, scope: Scope, window, cx); // return leg
pub(crate) fn focus_search_box(&mut self, window, cx);

// workspace.rs
pub(crate) fn computer_search_pane(&self, cx: &App) -> Option<(usize, usize)>;
fn show_computer_search(tab_ix: usize, source: &Entity<Explorer>, text: String,
                        reset_source: bool, window, cx); // singleton open/reuse/CLI; records computer_origin
fn leave_computer_search(&mut self, scope: Scope, text: String, window, cx);

// workspace_tabmove.rs
pub(crate) struct MovedTab { /* panes: Vec<MovedPane> … */ }
struct MovedPane { path: PathBuf, history: History, search: Option<String> } // Some("") = empty page
pub(super) fn adopt_tab(/* … */) -> bool; // false = rejected, nothing mutated
```

### 3. Contracts

- **One search page per window.** `show_computer_search` finds it via
  `computer_search_pane`; reuse activates its tab+side, `drop_shown_page()` dismisses a
  covering page, non-empty text replaces the query, and the box always takes the cursor.
  Creation uses `insert_tab` at source+1 on the source's folder (`home()` fallback);
  `insert_tab` clamps the position after the pinned group.
- **UI request moves the text; CLI does not.** `request_scope(Computer)` from a normal pane
  emits `ComputerSearch { text: self.query.clone() }` and returns **without** switching scope
  or starting a query there; the workspace handler then resets the source pane
  (`reset_filter`). `Workspace::search_computer` (CLI `--search`) dismisses the source's
  covering page but keeps its query and scope (`reset_source = false`).
- **gpui delivery.** The vendored GPUI queues `Effect::Emit` and delivers it after the emitting
  update, so `on_explorer_event` handles `ComputerSearch` directly (no extra defer); the
  handler may update the source entity safely.
- **Scope cycle on the page.** The page starts on the whole PC and draws the scope row like a
  folder pane (`panel_rows` and `render_scope_strip` include it). Choosing "this folder" /
  "subfolders" (row click, Left/Right, Enter, Tab/Shift+Tab) emits
  `LeaveComputerSearch { scope, text }`: the workspace activates the pane that asked for the
  search (`computer_origin`, falling back to the tab before the page) and calls
  `resume_folder_search`, which restores the text and scope with the box focused. The page
  stays open and the next whole-PC request reuses it, so Tab cycles all three scopes and back.
  `set_scope` on a page still refuses non-Computer scopes: Ctrl+F / Ctrl+Shift+F /
  toggle-search-mode / Ctrl+K only focus the box, and widen buttons and the folder-result
  "Search in this folder" action stay hidden.
- **Tab keys.** Tab/Shift+Tab are the scope keys. In the box, Tab switches to the next scope and
  leaves the keyboard in the box (typing goes on); Shift+Tab there is the window's previous
  stop. Alt+Down opens the panel (filters, contents); from any panel row Tab/Shift+Tab switch
  the scope and come back to the box. Arrows navigate the panel (`PanelItem`, `step`), Enter or
  Space activates, Delete removes a filter, Esc closes the menu then the panel.
- **Tab icon and path bar.** The tab strips draw `Icon::Search` instead of a folder for a
  computer page (split halves per pane). The path bar follows the highlighted result
  (`selected_result_dir`: a file's folder, a folder's own path) and shows it as one
  full-path piece (`display_crumbs`); `path_bar_dir` drives the lead/tail chevrons and the
  path edit seed. With nothing highlighted it falls back to the backing folder.
- **Location tooltips.** Each result's Location cell carries the standard tooltip card above
  the mouse (`workspace::tooltip_above`; the cell stays stateful through its `.id`) with the
  whole path — always on, not only when elided. The cell text is `search_location`'s string
  (the hit's absolute folder for whole-PC results; `list.here` for hits directly in the
  "search in this folder" base); the cell keeps the end of long paths (`text_ellipsis_start`),
  so the tooltip is where the start shows. The cell draws no link affordances (no pointer
  cursor or hover underline), though double-click still opens the folder with the hit
  selected.
- **Esc / navigation.** Both Esc paths call `reset_filter`: on a page it clears the input and
  internal query and calls `on_query_changed` explicitly (`TextInput::set_text` only
  notifies), so the empty-query `run_global` bumps `global_serial` and a pending answer is
  dropped — the prompt (or a backend status card) shows in place. Non-Refresh `go_to` clears
  `computer_page` before the reset (the tab becomes an ordinary folder tab, title follows the
  folder); Refresh keeps the page and reruns.
- **Folder identity.** `tab_showing` skips computer pages, so one-tab-per-folder and "show in
  folder" still resolve to ordinary folder tabs; the page keeps its folder underneath without
  being that folder's tab.
- **Cross-window moves.** `moved_tab` snapshots `is_computer_page().then(|| query.clone())`;
  `apply_moved` restores each pane via `init_computer_page` after histories/split (focus left
  to the existing active-side handling). `adopt_tab` returns `false` before touching either
  window when the tab carries a search page and the destination already has one; `detach_tab`
  and `activate_window` run only when `landed`. Tear-off (`adopt_first`) always applies.
- **Session.** Tabs persist as their backing folder; the search page and query are not
  restored (duplicate tab likewise opens the folder).

### 4. Validation & Error Matrix

| Condition | Result |
|---|---|
| Scope set to Computer from a folder pane (chip, row keys, widen, Ctrl+K) | `ComputerSearch` emitted; the pane keeps its folder and gets its filter reset |
| Folder scope chosen on the computer page (row click, keys, Tab/Shift+Tab) | `LeaveComputerSearch` emitted; the workspace returns to the asking pane (text + scope restored, box focused); the page stays open |
| The pane that asked is gone when a folder scope comes back | The tab before the search page takes the search; with no tab before it, nothing happens |
| Same in a pane that is already the computer page | No event; scope stays Computer, box focused |
| Alt+Down in the search box | The panel opens with the keyboard on the selected scope |
| Reuse asked with empty text (e.g. Ctrl+K with nothing typed) | Cursor into the box; existing query and results stay |
| Reuse destination covered by Home/Settings/etc. | Page dismissed (`drop_shown_page`), tab and query stay |
| Esc on the computer page with a query in flight | Text+query cleared, serial bumped, late answer dropped, prompt/status card in place |
| Folder result opened (unpinned) | Same tab navigates; flag cleared before the filter reset; title becomes the folder |
| Refresh (F5) on the computer page | Page kept; query rerun |
| `arke.exe --search` while a page covers the source | Page steps aside; source query/scope preserved; search tab opened/reused |
| Two windows both having a search page; one is dragged over the other | Move rejected: both windows and queries untouched, source keeps the tab |
| Search tab moved to a window without one (drop or tear-off) | Restored as that window's search page; query reruns there |
| Insertion point inside the pinned group | Clamped after the pinned tabs |

### 5. Good/Base/Bad Cases

- Good: Ctrl+K in a folder tab opens/reuses the one 整机搜索 tab beside it with the typed
  text; the folder tab shows its listing again with an empty box; Esc on the page restores the
  prompt in place; dragging the page to another window carries its query; Tab in the box cycles
  this folder → subfolders → this PC and back, the last leg opening the page and the page's
  folder leg returning the text to the tab that asked.
- Base: a window never opening whole-PC search never shows the tab; direct Explorer-level
  `set_scope(Computer)` still executes inline (that is the executor used by unit tests).
- Bad: rendering whole-PC results inline from a UI entry (the old behavior), duplicating the
  search UI in a workspace page entity, clearing the box without `on_query_changed` (stale
  results can return), detaching the source on a rejected cross-window move.

### 6. Tests Required

- `tests_computer_search_tab.rs` (module `tests::computer_search`):
  `choosing_this_pc_opens_the_search_tab_beside_the_folder` (placement, title, focus, text
  moved, source reset, single query, window title), `the_search_tab_opens_after_the_pinned_tabs`,
  `the_search_tab_is_reused_and_keeps_its_query`,
  `the_scope_row_cycles_back_to_the_folder_that_asked` (row drawn + keyboard round trip),
  `tab_cycling_onto_this_pc_opens_the_search_tab` (each scope applies, return leg included),
  `escape_clears_the_search_page_and_a_pending_answer_cannot_bring_it_back`,
  `opening_a_folder_result_leaves_the_search_page`, `search_computer_opens_or_reuses_the_search_tab`
  (CLI source preserved), `one_tab_per_folder_skips_the_search_tab`,
  `the_path_bar_follows_the_selected_result` (crumb pieces per highlighted hit).
- `tests_tab_drag.rs`: `a_search_tab_dropped_in_another_window_becomes_its_search_page`,
  `a_search_tab_dropped_on_a_window_that_has_one_stays_where_it_is`,
  `tearing_a_search_tab_off_keeps_its_query`, `a_split_search_tab_moves_with_both_sides`.
- Location tooltip: `tests_views.rs::hovering_a_search_location_shows_its_whole_path` and
  `tests_everything.rs::hovering_a_whole_pc_result_location_shows_its_whole_path` (hover the
  `location:` cell, assert the `tooltip-card` above the pointer; gone once off).
- Updated expectations: `ctrl_k_searches_the_whole_computer`,
  `ctrl_f_in_the_box_returns_to_this_folder`, `search_box_scopes_reach_the_whole_computer`,
  `whole_computer_search_includes_chosen_network_locations`, `folder_keys_work_on_home`.
- Assertion points: tab titles/order (`tab_titles_for_test`), active pane, box focus, query
  text, `is_computer_page()`, `global_serial_for_test` movement, `fake.queries()` counts,
  window title `<tab.computer_search> - Arke`.

### 7. Wrong vs Correct

#### Wrong — UI scope entry switches the folder pane inline

```rust
// The results replace the folder tab's listing and the tab keeps the folder's title.
fn focus_computer_search(&mut self, _: &FocusComputerSearch, window, cx) {
    self.set_scope(Scope::Computer, cx);
    self.focus_filter_input(window, cx);
}
```

#### Correct — the user's request goes through the workspace's search tab

```rust
if self.request_scope(scope::Scope::Computer, cx) { return; } // emitted ComputerSearch
self.focus_filter_input(window, cx);                          // only on a computer page
```

#### Wrong — clearing the search page by rewriting the box only

```rust
self.query.clear();
self.filter_input.update(cx, |i, cx| i.set_text("", cx)); // notifies the view; the pending query survives
```

#### Correct — run the cleared query through the pipeline so the serial moves

```rust
self.query.clear();
self.filter_input.update(cx, |i, cx| i.set_text("", cx));
self.on_query_changed(cx); // empty query path bumps global_serial and drops the pending task
```

## Scenario: plugin search providers alongside Everything / built-in index

### 1. Scope / Trigger

Input in the computer search scope (`search_global`) may also target enabled third-party plugin
search providers (`plugin_search.rs`, `explorer_scope.rs`). Providers run independently of
Everything/Arke's index and must never break or delay existing search.

### 2. Signatures

- `PluginService::query_hits_blocking(plugin_id, provider_id, text, timeout, cancel)` invokes
  WIT `query-hits(text, scope) -> result<list<search-hit>, string>` with a 500 ms timeout.
- `plugin_search::query_plugins(&PluginService, input, &Arc<AtomicBool>) -> PluginSearchOutcome`:
  selected providers via `provider_prefix_text` (prefix match) or `global = true`, max 50 hits
  per provider, errors/timeouts skipped.
- `Explorer::run_plugin_search(cx)` bumps `plugin_search_serial`, sets the previous
  `plugin_search_cancel` flag to `true`, and spawns a background query; results are applied only
  when the serial still matches and scope is `Scope::Computer`.
- `Explorer::run_plugin_search_hit(ix, window, cx)` executes `kind = "path"` (worker-thread
  `stat` → `navigate_selecting`) or `kind = "action"` (`run-command-context` with surface
  `"search"`, 1 s timeout, notice result).
- `Settings::plugin_search_enabled` (`#[serde(default)]`, default `true`) gates plugin providers.

### 3. Contracts

- Every keystroke cancels the previous WASM call and bumps the serial; stale results never
  overwrite newer hits.
- Enter in the computer scope prefers the first plugin hit when the input matched a provider
  prefix, or when the index/Everything returned no hits; otherwise the normal result list wins.
- Plugin hits render in a separate section (`plugin-search-section`, rows
  `plugin-search-hit-<ix>`) with title, subtitle, icon and source plugin name; missing or
  failing providers render nothing.
- `Settings::plugin_search_enabled` off, plugin disabled/uninstalled, missing export, timeout
  or guest error all degrade silently: Everything, the built-in index, folder filters and
  content search keep working unchanged.

### 4. Validation & Error Matrix

| Symptom | Cause | Fix |
| --- | --- | --- |
| Stale provider hits flash for an old prefix | Result applied without serial check | Compare `plugin_search_serial` and scope before writing `plugin_search_hits` |
| Old WASM keeps burning CPU while typing | Cancel flag not shared with previous task | Store `Arc<AtomicBool>` and set it before spawning the next query |
| UI freezes on a path hit | `Fs::stat` called on the UI thread | Probe on a worker thread (`spawn_thread`) then `navigate_selecting` on the UI thread |
| Broken plugin breaks whole-PC search | Provider error propagated | Log at debug and skip that provider only |

### 5. Tests Required

- `tests_plugins_ext.rs`: prefix hit + Enter navigates to path, action hit calls
  `run-command-context` with `search` surface and shows notice, rapid typing drops stale
  results, broken provider/filter/extractor degrade without breaking existing name/content
  search. Existing `tests_everything.rs` and computer-search tests remain green.
