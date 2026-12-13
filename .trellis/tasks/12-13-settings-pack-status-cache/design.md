# Design: cache pack installed state off the UI thread

## Root cause

`render_settings_page` builds all categories every frame, and `pack_rows` (About) asks
`packs::installed` for each pack. `vlc_runtime::installed` (`verify_contents`) opens and SHA-256s
every file of the published tree; `pdf_runtime::installed` hashes the DLL. That is ~86 MB of reads
per frame on the UI thread, so any redraw stalls.

## Change

1. `packs.rs`
   - Add a process-wide `Mutex<[Option<bool>; 2]>` cache keyed by `PackId`.
   - `installed(id)`: return the cached answer when present; otherwise run the existing runtime
     check and store it. Still read-only, still authoritative the first time.
   - `installed_cached(id)`: cheap `Option<bool>` read for drawing; no disk access.
   - `note_installed(id)`: records `true` after `prepare()` published and verified a runtime.
2. `workspace_settings.rs`
   - `open_settings`: spawn a background task that runs `installed` for both packs and then
     `cx.notify()`. Drawing never calls `installed`.
   - `pack_rows`: use `installed_cached`; `None` shows the existing "Checking…" string
     (`update.checking`) until the background result lands. Download stays available while
     checking; a successful download/import calls `note_installed` on the background thread, so
     the next frame shows Installed without another hash.
3. `capability-packs.md`
   - Document the cache/UI-thread contract.

## Why not just lazy-build only the selected category?

That would also help frame cost, but it is a much larger refactor of `settings_sections` and its
search indexing. The per-frame 86 MB verification is the pathological cost; caching removes it for
every category, including a future fix of the page tree.

## Risks

- Stale status if the runtime tree is edited/deleted while the process runs. Only Arke's installer
  writes it, and a new process starts with an empty cache; accepted, same as other process caches.
- Two windows opening Settings at once can both run the first check; the cache makes later reads
  cheap and the check is idempotent.
