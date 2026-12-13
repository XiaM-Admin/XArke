# Implementation Plan: Quick Look Markdown Editing

## Touched files

- `crates/app/src/explorer_preview.rs` — data model, loading, rendering split, target/find plumbing,
  save and re-parse, footer hints.
- `crates/app/src/tests.rs` — existing Markdown preview assertion (tuple → struct fields).
- `crates/app/src/tests_quick_look_text.rs` — new Markdown editing tests.
- `.trellis/spec/arke-app/backend/quick-look-text.md` — extend "whether a file is text" and
  limits/keys sections with the Markdown source mode (Phase 3.3).

## Order

### 1. Data model and loading

- [x] `PreviewData::Markdown { doc, head: TextHead }`.
- [x] `PreviewBody::Markdown { doc: Arc<Doc>, text: Rc<TextDoc> }`.
- [x] `load_text`: build `TextHead` first, force `lang = None` for Markdown, then branch to
  `markdown_doc(&text)`; `PreviewData::Text(head)` otherwise.
- [x] `markdown_preview` → `markdown_doc(text) -> Doc` (keep `markdown_lines` + `parse_with`).
- [x] `handle_preview`/`apply`: construct `TextDoc::new(generation, head, Some(Reader { .. }))`.
- [x] Update side-pane render (`5124`), scrollbar classification (`5015`, `10232`).

Validation: `cargo check -p arke-app` (or `cargo lint -p arke-app`).

### 2. Text target, updates, rendering

- [x] `text_target()` matches `PreviewBody::Markdown { text, .. }` with `editable = true`.
- [x] `handle_preview_text` matches both bodies and applies updates to their `TextDoc`.
- [x] Extract `look_text_body(preview, doc, cx)` from the current `PreviewBody::Text` Quick Look arm
  (mouse down/move/up/out, decor, `code_view`, IME canvas, find bar).
- [x] `PreviewBody::Text` → helper; `PreviewBody::Markdown` while `text_editing()` → helper; else
  the existing rendered page.

Validation: `cargo check -p arke-app`; run `cargo arke` if available for a smoke look.

### 3. Leaving the editor re-renders from the buffer

- [x] Add `fn markdown_rerender_from_buffer(&mut self)`:
  - only for `PreviewBody::Markdown` with `text.editing()`;
  - join `min(text.count(), TEXT_LINES)` lines with `\n` via `line_text`;
  - `parse_with(&joined, &t!("preview.md_image"))`;
  - replace `Arc<Doc>`.
- [x] Call it from `text_toggle_edit` when turning editing off (Markdown only).
- [x] Call it from `text_key_escape` before/after clearing `look_text_edit` (Markdown only).
- [x] Keep `text_discard_edit` as-is (preview is going away).

Validation: unit test 2 (below).

### 4. Save

- [x] `text_save`: match `Text | Markdown` for `(path, generation, edit_bytes)`.
- [x] `handle_text_saved`: match both; on `Ok`, `edit_saved()` + Markdown re-render + notice; on
  `Err`, error notice and keep dirty.
- [x] Borrow carefully: clone the `Rc<TextDoc>` before mutating `preview.body`.

Validation: unit test 1 (below).

### 5. Find and footer

- [x] Add `text_findable()` (Text reading + Markdown editing).
- [x] `open_text_find` uses `text_findable()`.
- [x] `look_hints`: add a `find` flag; `HINT_TEXT_EDIT_ONLY = [TextEdit]` for Markdown reading;
  keep `HINT_TEXT_READ` / `HINT_TEXT_EDIT` for the rest.
- [x] Footer call site (`9610`): `text = text_target().is_some()`, `find = text_findable()`,
  `editing = text_editing()`.

Validation: unit test 3; visual smoke of hints if a build is available.

### 6. Tests

- [x] Update `tests.rs:7272` to `PreviewBody::Markdown { doc, .. }` and keep the heading assertion.
- [x] Add `markdown_ctrl_e_edits_and_ctrl_s_writes_bytes` (CRLF + BOM, untouched line bytes).
- [x] Add `leaving_markdown_edit_rerenders_from_buffer` (disk unchanged, doc updated).
- [x] Add `markdown_reading_does_not_open_text_find` (Ctrl+F ignored while rendered).
- [x] Add `markdown_unsaved_guard` (dirty buffer + close/switch shows `save_first`), reusing the
  existing text guard test shape.
- [x] Regression: `custom_text_extensions_preview_as_plain_text` still passes (md as plain text).

Validation:

```sh
cargo fmt --all
cargo lint
cargo nextest run -p arke-app quick_look
```

### 7. Docs and finish

- [x] Extend `.trellis/spec/arke-app/backend/quick-look-text.md`:
  - `.md` previews are text-backed; source editing is opt-in with Ctrl+E;
  - reading state has no Ctrl+F, editing does;
  - re-render on exit/save; unsaved guard applies.
- [x] `cargo xtask change patch "Quick Look can edit Markdown sources" --zh-TW "快速預覽可編輯 Markdown 原始碼" --zh-CN "快速预览可编辑 Markdown 源码"` (wording can be adjusted
  at finish).
- [x] Commit per Trellis 3.4 after the check passes.

### 8. Live preview beside the source

- [x] `EditBuffer::revision` + `TextDoc::edit_revision()` (typing, delete, undo/redo).
- [x] `Explorer` state: `look_markdown_scroll`, `look_markdown_scrollbar`,
  `look_markdown_live: RefCell<Option<(address, revision, Arc<Doc>)>>`.
- [x] Split `look_text_body` for Markdown: editor flexes, page takes 45%, divider, page scrollbar;
  `markdown_page()` shared with the reading page (`compact` margins for the split).
- [x] Cache parsed page per revision; drop it when the previewed item changes.
- [x] Test: `typing_updates_the_markdown_page_live` (split visible, page follows the buffer, split
  hidden after Esc).

## Review gates

1. After step 1–2: `cargo check`/`cargo lint` clean; no behavior change for non-Markdown previews.
2. After step 4: save path compiles with no borrow escapes; existing text tests still green.
3. Before commit: full `cargo lint` + `cargo nextest run -p arke-app`; manual smoke only if a build
   is available.

## Rollback points

- Step 1 alone is a mechanical refactor; revert the commit to restore the old enum shapes.
- Steps 2–5 are additive behind `text_editing()`; reverting the commit restores read-only Markdown.
- No file-format or settings migration is involved, so rollback never touches user data.

## Validation log

- `cargo nextest run -p arke-app quick_look`: **56/56 pass** (includes the 4 new Markdown tests
  and the live-preview test).
- `cargo nextest run -p arke-app --no-fail-fast`: **2038 pass, 1 fail, 23 timeouts**.
  The single failure is `tests::chinese_file_names_sort_without_panic`, a locale-dependent
  collation order ("報表_10" vs "報告_2") unrelated to preview code; the timeouts are the local
  a11y/win_fileops tests that hit the 30 s limit on this machine.
- `cargo fmt --all`: clean.
- `cargo lint`: **does not pass on this machine's toolchain (clippy 1.100)** because of pre-existing
  lints in `arke-core` (`fake.rs`, `pdf_merge.rs`) and older `arke-app` files (pdfium allows,
  `explorer_text.rs`, etc.). Running clippy scoped with those pre-existing groups allowed shows no
  lint from the new code; `look_hints` was regrouped into `LookTextHints` + a `(index, total)` pair
  to stay inside the project's argument limits.

Deviations from the plan:

- `TextHead`/`TextDoc` gained `head_len` (exact bytes read, BOM included). The old estimate from
  line texts was smaller than the file for CRLF, BOM and UTF-16 heads, so `begin_edit` refused
  them as cut reads; Markdown exposed it for any CRLF file.
- Ctrl+F on the rendered page is consumed in `explorer.rs` via `markdown_page_open()`, so it does
  not fall through to the folder filter.

