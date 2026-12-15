# Mail Preview (`.msg`) in the Pane and Quick Look

> How `arke-app` turns `arke_core::mail::Message` into the preview card, and where a new file
> kind has to be registered. Learned from `.trellis/tasks/12-15-quicklook-msg-mail/`.

## Scope / Trigger

- Changing `crates/app/src/explorer_mail.rs` (`MailView`, `load_mail`, `mail_body`, `mail_at`,
  `mail_column`, `details`).
- Changing the `PreviewData::Mail` / `PreviewBody::Mail` arms in `explorer_preview.rs`, or the
  `entry.extension() == "msg"` branch in `load`.
- Changing `FileKind::Mail` anywhere: `filetype.rs`, `format.rs`, `dirsize.rs`, `content.rs`,
  `theme.rs`, `assets.rs`, `ft-mail.svg`, `core.yml`, `app.yml`.

## Signatures

```rust
pub(crate) struct MailView {          // what the preview keeps
    pub(crate) mail: Arc<Message>,
    pub(crate) title: String,         // subject, or the file stem
    pub(crate) date: Option<String>,  // already in the system's zone and format
}

fn load_mail(fs: &dyn Fs, shell: &dyn Shell, path: &Path, entry: &Entry) -> PreviewData;
fn mail_body(view: &MailView, scroll: &ScrollHandle) -> AnyElement;           // pane
fn mail_at(view: &MailView, zoom: Option<f32>, scroll: &ScrollHandle) -> AnyElement; // + Quick Look
fn details(body: &PreviewBody) -> Vec<(String, String)>;                      // pane detail rows
```

## Contracts

- **Kind**: `.msg` alone maps to `FileKind::Mail` (`format.rs` → `type.mail`, `core.yml` all 7
  languages); the list icon is `Icon::FtMail` (`FtMail => "ft-mail"`, `ft-mail.svg`, hue 205),
  the size summary counts it under Documents, and the content index treats it as non-text. The
  list's type column and the preview's fail message are localized; nothing says "Outlook" to a
  locale that hasn't translated it.
- **Load**: `load` checks the extension before the Office branch, keeps `entry.size > MAX_FILE`
  as `PreviewData::Unreadable(preview.mail_too_large)`, reads on the preview thread through
  `fs.open`, and passes `Shell::decode_ansi` for 8-bit properties, exactly as the text preview
  does. A parser error logs at info and shows `preview.mail_unreadable`; a vanished file is
  `Nothing`, like the other kinds.
- **Data flow**: `PreviewData::Mail(MailView)` → `apply` → `PreviewBody::Mail(Arc<MailView>)`,
  so the pane and Quick Look draw the same `Arc`, and a reopened Quick Look reuses it.
- **Card**: subject (fallback: file stem) in strong 20 pt, then `From`, `To`, `Cc`, `Date` rows
  (each only when present), a hairline, the body blocks via `office::blocks_of` (the same block
  renderer as Office documents, so lists, quotes and spacing match), the truncation note when
  the body was cut, and the attachment section. Labels are 56 pt wide, values flex and wrap:
  real messages can carry 100+ recipients.
- **Attachments**: one row per file — kind icon from the extension (14 pt), name, size through
  `format_size` — under `preview.mail_attachments`. Nothing is opened, extracted or written.
- **Surfaces**: the pane wraps the column in `theme::preview_sheet`; Quick Look puts it on a
  sheet the stage's width (max `theme::read_w() * zoom`, 32/24 pt padding, radius 12) and
  scrolls it with `with_preview_scrollbars`, so text zoom grows the sheet and the body font
  together. Both use `theme::s_12` padding in the pane and `theme::s_24` around the stage.
- **Details**: the pane's detail rows add From, Date and the attachment count; To/Cc stay in the
  card so the pane isn't two lists long.
- **i18n**: `preview.mail_from`, `mail_to`, `mail_cc`, `mail_date`, `mail_attachments`,
  `mail_no_body`, `mail_truncated`, `mail_too_large`, `mail_unreadable` in all 7 languages
  (`app.yml`); `type.mail` in `core.yml`. `tests::ui_text_comes_from_locales` fails on a key
  missing from any locale.

## Validation & Error Matrix

| Condition | Result |
| --------- | ------ |
| `.msg` over 50 MiB | `PreviewData::Unreadable(preview.mail_too_large)`, no read |
| Parser error (not CFB, broken FAT, no properties) | `Unreadable(preview.mail_unreadable)`, reason logged |
| File gone between listing and preview | `PreviewData::Nothing` |
| Message without a subject | Card title is the file stem |
| No body properties | `preview.mail_no_body` |
| No attachments | Attachment section omitted |
| Long `To` list | Value wraps in its column; Quick Look's zoom keeps it inside the sheet |

## Good/Base/Bad Cases

- Good: pressing Space on a forwarded Chinese mail shows subject, `Name <address>`, Cc, date,
  the text body and two named PNGs; the same card appears in the pane without a second read.
- Base: a message with no sender properties shows no From row; a truncated body ends with the
  `mail_truncated` note.
- Bad: rendering the body with a one-off text element (spacing and bullets drift from Office
  documents), reading the file twice (pane then Quick Look), or showing raw `{\rtf1 …}` because
  the plain-text property was assumed to exist.

## Tests Required

| Test | Assertion |
| ---- | --------- |
| `mail::tests::reads_a_message` … (core) | Parser contract behind the card |
| `tests::ui_text_comes_from_locales` | Every `preview.mail_*` and `type.mail` key exists in all 7 locales |
| `filetype::tests::every_extension_maps_back_to_its_kind` | `msg` maps to `Mail` |
| Manual | Space on a real `.msg` (pane and Quick Look), a damaged file, and a > 50 MiB file |

## Wrong vs Correct

**Wrong**: adding `msg` to the text/other kinds and letting `load` fall through — the card would
show a big icon and the system type name.

**Correct**: `FileKind::Mail`, its icon/format/count/content entries, and an explicit `load`
branch that returns `PreviewData::Mail`.

**Wrong**: building the Quick Look card separately from the pane's.

**Correct**: one `mail_column`, two callers; only the padding and zoom wrapper differ, so a
change to the card shows up in both surfaces.