# Outlook MSG Preview

> How `arke_core::mail` reads an Outlook `.msg` (a compound file holding MAPI properties) into the
> subject, people, date, body blocks and attachment list a preview shows. Learned from
> `.trellis/tasks/12-15-quicklook-msg-mail/` and the real messages checked on a work machine.

## Scope / Trigger

- Changing `read_message`, `Message`, `Attachment`, `MailError`, the limits (`MAX_FILE`,
  `MAX_ATTACHMENTS`, `MAX_PROP`, `MAX_TEXT`, `MAX_BLOCKS`, `MAX_RTF`), or anything in
  `crates/core/src/mail.rs`.
- Changing how the app renders a message (`crates/app/src/explorer_mail.rs`) or which kind
  `.msg` maps to (`FileKind::Mail`).

## Signatures

```rust
pub const MAX_FILE: u64;          // 50 MiB, checked before and while reading
pub const MAX_ATTACHMENTS: usize; // 50

pub fn read_message(
    reader: impl Read + Seek,
    decode_ansi: &dyn Fn(&[u8]) -> String, // Shell::decode_ansi, the app's ANSI code page
) -> Result<Message, MailError>;

pub struct Message {
    pub subject: String,        // empty when the message has none
    pub from: String,           // "Name <address>", either part may be missing
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub date: Option<SystemTime>,
    pub body: Document,         // blocks + truncated
    pub attachments: Vec<Attachment>,
}
pub struct Attachment { pub name: String, pub size: Option<u64> }

pub enum MailError { TooLarge, NotMessage, Malformed, Io(..) }
```

## Contracts

- **Compound file**: header magic `D0 CF 11 E0 A1 B1 1A E1`; sector size from the header's
  version (512 for v3, 4096 for v4, read as `1 << sector_shift`); FAT, DIFAT chain, mini FAT and
  mini stream are all followed. Directory entries are 128 bytes: name (UTF-16, in 64-byte
  entries), object type, child/right/left ids, start sector, size. At most 4096 entries and
  depth 16; a cycle in the tree, an out-of-range sector or a truncated chain is
  `MailError::Malformed`, never a panic.
- **Property streams**: every property is a stream named `__substg1.0_<id><type>` (ids and types
  in hex). Real Outlook files write the name in **lowercase**
  (`__substg1.0_001f001f`), so lookups compare case-insensitively — comparing against an
  uppercase pattern finds nothing.
- **Strings**: `001F` (Unicode, UTF-16LE) wins; `001E` (8-bit) goes through `decode_ansi`, as the
  text preview and `archive` do, so messages written in the machine's code page read correctly.
  Trailing NULs are trimmed.
- **Sender**: `5D01` (SMTP) first, then `0C1F` with an `SMTP:` prefix dropped. An Exchange-only
  `0C1F` is an X.500 DN (`/O=…/CN=…`); it is shown as stored rather than guessed at. A message
  with no sender properties leaves `from` empty.
- **Date**: `0039` (client submit) then `0E06` (delivery), a `FILETIME` (100 ns ticks since 1601)
  converted through `SystemTime`; out-of-range values are dropped, not clamped.
- **Recipients**: each `__recip_version1.0_#<hex>` storage's `0C15` says the class (1 To, 2 Cc,
  3 Bcc; missing means To). The address is `3001` (display name) plus `39FE` (SMTP) when it
  looks like an address, else `3001` alone; Bcc is not shown. 127-recipient messages exist, so
  the app joins them with `", "` and lets the row wrap.
- **Body**: `1000` (plain text) first, then `1009` (`PR_RTF_COMPRESSED`), then `1013` (HTML).
  Plain text is what Outlook itself writes for reading, so the heavy formats are only parsed when
  it is missing or blank. All three become blocks with the document limits (200k chars, 800
  blocks); `truncated` is set when a property stream was capped (`MAX_PROP`, 8 MiB) or the text
  was cut.
- **RTF**: `1009` is normally a header (uncompressed length, `MELA` magic, CRC) followed by LZFu
  tokens; the back-reference window is bounded. **Real Outlook files also store plain RTF**
  without the header — the stream then starts with `{\rtf` and is used as is. Control words
  `\par`/`\line`/`\tab` become breaks and tabs, `\uN` keeps the character and skips its declared
  `\ucN` fallback, `\'hh` bytes are decoded as one run through `decode_ansi` (multi-byte code
  pages need that), `\*` destinations (fonts, colours, pictures, `\info`) are skipped, `\bullet`
  and the dash/quote symbols become their Unicode characters.
- **HTML**: block tags (`p`, `div`, `blockquote`, `h1`–`h6`, `tr`, `table`) end a line, `<li>`
  adds `• `, `td`/`th` add a tab, `br` a line break; `<style>`/`<script>` contents and comments
  are dropped; common entities (named and numeric) are decoded. Styling, pictures and table
  borders are not rendered.
- **Attachments**: a storage with no name (`3707` long, then `3704` short, then `3001` display)
  is skipped, not invented. That is exactly what real messages hold: 11 of 12 attachment
  storages in one 74 KB sample were inline images with no name property, and only the named one
  should be listed. Names in `3704` may be 8.3 (`image0~1.png`); the long name wins. Sizes come
  from `0E20`. Membership is decided by the storage name, never by a `.dat` stream, so internal
  `__attach_version1.0` storages are not listed as attachments. The list is capped at 50 and
  sorted by the storage's hex instance number, i.e. the message's own order.
- **Errors**: a non-CFB file, a CFB without MAPI properties, a broken FAT and a stream over
  `MAX_PROP` become `MailError` values; the app logs the reason and shows
  `preview.mail_unreadable` (or `preview.mail_too_large`) instead of an empty card. Nothing is
  written, extracted or opened.

## Validation & Error Matrix

| Condition | Result |
| --------- | ------ |
| Not a compound file | `MailError::NotMessage` |
| CFB with no `__substg1.0_*` properties at the root | `MailError::NotMessage` (a `.doc` renamed to `.msg`) |
| FAT/mini FAT chain out of range, cycle, truncated | `MailError::Malformed` |
| File over 50 MiB | `MailError::TooLarge` (checked by size, then again on the read) |
| Body text over 200k chars / 800 blocks | Body cut, `truncated: true` |
| `1009` without `MELA` but starting `{\rtf` | Used as plain RTF |
| Attachment storage without `3707`/`3704`/`3001` | Skipped |
| 60 named attachments | First 50 listed |

## Good/Base/Bad Cases

- Good: a 74 KB Chinese message shows its subject, `黄小敏 Xiaoming Huang <huangxm@czaohong.com>`,
  the date and the plain-text body; its single named inline image is listed with a size.
- Base: a message with only RTF (no `1000`) shows paragraphs, not `{\rtf1 …}` control words; a
  message with no body properties shows `preview.mail_no_body`.
- Bad: matching property streams case-sensitively (digits-only ids work, `0C1A` never does);
  assuming `1009` always starts with `MELA`; treating every `__attach_version1.0_#…` storage as a
  file and listing ten blank rows.

## Tests Required

| Test | Assertion |
| ---- | --------- |
| `mail::tests::reads_a_message` | Subject, sender, To/Cc, date, body and one attachment from a hand-built CFB |
| `mail::tests::plain_text_wins_over_rtf_and_html` | `1000` wins over `1009` and `1013` |
| `mail::tests::reads_a_compressed_rtf_body` / `reads_an_uncompressed_rtf_body` | LZFu and plain-RTF paths both produce text; `\uN` fallback skipped |
| `mail::tests::reads_an_html_body` | Tags become lines, bullets and decoded entities |
| `mail::tests::decodes_an_8_bit_subject` | `001E` through the ANSI decoder |
| `mail::tests::unpacks_back_references` | LZFu back-references expand correctly |
| `mail::tests::rejects_a_file_that_is_not_a_message` | Plain bytes are `NotMessage` |
| `mail::tests::caps_a_long_body` / `lists_at_most_max_attachments` | Limits and `truncated` |

## Wrong vs Correct

**Wrong**: `__substg1.0_0C1A001F` as the lookup key — real files store `__substg1.0_0c1a001f`,
and a case-sensitive prefix match silently finds no sender.

**Correct**: build the key from the id and type in lowercase (or compare case-insensitively).

**Wrong**: requiring the 16-byte `MELA` header before decoding `1009` — a real 74 KB message and
a 171 KB message both stored plain RTF, and a strict header test throws their bodies away.

**Correct**: take a stream starting with `{\rtf` as plain RTF; only treat it as LZFu tokens when
the header is present.

**Wrong**: listing every `__attach_version1.0_#…` storage, naming the nameless ones
"attachment" — inline images without a name become ten blank rows.

**Correct**: only named storages are attachments; anonymous ones belong to the body's HTML.