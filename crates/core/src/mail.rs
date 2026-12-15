//! Outlook `.msg` previews: the message an OLE compound file (CFB) holds, read by hand — the
//! compound file, the MAPI property streams, the body (plain text, compressed RTF or HTML) and the
//! attachment list. Outlook, COM and shell preview handlers are never involved, so no third-party
//! code runs in Arke's process.
//!
//! Only what a preview shows is read, every stream is capped, and a damaged or hostile file ends in
//! [`MailError`] or a truncated body instead of unbounded memory or time. Attachments are listed,
//! never extracted.

use std::collections::{HashMap, HashSet};
use std::io::{self, Read, Seek, SeekFrom};
use std::time::SystemTime;

use crate::office::{Block, Document, Span};

/// Largest `.msg` previewed, the same cap as an Office document.
pub const MAX_FILE: u64 = 50 * 1024 * 1024;
/// Bytes read from one property stream (body, HTML, compressed RTF).
const MAX_PROP: u64 = 8 * 1024 * 1024;
/// Characters of body text kept.
const MAX_TEXT: usize = 200_000;
/// Blocks kept from a body.
const MAX_BLOCKS: usize = 800;
/// Decompressed bytes kept from a compressed RTF body.
const MAX_RTF: usize = 16 * 1024 * 1024;
/// Attachments listed.
pub const MAX_ATTACHMENTS: usize = 50;
/// Directory entries read from a compound file (a message has a few dozen).
const MAX_ENTRIES: usize = 4096;
/// Depth of the storage tree walked (a message is three levels at most).
const MAX_DEPTH: usize = 16;

// Compound file sector sentinels ([MS-CFB] 2.2).
const SECTOR_FREE: u32 = 0xFFFF_FFFF;
const SECTOR_END: u32 = 0xFFFF_FFFE;
const SECTOR_FAT: u32 = 0xFFFF_FFFD;
const SECTOR_DIFAT: u32 = 0xFFFF_FFFC;
const NO_STREAM: u32 = 0xFFFF_FFFF;
/// Signature every compound file starts with.
const CFB_MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];
/// Property streams are named `__substg1.0_<id><type>`, the ids in hex.
const PROPERTY_STREAM: &str = "__substg1.0_";
/// Recipient and attachment storages, the suffix being the instance number.
const RECIPIENT_STORAGE: &str = "__recip_version1.0_#";
const ATTACHMENT_STORAGE: &str = "__attach_version1.0_#";
/// `MELA`, the magic after the length in a compressed RTF stream ([MS-OXRTFCP] 2.2.1).
const RTF_MAGIC: [u8; 4] = *b"MELA";

// MAPI property ids read ([MS-OXPROPS]).
const P_SUBJECT: u32 = 0x0037;
const P_CLIENT_SUBMIT_TIME: u32 = 0x0039;
const P_BODY: u32 = 0x1000;
const P_RTF_COMPRESSED: u32 = 0x1009;
const P_HTML: u32 = 0x1013;
const P_SENDER_NAME: u32 = 0x0C1A;
const P_SENDER_EMAIL: u32 = 0x0C1F;
const P_SENDER_SMTP: u32 = 0x5D01;
const P_DELIVERY_TIME: u32 = 0x0E06;
const P_RECIPIENT_TYPE: u32 = 0x0C15;
const P_DISPLAY_NAME: u32 = 0x3001;
const P_SMTP_ADDRESS: u32 = 0x39FE;
const P_ATTACH_LONG_NAME: u32 = 0x3707;
const P_ATTACH_SHORT_NAME: u32 = 0x3704;
const P_ATTACH_SIZE: u32 = 0x0E20;

/// Property types ([MS-OXCDATA] 2.11.1).
const T_INT32: u16 = 0x0003;
const T_STRING8: u16 = 0x001E;
const T_UNICODE: u16 = 0x001F;
const T_FILETIME: u16 = 0x0040;
const T_BINARY: u16 = 0x0102;

/// An Outlook message, as a preview shows it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Message {
    /// Subject line, empty when the message has none
    pub subject: String,
    /// `Name <address>`, either part may be missing
    pub from: String,
    /// To recipients, in the message's order
    pub to: Vec<String>,
    /// Cc recipients, in the message's order
    pub cc: Vec<String>,
    /// Sent time, when the message records one
    pub date: Option<SystemTime>,
    /// The body as blocks (empty when the message has none)
    pub body: Document,
    /// Attached files, in the message's order
    pub attachments: Vec<Attachment>,
}

/// One attachment's name and size; the content itself is never read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Attachment {
    /// File name as the message stores it
    pub name: String,
    /// Size in bytes, when the message records it
    pub size: Option<u64>,
}

/// Why a `.msg` can't be previewed.
#[derive(Debug, thiserror::Error)]
pub enum MailError {
    /// Larger than [`MAX_FILE`].
    #[error("the file is too large to preview")]
    TooLarge,
    /// Not a compound file, or one with no message properties (a `.doc` renamed, say).
    #[error("not an Outlook message")]
    NotMessage,
    /// A compound file whose header, chains or streams are broken.
    #[error("the message is damaged")]
    Malformed,
    /// Reading the file failed.
    #[error("can't read the file: {0}")]
    Io(#[from] io::Error),
}

/// Reads an Outlook `.msg`.
///
/// `decode_ansi` decodes 8-bit (`PT_STRING8`) text with the app's ANSI code page, as the text
/// preview and `archive` do; messages written on this machine use that code page.
pub fn read_message(
    mut reader: impl Read + Seek,
    decode_ansi: &dyn Fn(&[u8]) -> String,
) -> Result<Message, MailError> {
    let len = reader.seek(SeekFrom::End(0))?;
    if len > MAX_FILE {
        return Err(MailError::TooLarge);
    }
    reader.seek(SeekFrom::Start(0))?;
    let mut bytes = Vec::with_capacity(len as usize);
    reader
        .take(MAX_FILE.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(MailError::TooLarge);
    }
    let cfb = Cfb::open(bytes)?;
    let props = cfb.props(
        "",
        &[
            P_SUBJECT,
            P_CLIENT_SUBMIT_TIME,
            P_DELIVERY_TIME,
            P_BODY,
            P_RTF_COMPRESSED,
            P_HTML,
            P_SENDER_NAME,
            P_SENDER_EMAIL,
            P_SENDER_SMTP,
        ],
    )?;
    if props.is_empty() && !cfb.is_message() {
        return Err(MailError::NotMessage);
    }
    let subject = props.string(P_SUBJECT, decode_ansi).unwrap_or_default();
    let from = person(
        props.string(P_SENDER_NAME, decode_ansi).as_deref(),
        sender_address(&props, decode_ansi).as_deref(),
    );
    let date = props
        .time(P_CLIENT_SUBMIT_TIME)
        .or_else(|| props.time(P_DELIVERY_TIME));
    let (to, cc) = recipients(&cfb, decode_ansi)?;
    let attachments = attachments(&cfb, decode_ansi)?;
    let body = body(&props, decode_ansi);
    Ok(Message {
        subject,
        from,
        to,
        cc,
        date,
        body,
        attachments,
    })
}

/// The sender's address: the SMTP address first, else the e-mail address with an `SMTP:`
/// prefix dropped.
fn sender_address(props: &Props, decode_ansi: &dyn Fn(&[u8]) -> String) -> Option<String> {
    for id in [P_SENDER_SMTP, P_SENDER_EMAIL] {
        if let Some(address) = props.string(id, decode_ansi) {
            let address = address.trim();
            if !address.is_empty() {
                return Some(strip_address_type(address));
            }
        }
    }
    None
}

/// `SMTP:user@example.com` → `user@example.com`.
fn strip_address_type(address: &str) -> String {
    match address.split_once(':') {
        Some((prefix, rest)) if prefix.eq_ignore_ascii_case("SMTP") => rest.to_owned(),
        _ => address.to_owned(),
    }
}

/// `Name <address>`, or whichever part exists.
fn person(name: Option<&str>, address: Option<&str>) -> String {
    let name = name.unwrap_or_default().trim();
    let address = address.unwrap_or_default().trim();
    match (name.is_empty(), address.is_empty()) {
        (false, false) if name.eq_ignore_ascii_case(address) => name.to_owned(),
        (false, false) => format!("{name} <{address}>"),
        (false, true) => name.to_owned(),
        (true, _) => address.to_owned(),
    }
}

/// To and Cc recipients from the `__recip_version1.0_#*` storages, in instance order.
fn recipients(
    cfb: &Cfb,
    decode_ansi: &dyn Fn(&[u8]) -> String,
) -> Result<(Vec<String>, Vec<String>), MailError> {
    let mut found: Vec<(u32, u32, String)> = Vec::new();
    for (name, _) in cfb.children("") {
        let Some(suffix) = name.strip_prefix(RECIPIENT_STORAGE) else {
            continue;
        };
        let Ok(order) = u32::from_str_radix(suffix, 16) else {
            continue;
        };
        let prefix = format!("{name}/");
        let props = cfb.props(&prefix, &[P_DISPLAY_NAME, P_SMTP_ADDRESS, P_RECIPIENT_TYPE])?;
        let address = props.string(P_SMTP_ADDRESS, decode_ansi);
        let display = props.string(P_DISPLAY_NAME, decode_ansi);
        let who = person(display.as_deref(), address.as_deref());
        if who.is_empty() {
            continue;
        }
        let kind = props.number(P_RECIPIENT_TYPE).unwrap_or(1);
        found.push((order, kind, who));
    }
    found.sort_by_key(|(order, _, _)| *order);
    let mut to = Vec::new();
    let mut cc = Vec::new();
    for (_, kind, who) in found {
        if kind == 2 {
            cc.push(who);
        } else {
            to.push(who);
        }
    }
    Ok((to, cc))
}

/// Attachments from the `__attach_version1.0_#*` storages, in instance order.
fn attachments(
    cfb: &Cfb,
    decode_ansi: &dyn Fn(&[u8]) -> String,
) -> Result<Vec<Attachment>, MailError> {
    let mut found: Vec<(u32, Attachment)> = Vec::new();
    for (name, _) in cfb.children("") {
        let Some(suffix) = name.strip_prefix(ATTACHMENT_STORAGE) else {
            continue;
        };
        let Ok(order) = u32::from_str_radix(suffix, 16) else {
            continue;
        };
        if found.len() >= MAX_ATTACHMENTS {
            break;
        }
        let prefix = format!("{name}/");
        let props = cfb.props(
            &prefix,
            &[
                P_ATTACH_LONG_NAME,
                P_ATTACH_SHORT_NAME,
                P_DISPLAY_NAME,
                P_ATTACH_SIZE,
            ],
        )?;
        let file_name = [P_ATTACH_LONG_NAME, P_ATTACH_SHORT_NAME, P_DISPLAY_NAME]
            .iter()
            .find_map(|id| props.string(*id, decode_ansi))
            .unwrap_or_default();
        let file_name = file_name.trim();
        if file_name.is_empty() {
            continue;
        }
        let size = props.number(P_ATTACH_SIZE).map(u64::from);
        found.push((
            order,
            Attachment {
                name: file_name.to_owned(),
                size,
            },
        ));
    }
    found.sort_by_key(|(order, _)| *order);
    found.truncate(MAX_ATTACHMENTS);
    Ok(found
        .into_iter()
        .map(|(_, attachment)| attachment)
        .collect())
}

/// The body: plain text first, then compressed RTF, then HTML.
fn body(props: &Props, decode_ansi: &dyn Fn(&[u8]) -> String) -> Document {
    if let Some(text) = props.string(P_BODY, decode_ansi)
        && !text.trim().is_empty()
    {
        return text_to_blocks(&text, props.capped);
    }
    if let Some(rtf) = props.binary(P_RTF_COMPRESSED) {
        let unpacked = rtf_unpack(rtf);
        let text = rtf_text(&unpacked, decode_ansi);
        if !text.trim().is_empty() {
            return text_to_blocks(&text, props.capped);
        }
    }
    if let Some(html) = props.binary(P_HTML) {
        let text = html_text(html, decode_ansi);
        if !text.trim().is_empty() {
            return text_to_blocks(&text, props.capped);
        }
    }
    Document {
        blocks: Vec::new(),
        truncated: props.capped,
    }
}

/// Body text as blocks: one paragraph per line, a blank line for a gap.
fn text_to_blocks(text: &str, capped: bool) -> Document {
    let mut blocks = Vec::new();
    let mut chars = 0_usize;
    let mut full = capped;
    for raw in text.split('\n') {
        let line = raw.trim_end_matches('\r').replace('\t', "    ");
        if line.trim().is_empty() {
            if matches!(blocks.last(), Some(Block::Paragraph(spans)) if spans.is_empty()) {
                continue;
            }
            blocks.push(Block::Paragraph(Vec::new()));
        } else {
            chars = chars.saturating_add(line.chars().count());
            blocks.push(Block::Paragraph(vec![Span {
                text: line,
                bold: false,
                italic: false,
            }]));
        }
        if chars >= MAX_TEXT || blocks.len() >= MAX_BLOCKS {
            full = true;
            break;
        }
    }
    while matches!(blocks.last(), Some(Block::Paragraph(spans)) if spans.is_empty()) {
        blocks.pop();
    }
    Document {
        blocks,
        truncated: full,
    }
}

// ───────────────────────── Compressed RTF ─────────────────────────

/// Unpacks a `PR_RTF_COMPRESSED` stream: a header with the uncompressed length and the `MELA`
/// magic, then LZFu tokens ([MS-OXRTFCP] 2.2.1).
fn rtf_unpack(data: &[u8]) -> Vec<u8> {
    // Some writers store the RTF uncompressed; a preview can take it as is.
    if data.starts_with(b"{\\rtf") {
        return data.to_vec();
    }
    let (length, body) = match data.get(4..8) {
        Some(magic) if magic == RTF_MAGIC => (le32(data, 0).unwrap_or(0) as usize, data.get(16..)),
        // A stream without the header: treat it as tokens, bounded by the cap.
        _ => (MAX_RTF, Some(data)),
    };
    let Some(tokens) = body else {
        return Vec::new();
    };
    let limit = length.clamp(1, MAX_RTF);
    let mut out: Vec<u8> = Vec::with_capacity(limit.min(64 * 1024));
    let mut at = 0_usize;
    while at < tokens.len() && out.len() < limit {
        let Some(&flags) = tokens.get(at) else {
            break;
        };
        at += 1;
        for bit in 0..8 {
            if at >= tokens.len() || out.len() >= limit {
                break;
            }
            if flags & (1 << bit) != 0 {
                if let Some(&byte) = tokens.get(at) {
                    out.push(byte);
                }
                at += 1;
            } else {
                let (Some(&first), Some(&second)) = (tokens.get(at), tokens.get(at + 1)) else {
                    break;
                };
                at += 2;
                let count = usize::from(first & 0x0F) + 2;
                let offset = (usize::from(first & 0xF0) << 4) | usize::from(second);
                if offset == 0 || offset > out.len() {
                    break;
                }
                for _ in 0..count {
                    let byte = out[out.len() - offset];
                    out.push(byte);
                }
            }
        }
    }
    out
}

/// The text of an RTF document: `\par`/`\line` become line breaks, `\uN` keeps the Unicode
/// character and skips its fallback, `\'hh` bytes are decoded together, and destinations a preview
/// never shows (fonts, colours, pictures, metadata) are skipped.
#[allow(clippy::too_many_lines, reason = "one pass over the RTF tokens")]
fn rtf_text(bytes: &[u8], decode_ansi: &dyn Fn(&[u8]) -> String) -> String {
    let mut out = String::new();
    let mut groups: Vec<bool> = Vec::new();
    let mut skip = false;
    let mut skip_group = false;
    let mut fallback_chars = 0_usize;
    let mut fallback_bytes = 1_usize;
    let mut hex: Vec<u8> = Vec::new();
    let mut at = 0_usize;
    while at < bytes.len() {
        let Some(&byte) = bytes.get(at) else {
            break;
        };
        match byte {
            b'{' => {
                groups.push(skip);
                if skip_group {
                    skip = true;
                    skip_group = false;
                }
                at += 1;
            }
            b'}' => {
                flush_hex(&mut hex, &mut out, decode_ansi);
                skip = groups.pop().unwrap_or(false);
                at += 1;
            }
            b'\\' => {
                let Some(&next) = bytes.get(at + 1) else {
                    break;
                };
                if next == b'\'' {
                    let (Some(&high), Some(&low)) = (bytes.get(at + 2), bytes.get(at + 3)) else {
                        break;
                    };
                    if fallback_chars > 0 {
                        fallback_chars -= 1;
                    } else if !skip
                        && let (Some(high), Some(low)) = (hex_digit(high), hex_digit(low))
                    {
                        hex.push(high * 16 + low);
                    }
                    at += 4;
                } else if next.is_ascii_alphabetic() {
                    let start = at + 1;
                    let mut end = start;
                    while matches!(bytes.get(end), Some(b) if b.is_ascii_alphabetic()) {
                        end += 1;
                    }
                    let word = &bytes[start..end];
                    let mut number: Option<i64> = None;
                    let mut cursor = end;
                    if matches!(bytes.get(cursor), Some(b) if *b == b'-' || b.is_ascii_digit()) {
                        let from = cursor;
                        while matches!(bytes.get(cursor), Some(b) if *b == b'-' || b.is_ascii_digit())
                        {
                            cursor += 1;
                        }
                        number = std::str::from_utf8(&bytes[from..cursor])
                            .ok()
                            .and_then(|value| value.parse().ok());
                    }
                    if bytes.get(cursor) == Some(&b' ') {
                        cursor += 1;
                    }
                    at = cursor;
                    let word = word.to_ascii_lowercase();
                    if skip_group {
                        skip = true;
                        skip_group = false;
                        continue;
                    }
                    match word.as_slice() {
                        b"par" | b"line" | b"sect" | b"page" => {
                            flush_hex(&mut hex, &mut out, decode_ansi);
                            out.push('\n');
                        }
                        b"tab" => {
                            flush_hex(&mut hex, &mut out, decode_ansi);
                            out.push('\t');
                        }
                        b"uc" => {
                            fallback_bytes =
                                usize::try_from(number.unwrap_or(1).max(0)).unwrap_or(1);
                        }
                        b"u" => {
                            flush_hex(&mut hex, &mut out, decode_ansi);
                            if let Some(number) = number {
                                let code = if number < 0 { number + 65_536 } else { number };
                                if let Some(ch) = char::from_u32(u32::try_from(code).unwrap_or(0))
                                    .filter(|_| !skip)
                                {
                                    out.push(ch);
                                }
                            }
                            fallback_chars = fallback_bytes;
                        }
                        // Destinations a preview doesn't show keep their text out.
                        b"fonttbl"
                        | b"colortbl"
                        | b"stylesheet"
                        | b"info"
                        | b"pict"
                        | b"object"
                        | b"header"
                        | b"footer"
                        | b"fldinst"
                        | b"themedata"
                        | b"colorschememapping"
                        | b"datastore"
                        | b"latentstyles" => skip = true,
                        b"bullet" => push_char(&mut out, skip, '\u{2022}', &mut hex, decode_ansi),
                        b"emdash" => push_char(&mut out, skip, '\u{2014}', &mut hex, decode_ansi),
                        b"endash" => push_char(&mut out, skip, '\u{2013}', &mut hex, decode_ansi),
                        b"lquote" => push_char(&mut out, skip, '\u{2018}', &mut hex, decode_ansi),
                        b"rquote" => push_char(&mut out, skip, '\u{2019}', &mut hex, decode_ansi),
                        b"ldblquote" => {
                            push_char(&mut out, skip, '\u{201C}', &mut hex, decode_ansi);
                        }
                        b"rdblquote" => {
                            push_char(&mut out, skip, '\u{201D}', &mut hex, decode_ansi);
                        }
                        b"bin" => {
                            let skip = usize::try_from(number.unwrap_or(0).max(0)).unwrap_or(0);
                            at = at.saturating_add(skip);
                        }
                        _ => {}
                    }
                } else {
                    let symbol = next;
                    at += 2;
                    match symbol {
                        b'*' => skip_group = true,
                        b'\\' | b'{' | b'}' => {
                            flush_hex(&mut hex, &mut out, decode_ansi);
                            if !skip {
                                out.push(char::from(symbol));
                            }
                        }
                        b'~' => {
                            flush_hex(&mut hex, &mut out, decode_ansi);
                            if !skip {
                                out.push('\u{a0}');
                            }
                        }
                        // Optional and non-breaking hyphens are invisible, like any other unknown symbol.
                        _ => {}
                    }
                }
            }
            b'\r' | b'\n' => at += 1,
            _ => {
                flush_hex(&mut hex, &mut out, decode_ansi);
                if fallback_chars > 0 {
                    fallback_chars -= 1;
                } else if !skip {
                    out.push(char::from(byte));
                }
                at += 1;
            }
        }
    }
    flush_hex(&mut hex, &mut out, decode_ansi);
    collapse_lines(&out)
}

/// Pushes one character, after decoding any pending `\'hh` bytes.
fn push_char(
    out: &mut String,
    skip: bool,
    ch: char,
    hex: &mut Vec<u8>,
    decode_ansi: &dyn Fn(&[u8]) -> String,
) {
    flush_hex(hex, out, decode_ansi);
    if !skip {
        out.push(ch);
    }
}

/// Decodes pending `\'hh` bytes as one run (multi-byte code pages need that) into the text.
fn flush_hex(hex: &mut Vec<u8>, out: &mut String, decode_ansi: &dyn Fn(&[u8]) -> String) {
    if hex.is_empty() {
        return;
    }
    out.push_str(&decode_ansi(hex));
    hex.clear();
}

const fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

// ───────────────────────── HTML ─────────────────────────

/// The text of an HTML body: block tags end a line, list items get a bullet, scripts and styles are
/// dropped, entities are decoded.
fn html_text(bytes: &[u8], decode_ansi: &dyn Fn(&[u8]) -> String) -> String {
    let text = match std::str::from_utf8(bytes) {
        Ok(text) => text.to_owned(),
        Err(_) => decode_ansi(bytes),
    };
    let mut out = String::new();
    let mut at = 0_usize;
    while at < text.len() {
        let Some(ch) = text[at..].chars().next() else {
            break;
        };
        at += ch.len_utf8();
        match ch {
            '<' => {
                let start = at;
                let mut end = at;
                while end < text.len() {
                    let Some(next) = text[end..].chars().next() else {
                        break;
                    };
                    if next == '>' {
                        break;
                    }
                    end += next.len_utf8();
                }
                let tag = text.get(start..end).unwrap_or_default();
                at = end.saturating_add(1);
                let closing = tag.starts_with('/');
                let name = tag
                    .trim_start_matches('/')
                    .split(|c: char| c.is_whitespace() || c == '/')
                    .next()
                    .unwrap_or_default()
                    .to_ascii_lowercase();
                match name.as_str() {
                    "br" => out.push('\n'),
                    "p" | "div" | "blockquote" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                        break_line(&mut out, true);
                    }
                    "tr" | "table" => break_line(&mut out, false),
                    // An opening item breaks the line and gets a bullet; a closing one adds
                    // nothing, since the next opening item breaks the line anyway.
                    "li" if !closing => {
                        break_line(&mut out, false);
                        out.push('\u{2022}');
                        out.push(' ');
                    }
                    "td" | "th" if !closing => {
                        if !out.is_empty() && !out.ends_with('\n') && !out.ends_with('\t') {
                            out.push('\t');
                        }
                    }
                    "script" | "style" => {
                        let close = format!("</{name}");
                        if let Some(found) = text[at..].to_ascii_lowercase().find(&close) {
                            at = at.saturating_add(found);
                            if let Some(more) = text[at..].find('>') {
                                at = at.saturating_add(more).saturating_add(1);
                            }
                        } else {
                            at = text.len();
                        }
                    }
                    _ => {}
                }
            }
            '&' => {
                let start = at;
                let mut end = at;
                while end < text.len() && end - start < 10 {
                    let Some(next) = text[end..].chars().next() else {
                        break;
                    };
                    if next == ';' {
                        break;
                    }
                    end += next.len_utf8();
                }
                let entity = text.get(start..end).unwrap_or_default();
                if text.get(end..).is_some_and(|rest| rest.starts_with(';')) {
                    at = end.saturating_add(1);
                    if let Some(decoded) = entity_char(entity) {
                        out.push(decoded);
                    } else {
                        out.push('&');
                        out.push_str(entity);
                        out.push(';');
                    }
                } else {
                    out.push('&');
                }
            }
            '\r' => {}
            other => out.push(other),
        }
    }
    collapse_lines(&out)
}

/// Ends the current line; `blank` leaves an empty line (a paragraph break) after it.
fn break_line(out: &mut String, blank: bool) {
    if out.is_empty() {
        return;
    }
    if !out.ends_with('\n') {
        out.push('\n');
    }
    if blank && !out.ends_with("\n\n") {
        out.push('\n');
    }
}

/// One HTML entity's character, numeric or the common named ones.
fn entity_char(entity: &str) -> Option<char> {
    if let Some(number) = entity.strip_prefix('#') {
        let code = match number.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => number.parse().ok()?,
        };
        return char::from_u32(code);
    }
    Some(match entity.to_ascii_lowercase().as_str() {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        "ndash" => '\u{2013}',
        "mdash" => '\u{2014}',
        "hellip" => '\u{2026}',
        "copy" => '\u{a9}',
        "reg" => '\u{ae}',
        _ => return None,
    })
}

/// At most one blank line in a row, and none at either end.
fn collapse_lines(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut blanks = 0_usize;
    for line in text.split('\n') {
        let line = line.trim_end();
        if line.is_empty() {
            blanks += 1;
            if blanks > 1 {
                continue;
            }
        } else {
            blanks = 0;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
    }
    out.trim().to_owned()
}

// ───────────────────────── Compound file ─────────────────────────

/// One directory entry.
struct CfbEntry {
    /// Object type: 0 unused, 1 storage, 2 stream, 5 root
    kind: u8,
    /// Name, original case
    name: String,
    left: u32,
    right: u32,
    child: u32,
    /// First sector of the stream
    start: u32,
    /// Stream length in bytes
    size: u64,
}

impl CfbEntry {
    fn parse(bytes: &[u8]) -> Result<Self, MailError> {
        let kind = *bytes.get(66).ok_or(MailError::Malformed)?;
        let units: Vec<u16> = (0..32)
            .filter_map(|i| le16(bytes, i * 2).ok())
            .take_while(|unit| *unit != 0)
            .collect();
        Ok(Self {
            kind,
            name: String::from_utf16_lossy(&units),
            left: le32(bytes, 68)?,
            right: le32(bytes, 72)?,
            child: le32(bytes, 76)?,
            start: le32(bytes, 116)?,
            size: le64(bytes, 120)?,
        })
    }
}

/// A compound file's sectors, FAT chains and directory, read from memory.
struct Cfb {
    data: Vec<u8>,
    sector: usize,
    mini: usize,
    cutoff: usize,
    fat: Vec<u32>,
    mini_fat: Vec<u32>,
    entries: Vec<CfbEntry>,
    /// Lowercase path (`storage/stream`) to entry index
    paths: Vec<(String, usize)>,
    /// The root entry's stream, which holds the mini stream's sectors
    mini_stream: Vec<u8>,
}

impl Cfb {
    fn open(data: Vec<u8>) -> Result<Self, MailError> {
        if data.get(..8) != Some(&CFB_MAGIC[..]) {
            return Err(MailError::NotMessage);
        }
        let sector_shift = le16(&data, 30)?;
        let sector = match sector_shift {
            9 => 512,
            12 => 4096,
            _ => return Err(MailError::Malformed),
        };
        let mini_shift = le16(&data, 32)?;
        let mini = 1_usize
            .checked_shl(u32::from(mini_shift))
            .ok_or(MailError::Malformed)?;
        // The spec allows 64 for mini sectors; anything else isn't a file we can walk.
        if mini != 64 {
            return Err(MailError::Malformed);
        }
        let capacity = data.len() / sector;
        let fat_count = usize::try_from(le32(&data, 44)?).unwrap_or(usize::MAX);
        if fat_count == 0 || fat_count > capacity {
            return Err(MailError::Malformed);
        }
        let dir_start = le32(&data, 48)?;
        let cutoff = usize::try_from(le32(&data, 56)?).unwrap_or(0);
        let mini_fat_start = le32(&data, 60)?;
        let mini_fat_count = usize::try_from(le32(&data, 64)?).unwrap_or(0);
        let difat_start = le32(&data, 68)?;
        let difat_count = usize::try_from(le32(&data, 72)?).unwrap_or(0);
        if mini_fat_count > capacity || difat_count > capacity {
            return Err(MailError::Malformed);
        }
        let difat = difat_sectors(&data, sector, fat_count, difat_start, difat_count)?;
        let mut fat: Vec<u32> = Vec::with_capacity(fat_count.saturating_mul(sector / 4));
        for sid in difat.iter().take(fat_count) {
            let bytes = sector_at(&data, sector, *sid)?;
            for at in (0..sector).step_by(4) {
                fat.push(le32(bytes, at)?);
            }
        }
        if fat.is_empty() {
            return Err(MailError::Malformed);
        }
        let dir_sectors = chain(&fat, dir_start, capacity)?;
        let mut entries = Vec::new();
        'outer: for sid in dir_sectors {
            let bytes = sector_at(&data, sector, sid)?;
            for chunk in bytes.as_chunks::<128>().0 {
                entries.push(CfbEntry::parse(chunk)?);
                if entries.len() >= MAX_ENTRIES {
                    break 'outer;
                }
            }
        }
        if entries.first().is_none_or(|root| root.kind != 5) {
            return Err(MailError::Malformed);
        }
        let mut mini_fat: Vec<u32> = Vec::new();
        if mini_fat_start != SECTOR_FREE && mini_fat_start != SECTOR_END {
            let sectors = chain(&fat, mini_fat_start, capacity)?;
            mini_fat.reserve(sectors.len().saturating_mul(sector / 4));
            for sid in sectors {
                let bytes = sector_at(&data, sector, sid)?;
                for at in (0..sector).step_by(4) {
                    mini_fat.push(le32(bytes, at)?);
                }
            }
        }
        let mut cfb = Self {
            sector,
            mini,
            cutoff,
            fat,
            mini_fat,
            entries,
            paths: Vec::new(),
            mini_stream: Vec::new(),
            data,
        };
        let root_start = cfb.entries.first().map_or(SECTOR_END, |root| root.start);
        let root_size = cfb.entries.first().map_or(0, |root| root.size);
        if root_start != SECTOR_END && root_start != SECTOR_FREE && root_size > 0 {
            let mini_stream = cfb.read_fat_stream(root_start, root_size, MAX_FILE as usize)?;
            cfb.mini_stream = mini_stream.0;
        }
        cfb.walk();
        Ok(cfb)
    }

    /// Collects every stream's path, depth first, from the storage tree.
    fn walk(&mut self) {
        let mut paths = Vec::new();
        let mut seen = HashSet::new();
        let root_child = self.entries.first().map_or(NO_STREAM, |root| root.child);
        self.walk_node(root_child, "", 0, &mut paths, &mut seen);
        self.paths = paths;
    }

    fn walk_node(
        &self,
        id: u32,
        prefix: &str,
        depth: usize,
        out: &mut Vec<(String, usize)>,
        seen: &mut HashSet<u32>,
    ) {
        if id == NO_STREAM || depth > MAX_DEPTH || !seen.insert(id) {
            return;
        }
        let Some(entry) = self.entries.get(id as usize) else {
            return;
        };
        let path = format!("{prefix}{}", entry.name.to_ascii_lowercase());
        out.push((path.clone(), id as usize));
        if entry.kind == 1 || entry.kind == 5 {
            self.walk_node(entry.child, &format!("{path}/"), depth + 1, out, seen);
        }
        self.walk_node(entry.left, prefix, depth, out, seen);
        self.walk_node(entry.right, prefix, depth, out, seen);
    }

    /// Streams directly inside a storage (no nested path), in name order. Names are the lowercase
    /// paths (storage lookups use the same form).
    fn children(&self, prefix: &str) -> Vec<(String, usize)> {
        let mut out: Vec<(String, usize)> = self
            .paths
            .iter()
            .filter_map(|(path, index)| {
                let rest = path.strip_prefix(prefix)?;
                (!rest.is_empty() && !rest.contains('/')).then(|| (rest.to_owned(), *index))
            })
            .collect();
        out.sort_by(|left, right| left.0.cmp(&right.0));
        out
    }

    /// Whether the root holds the property table every Outlook message writes, which also accepts
    /// a message with no properties worth previewing.
    fn is_message(&self) -> bool {
        self.paths
            .iter()
            .any(|(path, _)| path == "__properties_version1.0")
    }

    /// The properties of one storage, reading only the ids asked for.
    fn props(&self, prefix: &str, wanted: &[u32]) -> Result<Props, MailError> {
        let head = format!("{prefix}{PROPERTY_STREAM}");
        let mut map: HashMap<(u32, u16), Vec<u8>> = HashMap::new();
        let mut capped = false;
        for (path, index) in &self.paths {
            let Some(rest) = path.strip_prefix(&head) else {
                continue;
            };
            if rest.len() != 8 || rest.contains('/') {
                continue;
            }
            let (Ok(id), Ok(kind)) = (
                u32::from_str_radix(&rest[..4], 16),
                u16::from_str_radix(&rest[4..], 16),
            ) else {
                continue;
            };
            if !wanted.contains(&id) {
                continue;
            }
            let (bytes, cut) = self.read(*index, MAX_PROP as usize)?;
            capped |= cut;
            map.insert((id, kind), bytes);
        }
        Ok(Props { map, capped })
    }

    /// A stream's bytes, up to `cap`, and whether the cap cut it.
    fn read(&self, index: usize, cap: usize) -> Result<(Vec<u8>, bool), MailError> {
        let Some(entry) = self.entries.get(index) else {
            return Err(MailError::Malformed);
        };
        let size = usize::try_from(entry.size).unwrap_or(usize::MAX);
        let (bytes, cut) = if size < self.cutoff {
            self.read_mini_stream(entry.start, entry.size, cap)?
        } else {
            self.read_fat_stream(entry.start, entry.size, cap)?
        };
        Ok((bytes, cut || size > cap))
    }

    fn read_fat_stream(
        &self,
        start: u32,
        size: u64,
        cap: usize,
    ) -> Result<(Vec<u8>, bool), MailError> {
        let size = usize::try_from(size).unwrap_or(usize::MAX);
        let take = size.min(cap);
        let sectors = chain(&self.fat, start, self.data.len() / self.sector)?;
        let mut out = Vec::with_capacity(take.min(self.sector.saturating_mul(sectors.len())));
        for sid in sectors {
            if out.len() >= take {
                break;
            }
            let bytes = sector_at(&self.data, self.sector, sid)?;
            let room = take.saturating_sub(out.len());
            out.extend_from_slice(bytes.get(..room).unwrap_or(bytes));
        }
        out.truncate(take);
        Ok((out, size > take))
    }

    fn read_mini_stream(
        &self,
        start: u32,
        size: u64,
        cap: usize,
    ) -> Result<(Vec<u8>, bool), MailError> {
        let size = usize::try_from(size).unwrap_or(usize::MAX);
        let take = size.min(cap);
        let sectors = chain(
            &self.mini_fat,
            start,
            self.mini_stream.len() / self.mini.max(1),
        )?;
        let mut out = Vec::with_capacity(take);
        for sid in sectors {
            if out.len() >= take {
                break;
            }
            let at = usize::try_from(sid)
                .unwrap_or(usize::MAX)
                .saturating_mul(self.mini);
            let bytes = self
                .mini_stream
                .get(at..at.saturating_add(self.mini))
                .ok_or(MailError::Malformed)?;
            let room = take.saturating_sub(out.len());
            out.extend_from_slice(bytes.get(..room).unwrap_or(bytes));
        }
        out.truncate(take);
        Ok((out, size > take))
    }
}

/// One storage's properties, by id and type.
struct Props {
    map: HashMap<(u32, u16), Vec<u8>>,
    /// A stream was longer than [`MAX_PROP`], so the body may be cut
    capped: bool,
}

impl Props {
    fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    fn binary(&self, id: u32) -> Option<&[u8]> {
        self.map.get(&(id, T_BINARY)).map(Vec::as_slice)
    }

    fn number(&self, id: u32) -> Option<u32> {
        let bytes = self.map.get(&(id, T_INT32))?;
        le32(bytes, 0).ok()
    }

    fn time(&self, id: u32) -> Option<SystemTime> {
        let bytes = self.map.get(&(id, T_FILETIME))?;
        let ticks = le64(bytes, 0).ok()?;
        crate::time::system_time_from_filetime(ticks)
    }

    /// A string property: Unicode when the message has one, else the 8-bit form through the app's
    /// ANSI decoder.
    fn string(&self, id: u32, decode_ansi: &dyn Fn(&[u8]) -> String) -> Option<String> {
        if let Some(bytes) = self.map.get(&(id, T_UNICODE)) {
            let units: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|pair| u16::from_le_bytes(*pair))
                .collect();
            return Some(trim_nul(&String::from_utf16_lossy(&units)));
        }
        let bytes = self.map.get(&(id, T_STRING8))?;
        Some(trim_nul(&decode_ansi(bytes)))
    }
}

fn trim_nul(text: &str) -> String {
    text.trim_end_matches('\0').to_owned()
}

/// All FAT sector ids: the 109 in the header, then the DIFAT chain.
fn difat_sectors(
    data: &[u8],
    sector: usize,
    fat_count: usize,
    start: u32,
    count: usize,
) -> Result<Vec<u32>, MailError> {
    let mut difat = Vec::with_capacity(fat_count.min(1024));
    for index in 0..109 {
        let sid = le32(data, 76 + index * 4)?;
        if sid != SECTOR_FREE && sid != SECTOR_END {
            difat.push(sid);
        }
    }
    let mut next = start;
    let mut walked = 0_usize;
    let per = sector / 4 - 1;
    while next != SECTOR_END && next != SECTOR_FREE {
        if walked > count.saturating_add(1) {
            return Err(MailError::Malformed);
        }
        let bytes = sector_at(data, sector, next)?;
        for index in 0..per {
            let sid = le32(bytes, index * 4)?;
            if sid != SECTOR_FREE && sid != SECTOR_END {
                difat.push(sid);
            }
        }
        next = le32(bytes, per * 4)?;
        walked += 1;
    }
    difat.truncate(fat_count);
    Ok(difat)
}

/// One sector's bytes; a file shorter than its sectors promise is damaged.
fn sector_at(data: &[u8], sector: usize, id: u32) -> Result<&[u8], MailError> {
    let at = usize::try_from(id)
        .unwrap_or(usize::MAX)
        .saturating_add(1)
        .saturating_mul(sector);
    let bytes = data
        .get(at..at.saturating_add(sector))
        .ok_or(MailError::Malformed)?;
    Ok(bytes)
}

/// The sectors of one chain, with loops and out-of-range links rejected.
fn chain(table: &[u32], start: u32, capacity: usize) -> Result<Vec<u32>, MailError> {
    if start == SECTOR_END || start == SECTOR_FREE {
        return Ok(Vec::new());
    }
    let mut ids: Vec<u32> = Vec::new();
    let mut seen: HashSet<u32> = HashSet::new();
    let mut current = start;
    while current != SECTOR_END {
        if ids.len() >= capacity || current == SECTOR_FAT || current == SECTOR_DIFAT {
            return Err(MailError::Malformed);
        }
        let next = table
            .get(usize::try_from(current).unwrap_or(usize::MAX))
            .copied()
            .ok_or(MailError::Malformed)?;
        if !seen.insert(current) {
            return Err(MailError::Malformed);
        }
        ids.push(current);
        current = next;
    }
    Ok(ids)
}

fn le16(data: &[u8], at: usize) -> Result<u16, MailError> {
    let bytes: [u8; 2] = data
        .get(at..at.saturating_add(2))
        .and_then(|slice| slice.try_into().ok())
        .ok_or(MailError::Malformed)?;
    Ok(u16::from_le_bytes(bytes))
}

fn le32(data: &[u8], at: usize) -> Result<u32, MailError> {
    let bytes: [u8; 4] = data
        .get(at..at.saturating_add(4))
        .and_then(|slice| slice.try_into().ok())
        .ok_or(MailError::Malformed)?;
    Ok(u32::from_le_bytes(bytes))
}

fn le64(data: &[u8], at: usize) -> Result<u64, MailError> {
    let bytes: [u8; 8] = data
        .get(at..at.saturating_add(8))
        .and_then(|slice| slice.try_into().ok())
        .ok_or(MailError::Malformed)?;
    Ok(u64::from_le_bytes(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    // ── Fixtures: a compound file written by hand ──

    /// One stream or storage of a fixture.
    struct Node {
        name: String,
        /// `Some` for a stream, `None` for a storage
        data: Option<Vec<u8>>,
        children: Vec<Self>,
    }

    fn stream(name: &str, data: Vec<u8>) -> Node {
        Node {
            name: name.to_owned(),
            data: Some(data),
            children: Vec::new(),
        }
    }

    fn storage(name: &str, children: Vec<Node>) -> Node {
        Node {
            name: name.to_owned(),
            data: None,
            children,
        }
    }

    fn prop(id: u32, kind: u16, data: Vec<u8>) -> Node {
        stream(&format!("__substg1.0_{id:04X}{kind:04X}"), data)
    }

    fn text(value: &str) -> Vec<u8> {
        let mut units: Vec<u8> = value
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect::<Vec<u8>>();
        units.extend_from_slice(&[0, 0]);
        units
    }

    struct Entry {
        name: String,
        kind: u8,
        data: Vec<u8>,
        child: u32,
        right: u32,
        start: u32,
        size: u64,
    }

    /// Adds a node and its subtree, returning its directory entry index.
    fn add_node(node: Node, entries: &mut Vec<Entry>) -> u32 {
        let index = entries.len() as u32;
        let kind = if node.data.is_some() { 2 } else { 1 };
        entries.push(Entry {
            name: node.name,
            kind,
            data: node.data.unwrap_or_default(),
            child: NO_STREAM,
            right: NO_STREAM,
            start: SECTOR_END,
            size: 0,
        });
        let children: Vec<u32> = node
            .children
            .into_iter()
            .map(|child| add_node(child, entries))
            .collect();
        if let Some(first) = children.first() {
            entries[index as usize].child = *first;
        }
        for pair in children.windows(2) {
            entries[pair[0] as usize].right = pair[1];
        }
        index
    }

    /// Writes `children` as the root's children of a v3 compound file with one FAT sector.
    #[allow(
        clippy::too_many_lines,
        reason = "one writer for the whole fixture file"
    )]
    fn build(children: Vec<Node>) -> Vec<u8> {
        let mut entries = vec![Entry {
            name: "Root Entry".to_owned(),
            kind: 5,
            data: Vec::new(),
            child: NO_STREAM,
            right: NO_STREAM,
            start: SECTOR_END,
            size: 0,
        }];
        let top: Vec<u32> = children
            .into_iter()
            .map(|child| add_node(child, &mut entries))
            .collect();
        entries[0].child = top.first().copied().unwrap_or(NO_STREAM);
        for pair in top.windows(2) {
            entries[pair[0] as usize].right = pair[1];
        }
        let mut mini_fat: Vec<u32> = Vec::new();
        let mut mini_data: Vec<u8> = Vec::new();
        let mut large: Vec<usize> = Vec::new();
        for (index, entry) in entries.iter_mut().enumerate() {
            if entry.kind != 2 {
                continue;
            }
            entry.size = entry.data.len() as u64;
            if entry.data.is_empty() {
                entry.start = SECTOR_END;
            } else if entry.data.len() < 4096 {
                let count = entry.data.len().div_ceil(64);
                let first = mini_fat.len() as u32;
                entry.start = first;
                for chunk in 0..count {
                    let at = chunk * 64;
                    let end = (at + 64).min(entry.data.len());
                    mini_data.extend_from_slice(&entry.data[at..end]);
                    mini_data.resize(mini_data.len() + (64 - (end - at)), 0);
                    mini_fat.push(if chunk + 1 < count {
                        first + chunk as u32 + 1
                    } else {
                        SECTOR_END
                    });
                }
            } else {
                large.push(index);
            }
        }
        let mini_sectors = mini_fat.len();
        let mini_container = mini_data.len().div_ceil(512);
        let dir_sectors = entries.len().div_ceil(4);
        let minifat_sectors = mini_sectors.div_ceil(128);
        let mut next = 1 + dir_sectors + minifat_sectors;
        let mini_start = if mini_container > 0 {
            let start = next as u32;
            next += mini_container;
            start
        } else {
            SECTOR_END
        };
        let mut fat = vec![SECTOR_FREE; 128];
        fat[0] = SECTOR_FAT;
        for sector in 0..dir_sectors {
            let id = 1 + sector;
            fat[id] = if sector + 1 < dir_sectors {
                (id + 1) as u32
            } else {
                SECTOR_END
            };
        }
        let minifat_start = if minifat_sectors > 0 {
            let start = (1 + dir_sectors) as u32;
            for sector in 0..minifat_sectors {
                let id = 1 + dir_sectors + sector;
                fat[id] = if sector + 1 < minifat_sectors {
                    (id + 1) as u32
                } else {
                    SECTOR_END
                };
            }
            start
        } else {
            SECTOR_END
        };
        if mini_container > 0 {
            for sector in 0..mini_container {
                let id = mini_start as usize + sector;
                fat[id] = if sector + 1 < mini_container {
                    (id + 1) as u32
                } else {
                    SECTOR_END
                };
            }
            entries[0].start = mini_start;
            entries[0].size = mini_data.len() as u64;
        }
        for index in large {
            let sectors = entries[index].data.len().div_ceil(512);
            entries[index].start = next as u32;
            for sector in 0..sectors {
                let id = next + sector;
                fat[id] = if sector + 1 < sectors {
                    (id + 1) as u32
                } else {
                    SECTOR_END
                };
            }
            next += sectors;
        }
        assert!(next <= 128, "fixture needs more than one FAT sector");
        let total = next;
        let mut file = vec![0_u8; (total + 1) * 512];
        file[..8].copy_from_slice(&CFB_MAGIC);
        file[24..26].copy_from_slice(&0x003E_u16.to_le_bytes());
        file[26..28].copy_from_slice(&3_u16.to_le_bytes());
        file[28..30].copy_from_slice(&0xFFFE_u16.to_le_bytes());
        file[30..32].copy_from_slice(&9_u16.to_le_bytes());
        file[32..34].copy_from_slice(&6_u16.to_le_bytes());
        file[44..48].copy_from_slice(&1_u32.to_le_bytes());
        file[48..52].copy_from_slice(&1_u32.to_le_bytes());
        file[56..60].copy_from_slice(&4096_u32.to_le_bytes());
        file[60..64].copy_from_slice(&minifat_start.to_le_bytes());
        file[64..68].copy_from_slice(&(minifat_sectors as u32).to_le_bytes());
        file[68..72].copy_from_slice(&SECTOR_END.to_le_bytes());
        file[72..76].copy_from_slice(&0_u32.to_le_bytes());
        file[76..80].copy_from_slice(&0_u32.to_le_bytes());
        for at in (80..512).step_by(4) {
            file[at..at + 4].copy_from_slice(&SECTOR_FREE.to_le_bytes());
        }
        let sector = |id: usize| (id + 1) * 512;
        let fat_at = sector(0);
        for (index, value) in fat.iter().enumerate() {
            let at = fat_at + index * 4;
            file[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        for (index, entry) in entries.iter().enumerate() {
            let at = sector(1) + index * 128;
            write_entry(&mut file[at..at + 128], entry);
        }
        for (index, value) in mini_fat.iter().enumerate() {
            let at = sector(minifat_start as usize) + index * 4;
            file[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        if mini_sectors > 0 {
            let at = sector(mini_start as usize);
            file[at..at + mini_data.len()].copy_from_slice(&mini_data);
        }
        for entry in &entries {
            if entry.kind == 2 && entry.data.len() >= 4096 {
                let at = sector(entry.start as usize);
                file[at..at + entry.data.len()].copy_from_slice(&entry.data);
            }
        }
        file
    }

    fn write_entry(bytes: &mut [u8], entry: &Entry) {
        let name: Vec<u16> = entry
            .name
            .encode_utf16()
            .chain(std::iter::once(0))
            .take(32)
            .collect();
        for (index, unit) in name.iter().enumerate() {
            let at = index * 2;
            bytes[at..at + 2].copy_from_slice(&unit.to_le_bytes());
        }
        let len = (name.len() * 2) as u16;
        bytes[64..66].copy_from_slice(&len.to_le_bytes());
        bytes[66] = entry.kind;
        bytes[67] = 1;
        bytes[68..72].copy_from_slice(&NO_STREAM.to_le_bytes());
        bytes[72..76].copy_from_slice(&entry.right.to_le_bytes());
        bytes[76..80].copy_from_slice(&entry.child.to_le_bytes());
        bytes[116..120].copy_from_slice(&entry.start.to_le_bytes());
        bytes[120..128].copy_from_slice(&entry.size.to_le_bytes());
    }

    fn ascii(bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }

    fn filetime(time: SystemTime) -> Vec<u8> {
        crate::time::filetime_from_system_time(time)
            .expect("test times are after 1601")
            .to_le_bytes()
            .to_vec()
    }

    /// An LZFu stream of literal bytes only (the header the format expects included).
    fn lzfu_literals(text: &[u8]) -> Vec<u8> {
        let mut tokens = Vec::new();
        for chunk in text.chunks(8) {
            let mut flags = 0_u8;
            for (bit, _) in chunk.iter().enumerate() {
                flags |= 1 << bit;
            }
            tokens.push(flags);
            tokens.extend_from_slice(chunk);
        }
        let mut out = (text.len() as u32).to_le_bytes().to_vec();
        out.extend_from_slice(&RTF_MAGIC);
        out.extend_from_slice(&0_u32.to_le_bytes());
        out.extend_from_slice(&0_u32.to_le_bytes());
        out.extend_from_slice(&tokens);
        out
    }

    fn simple() -> Vec<u8> {
        build(vec![
            prop(P_SUBJECT, T_UNICODE, text("季度报告")),
            prop(P_BODY, T_UNICODE, text("第一段\r\n\r\n第二段")),
            prop(P_SENDER_NAME, T_UNICODE, text("张三")),
            prop(P_SENDER_SMTP, T_UNICODE, text("zhang@example.com")),
            prop(
                P_CLIENT_SUBMIT_TIME,
                T_FILETIME,
                filetime(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000)),
            ),
            storage(
                "__recip_version1.0_#00000000",
                vec![
                    prop(P_DISPLAY_NAME, T_UNICODE, text("李四")),
                    prop(P_SMTP_ADDRESS, T_UNICODE, text("li@example.com")),
                    prop(P_RECIPIENT_TYPE, T_INT32, 1_u32.to_le_bytes().to_vec()),
                ],
            ),
            storage(
                "__recip_version1.0_#00000001",
                vec![
                    prop(P_DISPLAY_NAME, T_UNICODE, text("王五")),
                    prop(P_SMTP_ADDRESS, T_UNICODE, text("wang@example.com")),
                    prop(P_RECIPIENT_TYPE, T_INT32, 2_u32.to_le_bytes().to_vec()),
                ],
            ),
            storage(
                "__attach_version1.0_#00000000",
                vec![
                    prop(P_ATTACH_LONG_NAME, T_UNICODE, text("规格书.pdf")),
                    prop(P_ATTACH_SIZE, T_INT32, 12_345_u32.to_le_bytes().to_vec()),
                ],
            ),
        ])
    }

    #[test]
    fn reads_a_message() {
        let message = read_message(io::Cursor::new(simple()), &ascii).expect("a valid message");
        assert_eq!(message.subject, "季度报告");
        assert_eq!(message.from, "张三 <zhang@example.com>");
        assert_eq!(message.to, ["李四 <li@example.com>"]);
        assert_eq!(message.cc, ["王五 <wang@example.com>"]);
        assert_eq!(
            message.date,
            Some(SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000))
        );
        assert_eq!(
            message.attachments,
            [Attachment {
                name: "规格书.pdf".to_owned(),
                size: Some(12_345),
            }]
        );
        let texts = block_texts(&message);
        assert_eq!(texts, ["第一段", "", "第二段"]);
    }

    #[test]
    fn plain_text_wins_over_rtf_and_html() {
        let rtf = b"{\\rtf1\\ansi RTF body}".to_vec();
        let html = b"<p>HTML body</p>".to_vec();
        let bytes = build(vec![
            prop(P_BODY, T_UNICODE, text("Plain body")),
            prop(P_RTF_COMPRESSED, T_BINARY, rtf),
            prop(P_HTML, T_BINARY, html),
        ]);
        let message = read_message(io::Cursor::new(bytes), &ascii).expect("a message");
        let texts = block_texts(&message);
        assert_eq!(texts, ["Plain body"]);
    }

    #[test]
    fn reads_a_compressed_rtf_body() {
        let rtf = b"{\\rtf1\\ansi\\deff0{\\fonttbl{\\f0 Arial;}}Hello\\par World \\u20013?\\par}";
        let bytes = build(vec![prop(P_RTF_COMPRESSED, T_BINARY, lzfu_literals(rtf))]);
        let message = read_message(io::Cursor::new(bytes), &ascii).expect("a message");
        assert_eq!(block_texts(&message), ["Hello", "World 中"]);
        assert!(!message.body.truncated);
    }

    #[test]
    fn reads_an_uncompressed_rtf_body() {
        // Some writers store `PR_RTF_COMPRESSED` as plain RTF without the `MELA` header; real
        // Outlook files do this, so the stream is taken as it is.
        let rtf = b"{\\rtf1\\ansi\\deff0{\\fonttbl{\\f0 Arial;}}Hello\\par World\\par}";
        let bytes = build(vec![prop(P_RTF_COMPRESSED, T_BINARY, rtf.to_vec())]);
        let message = read_message(io::Cursor::new(bytes), &ascii).expect("a message");
        assert_eq!(block_texts(&message), ["Hello", "World"]);
    }

    #[test]
    fn reads_an_html_body() {
        let html =
            b"<html><head><style>p{color:red}</style></head><body><p>Hello &amp; hi</p><ul><li>One</li><li>Two</li></ul></body></html>";
        let bytes = build(vec![prop(P_HTML, T_BINARY, html.to_vec())]);
        let message = read_message(io::Cursor::new(bytes), &ascii).expect("a message");
        assert_eq!(
            block_texts(&message),
            ["Hello & hi", "", "\u{2022} One", "\u{2022} Two"]
        );
    }

    #[test]
    fn decodes_an_8_bit_subject() {
        let decode = |bytes: &[u8]| {
            if bytes == b"\xd6\xd0\xce\xc4" {
                "中文".to_owned()
            } else {
                ascii(bytes)
            }
        };
        let bytes = build(vec![
            prop(P_SUBJECT, T_STRING8, b"\xd6\xd0\xce\xc4".to_vec()),
            prop(P_BODY, T_STRING8, b"body".to_vec()),
        ]);
        let message = read_message(io::Cursor::new(bytes), &decode).expect("a message");
        assert_eq!(message.subject, "中文");
        assert_eq!(block_texts(&message), ["body"]);
    }

    #[test]
    fn rejects_a_file_that_is_not_a_message() {
        let err = read_message(io::Cursor::new(b"not a message".to_vec()), &ascii)
            .expect_err("plain bytes");
        assert!(matches!(err, MailError::NotMessage));
        let empty = build(vec![stream("WordDocument", vec![0; 32])]);
        let err = read_message(io::Cursor::new(empty), &ascii).expect_err("a Word storage");
        assert!(matches!(err, MailError::NotMessage));
    }

    #[test]
    fn rejects_a_damaged_compound_file() {
        let mut bytes = simple();
        bytes.truncate(600);
        let err = read_message(io::Cursor::new(bytes), &ascii).expect_err("truncated");
        assert!(matches!(err, MailError::Malformed));
    }

    #[test]
    fn caps_a_long_body() {
        let body: String = (0..1000).map(|_| "line\n").collect();
        let bytes = build(vec![prop(P_BODY, T_UNICODE, text(&body))]);
        let message = read_message(io::Cursor::new(bytes), &ascii).expect("a message");
        assert!(message.body.truncated);
        assert!(message.body.blocks.len() <= MAX_BLOCKS);
    }

    #[test]
    fn lists_at_most_max_attachments() {
        let children: Vec<Node> = std::iter::once(stream("__properties_version1.0", vec![0; 32]))
            .chain((0..MAX_ATTACHMENTS + 5).map(|index| {
                storage(
                    &format!("__attach_version1.0_#{index:08X}"),
                    vec![
                        prop(
                            P_ATTACH_LONG_NAME,
                            T_UNICODE,
                            text(&format!("file{index}.txt")),
                        ),
                        prop(
                            P_ATTACH_SIZE,
                            T_INT32,
                            (index as u32).to_le_bytes().to_vec(),
                        ),
                    ],
                )
            }))
            .collect();
        let bytes = build(children);
        let message = read_message(io::Cursor::new(bytes), &ascii).expect("a message");
        assert_eq!(message.attachments.len(), MAX_ATTACHMENTS);
        assert_eq!(message.attachments[0].name, "file0.txt");
    }

    #[test]
    fn unpacks_back_references() {
        // One literal `A`, then a two-byte run copied from it.
        let mut stream = 3_u32.to_le_bytes().to_vec();
        stream.extend_from_slice(&RTF_MAGIC);
        stream.extend_from_slice(&0_u32.to_le_bytes());
        stream.extend_from_slice(&0_u32.to_le_bytes());
        stream.extend_from_slice(&[0b0000_0001, b'A', 0x00, 0x01]);
        assert_eq!(rtf_unpack(&stream), b"AAA");
    }

    #[test]
    fn rtf_text_keeps_text_and_drops_destinations() {
        let rtf =
            br"{\rtf1{\*\generator Riched20}{\colortbl;\red0\green0\blue0;}\f0 A\tab B\par C\'41}";
        assert_eq!(rtf_text(rtf, &ascii), "A\tB\nCA");
    }

    #[test]
    fn html_text_decodes_entities() {
        let html = b"a&nbsp;b &lt;tag&gt; &#65;";
        assert_eq!(html_text(html, &ascii), "a\u{a0}b <tag> A");
    }

    fn block_texts(message: &Message) -> Vec<String> {
        message
            .body
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Paragraph(spans) if spans.is_empty() => Some(String::new()),
                Block::Paragraph(spans) => {
                    Some(spans.iter().map(|span| span.text.as_str()).collect())
                }
                _ => None,
            })
            .collect()
    }
}
