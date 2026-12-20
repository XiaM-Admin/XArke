# Image Format Conversion

> How `arke_plugin_algos::image_convert` (re-exported as `arke_core::image_convert`) writes a
> copy of an image in another format, and the official Convert Image WASM plugin built on it.
> Originally learned from `.trellis/tasks/12-12-image-format-convert/` and
> `.trellis/tasks/12-12-image-to-ico/`; migrated in
> `.trellis/tasks/12-19-plugin-migrate-builtins/`.

## Scope / Trigger

- Changing `convert`, `convert_bytes`, `ConvertFormat`, `ConvertOptions`, `ConvertSummary` /
  `ConvertError`, or the encoders in `crates/plugin-algos/src/image_convert.rs`.
- Changing the official guest plugin `plugins/convert-image/` (`plugin.toml` actions/group,
  `src/logic.rs` naming and summary helpers, `src/guest.rs` host calls).
- The old built-in app submenu, `start_convert`, `AppEvent::ConvertImagesDone`,
  `op.convert_image` entry and `tests_convert_image.rs` are retired; the feature now exists only
  as the official plugin `official.convert-image`.

## Signatures

```rust
pub const CONVERTIBLE_EXTENSIONS: &[&str]; // png jpg jpeg jfif gif bmp webp tif tiff
pub fn can_convert_name(name: &str) -> bool;

pub enum ConvertFormat { Png, Jpeg, WebP, Bmp, Tiff, Ico } // ALL, extension(), matches_extension()
pub fn convert_bytes(bytes: &[u8], format: ConvertFormat) -> Result<Vec<u8>, ConvertError>;
pub fn convert(
    plan: &[(PathBuf, PathBuf)], // (source, destination); destinations already unique
    format: ConvertFormat,
    opts: &ConvertOptions<'_>,
) -> Result<ConvertSummary, ConvertError>;

pub struct ConvertOptions<'a> {
    pub cancel: &'a AtomicBool,
    pub progress: &'a dyn Fn(ConvertProgress),
}
pub struct ConvertSummary {
    pub converted: u64,
    pub failed: u64,
    pub cancelled: bool,
    pub outputs: Vec<PathBuf>,
    pub first_error: Option<String>,
}
```

`arke_core::image_convert` is a pure re-export of the platform-independent
`arke-plugin-algos` crate (no Windows/winfs dependencies; compiles to `wasm32-wasip2`).

## Contracts

- **Manifest (`plugins/convert-image/plugin.toml`)**: id `official.convert-image`, api 1,
  permissions `fs_read_selected`, `fs_create_sibling`, `notify`, `high_memory`. Six actions
  (`png`, `jpeg`, `webp`, `bmp`, `ico`, `tiff`) share `group = "Convert Image"` so the context
  menu shows one submenu; each matches the `CONVERTIBLE_EXTENSIONS` image files for single or
  multi-selection (`min_selection = 1`), with no form.
- **Guest run**: for each selected file, `read-file` → `convert_bytes` → drop the input buffer →
  `create-sibling(dir, target_name, bytes)` → drop the output buffer, so batch memory stays
  bounded to one image plus its result. Sources already in the target format are skipped
  (`matches_extension` folds `jpg`/`jpeg`/`jfif` and `tif`/`tiff`); the host picks a unique
  sibling name (`alpha (2).jpg`) and never overwrites the source or an existing file. One
  failure does not stop the rest; every source failing returns a guest error naming the file(s);
  all already in the target returns a `Nothing to convert` summary.
- **Decode**: content sniffing, EXIF orientation applied (`decode_upright`), 512 MiB allocation
  cap; an animated GIF converts its first frame and 16-bit channels come out 8-bit (the old
  `thumbs::decode_photo(bytes, u32::MAX)` behaviour moved here as `decode_upright`).
- **Encode**: PNG lossless (`CompressionType::Best`, adaptive filter); JPEG at quality 90 with
  transparency flattened on white; WebP lossless (VP8L); BMP and TIFF as 32-bit RGBA. ICO is one
  PNG-compressed RGBA frame, shrunk (never enlarged) to fit 256×256 keeping the aspect ratio and
  centred on a transparent square (`ico_square`), since the format stores at most 256×256 per
  frame and icons are square; alpha is kept, not flattened. Extensions written: `png`, `jpg`,
  `webp`, `bmp`, `tiff`, `ico`.
- **Progress**: the guest reports `progress` per file (`done` / `total`); the host runtime shows
  the plugin job's progress. The library `convert` also exposes an `AtomicBool` cancel flag;
  `convert_bytes` is the pure single-image building block.
- **i18n**: the plugin manifest supplies action labels (`PNG`, `JPEG`, …, `Convert Image`
  group); the migration banner uses `plugins.migration_*` in all 7 languages (`app.yml`). Legacy
  `menu.convert_*` / `convert.*` keys may remain in locales for old settings compatibility but
  are no longer referenced by the app.

## Validation & Error Matrix

| Condition | Result |
| --------- | ------ |
| Empty plan in `convert` | `ConvertError::Empty`; no file |
| Destination exists in `convert` | That image fails (`convert.exists`); existing file untouched |
| Destination exists in the guest plugin | `create-sibling` chooses `name (2).ext`; existing file untouched |
| Source unreadable / undecodable | `failed += 1`, `first_error` kept; other images continue; guest error names the file |
| Every source fails | `ConvertError::NothingConverted { error }`; no file left, no partial |
| Cancel before an image (`convert` API) | `ConvertSummary { cancelled: true }`; files written so far stay |
| All sources already the target | Guest skips them and returns `Nothing to convert` |
| Partial write or rename fails | That image fails; partial removed |

## Good/Base/Bad Cases

- Good: a transparent PNG converts to JPEG with the alpha flattened on white; an EXIF-rotated
  phone JPEG converts to PNG upright (portrait); a 400×200 PNG becomes a 256×256 icon with its
  256×128 content centred between transparent bands.
- Base: two PNGs convert to JPEG beside them, originals untouched; with an `a.jpg` already
  listed, the output is `a (2).jpg`.
- Bad: decoding at a fixed `max_side` (silently downscales), writing straight to the
  destination (a half image under the real name after a crash), overwriting an existing name,
  offering a target every source already is, or running the conversion on the UI thread.

## Tests Required

| Test | Assertion |
| ---- | --------- |
| `arke-plugin-algos` `image_convert::tests::every_target_format_is_written_and_reads_back` | Each target sniffs back as that format; size kept; color close |
| `…::an_icon_is_a_transparent_square` / `a_large_image_shrinks_to_the_icon_limit` | ICO square padding and 256 px limit |
| `…::jpeg_flattens_transparency_on_white` / `a_tiny_transparent_png_converted_to_png_keeps_alpha` | Alpha handling per format |
| `…::the_exif_orientation_is_applied` | EXIF 6 JPEG → portrait PNG |
| `…::a_broken_image_fails_without_leftovers` / `an_existing_destination_is_not_overwritten` | Atomicity and no overwrite |
| `…::cancelling_before_the_first_image_writes_nothing` / `one_failure_does_not_stop_the_rest` / `the_progress_ends_with_every_source_counted` | Cancel, per-file failure and progress |
| `…::formats_match_their_extension_families` / `convertible_names_are_the_formats_arke_decodes` | Skip families and name check |
| `plugins/convert-image` `logic::tests::*` | Action → format mapping, target naming, parent dir handling, summaries |
| `tests_official_plugins::official_convert_image_plugin_converts_batches_and_avoids_collisions` | Real `.xarke-plugin`: 6 grouped actions, no form, batch JPEG, collision `alpha (2).jpg`, WebP/BMP/ICO/TIFF, already target, broken image error, mixed batch summary |

## Wrong vs Correct

**Wrong**: decoding with a downward pixel cap when converting — it silently downscales big photos.

**Correct**: `decode_upright` with the 512 MiB allocation cap for a full-size, EXIF-upright
decode.

**Wrong**: deciding "already this format" with `ext == format.extension()` — `jpeg` files would
be converted again as `name (2).jpg`, and `tif` converted again.

**Correct**: `ConvertFormat::matches_extension` folds `jpg`/`jpeg`/`jfif` and `tif`/`tiff`
together; the guest skips sources already in the target.

**Wrong**: encoding an RGBA image straight into the JPEG encoder (or with `to_rgb8`), leaving
transparent pixels' colors in the output.

**Correct**: composite on white first (`flatten_on_white`), then encode RGB at quality 90.

**Wrong**: writing the RGBA image straight into the ICO encoder — it rejects frames larger than
256×256 — or resizing every source to exactly 256×256, which stretches non-square pictures.

**Correct**: `ico_square` first: shrink to fit 256 keeping the aspect ratio (never enlarge), then
centre the result on a transparent square canvas, and encode that one RGBA frame.

**Wrong**: writing straight to the destination name and overwriting existing files.

**Correct**: call host `create-sibling(dir, filename, bytes)`, which writes a unique name without
overwriting and removes partial output on failure.