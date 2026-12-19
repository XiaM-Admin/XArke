//! Office previews (`.docx`, `.xlsx`, `.pptx` and the legacy `.xls`, `.xlsb`, `.ods` workbooks)
//! for the preview pane and Quick Look.
//!
//! OOXML is parsed by Arke's own reader (`arke_core::office`, zip + XML) and old workbooks by
//! `calamine`; parsing runs on the preview thread. Office, COM and shell preview handlers are
//! never involved. Documents show their text and embedded pictures, workbooks one sheet as a grid
//! with styles, merged cells, column widths, row heights and anchored pictures (Quick Look and the
//! pane switch sheets with tabs), and presentations their slides as text cards with embedded
//! pictures: scrolled through in the pane (the embedded thumbnail standing in for the first),
//! turned with the PDF page keys in Quick Look.
//!
//! Legacy Word/PowerPoint binaries (`.doc`, `.ppt`) are still not parsed: they keep the kind icon
//! like other files.

use std::ops::Deref;
use std::path::Path;
use std::sync::Arc;

use arke_core::office::{
    self, Anchor, Block, Borders, Cell, Document, HAlign, Merge, OfficeError, OfficeKind, Picture,
    PictureFormat, Presentation, Slide, Span, Workbook, column_name,
};
use arke_core::{Entry, Fs};
use gpui::{
    AnyElement, Bounds, ClickEvent, Context, FontStyle, FontWeight, HighlightStyle, ObjectFit,
    Pixels, Point, RenderImage, SharedString, StyledText, div, img, point, prelude::*, px,
};
use rust_i18n::t;

use super::super::{AppEvent, kind_icon, spawn_thread};
use super::{
    Explorer, IMAGE_SIDE, PANE_IMAGE_RATIO, PageTurn, PreviewBody, PreviewData, fit_rect, pdf_pad,
    pdf_pad_bottom,
};

/// Long side of a decoded picture embedded in an Office file.
const OFFICE_IMAGE_SIDE: u32 = 1024;

/// A Word document on screen, with its decoded block pictures.
pub(crate) struct DocumentView {
    pub(crate) doc: Arc<Document>,
    /// Decoded pictures parallel to `doc.blocks` (`Some` only for `Block::Picture`).
    pub(crate) images: Vec<Option<Arc<RenderImage>>>,
}

impl Deref for DocumentView {
    type Target = Document;

    fn deref(&self) -> &Document {
        &self.doc
    }
}

impl DocumentView {
    pub(super) fn drop_images(&self, cx: &mut gpui::App) {
        drop_images(self.images.clone(), cx);
    }
}

/// A workbook sheet that was read off the UI thread, with its decoded pictures.
pub(crate) struct LoadedWorkbook {
    pub(crate) book: Workbook,
    pub(crate) images: Vec<Option<Arc<RenderImage>>>,
}

/// Drops a set of decoded office pictures from the GPU atlas.
fn drop_images(images: Vec<Option<Arc<RenderImage>>>, cx: &mut gpui::App) {
    for image in images.into_iter().flatten() {
        crate::media::drop_image_later(image, cx);
    }
}

pub(super) fn drop_image_set(images: Vec<Option<Arc<RenderImage>>>, cx: &mut gpui::App) {
    drop_images(images, cx);
}

pub(super) fn drop_slide_images(
    thumb: Option<Arc<RenderImage>>,
    images: Vec<Vec<Option<Arc<RenderImage>>>>,
    cx: &mut gpui::App,
) {
    if let Some(image) = thumb {
        crate::media::drop_image_later(image, cx);
    }
    for image in images.into_iter().flatten().flatten() {
        crate::media::drop_image_later(image, cx);
    }
}

/// Decodes an embedded picture for drawing; unsupported formats (EMF/WMF) just return `None`.
fn decode_picture(picture: &Picture) -> Option<Arc<RenderImage>> {
    if matches!(
        picture.format,
        PictureFormat::Emf | PictureFormat::Wmf | PictureFormat::Svg | PictureFormat::Other
    ) {
        return None;
    }
    arke_core::thumbs::decode_photo(&picture.data, OFFICE_IMAGE_SIDE)
        .ok()
        .and_then(|photo| crate::media::to_render_image(photo.image))
}

fn decode_document_images(doc: &Document) -> Vec<Option<Arc<RenderImage>>> {
    doc.blocks
        .iter()
        .map(|block| match block {
            Block::Picture(picture) => decode_picture(picture),
            _ => None,
        })
        .collect()
}

fn decode_sheet_images(book: &Workbook) -> Vec<Option<Arc<RenderImage>>> {
    book.sheet
        .images
        .iter()
        .map(|image| decode_picture(&image.picture))
        .collect()
}

fn decode_slide_images(deck: &Presentation) -> Vec<Vec<Option<Arc<RenderImage>>>> {
    deck.slides
        .iter()
        .map(|slide| slide.images.iter().map(decode_picture).collect())
        .collect()
}
use crate::a11y::A11yExt as _;
use crate::theme::{self, UiFont as _};

/// Height of a sheet row and of the column letters
fn row_cell_h() -> gpui::Pixels {
    theme::s_24()
}
/// Narrowest and widest sheet column (logical pixels at 12 px text)
const COL_MIN: f32 = 44.;
const COL_MAX: f32 = 240.;

/// A workbook on screen: one sheet's cells, its decoded pictures, and a sheet being loaded.
pub(crate) struct WorkbookView {
    pub(crate) book: Arc<Workbook>,
    /// Decoded pictures parallel to `book.sheet.images`.
    pub(crate) images: Vec<Option<Arc<RenderImage>>>,
    /// Sheet being read to replace this one
    pub(crate) pending: Option<usize>,
}

impl WorkbookView {
    pub(super) fn new(book: Workbook, images: Vec<Option<Arc<RenderImage>>>) -> Self {
        Self {
            book: Arc::new(book),
            images,
            pending: None,
        }
    }

    pub(super) fn drop_images(self, cx: &mut gpui::App) {
        drop_images(self.images, cx);
    }
}

/// A presentation on screen: the slides, the thumbnail for the pane, and the slide Quick Look
/// shows.
pub(crate) struct SlidesView {
    pub(crate) deck: Arc<Presentation>,
    /// Decoded pictures parallel to each slide's `images`.
    pub(crate) images: Vec<Vec<Option<Arc<RenderImage>>>>,
    thumb: Option<Arc<RenderImage>>,
    pub(crate) page: usize,
}

impl SlidesView {
    pub(super) fn new(
        deck: Presentation,
        thumb: Option<Arc<RenderImage>>,
        images: Vec<Vec<Option<Arc<RenderImage>>>>,
    ) -> Self {
        Self {
            deck: Arc::new(deck),
            images,
            thumb,
            page: 0,
        }
    }

    /// Whether the embedded thumbnail decoded (tests).
    #[cfg(test)]
    pub(crate) const fn has_thumb(&self) -> bool {
        self.thumb.is_some()
    }

    /// Drops the thumbnail and every embedded slide picture from the GPU atlas.
    pub(super) fn drop_thumb(self, cx: &mut gpui::App) {
        if let Some(image) = self.thumb {
            crate::media::drop_image_later(image, cx);
        }
        for image in self.images.into_iter().flatten().flatten() {
            crate::media::drop_image_later(image, cx);
        }
    }
}

/// Estimated width of text at 12 px (CJK and other wide characters count double).
fn text_width(text: &str) -> f32 {
    text.chars()
        .take(64)
        .map(|c| if u32::from(c) >= 0x2E80 { 12. } else { 7. })
        .sum()
}

/// Column widths in pixels at 12 px text: from the file when stored, otherwise fitted to each
/// column's widest cell.
fn column_widths(book: &Workbook) -> Vec<f32> {
    let sheet = &book.sheet;
    (0..sheet.columns())
        .map(|c| {
            if let Some(width) = sheet.col_info.get(c).and_then(|col| col.width) {
                return (width * 7. + 5.).clamp(8., 2000.);
            }
            let widest = sheet
                .rows
                .iter()
                .filter_map(|row| row.get(c))
                .map(|cell| text_width(&cell.text))
                .fold(0., f32::max);
            (widest + 14.).clamp(COL_MIN, COL_MAX)
        })
        .collect()
}

/// Reads an Office file on a background thread (`sheet` picks a workbook's sheet).
pub(super) fn load_office(
    fs: &dyn Fs,
    path: &Path,
    size: u64,
    kind: OfficeKind,
    sheet: usize,
) -> PreviewData {
    if size > office::MAX_FILE {
        return PreviewData::Unreadable(t!("preview.office_too_large").into_owned());
    }
    let Ok(reader) = fs.open(path) else {
        return PreviewData::Nothing;
    };
    let read = match kind {
        OfficeKind::Document => office::read_document(reader).map(|doc| {
            let images = decode_document_images(&doc);
            PreviewData::Document(DocumentView {
                doc: Arc::new(doc),
                images,
            })
        }),
        OfficeKind::Workbook | OfficeKind::LegacyWorkbook => {
            let book = if kind == OfficeKind::LegacyWorkbook {
                office::read_legacy_workbook(reader, sheet)
            } else {
                office::read_workbook(reader, sheet)
            };
            book.map(|book| {
                let images = decode_sheet_images(&book);
                PreviewData::Workbook(LoadedWorkbook { book, images })
            })
        }
        OfficeKind::Presentation => office::read_presentation(reader).map(|mut deck| {
            // A thumbnail that doesn't decode (some tools write WMF) just isn't shown.
            let thumb = deck
                .thumbnail
                .take()
                .and_then(|bytes| arke_core::thumbs::decode_photo(&bytes, IMAGE_SIDE).ok())
                .and_then(|photo| crate::media::to_render_image(photo.image));
            let images = decode_slide_images(&deck);
            PreviewData::Slides {
                deck,
                thumb,
                images,
            }
        }),
    };
    read.unwrap_or_else(|e| {
        log::info!("office preview of {} failed: {e}", path.display());
        PreviewData::Unreadable(
            match e {
                OfficeError::Protected => t!("preview.office_protected"),
                OfficeError::TooLarge => t!("preview.office_too_large"),
                OfficeError::Malformed | OfficeError::Io(_) => t!("preview.office_unreadable"),
            }
            .into_owned(),
        )
    })
}

/// Documents, workbooks and presentations (their slide list) get a page-shaped frame in the
/// pane, like PDFs.
pub(super) fn page_shaped(entry: &Entry) -> bool {
    office::office_kind(&entry.name).is_some()
}

/// Extra detail rows: sheet and slide counts.
pub(super) fn details(body: &PreviewBody) -> Option<(String, String)> {
    match body {
        PreviewBody::Workbook(view) => Some((
            t!("preview.sheets").into_owned(),
            arke_core::format::format_count(view.book.names.len()),
        )),
        PreviewBody::Slides(view) => Some((
            t!("preview.slides").into_owned(),
            arke_core::format::format_count(view.deck.count),
        )),
        _ => None,
    }
}

impl Explorer {
    /// A sheet read for the workbook on screen (a click on a sheet tab). Returns `data` when it
    /// was something else.
    pub(super) fn handle_sheet(
        &mut self,
        data: PreviewData,
        cx: &mut Context<Self>,
    ) -> Option<PreviewData> {
        let Some(preview) = self.preview.as_mut() else {
            return Some(data);
        };
        let PreviewBody::Workbook(view) = &mut preview.body else {
            return Some(data);
        };
        if view.pending.is_none() {
            return Some(data);
        }
        match data {
            PreviewData::Workbook(loaded) => {
                let old = std::mem::replace(view, WorkbookView::new(loaded.book, loaded.images));
                old.drop_images(cx);
                self.preview_scroll.set_offset(point(px(0.), px(0.)));
                self.look_scroll.set_offset(point(px(0.), px(0.)));
            }
            // A sheet that failed to read: stay on the current one.
            _ => view.pending = None,
        }
        cx.notify();
        None
    }

    /// Shows sheet `index` of the workbook on screen, read in the background while the current
    /// one stays up.
    pub(crate) fn select_sheet(&mut self, index: usize, cx: &mut Context<Self>) {
        let generation = self.preview_gen;
        let Some(preview) = self.preview.as_mut() else {
            return;
        };
        let PreviewBody::Workbook(view) = &mut preview.body else {
            return;
        };
        if view.pending.unwrap_or(view.book.index) == index {
            return;
        }
        view.pending = Some(index);
        let (path, size) = (preview.path.clone(), preview.entry.size);
        let kind = path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(office::office_kind)
            .unwrap_or(OfficeKind::Workbook);
        let fs = Arc::clone(&self.services.fs);
        let tx = self.events_tx.clone();
        spawn_thread("preview-sheet", move || {
            let data = load_office(fs.as_ref(), &path, size, kind, index);
            let _ = tx.send(AppEvent::Preview { generation, data });
        });
        cx.notify();
    }

    /// Page keys on a presentation in Quick Look: `None` when it isn't one.
    pub(super) fn turn_slide(&mut self, turn: PageTurn, cx: &mut Context<Self>) -> Option<bool> {
        let Some(PreviewBody::Slides(view)) = self.preview.as_mut().map(|p| &mut p.body) else {
            return None;
        };
        let pages = u32::try_from(view.deck.slides.len()).unwrap_or(u32::MAX);
        if pages < 2 {
            return Some(false);
        }
        let page = u32::try_from(view.page).unwrap_or(0);
        if let Some(next) = super::turned(page, pages, turn) {
            view.page = next as usize;
            self.look_scroll.set_offset(point(px(0.), px(0.)));
            cx.notify();
        }
        Some(true)
    }

    /// Quick Look on a workbook: the grid, with sheet tabs below when there are several.
    pub(super) fn workbook_look(&self, view: &WorkbookView, cx: &mut Context<Self>) -> AnyElement {
        let grid = sheet_grid_at(
            view,
            Some(self.doc_zoom()),
            &self.look_scroll,
            Some((
                std::rc::Rc::clone(&self.look_scrollbar),
                std::rc::Rc::clone(&self.look_hscrollbar),
            )),
        );
        if view.book.names.len() < 2 {
            return grid;
        }
        div()
            .size_full()
            .flex()
            .flex_col()
            .gap(theme::s_8())
            .child(div().flex_1().min_h_0().child(grid))
            .child(sheet_tabs(view, cx))
            .into_any_element()
    }

    /// Quick Look on a presentation: one slide as a text card on the stage, with the floating
    /// "Slide N of M" pill below like a PDF's pages.
    pub(super) fn slides_look(&self, view: &SlidesView, cx: &mut Context<Self>) -> AnyElement {
        let fit = fit_rect(Bounds::new(Point::default(), self.look_page_area()), 16, 9);
        let pages = view.deck.slides.len();
        let page = view.page.min(pages.saturating_sub(1));
        let card = slide_card_at(
            view.deck.slides.get(page),
            view.images.get(page).map(Vec::as_slice),
            Some(fit.size),
            true,
            self.doc_zoom(),
            &self.look_scroll,
        );
        // Zoomed text can outgrow the card, which then scrolls.
        let card = div()
            .relative()
            .flex_none()
            .w(fit.size.width)
            .h(fit.size.height)
            .child(card)
            .child(crate::scrollbar::scrollbar(
                self.look_scroll.clone(),
                std::rc::Rc::clone(&self.look_scrollbar),
            ));
        div()
            .size_full()
            .pt(pdf_pad())
            .px(pdf_pad())
            .pb(pdf_pad_bottom())
            .flex()
            .items_center()
            .justify_center()
            .child(card)
            .when(pages > 1, |d| {
                d.child(Self::page_pill(
                    t!(
                        "preview.slide_of",
                        page = arke_core::format::format_count(page + 1),
                        pages = arke_core::format::format_count(pages)
                    )
                    .into_owned(),
                    (page > 0, page + 1 < pages),
                    [
                        ("ql-prev-slide", t!("preview.prev_slide").into_owned()),
                        ("ql-next-slide", t!("preview.next_slide").into_owned()),
                    ],
                    false,
                    cx,
                ))
            })
            .into_any_element()
    }
}

/// The sheet tabs under a workbook (when it has more than one visible sheet).
fn sheet_tabs(view: &WorkbookView, cx: &mut Context<Explorer>) -> AnyElement {
    let active = view.pending.unwrap_or(view.book.index);
    div()
        .id("sheet-tabs")
        .debug_selector(|| "sheet-tabs".into())
        .flex_none()
        .flex()
        .items_center()
        .gap(theme::s_4())
        .overflow_x_scroll()
        .children(view.book.names.iter().enumerate().map(|(ix, name)| {
            div()
                .id(("sheet-tab", ix))
                .debug_selector(move || format!("sheet-tab-{ix}"))
                .h(theme::h_ctl_sm())
                .px(theme::s_12())
                .flex()
                .flex_none()
                .items_center()
                .rounded(theme::r_4())
                .text_size(theme::fs_12())
                .whitespace_nowrap()
                .a11y_toggle(SharedString::from(name.clone()), ix == active)
                .when(ix == active, |d| {
                    d.bg(theme::wash_strong()).text_color(theme::text())
                })
                .when(ix != active, |d| {
                    d.cursor_pointer()
                        .text_color(theme::text_muted())
                        .hover(|s| s.bg(theme::wash()))
                })
                .child(SharedString::from(name.clone()))
                .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                    this.select_sheet(ix, cx);
                }))
        }))
        .into_any_element()
}

/// The preview pane's workbook: the grid with switchable sheet tabs below it.
pub(super) fn workbook_pane(
    view: &WorkbookView,
    large: bool,
    scroll: &gpui::ScrollHandle,
    bars: Option<SheetBars>,
    cx: &mut Context<Explorer>,
) -> AnyElement {
    let grid = sheet_grid(view, large, scroll, bars);
    if view.book.names.len() < 2 {
        return grid;
    }
    div()
        .size_full()
        .flex()
        .flex_col()
        .gap(theme::s_8())
        .child(div().flex_1().min_h_0().child(grid))
        .child(sheet_tabs(view, cx))
        .into_any_element()
}

// ───────────────────────── Documents ─────────────────────────

/// A document's blocks, scrollable like the Markdown preview (a reading column in Quick Look).
pub(super) fn document_body(
    doc: &DocumentView,
    large: bool,
    scroll: &gpui::ScrollHandle,
) -> AnyElement {
    document_at(doc, large.then_some(1.), scroll)
}

/// [`document_body`]; `zoom` is Quick Look's text scale (`None` in the pane).
pub(super) fn document_at(
    doc: &DocumentView,
    zoom: Option<f32>,
    scroll: &gpui::ScrollHandle,
) -> AnyElement {
    let large = zoom.is_some();
    let zoom = zoom.unwrap_or(1.);
    div()
        .id("preview-document")
        .size_full()
        .overflow_y_scroll()
        .track_scroll(scroll)
        // Quick Look reads like the Markdown page: a sheet on the stage.
        .when(large, |d| d.p(theme::s_24()))
        .when(!large, |d| d.p(theme::s_12()).map(theme::preview_sheet))
        .child(
            div().w_full().flex().justify_center().child(
                div()
                    .w_full()
                    // Zoomed text keeps as many words per line, up to the stage's width.
                    .max_w(theme::read_w() * zoom)
                    .when(large, |d| {
                        d.px(theme::s_32())
                            .py(theme::s_24())
                            .map(theme::preview_sheet)
                            .rounded(theme::r_12())
                    })
                    .child(document_view(doc, large, zoom)),
            ),
        )
        .into_any_element()
}

fn document_view(doc: &DocumentView, large: bool, zoom: f32) -> AnyElement {
    let max_w = (theme::read_w() * zoom
        - if large {
            theme::s_32() * 2.
        } else {
            theme::s_12() * 2.
        })
    .as_f32()
    .max(120.);
    div()
        .flex()
        .flex_col()
        .gap(theme::s_6())
        .ui_font()
        .child(blocks_of_with(
            &doc.blocks,
            Some(&doc.images),
            large,
            zoom,
            max_w,
        ))
        .when(doc.truncated, |d| d.child(truncated_note()))
        .into_any_element()
}

/// The blocks of a document as the preview draws them; a mail body uses the same renderer.
pub(crate) fn blocks_of(blocks: &[Block], large: bool, zoom: f32) -> AnyElement {
    blocks_of_with(blocks, None, large, zoom, theme::read_w().as_f32())
}

fn blocks_of_with(
    blocks: &[Block],
    images: Option<&[Option<Arc<RenderImage>>]>,
    large: bool,
    zoom: f32,
    max_w: f32,
) -> AnyElement {
    let body = if large {
        theme::fs_15()
    } else {
        theme::fs_13()
    } * zoom;
    let small = theme::fs_12() * zoom;
    let blocks = blocks.iter().enumerate().map(|(ix, block)| match block {
        Block::Heading { level, spans } => div()
            .mt(theme::s_4())
            .text_size(match level {
                1 => theme::fs_20() * zoom,
                2 => theme::fs_15() * zoom,
                _ => body,
            })
            .font_weight(theme::FW_STRONG)
            .child(rich(spans))
            .into_any_element(),
        Block::Paragraph(spans) if spans.is_empty() => div().h(theme::s_4()).into_any_element(),
        Block::Paragraph(spans) => div().child(rich(spans)).into_any_element(),
        Block::ListItem { depth, spans } => div()
            .flex()
            .gap(theme::s_6())
            .pl(theme::s_4() + theme::s_16() * f32::from(*depth))
            .child(
                div()
                    .flex_none()
                    .text_color(theme::text_subtle())
                    .child("•"),
            )
            .child(div().flex_1().min_w_0().child(rich(spans)))
            .into_any_element(),
        Block::Table(rows) => table_view(rows, small),
        Block::PageBreak => div()
            .my(theme::s_8())
            .h(px(1.))
            .bg(theme::line_strong())
            .into_any_element(),
        Block::Image => picture_placeholder(t!("preview.office_image").into_owned(), small),
        Block::Picture(picture) => {
            match images.and_then(|all| all.get(ix)).and_then(Option::as_ref) {
                Some(image) => picture_view(Arc::clone(image), max_w),
                None => picture_placeholder(
                    format!(
                        "{} · {}",
                        picture.format.label(),
                        t!("preview.office_image")
                    ),
                    small,
                ),
            }
        }
    });
    div()
        .flex()
        .flex_col()
        .gap(theme::s_6())
        .ui_font()
        .text_size(body)
        .text_color(theme::text())
        .children(blocks)
        .into_any_element()
}

/// A decoded document or slide picture, scaled to fit `max_w` without upscaling.
fn picture_view(image: Arc<RenderImage>, max_w: f32) -> AnyElement {
    let size = image.size(0);
    let natural_w = size.width.0.max(1) as f32;
    let natural_h = size.height.0.max(1) as f32;
    let w = natural_w.min(max_w.max(1.));
    let h = (w * natural_h / natural_w).max(1.);
    div()
        .flex()
        .flex_none()
        .child(
            img(image)
                .w(px(w))
                .h(px(h))
                .object_fit(ObjectFit::Contain)
                .rounded(theme::r_4()),
        )
        .into_any_element()
}

/// A placeholder for a picture that can't be decoded (EMF/WMF, missing image, ...).
fn picture_placeholder(label: String, small: Pixels) -> AnyElement {
    div()
        .flex()
        .flex_none()
        .child(
            div()
                .flex()
                .items_center()
                .gap(theme::s_6())
                .px(theme::s_8())
                .py(theme::s_4())
                .rounded(theme::r_4())
                .bg(theme::wash_strong())
                .text_size(small)
                .text_color(theme::text_subtle())
                .child(kind_icon(
                    arke_core::filetype::FileKind::Image,
                    crate::theme::scaled_px(14.),
                ))
                .child(label),
        )
        .into_any_element()
}

/// Text runs with their bold and italic ranges.
fn rich(spans: &[Span]) -> StyledText {
    let mut text = String::new();
    let mut marks = Vec::new();
    for span in spans {
        let start = text.len();
        text.push_str(&span.text);
        if span.bold || span.italic {
            marks.push((
                start..text.len(),
                HighlightStyle {
                    font_weight: span.bold.then_some(FontWeight::BOLD),
                    font_style: span.italic.then_some(FontStyle::Italic),
                    ..HighlightStyle::default()
                },
            ));
        }
    }
    StyledText::new(SharedString::from(text)).with_highlights(marks)
}

/// A table as an even grid with hairlines.
fn table_view(rows: &[Vec<String>], text: Pixels) -> AnyElement {
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0).max(1);
    div()
        .my(theme::s_4())
        .flex()
        .flex_col()
        .rounded(theme::r_4())
        .border_1()
        .border_color(theme::line())
        .text_size(text)
        .children(rows.iter().enumerate().map(|(r, row)| {
            div()
                .flex()
                .when(r > 0, |d| d.border_t_1().border_color(theme::line()))
                .children((0..cols).map(|c| {
                    div()
                        .flex_1()
                        .min_w_0()
                        .px(theme::s_6())
                        .py(theme::s_4())
                        .when(c > 0, |d| d.border_l_1().border_color(theme::line()))
                        .child(row.get(c).cloned().unwrap_or_default())
                }))
        }))
        .into_any_element()
}

fn truncated_note() -> AnyElement {
    div()
        .pt(theme::s_8())
        .text_size(theme::fs_12())
        .text_color(theme::text_subtle())
        .child(t!("preview.office_truncated").into_owned())
        .into_any_element()
}

// ───────────────────────── Sheets ─────────────────────────

/// The vertical and sideways scrollbar states of a sheet.
pub(super) type SheetBars = (
    crate::scrollbar::ScrollbarDrag,
    crate::scrollbar::ScrollbarDrag,
);

/// An `0xRRGGBB` colour as GPUI's colour type.
fn rgb_color(color: u32) -> gpui::Rgba {
    gpui::rgb(color)
}

/// Authored colours that already read at least this well are kept: WCAG's 3:1 for graphics and
/// large text is the floor workbook colours are expected to meet.
const KEEP_CONTRAST: f32 = 3.0;
/// Text colours below [`KEEP_CONTRAST`] are moved until they meet WCAG AA body text.
const READ_CONTRAST: f32 = 4.5;
/// Channel spread (0–1) within which a colour counts as a neutral grey, not a tint.
const NEUTRAL_SPREAD: f32 = 0.06;

/// Relative luminance of an sRGB colour (0 black, 1 white).
fn luminance(c: gpui::Rgba) -> f32 {
    let lin = |v: f32| {
        if v <= 0.039_28 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(c.r) + 0.7152 * lin(c.g) + 0.0722 * lin(c.b)
}

/// WCAG contrast ratio between two opaque colours (1..21).
fn contrast(a: gpui::Rgba, b: gpui::Rgba) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Whether a colour is a shade of grey (black and white included) rather than a tinted ink.
fn is_neutral(c: gpui::Rgba) -> bool {
    let max = c.r.max(c.g).max(c.b);
    let min = c.r.min(c.g).min(c.b);
    max - min <= NEUTRAL_SPREAD
}

/// `ink` moved in linear light toward white (`lighten`) or black by `t` (0..=1), quantised to
/// the 8-bit colour that is actually painted so contrast checks see the real result.
fn light_shift(ink: gpui::Rgba, t: f32, lighten: bool) -> gpui::Rgba {
    let linear = |v: f32| {
        if v <= 0.039_28 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    let encode = |v: f32| {
        let v = v.clamp(0., 1.);
        let c = if v <= 0.003_130_8 {
            v * 12.92
        } else {
            1.055 * v.powf(1. / 2.4) - 0.055
        };
        (c * 255.).round() / 255.
    };
    let channel = |v: f32| {
        let l = linear(v);
        let moved = if lighten {
            l + (1. - l) * t
        } else {
            l * (1. - t)
        };
        encode(moved)
    };
    gpui::Rgba {
        r: channel(ink.r),
        g: channel(ink.g),
        b: channel(ink.b),
        a: 1.,
    }
}

/// [`ink`] itself when it already reaches `target` contrast against `bg`; otherwise moved toward
/// white or black (whichever end contrasts more with `bg`) just far enough to reach it, keeping
/// the hue.
fn readable_ink(ink: gpui::Rgba, bg: gpui::Rgba, target: f32) -> gpui::Rgba {
    if contrast(ink, bg) >= target {
        return ink;
    }
    let lighten = contrast(theme::contrast_white(), bg) >= contrast(theme::contrast_black(), bg);
    let (mut low, mut high) = (0.0_f32, 1.0_f32);
    for _ in 0..16 {
        let mid = f32::midpoint(low, high);
        if contrast(light_shift(ink, mid, lighten), bg) >= target {
            high = mid;
        } else {
            low = mid;
        }
    }
    light_shift(ink, high, lighten)
}

/// Text colour of a cell on the dark sheet.
///
/// Workbooks are authored on white paper: a cell with no font colour expects black text, an
/// authored fill keeps its colour, and authored font colours assume a white backdrop. On the dark
/// sheet an unstyled cell takes `on_paper` (the app's ink), a filled cell takes whichever of
/// `on_paper` / `on_light` reads better on that fill, and an authored colour that falls below
/// [`KEEP_CONTRAST`] is brought back: neutral greys take that best ink, tinted colours move
/// toward white or black until they reach [`READ_CONTRAST`].
fn dark_sheet_ink(
    color: Option<u32>,
    fill: Option<u32>,
    paper: gpui::Rgba,
    on_paper: gpui::Rgba,
    on_light: gpui::Rgba,
) -> gpui::Rgba {
    let bg = fill.map_or(paper, rgb_color);
    let best = if contrast(on_light, bg) >= contrast(on_paper, bg) {
        on_light
    } else {
        on_paper
    };
    match color.map(rgb_color) {
        None => readable_ink(best, bg, READ_CONTRAST),
        Some(ink) if contrast(ink, bg) >= KEEP_CONTRAST => ink,
        Some(ink) if is_neutral(ink) => readable_ink(best, bg, READ_CONTRAST),
        Some(ink) => readable_ink(ink, bg, READ_CONTRAST),
    }
}

/// A border colour inside a cell on the dark sheet: kept while it reads, lifted until it reaches
/// [`KEEP_CONTRAST`] otherwise. Excel's black borders become visible grey lines instead of
/// vanishing into the dark sheet.
fn dark_sheet_border(color: u32, bg: gpui::Rgba) -> gpui::Rgba {
    let ink = rgb_color(color);
    if contrast(ink, bg) >= KEEP_CONTRAST {
        ink
    } else {
        readable_ink(ink, bg, KEEP_CONTRAST)
    }
}

/// The default gridline of a workbook grid: the usual hairline in light themes, a step stronger
/// in dark themes where 8% ink nearly vanishes into the sheet.
fn sheet_grid_line() -> gpui::Rgba {
    if theme::is_dark() {
        theme::line_strong()
    } else {
        theme::line()
    }
}

/// Border sides drawn as thin overlays so each side can keep its own colour and width.
fn border_lines(borders: &Borders, scale: f32, bg: gpui::Rgba) -> Vec<AnyElement> {
    let mut out = Vec::new();
    let dark = theme::is_dark();
    let color = |c: Option<u32>| match c {
        Some(c) if dark => dark_sheet_border(c, bg),
        Some(c) => rgb_color(c),
        None => theme::line_strong(),
    };
    if let Some(b) = borders.top {
        out.push(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px((f32::from(b.width) * scale).clamp(1., 4.)))
                .bg(color(b.color))
                .into_any_element(),
        );
    }
    if let Some(b) = borders.bottom {
        out.push(
            div()
                .absolute()
                .bottom_0()
                .left_0()
                .right_0()
                .h(px((f32::from(b.width) * scale).clamp(1., 4.)))
                .bg(color(b.color))
                .into_any_element(),
        );
    }
    if let Some(b) = borders.left {
        out.push(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left_0()
                .w(px((f32::from(b.width) * scale).clamp(1., 4.)))
                .bg(color(b.color))
                .into_any_element(),
        );
    }
    if let Some(b) = borders.right {
        out.push(
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .right_0()
                .w(px((f32::from(b.width) * scale).clamp(1., 4.)))
                .bg(color(b.color))
                .into_any_element(),
        );
    }
    out
}

/// One cell (or merged range) drawn at its pixel rectangle with its style.
fn cell_div(cell: &Cell, rect: (f32, f32, f32, f32), base_font: Pixels, scale: f32) -> gpui::Div {
    let (x, y, w, h) = rect;
    let style = &cell.style;
    let paper = theme::sheet_paper();
    let bg = style.fill.map_or(paper, rgb_color);
    // Light themes sit on white paper just like Excel, so authored colours stay verbatim. On the
    // dark sheet the ink follows the cell's actual backdrop (fill, or the dark paper).
    let ink = if theme::is_dark() {
        dark_sheet_ink(
            style.color,
            style.fill,
            paper,
            theme::text(),
            theme::light_text(),
        )
    } else {
        style.color.map_or_else(theme::text, rgb_color)
    };
    let mut d = div()
        .absolute()
        .left(px(x))
        .top(px(y))
        .w(px(w))
        .h(px(h))
        .overflow_hidden()
        .flex()
        .items_center()
        .px(theme::s_6());
    if let Some(fill) = style.fill {
        d = d.bg(rgb_color(fill));
    }
    d = match style.align {
        HAlign::Center => d.justify_center(),
        HAlign::Right => d.justify_end(),
        HAlign::Left => d,
        HAlign::General if cell.numeric => d.justify_end(),
        HAlign::General => d,
    };
    let font_size = base_font * (style.font_size / 11.0).clamp(0.55, 4.0);
    let text = div()
        .min_w_0()
        .truncate()
        .text_size(font_size)
        .text_color(ink)
        .when(style.bold, |t| t.font_weight(FontWeight::BOLD))
        .when(style.italic, |t| t.italic())
        .when(style.underline, |t| t.underline())
        .child(SharedString::from(cell.text.clone()));
    d = d.child(text);
    for line in border_lines(&style.borders, scale, bg) {
        d = d.child(line);
    }
    let grid = sheet_grid_line();
    if style.borders.right.is_none() {
        d = d.border_r_1().border_color(grid);
    }
    if style.borders.bottom.is_none() {
        d = d.border_b_1().border_color(grid);
    }
    d
}

/// Pixel rectangle of a sheet picture anchor.
fn anchor_rect(
    anchor: &Anchor,
    col_x: &[f32],
    row_y: &[f32],
    cols: usize,
    rows: usize,
    scale: f32,
) -> Option<(f32, f32, f32, f32)> {
    let emu =
        |v: i64| -> f32 { (v.clamp(-1_000_000_000, 1_000_000_000) as f64 / 9525.0) as f32 * scale };
    let col_px = |c: u32| -> f32 {
        let c = usize::try_from(c).unwrap_or(usize::MAX);
        if c <= cols {
            col_x[c]
        } else {
            col_x[cols] + (c - cols) as f32 * 64. * scale
        }
    };
    let row_px = |r: u32| -> f32 {
        let r = usize::try_from(r).unwrap_or(usize::MAX);
        if r <= rows {
            row_y[r]
        } else {
            row_y[rows] + (r - rows) as f32 * 20. * scale
        }
    };
    let (x, y, w, h) = match *anchor {
        Anchor::TwoCell {
            from_row,
            from_col,
            from_row_off,
            from_col_off,
            to_row,
            to_col,
            to_row_off,
            to_col_off,
        } => {
            let x1 = col_px(from_col) + emu(from_col_off);
            let y1 = row_px(from_row) + emu(from_row_off);
            let x2 = col_px(to_col) + emu(to_col_off);
            let y2 = row_px(to_row) + emu(to_row_off);
            (x1, y1, x2 - x1, y2 - y1)
        }
        Anchor::OneCell {
            row,
            col,
            row_off,
            col_off,
            width,
            height,
        } => (
            col_px(col) + emu(col_off),
            row_px(row) + emu(row_off),
            emu(width),
            emu(height),
        ),
        Anchor::Absolute {
            x,
            y,
            width,
            height,
        } => (emu(x), emu(y), emu(width), emu(height)),
    };
    if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) || w <= 0.5 || h <= 0.5 {
        return None;
    }
    Some((x, y, w.min(6000.), h.min(6000.)))
}

/// A sheet as a grid: column letters and row numbers stay in place while the cells scroll both
/// ways. Only the rows in view are built.
pub(super) fn sheet_grid(
    view: &WorkbookView,
    large: bool,
    scroll: &gpui::ScrollHandle,
    bars: Option<SheetBars>,
) -> AnyElement {
    sheet_grid_at(view, large.then_some(1.), scroll, bars)
}

/// [`sheet_grid`]; `zoom` is Quick Look's text scale (`None` in the pane). Rows and columns grow
/// with the text.
#[allow(
    clippy::too_many_lines,
    reason = "Header, gutter, cells, merges and pictures share the same scroll geometry"
)]
fn sheet_grid_at(
    view: &WorkbookView,
    zoom: Option<f32>,
    scroll: &gpui::ScrollHandle,
    bars: Option<SheetBars>,
) -> AnyElement {
    let large = zoom.is_some();
    let sheet = &view.book.sheet;
    let empty_note = || {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::r_8())
            .bg(theme::wash())
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle())
            .child(t!("preview.sheet_empty").into_owned())
            .into_any_element()
    };
    let rows = sheet.rows.len();
    let cols = sheet.columns();
    if rows == 0 || cols == 0 {
        return empty_note();
    }
    let zoom = zoom.unwrap_or(1.);
    // Quick Look's text is 13 px instead of 12.
    let scale = if large { 13. / 12. } else { 1. } * zoom;
    let base_font = if large {
        theme::fs_13()
    } else {
        theme::fs_12()
    } * zoom;
    let widths_base = column_widths(&view.book);
    let col_w: Vec<f32> = (0..cols)
        .map(|c| {
            if sheet.column(c).hidden {
                0.
            } else {
                widths_base.get(c).copied().unwrap_or(60.) * scale
            }
        })
        .collect();
    let row_h: Vec<f32> = (0..rows)
        .map(|r| {
            let info = sheet.row(r);
            if info.hidden {
                0.
            } else {
                info.height.max(1.) * 4. / 3. * scale
            }
        })
        .collect();
    let vis_cols: Vec<usize> = (0..cols).filter(|&c| col_w[c] > 0.01).collect();
    let vis_rows: Vec<usize> = (0..rows).filter(|&r| row_h[r] > 0.01).collect();
    if vis_cols.is_empty() || vis_rows.is_empty() {
        return empty_note();
    }
    let mut col_x = vec![0.0_f32; cols + 1];
    for c in 0..cols {
        col_x[c + 1] = col_x[c] + col_w[c];
    }
    let mut row_y = vec![0.0_f32; rows + 1];
    for r in 0..rows {
        row_y[r + 1] = row_y[r] + row_h[r];
    }
    let total_w = col_x[cols];
    let total_h = row_y[rows];
    let header_h = row_cell_h() * zoom;
    let digits = rows.to_string().len();
    let num_w = px((8. * digits as f32 + 16.) * zoom);
    let offset = scroll.offset();
    let (off_x, off_y) = ((-offset.x).max(px(0.)), (-offset.y).max(px(0.)));
    let (off_x_f, off_y_f) = (off_x.as_f32(), off_y.as_f32());
    let viewport = scroll.bounds().size;
    let view_w = if viewport.width > px(0.) {
        viewport.width.as_f32()
    } else {
        0.
    };
    let view_h = if viewport.height > px(0.) {
        viewport.height.as_f32()
    } else {
        0.
    };
    let first_i = vis_rows.partition_point(|&r| row_y[r + 1] <= off_y_f);
    let last_i = if view_h > 0. {
        vis_rows.partition_point(|&r| row_y[r] < off_y_f + view_h)
    } else {
        (first_i + 40).min(vis_rows.len())
    }
    .max(first_i)
    .min(vis_rows.len());
    let hairline = |d: gpui::Div| d.border_color(sheet_grid_line());

    let letters = div()
        .absolute()
        .top_0()
        .left(-off_x)
        .h_full()
        .flex()
        .children(vis_cols.iter().map(|&c| {
            hairline(
                div()
                    .w(px(col_w[c]))
                    .h_full()
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .border_r_1(),
            )
            .child(column_name(u32::try_from(c).unwrap_or(0)))
        }));
    let header = hairline(
        div()
            .h(header_h)
            .flex_none()
            .flex()
            .bg(theme::wash())
            .border_b_1()
            .text_color(theme::text_subtle()),
    )
    .child(hairline(div().w(num_w).h_full().flex_none().border_r_1()))
    .child(
        div()
            .flex_1()
            .h_full()
            .relative()
            .overflow_hidden()
            .child(letters),
    );
    let first_top = vis_rows.get(first_i).map_or(total_h, |&r| row_y[r]);
    let numbers = div()
        .absolute()
        .left_0()
        .top(px(first_top - off_y_f))
        .w_full()
        .flex()
        .flex_col()
        .children(
            vis_rows[first_i.min(vis_rows.len())..last_i]
                .iter()
                .map(|&r| {
                    hairline(
                        div()
                            .h(px(row_h[r]))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_end()
                            .pr(theme::s_6())
                            .border_b_1(),
                    )
                    .child((r + 1).to_string())
                }),
        );
    let gutter = hairline(
        div()
            .w(num_w)
            .h_full()
            .flex_none()
            .relative()
            .overflow_hidden()
            .bg(theme::wash())
            .border_r_1()
            .text_color(theme::text_subtle()),
    )
    .child(numbers);

    let mut covered = vec![false; rows.saturating_mul(cols)];
    let mut merges: Vec<Merge> = Vec::new();
    for &m in &sheet.merges {
        let sr = m.row as usize;
        let sc = m.col as usize;
        if sr >= rows || sc >= cols {
            continue;
        }
        let er = sr.saturating_add(m.rows as usize).min(rows);
        let ec = sc.saturating_add(m.cols as usize).min(cols);
        if er <= sr || ec <= sc {
            continue;
        }
        for r in sr..er {
            for c in sc..ec {
                covered[r * cols + c] = true;
            }
        }
        merges.push(m);
    }
    let empty_cell = Cell::default();
    let mut children: Vec<AnyElement> = Vec::new();
    for &r in &vis_rows[first_i.min(vis_rows.len())..last_i] {
        let y = row_y[r];
        let h = row_h[r];
        for &c in &vis_cols {
            if covered[r * cols + c] {
                continue;
            }
            let cell = sheet
                .rows
                .get(r)
                .and_then(|row| row.get(c))
                .unwrap_or(&empty_cell);
            children.push(
                cell_div(cell, (col_x[c], y, col_w[c], h), base_font, scale).into_any_element(),
            );
        }
    }
    let (view_right, view_bottom) = (
        off_x_f + if view_w > 0. { view_w } else { 4000. },
        off_y_f + if view_h > 0. { view_h } else { 4000. },
    );
    for m in merges {
        let sr = m.row as usize;
        let sc = m.col as usize;
        let er = sr.saturating_add(m.rows as usize).min(rows);
        let ec = sc.saturating_add(m.cols as usize).min(cols);
        if sheet.row(sr).hidden || sheet.column(sc).hidden {
            continue;
        }
        let (x, y) = (col_x[sc], row_y[sr]);
        let (w, h) = (col_x[ec] - x, row_y[er] - y);
        if w <= 0.01
            || h <= 0.01
            || y + h <= off_y_f
            || y >= view_bottom
            || x + w <= off_x_f
            || x >= view_right
        {
            continue;
        }
        let cell = sheet
            .rows
            .get(sr)
            .and_then(|row| row.get(sc))
            .unwrap_or(&empty_cell);
        children.push(cell_div(cell, (x, y, w, h), base_font, scale).into_any_element());
    }
    for (ix, image) in sheet.images.iter().enumerate() {
        let Some((x, y, w, h)) = anchor_rect(&image.anchor, &col_x, &row_y, cols, rows, scale)
        else {
            continue;
        };
        let decoded = view.images.get(ix).and_then(|img| img.as_ref());
        let content: AnyElement = match decoded {
            Some(image) => img(Arc::clone(image))
                .size_full()
                .object_fit(ObjectFit::Fill)
                .into_any_element(),
            None => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .border_1()
                .border_color(theme::line_strong())
                .bg(theme::wash_strong())
                .text_size(theme::fs_11())
                .text_color(theme::text_subtle())
                .child(format!(
                    "{} · {}",
                    image.picture.format.label(),
                    t!("preview.office_image")
                ))
                .into_any_element(),
        };
        children.push(
            div()
                .absolute()
                .left(px(x))
                .top(px(y))
                .w(px(w))
                .h(px(h))
                .child(content)
                .into_any_element(),
        );
    }
    let cells = div()
        .absolute()
        .left_0()
        .top_0()
        .w(px(total_w))
        .h(px(total_h))
        .children(children);
    // Both axes scroll, so the plain wheel goes up and down and Shift+wheel (or a sideways swipe)
    // goes along the columns. The bars sit over the cells, not over the header or the note.
    let body = div()
        .flex_1()
        .min_w_0()
        .h_full()
        .relative()
        .child(
            div()
                .id("preview-sheet")
                .debug_selector(|| "preview-sheet".into())
                .size_full()
                .overflow_scroll()
                .track_scroll(scroll)
                .child(div().w(px(total_w)).h(px(total_h)).relative().child(cells)),
        )
        .when_some(bars, |d, (bar, hbar)| {
            d.child(crate::scrollbar::scrollbar(scroll.clone(), bar))
                .child(crate::scrollbar::hscrollbar(scroll.clone(), hbar))
        });
    let (rows_shown, cols_shown) = (
        arke_core::format::format_count(office::SHEET_ROWS as usize),
        arke_core::format::format_count(office::SHEET_COLS as usize),
    );
    let note = match (sheet.more_rows, sheet.more_cols) {
        (true, true) => Some(t!(
            "preview.sheet_partial",
            rows = rows_shown,
            cols = cols_shown
        )),
        (true, false) => Some(t!("preview.sheet_more_rows", rows = rows_shown)),
        (false, true) => Some(t!("preview.sheet_more_cols", cols = cols_shown)),
        (false, false) => sheet.truncated.then(|| t!("preview.office_truncated")),
    }
    .map(std::borrow::Cow::into_owned);
    hairline(
        div()
            .size_full()
            .flex()
            .flex_col()
            .rounded(theme::r_8())
            .border_1()
            .overflow_hidden()
            .ui_font()
            .text_size(base_font)
            .text_color(theme::text()),
    )
    .child(header)
    .child(div().flex_1().min_h_0().flex().child(gutter).child(body))
    .children(note.map(|note| {
        hairline(
            div()
                .h(row_cell_h())
                .flex_none()
                .flex()
                .items_center()
                .px(theme::s_8())
                .border_t_1()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(div().truncate().child(note)),
        )
    }))
    .into_any_element()
}

// ───────────────────────── Slides ─────────────────────────

/// The pane: the embedded thumbnail, or the first slide's text and pictures without one.
pub(super) fn slides_pane(view: &SlidesView) -> AnyElement {
    match &view.thumb {
        Some(image) => img(Arc::clone(image))
            .size_full()
            .aspect_ratio(PANE_IMAGE_RATIO)
            .object_fit(ObjectFit::Contain)
            .rounded(theme::r_8())
            .into_any_element(),
        None => slide_card(
            view.deck.slides.first(),
            view.images.first().map(Vec::as_slice),
            None,
            false,
            &gpui::ScrollHandle::new(),
        ),
    }
}

/// One slide as a card: the title, text lines as bullets, and any embedded pictures. `size` fixes
/// the card's size (Quick Look); without it the card fills its frame.
fn slide_card(
    slide: Option<&Slide>,
    images: Option<&[Option<Arc<RenderImage>>]>,
    size: Option<gpui::Size<Pixels>>,
    large: bool,
    scroll: &gpui::ScrollHandle,
) -> AnyElement {
    slide_card_at(slide, images, size, large, 1., scroll)
}

/// [`slide_card`] with its text scaled by `zoom` (Quick Look's Ctrl+wheel); the card keeps its
/// size and scrolls when the text no longer fits.
fn slide_card_at(
    slide: Option<&Slide>,
    images: Option<&[Option<Arc<RenderImage>>]>,
    size: Option<gpui::Size<Pixels>>,
    large: bool,
    zoom: f32,
    scroll: &gpui::ScrollHandle,
) -> AnyElement {
    let (title_size, line_size) = if large {
        (theme::fs_24() * zoom, theme::fs_15() * zoom)
    } else {
        (theme::fs_13(), theme::fs_11())
    };
    let indent = if large { theme::s_24() } else { theme::s_12() };
    let pad = if large { theme::s_32() } else { theme::s_12() };
    let max_w = match size {
        Some(size) => (size.width - pad * 2.).as_f32().max(80.),
        None => 480.,
    };
    let card = div()
        .id("slide-card")
        .flex_none()
        .flex()
        .flex_col()
        .gap(if large { theme::s_12() } else { theme::s_4() })
        .p(pad)
        .rounded(theme::r_8())
        .border_1()
        .border_color(theme::line())
        .bg(theme::card())
        .when(large, |d| d.shadow(theme::elev_float()))
        .overflow_y_scroll()
        .track_scroll(scroll)
        .ui_font()
        .text_color(theme::text());
    let card = match size {
        Some(size) => card.w(size.width).h(size.height),
        None => card.size_full(),
    };
    let Some(slide) =
        slide.filter(|s| !s.title.is_empty() || !s.lines.is_empty() || !s.images.is_empty())
    else {
        return card
            .items_center()
            .justify_center()
            .text_size(line_size)
            .text_color(theme::text_subtle())
            .child(t!("preview.slide_no_text").into_owned())
            .into_any_element();
    };
    let pictures = slide.images.iter().enumerate().map(|(ix, picture)| {
        match images.and_then(|all| all.get(ix)).and_then(Option::as_ref) {
            Some(image) => picture_view(Arc::clone(image), max_w),
            None => picture_placeholder(
                format!(
                    "{} · {}",
                    picture.format.label(),
                    t!("preview.office_image")
                ),
                line_size,
            ),
        }
    });
    card.when(!slide.title.is_empty(), |d| {
        d.child(
            div()
                .flex_none()
                .text_size(title_size)
                .font_weight(theme::FW_STRONG)
                .child(slide.title.clone()),
        )
    })
    .children(
        slide
            .lines
            .iter()
            .map(|(depth, text)| bullet(*depth, text, indent, line_size)),
    )
    .children(pictures)
    .into_any_element()
}

/// One of a slide's text lines, indented by its level.
fn bullet(depth: u8, text: &str, indent: Pixels, size: Pixels) -> gpui::Div {
    div()
        .flex()
        .flex_none()
        .gap(theme::s_8())
        .pl(indent * f32::from(depth))
        .text_size(size)
        .text_color(theme::text_muted())
        .child(
            div()
                .flex_none()
                .text_color(theme::text_subtle())
                .child("•"),
        )
        .child(div().flex_1().min_w_0().child(text.to_owned()))
}

/// The pane on a presentation with several slides: each slide under its number, the embedded
/// thumbnail as the first (it is a picture of it) and the others as text cards, `width` wide.
/// Text is all there is to show of the rest without a slide renderer.
pub(super) fn slides_list(
    view: &SlidesView,
    width: Pixels,
    scroll: &gpui::ScrollHandle,
) -> AnyElement {
    let slides = &view.deck.slides;
    let items = slides.iter().enumerate().map(|(ix, slide)| {
        let body = match &view.thumb {
            Some(image) if ix == 0 => {
                let size = image.size(0);
                let ratio = size.height.0 as f32 / size.width.0.max(1) as f32;
                div()
                    .w_full()
                    .h(width * ratio)
                    .rounded(theme::r_8())
                    .overflow_hidden()
                    .border_1()
                    .border_color(theme::line())
                    .child(img(Arc::clone(image)).size_full())
                    .into_any_element()
            }
            _ => slide_text(slide, view.images.get(ix).map(Vec::as_slice), width),
        };
        div()
            .flex()
            .flex_none()
            .flex_col()
            .gap(theme::s_4())
            .debug_selector(move || format!("pane-slide-{}", ix + 1))
            .child(
                div()
                    .text_size(theme::fs_11())
                    .text_color(theme::text_subtle())
                    .child(
                        t!(
                            "preview.slide_n",
                            n = arke_core::format::format_count(ix + 1)
                        )
                        .into_owned(),
                    ),
            )
            .child(body)
    });
    div()
        .id("pane-slides")
        .size_full()
        .flex()
        .flex_col()
        .gap(theme::s_12())
        .overflow_y_scroll()
        .track_scroll(scroll)
        .children(items)
        .when(view.deck.count > slides.len(), |d| {
            d.child(truncated_note())
        })
        .into_any_element()
}

/// A slide's text and pictures as a card in the pane's list, as tall as its content.
fn slide_text(
    slide: &Slide,
    images: Option<&[Option<Arc<RenderImage>>]>,
    width: Pixels,
) -> AnyElement {
    let max_w = (width - theme::s_24()).as_f32().max(80.);
    let card = div()
        .flex()
        .flex_none()
        .flex_col()
        .gap(theme::s_4())
        .p(theme::s_12())
        .rounded(theme::r_8())
        .border_1()
        .border_color(theme::line())
        .bg(theme::card())
        .ui_font()
        .text_color(theme::text());
    if slide.title.is_empty() && slide.lines.is_empty() && slide.images.is_empty() {
        return card
            .text_size(theme::fs_11())
            .text_color(theme::text_subtle())
            .child(t!("preview.slide_no_text").into_owned())
            .into_any_element();
    }
    let pictures = slide.images.iter().enumerate().map(|(ix, picture)| {
        match images.and_then(|all| all.get(ix)).and_then(Option::as_ref) {
            Some(image) => picture_view(Arc::clone(image), max_w),
            None => picture_placeholder(
                format!(
                    "{} · {}",
                    picture.format.label(),
                    t!("preview.office_image")
                ),
                theme::fs_11(),
            ),
        }
    });
    card.when(!slide.title.is_empty(), |d| {
        d.child(
            div()
                .text_size(theme::fs_13())
                .font_weight(theme::FW_STRONG)
                .child(slide.title.clone()),
        )
    })
    .children(
        slide
            .lines
            .iter()
            .map(|(depth, text)| bullet(*depth, text, theme::s_12(), theme::fs_11())),
    )
    .children(pictures)
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn columns_fit_their_widest_cell() {
        let cell = |text: &str| office::Cell {
            text: text.to_owned(),
            numeric: false,
            style: office::CellStyle::default(),
        };
        let book = Workbook {
            names: vec!["S".into()],
            index: 0,
            sheet: office::Sheet {
                rows: vec![
                    vec![cell("a"), cell(&"x".repeat(200)), cell("名前の長い列")],
                    vec![cell("")],
                ],
                ..office::Sheet::default()
            },
        };
        let widths = column_widths(&book);
        assert_eq!(widths.len(), 3);
        assert!((widths[0] - COL_MIN).abs() < f32::EPSILON);
        assert!((widths[1] - COL_MAX).abs() < f32::EPSILON);
        // Six wide characters measure like twelve narrow ones.
        assert!(widths[2] > text_width("abcdefghijkl"));
    }

    /// The dark sheet's reference colours: the paper `overlay`/`card` tone, the app's ink on it,
    /// and the light theme's ink for light fills.
    fn dark_ink(color: Option<u32>, fill: Option<u32>) -> gpui::Rgba {
        dark_sheet_ink(
            color,
            fill,
            rgb_color(0x222326),
            rgb_color(0xcdd0d5),
            rgb_color(0x1b1b1b),
        )
    }

    #[test]
    fn dark_sheet_ink_follows_the_cell_backdrop() {
        let paper = rgb_color(0x222326);
        let light_fill = rgb_color(0xD9D9D9);
        let dark_fill = rgb_color(0x1F4E79);
        // Unstyled cell on the sheet paper keeps the app's light ink.
        let plain = dark_ink(None, None);
        assert_eq!(plain, rgb_color(0xcdd0d5));
        assert!(contrast(plain, paper) >= READ_CONTRAST);
        // The screenshot's row 5: an authored light-grey fill with no font colour takes dark ink.
        let pale = dark_ink(None, Some(0xD9D9D9));
        assert_eq!(pale, rgb_color(0x1b1b1b));
        assert!(contrast(pale, light_fill) >= READ_CONTRAST);
        // A dark authored fill takes light ink; pale green with authored black stays black.
        let on_blue = dark_ink(None, Some(0x1F4E79));
        assert!(contrast(on_blue, dark_fill) >= READ_CONTRAST);
        assert!(luminance(on_blue) > luminance(dark_fill));
        assert_eq!(
            dark_ink(Some(0x000000), Some(0xD7E4BD)),
            rgb_color(0x000000)
        );
    }

    #[test]
    fn dark_sheet_ink_repairs_colours_that_lose_contrast() {
        let paper = rgb_color(0x222326);
        let pale = rgb_color(0xD9D9D9);
        // Authored black text on the dark sheet turns into the app's light ink.
        let black = dark_ink(Some(0x000000), None);
        assert_eq!(black, rgb_color(0xcdd0d5));
        // Authored white text on a light fill becomes dark.
        let white_on_pale = dark_ink(Some(0xFFFFFF), Some(0xD9D9D9));
        assert!(contrast(white_on_pale, pale) >= READ_CONTRAST);
        assert!(luminance(white_on_pale) < 0.2);
        // Vivid authored colours that already read are left alone.
        assert_eq!(dark_ink(Some(0xFF0000), None), rgb_color(0xFF0000));
        // The Excel hyperlink blue (~2.7:1 on the dark sheet) is lifted, keeping its blue hue.
        let link = dark_ink(Some(0x0563C1), None);
        assert!(contrast(link, paper) >= READ_CONTRAST);
        assert!(link.b > link.g && link.g > link.r);
        // Dim grey text that misses 3:1 takes the app's ink instead of staying muddy.
        let grey = dark_ink(Some(0x555555), None);
        assert_eq!(grey, rgb_color(0xcdd0d5));
    }

    #[test]
    fn dark_sheet_borders_stay_visible() {
        let paper = rgb_color(0x222326);
        // Excel's black borders show as neutral grey lines on the dark sheet.
        let lifted = dark_sheet_border(0x000000, paper);
        assert!(contrast(lifted, paper) >= KEEP_CONTRAST);
        assert!(is_neutral(lifted) && luminance(lifted) > 0.1 && luminance(lifted) < 0.9);
        // Black borders on a light fill and white borders on a dark fill are already readable.
        assert_eq!(
            dark_sheet_border(0x000000, rgb_color(0xD9D9D9)),
            rgb_color(0x000000)
        );
        assert_eq!(
            dark_sheet_border(0xFFFFFF, rgb_color(0x1F4E79)),
            rgb_color(0xFFFFFF)
        );
        // A dark tinted border is lifted with its hue kept.
        let navy = dark_sheet_border(0x1F4E79, paper);
        assert!(contrast(navy, paper) >= KEEP_CONTRAST);
        assert!(navy.b > navy.r);
    }
}
