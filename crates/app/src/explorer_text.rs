//! Text and code previews, virtualized: only the lines on screen (and a few around them) are laid
//! out, so a log of a million lines scrolls like a short file.
//!
//! - The load reads the head of the file (64 KB) as before: decoded, highlighted, split into
//!   lines ([`TextHead`]).
//! - A local file longer than its head is indexed ([`arke_core::text_lines`]) on a background
//!   thread once the view comes near the end of the head, so selecting a large file reads no more
//!   than before. The same thread then reads blocks of [`BLOCK`] lines as they come into view and
//!   decodes and highlights them. For code it also works out, block by block, whether each block
//!   starts inside a comment or a string: until then blocks are shown plain, then read again.
//! - Each surface (the pane, Quick Look) keeps its own [`TextLayout`]: how many rows each line
//!   takes, estimated from its length until it has been laid out. The first line on screen and
//!   the scroll range follow from it. When a line above the first one turns out taller or shorter
//!   than estimated, the next frame scrolls by the difference, so what is on screen stays put.

use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::io::{Read, Seek, SeekFrom};
use std::ops::Range;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use arke_core::Fs;
use arke_core::highlight::{Carry, Lang, Token, highlight, highlight_from};
use arke_core::text::{TextEncoding, bom_len, decode_text};
use arke_core::text_lines::{LineIndex, read_lines};
use gpui::{
    AnyElement, Bounds, PaintQuad, Pixels, Point, ScrollHandle, SharedString, TextRun, Window,
    canvas, div, fill, point, prelude::*, px, size,
};

use super::{AppEvent, CodeLine, lines_with_marks, spawn_thread, split_lines};
use crate::shell::Shell;
use crate::theme;

/// Lines per block read from the file.
const BLOCK: usize = 64;
/// Lines per run whose rows the layout model sums up.
const LAYOUT_RUN: usize = 256;
/// Most blocks kept decoded per document.
const CACHE_BLOCKS: usize = 32;
/// Most text kept decoded per document, in bytes (the blocks on screen are always kept).
const CACHE_BYTES: usize = 8 << 20;
/// Longest line shown, in bytes: the head's size, the most any line showed before.
const LINE_MAX: usize = 64 * 1024;
/// Rows laid out above and below the screen.
const OVERSCAN: u64 = 4;
/// Rows laid out while the view's height isn't known yet (its first frame).
const FIRST_ROWS: u64 = 60;
/// The file is indexed once the view comes this many lines near the end of the head.
const INDEX_AHEAD: usize = 64;
/// Lines whose laid-out height a view remembers; past that the ones far away are forgotten.
const MEASURED_MAX: usize = 1 << 16;
/// How far from the first line on screen remembered heights survive [`MEASURED_MAX`].
const MEASURED_KEEP: usize = 4096;
/// Block requests the reader serves when they pile up (fast scrolling): the newest.
const QUEUE_KEEP: usize = 8;
/// Line height in Quick Look, roomier like an editor (the pane keeps GPUI's default, phi).
const LOOK_LINE_HEIGHT: f32 = 1.6;
/// Advance of a Cascadia Mono character in ems, for estimating where lines wrap.
const CHAR_EM: f32 = 0.6;
/// Largest file Quick Look edits in place, in bytes.
pub(crate) const EDIT_MAX: u64 = 4 << 20;
/// Undo steps kept for the editor.
const UNDO_STEPS: usize = 200;
/// Bytes of removed and inserted text Undo may keep.
const UNDO_BYTES: usize = 16 << 20;
/// Files this large are highlighted in Quick Look's editor only up to this many bytes (the rest
/// stay plain): highlighting is linear but a preview should not spend a second on colours.
const HIGHLIGHT_MAX: usize = 1 << 20;

/// A position in a text document: the line index and a byte offset inside that line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct TextPos {
    pub(crate) line: usize,
    pub(crate) col: usize,
}

impl TextPos {
    pub(crate) const fn new(line: usize, col: usize) -> Self {
        Self { line, col }
    }
}

/// A text selection: `anchor` is where it started, `head` the moving end (also the caret).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TextSel {
    pub(crate) anchor: TextPos,
    pub(crate) head: TextPos,
}

impl TextSel {
    pub(crate) const fn caret(at: TextPos) -> Self {
        Self {
            anchor: at,
            head: at,
        }
    }

    pub(crate) const fn is_empty(&self) -> bool {
        self.anchor.line == self.head.line && self.anchor.col == self.head.col
    }

    /// The start and the end, whichever way the selection was dragged.
    pub(crate) fn ordered(&self) -> (TextPos, TextPos) {
        if self.anchor <= self.head {
            (self.anchor, self.head)
        } else {
            (self.head, self.anchor)
        }
    }
}

/// A find hit: line, byte range in it, and whether it is the one the find bar is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct TextHit {
    pub(crate) line: usize,
    pub(crate) start: usize,
    pub(crate) end: usize,
}

/// A line break a file is written with.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Eol {
    #[default]
    Lf,
    Crlf,
    Cr,
}

impl Eol {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Lf => "\n",
            Self::Crlf => "\r\n",
            Self::Cr => "\r",
        }
    }
}

/// The line break a text mostly uses.
pub(crate) fn eol_of(text: &str) -> Eol {
    let bytes = text.as_bytes();
    let (mut crlf, mut lf, mut cr) = (0, 0, 0);
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'\r' if bytes.get(i + 1) == Some(&b'\n') => {
                crlf += 1;
                i += 1;
            }
            b'\r' => cr += 1,
            b'\n' => lf += 1,
            _ => {}
        }
        i += 1;
    }
    if crlf > 0 && crlf >= lf && crlf >= cr {
        Eol::Crlf
    } else if cr > lf && cr > 0 {
        Eol::Cr
    } else {
        Eol::Lf
    }
}

/// What the view draws over the text: the selection, find hits and the caret.
pub(crate) struct TextDecor<'a> {
    pub(crate) sel: Option<TextSel>,
    pub(crate) hits: &'a [TextHit],
    /// Index in `hits` of the hit the find bar is on (drawn as the selection).
    pub(crate) current_hit: Option<usize>,
    /// Draw the caret at the selection's head (edit mode).
    pub(crate) caret: bool,
}

impl TextDecor<'_> {
    /// The selection's range on `line`, when it covers part of it.
    fn sel_on(&self, line: usize, len: usize) -> Option<(usize, usize)> {
        let sel = self.sel?;
        if sel.is_empty() {
            return None;
        }
        let (a, b) = sel.ordered();
        if line < a.line || line > b.line {
            return None;
        }
        let start = if line == a.line { a.col.min(len) } else { 0 };
        let end = if line == b.line { b.col.min(len) } else { len };
        (start < end).then_some((start, end))
    }

    /// The find hits on `line`.
    fn hits_on<'a>(&'a self, line: usize) -> impl Iterator<Item = (usize, usize, bool)> + 'a {
        self.hits
            .iter()
            .enumerate()
            .filter(move |(_, hit)| hit.line == line)
            .map(|(ix, hit)| (hit.start, hit.end, Some(ix) == self.current_hit))
    }
}

#[cfg(test)]
thread_local! {
    /// Line rows built since the last [`take_built_rows_for_test`]: every one is shaped.
    static BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// The last decor pass: `(quads, first x, first y)` in window coordinates.
    static DECOR: std::cell::Cell<(usize, f32, f32)> = const { std::cell::Cell::new((0, 0., 0.)) };
}

/// Tests: line rows built (and so shaped) since the last call.
#[cfg(test)]
pub(crate) fn take_built_rows_for_test() -> usize {
    BUILT.with(|built| built.replace(0))
}

/// Tests: the last decor pass's quad count and first quad origin, in window coordinates.
#[cfg(test)]
pub(crate) fn take_decor_for_test() -> (usize, f32, f32) {
    DECOR.with(|decor| decor.replace((0, 0., 0.)))
}

/// A line's text and highlight ranges, cloned out of the document for a frame.
type Line = (SharedString, Vec<(Range<usize>, Token)>);

/// The head of a text file as loaded in the background, and how to read the rest.
pub(crate) struct TextHead {
    pub(crate) lines: Vec<CodeLine>,
    /// Bytes read for the head, BOM included: the whole file when it was small enough.
    pub(crate) head_len: u64,
    pub(crate) encoding: TextEncoding,
    /// Set when the file goes on past the head and can be read in pieces.
    pub(crate) source: Option<TextSource>,
    /// The file starts with a byte order mark (kept when the editor saves it).
    pub(crate) bom: bool,
    /// The line break the text uses, for the editor's save.
    pub(crate) eol: Eol,
}

/// Where the rest of a text file is.
#[derive(Clone)]
pub(crate) struct TextSource {
    pub(crate) path: PathBuf,
    /// First byte of the text, past any byte order mark
    pub(crate) first: u64,
    pub(crate) encoding: TextEncoding,
    pub(crate) lang: Option<&'static Lang>,
}

/// What the reader thread uses.
pub(crate) struct Reader {
    pub(crate) fs: Arc<dyn Fs>,
    pub(crate) shell: Arc<dyn Shell>,
    pub(crate) tx: flume::Sender<AppEvent>,
}

/// What a document's reader thread reports.
pub(crate) enum TextUpdate {
    /// The file is indexed.
    Index(Arc<LineIndex>),
    /// A block of lines, read; `done` unless it is shown plain until its highlighting is known.
    Block {
        block: usize,
        lines: Vec<CodeLine>,
        done: bool,
    },
    /// Requests dropped because newer ones piled up; asked again if still on screen.
    Skipped(Vec<usize>),
    /// Every block's highlighting can now be worked out: plain blocks are read again.
    Colored,
    /// The file couldn't be indexed: the preview stays with its head.
    Failed,
    /// The whole file, read for the editor.
    EditReady {
        lines: Vec<CodeLine>,
        encoding: TextEncoding,
        bom: bool,
        eol: Eol,
    },
    /// The whole file couldn't be read for the editor (too big, unreadable, not text).
    EditFailed,
    /// A read-only preview's find finished: the hits for query `id`.
    Found { id: u64, hits: Vec<TextHit> },
}

/// A text preview's lines: the head, and the rest of the file once indexed.
pub(crate) struct TextDoc {
    /// The preview generation this was loaded for; its reader's updates carry it.
    pub(crate) generation: u64,
    head: Vec<CodeLine>,
    /// Bytes read for the head, BOM included: the whole file when it was small enough.
    head_len: u64,
    /// Lines of `head` that are whole: the last one is cut when the file goes on past the head.
    head_whole: usize,
    source: Option<TextSource>,
    reader: Option<Reader>,
    file: RefCell<FileState>,
    /// The whole file in memory while Quick Look edits it; drawn instead of the blocks.
    edit: RefCell<Option<EditBuffer>>,
    /// The whole file is being read for the editor.
    edit_loading: std::cell::Cell<bool>,
    /// The head's byte order mark and line break, for the editor.
    bom: bool,
    eol: Eol,
    pane: Rc<RefCell<TextLayout>>,
    look: Rc<RefCell<TextLayout>>,
    /// Stops the reader's index scan once the document is dropped.
    cancel: Arc<AtomicBool>,
}

/// The whole file in memory, changed in Quick Look and written back with Ctrl+S.
struct EditBuffer {
    lines: Vec<CodeLine>,
    /// Bumped on every change, so views derived from the buffer (Markdown's live page) know when
    /// to re-parse it.
    revision: u64,
    /// Undo steps, oldest first; each is the edit the user made.
    undo: Vec<EditStep>,
    /// Steps taken back, newest last.
    redo: Vec<EditStep>,
    /// Removed and inserted bytes the undo stack holds.
    undo_bytes: usize,
    dirty: bool,
    encoding: TextEncoding,
    bom: bool,
    eol: Eol,
}

/// One edit: `removed` was replaced by `inserted` at `at`.
struct EditStep {
    at: TextPos,
    removed: String,
    inserted: String,
}

impl EditBuffer {
    fn new(lines: Vec<CodeLine>, encoding: TextEncoding, bom: bool, eol: Eol) -> Self {
        Self {
            lines,
            revision: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            undo_bytes: 0,
            dirty: false,
            encoding,
            bom,
            eol,
        }
    }

    /// `(line, col)` brought inside the buffer, on a character boundary.
    fn clamp(&self, pos: TextPos) -> TextPos {
        let line = pos.line.min(self.lines.len().saturating_sub(1));
        let text = &self.lines[line].text;
        TextPos::new(line, floor_char(text, pos.col.min(text.len())))
    }

    /// The text from `a` to `b` (both clamped), lines joined with `\n`.
    fn slice(&self, a: TextPos, b: TextPos) -> String {
        let (a, b) = (self.clamp(a), self.clamp(b));
        if a == b {
            return String::new();
        }
        if a.line == b.line {
            return self.lines[a.line].text[a.col..b.col].to_owned();
        }
        let mut text = String::new();
        text.push_str(&self.lines[a.line].text[a.col..]);
        for line in a.line + 1..b.line {
            text.push('\n');
            text.push_str(&self.lines[line].text);
        }
        text.push('\n');
        text.push_str(&self.lines[b.line].text[..b.col]);
        text
    }

    /// Replaces `a..b` with `text`; returns where the caret ends. No undo bookkeeping.
    fn replace_raw(&mut self, a: TextPos, b: TextPos, text: &str) -> TextPos {
        let (a, b) = (self.clamp(a), self.clamp(b));
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        let before = self.lines[a.line].text[..a.col].to_owned();
        let after = self.lines[b.line].text[b.col..].to_owned();
        let mut segments = text.split('\n');
        let first = segments.next().unwrap_or_default();
        let mut lines: Vec<CodeLine> = Vec::new();
        let mut merged = before.clone();
        merged.push_str(first);
        let mut caret = TextPos::new(a.line, merged.len());
        if text.contains('\n') {
            lines.push(CodeLine {
                text: merged.into(),
                marks: Vec::new(),
            });
            let mut last = String::new();
            for segment in segments {
                last = segment.to_owned();
                lines.push(CodeLine {
                    text: segment.into(),
                    marks: Vec::new(),
                });
                caret.line += 1;
            }
            if let Some(last) = lines.last_mut() {
                last.text = SharedString::from(format!("{last}{after}", last = last.text.as_ref()));
            }
            caret.col = last.len();
            let _ = last;
        } else {
            merged.push_str(&after);
            lines.push(CodeLine {
                text: merged.into(),
                marks: Vec::new(),
            });
        }
        self.lines.splice(a.line..=b.line, lines);
        caret
    }

    /// Replaces `a..b` with `text`, remembering how to undo it. Returns the caret.
    fn edit(&mut self, a: TextPos, b: TextPos, text: &str) -> TextPos {
        let removed = self.slice(a, b);
        if removed == text {
            let pos = self.clamp(a);
            return TextPos::new(pos.line, pos.col + text.len());
        }
        let at = self.clamp(a);
        let caret = self.replace_raw(at, b, text);
        self.push_step(EditStep {
            at,
            removed,
            inserted: text.to_owned(),
        });
        self.dirty = true;
        self.revision = self.revision.wrapping_add(1);
        caret
    }

    /// Adds an undo step, merging a run of typing (or of Backspace) into one, and dropping the
    /// oldest while the stack is too big.
    fn push_step(&mut self, step: EditStep) {
        self.redo.clear();
        let merged = if step.inserted.contains('\n') || step.removed.contains('\n') {
            false
        } else if step.removed.is_empty() {
            // Typing on: the last step inserted right before this one.
            self.undo.last().is_some_and(|last| {
                last.removed.is_empty()
                    && last.at.line == step.at.line
                    && last.at.col + last.inserted.len() == step.at.col
            })
        } else if step.inserted.is_empty() {
            // Backspace on: what this removed ends where the last step removed.
            self.undo.last().is_some_and(|last| {
                last.inserted.is_empty()
                    && last.at.line == step.at.line
                    && step.at.col + step.removed.len() == last.at.col
            })
        } else {
            false
        };
        if merged {
            let last = self.undo.last_mut().expect("merged into a step");
            if step.removed.is_empty() {
                last.inserted.push_str(&step.inserted);
            } else {
                last.at = step.at;
                last.removed.insert_str(0, &step.removed);
            }
        } else {
            self.undo.push(step);
        }
        self.undo_bytes = self
            .undo
            .iter()
            .map(|step| step.removed.len() + step.inserted.len())
            .sum();
        while self.undo.len() > UNDO_STEPS || (self.undo_bytes > UNDO_BYTES && self.undo.len() > 1)
        {
            let step = self.undo.remove(0);
            self.undo_bytes -= step.removed.len() + step.inserted.len();
        }
    }

    /// Takes the newest edit back; the caret goes to where it started.
    fn undo(&mut self) -> Option<TextPos> {
        let step = self.undo.pop()?;
        let a = step.at;
        let b = TextPos::new(a.line, a.col + step.inserted.len());
        // The inserted text may span lines: its end is found the same way the buffer holds it.
        let end = self.pos_after(a, &step.inserted);
        let _ = b;
        self.undo_bytes -= step.removed.len() + step.inserted.len();
        let caret = self.replace_raw(a, end, &step.removed);
        self.redo.push(EditStep {
            at: a,
            removed: step.removed,
            inserted: step.inserted,
        });
        self.dirty = true;
        self.revision = self.revision.wrapping_add(1);
        Some(caret)
    }

    /// Re-applies the edit the last undo took back.
    fn redo(&mut self) -> Option<TextPos> {
        let step = self.redo.pop()?;
        let a = step.at;
        let end = self.pos_after(a, &step.removed);
        let caret = self.replace_raw(a, end, &step.inserted);
        self.undo_bytes += step.removed.len() + step.inserted.len();
        self.undo.push(EditStep {
            at: a,
            removed: step.removed,
            inserted: step.inserted,
        });
        self.dirty = true;
        self.revision = self.revision.wrapping_add(1);
        Some(caret)
    }

    /// The position `text.len()` bytes after `at` in the buffer.
    fn pos_after(&self, at: TextPos, text: &str) -> TextPos {
        let segments: Vec<&str> = text.split('\n').collect();
        if segments.len() == 1 {
            return TextPos::new(at.line, at.col + text.len());
        }
        TextPos::new(
            at.line + segments.len() - 1,
            segments.last().map_or(0, |s| s.len()),
        )
    }

    /// The whole text as it would be written: the file's line breaks.
    fn save_text(&self) -> String {
        let eol = self.eol.as_str();
        let mut text = String::new();
        for (ix, line) in self.lines.iter().enumerate() {
            if ix > 0 {
                text.push_str(eol);
            }
            text.push_str(&line.text);
        }
        text
    }
}

/// `col` brought down to the start of the character it lands in.
pub(crate) fn floor_char(text: &str, col: usize) -> usize {
    let mut col = col.min(text.len());
    while col > 0 && !text.is_char_boundary(col) {
        col -= 1;
    }
    col
}

/// The byte offset of the character before `col` (Backspace, and Ctrl+Left).
pub(crate) fn prev_char(text: &str, col: usize) -> usize {
    let col = floor_char(text, col);
    text[..col].chars().next_back().map_or(0, |_| {
        let mut at = col;
        loop {
            at -= 1;
            if text.is_char_boundary(at) {
                return at;
            }
        }
    })
}

/// The byte offset after the character at `col` (Delete).
pub(crate) fn next_char(text: &str, col: usize) -> usize {
    let col = floor_char(text, col);
    text[col..]
        .chars()
        .next()
        .map_or(col, |c| col + c.len_utf8())
}

/// The start of the word before `col` (Ctrl+Left, Ctrl+Backspace).
pub(crate) fn prev_word(text: &str, col: usize) -> usize {
    let col = floor_char(text, col);
    let mut at = col;
    while at > 0 {
        let before = prev_char(text, at);
        if !text[before..at].chars().all(char::is_whitespace) {
            break;
        }
        at = before;
    }
    while at > 0 {
        let before = prev_char(text, at);
        if text[before..at].chars().all(char::is_whitespace) {
            break;
        }
        at = before;
    }
    at
}

/// The end of the word at or after `col` (Ctrl+Right).
pub(crate) fn next_word(text: &str, col: usize) -> usize {
    let mut at = floor_char(text, col);
    while at < text.len() {
        let after = next_char(text, at);
        if !text[at..after].chars().all(char::is_whitespace) {
            break;
        }
        at = after;
    }
    while at < text.len() {
        let after = next_char(text, at);
        if text[at..after].chars().all(char::is_whitespace) {
            break;
        }
        at = after;
    }
    at
}

/// A word's range around `col` (double click): whitespace runs count as words, punctuation does not.
pub(crate) fn word_at(text: &str, col: usize) -> (usize, usize) {
    let col = floor_char(text, col);
    let class = |ch: char| {
        if ch.is_whitespace() {
            0
        } else if ch.is_alphanumeric() || ch == '_' {
            1
        } else {
            2
        }
    };
    let pick = |ch: Option<char>| ch.map_or(3, class);
    let at = if col < text.len() {
        text[col..].chars().next()
    } else {
        text[..col].chars().next_back()
    };
    let kind = pick(at);
    let mut start = col;
    while start > 0 {
        let before = prev_char(text, start);
        let ch = text[before..start].chars().next();
        if pick(ch) != kind {
            break;
        }
        start = before;
    }
    let mut end = if col < text.len() {
        next_char(text, col)
    } else {
        col
    };
    while end < text.len() {
        let ch = text[end..].chars().next();
        if pick(ch) != kind {
            break;
        }
        end = next_char(text, end);
    }
    (start, end)
}

/// Reads a whole local text file for the editor.
struct EditJob {
    path: PathBuf,
    fs: Arc<dyn Fs>,
    shell: Arc<dyn Shell>,
    tx: flume::Sender<AppEvent>,
    generation: u64,
    limit: u64,
    /// Highlighting is for code: `None` for plain text (and for the parts past the cap).
    lang: Option<&'static Lang>,
    cancel: Arc<AtomicBool>,
}

impl EditJob {
    fn run(self) {
        let update = self.load();
        let _ = self.tx.send(AppEvent::PreviewText {
            generation: self.generation,
            update,
        });
    }

    fn load(&self) -> TextUpdate {
        let Ok(bytes) = self.fs.read(&self.path, self.limit) else {
            return TextUpdate::EditFailed;
        };
        let legacy = |bytes: &[u8]| self.shell.decode_ansi(bytes);
        let Some((text, encoding)) = decode_text(&bytes, &legacy) else {
            return TextUpdate::EditFailed;
        };
        if self.cancel.load(Ordering::Relaxed) {
            return TextUpdate::EditFailed;
        }
        let bom = bom_len(&bytes) > 0;
        let eol = eol_of(&text);
        let marks = if bytes.len() <= HIGHLIGHT_MAX {
            self.lang.map_or_default(|lang| highlight(&text, lang))
        } else {
            Vec::new()
        };
        TextUpdate::EditReady {
            lines: split_lines(&text, &marks),
            encoding,
            bom,
            eol,
        }
    }
}

enum FileState {
    /// Only the head so far
    Head,
    /// Indexing; the reader takes block requests here once done
    Indexing(flume::Sender<usize>),
    Indexed(Indexed),
    /// Couldn't be indexed: the head is all there is
    Failed,
}

struct Indexed {
    index: Arc<LineIndex>,
    requests: flume::Sender<usize>,
    blocks: HashMap<usize, Slot>,
    /// Blocks can be highlighted (or need not be): plain ones are read again.
    colored: bool,
    /// Counts the frames that asked for lines, for dropping the blocks least recently shown.
    tick: u64,
}

enum Slot {
    Pending,
    Ready {
        lines: Vec<CodeLine>,
        /// False while shown plain until its highlighting is known
        done: bool,
        /// Asked for again, colored
        again: bool,
        used: u64,
        bytes: usize,
    },
}

impl TextDoc {
    pub(crate) fn new(generation: u64, head: TextHead, reader: Option<Reader>) -> Self {
        let head_whole = if head.source.is_some() {
            head.lines.len().saturating_sub(1)
        } else {
            head.lines.len()
        };
        Self {
            generation,
            head: head.lines,
            head_len: head.head_len,
            head_whole,
            source: head.source.filter(|_| reader.is_some()),
            reader,
            file: RefCell::new(FileState::Head),
            edit: RefCell::new(None),
            edit_loading: std::cell::Cell::new(false),
            bom: head.bom,
            eol: head.eol,
            pane: Rc::default(),
            look: Rc::default(),
            cancel: Arc::default(),
        }
    }

    /// Lines in the view: the head's until the file is indexed; the buffer while it is edited.
    pub(crate) fn count(&self) -> usize {
        if let Some(edit) = &*self.edit.borrow() {
            return edit.lines.len();
        }
        match &*self.file.borrow() {
            FileState::Indexed(file) => file.index.len(),
            _ => self.head.len(),
        }
    }

    /// Bytes in the view, counting one newline between lines.
    pub(crate) fn text_bytes(&self) -> usize {
        (0..self.count()).map(|ix| self.len_of(ix) + 1).sum()
    }

    /// Tests: the head's text, lines joined with `\n`.
    #[cfg(test)]
    pub(crate) fn head_text(&self) -> String {
        self.head
            .iter()
            .map(|l| l.text.as_ref())
            .collect::<Vec<_>>()
            .join("\n")
    }

    const fn layout(&self, large: bool) -> &Rc<RefCell<TextLayout>> {
        if large { &self.look } else { &self.pane }
    }

    /// Bytes of line `ix` (about its characters), for estimating how it wraps.
    fn len_of(&self, ix: usize) -> usize {
        if let Some(edit) = &*self.edit.borrow() {
            return edit.lines.get(ix).map_or(0, |l| l.text.len());
        }
        if ix >= self.head_whole
            && let FileState::Indexed(file) = &*self.file.borrow()
        {
            let len = file.index.line_len(ix).min(LINE_MAX);
            return match file.index.encoding() {
                TextEncoding::Utf16Le | TextEncoding::Utf16Be => len / 2,
                TextEncoding::Utf8 | TextEncoding::Legacy => len,
            };
        }
        self.head.get(ix).map_or(0, |l| l.text.len())
    }

    /// Line `ix` to draw; `None` while its block is being read.
    fn line(&self, ix: usize) -> Option<Line> {
        if let Some(edit) = &*self.edit.borrow() {
            return edit
                .lines
                .get(ix)
                .map(|l| (l.text.clone(), l.marks.clone()));
        }
        let copy = |l: &CodeLine| (l.text.clone(), l.marks.clone());
        if ix >= self.head_whole
            && let FileState::Indexed(file) = &*self.file.borrow()
        {
            return match file.blocks.get(&(ix / BLOCK)) {
                // A line the file no longer had when read: empty.
                Some(Slot::Ready { lines, .. }) => Some(
                    lines
                        .get(ix % BLOCK)
                        .map_or_else(|| (SharedString::default(), Vec::new()), copy),
                ),
                _ => None,
            };
        }
        self.head.get(ix).map(copy)
    }

    /// The view lays out `lines`: read the blocks it lacks, and index the file once the view
    /// nears the end of the head.
    fn want(&self, lines: Range<usize>) {
        if self.edit.borrow().is_some() {
            return;
        }
        let mut file = self.file.borrow_mut();
        if matches!(*file, FileState::Head) {
            if lines.end + INDEX_AHEAD >= self.head.len()
                && let Some((source, reader)) = self.source.as_ref().zip(self.reader.as_ref())
            {
                *file = FileState::Indexing(self.start_reader(source, reader));
            }
        } else if let FileState::Indexed(indexed) = &mut *file {
            indexed.want(lines.start.max(self.head_whole)..lines.end);
        }
    }

    /// Starts the reader thread; returns where to send it block requests.
    fn start_reader(&self, source: &TextSource, reader: &Reader) -> flume::Sender<usize> {
        let (requests, receiver) = flume::unbounded();
        let job = ReadJob {
            source: source.clone(),
            fs: Arc::clone(&reader.fs),
            shell: Arc::clone(&reader.shell),
            tx: reader.tx.clone(),
            generation: self.generation,
            cancel: Arc::clone(&self.cancel),
        };
        spawn_thread("preview-text", move || job.run(&receiver));
        requests
    }

    /// Takes in what the reader thread sent.
    pub(crate) fn apply(&self, update: TextUpdate) {
        match update {
            TextUpdate::EditReady {
                lines,
                encoding,
                bom,
                eol,
            } => {
                self.edit_loading.set(false);
                *self.edit.borrow_mut() = Some(EditBuffer::new(lines, encoding, bom, eol));
                return;
            }
            TextUpdate::EditFailed => {
                self.edit_loading.set(false);
                return;
            }
            TextUpdate::Found { .. } => return,
            _ => {}
        }
        let mut file = self.file.borrow_mut();
        let state = std::mem::replace(&mut *file, FileState::Failed);
        *file = match (state, update) {
            (FileState::Indexing(requests), TextUpdate::Index(index)) => {
                FileState::Indexed(Indexed {
                    index,
                    requests,
                    blocks: HashMap::new(),
                    colored: self.source.as_ref().is_none_or(|s| s.lang.is_none()),
                    tick: 0,
                })
            }
            (FileState::Indexing(_), TextUpdate::Failed) => FileState::Failed,
            (FileState::Indexed(mut indexed), update) => {
                indexed.apply(update);
                FileState::Indexed(indexed)
            }
            (state, _) => state,
        };
    }

    /// Tests: whether the whole file is indexed.
    #[cfg(test)]
    pub(crate) fn indexed_for_test(&self) -> bool {
        matches!(&*self.file.borrow(), FileState::Indexed(_))
    }

    /// Tests: line `ix`'s text, if it has been read.
    #[cfg(test)]
    pub(crate) fn line_for_test(&self, ix: usize) -> Option<String> {
        self.line(ix).map(|(text, _)| text.to_string())
    }

    /// Whether the whole file is in memory for editing.
    pub(crate) fn editing(&self) -> bool {
        self.edit.borrow().is_some()
    }

    /// Whether a whole-file read for the editor is on its way.
    /// Starts editing: a file that fits the head is editable at once, a longer local one is read
    /// whole in the background ([`EditJob`]), and the rest stay read-only.
    pub(crate) fn begin_edit(&self, size: u64) -> EditStart {
        if self.editing() {
            return EditStart::Ready;
        }
        if size > EDIT_MAX {
            return EditStart::TooBig;
        }
        if self.edit_loading.get() {
            return EditStart::Loading;
        }
        if let Some(source) = &self.source {
            let Some(reader) = &self.reader else {
                return EditStart::Unavailable;
            };
            self.edit_loading.set(true);
            let job = EditJob {
                path: source.path.clone(),
                fs: Arc::clone(&reader.fs),
                shell: Arc::clone(&reader.shell),
                tx: reader.tx.clone(),
                generation: self.generation,
                limit: EDIT_MAX,
                lang: source.lang,
                cancel: Arc::clone(&self.cancel),
            };
            spawn_thread("preview-edit", move || job.run());
            return EditStart::Loading;
        }
        // No source: either the head is the whole file, or it was cut because the file lives on
        // a server or a share, where reading it whole is not offered.
        if size > self.head_text_len() {
            return EditStart::Unavailable;
        }
        *self.edit.borrow_mut() = Some(EditBuffer::new(
            self.head
                .iter()
                .map(|line| CodeLine {
                    text: line.text.clone(),
                    marks: line.marks.clone(),
                })
                .collect(),
            self.head_encoding(),
            self.bom,
            self.eol,
        ));
        EditStart::Ready
    }

    /// Byte size the head covers, near enough to tell a whole file from a cut one.
    fn head_text_len(&self) -> u64 {
        self.head_len
    }

    fn head_encoding(&self) -> TextEncoding {
        self.source
            .as_ref()
            .map_or(TextEncoding::Utf8, |source| source.encoding)
    }

    /// Line `ix`'s text, when it is in memory.
    pub(crate) fn line_text(&self, ix: usize) -> Option<String> {
        self.line(ix).map(|(text, _)| text.to_string())
    }

    /// Rendered length of line `ix` in bytes, when loaded.
    pub(crate) fn loaded_len(&self, ix: usize) -> Option<usize> {
        self.line(ix).map(|(text, _)| text.len())
    }

    /// The text from `a` to `b`, when every line it touches is in memory (copy).
    pub(crate) fn text_in(&self, a: TextPos, b: TextPos) -> Option<String> {
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        if a == b {
            return Some(String::new());
        }
        let mut text = String::new();
        for line in a.line..=b.line {
            let body = self.line_text(line)?;
            let start = if line == a.line {
                floor_char(&body, a.col)
            } else {
                0
            };
            let end = if line == b.line {
                floor_char(&body, b.col)
            } else {
                body.len()
            };
            if line > a.line {
                text.push('\n');
            }
            text.push_str(&body[start..end]);
        }
        Some(text)
    }

    /// The whole text, when every line is in memory (tests read the buffer through this).
    #[cfg(test)]
    pub(crate) fn all_text(&self) -> Option<String> {
        let count = self.count();
        let mut text = String::new();
        for line in 0..count {
            if line > 0 {
                text.push('\n');
            }
            text.push_str(&self.line_text(line)?);
        }
        Some(text)
    }

    /// The whole text's length in UTF-16 units, lines joined with `\n` (the input handler).
    pub(crate) fn utf16_len(&self) -> usize {
        let count = self.count();
        let mut len = count.saturating_sub(1);
        for line in 0..count {
            if let Some((text, _)) = self.line(line) {
                len += text.encode_utf16().count();
            }
        }
        len
    }

    /// Where `pos` is in the whole text's UTF-16 units.
    pub(crate) fn pos_to_utf16(&self, pos: TextPos) -> usize {
        let mut offset = 0;
        for line in 0..pos.line.min(self.count()) {
            if let Some((text, _)) = self.line(line) {
                offset += text.encode_utf16().count() + 1;
            }
        }
        if let Some((text, _)) = self.line(pos.line) {
            let col = floor_char(&text, pos.col.min(text.len()));
            offset += text[..col].encode_utf16().count();
        }
        offset
    }

    /// The position at UTF-16 unit `index` of the whole text; the nearest character boundary.
    pub(crate) fn utf16_to_pos(&self, index: usize) -> TextPos {
        let count = self.count();
        let mut index = index;
        for line in 0..count {
            let Some((text, _)) = self.line(line) else {
                return TextPos::new(line, 0);
            };
            let units = text.encode_utf16().count();
            if index <= units {
                let mut at = 0;
                for (byte, ch) in text.char_indices() {
                    if at >= index {
                        return TextPos::new(line, byte);
                    }
                    at += ch.len_utf16();
                    if at > index {
                        return TextPos::new(line, byte);
                    }
                }
                return TextPos::new(line, text.len());
            }
            // The line's break.
            index -= units + 1;
        }
        TextPos::new(count.saturating_sub(1), usize::MAX)
    }

    /// Replaces `a..b` with `text`; `None` when not editing. Returns the caret.
    pub(crate) fn edit_replace(&self, a: TextPos, b: TextPos, text: &str) -> Option<TextPos> {
        let mut edit = self.edit.borrow_mut();
        edit.as_mut().map(|edit| edit.edit(a, b, text))
    }

    /// Takes the newest edit back; `None` when not editing or nothing to undo.
    pub(crate) fn edit_undo(&self) -> Option<TextPos> {
        self.edit.borrow_mut().as_mut()?.undo()
    }

    /// Re-applies the edit the last undo took back.
    pub(crate) fn edit_redo(&self) -> Option<TextPos> {
        self.edit.borrow_mut().as_mut()?.redo()
    }

    /// Changes with every edit of the buffer; `None` when nothing is being edited.
    pub(crate) fn edit_revision(&self) -> Option<u64> {
        self.edit.borrow().as_ref().map(|edit| edit.revision)
    }

    /// Whether the buffer has changes the file doesn't.
    pub(crate) fn edit_dirty(&self) -> bool {
        self.edit.borrow().as_ref().is_some_and(|edit| edit.dirty)
    }

    /// The file was written: the buffer matches it now.
    pub(crate) fn edit_saved(&self) {
        if let Some(edit) = self.edit.borrow_mut().as_mut() {
            edit.dirty = false;
        }
    }

    /// Throws the buffer away (closing the preview, or giving up on a failed read).
    pub(crate) fn edit_discard(&self) {
        self.edit_loading.set(false);
        *self.edit.borrow_mut() = None;
    }

    /// The bytes to write for the buffer: the file's line breaks, encoding and BOM.
    pub(crate) fn edit_bytes(&self, shell: &dyn Shell) -> Option<Vec<u8>> {
        let edit = self.edit.borrow();
        let edit = edit.as_ref()?;
        let text = edit.save_text();
        Some(match edit.encoding {
            TextEncoding::Utf8 => {
                let mut bytes = Vec::with_capacity(text.len() + 3);
                if edit.bom {
                    bytes.extend_from_slice(&[0xEF, 0xBB, 0xBF]);
                }
                bytes.extend_from_slice(text.as_bytes());
                bytes
            }
            TextEncoding::Utf16Le => {
                let mut bytes = Vec::with_capacity(text.len() * 2 + 2);
                if edit.bom {
                    bytes.extend_from_slice(&[0xFF, 0xFE]);
                }
                for unit in text.encode_utf16() {
                    bytes.extend_from_slice(&unit.to_le_bytes());
                }
                bytes
            }
            TextEncoding::Utf16Be => {
                let mut bytes = Vec::with_capacity(text.len() * 2 + 2);
                if edit.bom {
                    bytes.extend_from_slice(&[0xFE, 0xFF]);
                }
                for unit in text.encode_utf16() {
                    bytes.extend_from_slice(&unit.to_be_bytes());
                }
                bytes
            }
            TextEncoding::Legacy => shell.encode_ansi(&text),
        })
    }

    /// Finds `query` in the buffer (edit mode); `None` when not editing.
    pub(crate) fn find_in_buffer(&self, query: &str) -> Option<Vec<TextHit>> {
        let edit = self.edit.borrow();
        let edit = edit.as_ref()?;
        Some(find_in_lines(
            edit.lines.iter().map(|line| line.text.as_ref()),
            query,
        ))
    }
}

/// Result of asking a document to start editing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum EditStart {
    /// The whole file is in memory now.
    Ready,
    /// The whole file is being read; the editor opens when [`TextUpdate::EditReady`] arrives.
    Loading,
    /// Over [`EDIT_MAX`].
    TooBig,
    /// The file can't be read whole here (a server or share, or it isn't text).
    Unavailable,
}

/// Finds `query` in `lines`, line by line, ASCII case-insensitively (other text exactly).
pub(crate) fn find_in_lines<'a>(lines: impl Iterator<Item = &'a str>, query: &str) -> Vec<TextHit> {
    let mut hits = Vec::new();
    if query.is_empty() {
        return hits;
    }
    for (line, text) in lines.enumerate() {
        for start in hit_positions(text, query) {
            hits.push(TextHit {
                line,
                start,
                end: start + query.len(),
            });
            if hits.len() >= FIND_HITS {
                return hits;
            }
        }
    }
    hits
}

/// Where `query` sits in `text`, ASCII case-insensitively (other text exactly).
fn hit_positions(text: &str, query: &str) -> Vec<usize> {
    if query.is_ascii() {
        let needle = query.as_bytes();
        let hay = text.as_bytes();
        let mut hits = Vec::new();
        if needle.len() > hay.len() {
            return hits;
        }
        for start in 0..=hay.len() - needle.len() {
            // An ASCII byte never starts inside a UTF-8 character, so a match is on a boundary.
            if hay[start..start + needle.len()]
                .iter()
                .zip(needle)
                .all(|(a, b)| a.eq_ignore_ascii_case(b))
            {
                hits.push(start);
            }
        }
        hits
    } else {
        text.match_indices(query).map(|(start, _)| start).collect()
    }
}

/// Hits the find bar keeps before it stops counting.
const FIND_HITS: usize = 5_000;
/// Bytes a read-only preview's find reads before giving up on the rest.
const FIND_MAX: u64 = 16 << 20;

/// Scans a file for the find bar while the preview is read-only.
pub(crate) struct FindJob {
    pub(crate) path: PathBuf,
    pub(crate) fs: Arc<dyn Fs>,
    pub(crate) shell: Arc<dyn Shell>,
    pub(crate) tx: flume::Sender<AppEvent>,
    pub(crate) generation: u64,
    /// The query this scans for; newer queries give a newer id and drop this one's hits.
    pub(crate) id: u64,
    pub(crate) query: String,
    pub(crate) cancel: Arc<AtomicBool>,
}

impl FindJob {
    pub(crate) fn run(self) {
        let hits = self.find();
        if self.cancel.load(Ordering::Relaxed) {
            return;
        }
        let _ = self.tx.send(AppEvent::PreviewText {
            generation: self.generation,
            update: TextUpdate::Found { id: self.id, hits },
        });
    }

    fn find(&self) -> Vec<TextHit> {
        let Some((text, cut)) = read_text_capped(&*self.fs, &self.path, &*self.shell, FIND_MAX)
        else {
            return Vec::new();
        };
        // A read that stopped at the limit may end mid-line: the last line is not searched.
        let text = if cut {
            text.rsplit_once('\n').map_or("", |(head, _)| head)
        } else {
            &text
        };
        let lines = text
            .split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line));
        find_in_lines(lines, &self.query)
    }
}

/// Reads up to `cap` bytes of a text file and decodes them, for a selection or a find.
/// `true` says the read stopped at `cap`, so the text may end mid-line.
fn read_text_capped(
    fs: &dyn Fs,
    path: &std::path::Path,
    shell: &dyn Shell,
    cap: u64,
) -> Option<(String, bool)> {
    use std::io::Read as _;
    let file = fs.open_sequential(path).ok()?;
    let mut bytes = Vec::new();
    let read = file.take(cap).read_to_end(&mut bytes).ok()?;
    let cut = read as u64 >= cap;
    let legacy = |bytes: &[u8]| shell.decode_ansi(bytes);
    decode_text(&bytes, &legacy).map(|(text, _)| (text, cut))
}

/// Copies a selection whose lines aren't in memory: reads the file, takes the lines, sends them.
pub(crate) struct CopyJob {
    pub(crate) path: PathBuf,
    pub(crate) fs: Arc<dyn Fs>,
    pub(crate) shell: Arc<dyn Shell>,
    pub(crate) tx: flume::Sender<AppEvent>,
    pub(crate) generation: u64,
    pub(crate) token: u64,
    pub(crate) start: TextPos,
    pub(crate) end: TextPos,
}

impl CopyJob {
    pub(crate) fn run(self) {
        let text = read_text_capped(&*self.fs, &self.path, &*self.shell, FIND_MAX)
            .map(|(text, _)| slice_text(&text, self.start, self.end));
        let _ = self.tx.send(AppEvent::TextCopied {
            generation: self.generation,
            token: self.token,
            text,
        });
    }
}

/// Lines `start..end` of `text`, joined with `\n` (the same lines the viewer splits into).
fn slice_text(text: &str, start: TextPos, end: TextPos) -> String {
    let (start, end) = if start <= end {
        (start, end)
    } else {
        (end, start)
    };
    let lines: Vec<&str> = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    if start == end {
        return String::new();
    }
    let mut out = String::new();
    for line in start.line..=end.line {
        let Some(body) = lines.get(line) else {
            break;
        };
        let a = if line == start.line {
            floor_char(body, start.col)
        } else {
            0
        };
        let b = if line == end.line {
            floor_char(body, end.col)
        } else {
            body.len()
        };
        if line > start.line {
            out.push('\n');
        }
        out.push_str(&body[a..b]);
    }
    out
}

/// Writes an editor buffer to its file on a background thread.
pub(crate) fn save_in_background(
    fs: Arc<dyn Fs>,
    path: PathBuf,
    bytes: Vec<u8>,
    generation: u64,
    tx: flume::Sender<AppEvent>,
) {
    spawn_thread("preview-save", move || {
        let result = fs.write(&path, &bytes).map_err(|err| err.to_string());
        let _ = tx.send(AppEvent::TextSaved { generation, result });
    });
}

/// Reads a selection in the background and copies it ([`CopyJob`]).
pub(crate) fn copy_in_background(job: CopyJob) {
    spawn_thread("preview-copy", move || job.run());
}

/// Scans the file for the find bar in the background ([`FindJob`]).
pub(crate) fn find_in_background(job: FindJob) {
    spawn_thread("preview-find", move || job.run());
}

impl Drop for TextDoc {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

impl Indexed {
    fn want(&mut self, lines: Range<usize>) {
        if lines.is_empty() {
            return;
        }
        self.tick += 1;
        let blocks = lines.start / BLOCK..=(lines.end - 1) / BLOCK;
        for block in blocks.clone() {
            match self.blocks.entry(block) {
                Entry::Vacant(slot) => {
                    slot.insert(Slot::Pending);
                    let _ = self.requests.send(block);
                }
                Entry::Occupied(mut slot) => {
                    if let Slot::Ready {
                        used, done, again, ..
                    } = slot.get_mut()
                    {
                        *used = self.tick;
                        if self.colored && !*done && !*again {
                            *again = true;
                            let _ = self.requests.send(block);
                        }
                    }
                }
            }
        }
        self.evict(&blocks);
    }

    /// Drops the blocks least recently shown while over the budget, never those on screen.
    fn evict(&mut self, keep: &std::ops::RangeInclusive<usize>) {
        loop {
            let bytes: usize = self
                .blocks
                .values()
                .map(|slot| match slot {
                    Slot::Ready { bytes, .. } => *bytes,
                    Slot::Pending => 0,
                })
                .sum();
            if self.blocks.len() <= CACHE_BLOCKS && bytes <= CACHE_BYTES {
                return;
            }
            let oldest = self
                .blocks
                .iter()
                .filter_map(|(block, slot)| match slot {
                    Slot::Ready { used, .. } if !keep.contains(block) => Some((*used, *block)),
                    _ => None,
                })
                .min()
                .map(|(_, block)| block);
            let Some(oldest) = oldest else { return };
            self.blocks.remove(&oldest);
        }
    }

    fn apply(&mut self, update: TextUpdate) {
        match update {
            TextUpdate::Block { block, lines, done } => {
                let bytes = lines.iter().map(|l| l.text.len()).sum();
                self.blocks.insert(
                    block,
                    Slot::Ready {
                        lines,
                        done,
                        again: false,
                        used: self.tick,
                        bytes,
                    },
                );
            }
            TextUpdate::Skipped(blocks) => {
                for block in blocks {
                    if matches!(self.blocks.get(&block), Some(Slot::Pending)) {
                        self.blocks.remove(&block);
                    }
                }
            }
            TextUpdate::Colored => self.colored = true,
            TextUpdate::Index(_)
            | TextUpdate::Failed
            | TextUpdate::EditReady { .. }
            | TextUpdate::EditFailed
            | TextUpdate::Found { .. } => {}
        }
    }
}

/// A document's reader thread: indexes the file, then reads blocks as asked.
struct ReadJob {
    source: TextSource,
    fs: Arc<dyn Fs>,
    shell: Arc<dyn Shell>,
    tx: flume::Sender<AppEvent>,
    generation: u64,
    cancel: Arc<AtomicBool>,
}

impl ReadJob {
    fn send(&self, update: TextUpdate) {
        let _ = self.tx.send(AppEvent::PreviewText {
            generation: self.generation,
            update,
        });
    }

    fn run(&self, requests: &flume::Receiver<usize>) {
        let index = self.fs.open(&self.source.path).and_then(|mut file| {
            file.seek(SeekFrom::Start(self.source.first))?;
            LineIndex::build(
                &mut *file,
                self.source.first,
                self.source.encoding,
                &self.cancel,
            )
        });
        let index = match index {
            Ok(Some(index)) => Arc::new(index),
            Ok(None) => return,
            Err(err) => {
                log::warn!("preview: couldn't index the text: {err}");
                self.send(TextUpdate::Failed);
                return;
            }
        };
        log::debug!(
            "preview: indexed {} lines ({} KB of offsets)",
            index.len(),
            index.heap_bytes() / 1024
        );
        self.send(TextUpdate::Index(Arc::clone(&index)));
        let carries = if let Some(lang) = self.source.lang {
            let Some(carries) = self.carries(&index, lang, requests) else {
                return;
            };
            carries
        } else {
            Vec::new()
        };
        while let Ok(first) = requests.recv() {
            let mut batch = vec![first];
            batch.extend(requests.try_iter());
            self.serve(&index, batch, &carries);
        }
    }

    /// Where each block starts for the highlighter, worked out block by block from the top.
    /// Requests for the screen are served in between. `None` once the document is gone.
    fn carries(
        &self,
        index: &LineIndex,
        lang: &'static Lang,
        requests: &flume::Receiver<usize>,
    ) -> Option<Vec<Carry>> {
        let blocks = index.len().div_ceil(BLOCK);
        let mut carries = Vec::with_capacity(blocks);
        let mut carry = Carry::Code;
        let mut file = self.fs.open(&self.source.path).ok();
        for block in 0..blocks {
            if self.cancel.load(Ordering::Relaxed) || requests.is_disconnected() {
                return None;
            }
            let batch: Vec<usize> = requests.try_iter().collect();
            if !batch.is_empty() {
                self.serve(index, batch, &carries);
            }
            carries.push(carry);
            carry = file
                .as_mut()
                .and_then(|file| self.read(&mut **file, index, block).ok())
                .map_or(Carry::Code, |texts| {
                    highlight_from(&texts.join("\n"), lang, carry).1
                });
        }
        self.send(TextUpdate::Colored);
        Some(carries)
    }

    /// Reads the asked blocks, the newest first; when many piled up, only the newest few.
    fn serve(&self, index: &LineIndex, batch: Vec<usize>, carries: &[Carry]) {
        let mut newest: Vec<usize> = Vec::new();
        for block in batch.into_iter().rev() {
            if !newest.contains(&block) {
                newest.push(block);
            }
        }
        let skipped = newest.split_off(newest.len().min(QUEUE_KEEP));
        if !skipped.is_empty() {
            self.send(TextUpdate::Skipped(skipped));
        }
        let mut file = self.fs.open(&self.source.path).ok();
        for block in newest {
            let texts = file
                .as_mut()
                .and_then(|file| self.read(&mut **file, index, block).ok())
                .unwrap_or_default();
            let carry = self.source.lang.zip(carries.get(block).copied());
            self.send(TextUpdate::Block {
                block,
                lines: code_lines(texts, carry),
                done: self.source.lang.is_none() || carry.is_some(),
            });
        }
    }

    fn read<R: Read + Seek + ?Sized>(
        &self,
        file: &mut R,
        index: &LineIndex,
        block: usize,
    ) -> std::io::Result<Vec<String>> {
        let legacy = |bytes: &[u8]| self.shell.decode_ansi(bytes);
        read_lines(
            file,
            index,
            block * BLOCK..(block + 1) * BLOCK,
            LINE_MAX,
            &legacy,
        )
    }
}

/// Lines read from the file, highlighted from `color`'s carry when given.
fn code_lines(texts: Vec<String>, color: Option<(&Lang, Carry)>) -> Vec<CodeLine> {
    let Some((lang, carry)) = color else {
        return texts
            .into_iter()
            .map(|text| CodeLine {
                text: text.into(),
                marks: Vec::new(),
            })
            .collect();
    };
    let joined = texts.join("\n");
    let (marks, _) = highlight_from(&joined, lang, carry);
    let mut at = 0;
    let spans = texts.iter().map(|text| {
        let span = (at, at + text.len());
        at += text.len() + 1;
        span
    });
    lines_with_marks(&joined, spans, &marks)
}

/// What a layout model's estimates were made for; any change starts it over.
#[derive(Clone, Copy, PartialEq)]
struct LayoutKey {
    line_h: Pixels,
    text_w: Pixels,
    wrap: bool,
    count: usize,
}

/// A view's model of its lines' heights, in rows.
#[derive(Default)]
pub(crate) struct TextLayout {
    key: Option<LayoutKey>,
    /// Characters per row for the estimates; 0 while unknown (one row a line)
    per_row: usize,
    /// Rows of the lines laid out so far, where they differ from the estimate
    measured: HashMap<usize, u32>,
    /// Rows of each run of [`LAYOUT_RUN`] lines: estimates, corrected by `measured`
    runs: Vec<u64>,
    /// First line on screen at the last frame
    anchor: usize,
    /// Rows to scroll by at the next frame, so the first line on screen stays where it is
    shift: i64,
    /// Without wrapping: the widest text laid out, so the sideways range only grows
    widest: Pixels,
}

/// The lines a frame lays out.
struct Plan {
    /// First line laid out (above the screen)
    start: usize,
    /// First line on screen and the row it starts at
    anchor: usize,
    anchor_y: u64,
    /// After the last line laid out
    end: usize,
    /// Rows of the whole text
    total: u64,
}

impl TextLayout {
    /// Estimated rows of a line `len` bytes long.
    fn est(&self, len: usize) -> u32 {
        if self.per_row == 0 {
            1
        } else {
            len.div_ceil(self.per_row).max(1) as u32
        }
    }

    fn rows(&self, ix: usize, len: &dyn Fn(usize) -> usize) -> u32 {
        self.measured
            .get(&ix)
            .copied()
            .unwrap_or_else(|| self.est(len(ix)))
    }

    /// Row line `ix` starts at.
    fn y_of(&self, ix: usize, len: &dyn Fn(usize) -> usize) -> u64 {
        let run = ix / LAYOUT_RUN;
        let before: u64 = self.runs.iter().take(run).sum();
        before
            + (run * LAYOUT_RUN..ix)
                .map(|j| u64::from(self.rows(j, len)))
                .sum::<u64>()
    }

    /// Makes the model fit `key`, keeping the first line on screen where it is.
    fn prepare(&mut self, key: LayoutKey, per_row: usize, len: &dyn Fn(usize) -> usize) {
        if self.key == Some(key) {
            return;
        }
        let was = self.key.map(|_| self.y_of(self.anchor, len));
        // Text is as wide at any view width; only a new text size changes it.
        if self.key.is_none_or(|old| old.line_h != key.line_h) {
            self.widest = Pixels::ZERO;
        }
        self.key = Some(key);
        self.per_row = if key.wrap { per_row } else { 0 };
        self.measured.clear();
        // Unwrapped (or before the width is known) every line is one row: no need to look at
        // each line's length. Wrapped, this goes through every line once per width.
        self.runs = (0..key.count.div_ceil(LAYOUT_RUN))
            .map(|run| {
                let lines = run * LAYOUT_RUN..((run + 1) * LAYOUT_RUN).min(key.count);
                if self.per_row == 0 {
                    lines.len() as u64
                } else {
                    lines.map(|ix| u64::from(self.est(len(ix)))).sum()
                }
            })
            .collect();
        self.anchor = self.anchor.min(key.count.saturating_sub(1));
        if let Some(was) = was {
            self.shift += rows_between(was, self.y_of(self.anchor, len));
        }
    }

    /// Forgets the heights of lines far from the screen once too many are remembered.
    fn forget_far(&mut self, len: &dyn Fn(usize) -> usize) {
        if self.measured.len() <= MEASURED_MAX {
            return;
        }
        let anchor = self.anchor;
        let far: Vec<(usize, u32)> = self
            .measured
            .iter()
            .filter(|&(&ix, _)| ix.abs_diff(anchor) > MEASURED_KEEP)
            .map(|(&ix, &rows)| (ix, rows))
            .collect();
        for (ix, rows) in far {
            self.measured.remove(&ix);
            let delta = i64::from(self.est(len(ix))) - i64::from(rows);
            self.adjust(ix, delta);
        }
    }

    /// Line `ix` takes `delta` rows more than the model had.
    fn adjust(&mut self, ix: usize, delta: i64) {
        if let Some(run) = self.runs.get_mut(ix / LAYOUT_RUN) {
            *run = run.saturating_add_signed(delta);
        }
        if ix < self.anchor {
            self.shift += delta;
        }
    }

    /// Line `ix` was laid out `rows` rows tall; `est` is what the model had for it unmeasured.
    fn record(&mut self, ix: usize, rows: u32, est: u32) {
        let old = self.measured.get(&ix).copied().unwrap_or(est);
        if old == rows {
            return;
        }
        if rows == est {
            self.measured.remove(&ix);
        } else {
            self.measured.insert(ix, rows);
        }
        self.adjust(ix, i64::from(rows) - i64::from(old));
    }

    /// The lines to lay out for a view whose top is at row `row_at`, `view_rows` tall.
    fn plan(
        &mut self,
        count: usize,
        row_at: u64,
        view_rows: u64,
        len: &dyn Fn(usize) -> usize,
    ) -> Plan {
        let total: u64 = self.runs.iter().sum();
        // The line holding row `row_at`: whole runs first, then line by line.
        let mut y = 0;
        let mut anchor = 0;
        for (run, &rows) in self.runs.iter().enumerate() {
            if y + rows > row_at {
                anchor = run * LAYOUT_RUN;
                break;
            }
            y += rows;
            anchor = ((run + 1) * LAYOUT_RUN).min(count);
        }
        while anchor + 1 < count {
            let rows = u64::from(self.rows(anchor, len));
            if y + rows > row_at {
                break;
            }
            y += rows;
            anchor += 1;
        }
        if anchor >= count {
            anchor = count.saturating_sub(1);
            y = self.y_of(anchor, len);
        }
        self.anchor = anchor;
        // Down to the bottom of the screen, then a few rows more.
        let need = row_at.saturating_sub(y) + view_rows;
        let mut end = anchor;
        let mut rows = 0;
        while end < count && rows < need + OVERSCAN {
            rows += u64::from(self.rows(end, len));
            end += 1;
        }
        // A few rows above it, so a line scrolled into view from above is laid out already.
        let mut start = anchor;
        let mut above = 0;
        while start > 0 && above < OVERSCAN {
            start -= 1;
            above += u64::from(self.rows(start, len));
        }
        Plan {
            start,
            anchor,
            anchor_y: y,
            end,
            total,
        }
    }

    /// The line holding `row`, and the row it starts at.
    fn line_at(&self, count: usize, row: u64, len: &dyn Fn(usize) -> usize) -> (usize, u64) {
        if count == 0 {
            return (0, 0);
        }
        let mut y = 0;
        let mut ix = 0;
        for (run, &rows) in self.runs.iter().enumerate() {
            if y + rows > row {
                ix = run * LAYOUT_RUN;
                break;
            }
            y += rows;
            ix = ((run + 1) * LAYOUT_RUN).min(count);
        }
        while ix + 1 < count {
            let rows = u64::from(self.rows(ix, len));
            if y + rows > row {
                break;
            }
            y += rows;
            ix += 1;
        }
        if ix >= count {
            ix = count.saturating_sub(1);
            y = self.y_of(ix, len);
        }
        (ix, y)
    }
}

/// Where a point (window coordinates) lands in the text of a Quick Look text view.
pub(super) fn text_pos_at(
    doc: &TextDoc,
    zoom: f32,
    wrap: bool,
    scroll: &ScrollHandle,
    window: &mut Window,
    pos: Point<Pixels>,
) -> Option<TextPos> {
    let count = doc.count();
    let view = scroll.bounds();
    if count == 0 || view.size.width <= Pixels::ZERO || view.size.height <= Pixels::ZERO {
        return None;
    }
    let (look, font, line_h) = look_for(zoom, wrap, count);
    let len = |ix: usize| doc.len_of(ix);
    let text_w = (view.size.width - look.text_x() - look.text_right())
        .max(px(1.))
        .round();
    let per_row = (text_w / (font * CHAR_EM)).floor().max(1.) as usize;
    let layout = doc.layout(look.large);
    {
        let mut layout = layout.borrow_mut();
        layout.prepare(
            LayoutKey {
                line_h,
                text_w,
                wrap,
                count,
            },
            per_row,
            &len,
        );
    }
    // `offset` is the content's offset from the viewport (negative when scrolled down), so it is
    // subtracted, not added: a point 100 px down the viewport is 100 px further into the content.
    let content = pos - view.origin - scroll.offset();
    let row = ((content.y - look.pad()).max(Pixels::ZERO) / line_h).floor() as u64;
    let line = {
        let layout = layout.borrow();
        layout.line_at(count, row, &len).0
    };
    let line_y = {
        let layout = layout.borrow();
        layout.y_of(line, &len)
    };
    let (text, _) = doc.line(line)?;
    let run = TextRun {
        len: text.len(),
        font: gpui::font("Cascadia Mono"),
        color: theme::text().into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let shaped = window
        .text_system()
        .shape_text(text.clone(), font, &[run], Some(text_w), None);
    let shaped = shaped.ok()?;
    let line_layout = shaped.first()?;
    let y = content.y - look.pad() - line_h * line_y as f32;
    let x = content.x - look.text_x();
    let index = match line_layout.closest_index_for_position(point(x, y), line_h) {
        Ok(index) | Err(index) => index,
    };
    Some(TextPos::new(line, floor_char(&text, index.min(text.len()))))
}

/// The row a line starts at in a Quick Look text view, for scrolling to it.
pub(super) fn text_row_of(doc: &TextDoc, zoom: f32, wrap: bool, line: usize) -> u64 {
    let count = doc.count();
    let (look, font, line_h) = look_for(zoom, wrap, count);
    let len = |ix: usize| doc.len_of(ix);
    let width = doc
        .layout(look.large)
        .borrow()
        .key
        .filter(|key| key.count == count)
        .map(|key| key.text_w)
        .unwrap_or(Pixels::ZERO);
    let per_row = if width > Pixels::ZERO {
        (width / (font * CHAR_EM)).floor().max(1.) as usize
    } else {
        0
    };
    let mut layout = doc.layout(look.large).borrow_mut();
    layout.prepare(
        LayoutKey {
            line_h,
            text_w: width,
            wrap,
            count,
        },
        per_row,
        &len,
    );
    layout.y_of(line.min(count.saturating_sub(1)), &len)
}

/// The height of one row in a Quick Look text view (and the view's padding).
pub(super) fn text_row_height(zoom: f32) -> Pixels {
    let (look, _, line_h) = look_for(zoom, true, 1);
    let _ = look;
    line_h
}

/// The padding between the view's top and its first row.
pub(super) fn text_pad(zoom: f32) -> Pixels {
    let (look, _, _) = look_for(zoom, true, 1);
    look.pad()
}

/// Rows from `from` to `to`, negative going up.
fn rows_between(from: u64, to: u64) -> i64 {
    i64::try_from(i128::from(to) - i128::from(from)).unwrap_or(0)
}

/// What the rows of a view look like.
#[derive(Clone, Copy)]
struct RowLook {
    /// Quick Look: a ruled gutter and roomier lines
    large: bool,
    wrap: bool,
    /// Width of the line numbers
    numbers: Pixels,
    line_h: Pixels,
}

impl RowLook {
    /// Width of everything left of the text.
    fn gutter(self) -> Pixels {
        if self.large {
            self.numbers + theme::s_16() + theme::s_12()
        } else {
            self.numbers + theme::s_8()
        }
    }

    /// Where the text starts across, from the view's left edge.
    fn text_x(self) -> Pixels {
        if self.large {
            self.gutter() + theme::s_16()
        } else {
            self.numbers + theme::s_8()
        }
    }

    /// What a row keeps clear right of its text.
    fn text_right(self) -> Pixels {
        if self.large {
            theme::s_24()
        } else {
            theme::s_8() + px(2.)
        }
    }

    /// The view's own padding.
    fn pad(self) -> Pixels {
        if self.large {
            theme::s_12()
        } else {
            theme::s_8()
        }
    }
}

/// A row look and the text size it is drawn at, for `zoom` (Quick Look's text scale; the pane
/// passes 0).
fn look_for(zoom: f32, wrap: bool, count: usize) -> (RowLook, Pixels, Pixels) {
    let large = zoom > 0.;
    let zoom = if large { zoom } else { 1. };
    let font = if large {
        theme::fs_13() * zoom
    } else {
        theme::fs_12()
    };
    // In pixels the way GPUI works out a line height, so the rows are exactly this tall.
    let spacing = if large {
        gpui::relative(LOOK_LINE_HEIGHT)
    } else {
        gpui::phi()
    };
    let line_h = spacing.to_pixels(font.into(), font).round().max(px(1.));
    let digits = count.max(1).to_string().len();
    // Line numbers take about 8 px a digit at normal size.
    let look = RowLook {
        large,
        wrap,
        numbers: px((8. * digits as f32 + 8.) * zoom),
        line_h,
    };
    (look, font, line_h)
}

/// What one row draws over its text.
#[derive(Clone, Default)]
struct LineDecor {
    /// Selected byte range (may run past the line's end: the selection goes on below).
    sel: Option<(usize, usize)>,
    /// Find hits: `(start, end, is_current)`.
    hits: Vec<(usize, usize, bool)>,
    /// Caret byte offset.
    caret: Option<usize>,
}

impl LineDecor {
    fn is_empty(&self) -> bool {
        self.sel.is_none() && self.hits.is_empty() && self.caret.is_none()
    }
}

/// Paints the selection, the find hits and the caret behind a line's text. `text_x` is where the
/// text starts in the row, `right` what is kept clear on its right.
fn decor_canvas(
    text: SharedString,
    text_x: Pixels,
    right: Pixels,
    line_h: Pixels,
    decor: LineDecor,
) -> impl IntoElement {
    canvas(
        move |bounds, window, _| {
            let mut quads: Vec<PaintQuad> = Vec::new();
            if text.is_empty() && decor.caret.is_none() {
                return quads;
            }
            // `paint_quad` takes window coordinates; the quads below are laid out from the row's
            // top-left, so every one is shifted by the row's origin.
            let ox = bounds.origin.x;
            let oy = bounds.origin.y;
            let text_w = (bounds.size.width - text_x - right).max(px(1.));
            let style = window.text_style();
            let font_size = style.font_size.to_pixels(window.rem_size());
            let run = TextRun {
                len: text.len(),
                font: style.font(),
                color: style.color,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shape = window.text_system().shape_text(
                text.clone(),
                font_size,
                &[run],
                Some(text_w),
                None,
            );
            let Ok(shaped) = shape else {
                return quads;
            };
            let Some(line) = shaped.first() else {
                return quads;
            };
            let len = text.len();
            // Row ends: the first byte of each wrapped row after the first.
            let mut row_starts = vec![0usize];
            row_starts.extend(line.wrap_boundaries().iter().map(|boundary| {
                let run = &line.runs()[boundary.run_ix];
                run.glyphs[boundary.glyph_ix].index
            }));
            row_starts.push(len.saturating_add(1));
            let row_width = |row: usize| -> Pixels {
                if row + 1 < row_starts.len() && row_starts[row + 1] <= len {
                    text_w
                } else {
                    line.position_for_index(len, line_h)
                        .map_or(Pixels::ZERO, |p| p.x)
                }
            };
            let selection = theme::text_selection();
            if let Some((start, end)) = decor.sel {
                let start = floor_char(&text, start);
                let end = floor_char(&text, end);
                let end = if end > start { end } else { len };
                for row in 0..row_starts.len() - 1 {
                    let row_start = row_starts[row];
                    let row_end = row_starts[row + 1].min(len);
                    let a = start.max(row_start);
                    let b = end.min(row_end);
                    // Nothing of the selection in this row, and it doesn't run past its end.
                    if a >= row_end || (b <= a && !(end > row_end && a == row_start && a < row_end))
                    {
                        continue;
                    }
                    let x1 = if a == row_start {
                        Pixels::ZERO
                    } else {
                        line.position_for_index(a, line_h)
                            .map_or(Pixels::ZERO, |p| p.x)
                    };
                    let x2 = if end > row_end {
                        row_width(row)
                    } else {
                        line.position_for_index(b, line_h)
                            .map_or(row_width(row), |p| p.x)
                    };
                    if x2 <= x1 {
                        continue;
                    }
                    quads.push(fill(
                        Bounds::new(
                            point(ox + text_x + x1, oy + line_h * row as f32),
                            size(x2 - x1, line_h),
                        ),
                        selection,
                    ));
                }
            }
            let hit_color = theme::find_hit();
            for &(start, end, current) in &decor.hits {
                if current {
                    continue;
                }
                for row in 0..row_starts.len() - 1 {
                    let row_start = row_starts[row];
                    let row_end = row_starts[row + 1].min(len);
                    let a = floor_char(&text, start).max(row_start);
                    let b = floor_char(&text, end).min(row_end);
                    if a >= b {
                        continue;
                    }
                    let Some(p1) = line.position_for_index(a, line_h) else {
                        continue;
                    };
                    let Some(p2) = line.position_for_index(b, line_h) else {
                        continue;
                    };
                    if p2.x <= p1.x {
                        continue;
                    }
                    quads.push(fill(
                        Bounds::new(
                            point(ox + text_x + p1.x, oy + line_h * row as f32),
                            size(p2.x - p1.x, line_h),
                        ),
                        hit_color,
                    ));
                }
            }
            if let Some(caret) = decor.caret {
                let caret = floor_char(&text, caret);
                if let Some(pos) = line.position_for_index(caret, line_h) {
                    let row = (f32::from(pos.y) / f32::from(line_h)).round();
                    quads.push(fill(
                        Bounds::new(
                            point(ox + text_x + pos.x, oy + line_h * row + px(1.)),
                            size(px(1.5), line_h - px(2.)),
                        ),
                        theme::signal(),
                    ));
                }
            }
            #[cfg(test)]
            DECOR.with(|last| {
                let first = quads.first();
                last.set((
                    quads.len(),
                    first.map_or(0., |quad| f32::from(quad.bounds.origin.x)),
                    first.map_or(0., |quad| f32::from(quad.bounds.origin.y)),
                ));
            });
            quads
        },
        |_, quads: Vec<PaintQuad>, window, _| {
            for quad in quads {
                window.paint_quad(quad);
            }
        },
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// One line's row: its number, and its text (empty while its block is read). `model_rows` is
/// what the model has for it, `est` its estimate.
fn line_row(
    ix: usize,
    line: Option<Line>,
    look: RowLook,
    layout: &Rc<RefCell<TextLayout>>,
    (model_rows, est): (u32, u32),
    decor: Option<LineDecor>,
) -> AnyElement {
    #[cfg(test)]
    BUILT.with(|built| built.set(built.get() + 1));
    let pending = line.is_none();
    let number = div()
        .flex_none()
        .flex()
        .justify_end()
        .text_color(theme::text_disabled())
        .child((ix + 1).to_string());
    let mut text = div()
        .relative()
        .when(look.wrap, |d| d.flex_1().min_w_0())
        .when(!look.wrap, |d| d.flex_none().whitespace_nowrap());
    let decor_text = line.as_ref().map(|(body, _)| body.clone());
    if let Some((line, marks)) = line {
        let marks = marks.into_iter().map(|(range, token)| {
            (
                range,
                gpui::HighlightStyle {
                    color: Some(theme::code_color(token).into()),
                    ..gpui::HighlightStyle::default()
                },
            )
        });
        text = text.child(gpui::StyledText::new(line).with_highlights(marks));
        if !look.wrap {
            text = text.child(widest_probe(Rc::clone(layout)));
        }
    }
    let cells = if look.large {
        let text_x = look.text_x();
        let right = look.text_right();
        let mut cells = div().flex();
        if let Some(decor) = decor {
            if let Some(body) = decor_text {
                cells = cells.child(decor_canvas(body, text_x, right, look.line_h, decor));
            }
        }
        cells
            .child(
                number
                    .w(look.gutter())
                    .pl(theme::s_16())
                    .pr(theme::s_12())
                    .border_r_1()
                    .border_color(theme::line()),
            )
            .child(text.pl(theme::s_16()).pr(right).text_color(theme::text()))
    } else {
        div()
            .flex()
            .gap(theme::s_8())
            .child(number.w(look.numbers))
            .child(text.text_color(theme::text_muted()))
    };
    cells
        .relative()
        .debug_selector(move || format!("preview-line-{ix}"))
        // A line still being read keeps the room it will take.
        .when(pending, |d| d.min_h(look.line_h * model_rows as f32))
        .when(look.wrap && !pending, |d| {
            d.child(rows_probe(Rc::clone(layout), ix, est, look.line_h))
        })
        .into_any_element()
}

/// Records how many rows the row it fills was laid out in.
fn rows_probe(
    layout: Rc<RefCell<TextLayout>>,
    ix: usize,
    est: u32,
    line_h: Pixels,
) -> impl IntoElement {
    canvas(
        move |bounds, _, _| {
            let rows = (bounds.size.height / line_h).round().max(1.) as u32;
            layout.borrow_mut().record(ix, rows, est);
        },
        |_, (), _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Records the width of the unwrapped text it fills.
fn widest_probe(layout: Rc<RefCell<TextLayout>>) -> impl IntoElement {
    canvas(
        move |bounds, _, _| {
            let mut layout = layout.borrow_mut();
            layout.widest = layout.widest.max(bounds.size.width);
        },
        |_, (), _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full()
}

/// Text and code: line numbers on the left; long lines wrap and the number stays aligned to the
/// first row. `zoom` is Quick Look's text scale (`None` in the pane, which is smaller and drawn on
/// a sheet). Without `wrap` (tables) lines stay whole and the view scrolls sideways.
pub(super) fn code_view(
    doc: &Rc<TextDoc>,
    zoom: Option<f32>,
    wrap: bool,
    scroll: &ScrollHandle,
    decor: Option<&TextDecor>,
) -> AnyElement {
    let count = doc.count();
    let (look, font, line_h) = look_for(zoom.unwrap_or(0.), wrap, count);
    let large = look.large;
    let layout = Rc::clone(doc.layout(large));
    let (plan, sizes, widest) = plan_frame(doc, &layout, look, font, scroll);
    doc.want(plan.start..plan.end);
    let rows = |lines: Range<usize>| -> Vec<AnyElement> {
        lines
            .map(|ix| {
                let size = sizes[ix - plan.start];
                let line = doc.line(ix);
                let line_decor = decor.and_then(|decor| {
                    let len = line.as_ref().map_or(0, |(text, _)| text.len());
                    let sel = decor.sel_on(ix, len);
                    let hits: Vec<(usize, usize, bool)> = decor.hits_on(ix).collect();
                    let caret = if decor.caret {
                        decor
                            .sel
                            .filter(|sel| sel.head.line == ix)
                            .map(|sel| sel.head.col.min(len))
                    } else {
                        None
                    };
                    let decor = LineDecor { sel, hits, caret };
                    (!decor.is_empty()).then_some(decor)
                });
                line_row(ix, line, look, &layout, size, line_decor)
            })
            .collect()
    };
    let content = if wrap {
        wrapped_lines(&plan, line_h, rows)
    } else {
        let below = line_h * count.saturating_sub(plan.end) as f32;
        unwrapped_lines(&plan, look, below, widest, rows)
    };
    // Both axes scroll for a table, and the plain wheel still goes up and down: GPUI only turns
    // the wheel sideways when x alone scrolls.
    let area = div()
        .id("preview-text")
        .debug_selector(|| "preview-text".into())
        .size_full();
    let area = if wrap {
        area.overflow_y_scroll()
    } else {
        area.overflow_scroll().flex().items_start()
    };
    area.track_scroll(scroll)
        .font_family("Cascadia Mono")
        .text_size(font)
        .line_height(line_h)
        .when(large, |d| d.py(theme::s_12()))
        .when(!large, |d| d.p(theme::s_8()).map(theme::preview_sheet))
        .child(content)
        .into_any_element()
}

/// Wrapped lines: those from the first on screen down are placed from its row, the ones above it
/// stacked up from there, so neither moves the line on screen when it turns out taller or shorter
/// than estimated.
fn wrapped_lines(
    plan: &Plan,
    line_h: Pixels,
    rows: impl Fn(Range<usize>) -> Vec<AnyElement>,
) -> gpui::Div {
    let total = line_h * plan.total as f32;
    let top = line_h * plan.anchor_y as f32;
    div()
        .relative()
        .w_full()
        .h(total)
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .bottom(total - top)
                .flex()
                .flex_col()
                .children(rows(plan.start..plan.anchor)),
        )
        .child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .top(top)
                .flex()
                .flex_col()
                .children(rows(plan.anchor..plan.end)),
        )
}

/// Unwrapped lines, each one row: blank room above the lines laid out and `below` them. The lines
/// set the width, which may pass the frame's; it only grows while scrolling (`widest`).
fn unwrapped_lines(
    plan: &Plan,
    look: RowLook,
    below: Pixels,
    widest: Pixels,
    rows: impl Fn(Range<usize>) -> Vec<AnyElement>,
) -> gpui::Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .min_w_full()
        .child(div().h(look.line_h * plan.start as f32))
        .children(rows(plan.start..plan.end))
        .child(div().h(below))
        .child(div().h(px(0.)).w(look.gutter() + widest))
}

/// Brings `layout` up to date for this frame and picks the lines to lay out; with each line's
/// rows in the model and its estimate, and the widest unwrapped text so far.
fn plan_frame(
    doc: &TextDoc,
    layout: &RefCell<TextLayout>,
    look: RowLook,
    font: Pixels,
    scroll: &ScrollHandle,
) -> (Plan, Vec<(u32, u32)>, Pixels) {
    let count = doc.count();
    // The view's own padding, and everything beside the text across.
    let pad = look.pad();
    let chrome = look.text_x() + look.text_right();
    // From the last frame; unknown (zero) in the first.
    let view = scroll.bounds().size;
    let text_w = (view.width - chrome).max(Pixels::ZERO).round();
    let per_row = if view.width > Pixels::ZERO {
        (text_w / (font * CHAR_EM)).floor().max(1.) as usize
    } else {
        0
    };
    let len = |ix: usize| doc.len_of(ix);
    let mut lay = layout.borrow_mut();
    let key = LayoutKey {
        line_h: look.line_h,
        text_w,
        wrap: look.wrap,
        count,
    };
    lay.prepare(key, per_row, &len);
    lay.forget_far(&len);
    let mut top = -scroll.offset().y;
    if lay.shift != 0 {
        top = (top + look.line_h * lay.shift as f32).max(Pixels::ZERO);
        scroll.set_offset(point(scroll.offset().x, -top));
        lay.shift = 0;
    }
    let row_at = ((top - pad).max(Pixels::ZERO) / look.line_h).floor() as u64;
    let view_rows = if view.height > Pixels::ZERO {
        (view.height / look.line_h).ceil() as u64 + 1
    } else {
        FIRST_ROWS
    };
    let plan = lay.plan(count, row_at, view_rows, &len);
    let sizes = (plan.start..plan.end)
        .map(|ix| (lay.rows(ix, &len), lay.est(len(ix))))
        .collect();
    (plan, sizes, lay.widest)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A block read from the middle of a file is colored from where the block before left off.
    #[test]
    fn blocks_are_colored_from_their_carry() {
        let lang = arke_core::highlight::lang_for("rs").expect("rust");
        let lines = code_lines(
            vec!["still */ let x".into(), "/* open".into()],
            Some((lang, Carry::Comment)),
        );
        assert_eq!(
            lines[0].marks,
            [(0..8, Token::Comment), (9..12, Token::Keyword)]
        );
        assert_eq!(lines[1].marks, [(0..7, Token::Comment)]);
        assert!(code_lines(vec!["let".into()], None)[0].marks.is_empty());
    }

    /// A line above the screen laid out taller than estimated scrolls the next frame by the
    /// difference, so the screen doesn't move; one below changes nothing above it.
    #[test]
    fn heights_learned_above_the_screen_keep_it_still() {
        let len = |_: usize| 10;
        let mut layout = TextLayout::default();
        let key = LayoutKey {
            line_h: px(10.),
            text_w: px(100.),
            wrap: true,
            count: 1000,
        };
        layout.prepare(key, 20, &len);
        let plan = layout.plan(1000, 500, 30, &len);
        assert_eq!((plan.anchor, plan.anchor_y, plan.total), (500, 500, 1000));
        assert!(plan.start < 500 && plan.end > 530);
        layout.record(498, 3, 1);
        assert_eq!(layout.shift, 2);
        assert_eq!(layout.y_of(500, &len), 502);
        layout.record(510, 2, 1);
        assert_eq!(layout.shift, 2);
        // Back to its estimate.
        layout.record(498, 1, 1);
        assert_eq!(layout.shift, 0);
        assert_eq!(layout.y_of(500, &len), 500);
    }

    /// A narrower view wraps every line into more rows; the first line on screen stays first.
    /// Scrolled past the end, the last line is the one shown.
    #[test]
    fn a_new_width_keeps_the_first_line_on_screen() {
        let len = |_: usize| 50;
        let mut layout = TextLayout::default();
        let key = LayoutKey {
            line_h: px(10.),
            text_w: px(500.),
            wrap: true,
            count: 100,
        };
        layout.prepare(key, 100, &len);
        layout.plan(100, 40, 10, &len);
        assert_eq!(layout.anchor, 40);
        layout.prepare(
            LayoutKey {
                text_w: px(250.),
                ..key
            },
            25,
            &len,
        );
        assert_eq!(layout.shift, 40, "line 40 now starts at row 80");
        let plan = layout.plan(100, 10_000, 10, &len);
        assert_eq!((plan.anchor, plan.end), (99, 100));
    }
}
