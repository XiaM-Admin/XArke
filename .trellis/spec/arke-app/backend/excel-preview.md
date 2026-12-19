# Workbook Preview (Excel sheets)

> How `crates/app/src/explorer_office.rs` colours the sheet grid of a workbook in the preview
> pane and Quick Look.

## Color rules

`arke_core::office` keeps a workbook's authored `0xRRGGBB` colours (`CellStyle::{color, fill,
borders}`) untouched. Workbook files are authored on white paper: an unstyled cell expects black
text, authored fills keep their colour, and authored font/border colours assume a white backdrop.
The renderer in `explorer_office.rs` turns those raw colours into what is painted:

- **Light themes**: the grid sits on white paper just like Excel, so colours go out verbatim
  (`style.color`, `style.fill`, explicit border colours; `theme::text()` when a cell has no font
  colour).
- **Dark themes** (`theme::is_dark()`; the backdrop is `theme::sheet_paper()` — the pane's
  `card()` over `surface()`, which lands on Quick Look's overlay tone, about `#222326`):
  - Fills stay verbatim so authored colour coding is preserved.
  - **Cell text** (`dark_sheet_ink`): a cell with no font colour, or a neutral grey that misses
    `KEEP_CONTRAST = 3.0`, takes whichever ink contrasts more with the cell's backdrop — light
    `theme::text()` on unfilled/dark cells, `theme::light_text()` (`#1b1b1b`) on light fills —
    and is pushed to `READ_CONTRAST = 4.5` if needed. Tinted authored colours at ≥ 3:1 stay
    verbatim (red link-free text keeps its colour); below 3:1 they move toward white or black
    in linear light (`readable_ink`, hue kept) until they reach 4.5:1.
  - **Cell borders** (`dark_sheet_border`): the same contrast floor at 3:1 for explicit colours,
    so Excel's black "all borders" become visible grey lines instead of vanishing; `None` still
    maps to `theme::line_strong()`.
  - **Default gridlines** (`sheet_grid_line`): `theme::line_strong()` in dark themes and
    `theme::line()` in light ones (the 8% ink nearly vanishes on the dark sheet).
- The colour math (`luminance`, `contrast`, `is_neutral`, `light_shift`, `readable_ink`) is
  local to `explorer_office.rs` and pure: tests pass the palette explicitly instead of mutating
  the global theme state. `theme::light_text()` is the light palette's ink regardless of the
  active theme; `theme::sheet_paper()` is the dark/light backdrop a cell sits on.

## Tests

- `explorer::preview::office::tests::dark_sheet_ink_follows_the_cell_backdrop`: unstyled cell on
  paper keeps `theme::text()`, a `#D9D9D9` fill with no font colour takes dark ink, a dark fill
  takes light ink, authored black on a pale green fill stays black.
- `explorer::preview::office::tests::dark_sheet_ink_repairs_colours_that_lose_contrast`: black on
  the dark sheet becomes the app's ink, white on a light fill turns dark, readable red is kept,
  the Excel hyperlink blue is lifted keeping its hue, dim grey takes the app ink.
- `explorer::preview::office::tests::dark_sheet_borders_stay_visible`: black border lifted to a
  neutral grey; black on a light fill and white on a dark fill kept; a dark tinted border is
  lifted with its hue kept.
- `tests::preview_shelf` workbook tests cover pane/Quick Look sheet switching, ODS/XLS/XLSB
  reading and sheet pictures.