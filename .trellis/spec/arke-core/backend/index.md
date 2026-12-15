# Backend Development Guidelines

> Conventions `arke-core` actually follows, written from the current code.

## Overview

`arke-core` is the platform-independent library: directory model and service, sorting/filtering/search, preview decoding, thumbnails and file operations. Database guidance does not apply: there is no ORM, schema or migration layer in this crate.

## Guidelines Index

| Guide | Description | Status |
|-------|-------------|--------|
| [Directory Structure](./directory-structure.md) | Module layout, where new code goes, naming | Filled |
| [Error Handling](./error-handling.md) | Directory failure disposition, cache admission and incomplete-enumeration contracts | Filled (directory/cache scope) |
| [Quality Guidelines](./quality-guidelines.md) | Workspace lints, UI-thread guard, test isolation | Filled |
| [Logging Guidelines](./logging-guidelines.md) | `log` facade, levels, privacy | Filled |
| [Images to PDF Merge](./pdf-merge.md) | Streaming PDF writer, JPEG passthrough, page geometry, atomicity | Filled |
| [Excel Workbook Compression](./excel-compress.md) | In-place xlsx rewrite, unique `.bak`, negative optimisation, app wiring | Filled |
| [Image Format Conversion](./image-convert.md) | PNG/JPEG/WebP/BMP/TIFF/ICO export, full-size EXIF-upright decode, icon square padding, partial+rename atomicity, app wiring | Filled |
| [CAD Drawing Compilation](./cad-preview.md) | acadrust scene contract (paths/text/blocks), layer/colour/block rules, budgets, DXF+DWG tests | Filled |
| [Outlook MSG Preview](./mail-preview.md) | Compound-file reader (FAT/miniFAT/DIFAT), MAPI property streams, body priority and decoding, named attachments only, limits | Filled |

## Maintenance

- Update a guide when the code changes the convention it states; do not describe aspirational patterns.
- Keep the guide list equal to the files in this directory; delete a guide that no longer applies instead of leaving it as a template.
- Keep the **Status** column honest: `Filled` only for text backed by real paths or tests.

**Language**: All documentation is written in **English**.
