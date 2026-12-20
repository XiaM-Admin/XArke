# Excel Workbook Compression

> How `arke_plugin_algos::excel_compress` (re-exported as `arke_core::excel_compress`)
> compresses an `.xlsx`, and the official Compress Excel WASM plugin built on it.
> Originally learned from `.trellis/tasks/12-11-excel-compress-menu/`; migrated in
> `.trellis/tasks/12-19-plugin-migrate-builtins/`.

## Scope / Trigger

- Changing `compress_bytes`, `CompressedWorkbook`, `compress_in_place`, `ExcelOptions`,
  `ExcelCompressSummary`/`ExcelCompressError`, the stage order, or the zip/XML rewriting in
  `crates/plugin-algos/src/excel_compress.rs`.
- Changing the official guest plugin `plugins/compress-excel/` (`plugin.toml` form fields,
  `src/logic.rs` tier presets, `src/guest.rs` host calls).
- The old built-in app menu item, options dialog, `op.compress_excel` progress entry and
  `tests_compress_excel.rs` are retired; the feature now exists only as the official plugin
  `official.compress-excel`.

## Signatures

```rust
pub const MAX_XLSX_BYTES: u64 = 512 * 1024 * 1024;

pub enum ExcelTrim { None, TailOnly, AllEmpty }            // Default = None
pub struct ExcelImageOptions { pub max_width: u32, pub jpeg_quality: u8, pub png_to_jpeg: bool }
pub struct ExcelOptions<'a> {
    pub cancel: &'a AtomicBool,
    pub progress: &'a (dyn Fn(ExcelProgress) + Sync),
    pub trim: ExcelTrim,
    pub optimize_types: bool,
    pub keep_hidden: bool,
    pub image: Option<ExcelImageOptions>,                  // None: pictures kept (orphans still dropped)
}
pub struct ExcelProgress { pub done: u64, pub total: u64, pub files: u64 }
pub struct CompressedWorkbook {
    pub data: Vec<u8>, pub stats: ExcelCompressStats,
    pub before: u64, pub after: u64, pub cancelled: bool,
}
pub fn compress_bytes(bytes: &[u8], opts: &ExcelOptions<'_>)
    -> Result<CompressedWorkbook, ExcelCompressError>;

pub struct ExcelCompressSummary {
    pub stats: ExcelCompressStats,
    pub before: u64, pub after: u64,
    pub backup: Option<PathBuf>,
    pub kept_original: bool, pub cancelled: bool,
}
pub fn compress_in_place(path: &Path, opts: &ExcelOptions<'_>)
    -> Result<ExcelCompressSummary, ExcelCompressError>;
```

`arke_core::excel_compress` is a pure re-export of the platform-independent
`arke-plugin-algos` crate (no Windows/winfs dependencies; compiles to `wasm32-wasip2`).

## Contracts

- **Manifest (`plugins/compress-excel/plugin.toml`)**: id `official.compress-excel`, api 1,
  permissions `fs_read_selected`, `fs_write_selected`, `notify`, `high_memory`. Action
  `compress` matches a single `.xlsx` (`target = "files"`, `min_selection = max_selection = 1`).
  Declarative form fields: `tier` radio (`light` / `balanced` / `extreme`, default `balanced`),
  `quality` range 10–100 (default 85), `png_to_jpeg` checkbox (false), `keep_hidden` checkbox
  (true), `keep_backup` checkbox (true).
- **Tier presets**: Light = `TailOnly`, no type optimization, no picture compression; Balanced =
  `TailOnly` + type optimization + pictures 800 px / chosen quality (PNG→JPEG follows the
  checkbox, default off); Extreme = `AllEmpty` + type optimization + pictures 640 px / chosen
  quality + PNG→JPEG. Hidden sheets are kept unless `keep_hidden = false`.
- **Guest run**: reads the selected file via host `read-file`, calls `compress_bytes`, reports
  `progress`/`notify`. If the result is not smaller (or cancelled) it writes nothing and returns
  a notice containing `already optimal`; otherwise it calls
  `commit-atomic-replace(target, data, backup = keep_backup)`. The returned summary includes
  before/after sizes and percent.
- **Stage order** in the shared algorithm: drop hidden sheets (only while a visible sheet
  remains) → drop `docProps/thumbnail.*` and `xl/calcChain.xml` **with their relationship ids**
  in both `_rels/.rels` and `xl/_rels/workbook.xml.rels` and their `[Content_Types].xml`
  overrides → orphan media → picture recompression/renames (rewriting every `.rels`/`.xml`
  reference and `<Default Extension>` entries) → sharedStrings prune + per-sheet index remap →
  per-sheet trim / coordinate rewrite / `<col>` and `<mergeCells>` remap / safe text-to-number.
- **Limits**: input over `MAX_XLSX_BYTES`, or declared decompressed total over 2 GiB, is
  `TooLarge` before anything is read into memory. An OLE2 header (`D0 CF 11 E0 A1 B1 1A E1`) is
  `Encrypted`; a non-zip file is `NotZip`. The guest maps unreadable/encrypted inputs to a guest
  error mentioning `not a readable Excel workbook`.
- **Atomicity (host)**: `commit-atomic-replace` writes a hidden temp file next to the target,
  renames the original to a unique `.bak` (`name.bak`, `name.bak.1`, …) and renames the new file
  into place, rolling back if the second rename fails; every exit path removes the temp file.
  `compress_in_place` follows the same pattern with its own `.partial` work file.
- **Cancel**: `compress_in_place` checks between stages and entries and returns `cancelled: true`
  (`Ok`, not an error) leaving source and folder untouched; the guest path is cancellable through
  the host runtime (`run_action` cancel flag aborts the WASM call, no write is issued).

## Validation & Error Matrix

| Condition | Result |
| --------- | ------ |
| Extension is not `.xlsx` (any case) | `ExcelCompressError::NotXlsx`; file untouched |
| `metadata.len() > MAX_XLSX_BYTES` | `TooLarge`; file not read |
| Declared decompressed total > 2 GiB | `TooLarge`; output never produced |
| OLE2 header | `Encrypted`; file untouched |
| Not a zip / damaged part | `NotZip`; file untouched; guest returns an error mentioning `not a readable Excel workbook` |
| Cancel at any checkpoint | `Ok(Summary { cancelled: true })`; source untouched, no `.partial`, no `.bak` |
| Candidate not smaller | Guest writes nothing, returns notice containing `already optimal`; no `.bak` |
| Backup rename fails / replace fails | Host returns an error; temp removed, original restored |
| Workbook replaced successfully | `before < after`, `.bak` equals original, no `.partial`; second run on the result reports `already optimal` |

## Good/Base/Bad Cases

- Good: a workbook with pictures, hidden sheets and trailing empty rows shrinks in place; the
  original becomes a unique `.bak` and the returned text reports before → after with percent.
- Base: a workbook that does not shrink is left byte-for-byte without a backup and the result says
  it is already optimal.
- Bad: writing back when the candidate is not smaller, overwriting an existing `.bak`, or
  replacing the source before the backup exists.

## Tests Required

| Test | Assertion |
| ---- | --------- |
| `arke-plugin-algos` `excel_compress::tests::a_tail_trim_drops_what_follows_the_data_and_keeps_the_gaps` | Tail rows/cols only; `dimension`, `<col>`, merge ranges remapped |
| `…::an_empty_trim_also_drops_the_gaps_and_renumbers_every_reference` | All-empty rows/cols dropped and references renumbered |
| `…::text_that_reads_as_a_number_becomes_one_only_when_that_is_safe` | Leading zeros / >15 significant digits / `1e3` stay text |
| `…::hidden_sheets_leave_every_part_when_they_are_dropped` / `…stay_when_asked_for…` | Four-part cleanup; all-hidden workbook keeps them |
| `…::the_thumbnail_and_the_calculation_chain_leave_with_their_relationships` | Root/workbook rels, Content_Types and parts all drop the ids |
| `…::unused_shared_strings_are_dropped_and_every_index_follows` | `t="s"` remapped, text unchanged |
| `…::pictures_are_scaled_down_and_re_encoded` / `…cannot_get_smaller…` / `…opaque_picture_can_turn_into_a_jpeg` | Limits, no-op on larger, `.png`→`.jpg` with rels + Content_Types |
| `…::a_bigger_rewrite_leaves_the_file_alone` / `…a_successful_run_leaves_the_original_as_the_backup` / `…an_existing_backup_is_numbered_not_replaced` | Negative optimisation, backup content and numbering |
| `…::cancelling_leaves_the_file_and_the_folder_alone` / error-matrix tests | Cancel and refused inputs |
| `plugins/compress-excel` `logic::tests::*` | Tier → preset mapping, form parsing, summary/format_size |
| `tests_official_plugins::official_compress_excel_plugin_runs_from_real_package` | Real `.xarke-plugin`: manifest match, 5 form fields, replace + `.bak`, already optimal, non-zip error, `keep_backup=false`, cancel leaves file unchanged |

## Wrong vs Correct

**Wrong**: renaming the source to `.bak` before the new bytes exist, or reusing a fixed `.bak`
name (a second compression destroys the user's first backup).

**Correct**: only call host `commit-atomic-replace` after a smaller result exists; the host keeps
the original as a unique `.bak` and rolls it back if the replace fails.

**Wrong**: returning success and writing back when `after >= before`.

**Correct**: skip the write and return a notice saying the workbook is already optimal.

**Wrong**: treating `docProps/thumbnail.*` and `xl/calcChain.xml` as plain file deletions — the
package keeps `Relationship` entries and `[Content_Types].xml` overrides pointing at missing
parts.

**Correct**: drop the parts **and** the relationship ids that target them in every rels that can
reach them, plus the content-type overrides, and assert all four layers in a test.