//! Markdown for Quick Look's in-place editor: the file one line at a time, each line with its
//! source bytes, hidden block prefix and editable content, plus the inline projection that hides
//! `**`, backticks and link URLs when the line is not being edited.
//!
//! This is intentionally not the preview's block tree. Editing needs byte ranges that stay valid
//! while the buffer changes, and a line's prefix (`## `, `- `, `> `) is best kept out of the text
//! the caret sees.

use std::ops::Range;

use crate::markdown::{Run, Style};

/// A document laid out for editing.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Doc {
    /// The whole source, lines joined with `\n`.
    pub text: String,
    /// One entry per line, in order.
    pub lines: Vec<Line>,
}

/// One line of the source.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Line {
    /// The line without its `\n` (and without a trailing `\r`).
    pub source: Range<usize>,
    /// The hidden block prefix: `## `, `- `, `1. `, `> `, a fence line.
    pub prefix: Range<usize>,
    /// The editable text inside the line, after [`Self::prefix`].
    pub content: Range<usize>,
    /// What the line is.
    pub kind: Kind,
    /// Nesting depth for indentation: quotes plus list indentation.
    pub depth: u8,
    /// Leading columns before the list/quote marker, for hanging indents.
    pub indent: u16,
}

/// What a line is, for laying it out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Ordinary text.
    Paragraph,
    /// `#` to `######`; the number is the level.
    Heading(u8),
    /// `-`, `*` or `+`.
    Bullet,
    /// `1.` or `1)`; the number is the first number.
    Ordered(u64),
    /// `- [ ]` or `- [x]`; `done` is the box.
    Task {
        /// Whether the box is checked.
        done: bool,
    },
    /// A `>` quote line.
    Quote,
    /// A line inside a fenced code block.
    Code,
    /// The opening or closing fence itself.
    Fence {
        /// The info string's first word (`rust`).
        lang: String,
        /// Whether this is the opening fence.
        open: bool,
    },
    /// A GitHub table row.
    Table,
    /// `---`, `***` or `___`.
    Rule,
    /// Nothing but white space.
    Blank,
}

impl Doc {
    /// Splits `text` into editable lines.
    #[must_use]
    pub fn parse(text: &str) -> Self {
        let mut lines = Vec::new();
        let mut fence: Option<Fence> = None;
        let mut start = 0;
        for raw in text.split('\n') {
            let after = start + raw.len();
            let mut end = after;
            if raw.ends_with('\r') {
                end -= 1;
            }
            let body = &text[start..end];
            let line = if let Some(open) = &fence {
                if closing_fence(body, open).is_some() {
                    let lang = open.lang.clone();
                    let line = Line {
                        source: start..end,
                        prefix: start..end,
                        content: end..end,
                        kind: Kind::Fence { lang, open: false },
                        depth: 0,
                        indent: 0,
                    };
                    fence = None;
                    line
                } else {
                    Line {
                        source: start..end,
                        prefix: start..start,
                        content: start..end,
                        kind: Kind::Code,
                        depth: 0,
                        indent: 0,
                    }
                }
            } else if let Some(open) = opening_fence(body) {
                let line = Line {
                    source: start..end,
                    prefix: start..end,
                    content: end..end,
                    kind: Kind::Fence {
                        lang: open.lang.clone(),
                        open: true,
                    },
                    depth: 0,
                    indent: 0,
                };
                fence = Some(open);
                line
            } else {
                scan_line(text, start, body)
            };
            lines.push(line);
            start = after + 1;
        }
        Self {
            text: text.to_owned(),
            lines,
        }
    }

    /// The line holding `offset`; the last line when `offset` is past the text.
    #[must_use]
    pub fn line_at(&self, offset: usize) -> usize {
        self.lines
            .partition_point(|line| line.source.end < offset)
            .min(self.lines.len().saturating_sub(1))
    }

    /// Source of `line`, or `""`.
    #[must_use]
    pub fn line_source(&self, line: usize) -> &str {
        self.lines
            .get(line)
            .and_then(|line| self.text.get(line.source.clone()))
            .unwrap_or("")
    }

    /// Editable text of `line`, or `""`.
    #[must_use]
    pub fn line_content(&self, line: usize) -> &str {
        self.lines
            .get(line)
            .and_then(|line| self.text.get(line.content.clone()))
            .unwrap_or("")
    }
}

struct Fence {
    /// The fence character, ` or ~.
    ch: u8,
    /// How many of them opened it.
    len: usize,
    lang: String,
}

fn opening_fence(body: &str) -> Option<Fence> {
    let trimmed = body.trim_start_matches(' ');
    let indent = body.len() - trimmed.len();
    if indent > 3 {
        return None;
    }
    let ch = *trimmed.as_bytes().first()?;
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let len = trimmed.bytes().take_while(|b| *b == ch).count();
    if len < 3 {
        return None;
    }
    let info = trimmed[len..].trim();
    let lang = info.split_whitespace().next().unwrap_or("").to_owned();
    Some(Fence { ch, len, lang })
}

fn closing_fence(body: &str, open: &Fence) -> Option<()> {
    let trimmed = body.trim_start_matches(' ');
    if body.len() - trimmed.len() > 3 {
        return None;
    }
    let len = trimmed.bytes().take_while(|b| *b == open.ch).count();
    if len < open.len || !trimmed[len..].trim().is_empty() {
        return None;
    }
    Some(())
}

fn scan_line(text: &str, start: usize, body: &str) -> Line {
    let mut pos = 0;
    let mut depth = 0u8;
    let mut indent = 0u16;
    // Block quotes first: `> `, `>> `, and the spaces between them are all prefix.
    loop {
        let spaces = body[pos..].bytes().take_while(|b| *b == b' ').count();
        let after_spaces = pos + spaces;
        if body.as_bytes().get(after_spaces) == Some(&b'>') {
            pos = after_spaces + 1;
            if body.as_bytes().get(pos) == Some(&b' ') {
                pos += 1;
            }
            depth = depth.saturating_add(1).min(8);
            indent = 0;
        } else {
            break;
        }
    }
    // List indentation.
    let spaces = body[pos..].bytes().take_while(|b| *b == b' ').count();
    if spaces > 0 {
        indent = indent.saturating_add(spaces as u16);
        depth = depth.saturating_add((spaces / 2) as u8).min(8);
        pos += spaces;
    }
    let rest = &body[pos..];
    let trimmed = rest.trim_end();
    if trimmed.is_empty() {
        return blank_line(start, body.len());
    }
    if is_rule(trimmed) {
        return prefix_line(text, start, body.len(), Kind::Rule, depth, indent);
    }
    // List markers.
    if let Some(marker) = list_marker(rest) {
        let mut content = pos + marker.len;
        let mut kind = marker.kind;
        // A task box follows the bullet immediately.
        let after = &body[content..];
        if let Some(task) = task_box(after) {
            content += task.len;
            kind = Kind::Task { done: task.done };
        }
        let content = content.min(body.len());
        let mut line = prefix_line(text, start, body.len(), kind, depth, indent);
        line.prefix = start..start + content;
        line.content = start + content..start + body.len();
        return line;
    }
    // ATX headings.
    if let Some((level, len)) = heading(rest) {
        let content = pos + len;
        let mut line = prefix_line(text, start, body.len(), Kind::Heading(level), depth, indent);
        line.prefix = start..start + content;
        line.content = start + content..start + body.len();
        return line;
    }
    // Tables: a row has at least two cells.
    if is_table_row(trimmed) {
        let mut line = prefix_line(text, start, body.len(), Kind::Table, depth, indent);
        line.prefix = start..start + pos;
        line.content = start + pos..start + body.len();
        return line;
    }
    if depth > 0 {
        let mut line = prefix_line(text, start, body.len(), Kind::Quote, depth, indent);
        line.prefix = start..start + pos;
        line.content = start + pos..start + body.len();
        return line;
    }
    let mut line = prefix_line(text, start, body.len(), Kind::Paragraph, depth, indent);
    line.prefix = start..start + pos;
    line.content = start + pos..start + body.len();
    line
}

const fn blank_line(start: usize, len: usize) -> Line {
    Line {
        source: start..start + len,
        prefix: start + len..start + len,
        content: start + len..start + len,
        kind: Kind::Blank,
        depth: 0,
        indent: 0,
    }
}

const fn prefix_line(
    _text: &str,
    start: usize,
    len: usize,
    kind: Kind,
    depth: u8,
    indent: u16,
) -> Line {
    Line {
        source: start..start + len,
        prefix: start..start + len,
        content: start + len..start + len,
        kind,
        depth,
        indent,
    }
}

struct Marker {
    len: usize,
    kind: Kind,
}

fn list_marker(rest: &str) -> Option<Marker> {
    let bytes = rest.as_bytes();
    let first = *bytes.first()?;
    if matches!(first, b'-' | b'*' | b'+') && matches!(bytes.get(1), Some(b' ')) {
        return Some(Marker {
            len: 2,
            kind: Kind::Bullet,
        });
    }
    let digits = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0
        && digits <= 9
        && matches!(bytes.get(digits), Some(b'.' | b')'))
        && matches!(bytes.get(digits + 1), Some(b' '))
    {
        let number = rest[..digits].parse().unwrap_or(1);
        return Some(Marker {
            len: digits + 2,
            kind: Kind::Ordered(number),
        });
    }
    None
}

struct Task {
    len: usize,
    done: bool,
}

fn task_box(rest: &str) -> Option<Task> {
    let bytes = rest.as_bytes();
    if bytes.len() < 3 || bytes[0] != b'[' || bytes[2] != b']' {
        return None;
    }
    let done = match bytes[1] {
        b' ' => false,
        b'x' | b'X' => true,
        _ => return None,
    };
    let mut len = 3;
    if matches!(bytes.get(3), Some(b' ')) {
        len += 1;
    }
    Some(Task { len, done })
}

fn heading(rest: &str) -> Option<(u8, usize)> {
    let hashes = rest.bytes().take_while(|b| *b == b'#').count();
    if !(1..=6).contains(&hashes) {
        return None;
    }
    match rest.as_bytes().get(hashes) {
        Some(b' ') => Some((hashes as u8, hashes + 1)),
        _ => None,
    }
}

fn is_rule(trimmed: &str) -> bool {
    let mut marker = None;
    let mut count = 0;
    for ch in trimmed.chars() {
        if ch == ' ' {
            continue;
        }
        if !matches!(ch, '-' | '*' | '_') {
            return false;
        }
        if marker.is_some_and(|m| m != ch) {
            return false;
        }
        marker = Some(ch);
        count += 1;
    }
    count >= 3
}

fn is_table_row(trimmed: &str) -> bool {
    trimmed.starts_with('|') && trimmed.matches('|').count() >= 2
}

/// Cell byte ranges of a table row, trimmed, with the outer pipes removed.
///
/// Ranges are relative to `text`; escaped `\|` does not split a cell.
#[must_use]
pub fn table_cells(text: &str) -> Vec<Range<usize>> {
    let end = text.trim_end().len();
    let text = &text[..end];
    let mut parts = Vec::new();
    let mut start = 0;
    let mut escaped = false;
    for (index, byte) in text.bytes().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        match byte {
            b'\\' => escaped = true,
            b'|' => {
                parts.push(start..index);
                start = index + 1;
            }
            _ => {}
        }
    }
    parts.push(start..text.len());
    if text.starts_with('|') && parts.first().is_some_and(Range::is_empty) {
        parts.remove(0);
    }
    if text.ends_with('|') && parts.last().is_some_and(Range::is_empty) {
        parts.pop();
    }
    parts
        .into_iter()
        .map(|mut part| {
            let bytes = text.as_bytes();
            while part.start < part.end && bytes[part.start].is_ascii_whitespace() {
                part.start += 1;
            }
            while part.end > part.start && bytes[part.end - 1].is_ascii_whitespace() {
                part.end -= 1;
            }
            part
        })
        .collect()
}

/// Whether `text` is a table's delimiter row: `| --- | :---: |`.
#[must_use]
pub fn is_table_rule(text: &str) -> bool {
    let cells = table_cells(text);
    !cells.is_empty()
        && cells.iter().all(|cell| {
            let cell = text[cell.clone()].trim_matches(':');
            cell.len() >= 3 && cell.bytes().all(|byte| byte == b'-')
        })
}

/// A rendered line: visible text, its runs, and where each visible byte came from.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Inline {
    /// The text as shown: markers removed.
    pub text: String,
    /// Styled runs covering [`Self::text`].
    pub runs: Vec<Run>,
    /// Link targets, indexed by [`Style::link`].
    pub links: Vec<String>,
    /// Visible chunks and the source bytes they stand for.
    pub segments: Vec<Segment>,
}

/// A visible chunk of [`Inline`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    /// Bytes in [`Inline::text`].
    pub display: Range<usize>,
    /// Bytes in the source line's content.
    pub source: Range<usize>,
}

impl Inline {
    /// Projects the content `source` (absolute byte offsets in [`Doc::text`]) for display.
    #[must_use]
    pub fn parse(text: &str, content: Range<usize>) -> Self {
        let mut inline = Self::default();
        scan(
            &text[content.clone()],
            0,
            content.len(),
            content.start,
            Style::default(),
            &mut inline,
        );
        if inline.text.is_empty() {
            inline.segments.push(Segment {
                display: 0..0,
                source: content.start..content.start,
            });
        }
        inline
    }

    /// Source offset for a display offset. Positions inside a hidden marker snap to its inside.
    #[must_use]
    pub fn display_to_source(&self, display: usize) -> usize {
        if self.segments.is_empty() {
            return 0;
        }
        for seg in &self.segments {
            if display < seg.display.start {
                return seg.source.start;
            }
            if display <= seg.display.end {
                let shown = seg.display.end - seg.display.start;
                let from = display - seg.display.start;
                if shown == 0 {
                    return seg.source.start;
                }
                if display == seg.display.end {
                    return seg.source.end;
                }
                if seg.source.len() == shown {
                    return seg.source.start + from;
                }
                return seg.source.start;
            }
        }
        self.segments.last().map_or(0, |seg| seg.source.end)
    }

    /// Display offset for a source offset. Hidden markers snap to the nearest visible edge.
    #[must_use]
    pub fn source_to_display(&self, source: usize) -> usize {
        for seg in &self.segments {
            if source < seg.source.start {
                return seg.display.start;
            }
            if source <= seg.source.end {
                if source == seg.source.start {
                    return seg.display.start;
                }
                let shown = seg.display.end - seg.display.start;
                let from = source - seg.source.start;
                if seg.source.len() == shown {
                    return seg.display.start + from;
                }
                return seg.display.end;
            }
        }
        self.segments.last().map_or(0, |seg| seg.display.end)
    }

    fn push(&mut self, text: &str, source: Range<usize>, style: Style) {
        if text.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(text);
        let end = self.text.len();
        self.segments.push(Segment {
            display: start..end,
            source,
        });
        match self.runs.last_mut() {
            Some(last) if last.style == style => last.len += end - start,
            _ => self.runs.push(Run {
                len: end - start,
                style,
            }),
        }
    }
}

/// Scans `text[from..to]` (bytes of the whole document, `base` where `text` starts) into `out`.
fn scan(text: &str, from: usize, to: usize, base: usize, style: Style, out: &mut Inline) {
    let mut i = from;
    'chars: while i < to {
        let rest = &text[i..to];
        // Backslash escape: the backslash is hidden, the next character is literal.
        if let Some(after) = rest.strip_prefix('\\')
            && let Some(ch) = after.chars().next()
        {
            let len = 1 + ch.len_utf8();
            out.push(&ch.to_string(), base + i..base + i + len, style);
            i += len;
            continue;
        }
        // Code span: the backticks are hidden.
        if let Some(count) = backticks(rest)
            && let Some(end) = closing_backticks(&text[i + count..to], count)
        {
            let inner = &text[i + count..i + count + end];
            let mut code = style;
            code.code = true;
            out.push(inner, base + i + count..base + i + count + end, code);
            i += count + end + count;
            continue;
        }
        // Strong, strikethrough and emphasis, in that order.
        for (marker, make) in [
            ("**", 0u8),
            ("__", 0u8),
            ("~~", 1u8),
            ("*", 2u8),
            ("_", 2u8),
        ] {
            if rest.starts_with(marker)
                && let Some(end) = find_marker(&text[i + marker.len()..to], marker)
                && end > 0
            {
                let mut inner = style;
                match make {
                    0 => inner.strong = true,
                    1 => inner.strike = true,
                    _ => inner.emph = true,
                }
                scan(
                    text,
                    i + marker.len(),
                    i + marker.len() + end,
                    base,
                    inner,
                    out,
                );
                i += marker.len() + end + marker.len();
                continue 'chars;
            }
        }
        // A link or image: `[label](url)` / `![alt](url)`.
        if (rest.starts_with('[') || rest.starts_with("!["))
            && let Some(link) = parse_link(&text[i..to])
        {
            let mut label_style = style;
            if link.image {
                label_style.image = true;
            } else {
                label_style.link = Some(out.links.len());
                out.links.push(link.url.to_owned());
            }
            if link.label.is_empty() {
                out.push("[image]", base + i..base + i + link.len, label_style);
            } else {
                scan(
                    text,
                    i + link.label_start,
                    i + link.label_end,
                    base,
                    label_style,
                    out,
                );
            }
            i += link.len;
            continue;
        }
        // A marker that did not close: show it literally.
        if let Some(ch) = rest.chars().next()
            && matches!(ch, '*' | '_' | '~' | '`')
        {
            let len = ch.len_utf8();
            out.push(&text[i..i + len], base + i..base + i + len, style);
            i += len;
            continue;
        }
        // Plain text up to the next special character.
        let end = rest
            .char_indices()
            .find(|(_, ch)| matches!(ch, '*' | '_' | '~' | '`' | '[' | '!' | '\\'))
            .map_or(to, |(at, _)| i + at);
        let end = end.max(i + rest.chars().next().map_or(1, char::len_utf8));
        out.push(&text[i..end], base + i..base + end, style);
        i = end;
    }
}

fn backticks(rest: &str) -> Option<usize> {
    let count = rest.bytes().take_while(|b| *b == b'`').count();
    (count > 0).then_some(count)
}

fn closing_backticks(text: &str, count: usize) -> Option<usize> {
    let needle = "`".repeat(count);
    text.find(&needle)
}

fn find_marker(text: &str, marker: &str) -> Option<usize> {
    let mut from = 0;
    while let Some(at) = text[from..].find(marker) {
        let at = from + at;
        if at > 0 && text.as_bytes()[at - 1] == b'\\' {
            from = at + 1;
            continue;
        }
        return Some(at);
    }
    None
}

struct Link<'a> {
    label: &'a str,
    label_start: usize,
    label_end: usize,
    url: &'a str,
    len: usize,
    image: bool,
}

fn parse_link(rest: &str) -> Option<Link<'_>> {
    let image = rest.starts_with("![");
    let open = if image { 2 } else { 1 };
    if !rest.starts_with('[') && !image {
        return None;
    }
    let label_end = rest[open..].find(']')? + open;
    let after = rest.get(label_end + 1..)?;
    let paren = after.strip_prefix('(')?;
    let close = paren.find(')')?;
    let url = &paren[..close];
    let len = label_end + 1 + 1 + close + 1;
    Some(Link {
        label: &rest[open..label_end],
        label_start: open,
        label_end,
        url,
        len,
        image,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headings_hide_their_hashes() {
        let doc = Doc::parse("# Title\n\nbody");
        assert_eq!(doc.lines[0].kind, Kind::Heading(1));
        assert_eq!(doc.line_content(0), "Title");
        assert_eq!(doc.line_source(0), "# Title");
        assert_eq!(doc.lines[1].kind, Kind::Blank);
        assert_eq!(doc.lines[2].kind, Kind::Paragraph);
    }

    #[test]
    fn list_items_keep_their_marker_out_of_the_content() {
        let doc = Doc::parse("- one\n- [x] two\n12. three\n  - four");
        assert_eq!(doc.lines[0].kind, Kind::Bullet);
        assert_eq!(doc.line_content(0), "one");
        assert_eq!(doc.lines[1].kind, Kind::Task { done: true });
        assert_eq!(doc.line_content(1), "two");
        assert_eq!(doc.lines[2].kind, Kind::Ordered(12));
        assert_eq!(doc.line_content(2), "three");
        assert_eq!(doc.lines[3].kind, Kind::Bullet);
        assert_eq!(doc.lines[3].depth, 1);
        assert_eq!(doc.line_content(3), "four");
    }

    #[test]
    fn quotes_fences_and_rules() {
        let doc = Doc::parse("> quote\n```rust\nlet x = 1;\n```\n---");
        assert_eq!(doc.lines[0].kind, Kind::Quote);
        assert_eq!(doc.line_content(0), "quote");
        assert!(matches!(
            &doc.lines[1].kind,
            Kind::Fence { lang, open: true } if lang == "rust"
        ));
        assert_eq!(doc.lines[2].kind, Kind::Code);
        assert_eq!(doc.line_content(2), "let x = 1;");
        assert!(matches!(
            &doc.lines[3].kind,
            Kind::Fence { open: false, .. }
        ));
        assert_eq!(doc.lines[4].kind, Kind::Rule);
    }

    #[test]
    fn inline_hides_markers_and_keeps_offsets() {
        let text = "a **bold** and `code` [link](https://x)";
        let doc = Doc::parse(text);
        let line = &doc.lines[0];
        let inline = Inline::parse(&doc.text, line.content.clone());
        assert_eq!(inline.text, "a bold and code link");
        assert_eq!(inline.segments[0].source.start, line.content.start);
        // The first visible `a` is one byte in.
        assert_eq!(inline.display_to_source(0), line.content.start);
        // The bold text starts after `**`; a caret at the boundary sits before the marker.
        let bold = inline.text.find("bold").unwrap();
        assert_eq!(inline.display_to_source(bold), line.content.start + 2);
        assert_eq!(inline.display_to_source(bold + 1), line.content.start + 5);
        // Hidden markers never win a display position.
        assert_eq!(inline.source_to_display(line.content.start + 2), bold);
    }

    #[test]
    fn escaped_star_stays_visible() {
        let doc = Doc::parse(r"a \* b");
        let inline = Inline::parse(&doc.text, doc.lines[0].content.clone());
        assert_eq!(inline.text, "a * b");
    }

    #[test]
    fn unclosed_marker_is_literal() {
        let doc = Doc::parse("a ** b");
        let inline = Inline::parse(&doc.text, doc.lines[0].content.clone());
        assert_eq!(inline.text, "a ** b");
    }

    #[test]
    fn table_rows_split_into_trimmed_cells() {
        let doc = Doc::parse("| a | b |\n|---|---|\n| c | d |\n");
        assert_eq!(doc.line_content(0), "| a | b |");
        let cells = table_cells(doc.line_content(0));
        assert_eq!(cells.len(), 2);
        assert_eq!(&doc.line_content(0)[cells[0].clone()], "a");
        assert_eq!(&doc.line_content(0)[cells[1].clone()], "b");
        assert!(is_table_rule(doc.line_content(1)));
        assert!(!is_table_rule(doc.line_content(0)));
    }

    #[test]
    fn escaped_pipe_does_not_split_a_table_cell() {
        let text = r"| a \| b | c |";
        let cells = table_cells(text);
        assert_eq!(cells.len(), 2);
        assert_eq!(&text[cells[0].clone()], r"a \| b");
    }
}
