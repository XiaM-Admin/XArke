# Design: Edit Markdown Sources in Quick Look

## Current shape

- `load_text` reads 64 KB (`TEXT_HEAD`), decodes it, and for Markdown returns
  `PreviewData::Markdown(parse_with(markdown_lines(&text), placeholder))` before any `TextHead`
  is built (`explorer_preview.rs:1475`).
- `PreviewBody::Markdown(Arc<Doc>)` therefore holds only the parsed block tree. There is no
  source buffer, no encoding, no line index, and no `TextDoc`.
- `Explorer::text_target()` returns a document only for `PreviewBody::Text { inner: None, .. }`
  (`explorer_preview.rs:6568`). Every text feature — Ctrl+E, Ctrl+S, Ctrl+F, caret, IME, undo,
  4 MiB limit, unsaved guard — hangs off that method.
- `markdown_lines` caps rendering at `TEXT_LINES` (400) lines, and the read is capped at 64 KB.
  That cap stays for rendering.

## Decision

Reuse the existing `TextDoc` as the Markdown source buffer, and keep the parsed `Doc` for the
rendered page. Preview bodies carry both.

Why this shape:

- Editing, IME, undo, find, save, encoding/EOL handling and the 4 MiB/remote guards already exist
  and are tested. A second editor would duplicate all of it.
- The file stays the source of truth: the buffer is the decoded file text, saved byte-for-byte
  from user input. Nothing is re-serialized from the Markdown AST, so tables, fences, emphasis
  markers and untouched lines keep their exact bytes.
- The parsed `Doc` remains the only render input, so the reading page is unchanged.

Rejected alternatives:

- **Reload the file as plain text on Ctrl+E**: loses the buffer when toggling back, adds a second
  read, and drops scroll/caret state.
- **Separate `MarkdownEdit` variant**: more match arms for the same behavior; `TextDoc` already
  models exactly what is needed.
- **AST/WYSIWYG editing (MarkVerse-style projection)**: out of scope; a later task can build on
  the same source buffer.

## Data model

```rust
// explorer_preview.rs
enum PreviewData {
    Markdown { doc: arke_core::markdown::Doc, head: TextHead },
    ...
}

enum PreviewBody {
    Markdown { doc: Arc<arke_core::markdown::Doc>, text: Rc<TextDoc> },
    ...
}
```

`Preview` is shared by the side pane and Quick Look, so both get the `TextDoc`, but only Quick
Look exposes editing (`text_target` requires `self.quick_look`). The side pane keeps rendering
`doc`.

### Loading

Refactor `load_text` to build the head first:

1. read `TEXT_HEAD`, decode (`decode_text`), bail on binary.
2. `let lang = rich && !is_markdown(path) ? lang_for(...) : None;`
3. `let marks = lang.map_or_default(highlight)`.
4. `let more = bytes.len() >= TEXT_HEAD && local && !network;`
5. `let head = TextHead { lines: split_lines(&text, &marks), encoding, source: more.then(...), bom, eol };`
6. `if rich && is_markdown(path) { return PreviewData::Markdown { doc: markdown_doc(&text), head }; }`
7. otherwise `PreviewData::Text(head)`.

`markdown_doc(text) -> Doc` replaces `markdown_preview`; it keeps
`parse_with(&markdown_lines(text), &t!("preview.md_image"))`.

### Body construction

In `handle_preview`/`apply`, `PreviewData::Markdown { doc, head }` becomes

```rust
PreviewBody::Markdown {
    doc: Arc::new(doc),
    text: Rc::new(TextDoc::new(generation, head, Some(Reader { fs, shell, tx }))),
}
```

The `Reader` is the same one text previews use, so scrolling past the head, find indexing and
whole-file `EditJob` loads work unchanged.

## Editing path

### Target

`text_target()` gains a Markdown arm:

```rust
PreviewBody::Markdown { text, .. } => Some((text, true, preview.entry.size)),
```

`text_preview_open`, `text_editing`, `text_can_type`, `text_has_unsaved`,
`text_discard_edit`, IME handlers and save all start working for Markdown through this method.

### Rendering

Extract the current `PreviewBody::Text` Quick Look arm into
`fn look_text_body(&self, preview: &Preview, doc: &Rc<TextDoc>, cx) -> AnyElement`
(mouse handlers, decor, `code_view`, IME canvas, find bar).

Then:

```rust
PreviewBody::Text { doc, .. } => return self.look_text_body(preview, doc, cx),
PreviewBody::Markdown { doc, text } if self.text_editing() =>
    return self.look_text_body(preview, text, cx),
PreviewBody::Markdown { doc, .. } => { /* existing rendered page */ }
```

The rendered page keeps its sheet, zoom and scroll handling. The source view uses the same zoom
and the Quick Look scroll handle as text.

### Live preview

While Markdown's source is edited, the body is a split: the text editor on the left, the page on
the right (45% wide, its own scrollbar). The page is parsed from the **buffer**, never the file:

- `EditBuffer::revision` bumps on every content change (typing, delete, undo/redo);
- `Explorer::markdown_live_page` caches `(document address, revision, Arc<Doc>)` and re-parses
  only when the revision changes, capped at `TEXT_LINES` like the reading page;
- the page has its own `look_markdown_scroll` and scrollbar; the editor keeps `look_scroll`;
- the cache is dropped when the previewed item changes.

No debounce is needed: one parse per keystroke of at most 400 lines. Nothing is written to disk
and the save path is unchanged. The reading page and the split page share `markdown_page()`, so
padding is the only difference (`compact` for the split).

### Leaving the editor

When `text_toggle_edit` turns editing off, or `text_key_escape` leaves the caret, and the body is
Markdown:

- if `text.editing()` (a buffer exists), re-parse the **buffer** so the reading page matches what
  the user just saw:
  - take `min(text.count(), TEXT_LINES)` lines via `line_text`, join with `\n`;
  - `parse_with(&joined, &placeholder)`;
  - replace `doc` with the new `Arc`.
- if no buffer exists, keep the current doc.

This makes Ctrl+E act as a source/preview toggle with live unsaved content; the unsaved guard
still prevents losing it.

## Saving

`text_save` matches both bodies:

```rust
PreviewBody::Text { doc, .. } | PreviewBody::Markdown { text: doc, .. } => (..)
```

`handle_text_saved` matches both. On `Ok(())`:

1. `doc.edit_saved()`;
2. for Markdown, re-parse the buffer (same helper as above) so the rendered page shows the saved
   bytes;
3. keep the existing `preview.saved` notice.

On `Err`, show `preview.save_failed` and leave the buffer dirty. No re-parse.

Note: `edit_saved()` only clears `dirty`; the buffer stays so the user can keep editing without
reloading.

## Find and footer hints

- Add `fn text_findable(&self) -> bool`: true for `Text { inner: None, .. }`, and for Markdown only
  while `text_editing()`.
- `open_text_find` checks `text_findable()` instead of `text_target().is_some()`.
- Footer (`look_hints`): pass `text` (can edit) and `find` separately.
  - Markdown reading: `HINT_TEXT_EDIT_ONLY` = `[TextEdit]`.
  - Text reading: `HINT_TEXT_READ` = `[TextEdit, TextFind]` (unchanged).
  - Any editing: `HINT_TEXT_EDIT` = `[TextSave, TextFind]` (unchanged).

## Guards and limits

- `text_has_unsaved()` already uses `text_target()`; Markdown is covered automatically.
- Navigating away with a dirty buffer already sets `preview.save_first`; verify the guard path and
  keep the same message.
- `begin_edit(size)` handles:
  - `> EDIT_MAX` → `edit_too_big`;
  - remote (`is_remote`) → `preview.edit_remote` before `begin_edit`;
  - head-only reads (remote/share) → `edit_unavailable`;
  - longer local files → background `EditJob` (`edit_loading`).
- Rendering stays capped at `TEXT_LINES`; the buffer is not.

## Compatibility

- `PreviewBody::Markdown` / `PreviewData::Markdown` appear in 9 places (side pane, Quick Look,
  scrollbar classification, tests); all updated.
- Custom text extensions still win earlier in `load`: `load_text(..., rich = false)` never reaches
  the Markdown branch, so listing `md` still previews plain text.
- Gzip inner text is untouched (`PreviewBody::Text { inner: Some(..) }`).
- Old `.md` previews lose nothing visually; memory grows by the 64 KB head per open Markdown
  preview and is released with the body.

## Risks / trade-offs

- Re-parsing 400 lines on every exit/save is cheap (single parse, no I/O) and only runs on those
  transitions.
- The rendered page is rebuilt after a save, so the scroll offset may clamp if the document got
  shorter. Accepted; source mode keeps its own scroll.
- Markdown reading no longer offers Ctrl+F; the hint and `open_text_find` must both change, or the
  bar would search a page it cannot highlight.

## Test plan

In `crates/app/src/tests_quick_look_text.rs` (or a Markdown-focused sibling):

1. `markdown_ctrl_e_edits_and_ctrl_s_writes_bytes`: `.md` with CRLF + BOM; Ctrl+E, type, Ctrl+S;
   assert disk bytes keep CRLF/BOM and the typed text; untouched line bytes identical.
2. `leaving_markdown_edit_rerenders_from_buffer`: edit without saving, Ctrl+E; assert the rendered
   block tree contains the new heading/text and the file on disk is unchanged.
3. `markdown_reading_does_not_open_text_find`: Ctrl+F while rendered returns false / no find bar;
   Ctrl+E then Ctrl+F opens it.
4. `markdown_unsaved_guard`: dirty buffer + close/switch shows `preview.save_first` (reuse the text
   guard test shape).
5. Update `tests.rs` Markdown preview assertion from tuple variant to struct fields.
6. Regression: existing text tests unchanged; `.jsonl` still previews/edits as text.
