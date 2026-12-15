# Design: Quick Look for Outlook `.msg` Mail

## Format, from the outside in

A `.msg` file is an OLE 2 compound file (CFB) whose storages and streams hold MAPI properties:

- Message properties are streams under the root, named `__substg1.0_<id><type>` — property id as
  4 hex digits, then the property type as 4 hex digits (`001F` UTF-16 string, `001E` 8-bit
  string, `0102` binary, `0040` FILETIME, `0003` int32). Examples: `__substg1.0_0037001F`
  (subject), `__substg1.0_0C1A001F` (sender name), `__substg1.0_1000001F` (body),
  `__substg1.0_10090102` (compressed RTF), `__substg1.0_00390040` (submit time).
- Recipients are storages `__recip_version1.0_#00000000`, `#00000001`, … each holding its own
  `__substg1.0_…` streams: `3001` display name, `39FE` SMTP address, `0C15` recipient type
  (1 To, 2 Cc, 3 Bcc).
- Attachments are storages `__attach_version1.0_#00000000`, … with `3707` long file name,
  `3704` short name, `3001` display name, `0E20` size, `3705` attach method.
- `__properties_version1.0` is the property table. It is not needed: scanning the `__substg1.0_`
  names gives the same values and tolerates writers that leave the table short.

Reading it needs no COM, no Outlook and no third-party code — the same ground rule as
`arke_core::office` (own parser, nothing vendor-supplied runs in Arke's process).

## Decision

One new core module, `crates/core/src/mail.rs`, that owns the whole format (CFB reader + MAPI
properties + body conversion), and one new app module, `crates/app/src/explorer_mail.rs`, that
only renders what the core returns. The body is expressed with the existing
`arke_core::office::{Document, Block, Span}` so the renderer that already draws `.docx` text draws
mail bodies too.

Rejected alternatives:

- **The `cfb` crate**: a small dependency, but this repo hand-rolls every container it reads
  (`zip`, `tar`, `7z`, `lopdf`, its own OOXML); a preview needs ~250 lines of CFB, not a crate
  whose API is generic over storages we never touch.
- **Shell preview handler / Outlook COM**: runs vendor code in-process and needs Outlook installed;
  `explorer_office.rs` already documents why Office formats avoid it.
- **Extract attachments or the embedded message**: out of scope (PRD R8). Listing them is enough.
- **Render HTML with a browser**: no web engine in the app, and previews must stay cheap.

## Core API (`arke_core::mail`)

```rust
pub const MAX_FILE: u64 = 50 * 1024 * 1024;   // same cap as office::MAX_FILE

pub struct Message {
    pub subject: String,
    pub from: String,               // "Name <address>", either part may be empty
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub date: Option<std::time::SystemTime>,  // formatted by the app's Shell::format_time
    pub body: Document,             // blocks; `truncated` when caps cut it
    pub attachments: Vec<Attachment>,
}

pub struct Attachment { pub name: String, pub size: Option<u64> }

#[derive(Debug, thiserror::Error)]
pub enum MailError {
    #[error("the file is too large to preview")] TooLarge,
    #[error("not an Outlook message")] NotMessage,
    #[error("the message is damaged")] Malformed,
    #[error("can't read the file: {0}")] Io(#[from] std::io::Error),
}

/// `decode_ansi` decodes 8-bit (PT_STRING8) text with the app's ANSI code page, as text preview
/// and `archive` already do.
pub fn read_message(
    reader: impl Read + Seek,
    decode_ansi: &dyn Fn(&[u8]) -> String,
) -> Result<Message, MailError>;
```

Sections inside `mail.rs`, in file order:

1. **CFB reader** — header (signature, sector shift 9/12, mini sector shift, DIFAT, FAT, mini FAT,
   directory), sector chains with loop/range guards, the mini stream for streams under 4096 bytes,
   and a directory walk that turns storages into path prefixes. Streams are read through a
   `Sectors` helper that caps the bytes it returns.
2. **Properties** — a `Props` map from `(id, type)` to bytes for one storage, with
   `string(id)` (prefers `001F`, falls back to `001E` through `decode_ansi`), `binary(id)`,
   `u32(id)`, `time(id)`.
3. **Body** — `PR_BODY` text, else `PR_RTF_COMPRESSED` (16-byte header with the uncompressed
   length and `MELA` magic; LZFu back-references; a small RTF reader), else `PR_HTML` (tag and
   entity stripper). Every path ends in `text_to_blocks`.
4. **Assembly** — subject, sender, recipients sorted To/Cc by `0C15`, submit time, attachments
   sorted by storage order, then the caps.

Caps, mirroring `office.rs`: `MAX_TEXT` 200 000 chars of body, `MAX_BLOCKS` 800, `MAX_ATTACHMENTS`
50, RTF decompression stops at 16 MiB, one property stream is read up to 8 MiB, CFB chains are
bounded by the file size. Exceeding a cap sets `Document::truncated`; nothing allocates unbounded.

## Encoding

- `001F` strings are UTF-16LE (odd trailing byte dropped).
- `001E` strings and 8-bit bodies go through `decode_ansi`; `PR_INTERNET_CPID` (`3FDE`) is read but
  only used to pick Unicode vs ANSI preference, not to decode — the app decoder is the ANSI code
  page, which is the code page Outlook writes on the same machine.
- RTF `\uN` takes the Unicode code point and skips the declared fallback byte(s); `\'hh` bytes are
  collected and decoded through `decode_ansi`; `\par`, `\line`, `\tab`, `\bullet` and `\emdash`
  map to text; destinations (`\*`, `\fonttbl`, `\colortbl`, `\stylesheet`, `\info`, `\pict`) are
  skipped whole.
- HTML: entities are decoded (`&amp;` … `&#NN;`), `<br>`, `<p>`, `<div>`, `<li>`, `<tr>`,
  `<h1..6>`, `<table>` end a line, `<li>` prefixes `• `, scripts/styles and tags are dropped.

## App integration

| Where | Change |
|---|---|
| `crates/core/src/filetype.rs` | `FileKind::Mail`, table entry `Mail => ["msg"]` |
| `crates/app/src/theme.rs` | `FileKind::Mail => (Icon::FtMail, hue(40.))` |
| `crates/app/src/assets.rs` | `FtMail => "ft-mail"` + `assets/icons/ft-mail.svg` |
| `crates/core/src/format.rs` | `known_type`: `"msg" => "type.mail"` |
| `crates/core/src/dirsize.rs` | `Mail` joins the Documents size category |
| `crates/app/src/explorer_preview.rs` | `load()` dispatch, `PreviewData::Mail`, `PreviewBody::Mail`, pane body, Quick Look body, `scrolls`, `look_backdrop`, `preview_details` |
| `crates/app/src/explorer_mail.rs` (new) | `load_mail`, `MailView`, `mail_body` (pane), `mail_at` (Quick Look), `details_rows` |
| `crates/app/src/main.rs` | `mod explorer_mail;` |
| `crates/app/locales/app.yml`, `crates/core/locales/core.yml` | new keys, all seven languages |

`PreviewData::Mail(arke_core::mail::Message)` → `PreviewBody::Mail(Arc<MailView>)` in `apply`, like
`PreviewData::Document` does at `explorer_preview.rs:2251`.

`load_mail` mirrors `load_office`: remote paths and cloud placeholders skip (`PreviewData::Nothing`,
a server file would have to come down whole), `size > arke_core::mail::MAX_FILE` and parse errors
become `PreviewData::Unreadable(t!("preview.mail_unreadable"))` (logged at debug), and the read
runs on the existing preview thread.

## Rendering

`mail_body` / `mail_at` draw a reading column on the stage, like `office::document_at`:

1. Subject as the sheet's title (`fs_20`, strong). Fallback: the file name without `.msg`.
2. A meta block of label/value rows — From, To, Cc (only when present), Date — labels in
   `text_subtle()`, values selectable text, values wrapping.
3. A hairline, then the body blocks through the existing block renderer. To avoid duplicating it,
   `explorer_office.rs` grows `pub(super) fn blocks_of(blocks: &[Block], large: bool, zoom: f32)`,
   which `document_view` now calls for its `children`; mail calls the same function.
4. Attachments, when any: a small heading and one row per file — kind icon by extension, name,
   size (`format_size`). Nothing is clickable: the card never opens or extracts attachments.

The pane body uses `theme::preview_sheet`; Quick Look uses the sheet-on-stage form and the same
`ScrollHandle` wiring as documents, so the scrollbar, wheel and zoom keys work unchanged.

## Failure modes

- Not a CFB, no `__substg1.0_` streams at all → `NotMessage` → "无法预览" with the type icon.
- A CFB that is a `.doc`/encrypted OOXML renamed to `.msg` → no message properties → `NotMessage`.
- Truncated chains, absurd sizes, loops → `Malformed`, never a panic: every index is checked, every
  chain step is bounded by the sector count.
- A body that is only RTF and fails to decompress → empty body with `preview.mail_no_body` text,
  still showing headers and attachments.

## Tests

`mail.rs` unit tests build their CFB in code (`fixture` module): a v3 file with one FAT sector and a
mini stream, holding a message with a Unicode body, a recipient, an attachment, a compressed RTF
body (LZFu bytes written by hand), an 8-bit body decoded through a stub ANSI decoder, and a
non-CFB blob. Also: a looped FAT chain, a stream larger than its chain, and caps (text, attachments)
behave. App tests follow `tests_quick_look.rs`: a `.msg` written to the fake file system previews as
`PreviewBody::Mail` and the card contains the subject and sender.