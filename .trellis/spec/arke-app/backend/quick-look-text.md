# Quick Look Text: Selection, Find, and In-Place Editing

> How the Quick Look card lets a text or code file be read with a caret, searched, edited and
> saved, without leaving the file list.

## Where the code lives

- `crates/app/src/explorer_text.rs` — the `TextDoc` document (head, background blocks, line index),
  and for this feature: `TextPos`/`TextSel`/`TextHit`, the `EditBuffer` with undo, `find_in_lines`,
  `CopyJob`/`FindJob`/`save_in_background`.
- `crates/core/src/markdown_edit.rs` — the Markdown line model for rich editing: one `Line` per
  source line with its hidden block `prefix`, editable `content` and `Kind`; `Inline` projects
  `**`, `*`, `~~`, backticks and links to visible text while keeping display↔source byte maps;
  `table_cells`/`is_table_rule` split GFM rows.
- `crates/app/src/explorer_rich.rs` — the rich page: `Layout`/`Laid` per line, block and inline
  styling, table cells, hit testing, task boxes, selection/find marks, caret and scrolling.
- `crates/app/src/explorer_preview.rs` — `TextDecor` (selection, find hits, caret) drawn per row by
  `line_row`, the plain text body, the mouse handlers, the find bar, and every `Explorer::text_*`
  method. While rich-editing it mounts `rich_body` instead of the plain text body.
- `crates/app/src/explorer.rs` — the `TextEdit`/`TextSave`/`TextUndo`/`TextRedo` actions, their
  bindings, and the action handlers that hand a key to the editor first; `look_rich` and
  `look_rich_bounds` cache the page and its canvas bounds.

Whether a file is text at all is decided before this module: the extension table in
`arke_core::filetype` must classify it as `FileKind::Text` or `FileKind::Code`, or the extension
must be in Settings › Files › Custom text extensions (`Settings::custom_text_extensions`, parsed
with `filetype::parse_extension_list`). A listed extension previews as plain text — no Markdown,
no highlighting — and wins over every built-in kind. `.jsonl` is `Code` (JSON Lines, colored with
the JSON rules), so it takes the same preview, selection and editing path as `.json`.

Markdown (`.md`, `.markdown`) is rendered as a page, but it is backed by the same `TextDoc`:
`PreviewBody::Markdown { doc, text }` keeps the parsed page and the source head. Ctrl+E turns the
page itself into the editor — there is no second pane. `Explorer::rich_body` lays out the buffer one
line at a time with `arke_core::markdown_edit`: headings keep their size, lists their bullets and
numbers, tasks their boxes, quotes their bar, code blocks their card, rules their line, and GFM rows
their grid (header bold, columns separated). The caret's line shows its raw source, so markers stay
editable; every other line hides `**`, `*`, `~~`, backticks and link URLs through `Inline` and maps
clicks back with `display_to_source`. Keys, IME, undo, find and saving stay on the existing `TextDoc`
path; only drawing, hit testing and task-box toggling are new. Leaving the editor restores the
reading page, re-parsed from the buffer so unsaved edits show. The reading page has no find, so
Ctrl+F is consumed by the card instead of filtering the folder; Ctrl+F works while the page is being
edited. Editing never re-serializes the Markdown AST: the file is written from the buffer, so
untouched lines, tables and fences keep their bytes. Pages over 400 lines or 64 KB fall back to the
plain source editor with a notice (`preview.rich_unavailable`).

## State

- The selection (`look_text_sel`) and its drag anchor (`look_text_drag`) live on `Explorer`, in
  text positions (line, byte column). Selections are allowed while reading, like the PDF's.
- The edit buffer lives **inside the document** (`TextDoc::edit`), so Quick Look and the details
  pane share one rendered document: `code_view` reads the buffer when one exists, and nothing else
  changes. `look_text_edit` only says whether the caret takes keys.
- A Markdown preview's document is its source head; `text_target` returns it like text, and
  `text_findable` narrows Ctrl+F to the source view (the page itself has no find).
- The find bar state (`TextFind`) holds the input entity, the hits, the current hit and the scan id
  its results must carry.

## Coordinates

Three coordinate rules keep selection, caret, clicks and scrolling in agreement:

- `ScrollHandle::offset()` is **negative** when scrolled down. `text_pos_at` maps a window position
  to content coordinates with `pos - view.origin - scroll.offset()`; adding the offset lands about
  `offset / line_height` lines too high.
- `window.paint_quad` takes **window** coordinates. `decor_canvas` starts from the text view's
  `bounds.origin` and adds row/column offsets; a bare `(x, row * line_height)` paints every
  selection and caret at the window origin, which looks like "selection invisible" in any theme.
- Revealing the caret uses `look_scroll.max_offset()`, not the Quick Look stage height. The stage
  height is the viewport, so `stage_height - content_height` clamps the maximum to zero and every
  reveal jumps back to the top.

In tests, `cx.debug_bounds("preview-line-N")` reports content coordinates and does not move with
the scroll offset; simulate mouse events at those bounds minus the scroll offset.

## Keys

| Key | Reading | Editing |
|-----|---------|---------|
| Arrow keys, Home/End, Page Up/Down | list cursor, as before | move the caret (Shift extends) |
| Ctrl+Left/Right, Ctrl+Home/End | — | word / text jumps (Shift extends) |
| Ctrl+A | select the text | select the text |
| Ctrl+C | copy the selection (never the file) | copy |
| Ctrl+F | find in the text | find in the buffer |
| Ctrl+E | edit in place | stop typing (the buffer stays) |
| Ctrl+S | — | write the file back |
| Ctrl+Z / Ctrl+Y | file-op undo, as before | undo / redo |
| Ctrl+V | paste files, as before | paste text |
| Delete | delete files, as before | delete the selection or the next character |
| Backspace | go up, as before | delete the previous character (Ctrl: word) |
| Enter | open, as before | new line |
| Esc | clear the selection, then close | leave the caret first |

Bound keys reach the action handlers, which call the text method first and fall back to the list
behavior; unbound keys (Shift+arrows, Delete, typed characters) arrive in `on_list_key_down`,
which hands everything to `text_key_edit` while editing.

On a Markdown page only Ctrl+E applies: it opens the source, where the full table above is in
effect. Ctrl+F on the page is consumed with no effect (the page has nothing to highlight).

## Typing and IME

Typed characters and IME compositions (Chinese, Japanese, Korean) are not key presses: the platform
sends them through `gpui::EntityInputHandler`. `Explorer` implements it for Quick Look
(`explorer_preview.rs`), and the text body registers itself in a `canvas` element's **paint**
callback (GPUI's `Window::handle_input` asserts it is paint time) while the editor is open. The
trait maps UTF-16 ranges onto `TextPos` with `TextDoc::utf16_len`/`pos_to_utf16`/`utf16_to_pos`; a
composition is kept as `text_marked`, and its next update replaces only that range, so pinyin never
replaces committed text or the selection by mistake. The find bar has its own field and registers
its own handler, so `text_can_type` turns the editor's registration off while the bar is open.

## Limits and guards

- Files up to 4 MiB (`EDIT_MAX`) are editable; longer local files are read whole in the background
  first (`EditJob`), and remote files, cut reads and non-text previews refuse with a toast.
- The head records the exact bytes it read (`TextHead::head_len`), not an estimate from the line
  texts: BOM, CRLF and UTF-16 heads (where those differ) are not refused as "cut" reads.
- Saving keeps the file's encoding (UTF-8 ± BOM, UTF-16 LE/BE ± BOM, else the ANSI code page) and
  its line endings, and writes on a background thread through `Fs::write`.
- Unsaved text blocks closing: Esc, the hints and Space ask through `ConfirmAction::DiscardTextEdit`;
  navigating away keeps the card up with a "save first" notice.

## Tests

`crates/app/src/tests_quick_look_text.rs` covers Ctrl+A + Ctrl+C, dragging a selection, find with
Enter stepping, Ctrl+E typing + Ctrl+S bytes on disk, Delete + undo/redo, the close guard, an IME
composition (marked text replaces the selection, commits, saves), and the find bar taking the input
while it is open. Markdown adds: BOM + CRLF source saved byte-for-byte through Ctrl+E/Ctrl+S, the
page re-rendered from an unsaved buffer when editing ends, Ctrl+F ignored on the page but working
while editing, the close guard on an unsaved Markdown edit, typing into the rendered page (the
heading shows its source on the caret line, other lines keep their projection), clicking inline
text and mapping the display column back to source, clicking a task box, editing a table cell in
the grid, IME composition in the rich body, and the 400-line fallback notice. `tests_quick_look.rs`
covers Space opening a `.jsonl` file as text and a `.md` file as a page. Two regressions cover the
coordinate rules: the selection decor lands inside the text view's window bounds, and clicking a
line while scrolled selects that line without moving the scroll back to the top.
