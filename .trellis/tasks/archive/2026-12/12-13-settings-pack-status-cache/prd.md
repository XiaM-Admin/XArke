# Settings page freezes hashing engine packs

## Goal

Stop the Settings page from re-verifying the VLC/PDFium runtimes on every frame: cache pack installed state, check it off the UI thread, and keep it fresh after install/import.

## Problem

`Workspace::render_settings_page` builds every category on every render. The About category's
`pack_rows` calls `packs::installed(id)` each time, and that check is expensive:

- `vlc_runtime::installed` walks the whole published runtime and SHA-256s every file
  (`verify_contents`). On this machine the tree is 254 files, 78.8 MB.
- `pdf_runtime::installed` SHA-256s `pdfium.dll` (7.5 MB).

So a single Settings render reads and hashes ~86 MB on the UI thread. Any redraw while the page
is open (a click, a category change, each search keystroke, the 250 ms download-progress notify)
repeats it, which shows up as the Settings page being extremely laggy.

## Requirements

- Drawing Settings must never walk or hash a pack runtime on the UI thread.
- The installed state is checked in the background when the Settings page opens; the rows show a
  checking state until the answer is known.
- The answer is cached for the process and shared across Settings opens, so reopening the page
  does not hash again.
- A successful Download or Import marks the pack installed immediately (the runtime was just
  verified), without another full hash.
- Runtime trust is unchanged: actually loading a pack still verifies its tree/DLL exactly as
  before; only the Settings status display is cached.
- No new user-visible strings are needed.

## Acceptance Criteria

- [x] `cargo check -p arke-app` passes.
- [x] Settings render reads only cached pack state (`installed_cached`), never `installed()`.
- [x] Opening Settings with the VLC pack installed performs the 78.8 MB verification on a
      background thread, once, not during `render`.
- [x] Switching categories, typing in Settings search, and toggling switches do not re-hash packs.
- [x] Downloading or importing a pack flips its row to "installed" without hashing the whole tree
      again.
- [x] Existing `packs`/settings tests still pass (`cargo test -p arke-app --bin arke settings`:
      81 passed); `cargo fmt` is clean for the touched code.

## Verification notes

- On this machine `%LOCALAPPDATA%\Xarke\runtimes\vlc` is 254 files / 78.8 MB and
  `%LOCALAPPDATA%\Xarke\pdfium` is 7.5 MB. PowerShell hashing just the VLC tree took 406 ms, so
  the old per-frame `installed()` made every animation/click on Settings read ~86 MB.
- `cargo test -p arke-app --bin arke packs::tests::the_installed_answer_is_cached_per_pack` passes.
- A video already played in this process makes `vlc_runtime::installed()` reuse the prepared
  runtime instead of hashing again.
- `cargo clippy -p arke-app` still reports the repository's pre-existing `pdfium.rs` safety-comment
  errors and unrelated warnings; no new warning points at the touched lines.
