# Backend Development Guidelines

> Conventions `arke-app` actually follows, written from the current code.

## Overview

`arke-app` is the GPUI binary and the Windows integration layer. Database guidance does not apply: the app persists settings JSON and small state files, not a database.

## Guidelines Index

| Guide | Description | Status |
|-------|-------------|--------|
| [Startup & Relaunch Ordering](./startup-relaunch.md) | Relaunch ordering in `app_main`, internal flag placement/detection, warm-launch and listener rules, PPID reparent gate | Filled |
| [Folder Open Routing](./folder-open-routing.md) | Outside folder opens: dedupe-focus funnel, flash rule, bypasses, takeover marks | Filled |
| [Media Hosts & Player Contracts](./media-hosts.md) | Out-of-process media hosts (thumb/video), Shell traits, frame ring, timeouts | Filled |
| [Capability Packs](./capability-packs.md) | VLC/PDFium runtime packs: catalog, R2 distribution, archive trust, cache, download UI | Filled |
| [Built-in Feature Plugins](./plugins.md) | Built-in plugin registry, `plugins_disabled` setting, Settings › Plugins page, preview/menu feature gates | Filled |
| [Cloud Plugin Platform](./plugin-platform.md) | WASM Component Model plugin host/registry/sdk contracts, trust tiers, extension points map, xtask, examples | Filled |
| [Update Downloads](./update-download.md) | Update source order (official R2 mirror → route → GitHub), trust, slow fallback, `cargo xtask mirror` | Filled |
| [Image Clipboard Formats](./image-clipboard.md) | GPUI PNG/GIF formats vs Office's required CF_DIB, DIB shape, copying Quick Look pictures | Filled |
| [Settings JSON & Migrations](./settings-json.md) | Evolving settings.json: `serde(other)` enums, legacy-key migrations in both parse paths | Filled |
| [Shelf Password Lock](./shelf-lock.md) | Shelf lock contracts: UI-gate scope, startup-sealed session, edited vs lock_edited, deferred saves, threaded-verify late-result guard, sealed gates | Filled |
| [Everything as the Whole-PC Search Backend](./everything-search.md) | Everything IPC2 client, GlobalSearch state machine/fallback, computer search tab contract | Filled |
| [Workspace Modals Tied to a Tab](./modal-dialogs.md) | Tab-scoped dialog lifetime, submitting close gate, paste hook | Filled |
| [File-Op Results & Batch Undo](./file-ops-results.md) | RenameMany phases, failure surfacing, row accounting, split order, undo and search refresh | Filled |
| [Key Bindings & Windows Shifted Keys](./key-bindings.md) | `KeyBinding::new` vs `load`: Ctrl+Shift+digit/punctuation shortcuts only match through the platform mapper | Filled |
| [Directory Structure](./directory-structure.md) | Flat module layout, `explorer_*`/`workspace_*`/`win_*` prefixes, where new code goes | Filled |
| [Error Handling](./error-handling.md) | User-facing vs log-only errors, localized text, API/COM reply rules | Filled |
| [Quality Guidelines](./quality-guidelines.md) | Deferred type-to-select, cache freshness, cancellation and isolated validation | Filled (directory browsing scope) |
| [Logging Guidelines](./logging-guidelines.md) | `crashlog` file destination, 512 KB rotation, levels, privacy, report scrubbing | Filled |
| [PDF Quick Look Zoom](./pdf-quicklook-zoom.md) | Deep zoom levels and PDFium rendering bounds | Filled |
| [Quick Look Text](./quick-look-text.md) | Selecting, copying, finding, editing and saving a previewed text file; limits and close guards | Filled |
| [CAD Quick Look](./cad-quicklook.md) | DWG/DXF scene → SVG → 2048 bitmap; paper/ink, conjugated block transforms, preview integration points | Filled |
| [Workbook Preview](./excel-preview.md) | Excel sheet grid colours in light/dark themes: adaptive cell ink and borders, gridlines, tests | Filled |
| [Mail Preview (`.msg`)](./mail-preview.md) | `FileKind::Mail` registrations, `load_mail` wiring, one card for pane and Quick Look, attachment rows, i18n keys | Filled |

## Maintenance

- Update a guide when the code changes the convention it states; do not describe aspirational patterns.
- Keep the guide list equal to the files in this directory; delete a guide that no longer applies instead of leaving it as a template.
- Keep the **Status** column honest: `Filled` only for text backed by real paths or tests.

**Language**: All documentation is written in **English**.
