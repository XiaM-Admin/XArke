# CAD Quick Look (DWG/DXF)

> How `crates/app/src/explorer_cad.rs` draws `arke_core::cad::Drawing`s in the preview.

## Pipeline

`load()` (`explorer_preview.rs`) sends `FileKind::Cad` to `cad::load_cad`:

1. `size == 0 || size > MAX_THUMBNAIL_SOURCE` (64 MiB) → `Nothing`.
2. `arke_core::cad::parse`; a parse error becomes `PreviewData::Unreadable(
   t!("preview.cad_unreadable", error))`.
3. `drawing_svg` writes the whole scene as one SVG in **pixel space**: long side
   `CAD_IMAGE_SIDE = 2048`, `CAD_PAD = 8` px margin, white `<rect>` paper.
4. GPUI's `SvgRenderer` (usvg/resvg, same as SVG files) rasterizes it at the exact size;
   the result is a plain `PreviewData::Image`, so Quick Look's wheel zoom, pan, rotation and
   the fit/actual-size chip all apply unchanged. `load_full_image` must not try to decode the
   DWG/DXF as a picture (guarded by extension).
5. **Deep zoom** (`sync_cad_crop`): past 110 %, the part of the drawing on screen is rendered
   again from the geometry at the zoom's own device scale and drawn over the bitmap.
   `cad_window` grows the visible bitmap rect by 25 % a side (kept in the sheet); the SVG root
   gets `viewBox="x y w h"` and `width/height = window × density`, so it is cut out of the very
   pixel frame of the whole-sheet bitmap and lands on it pixel for pixel. Density is the image
   zoom scale, capped by `CAD_WINDOW_SIDE = 8192` and 24 M pixels (96 MB BGRA).
   `Explorer::zoom.cad_crop{,_pending,_denied}` hold the window; a reply is taken only for the
   request still pending and the same `preview_gen`, and `drop_image_later` frees the old one.
   A turned picture (`rotation != 0`) stays on the bitmap: a window is laid out in the
   bitmap's frame, and turning has another.

## SVG rules

- Coordinates are world→pixels baked up front (`y` flipped), never a group `scale(1,-1)` —
  a flip would mirror text glyphs.
- Block definitions go in `<defs><g id="bN">`; instances are `<use>` with the conjugated
  matrix `to_px ∘ matrix ∘ from_px` (compose/invert helpers in the module).
- Strokes and fills are grouped per colour into one `<path>` each (element count stays
  proportional to colours, not entities); `stroke-width` is in pixels
  (`STROKE_WIDTH = 1.2`); one-point paths draw as a 4 px cross.
- Ink is remapped for the white sheet (`paper_ink`), since drawings are authored on a black model
  space. Near-white untinted ink (all channels ≥ `NEAR_WHITE = 0xE0`, spread ≤ `INK_TINT = 0x10`;
  this covers ACI 7) becomes `DARK_INK` (`#23262b`). Colours that already read (relative
  luminance ≤ `KEEP_INK_L = 0.25`, i.e. 3.5:1 or better — red, blue, black) are emitted verbatim.
  Lighter layer colours keep their hue and are scaled down in linear light to 4.5:1 for strokes
  (`STROKE_MAX_L = 0.183`) and 3:1 for fills (`FILL_MAX_L = 0.30`): yellow stays yellow
  (`#ffff00` → `#7b7b00`), green and cyan become dark, and no layer colour turns paper-light.
- Text is one `<text>` per label: `font-size = |v|`, rotation from `u`,
  `scale(|u|/|v|)` for the width factor, `text-anchor` from the horizontal anchor,
  `dominant-baseline` from the vertical one, `font-family="Segoe UI"` (fontdb falls back for
  CJK). Sub-pixel text is dropped. Text is XML-escaped. MTEXT arrives from core already laid
  out (one `Item::Text` per paragraph, placed from its attachment point), so each line is its
  own `<text>` and a one-character-per-line column keeps its breaks and its direction.
- Window renders reuse the same writer: only the root `width/height/viewBox` change, so the
  drawing is unchanged and the window is a crop of the same pixel frame.
- Core budgets bound the SVG size; no extra cap here.

## Integration points (all in `explorer_preview.rs`)

- `load()` arm; module registered at the top as `#[path = "explorer_cad.rs"] mod cad;`.
- `on_stage`/`media_loading` include `FileKind::Cad` (pulsing placeholder while reading).
- `preview_details` and `look_meta` skip the raster pixel size for `FileKind::Cad` (a drawing
  has no pixel size; the 2048-bitmap's is not its) — same rule as SVG.
- Type identity: `FileKind::Cad`, `FtCad` glyph (`hue(225)`), `type.dwg`/`type.dxf` (7
  locales), icon view keeps the theme glyph (no Windows type icon; `wants_type_icon` is false
  for known kinds).

## Tests

- `explorer_cad::tests`: paper/ink mapping (default ink, light layer colours to the stroke/fill
  luminance limits, dark ink byte-for-byte), conjugation values, text escaping and sub-pixel
  dropping, point crosses, the window's `viewBox`/size and the density caps.
- `tests_preview_media::cad_drawings_are_rendered_in_the_preview`: FakeFs DXF → image
  2064×1040 (200×100 drawing + margin), no pixel-size row, real pixels have dark ink on
  white paper; a rejected file shows `Unreadable`.
- `tests_quick_look::zooming_a_cad_drawing_renders_a_sharp_window`: a zoomed drawing gets a
  window smaller than the sheet, inside it, and drawn exactly over the bitmap rect it covers.
- Parse rules and the DWG roundtrip live in the core guide (`cad-preview.md`).
