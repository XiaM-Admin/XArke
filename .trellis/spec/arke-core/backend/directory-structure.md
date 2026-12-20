# Directory Structure

## Overview

`arke-core` is the platform-independent library: directory model and background listing service, sorting/filtering/search, preview decoding (text, Markdown, Office, PDF, images, archives), thumbnails and file operations. It carries no UI framework and no GPUI types.

Platform-specific code is limited to two places, both described in `src/lib.rs`: `archive` (Windows' own libarchive / `tar.exe` for RAR and compressed tars) and the private `winfs` module behind `RealFs` (listings, folder watching, the folder-size walk, drive types).

## Layout

```text
crates/core/
├── src/lib.rs                 # module list and the public re-exports
├── src/service.rs             # DirService: listings, watching, generations
├── src/service/watch_hub.rs   # shared watch thread
├── src/model.rs, entry.rs     # DirModel/Delta and Entry/EntryKind
├── src/sort.rs, filter.rs, selection.rs, typeahead.rs, collate.rs
├── src/fs.rs                  # Fs trait + RealFs + mark_ui_thread
├── src/winfs.rs               # #[cfg(windows)] private Windows implementation
├── src/index.rs, index_query.rs, index_service.rs, search.rs, content.rs, rank.rs, pinyin.rs
├── src/thumbs.rs, thumb_cache.rs, exif.rs
├── src/text.rs, text_lines.rs, highlight.rs, markdown.rs, office.rs, pdf_text.rs, pdf_merge.rs
├── src/archive.rs, src/archive/{libarchive,bsdtar,sevenz,system,zip_parallel,zstd}.rs
├── src/net.rs, network_cache.rs, remote.rs, folder_handler.rs, failure.rs
├── src/batch_rename.rs, compare.rs, tab_compare.rs, dirsize.rs, journal.rs, verify.rs, takeover.rs
├── src/history.rs, frecency.rs, timeline.rs, format.rs, filetype.rs, scrub.rs
├── locales/core.yml           # type names and error text used by core
└── src/fake.rs                # #[cfg(test, test-support)] in-memory Fs
```

## Module Organization

- **Directory state and background work**: `service.rs` owns generations, listing threads and watching; `model.rs` owns the UI-side `DirModel` and `Delta`; `entry.rs` is the row type.
- **Ordering and selection**: `sort.rs`, `filter.rs`, `selection.rs`, `typeahead.rs`, `collate.rs`.
- **Search and index**: `index.rs` (index data), `index_service.rs` (threads), `index_query.rs` (facets), `search.rs` (results), `content.rs` (content scan), `rank.rs`, `pinyin.rs` (`HybridMatcher` / `WordPinyinMatcher` wrapping `nucleo` + `ib-matcher` for Chinese pinyin matching; `arke-app` calls it through `arke-core` and does not depend on `ib-matcher` directly).
- **Preview and decoding**: one format per module (`markdown.rs`, `office.rs`, `pdf_text.rs`, `pdf_merge.rs`, `text*.rs`, `thumbs.rs`); they work on paths/bytes and stay UI-free.
- **Archives**: `archive.rs` is the entry API; `archive/libarchive.rs`, `archive/sevenz.rs`, `archive/zip_parallel.rs` are backends.
- **File operations**: `batch_rename.rs`, `compare.rs` / `tab_compare.rs`, `dirsize.rs`, `verify.rs`, `journal.rs`; user-facing failures come from `failure.rs`.
- **Remote URL model**: `remote.rs` (scheme/paths) and `net.rs` (location failures). Transports live in `arke-remote`.

## Where New Code Goes

- New directory behaviour (listing mode, rescan policy, cache rule) goes in `service.rs` / `model.rs`, not in the app.
- New Windows API use goes behind `winfs` or a new `#[cfg(windows)]` module. Public signatures stay platform-neutral.
- A new preview format gets its own module with a `//!` comment and no GPUI dependency; the app renders the result.
- A multi-file operation follows the `journal.rs` / `verify.rs` shape: plan, execute, report per item.
- Filesystem tests use `fake.rs` (`FakeFs`) or `tempfile::tempdir()`; never the user's real profile.

## Naming Conventions

- One concern per file, `snake_case`; modules are declared in `lib.rs`, with no `mod.rs`.
- Public items are re-exported from `lib.rs` only when the app uses them.
- Every module starts with `//!` explaining why it exists, not what it contains.
- Platform-specific modules stay private and `#[cfg(windows)]`; they must not leak into public signatures.

## Reference Files

- `crates/core/src/service.rs` — the generation/list-snapshot contract.
- `crates/core/src/network_cache.rs` — disk/memory cache admission and bounds.
- `crates/core/src/fake.rs` — the test filesystem and its UI-thread guard.
- `.trellis/spec/arke-core/backend/error-handling.md` — directory failure disposition.
