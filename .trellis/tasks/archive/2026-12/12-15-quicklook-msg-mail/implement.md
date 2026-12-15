# Implement: Quick Look for Outlook `.msg` Mail

Ordered checklist. Each step ends in something that compiles or a test that fails for the reason
the step fixes. Ticked as built; notes record where the code differs from the plan.

## 1. Core: the CFB reader

- [x] `crates/core/src/mail.rs`: module doc, `MAX_FILE`, `MailError`.
- [x] Header parse (signature, sector shift 9/12, mini sector shift, FAT/DIFAT/mini FAT fields).
- [x] `sector_offset`, `chain(start)` over the FAT with loop and range guards.
- [x] DIFAT: the 109 header entries plus DIFAT sectors, `(sector_size/4 - 1)` entries each.
- [x] Directory entries (UTF-16 name, type, left/right/child), a tree walk that yields
      `path -> entry`, root's own stream for the mini stream.
- [x] Stream read: FAT chains for ≥ 4096 bytes, mini FAT chains inside the root stream below it.
- [x] Unit test: a hand-built v3 file with one FAT sector reads a small (mini) and a large stream.

## 2. Core: MAPI properties and the message

- [x] `Props` over one storage's `__substg1.0_<id><type>` streams: `string`, `binary`, `u32`,
      `time`. Stream names are matched case-insensitively: real files write them lowercase.
- [x] Assembly: subject `0037`, sender name `0C1A` + address `5D01` (fallback `0C1F` with an
      `SMTP:` prefix dropped; the plan's `0C1E` turned out unnecessary), submit time `0039`
      (fallback `0E06`), recipients from `__recip_version1.0_*` (`3001`, `39FE`, `0C15` →
      To/Cc), attachments from `__attach_version1.0_*` (`3707`/`3704`/`3001`, `0E20`), capped
      and ordered. Nameless attachment storages are skipped (real messages hold inline images
      without a name).
- [x] `read_message(reader, decode_ansi)` with `TooLarge` before parsing and `NotMessage` when no
      message properties exist.
- [x] Unit tests: full message (subject/from/to/cc/date/attachment), 8-bit strings through the
      stub decoder, a CFB without message properties → `NotMessage`.

## 3. Core: bodies

- [x] `text_to_blocks` (lines → paragraphs, blank line → gap, `MAX_TEXT`/`MAX_BLOCKS` caps,
      `truncated`).
- [x] `PR_BODY` (`1000`) Unicode first, 8-bit through `decode_ansi`.
- [x] `PR_RTF_COMPRESSED` (`1009`): 16-byte header (`MELA`), LZFu tokens, back-references, stop at
      16 MiB; a stream starting `{\rtf` is taken as plain RTF (real Outlook files do that); RTF
      reader for groups, `\uN` + fallback, `\'hh`, `\par`/`\line`/`\tab`, skipped destinations.
- [x] `PR_HTML` (`1013`): block-level tags to line breaks, `<li>` bullets, entity decode, script and
      style dropped.
- [x] Unit tests: RTF-only message reads as text (compressed and plain); HTML-only message reads
      as text; body caps set `truncated`.

## 4. Type identity

- [x] `filetype.rs`: `FileKind::Mail`, `Mail => ["msg"]`, extend the round-trip test's kind list.
- [x] `format.rs`: `"msg" => "type.mail"`; `core.yml`: `type.mail` in en/zh-TW/zh-CN/de/es/pt-BR/ja.
- [x] `dirsize.rs`: `Mail` in the Documents category (with its test).
- [x] `assets/icons/ft-mail.svg` + `assets.rs` `FtMail` + `theme.rs` arm.

## 5. App: preview

- [x] `explorer_mail.rs`: `MailView`, `load_mail`, `mail_body` (pane), `mail_at` (Quick Look),
      `details` (the pane's detail rows).
- [x] `explorer_office.rs`: `blocks_of` extracted from `document_view`; `document_view` calls it.
- [x] `explorer_preview.rs`: `mod` use, `load()` dispatch for `msg`, `PreviewData::Mail`,
      `PreviewBody::Mail`, `apply` arm, pane arm, Quick Look arm, `scrolls`, `look_backdrop`,
      `preview_details` rows.
- [x] Module declared in `explorer.rs` as `#[path = "explorer_mail.rs"] mod mail_view;` — the
      `explorer_*` files are submodules of `explorer`, so `main.rs` needs no line (the plan's
      step was wrong).
- [x] `app.yml`: `preview.mail_from`, `mail_to`, `mail_cc`, `mail_date`, `mail_attachments`,
      `mail_no_body`, `mail_truncated`, `mail_too_large`, `mail_unreadable` (seven languages).

## 6. Tests and gates

- [x] `cargo fmt --all` (clean).
- [x] `cargo test -p arke-core --lib mail::` — 13 passed.
- [ ] An app test with a `.msg` fixture — not written: the fixtures live in core's test module and
      are not public; the pane and Quick Look draw a public `Message`, and the locale test covers
      the labels. Verified on real messages outside the app instead (see below).
- [ ] `cargo clippy --workspace --all-targets -- -D warnings` — fails on code this task did not
      touch (`cad.rs`, `fake.rs`, `pdf_merge.rs`, `xtask`, and ~260 pedantic findings in existing
      app modules) under clippy 1.100.0; `mail.rs` and `explorer_mail.rs` are clean.
- [x] `cargo test -p arke-core --lib` — 662 passed, 3 failures in `service`/`sort` (real-FS watch
      and Windows shell type names); this change touches neither module, and the mail tests pass.
- [x] `cargo test -p arke-app --bin arke -- locale` — 4 passed, including every locale key.
- [x] Real-file check outside the UI: a PowerShell re-implementation of the same CFB walk read
      `关于祥明新客户技术要求.msg` (74 KB) and `转发 答复 高悦…交期确认.msg` (171 KB): subject,
      sender name + SMTP, 7/4 recipients, 478/16 641-character Unicode bodies, one and two named
      inline images, plain (uncompressed) RTF in both.
- [ ] Manual check in Arke on Windows: select a real `.msg`, press Space, scroll, zoom, Esc.

## 7. Finish

- [x] `.trellis/spec/arke-core/backend/mail-preview.md` + index row;
      `.trellis/spec/arke-app/backend/mail-preview.md` + index row.
- [ ] Commit plan, one work commit, then archive/journal.