//! Quick Look's Markdown editor: the page itself, laid out from the source buffer one line at a
//! time. The caret and the keys stay on `TextDoc`'s line/column model; this module only draws
//! that model as headings, bullets, quotes and code cards, and maps the pointer back to it.

use std::ops::Range;
use std::rc::Rc;

use super::Explorer;
use super::markdown_view::{Tone, text_run};
use super::preview::text::{self, TextHit, TextPos, TextSel};
use crate::theme;
use arke_core::markdown_edit::{Doc as EditDoc, Inline, Kind, Line, is_table_rule, table_cells};
use gpui::{
    AnyElement, App, Bounds, Context, ElementInputHandler, FontWeight, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, ShapedLine, SharedString, TextAlign, TextRun,
    Window, WrappedLine, div, fill, point, prelude::*, px, size,
};

/// Lines the rich editor lays out; longer files keep the plain source editor.
pub(super) const RICH_LINES: usize = 400;

/// Bytes the rich editor lays out; larger files keep the plain source editor.
pub(super) const RICH_BYTES: usize = 64 * 1024;

/// One cell of a table row, laid out in its column.
pub(crate) struct Cell {
    /// Left edge inside the canvas.
    pub x: Pixels,
    /// Column width.
    pub width: Pixels,
    /// Text as drawn, inline markers hidden.
    pub text: SharedString,
    /// Shaped cell text.
    pub wrapped: Option<WrappedLine>,
    /// Projection from the visible cell text back to its source.
    pub inline: Option<Inline>,
    /// Source byte where the cell starts.
    pub source_start: usize,
    /// Source byte where the cell ends.
    pub source_end: usize,
}

/// One laid-out line.
pub(crate) struct Laid {
    /// Source line number.
    pub line: usize,
    /// Top edge inside the canvas.
    pub top: Pixels,
    /// Height of the whole line, wrapped rows included.
    pub height: Pixels,
    /// Left edge of the text inside the canvas.
    pub x: Pixels,
    /// Wrap width of the text.
    pub text_width: Pixels,
    /// Text as drawn.
    pub text: SharedString,
    /// Shaped text; `None` for an empty line.
    pub wrapped: Option<WrappedLine>,
    /// Projection used to map the pointer; `None` when the line shows its source exactly.
    pub inline: Option<Inline>,
    /// Source byte where the line starts.
    pub source_start: usize,
    /// Source byte where the editable content starts.
    pub content_start: usize,
    /// Source byte where the line ends.
    pub content_end: usize,
    /// Whether this line shows its source (the caret's line).
    pub active: bool,
    /// What the line is.
    pub kind: Kind,
    /// Nesting depth.
    pub depth: u8,
    /// Shaped prefix.
    pub prefix_line: Option<ShapedLine>,
    /// Left edge of the prefix.
    pub prefix_x: Pixels,
    /// Row height.
    pub line_height: Pixels,
    /// Cells of an inactive table row; `None` for every other line.
    pub cells: Option<Vec<Cell>>,
    /// Whether this is a table's header row.
    pub header: bool,
    /// Whether this is a table's delimiter row.
    pub rule: bool,
}

/// A whole page.
pub(crate) struct Layout {
    /// What this layout was built for.
    key: Key,
    /// Lines in order.
    pub lines: Vec<Laid>,
    /// Height of the whole page.
    pub total: Pixels,
    /// Source the page was built from, kept to avoid rebuilding on width changes.
    pub text: String,
    /// Left edge of the column.
    pub left: Pixels,
    /// Width of the column.
    pub column: Pixels,
}

#[derive(Clone, PartialEq, Eq)]
struct Key {
    doc: usize,
    revision: u64,
    width: u32,
    zoom: u32,
    active: Option<usize>,
}

/// How one line of a table block is laid out.
struct TableMeta {
    cell_width: Pixels,
    header: bool,
    rule: bool,
}

/// Finds table blocks and gives every row the block's column count and width.
fn table_metas(doc: &EditDoc, column: Pixels) -> Vec<Option<TableMeta>> {
    let mut metas: Vec<Option<TableMeta>> = (0..doc.lines.len()).map(|_| None).collect();
    let mut line = 0;
    while line < doc.lines.len() {
        if !matches!(doc.lines[line].kind, Kind::Table) {
            line += 1;
            continue;
        }
        let start = line;
        while line < doc.lines.len() && matches!(doc.lines[line].kind, Kind::Table) {
            line += 1;
        }
        let end = line;
        let rule =
            (end - start >= 2 && is_table_rule(doc.line_content(start + 1))).then_some(start + 1);
        let mut columns = 1;
        for row in start..end {
            if Some(row) != rule {
                columns = columns.max(table_cells(doc.line_content(row)).len());
            }
        }
        let gap = px(12.);
        let available = column - gap * (columns.saturating_sub(1) as f32);
        let cell_width = (available / columns as f32).max(px(48.));
        for (offset, meta) in metas[start..end].iter_mut().enumerate() {
            let row = start + offset;
            *meta = Some(TableMeta {
                cell_width,
                header: rule.is_some() && row == start,
                rule: rule == Some(row),
            });
        }
    }
    metas
}

impl Explorer {
    /// Whether Ctrl+E should show the rich page rather than the source editor.
    pub(super) fn rich_ready(&self) -> bool {
        let Some(preview) = self.preview.as_ref() else {
            return false;
        };
        let crate::explorer::preview::PreviewBody::Markdown { text, .. } = &preview.body else {
            return false;
        };
        text.editing() && text.count() <= RICH_LINES && text.text_bytes() <= RICH_BYTES
    }

    /// The page, rebuilt when the buffer, the width, the zoom or the caret's line changes.
    fn rich_layout(
        &self,
        doc: &Rc<crate::explorer::preview::text::TextDoc>,
        width: Pixels,
        zoom: f32,
        active: Option<usize>,
        window: &Window,
    ) -> Rc<Layout> {
        let key = Key {
            doc: Rc::as_ptr(doc).cast::<()>() as usize,
            revision: doc.edit_revision().unwrap_or(0),
            width: f32::from(width).to_bits(),
            zoom: zoom.to_bits(),
            active,
        };
        if let Some(layout) = self.look_rich.borrow().as_ref()
            && layout.key == key
        {
            return Rc::clone(layout);
        }
        let text = match self.look_rich.borrow().as_ref() {
            Some(old) if old.key.doc == key.doc && old.key.revision == key.revision => {
                old.text.clone()
            }
            _ => rich_text(doc).unwrap_or_default(),
        };
        let layout = Rc::new(layout_page(&key, &text, width, zoom, active, window));
        *self.look_rich.borrow_mut() = Some(Rc::clone(&layout));
        layout
    }

    /// Drops the page when the previewed item or the edit mode changes.
    pub(super) fn reset_rich(&mut self) {
        *self.look_rich.borrow_mut() = None;
        *self.look_rich_bounds.borrow_mut() = None;
    }

    /// The page drawn in place of the reading preview while Markdown is edited.
    pub(super) fn rich_body(
        &self,
        doc: &Rc<crate::explorer::preview::text::TextDoc>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let width = {
            let bounds = self.look_scroll.bounds().size.width;
            if bounds > px(1.) {
                bounds
            } else {
                self.look_area_width()
            }
        };
        let zoom = self.doc_zoom();
        let active = self.look_text_sel.map(|sel| sel.head.line);
        let layout = self.rich_layout(doc, width, zoom, active, window);
        let bounds_cell = Rc::clone(&self.look_rich_bounds);
        let paint_layout = Rc::clone(&layout);
        let focus = self.list_focus.clone();
        let entity = cx.entity();
        let typing = self.text_can_type();
        let selection = self.look_text_sel;
        let (hits, current) = self
            .text_find
            .as_ref()
            .map_or((Vec::new(), 0), |find| (find.hits.clone(), find.current));
        let focused = focus.is_focused(window);
        let view = gpui::canvas(
            move |bounds, _window, _cx| {
                *bounds_cell.borrow_mut() = Some(bounds);
            },
            move |bounds, (), window, cx| {
                paint(
                    &paint_layout,
                    bounds,
                    selection,
                    &hits,
                    current,
                    focused,
                    window,
                    cx,
                );
                if typing {
                    window.handle_input(
                        &focus,
                        ElementInputHandler::new(bounds, entity.clone()),
                        cx,
                    );
                }
            },
        )
        .size_full();
        let page = div().w_full().h(layout.total + theme::s_24()).child(view);
        let scrolled = div()
            .id("look-rich")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(&self.look_scroll)
            .child(page);
        let body = div()
            .relative()
            .size_full()
            .debug_selector(|| "look-rich".into())
            .on_mouse_down(
                gpui::MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    if this.rich_mouse_down(event, window, cx) {
                        cx.stop_propagation();
                    }
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                if this.rich_mouse_drag(event, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_mouse_up(
                gpui::MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    this.look_text_drag = None;
                    cx.notify();
                }),
            )
            .child(Self::with_preview_scrollbar(
                scrolled.into_any_element(),
                &self.look_scroll,
                &self.look_scrollbar,
            ))
            .child(self.text_find_bar(cx));
        body.into_any_element()
    }

    /// Scrolls so `line` is visible.
    pub(super) fn rich_reveal(&self, line: usize, cx: &mut Context<Self>) {
        let Some(layout) = self.look_rich.borrow().as_ref().cloned() else {
            return;
        };
        let Some(laid) = layout.lines.get(line) else {
            return;
        };
        let view = self.look_scroll.bounds();
        if view.size.height <= Pixels::ZERO {
            return;
        }
        let offset = self.look_scroll.offset();
        let shown = -offset.y;
        let margin = laid.line_height * 2.;
        let top = laid.top;
        let bottom = top + laid.height;
        let want = if top - margin < shown {
            top - margin
        } else if bottom + margin > shown + view.size.height {
            bottom + margin - view.size.height
        } else {
            return;
        };
        let max = self.look_scroll.max_offset().y.max(Pixels::ZERO);
        self.look_scroll
            .set_offset(point(offset.x, (-want).clamp(-max, Pixels::ZERO)));
        cx.notify();
    }

    /// A point in the page as a source position; `None` outside it.
    pub(crate) fn rich_pos_at(&self, position: Point<Pixels>) -> Option<(usize, TextPos)> {
        let layout = self.look_rich.borrow().as_ref().cloned()?;
        let bounds = (*self.look_rich_bounds.borrow())?;
        let local = position - bounds.origin;
        if local.y < Pixels::ZERO || local.y > layout.total {
            return None;
        }
        let line = layout
            .lines
            .partition_point(|laid| laid.top + laid.height < local.y)
            .min(layout.lines.len().saturating_sub(1));
        let laid = layout.lines.get(line)?;
        let y = (local.y - laid.top).max(Pixels::ZERO);
        if let Some(cells) = &laid.cells {
            let Some(cell) = cells
                .iter()
                .find(|cell| local.x < cell.x + cell.width)
                .or_else(|| cells.last())
            else {
                return Some((laid.line, TextPos::new(laid.line, 0)));
            };
            let inner = (local.x - cell.x - px(6.)).max(Pixels::ZERO);
            let index = cell.wrapped.as_ref().map_or(0, |wrapped| {
                wrapped
                    .index_for_position(point(inner, y), laid.line_height)
                    .unwrap_or_else(|ix| ix)
            });
            let index = text_prefix(index, &cell.text);
            let source = match &cell.inline {
                Some(inline) => inline.display_to_source(index),
                None => (cell.source_start + index).min(laid.content_end),
            };
            let col = source.saturating_sub(laid.source_start);
            return Some((laid.line, TextPos::new(laid.line, col)));
        }
        let x = (local.x - laid.x).max(Pixels::ZERO);
        let index = laid.wrapped.as_ref().map_or(0, |wrapped| {
            wrapped
                .index_for_position(point(x, y), laid.line_height)
                .unwrap_or_else(|ix| ix)
        });
        let index = text_prefix(index, &laid.text);
        let source = match &laid.inline {
            Some(inline) => inline.display_to_source(index),
            None => (laid.content_start + index).min(laid.content_end),
        };
        let col = source.saturating_sub(laid.source_start);
        Some((laid.line, TextPos::new(laid.line, col)))
    }

    /// The task line whose box is under `position`, if any.
    fn rich_task_at(&self, position: Point<Pixels>) -> Option<usize> {
        let layout = self.look_rich.borrow().as_ref().cloned()?;
        let bounds = (*self.look_rich_bounds.borrow())?;
        let local = position - bounds.origin;
        let line = layout
            .lines
            .partition_point(|laid| laid.top + laid.height < local.y)
            .min(layout.lines.len().saturating_sub(1));
        let laid = layout.lines.get(line)?;
        if !matches!(laid.kind, Kind::Task { .. }) || local.x < laid.prefix_x || local.x >= laid.x {
            return None;
        }
        Some(laid.line)
    }

    /// Flips a task box in the buffer.
    fn toggle_task(&mut self, line: usize, cx: &mut Context<Self>) {
        let Some((doc, _, _)) = self.text_target() else {
            return;
        };
        let doc = Rc::clone(doc);
        let Some(body) = doc.line_text(line) else {
            return;
        };
        let Some(at) = body.find('[') else {
            return;
        };
        let done = matches!(body.as_bytes().get(at + 1), Some(b'x' | b'X'));
        let replacement = if done { " " } else { "x" };
        let Some(caret) = doc.edit_replace(
            TextPos::new(line, at + 1),
            TextPos::new(line, at + 2),
            replacement,
        ) else {
            return;
        };
        self.look_text_sel = Some(TextSel::caret(caret));
        cx.notify();
    }

    /// Click in the rich page: place the caret, extend with Shift, select a word or a line.
    pub(super) fn rich_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if let Some(line) = self.rich_task_at(event.position) {
            self.toggle_task(line, cx);
            return true;
        }
        let Some((_line, pos)) = self.rich_pos_at(event.position) else {
            return false;
        };
        let mut sel = match event.click_count {
            0 | 1 => TextSel::caret(pos),
            2 => {
                let (body, _) = self.text_line(pos.line);
                let (start, end) = text::word_at(&body, pos.col.min(body.len()));
                TextSel {
                    anchor: TextPos::new(pos.line, start),
                    head: TextPos::new(pos.line, end),
                }
            }
            _ => {
                let next = (pos.line + 1).min(self.text_lines().saturating_sub(1));
                TextSel {
                    anchor: TextPos::new(pos.line, 0),
                    head: TextPos::new(next, if next == pos.line { usize::MAX } else { 0 }),
                }
            }
        };
        if event.modifiers.shift
            && let Some(old) = self.look_text_sel
        {
            sel.anchor = old.anchor;
        }
        self.look_text_drag = Some(sel);
        window.focus(&self.list_focus, cx);
        self.text_set_selection(sel, cx);
        true
    }

    /// Extends the selection while the left button is held.
    pub(super) fn rich_mouse_drag(
        &mut self,
        event: &MouseMoveEvent,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.pressed_button != Some(gpui::MouseButton::Left) {
            return false;
        }
        let Some(anchor) = self.look_text_drag.map(|drag| drag.anchor) else {
            return false;
        };
        let Some((_, head)) = self.rich_pos_at(event.position) else {
            return false;
        };
        let sel = TextSel { anchor, head };
        if self.look_text_sel == Some(sel) {
            return true;
        }
        self.look_text_sel = Some(sel);
        self.rich_reveal(head.line, cx);
        cx.notify();
        true
    }

    fn text_lines(&self) -> usize {
        self.text_target().map_or(0, |(doc, _, _)| doc.count())
    }

    fn look_area_width(&self) -> Pixels {
        self.look_scroll.bounds().size.width.max(px(720.))
    }
}

/// The buffer text when the file is short enough to edit richly.
fn rich_text(doc: &crate::explorer::preview::text::TextDoc) -> Option<String> {
    let count = doc.count();
    if count > RICH_LINES {
        return None;
    }
    let mut text = String::new();
    for line in 0..count {
        if line > 0 {
            text.push('\n');
        }
        text.push_str(&doc.line_text(line)?);
    }
    Some(text)
}

/// Clamps a shaped index to a character boundary.
fn text_prefix(index: usize, text: &str) -> usize {
    let mut index = index.min(text.len());
    while index > 0 && !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

#[allow(
    clippy::too_many_lines,
    reason = "One pass lays out every block kind: paragraphs, lists, quotes, code and tables"
)]
fn layout_page(
    key: &Key,
    text: &str,
    width: Pixels,
    zoom: f32,
    active: Option<usize>,
    window: &Window,
) -> Layout {
    let doc = EditDoc::parse(text);
    let pad = theme::s_24();
    let column = (theme::markdown_w() * zoom).min((width - pad * 2.).max(px(240.)));
    let left = ((width - column) / 2.).max(pad);
    let mut lines = Vec::with_capacity(doc.lines.len());
    let metas = table_metas(&doc, column);
    let mut top = pad;
    for (ix, line) in doc.lines.iter().enumerate() {
        let is_active = active == Some(ix);
        let meta = metas[ix].as_ref();
        let table = !is_active && meta.is_some();
        let indent = px(f32::from(line.depth) * 12.);
        if table && meta.is_some_and(|meta| meta.rule) {
            let height = theme::s_8();
            lines.push(Laid {
                line: ix,
                top,
                height,
                x: left + indent,
                text_width: column,
                text: SharedString::default(),
                wrapped: None,
                inline: None,
                source_start: line.source.start,
                content_start: line.content.start,
                content_end: line.content.end,
                active: false,
                kind: Kind::Table,
                depth: line.depth,
                prefix_line: None,
                prefix_x: left,
                line_height: theme::fs_15() * zoom * 1.5,
                cells: None,
                header: false,
                rule: true,
            });
            top += height;
            continue;
        }
        if table && let Some(meta) = meta {
            let font_size = theme::fs_15() * zoom;
            let line_height = font_size * 1.5;
            let weight = if meta.header {
                theme::FW_STRONG
            } else {
                FontWeight::NORMAL
            };
            let cell_pad = px(6.);
            let inner = (meta.cell_width - cell_pad * 2.).max(px(16.));
            let content = doc.line_content(ix);
            let mut cells = Vec::new();
            let mut row_height = line_height;
            let mut cell_x = left + indent;
            for range in table_cells(content) {
                let inline = Inline::parse(
                    &doc.text,
                    line.content.start + range.start..line.content.start + range.end,
                );
                let display = inline.text.clone();
                let runs = runs_for(&inline, weight, line);
                let wrapped = if display.is_empty() {
                    None
                } else {
                    window
                        .text_system()
                        .shape_text(
                            SharedString::from(display.clone()),
                            font_size,
                            &runs,
                            Some(inner),
                            None,
                        )
                        .ok()
                        .and_then(|mut lines| lines.drain(..).next())
                };
                let height = wrapped.as_ref().map_or(line_height, |wrapped| {
                    wrapped.size(line_height).height.max(line_height)
                });
                row_height = row_height.max(height);
                cells.push(Cell {
                    x: cell_x,
                    width: meta.cell_width,
                    text: SharedString::from(display),
                    wrapped,
                    inline: Some(inline),
                    source_start: line.content.start + range.start,
                    source_end: line.content.start + range.end,
                });
                cell_x += meta.cell_width + px(12.);
            }
            lines.push(Laid {
                line: ix,
                top,
                height: row_height,
                x: left + indent,
                text_width: meta.cell_width,
                text: SharedString::default(),
                wrapped: None,
                inline: None,
                source_start: line.source.start,
                content_start: line.content.start,
                content_end: line.content.end,
                active: false,
                kind: Kind::Table,
                depth: line.depth,
                prefix_line: None,
                prefix_x: left,
                line_height,
                cells: Some(cells),
                header: meta.header,
                rule: false,
            });
            top += row_height;
            continue;
        }
        let project = matches!(
            line.kind,
            Kind::Paragraph
                | Kind::Heading(_)
                | Kind::Bullet
                | Kind::Ordered(_)
                | Kind::Task { .. }
                | Kind::Quote
        );
        let inline =
            (!is_active && project).then(|| Inline::parse(&doc.text, line.content.clone()));
        let display = if is_active {
            doc.line_source(ix).to_owned()
        } else {
            match &inline {
                Some(inline) => inline.text.clone(),
                None => doc.line_content(ix).to_owned(),
            }
        };
        let (font_size, weight, mono) = line_font(&line.kind, zoom);
        let line_height = font_size * 1.5;
        let indent = px(f32::from(line.depth) * 12.);
        let gutter = match line.kind {
            Kind::Bullet | Kind::Ordered(_) | Kind::Task { .. } => theme::s_24(),
            Kind::Quote => theme::s_8(),
            _ => Pixels::ZERO,
        };
        let x = if is_active {
            left + indent
        } else {
            left + indent + gutter
        };
        let text_width = if is_active {
            (column - indent).max(px(80.))
        } else {
            (column - indent - gutter).max(px(80.))
        };
        let runs = match &inline {
            Some(inline) => runs_for(inline, weight, line),
            None => vec![default_run(display.len(), weight, mono, line)],
        };
        let wrapped = if display.is_empty() {
            None
        } else {
            window
                .text_system()
                .shape_text(
                    SharedString::from(display.clone()),
                    font_size,
                    &runs,
                    Some(text_width),
                    None,
                )
                .ok()
                .and_then(|mut lines| lines.drain(..).next())
        };
        let height = wrapped.as_ref().map_or(line_height, |wrapped| {
            wrapped.size(line_height).height.max(line_height)
        });
        let (prefix, prefix_x) = if is_active {
            (None, left)
        } else {
            prefix_for(line, left, indent)
        };
        let prefix_line = prefix.as_ref().map(|prefix| {
            let run = TextRun {
                len: prefix.len(),
                font: mono_font(weight, false),
                color: theme::text_subtle().into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let size = if matches!(line.kind, Kind::Fence { .. }) {
                font_size * 0.85
            } else {
                font_size
            };
            window
                .text_system()
                .shape_line(prefix.clone(), size, &[run], None)
        });
        lines.push(Laid {
            line: ix,
            top,
            height,
            x,
            text_width,
            text: SharedString::from(display),
            wrapped,
            inline,
            source_start: line.source.start,
            content_start: if is_active {
                line.source.start
            } else {
                line.content.start
            },
            content_end: if is_active {
                line.source.end
            } else {
                line.content.end
            },
            active: is_active,
            kind: line.kind.clone(),
            depth: line.depth,
            prefix_line,
            prefix_x,
            line_height,
            cells: None,
            header: false,
            rule: false,
        });
        top += height;
        if matches!(line.kind, Kind::Heading(1)) {
            top += theme::s_12();
        } else if matches!(line.kind, Kind::Heading(_)) {
            top += theme::s_8();
        }
    }
    Layout {
        key: key.clone(),
        lines,
        total: top,
        text: text.to_owned(),
        left,
        column,
    }
}

fn line_font(kind: &Kind, zoom: f32) -> (Pixels, FontWeight, bool) {
    match kind {
        Kind::Heading(1) => (theme::fs_24() * zoom, theme::FW_STRONG, false),
        Kind::Heading(2) => (theme::fs_20() * zoom, theme::FW_STRONG, false),
        Kind::Heading(_) => (theme::fs_15() * 1.2 * zoom, theme::FW_STRONG, false),
        Kind::Code | Kind::Fence { .. } => (theme::fs_13() * zoom, FontWeight::NORMAL, true),
        _ => (theme::fs_15() * zoom, FontWeight::NORMAL, false),
    }
}

fn default_run(len: usize, weight: FontWeight, mono: bool, line: &Line) -> TextRun {
    let color = match line.kind {
        Kind::Quote => theme::text_muted(),
        _ => theme::text(),
    };
    TextRun {
        len,
        font: mono_font(weight, mono),
        color: color.into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    }
}

fn mono_font(weight: FontWeight, mono: bool) -> gpui::Font {
    let mut font = theme::ui_font_at(weight);
    if mono {
        font.family = SharedString::from("Cascadia Mono");
    }
    font
}

fn runs_for(inline: &Inline, weight: FontWeight, line: &Line) -> Vec<TextRun> {
    let tone = if matches!(line.kind, Kind::Quote) {
        Tone::Quoted
    } else {
        Tone::Normal
    };
    inline
        .runs
        .iter()
        .map(|run| text_run(run.len, run.style, weight, tone))
        .collect()
}

fn prefix_for(line: &Line, left: Pixels, indent: Pixels) -> (Option<SharedString>, Pixels) {
    match &line.kind {
        Kind::Bullet => (Some("\u{2022}".into()), left + indent),
        Kind::Ordered(number) => (Some(format!("{number}.").into()), left + indent),
        Kind::Task { done } => (
            Some(if *done { "[x]" } else { "[ ]" }.into()),
            left + indent,
        ),
        Kind::Fence { lang, open: true } => (
            Some(if lang.is_empty() { "code" } else { lang }.into()),
            left + theme::s_8(),
        ),
        _ => (None, left),
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "One paint pass for one canvas: layout, geometry, selection and find state"
)]
fn paint(
    layout: &Layout,
    bounds: Bounds<Pixels>,
    selection: Option<TextSel>,
    hits: &[TextHit],
    current: usize,
    focused: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let mask = window.content_mask().bounds;
    let top = mask.top() - bounds.top();
    let bottom = mask.bottom() - bounds.top();
    let visible = layout
        .lines
        .partition_point(|laid| laid.top + laid.height < top)
        .min(layout.lines.len());
    for laid in layout.lines.iter().skip(visible) {
        if laid.top > bottom {
            break;
        }
        paint_line(
            layout, laid, bounds, selection, hits, current, focused, window, cx,
        );
    }
}

#[allow(
    clippy::too_many_arguments,
    clippy::too_many_lines,
    reason = "Every line needs the same page geometry and editor state"
)]
fn paint_line(
    layout: &Layout,
    laid: &Laid,
    bounds: Bounds<Pixels>,
    selection: Option<TextSel>,
    hits: &[TextHit],
    current: usize,
    focused: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let origin = point(bounds.left() + laid.x, bounds.top() + laid.top);
    let left = bounds.left() + layout.left;
    let right = left + layout.column;
    if matches!(laid.kind, Kind::Code | Kind::Fence { .. }) {
        fill_quad(
            window,
            point(left, bounds.top() + laid.top),
            size(right - left, laid.height),
            theme::wash(),
        );
    }
    if laid.header {
        fill_quad(
            window,
            point(left, bounds.top() + laid.top),
            size(right - left, laid.height),
            theme::wash(),
        );
    }
    if matches!(laid.kind, Kind::Quote) {
        fill_quad(
            window,
            point(
                bounds.left() + layout.left + px(f32::from(laid.depth) * 12.) - px(8.),
                bounds.top() + laid.top,
            ),
            size(px(2.), laid.height),
            theme::line_strong(),
        );
    }
    if (matches!(laid.kind, Kind::Rule) && !laid.active) || laid.rule {
        fill_quad(
            window,
            point(left, bounds.top() + laid.top + laid.height / 2.),
            size(right - left, px(1.)),
            if laid.rule {
                theme::line_strong()
            } else {
                theme::line()
            },
        );
        if laid.rule {
            return;
        }
    }
    if let Some(cells) = &laid.cells {
        paint_table(laid, cells, bounds, window, cx);
    }
    if let Some(sel) = selection {
        paint_selection(laid, bounds, sel, window);
    }
    for (ix, hit) in hits.iter().enumerate() {
        if hit.line != laid.line {
            continue;
        }
        let color = if ix == current {
            theme::text_selection()
        } else {
            theme::find_hit()
        };
        if let Some(cells) = &laid.cells {
            paint_table_marks(laid, cells, bounds, hit.start..hit.end, color, window);
        } else {
            let (start, end) = display_range(laid, hit.start, hit.end);
            paint_range(laid, bounds, start..end, color, window);
        }
    }
    if let Some(prefix) = &laid.prefix_line {
        let _ = prefix.paint(
            point(bounds.left() + laid.prefix_x, bounds.top() + laid.top),
            laid.line_height,
            TextAlign::Left,
            None,
            window,
            cx,
        );
    }
    if let Some(wrapped) = &laid.wrapped
        && let Err(err) = wrapped.paint(origin, laid.line_height, TextAlign::Left, None, window, cx)
    {
        log::warn!("rich markdown paint failed: {err}");
    }
    if focused
        && let Some(sel) = selection
        && sel.is_empty()
        && sel.head.line == laid.line
    {
        let col = sel.head.col.min(laid.content_end - laid.source_start);
        if let Some(wrapped) = &laid.wrapped {
            let index = if laid.active {
                col.saturating_sub(laid.content_start - laid.source_start)
            } else {
                laid.inline.as_ref().map_or(0, |inline| {
                    inline.source_to_display(laid.source_start + col)
                })
            };
            if let Some(pos) = wrapped.position_for_index(index, laid.line_height) {
                fill_quad(
                    window,
                    point(origin.x + pos.x, origin.y + pos.y),
                    size(px(2.), laid.line_height),
                    theme::signal(),
                );
            }
        } else {
            fill_quad(
                window,
                point(origin.x, origin.y),
                size(px(2.), laid.line_height),
                theme::signal(),
            );
        }
    }
}

/// Draws an inactive table row: column separators and each cell's text.
fn paint_table(
    laid: &Laid,
    cells: &[Cell],
    bounds: Bounds<Pixels>,
    window: &mut Window,
    cx: &mut App,
) {
    let top = bounds.top() + laid.top;
    for (index, cell) in cells.iter().enumerate() {
        if index > 0 {
            fill_quad(
                window,
                point(bounds.left() + cell.x - px(6.), top),
                size(px(1.), laid.height),
                theme::line(),
            );
        }
        if let Some(wrapped) = &cell.wrapped
            && let Err(err) = wrapped.paint(
                point(bounds.left() + cell.x + px(6.), top),
                laid.line_height,
                TextAlign::Left,
                None,
                window,
                cx,
            )
        {
            log::warn!("rich markdown table paint failed: {err}");
        }
    }
}

/// Paints a source range over the cells of an inactive table row.
fn paint_table_marks(
    laid: &Laid,
    cells: &[Cell],
    bounds: Bounds<Pixels>,
    range: Range<usize>,
    color: gpui::Rgba,
    window: &mut Window,
) {
    for cell in cells {
        let cell_start = cell.source_start.saturating_sub(laid.source_start);
        let cell_end = cell.source_end.saturating_sub(laid.source_start);
        let start = range.start.max(cell_start);
        let end = range.end.min(cell_end);
        if start >= end {
            continue;
        }
        let Some(inline) = &cell.inline else {
            continue;
        };
        let start = inline.source_to_display(laid.source_start + start);
        let end = inline.source_to_display(laid.source_start + end);
        paint_cell_range(laid, cell, bounds, start..end, color, window);
    }
}

/// Paints a display range inside one cell.
fn paint_cell_range(
    laid: &Laid,
    cell: &Cell,
    bounds: Bounds<Pixels>,
    range: Range<usize>,
    color: gpui::Rgba,
    window: &mut Window,
) {
    if range.start >= range.end {
        return;
    }
    let Some(wrapped) = &cell.wrapped else {
        return;
    };
    let x = bounds.left() + cell.x + px(6.);
    let y = bounds.top() + laid.top;
    let width = (cell.width - px(12.)).max(px(1.));
    let Some(a) = wrapped.position_for_index(range.start.min(cell.text.len()), laid.line_height)
    else {
        return;
    };
    let Some(b) = wrapped.position_for_index(range.end.min(cell.text.len()), laid.line_height)
    else {
        return;
    };
    if a.y == b.y {
        fill_quad(
            window,
            point(x + a.x, y + a.y),
            size((b.x - a.x).max(px(1.)), laid.line_height),
            color,
        );
        return;
    }
    fill_quad(
        window,
        point(x + a.x, y + a.y),
        size((width - a.x).max(px(1.)), laid.line_height),
        color,
    );
    let mut row = a.y + laid.line_height;
    while row + laid.line_height < b.y {
        fill_quad(
            window,
            point(x, y + row),
            size(width, laid.line_height),
            color,
        );
        row += laid.line_height;
    }
    fill_quad(
        window,
        point(x, y + b.y),
        size(b.x.max(px(1.)), laid.line_height),
        color,
    );
}

fn paint_selection(laid: &Laid, bounds: Bounds<Pixels>, sel: TextSel, window: &mut Window) {
    let (a, b) = sel.ordered();
    if laid.line < a.line || laid.line > b.line {
        return;
    }
    let len = laid.content_end - laid.source_start;
    let start = if laid.line == a.line { a.col } else { 0 };
    let end = if laid.line == b.line { b.col } else { len };
    if start >= end {
        return;
    }
    if let Some(cells) = &laid.cells {
        paint_table_marks(
            laid,
            cells,
            bounds,
            start..end,
            theme::text_selection(),
            window,
        );
        return;
    }
    let (start, end) = display_range(laid, start, end);
    paint_range(laid, bounds, start..end, theme::text_selection(), window);
}

fn display_range(laid: &Laid, start: usize, end: usize) -> (usize, usize) {
    if laid.active {
        let base = laid.content_start - laid.source_start;
        (
            start.saturating_sub(base).min(laid.text.len()),
            end.saturating_sub(base).min(laid.text.len()),
        )
    } else if let Some(inline) = &laid.inline {
        (
            inline.source_to_display(laid.source_start + start),
            inline.source_to_display(laid.source_start + end),
        )
    } else {
        (start.min(laid.text.len()), end.min(laid.text.len()))
    }
}

fn paint_range(
    laid: &Laid,
    bounds: Bounds<Pixels>,
    range: Range<usize>,
    color: gpui::Rgba,
    window: &mut Window,
) {
    if range.start >= range.end {
        return;
    }
    let Some(wrapped) = &laid.wrapped else {
        return;
    };
    let x = bounds.left() + laid.x;
    let y = bounds.top() + laid.top;
    let Some(a) = wrapped.position_for_index(range.start, laid.line_height) else {
        return;
    };
    let Some(b) = wrapped.position_for_index(range.end, laid.line_height) else {
        return;
    };
    if a.y == b.y {
        fill_quad(
            window,
            point(x + a.x, y + a.y),
            size((b.x - a.x).max(px(1.)), laid.line_height),
            color,
        );
        return;
    }
    // First row: from the start to the wrap.
    fill_quad(
        window,
        point(x + a.x, y + a.y),
        size((laid.text_width - a.x).max(px(1.)), laid.line_height),
        color,
    );
    // Rows in between: the whole width.
    let mut row = a.y + laid.line_height;
    while row + laid.line_height < b.y {
        fill_quad(
            window,
            point(x, y + row),
            size(laid.text_width, laid.line_height),
            color,
        );
        row += laid.line_height;
    }
    // Last row: from the left to the end.
    fill_quad(
        window,
        point(x, y + b.y),
        size(b.x.max(px(1.)), laid.line_height),
        color,
    );
}

fn fill_quad(
    window: &mut Window,
    origin: Point<Pixels>,
    size: gpui::Size<Pixels>,
    color: gpui::Rgba,
) {
    if size.width <= Pixels::ZERO || size.height <= Pixels::ZERO {
        return;
    }
    window.paint_quad(fill(Bounds::new(origin, size), color));
}
