//! Preview: the side preview pane and Quick Look on Space (like macOS).
//!
//! Both show the item under the cursor.
//! - Images: decoded in the background to 1600 px on the long side (own decoder, no third-party
//!   thumbnail handlers).
//! - Text and code: the first 64 KB with encoding detection (UTF-8, UTF-16, legacy system code
//!   pages like Big5); binary-looking files are skipped. Code gets line numbers and basic
//!   highlighting (`arke_core::highlight`). Scrolled past that, the rest of a local file is read
//!   as it comes into view, and only the lines on screen are laid out (`explorer_text.rs`).
//!   Markdown is parsed (`arke_core::markdown`) and laid out like GitHub.
//! - PDFs: rendered by Windows (`win_pdf.rs`), sized for the space in device pixels. The pane
//!   scrolls through every page (`explorer_pdf_pane.rs`), Quick Look turns them (Left/Right, Page
//!   Up/Down, Home/End) and, zoomed past fitting, scrolls and pans the page by drag. Recent Quick
//!   Look pages are cached per tab.
//! - SVG: rendered with GPUI's own SVG renderer (the same resvg that draws Arke's icons) to an
//!   image; no third-party handlers.
//! - CAD (`.dwg`/`.dxf`): the model space is parsed by `arke_core::cad` and drawn as a white
//!   sheet through the same SVG renderer, then shown like an image; zoomed past fitting, the
//!   part on screen is rendered again from the drawing at the zoom's own scale, so text and
//!   strokes stay crisp (`explorer_cad::render_window`).
//! - Plain `.gz` (one compressed file, not `.tar.gz`): the inner file's name and uncompressed size,
//!   and its text when it is small text. Only the header, the size field and the first 64 KB are
//!   read.
//! - Archives: list the contents without extracting (zip reads only the central directory, tar
//!   stops at a limit).
//! - Folders: list the contents (in column view the third column is the next level; clicking enters
//!   and selects).
//! - Office Open XML (`explorer_office.rs`): Word text with basic structure, Excel sheets as a grid
//!   (Quick Look switches sheets), PowerPoint's embedded thumbnail and every slide's text in the
//!   pane, slide text cards in Quick Look (page keys turn slides). Parsed by Arke itself; no
//!   Office or preview handlers.
//! - Anything else: large icon and details.
//!
//! Quick Look is a card over the dimmed window, sized from the window: a title bar (name, details,
//! Open, Open with, Close), the content on a stage (images and PDF pages edge to edge, text like an
//! editor), and a bottom bar with key hints and the item's position. The empty frame of those bars
//! is the window's caption: holding the pointer there moves the window.
//!
//! Reading and decoding run on background threads. Fast cursor movement is debounced and stale
//! results dropped.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use arke_core::archive::{ArchiveListing, archive_kind};
use arke_core::filetype::{FileKind, file_kind};
use arke_core::format::{format_size, type_label};
use arke_core::highlight::Token;
use arke_core::path::NameError;
use arke_core::text::{TextEncoding, decode_text};
use arke_core::{Entry, Fs};
use std::cell::Cell;
use std::rc::Rc;

use arke_core::exif::PhotoInfo;
use gpui::{
    AnyElement, Bounds, ClickEvent, Context, DispatchPhase, Entity, Focusable, HoverListenerMode,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels, Point,
    RenderImage, ScrollDelta, ScrollEvent, SharedString, Window, WindowControlArea, anchored,
    canvas, deferred, div, img, point, prelude::*, px, relative,
};
use rust_i18n::t;

use super::mail_view::{self, MailView};
use super::{AppEvent, Explorer, kind_icon, spawn_thread};
use office::{SlidesView, WorkbookView, load_office};

#[path = "explorer_cad.rs"]
mod cad;
#[path = "explorer_office.rs"]
pub(crate) mod office;
#[path = "explorer_pdf_pane.rs"]
mod pdf_pane;
#[path = "explorer_text.rs"]
pub(super) mod text;
pub(crate) use text::{TextHit, TextSel};

/// The find bar over a text preview: its box, the hits and the one it is on.
pub(crate) struct TextFind {
    pub(crate) input: gpui::Entity<TextInput>,
    pub(crate) query: String,
    pub(crate) hits: Vec<TextHit>,
    pub(crate) current: usize,
    /// The query id scan results must carry to be used.
    pub(crate) scan: u64,
    /// Stops the scan when the query changes or the bar closes.
    pub(crate) cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    _subscriptions: Vec<gpui::Subscription>,
}
use crate::a11y::A11yExt as _;
use crate::shell::{
    Shell, VideoCommand, VideoEvent, VideoMeta, VideoOpenOptions, VideoPlayerHandle, VideoTrackList,
};
use crate::splitter::{DragEnd, Splitter};
use crate::text_input::TextInput;
use crate::theme::{self, UiFont as _};
use crate::video_positions::RESUME_MIN_MS;
pub(crate) use pdf_pane::RenderedPage;
use text::{Reader, TextHead, TextSource};
pub(crate) use text::{TextDoc, TextUpdate};
#[cfg(test)]
pub(crate) use text::{take_built_rows_for_test, take_decor_for_test};

/// Delay after the cursor stops before reading, so holding an arrow key doesn't read every row. The
/// test clock doesn't advance on its own, so tests skip the delay.
#[cfg(not(test))]
const PREVIEW_DELAY: Duration = Duration::from_millis(80);
#[cfg(test)]
const PREVIEW_DELAY: Duration = Duration::ZERO;
/// Only draw the loading skeleton after this long; most items finish first, so it doesn't flicker.
const LOADING_GRACE: Duration = Duration::from_millis(250);
/// Skeleton pulse period
const SKELETON_PULSE: Duration = Duration::from_millis(1200);
/// Long side of image previews
const IMAGE_SIDE: u32 = 1600;
/// Bytes read for text previews (scrolled past, the rest of the file is read as needed)
const TEXT_HEAD: u64 = 64 * 1024;
/// Max lines in Markdown previews
const TEXT_LINES: usize = 400;
/// Max folder preview entries (beyond that only the total is shown)
const FOLDER_ITEMS: usize = 500;
/// Max archive preview entries
const ARCHIVE_ITEMS: usize = 300;

/// A video or playback position as `MM:SS`, or `H:MM:SS` from an hour on.
pub(crate) fn format_duration(ms: u64) -> String {
    let (h, m, s) = (ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60);
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

/// One text preview line: the text and its highlight ranges (byte offsets within the line).
pub(crate) struct CodeLine {
    pub(crate) text: SharedString,
    pub(crate) marks: Vec<(std::ops::Range<usize>, Token)>,
}

/// Split text into lines and distribute highlight ranges per line (multi-line comments and strings
/// are marked on each line).
fn split_lines(text: &str, marks: &[(std::ops::Range<usize>, Token)]) -> Vec<CodeLine> {
    lines_with_marks(text, line_spans(text), marks)
}

/// The lines of `text` at `spans` (byte ranges, in order), each with the parts of `marks` in it.
fn lines_with_marks(
    text: &str,
    spans: impl Iterator<Item = (usize, usize)>,
    marks: &[(std::ops::Range<usize>, Token)],
) -> Vec<CodeLine> {
    let mut lines = Vec::new();
    let mut next = 0;
    for (start, end) in spans {
        // Skip ranges that ended before this line.
        while marks.get(next).is_some_and(|(r, _)| r.end <= start) {
            next += 1;
        }
        let line_marks = marks[next..]
            .iter()
            .take_while(|(r, _)| r.start < end)
            .filter_map(|(r, token)| {
                let s = r.start.max(start) - start;
                let e = r.end.min(end) - start;
                (s < e).then_some((s..e, *token))
            })
            .collect();
        lines.push(CodeLine {
            text: SharedString::from(text[start..end].to_owned()),
            marks: line_marks,
        });
    }
    lines
}

/// The first [`TEXT_LINES`] lines of a Markdown file, joined with `\n` (the layout splits on that),
/// with every hard break ending a line as in [`line_spans`].
fn markdown_lines(text: &str) -> String {
    line_spans(text)
        .take(TEXT_LINES)
        .map(|(start, end)| &text[start..end])
        .collect::<Vec<_>>()
        .join("\n")
}

/// Byte ranges of the lines in `text`, without their breaks. Every hard break DirectWrite knows
/// ends a line, not just `\n`: CRLF, a lone `\r` (old Mac CSV exports), VT, FF, NEL and the Unicode
/// line and paragraph separators. Left inside a line, DirectWrite breaks it into more lines than
/// GPUI's layout reads, and the whole line draws empty.
fn line_spans(text: &str) -> impl Iterator<Item = (usize, usize)> + '_ {
    let mut start = Some(0);
    let mut chars = text.char_indices().peekable();
    std::iter::from_fn(move || {
        let from = start?;
        while let Some((ix, c)) = chars.next() {
            if matches!(
                c,
                '\n' | '\r' | '\u{b}' | '\u{c}' | '\u{85}' | '\u{2028}' | '\u{2029}'
            ) {
                if c == '\r' && chars.next_if(|&(_, n)| n == '\n').is_some() {
                    start = Some(ix + 2);
                } else {
                    start = Some(ix + c.len_utf8());
                }
                return Some((from, ix));
            }
        }
        start = None;
        Some((from, text.len()))
    })
}

pub(crate) enum PreviewBody {
    /// Loading, with the start time (nothing is drawn for the first moment)
    Loading(std::time::Instant),
    Image {
        image: Arc<RenderImage>,
        /// Displayed size: the file's size turned by `rotation`
        width: u32,
        height: u32,
        /// Capture info (photos only)
        info: Option<PhotoInfo>,
        /// Quarter turns clockwise applied to `image` in Quick Look, 0–3
        rotation: u8,
        /// The drawing this bitmap was rasterized from (CAD previews): Quick Look's deep zoom
        /// renders a sharp window of it over the bitmap instead of enlarging the bitmap.
        cad: Option<Arc<arke_core::cad::Drawing>>,
    },
    /// Text and code: lines with highlight ranges, read as they come into view
    Text {
        doc: Rc<TextDoc>,
        encoding: TextEncoding,
        /// Set for the text inside a `.gz` file (its details are listed with the file's)
        inner: Option<GzipInner>,
    },
    /// A `.gz` file whose content isn't small text: only what it holds is shown
    Gzip(GzipInner),
    /// A rendered PDF page
    Pdf(PdfView),
    /// Markdown: the parsed page, and the source it was parsed from, for editing
    Markdown {
        doc: Arc<arke_core::markdown::Doc>,
        text: Rc<TextDoc>,
    },
    /// Archive contents
    Archive(Arc<ArchiveListing>),
    /// Folder contents (folders first, natural name order) and total count
    Folder {
        entries: Arc<Vec<Entry>>,
        total: usize,
    },
    /// Word document text and decoded pictures
    Document(Arc<office::DocumentView>),
    /// Outlook message: subject, sender and recipients, body blocks, attachment list
    Mail(Arc<MailView>),
    /// Excel workbook: one sheet's grid and decoded pictures
    Workbook(WorkbookView),
    /// PowerPoint slides (and the embedded thumbnail for the pane)
    Slides(SlidesView),
    /// A video: Windows' frame of it, the player's frames, and what the player reported
    Video(VideoView),
    /// Nothing to preview (shows a large icon and details)
    Nothing,
    /// Cloud placeholder: content isn't local and reading would trigger a download, so it's skipped
    Cloud,
    /// An archive that can't be listed, with the localized reason (e.g. a RAR on a Windows without
    /// a RAR reader), so it doesn't look like an empty preview
    Unreadable(SharedString),
}

/// What a plain `.gz` file holds.
#[derive(Clone, Debug)]
pub(crate) struct GzipInner {
    /// The name stored in the header, else the file's own name without `.gz`
    pub(crate) name: String,
    /// Uncompressed size, when it can be told
    pub(crate) size: Option<u64>,
}

pub(crate) struct Preview {
    pub(crate) path: PathBuf,
    pub(crate) entry: Entry,
    pub(crate) body: PreviewBody,
}

/// Quick Look on a shelf item rather than the list's cursor: the tab keeps the folder it shows,
/// and ↑/↓ walk the shelf's previewable files (`paths`, in shelf order) from `ix`, which is the
/// item on screen.
pub(crate) struct ShelfLook {
    /// The shelf's previewable files, in the shelf's own order.
    pub(crate) paths: Vec<PathBuf>,
    /// Where in `paths` the item on screen is.
    pub(crate) ix: usize,
}

/// Content loaded in the background.
pub(crate) enum PreviewData {
    Image {
        image: Arc<RenderImage>,
        /// Original size (already rotated per EXIF orientation)
        width: u32,
        height: u32,
        /// Capture info (photos only)
        info: Option<PhotoInfo>,
        /// The drawing it was rasterized from (CAD previews), for sharp window renders when
        /// Quick Look zooms in.
        cad: Option<Arc<arke_core::cad::Drawing>>,
    },
    Text(TextHead),
    /// A PDF page rendered for `target`, turned by `rotate` quarter turns clockwise
    Pdf {
        page: u32,
        target: (u32, u32),
        rotate: u8,
        render: PdfPage,
    },
    Markdown {
        doc: arke_core::markdown::Doc,
        /// The source the page was parsed from: the head, kept so the file can be edited.
        head: TextHead,
    },
    Archive(ArchiveListing),
    /// A `.gz` file, with its content's text when that is small text
    Gzip {
        inner: GzipInner,
        text: Option<(Vec<CodeLine>, TextEncoding)>,
    },
    Folder {
        entries: Vec<Entry>,
        total: usize,
    },
    Document(office::DocumentView),
    Mail(MailView),
    Workbook(office::LoadedWorkbook),
    Slides {
        deck: arke_core::office::Presentation,
        thumb: Option<Arc<RenderImage>>,
        images: Vec<Vec<Option<Arc<RenderImage>>>>,
    },
    /// Windows' frame of a video, which the player's frames then replace.
    VideoPoster {
        poster: Option<Arc<RenderImage>>,
    },
    /// 插件 `render-preview` 的输出（后台线程映射为纯数据，`handle_preview` 落成 body）。
    Plugin(PluginPreviewData),
    Unreadable(String),
    Nothing,
}

/// 插件预览的中间数据。
pub(crate) enum PluginPreviewData {
    /// 文本 / 代码 / Markdown / 表格（Markdown 形式）预览。
    Text {
        text: String,
        /// `code` 输出的高亮语言。
        lang: Option<&'static arke_core::highlight::Lang>,
        /// 以 Markdown 渲染（`markdown` / `table` / `keyvalues`）。
        markdown: bool,
    },
    /// SVG / PNG 输出渲染成的位图。
    Image {
        image: Arc<RenderImage>,
        width: u32,
        height: u32,
    },
}

/// A rendered PDF page, ready to draw.
#[derive(Clone)]
pub(crate) struct PdfPage {
    pub(crate) image: Arc<RenderImage>,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) pages: u32,
    /// Characters and their unrotated page positions, when the page has a text layer.
    pub(crate) text: Option<Arc<crate::pdf_session::PageText>>,
    /// The document's page labels, shared by every cached page.
    pub(crate) labels: Arc<Vec<String>>,
    /// The document outline, shared by every cached page.
    pub(crate) outline: Arc<Vec<crate::pdfium::OutlineItem>>,
}

/// The PDF page on screen.
pub(crate) struct PdfView {
    pub(crate) page: u32,
    pub(crate) render: PdfPage,
    /// Box (device pixels) the page was rendered for
    target: (u32, u32),
    /// A page (and box) being rendered to replace this one, with the rotation asked for
    pending: Option<(u32, (u32, u32), u8)>,
    /// Quarter turns clockwise on top of each page's own `/Rotate`, 0–3
    pub(crate) rotate: u8,
    /// A sharper window of the page for Quick Look's deep zoom, over the whole-page image.
    crop: Option<PdfCrop>,
    /// The window render on its way, exactly as it was asked for.
    crop_pending: Option<CropRequest>,
    /// A window render the engine refused: not asked again while it is the same request.
    crop_denied: Option<CropRequest>,
    /// The pane's own pages, scrolled through
    pane: pdf_pane::PanePages,
    /// Characters selected in the page's text layer, as indices into `render.text.chars`.
    pub(crate) selection: Option<PdfTextSelection>,
    /// Find hits for the query in the find bar, drawn faintly; `selection` is the active hit.
    pub(crate) find_matches: Vec<PdfTextSelection>,
    /// The page's on-screen box, measured while it paints: pointer events arrive in window
    /// coordinates, and selection needs the page's origin and displayed size.
    bounds: Rc<std::cell::Cell<Bounds<Pixels>>>,
    /// The outline panel is open over the page (only when the document has bookmarks).
    outline_open: bool,
}

/// A sharp window of a zoomed PDF page: the page laid out in `box_`, and the part of it
/// (`window`, `[x, y, w, h]` device pixels) this image holds. Drawn over the whole-page image.
pub(crate) struct PdfCrop {
    pub(crate) page: u32,
    pub(crate) rotate: u8,
    /// The `Zoom.doc` step it was rendered for: another step has another scale.
    pub(crate) zoom: usize,
    pub(crate) box_: (u32, u32),
    pub(crate) window: [u32; 4],
    pub(crate) image: Arc<RenderImage>,
}

/// What a window render was asked for; a reply is taken only while it is still this one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CropRequest {
    pub(crate) page: u32,
    pub(crate) rotate: u8,
    pub(crate) zoom: usize,
    pub(crate) box_: (u32, u32),
    pub(crate) window: [u32; 4],
}

/// A window render on its way to the UI thread.
pub(crate) struct RenderedCrop {
    pub(crate) generation: u64,
    pub(crate) request: CropRequest,
    /// `None`: the engine refused or failed.
    pub(crate) image: Option<Arc<RenderImage>>,
}

/// A sharper window of a zoomed CAD drawing: the whole-drawing bitmap pixels it covers, rendered
/// at the zoom's own scale. Drawn over the whole-drawing bitmap.
pub(crate) struct CadCrop {
    pub(crate) request: CadCropRequest,
    pub(crate) image: Arc<RenderImage>,
}

/// What a CAD window render was asked for; a reply is taken only while it is still this one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CadCropRequest {
    /// The whole-drawing bitmap's size (device pixels), the frame `window` is in.
    pub(crate) base: (u32, u32),
    /// `[x, y, w, h]` in that bitmap.
    pub(crate) window: [u32; 4],
    /// The image zoom scale it was laid out for, as `f32` bits.
    pub(crate) zoom: u32,
}

/// A CAD window render on its way to the UI thread.
pub(crate) struct RenderedCadWindow {
    pub(crate) generation: u64,
    pub(crate) request: CadCropRequest,
    /// `None`: the renderer failed.
    pub(crate) image: Option<Arc<RenderImage>>,
}

/// The page's own box (pixels): the sheet it is drawn in at the current zoom, so a window
/// render laid out in it lands on the sheet exactly, one pixel per logical pixel.
fn pdf_page_box(render: (u32, u32), area: gpui::Size<Pixels>) -> (u32, u32) {
    let page = fit_rect(Bounds::new(Point::default(), area), render.0, render.1).size;
    (
        f32::from(page.width).round().max(1.) as u32,
        f32::from(page.height).round().max(1.) as u32,
    )
}

/// The window render box for `visible` (device pixels): the viewport plus
/// [`PDF_WINDOW_MARGIN`] each side, kept inside the page and the window caps.
fn pdf_crop_window(box_: (u32, u32), visible: [u32; 4]) -> Option<[u32; 4]> {
    let (bw, bh) = box_;
    let [vx, vy, vw, vh] = visible;
    if bw == 0 || bh == 0 || vw == 0 || vh == 0 || vx + vw > bw || vy + vh > bh {
        return None;
    }
    let grow = 1. + 2. * PDF_WINDOW_MARGIN;
    let max_w = bw.min(PDF_WINDOW_SIDE as u32);
    let max_h = bh.min(PDF_WINDOW_SIDE as u32);
    let w = ((vw as f32 * grow).round() as u32).min(max_w);
    let h = ((vh as f32 * grow).round() as u32).min(max_h);
    let x = vx.saturating_sub((w.saturating_sub(vw)) / 2).min(bw - w);
    let y = vy.saturating_sub((h.saturating_sub(vh)) / 2).min(bh - h);
    // Never past the pixel budget (a screen that alone exceeds it is cut to what is visible).
    let (w, h) = if (w as f32 * h as f32) <= PDF_WINDOW_PIXELS {
        (w, h)
    } else {
        let k = (PDF_WINDOW_PIXELS / (w as f32 * h as f32)).sqrt();
        (
            ((w as f32 * k).floor() as u32).max(vw.min(w)),
            ((h as f32 * k).floor() as u32).max(vh.min(h)),
        )
    };
    Some([x, y, w.min(bw - x), h.min(bh - y)])
}

/// Whether the window on hand still covers `visible`, with [`PDF_WINDOW_SLACK`] to spare on the
/// sides where the page leaves room for it (a window clamped to the page's edge has no margin
/// there).
fn pdf_crop_covers(crop: &PdfCrop, want: &CropRequest, visible: [u32; 4]) -> bool {
    if crop.page != want.page || crop.rotate != want.rotate || crop.zoom != want.zoom {
        return false;
    }
    if !close_enough(crop.box_, want.box_) {
        return false;
    }
    let [vx, vy, vw, vh] = visible;
    let [x, y, w, h] = crop.window;
    let (bw, bh) = crop.box_;
    let (vx1, vy1) = (vx.saturating_add(vw), vy.saturating_add(vh));
    if vx < x || vy < y || vx1 > x.saturating_add(w) || vy1 > y.saturating_add(h) {
        return false;
    }
    let ix = (vw as f32 * PDF_WINDOW_SLACK).round() as u32;
    let iy = (vh as f32 * PDF_WINDOW_SLACK).round() as u32;
    (x == 0 || x.saturating_add(ix) <= vx)
        && (y == 0 || y.saturating_add(iy) <= vy)
        && (x.saturating_add(w) >= bw || x.saturating_add(w.saturating_sub(ix)) >= vx1)
        && (y.saturating_add(h) >= bh || y.saturating_add(h.saturating_sub(iy)) >= vy1)
}

/// The window render box for the visible part of a drawing (`[left, top, right, bottom]` in
/// whole-drawing bitmap pixels): the viewport plus [`CAD_CROP_MARGIN`] each side, kept inside the
/// bitmap. The renderer caps the density to its pixel budget.
fn cad_crop_window((bw, bh): (u32, u32), visible: [f32; 4]) -> Option<[u32; 4]> {
    let [left, top, right, bottom] = visible;
    let (vw, vh) = (right - left, bottom - top);
    if bw == 0 || bh == 0 || !(vw > 0. && vh > 0.) {
        return None;
    }
    let grow = 1. + 2. * CAD_CROP_MARGIN;
    let w = (vw * grow).ceil().min(bw as f32).max(1.);
    let h = (vh * grow).ceil().min(bh as f32).max(1.);
    let x = (left - (w - vw) / 2.)
        .floor()
        .clamp(0., (bw as f32 - w).max(0.));
    let y = (top - (h - vh) / 2.)
        .floor()
        .clamp(0., (bh as f32 - h).max(0.));
    Some([x as u32, y as u32, w as u32, h as u32])
}

/// Whether a drawing window still covers what is visible, with [`CAD_CROP_SLACK`] to spare on
/// sides where the drawing leaves room (a window clamped to the bitmap's edge has no margin
/// there).
fn cad_crop_covers(window: [u32; 4], base: (u32, u32), visible: [f32; 4]) -> bool {
    let [left, top, right, bottom] = visible;
    let [x, y, w, h] = window;
    let (x1, y1) = (x as f32 + w as f32, y as f32 + h as f32);
    if left < x as f32 || top < y as f32 || right > x1 || bottom > y1 {
        return false;
    }
    let ix = (right - left) * CAD_CROP_SLACK;
    let iy = (bottom - top) * CAD_CROP_SLACK;
    (x == 0 || x as f32 + ix <= left)
        && (y == 0 || y as f32 + iy <= top)
        && (x + w >= base.0 || x1 - ix >= right)
        && (y + h >= base.1 || y1 - iy >= bottom)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PdfTextSelection {
    pub(crate) anchor: usize,
    pub(crate) focus: usize,
}

impl PdfTextSelection {
    pub(crate) fn range(self) -> (usize, usize) {
        (self.anchor.min(self.focus), self.anchor.max(self.focus) + 1)
    }
}

/// Quick Look's find bar for a PDF page: the query, its matches in the page's text layer, and
/// which one is selected.
pub(crate) struct PdfFind {
    pub(crate) input: gpui::Entity<crate::text_input::TextInput>,
    pub(crate) query: String,
    pub(crate) matches: Vec<PdfTextSelection>,
    pub(crate) current: usize,
    _subscriptions: Vec<gpui::Subscription>,
}

#[cfg(test)]
impl PdfView {
    /// The page being turned to while it renders, else the one on screen.
    pub(crate) fn turning_to(&self) -> u32 {
        self.pending.map_or(self.page, |(page, _, _)| page)
    }
}

/// Where Quick Look goes for a page key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PageTurn {
    Prev,
    Next,
    First,
    Last,
}

/// A video on the stage or in the pane: Windows' frame of it, the player's frames, and what the
/// player reported.
pub(crate) struct VideoView {
    /// Windows' frame of the file: the pane's picture, and the stage's until the first frame.
    pub(crate) poster: Option<Arc<RenderImage>>,
    /// The player's latest frame.
    pub(crate) live: Option<Arc<RenderImage>>,
    /// The frame `live` replaced, held for one more frame. The atlas keeps the picture being
    /// played until the frame that drew it is over, so a second picture is always in flight; the
    /// one let go first takes its GPU texture with it, and the driver would then create a
    /// texture and free another for every frame of a video.
    pub(crate) previous: Option<Arc<RenderImage>>,
    /// The file's own size and length, once the host reported them.
    pub(crate) meta: Option<VideoMeta>,
    pub(crate) state: VideoUiState,
    /// Where playback is, in milliseconds.
    pub(crate) position_ms: u64,
    /// The speed the player is running at, as it reported it: the controls and the speed menu show
    /// this, never the speed asked for.
    pub(crate) rate: f64,
    /// The audio and subtitle tracks the engine reports, with its own selections: the menu shows
    /// this, never what a click asked for.
    pub(crate) tracks: VideoTrackList,
    /// A subtitle the engine refused, said once over the picture; cleared by the next successful
    /// change or by playing on.
    pub(crate) track_error: Option<String>,
    /// Where this video opened from, when it resumed at a remembered spot: the pill over the
    /// picture says so until the user plays on or it times out.
    pub(crate) resumed_from: Option<u64>,
    /// When the wait for the first frame began (the placeholder stays blank for a moment).
    since: std::time::Instant,
}

impl VideoView {
    fn new(poster: Option<Arc<RenderImage>>, since: std::time::Instant) -> Self {
        Self {
            poster,
            live: None,
            previous: None,
            meta: None,
            state: VideoUiState::Starting,
            position_ms: 0,
            // What the player was asked to open at; its own report takes over from there.
            rate: crate::prefs::video_rate(),
            tracks: VideoTrackList::default(),
            track_error: None,
            resumed_from: None,
            since,
        }
    }

    /// The picture to draw: the player's frame, else Windows'.
    fn image(&self) -> Option<&Arc<RenderImage>> {
        self.live.as_ref().or(self.poster.as_ref())
    }

    /// Gives both pictures back to the GPU atlas.
    fn drop_images(self, cx: &mut gpui::App) {
        for image in [self.live, self.previous, self.poster]
            .into_iter()
            .flatten()
        {
            crate::media::drop_image_later(image, cx);
        }
    }
}

/// What the player is doing, as Quick Look's controls show it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum VideoUiState {
    /// The host is opening the file; nothing to show but the poster.
    Starting,
    Playing,
    Paused,
    /// Every frame is shown; Play starts again from the beginning.
    Ended,
    /// The format can't be played here: missing codec, damaged file, or the host timed out.
    Unsupported,
}

/// The video player Quick Look has running for the preview.
pub(crate) struct VideoSession {
    /// Names the player's events and `AppEvent::VideoStarted`; an older one is dropped.
    generation: u64,
    path: PathBuf,
    /// `None` while the host is still starting.
    player: Option<Box<dyn VideoPlayerHandle>>,
    /// The speed the file was opened at: a speed chosen while the host is still starting is sent
    /// when `Ready` comes, if it differs from this.
    rate: f64,
    /// The frame box the host was opened with. A stage that got much bigger (theater, fullscreen)
    /// is a new box, so the picture is decoded at the size it is shown at instead of being
    /// upscaled from a small preview.
    open_box: (u32, u32),
    /// Where to start when `Ready` comes, overriding the remembered spot: a re-open for a bigger
    /// stage must resume at the picture the user was watching.
    resume_ms: Option<u64>,
    subtitle_picker: Option<SubtitlePicker>,
    next_picker_request: u64,
    /// Playback was paused when the stage forced a re-open.
    paused: bool,
    /// The end already handled for this file: loop restarted it, or auto-next moved on (or found
    /// nothing to move to). Repeated `Ended` reports must not repeat that.
    ended_handled: bool,
    /// The audio track the user chose, by its engine description (ids are host-local).
    audio_pick: Option<String>,
    /// The subtitle the user chose: off, or a track by description.
    subtitle_pick: Option<SubtitlePick>,
    /// External subtitles the user loaded, re-attached after a re-open.
    attached_subtitles: Vec<PathBuf>,
    /// A chosen track name still to be resolved on the new host's snapshots.
    restore_audio: Option<String>,
    restore_subtitle: Option<String>,
    /// Takes the "resumed at …" pill away once it has been up long enough.
    resume_notice: Option<gpui::Task<()>>,
}

/// The subtitle choice to carry across a same-media re-open; ids never are.
#[derive(Clone, Debug, PartialEq, Eq)]
enum SubtitlePick {
    Off,
    Track(String),
}

/// What a same-media re-open must preserve beyond the position.
#[derive(Default)]
struct VideoCarry {
    paused: bool,
    audio: Option<String>,
    subtitle: Option<SubtitlePick>,
    attachments: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct SubtitlePicker {
    generation: u64,
    path: PathBuf,
    request: u64,
}

/// Whether Quick Look's video controls are on screen. They go over the picture, where subtitles
/// are, so they fade when the pointer has been away from the card a moment ([`CONTROLS_LINGER`])
/// and come back the moment it returns; a pause, a drag or a key keeps them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Shown {
    #[default]
    Visible,
    /// Fading out ([`crate::motion::FAST`]); still there, still clickable.
    Hiding,
    Hidden,
}

/// How Quick Look fills the window: the card with its margin ([`LookMode::Normal`]), the whole
/// window with the title bar kept ([`LookMode::Theater`]), or the screen, with the window itself
/// toggled fullscreen ([`LookMode::Fullscreen`]). A mode outlives the item it was entered on and
/// ends with Quick Look.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LookMode {
    #[default]
    Normal,
    Theater,
    /// `from_theater` says whether coming back lands on the theater card or the normal one.
    Fullscreen {
        from_theater: bool,
    },
}

impl LookMode {
    /// The card is the window (or the screen): no margin, no key hints, the title bar kept. A
    /// fullscreen video is the exception: its title bar floats over the picture with the controls.
    pub(crate) const fn immersive(self) -> bool {
        !matches!(self, Self::Normal)
    }
}

/// Quick Look's video controls: whether they're shown, and where they were dragged to.
#[derive(Default)]
pub(crate) struct ControlsState {
    pub(crate) shown: Shown,
    /// The pointer is over the card.
    hovered: bool,
    /// The pointer is over the video stage's picture (not the header, footer or bar).
    stage_hovered: bool,
    /// The pointer is over the floating bar (or the volume panel it holds).
    bar_hovered: bool,
    /// The video hid the mouse pointer after the pointer rested on the picture.
    cursor_hidden: bool,
    /// The countdown to hiding; replaced by every leave, key and slider release.
    hide_task: Option<gpui::Task<()>>,
    /// The fade out itself.
    fade_task: Option<gpui::Task<()>>,
    /// A drag of the bar in progress: where the pointer pressed, and the bar's top-left then.
    pub(crate) drag: Option<(Point<Pixels>, Point<Pixels>)>,
    /// Where the bar was dragged to, as a share of the room it has ([`controls_placement`]);
    /// `None`: bottom center, or whatever the settings have.
    pub(crate) dragged: Option<(f32, f32)>,
    /// Where the bar was last drawn, for the drag to start from.
    placed: Point<Pixels>,
    /// The speed menu, while it is open.
    pub(crate) menu: Option<RateMenu>,
    /// The volume panel above the speaker: open, or fading out.
    pub(crate) volume: VolumePanel,
    /// Wheel notches over the picture not yet a whole step (pixel wheels send fractions).
    stage_wheel: f32,
    /// The percentage the wheel put the volume at, while the pill over the picture shows it.
    volume_osd: Option<f32>,
    /// Takes that pill away after [`VOLUME_OSD`].
    volume_osd_task: Option<gpui::Task<()>>,
    #[cfg(test)]
    pub(crate) picker_completions: usize,
}

/// The volume panel above Quick Look's speaker icon: shown on a hover after a moment, kept by a
/// drag, gone a moment after the pointer leaves it. Only the panel's presence is state here: the
/// volume itself lives in `prefs`.
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent facts about the panel and the pointer"
)]
#[derive(Default)]
pub(crate) struct VolumePanel {
    /// The panel is drawn and lives.
    pub(crate) open: bool,
    /// The panel is fading out; drawn as a ghost ([`crate::motion::leave`]) but inert.
    pub(crate) closing: bool,
    /// The pointer is over the speaker.
    icon_hovered: bool,
    /// The pointer is over the panel.
    panel_hovered: bool,
    /// The delay before the panel opens; the pointer leaving cancels it.
    open_task: Option<gpui::Task<()>>,
    /// The delay before the panel closes; coming back over either part cancels it.
    close_task: Option<gpui::Task<()>>,
    /// The fade out itself.
    fade_task: Option<gpui::Task<()>>,
    /// Wheel notches not yet a whole step (pixel wheels send fractions).
    wheel: f32,
}

/// Quick Look's speed menu, opened by a right-click on the picture or by the speed chip. A menu
/// level in a window of its own, as the text boxes' edit menu is (`popup.rs`).
pub(crate) struct RateMenu {
    /// Where it opened (the window's own pixels); turned into screen pixels when it is placed.
    position: Point<Pixels>,
    popup: crate::popup::Single,
    focus: gpui::FocusHandle,
    owner: gpui::AnyWindowHandle,
    highlighted: Option<usize>,
    scroll: gpui::ScrollHandle,
}

/// Quick Look's picture menu, opened by a right-click on the picture: copy it to the clipboard.
/// A menu level in a window of its own, as the text boxes' edit menu is (`popup.rs`).
pub(crate) struct ImageCopyMenu {
    /// Where it opened (the window's own pixels); turned into screen pixels when it is placed.
    position: Point<Pixels>,
    popup: crate::popup::Single,
    focus: gpui::FocusHandle,
    owner: gpui::AnyWindowHandle,
}

#[derive(Clone, Copy)]
enum VideoMenuAction {
    /// The new state asked for; the check mark follows the session preference after the click.
    Loop(bool),
    AutoNext(bool),
    Rate(f64),
    Audio(i64),
    Subtitle(Option<i64>),
    LoadSubtitle,
}

struct VideoMenuRow {
    action: VideoMenuAction,
    label: SharedString,
    selector: String,
    checked: bool,
    /// Keys that run the same action, shown right-aligned in the row.
    hint: Option<&'static [&'static str]>,
}

/// A hairline between the video menu's sections.
fn menu_separator() -> AnyElement {
    div()
        .h(gpui::px(1.))
        .mx(theme::s_8())
        .my(theme::s_4())
        .bg(theme::line())
        .into_any_element()
}

/// A section title in the video menu ("Audio", "Subtitles"), with the keys that run its actions
/// right-aligned when it has any.
fn menu_heading(
    text: String,
    keys: &'static [&'static str],
    selector: Option<&'static str>,
) -> AnyElement {
    div()
        .px(theme::s_8() + theme::s_8())
        .pt(theme::s_4())
        .pb(theme::s_2())
        .flex()
        .items_center()
        .gap(theme::s_8())
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        .child(div().flex_1().min_w_0().truncate().child(text))
        .when(!keys.is_empty(), |d| {
            d.child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(theme::s_4())
                    .when_some(selector, |d, selector| {
                        d.debug_selector(move || selector.to_owned())
                    })
                    .children(keys.iter().copied().map(key_cap)),
            )
        })
        .into_any_element()
}

/// The static line under the speed presets: the frame-step keys, with no row to select.
fn video_frame_step_hint() -> AnyElement {
    div()
        .debug_selector(|| "ql-video-frame-step".into())
        .flex()
        .items_center()
        .gap(theme::s_8())
        .mx(theme::s_4())
        .px(theme::s_8())
        .pb(theme::s_6())
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .child(t!("preview.video_frame_step").into_owned()),
        )
        .child(key_cap("."))
        .child(key_cap(","))
        .into_any_element()
}

/// The speeds the menu offers.
const VIDEO_RATE_PRESETS: [f64; 8] = [0.25, 0.5, 0.75, 1.0, 1.25, 1.5, 1.75, 2.0];
/// The video menu's rows before the speed presets: loop and auto-next.
const VIDEO_MENU_TOGGLES: usize = 2;
/// Two speeds closer than this are the same one (the engine reports floats).
const RATE_EPS: f64 = 0.005;

/// A speed as a plain number: `0.5`, `1`, `1.25`. The menu's rows are found by it.
fn format_speed(rate: f64) -> String {
    let rate = (rate * 100.).round() / 100.;
    format!("{rate}")
}

/// A speed as the menu and the chip show it: `0.5×`, `1×`, `1.25×`. `×` (U+00D7) is a symbol, not
/// a CJK character, so it is written here as it is.
fn format_rate(rate: f64) -> String {
    format!("{}×", format_speed(rate))
}

/// How long the controls stay after the pointer leaves the card, a key or a slider release.
const CONTROLS_LINGER: Duration = Duration::from_millis(1500);
/// How long the floating controls stay while the pointer rests on the picture. The bar covers the
/// subtitles, so watching without moving the pointer must not keep it forever; movement resets it.
const CONTROLS_IDLE: Duration = Duration::from_millis(2500);
/// How long the pointer rests on the speaker before the volume panel opens.
const VOLUME_OPEN_DELAY: Duration = Duration::from_millis(120);
/// How long the pointer may be away from the speaker and the panel before it closes.
const VOLUME_CLOSE_DELAY: Duration = Duration::from_millis(250);
/// How long the percentage the wheel put the volume at stays over the picture.
const VOLUME_OSD: Duration = Duration::from_millis(1200);
/// How long the "resumed at …" pill stays over a video that did not start at 0:00.
const RESUME_PILL: Duration = Duration::from_millis(8000);
/// How long a click on the picture waits to see whether a second one makes it a double click
/// (the theater mode). A slow double click, past this, is compensated when it lands: the first
/// click's play or pause is taken back before the mode changes.
const PICTURE_CLICK_DELAY: Duration = Duration::from_millis(300);
/// The shortest time between the seeks a dragged seek bar sends. Every seek flushes the decoder,
/// so the picture follows the thumb in samples; the release sends the exact spot.
const SEEK_SAMPLE: Duration = Duration::from_millis(100);
/// How long a sampled seek may wait for its picture before the drag moves on without it: a
/// decoder that is slower than that must not stall the whole drag.
pub(super) const SEEK_SETTLE: Duration = Duration::from_millis(400);
/// How far from its target a picture may land and still count as the sampled seek's (engines seek
/// to a keyframe and decode forward, so it is close, rarely exact).
const SEEK_LANDED_MS: u64 = 1_200;
/// The shortest time between the seeks a held arrow key sends. A backward seek decodes from the
/// previous keyframe, so at the keyboard's repeat rate the engine would still be busy with one
/// target when the next arrived; one per this interval keeps a picture between commands.
const KEY_SEEK_INTERVAL: Duration = Duration::from_millis(150);
/// The newest coalesced arrow target is sent this long after the key stream stops, so the last
/// step is not lost.
const KEY_SEEK_TRAIL: Duration = Duration::from_millis(200);
/// How long the bar may hold the spot it asked for while the engine has not shown it yet. The
/// player's sampled position lags a seek in flight; past this, its reports win again.
pub(super) const SEEK_TARGET_HOLD: Duration = Duration::from_millis(2_000);
/// How long the window must hold its size before a grown stage re-opens the video. A resize drag
/// changes the viewport every frame; re-opening on each change would restart playback per pixel.
const VIDEO_RESIZE_SETTLE: Duration = Duration::from_millis(320);

/// The page a turn leads to, or `None` at the ends (and for single pages).
pub(crate) const fn turned(page: u32, pages: u32, turn: PageTurn) -> Option<u32> {
    let last = pages.saturating_sub(1);
    let next = match turn {
        PageTurn::Prev if page > 0 => page - 1,
        PageTurn::Next if page < last => page + 1,
        PageTurn::First => 0,
        PageTurn::Last => last,
        _ => return None,
    };
    if next == page { None } else { Some(next) }
}

/// Recently rendered PDF pages (keyed by file identity, page and box), least recently used first.
/// One cache for all tabs: kept per tab, 12 pages each, a few tabs on large pages could hold
/// hundreds of MB. A tab's handle onto it (the pages are only touched on the UI thread).
#[derive(Default)]
pub(crate) struct PdfCache;

thread_local! {
    static PDF_PAGES: std::cell::RefCell<std::collections::VecDeque<(PdfKey, PdfPage)>> =
        std::cell::RefCell::default();
}

/// Pages kept at most, in all tabs together.
const PDF_CACHE: usize = 24;
/// Bytes of pages kept at most (a full-screen page at 200 % is about 30 MB, most are far
/// smaller). The page just rendered stays even when it alone is bigger.
const PDF_CACHE_BYTES: usize = 96 << 20;

/// Bytes a page holds (BGRA).
const fn page_bytes(page: &PdfPage) -> usize {
    (page.width as usize) * (page.height as usize) * 4
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct PdfKey {
    path: PathBuf,
    modified: Option<std::time::SystemTime>,
    size: u64,
    page: u32,
    target: (u32, u32),
    /// Quarter turns clockwise; a page cached upright is not the same picture as one turned.
    rotate: u8,
}

impl PdfKey {
    fn new(path: &Path, entry: &Entry, page: u32, target: (u32, u32), rotate: u8) -> Self {
        Self {
            path: path.to_path_buf(),
            modified: entry.modified,
            size: entry.size,
            page,
            target,
            rotate,
        }
    }
}

impl PdfCache {
    /// A page rendered for this file and a box close to `key`'s (see [`close_enough`]).
    #[allow(
        clippy::unused_self,
        reason = "a tab's handle: the pages are shared by all tabs"
    )]
    fn get(&mut self, key: &PdfKey) -> Option<PdfPage> {
        PDF_PAGES.with_borrow_mut(|pages| {
            let ix = pages.iter().position(|(k, _)| {
                k.page == key.page
                    && k.size == key.size
                    && k.modified == key.modified
                    && k.path == key.path
                    && k.rotate == key.rotate
                    && close_enough(k.target, key.target)
            })?;
            let hit = pages.remove(ix)?;
            let page = hit.1.clone();
            pages.push_back(hit);
            Some(page)
        })
    }

    #[allow(
        clippy::unused_self,
        reason = "a tab's handle: the pages are shared by all tabs"
    )]
    fn put(&mut self, key: PdfKey, page: PdfPage) {
        PDF_PAGES.with_borrow_mut(|pages| {
            pages.retain(|(k, _)| *k != key);
            pages.push_back((key, page));
            let mut bytes: usize = pages.iter().map(|(_, p)| page_bytes(p)).sum();
            while pages.len() > 1 && (pages.len() > PDF_CACHE || bytes > PDF_CACHE_BYTES) {
                if let Some((_, old)) = pages.pop_front() {
                    bytes -= page_bytes(&old);
                }
            }
        });
    }
}

/// A rendered size close enough to the wanted one that rerendering wouldn't show.
fn close_enough(have: (u32, u32), want: (u32, u32)) -> bool {
    let near = |a: u32, b: u32| a.abs_diff(b) * 10 <= b.max(1);
    near(have.0, want.0) && near(have.1, want.1)
}

/// Render a PDF page on a background thread, turned `rotate` quarter turns clockwise.
fn load_pdf(
    shell: &dyn Shell,
    path: &Path,
    page: u32,
    target: (u32, u32),
    rotate: u8,
) -> PreviewData {
    match shell.render_pdf(path, page, target, rotate) {
        Ok(render) => {
            let (width, height, pages) = (render.image.width, render.image.height, render.pages);
            let text = render.text.map(Arc::new);
            let labels = Arc::new(render.labels);
            let outline = Arc::new(render.outline);
            crate::media::to_render_image(render.image).map_or_else(
                || PreviewData::Unreadable(t!("preview.pdf_unreadable").into_owned()),
                |image| PreviewData::Pdf {
                    page,
                    target,
                    rotate,
                    render: PdfPage {
                        image,
                        width,
                        height,
                        pages,
                        text,
                        labels,
                        outline,
                    },
                },
            )
        }
        Err(e) => {
            log::info!("pdf preview of {} failed: {e}", path.display());
            PreviewData::Unreadable(t!("preview.pdf_unreadable").into_owned())
        }
    }
}

/// Markdown by extension.
fn is_markdown(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("md") || e.eq_ignore_ascii_case("markdown"))
}

/// List a folder: folders first, natural name order, at most [`FOLDER_ITEMS`] entries.
fn load_folder(
    fs: &dyn Fs,
    path: &Path,
    show_hidden: bool,
    sort: arke_core::SortSpec,
) -> PreviewData {
    let Ok(iter) = fs.read_dir(path) else {
        return PreviewData::Nothing;
    };
    let mut entries: Vec<Entry> = iter
        .filter_map(Result::ok)
        .filter(|e| show_hidden || !e.is_hidden())
        .collect();
    sort.sort(&mut entries);
    let total = entries.len();
    entries.truncate(FOLDER_ITEMS);
    PreviewData::Folder { entries, total }
}

/// An archive listing, or why it can't be read (shown instead of a blank preview).
fn archive_preview(
    listing: Result<ArchiveListing, arke_core::archive::ArchiveError>,
) -> PreviewData {
    match listing {
        Ok(listing) => PreviewData::Archive(listing.into_tree_order()),
        Err(e) => PreviewData::Unreadable(e.to_string()),
    }
}

/// Largest SVG source rendered. Real drawings are far smaller; this keeps a huge or hostile file
/// from taking long to parse.
const SVG_MAX_SOURCE: u64 = 8 * 1024 * 1024;
/// Width the first, small render of an SVG is made at to learn its proportions.
const SVG_PROBE_SIDE: u32 = 512;

/// Most markup tags a previewed SVG may have. Drawings with more take seconds to render and
/// nothing in a preview is worth that.
const SVG_MAX_TAGS: usize = 150_000;

/// Whether an SVG is fine to hand to the renderer: not absurdly complex, and with no `<image>` or
/// `<feImage>` pointing anywhere but inside the file (`data:` or `#id`). The renderer would read
/// any other `href` as a local file path, so a downloaded SVG could show another file's picture.
fn svg_is_self_contained(bytes: &[u8]) -> bool {
    let mut tags = 0;
    let mut at = 0;
    while let Some(found) = bytes[at..].iter().position(|&b| b == b'<') {
        at += found + 1;
        tags += 1;
        if tags > SVG_MAX_TAGS {
            return false;
        }
        // The tag's name after any namespace prefix (`<svg:image`).
        let name_len = bytes[at..]
            .iter()
            .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b':'))
            .count();
        let name = &bytes[at..at + name_len];
        let local = name
            .iter()
            .rposition(|&b| b == b':')
            .map_or(name, |colon| &name[colon + 1..]);
        if !(local == b"image" || local == b"feImage") {
            continue;
        }
        let rest = &bytes[at..];
        // The tag's attributes, up to the `>` outside quotes.
        let mut quote = None;
        let end = rest
            .iter()
            .position(|&b| match (quote, b) {
                (None, b'"' | b'\'') => {
                    quote = Some(b);
                    false
                }
                (Some(q), _) if q == b => {
                    quote = None;
                    false
                }
                (None, b'>') => true,
                _ => false,
            })
            .unwrap_or(rest.len());
        let tag = &rest[..end];
        let mut from = 0;
        while let Some(h) = find(&tag[from..], b"href") {
            let value = tag[from + h + 4..]
                .iter()
                .skip_while(|b| b.is_ascii_whitespace())
                .skip(1) // `=`
                .skip_while(|b| b.is_ascii_whitespace())
                .skip(1) // the opening quote
                .copied()
                .take(5)
                .collect::<Vec<u8>>();
            if !(value.starts_with(b"#") || value.eq_ignore_ascii_case(b"data:")) {
                return false;
            }
            from += h + 4;
        }
    }
    true
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack.windows(needle.len()).position(|w| w == needle)
}

/// An SVG rendered to `IMAGE_SIDE` on its long side by GPUI's renderer (resvg). It is parsed once
/// and rendered twice: a small render shows whether it is portrait or landscape, since the
/// renderer fits a width. Fonts come from the system; the file is never run or fetched from.
fn load_svg(fs: &dyn Fs, renderer: &gpui::SvgRenderer, path: &Path, size: u64) -> PreviewData {
    use gpui::{DevicePixels, SvgSize};
    if size == 0 || size > SVG_MAX_SOURCE {
        return PreviewData::Nothing;
    }
    let device = |v: u32| DevicePixels(i32::try_from(v).unwrap_or(i32::MAX));
    let Ok(bytes) = fs.read(path, SVG_MAX_SOURCE) else {
        return PreviewData::Nothing;
    };
    if !svg_is_self_contained(&bytes) {
        return PreviewData::Nothing;
    }
    let Ok(parsed) = renderer.parse_svg(&bytes) else {
        return PreviewData::Nothing;
    };
    let Ok(probe) = renderer.render_parsed(
        &parsed,
        SvgSize::Size(gpui::size(device(SVG_PROBE_SIDE), device(SVG_PROBE_SIDE))),
    ) else {
        return PreviewData::Nothing;
    };
    let probe_size = probe.size(0);
    // Width over height of the picture; at least 1 pixel each way.
    let aspect = u32::try_from(probe_size.width.0).unwrap_or(1).max(1) as f32
        / u32::try_from(probe_size.height.0).unwrap_or(1).max(1) as f32;
    let picture = if aspect >= 1. {
        // Landscape or square: the width is the long side, and the height follows.
        renderer.render_parsed(
            &parsed,
            SvgSize::Size(gpui::size(device(IMAGE_SIDE), device(IMAGE_SIDE))),
        )
    } else {
        let width = (IMAGE_SIDE as f32 * aspect).round().max(1.) as u32;
        renderer.render_parsed(
            &parsed,
            SvgSize::ExactSize(gpui::size(device(width), device(IMAGE_SIDE))),
        )
    };
    let Ok(image) = picture else {
        return PreviewData::Nothing;
    };
    let rendered_size = image.size(0);
    PreviewData::Image {
        width: u32::try_from(rendered_size.width.0).unwrap_or(1),
        height: u32::try_from(rendered_size.height.0).unwrap_or(1),
        image,
        info: None,
        cad: None,
    }
}

/// 插件预览的单次调用时限。
const PLUGIN_PREVIEW_TIMEOUT: Duration = Duration::from_secs(2);

/// 构造 WIT `file-ref`（预览用；元数据读失败时以 0 填补）。
fn plugin_file_ref(path: &Path) -> arke_plugins::FileRef {
    let meta = std::fs::metadata(path).ok();
    arke_plugins::FileRef {
        path: path.to_string_lossy().into_owned(),
        name: path
            .file_name()
            .map_or_default(|n| n.to_string_lossy().into_owned()),
        size: meta.as_ref().map_or(0, std::fs::Metadata::len),
        mtime: meta
            .as_ref()
            .and_then(|m| m.modified().ok())
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs()),
        is_dir: meta.as_ref().is_some_and(std::fs::Metadata::is_dir),
    }
}

/// 调插件 `render-preview` 并映射成预览数据；任何失败（缺失导出 / 超时 / 报错 /
/// 不支持的输出）都回退为 `PreviewData::Nothing`（宿主继续走默认预览）。
fn run_plugin_preview(
    plugin_id: &str,
    plugin: &arke_plugins::LoadedPlugin,
    cap: &arke_plugins::ScopedCap,
    path: &Path,
    svg: &gpui::SvgRenderer,
    cancel: &Arc<std::sync::atomic::AtomicBool>,
) -> PreviewData {
    let file = plugin_file_ref(path);
    let render = match plugin.render_preview(
        &file,
        640,
        480,
        cap,
        PLUGIN_PREVIEW_TIMEOUT,
        Some(cancel),
    ) {
        Ok(render) => render,
        Err(err) => {
            log::debug!(
                "plugin {plugin_id} preview for {}: {err}",
                path.display()
            );
            return PreviewData::Nothing;
        }
    };
    match render.kind.as_str() {
        "text" | "code" | "markdown" | "table" | "keyvalues" => {
            let text = render.text.unwrap_or_default();
            let markdown = matches!(render.kind.as_str(), "markdown" | "table" | "keyvalues");
            let lang = if render.kind == "code" {
                path.extension()
                    .and_then(|e| e.to_str())
                    .and_then(arke_core::highlight::lang_for)
            } else {
                None
            };
            PreviewData::Plugin(PluginPreviewData::Text {
                text,
                lang,
                markdown,
            })
        }
        "svg" => render.svg.as_deref().map_or(PreviewData::Nothing, |source| {
            render_svg_source(source, svg).map_or(PreviewData::Nothing, |(image, width, height)| {
                PreviewData::Plugin(PluginPreviewData::Image {
                    image,
                    width,
                    height,
                })
            })
        }),
        "png" => render.png.as_deref().map_or(PreviewData::Nothing, |bytes| {
            png_to_render_image(bytes).map_or(PreviewData::Nothing, |(image, width, height)| {
                PreviewData::Plugin(PluginPreviewData::Image {
                    image,
                    width,
                    height,
                })
            })
        }),
        _ => PreviewData::Nothing,
    }
}

/// 把插件给出的 SVG 文本渲染成位图（与 `load_svg` 同一条安全 `resvg` 管线）。
fn render_svg_source(source: &str, renderer: &gpui::SvgRenderer) -> Option<(Arc<RenderImage>, u32, u32)> {
    use gpui::{DevicePixels, SvgSize};
    let bytes = source.as_bytes();
    if bytes.is_empty() || bytes.len() as u64 > SVG_MAX_SOURCE || !svg_is_self_contained(bytes) {
        return None;
    }
    let device = |v: u32| DevicePixels(i32::try_from(v).unwrap_or(i32::MAX));
    let parsed = renderer.parse_svg(bytes).ok()?;
    let probe = renderer
        .render_parsed(
            &parsed,
            SvgSize::Size(gpui::size(device(SVG_PROBE_SIDE), device(SVG_PROBE_SIDE))),
        )
        .ok()?;
    let probe_size = probe.size(0);
    let aspect = u32::try_from(probe_size.width.0).unwrap_or(1).max(1) as f32
        / u32::try_from(probe_size.height.0).unwrap_or(1).max(1) as f32;
    let picture = if aspect >= 1. {
        renderer.render_parsed(
            &parsed,
            SvgSize::Size(gpui::size(device(IMAGE_SIDE), device(IMAGE_SIDE))),
        )
    } else {
        let width = (IMAGE_SIDE as f32 * aspect).round().max(1.) as u32;
        renderer.render_parsed(
            &parsed,
            SvgSize::ExactSize(gpui::size(device(width), device(IMAGE_SIDE))),
        )
    };
    let image = picture.ok()?;
    let final_size = image.size(0);
    Some((
        image,
        u32::try_from(final_size.width.0).unwrap_or(1),
        u32::try_from(final_size.height.0).unwrap_or(1),
    ))
}

/// 把插件给出的 PNG 字节解码成 `RenderImage`（BGRA 顺序，与图片预览一致）。
fn png_to_render_image(bytes: &[u8]) -> Option<(Arc<RenderImage>, u32, u32)> {
    let decoded = image::load_from_memory(bytes).ok()?.to_rgba8();
    let (width, height) = decoded.dimensions();
    let mut bgra = decoded.into_raw();
    for pixel in bgra.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let buffer = image::RgbaImage::from_raw(width, height, bgra)?;
    let image = Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]));
    Some((image, width, height))
}

/// A plain `.gz`: the inner name and size, and the content when it is small text. Reads the
/// header, the last four bytes and at most `TEXT_HEAD` of content, however large the file is.
/// Not on a server (opening would fetch the whole file).
fn load_gzip(fs: &dyn Fs, shell: &dyn Shell, path: &Path, entry: &Entry) -> PreviewData {
    if arke_core::remote::is_remote(path) {
        return PreviewData::Nothing;
    }
    let Ok(reader) = fs.open(path) else {
        return PreviewData::Nothing;
    };
    let Ok(info) = arke_core::gzip::inspect(reader, TEXT_HEAD) else {
        return PreviewData::Nothing;
    };
    // `gzip` run on a pipe stores no name: the file's own name without `.gz` is the best guess.
    // A file named just `.gz` has nothing left after the cut: its own name then.
    let name = info.name.unwrap_or_else(|| {
        let stem = entry
            .name
            .get(..entry.name.len().saturating_sub(".gz".len()))
            .unwrap_or_default();
        let name = if stem.is_empty() { &entry.name } else { stem };
        name.to_owned()
    });
    let decode = |bytes: &[u8]| shell.decode_ansi(bytes);
    let text = if info.head.is_empty() {
        None
    } else {
        decode_text(&info.head, &decode).map(|(text, encoding)| {
            let marks = Path::new(&name)
                .extension()
                .and_then(|e| e.to_str())
                .and_then(arke_core::highlight::lang_for)
                .map_or_default(|lang| arke_core::highlight::highlight(&text, lang));
            (split_lines(&text, &marks), encoding)
        })
    };
    PreviewData::Gzip {
        inner: GzipInner {
            name,
            size: info.size,
        },
        text,
    }
}

/// The line the pane and Quick Look show for a `.gz` whose content isn't text.
fn gzip_summary(inner: &GzipInner) -> String {
    match inner.size {
        Some(size) => format!("{} ({})", inner.name, format_size(size)),
        None => inner.name.clone(),
    }
}

/// A Markdown file's page: images show their description, or a localized placeholder (#547).
fn markdown_doc(text: &str) -> arke_core::markdown::Doc {
    let placeholder = t!("preview.md_image");
    arke_core::markdown::parse_with(&markdown_lines(text), &placeholder)
}

/// Read and decode on a background thread.
#[allow(
    clippy::too_many_arguments,
    reason = "one parameter per value the background read was started with"
)]
fn load(
    fs: &dyn Fs,
    shell: &dyn Shell,
    path: &Path,
    entry: &Entry,
    custom_text: &str,
    show_hidden: bool,
    sort: arke_core::SortSpec,
    pdf_target: (u32, u32),
    svg: &gpui::SvgRenderer,
) -> PreviewData {
    let kind = file_kind(entry);
    let size = entry.size;
    if entry.is_dir_like() {
        return load_folder(fs, path, show_hidden, sort);
    }
    // A user-listed extension wins over every built-in kind below, so a custom suffix can turn
    // an image, an archive or Markdown into plain text (and unknown files into something shown).
    if !custom_text.trim().is_empty()
        && arke_core::filetype::parse_extension_list(custom_text)
            .into_iter()
            .any(|extension| extension == entry.extension())
    {
        return load_text(fs, shell, path, false);
    }
    if entry.extension() == "msg" {
        return mail_view::load_mail(fs, shell, path, entry);
    }
    if let Some(office) = arke_core::office::office_kind(&entry.name) {
        return load_office(fs, path, size, office, 0);
    }
    if let Some(archive) = archive_kind(&entry.name) {
        let decode = |bytes: &[u8]| shell.decode_ansi(bytes);
        if archive.needs_path() && arke_core::remote::is_remote(path) {
            // libarchive opens the file itself, so it can't read from a server.
            return PreviewData::Nothing;
        }
        if archive.needs_path() {
            // RAR and compressed tars are read by Windows' libarchive, which opens the file (and
            // any further volumes) itself rather than through `Fs`.
            return archive_preview(arke_core::archive::list_path(
                archive,
                path,
                ARCHIVE_ITEMS,
                &decode,
            ));
        }
        let Ok(reader) = fs.open(path) else {
            return PreviewData::Nothing;
        };
        return archive_preview(arke_core::archive::list(
            archive,
            reader,
            ARCHIVE_ITEMS,
            &decode,
        ));
    }
    // A plain gzip file: `.tar.gz` was listed above as an archive.
    if entry.extension() == "gz" {
        return load_gzip(fs, shell, path, entry);
    }
    match kind {
        FileKind::Image if entry.extension() == "svg" => load_svg(fs, svg, path, size),
        FileKind::Image if size <= arke_core::filetype::MAX_THUMBNAIL_SOURCE => {
            let Ok(bytes) = fs.read(path, arke_core::filetype::MAX_THUMBNAIL_SOURCE) else {
                return PreviewData::Nothing;
            };
            match arke_core::thumbs::decode_photo(&bytes, IMAGE_SIDE) {
                Ok(photo) => crate::media::to_render_image(photo.image).map_or(
                    PreviewData::Nothing,
                    |image| PreviewData::Image {
                        image,
                        width: photo.width,
                        height: photo.height,
                        info: photo.info,
                        cad: None,
                    },
                ),
                Err(_) => PreviewData::Nothing,
            }
        }
        FileKind::Pdf => load_pdf(shell, path, 0, pdf_target, 0),
        FileKind::Cad => cad::load_cad(fs, svg, path, entry.extension(), size),
        // A frame, as in the icons view (made by Windows in the thumbnail host). The frame's size
        // is not the video's, so no dimensions are shown for it. The player itself is started
        // only for Quick Look (`sync_video_session`).
        FileKind::Video if arke_core::filetype::can_video_thumbnail(entry) => {
            // A server's video would have to come down whole first.
            if arke_core::remote::is_remote(path) {
                return PreviewData::Nothing;
            }
            let poster = shell
                .video_thumbnail(path, IMAGE_SIDE)
                .ok()
                .flatten()
                .and_then(crate::media::to_render_image);
            PreviewData::VideoPoster { poster }
        }
        FileKind::Text | FileKind::Code => load_text(fs, shell, path, true),
        _ => PreviewData::Nothing,
    }
}

/// Read a file as text for the preview. `rich` is the built-in behavior of the text kinds:
/// Markdown pages and syntax highlighting by extension. An extension the user listed as text
/// loads as plain text instead (no Markdown, no highlighting).
fn load_text(fs: &dyn Fs, shell: &dyn Shell, path: &Path, rich: bool) -> PreviewData {
    let Ok(bytes) = fs.read_head(path, TEXT_HEAD) else {
        return PreviewData::Nothing;
    };
    // Detect the encoding (legacy code pages like Big5 go to the system decoder); skip
    // binary-looking files.
    let decode = |bytes: &[u8]| shell.decode_ansi(bytes);
    let Some((text, encoding)) = decode_text(&bytes, &decode) else {
        return PreviewData::Nothing;
    };
    // Markdown is rendered, and the same head backs its source editor: no highlighting there.
    let page = rich && is_markdown(path);
    let lang = if rich && !page {
        path.extension()
            .and_then(|e| e.to_str())
            .and_then(arke_core::highlight::lang_for)
    } else {
        None
    };
    let marks = lang.map_or_default(|lang| arke_core::highlight::highlight(&text, lang));
    // A local file may go on past its head: the rest is read as it is scrolled to. A
    // file on a server or a network share is read only this far, as before: indexing
    // would read all of it over the network.
    let more = bytes.len() as u64 >= TEXT_HEAD
        && !arke_core::remote::is_remote(path)
        && !arke_core::fs::is_network_path(path);
    let head = TextHead {
        lines: split_lines(&text, &marks),
        head_len: bytes.len() as u64,
        encoding,
        source: more.then(|| TextSource {
            path: path.to_path_buf(),
            first: arke_core::text::bom_len(&bytes) as u64,
            encoding,
            lang,
        }),
        bom: arke_core::text::bom_len(&bytes) > 0,
        eol: text::eol_of(&text),
    };
    if page {
        return PreviewData::Markdown {
            doc: markdown_doc(&text),
            head,
        };
    }
    PreviewData::Text(head)
}

/// How an item's list entry differs from the one a preview was made from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Saved {
    Same,
    /// Only the details (attributes) differ
    Details,
    /// Size, last write or kind differ: the file was written or replaced
    Content,
}

/// Compares what an editor's save changes: size and last write time (a replaced file has its own
/// times too, whatever way it got its name), then the other details.
pub(crate) fn saved_since(shown: &Entry, now: &Entry) -> Saved {
    if shown.size != now.size || shown.modified != now.modified || shown.kind != now.kind {
        Saved::Content
    } else if shown.attributes != now.attributes {
        Saved::Details
    } else {
        Saved::Same
    }
}

impl Explorer {
    /// The item to preview: the cursor item when it's selected, otherwise the only selected item.
    /// With nothing selected (Esc, a click on empty space, back from another folder) there's
    /// nothing to preview, even though the keyboard cursor still rests on an item; showing it
    /// would contradict the status line. Quick Look follows the cursor regardless, since Space on
    /// the cursor item asks for it explicitly.
    fn preview_target(&self) -> Option<(PathBuf, Entry)> {
        self.item_target(self.quick_look)
    }

    /// [`preview_target`](Self::preview_target); `follow_cursor` takes the cursor item even when
    /// it isn't selected (Quick Look).
    fn item_target(&self, follow_cursor: bool) -> Option<(PathBuf, Entry)> {
        if self.search_mode {
            // The hit under the cursor, while it is selected (or asked for).
            let ix = self.current_cursor()?;
            let hit = self.search_hit(Some(ix))?;
            if !follow_cursor && !self.hit_selected(ix, &hit) {
                return None;
            }
            let root = &self.search_results.as_ref()?.root;
            return Some((root.join(&*hit.rel), hit.entry.clone()));
        }
        let model = self.model.as_ref()?;
        let view = self.view()?;
        let at_cursor = self.current_cursor().and_then(|ix| view.get(ix));
        let entry = match at_cursor {
            Some(entry) if follow_cursor || self.selection.contains(&entry.name) => entry,
            _ if follow_cursor || self.selection.len() != 1 => return None,
            _ => {
                let name = self.selection.names().next()?;
                view.iter().find(|e| e.name == *name)?
            }
        };
        Some((model.path.join(&*entry.name), entry.clone()))
    }

    /// Called on every render: when the preview is open and the cursor moved to another item,
    /// schedule a read.
    pub(super) fn sync_preview(&mut self, cx: &mut Context<Self>) {
        if !(self.quick_look || self.preview_shown() || self.hosts_shared_preview()) {
            return;
        }
        // Quick Look on a shelf item: the card follows the shelf (↑/↓, `look_shelf_step`), not the
        // list's cursor, and the folder shown stays as it is.
        if self.look_shelf.is_some() {
            return;
        }
        // A rename from Quick Look's title: once the new name is listed, the cursor goes back to
        // it so the card follows; until then the item is between listings. A user who moved
        // elsewhere in the meantime keeps their place.
        if let Some(pending) = self.look_rename_pending.clone() {
            let still_selected = self
                .selection
                .names()
                .next()
                .is_some_and(|name| *name == pending);
            if still_selected
                && let Some(ix) = self
                    .view()
                    .and_then(|v| v.iter().position(|e| e.name == pending))
            {
                self.cursor = Some(ix);
                self.look_rename_pending = None;
            }
        }
        let Some((path, entry)) = self.preview_target() else {
            // The renamed item is not listed for a moment: Quick Look stays as it is instead of
            // closing on the gap, and follows the item when the next listing has it.
            if self.quick_look && self.look_rename_pending.is_some() {
                return;
            }
            // Quick Look with nothing to show draws nothing, but left switched on it would pop up
            // again on the next plain click (which moves the cursor). Close it for real.
            self.close_quick_look(cx);
            self.set_preview(None, cx);
            return;
        };
        let pdf_target = self.pdf_target();
        let mut same_item = false;
        if let Some(preview) = self.preview.as_mut().filter(|p| p.path == path) {
            // The same name, saved again (in place, or replaced by a temp file or a rename, which
            // leaves a new file under the name): the list's entry has moved on, and the preview
            // reads the file again. Only the two values compared here, so nothing is polled and
            // nothing is read per frame (#434).
            let change = saved_since(&preview.entry, &entry);
            if change != Saved::Same {
                let created = preview.entry.created;
                preview.entry = entry.clone();
                preview.entry.created = preview.entry.created.or(created);
            }
            if change != Saved::Content {
                self.sync_same_item(pdf_target, change == Saved::Details, cx);
                return;
            }
            same_item = true;
        }
        if !same_item {
            // New item: reset "actual size" to fit.
            self.reset_zoom(cx);
        }
        self.start_preview(path, entry, pdf_target, cx);
    }

    /// The preview already shows this item and its content stands: a PDF may need its page
    /// rendered again for a new space; a change of the details alone redraws.
    fn sync_same_item(&mut self, pdf_target: (u32, u32), details: bool, cx: &mut Context<Self>) {
        if details {
            cx.notify();
        }
        // Same PDF, but Quick Look opened or closed or the window was resized: render the page
        // again for the new space (the current one stays up meanwhile).
        if let Some(PreviewBody::Pdf(view)) = self.preview.as_ref().map(|p| &p.body)
            && view.pending.is_none()
            && !close_enough(view.target, pdf_target)
        {
            let page = view.page;
            self.request_pdf_page(page, cx);
        }
        self.sync_pdf_crop(cx);
        self.sync_cad_crop(cx);
    }

    /// Quick Look's deep zoom: past 100 %, asks for a window render of what the stage shows, so
    /// a 400–800 % page is drawn from its own pixels instead of one stretched whole-page bitmap.
    /// Runs on every render; it only asks when the window on hand no longer covers the viewport.
    fn sync_pdf_crop(&mut self, cx: &mut Context<Self>) {
        if !self.quick_look {
            return;
        }
        if self.doc_zoom() <= 1. {
            // Back at fit: nothing on this stage uses a window.
            if let Some(PreviewBody::Pdf(view)) = self.preview.as_mut().map(|p| &mut p.body)
                && (view.crop.is_some()
                    || view.crop_pending.is_some()
                    || view.crop_denied.is_some())
            {
                Self::clear_pdf_crop(view, cx);
            }
            return;
        }
        let Some(view) = self
            .preview
            .as_ref()
            .and_then(|preview| match &preview.body {
                PreviewBody::Pdf(view) => Some(view),
                _ => None,
            })
        else {
            return;
        };
        if view.pending.is_some() {
            // The page's own render is on its way and will bring a new box.
            return;
        }
        let Some((want, visible)) = self.pdf_crop_wanted(view) else {
            return;
        };
        if view.crop_denied.as_ref() == Some(&want) || view.crop_pending.is_some() {
            return;
        }
        if view
            .crop
            .as_ref()
            .is_some_and(|crop| pdf_crop_covers(crop, &want, visible))
        {
            return;
        }
        self.request_pdf_crop(want, cx);
    }

    /// The window that covers what Quick Look shows of a zoomed page, and the visible part of
    /// the page in device pixels. `None` while the stage has nothing to show.
    fn pdf_crop_wanted(&self, view: &PdfView) -> Option<(CropRequest, [u32; 4])> {
        let stage = self.look_area();
        let page = fit_rect(
            Bounds::new(Point::default(), self.look_pdf_area()),
            view.render.width,
            view.render.height,
        )
        .size;
        if f32::from(stage.width) < 1. || f32::from(stage.height) < 1. || f32::from(page.width) < 1.
        {
            return None;
        }
        let content_w = (page.width + pdf_pad() * 2.).max(stage.width);
        let offset = self.look_scroll.offset();
        let vis_x = (px(0.) - offset.x - (content_w - page.width) / 2.).max(px(0.));
        let vis_y = (px(0.) - offset.y - pdf_pad()).max(px(0.));
        let vis_right = (vis_x + stage.width).min(page.width);
        let vis_bottom = (vis_y + stage.height).min(page.height);
        if vis_right <= vis_x || vis_bottom <= vis_y {
            return None;
        }
        let vis_w = vis_right - vis_x;
        let vis_h = vis_bottom - vis_y;
        // The page's own box, not the stage's: a wider stage box would stretch the page
        // sideways, and the window would then meet a sheet of another shape.
        let box_ = (
            f32::from(page.width).round().max(1.) as u32,
            f32::from(page.height).round().max(1.) as u32,
        );
        let kx = box_.0 as f32 / f32::from(page.width).max(1.);
        let ky = box_.1 as f32 / f32::from(page.height).max(1.);
        let dev = |v: Pixels, k: f32| (f32::from(v) * k).round().max(0.) as u32;
        let visible = [
            dev(vis_x, kx),
            dev(vis_y, ky),
            dev(vis_w, kx).max(1),
            dev(vis_h, ky).max(1),
        ];
        // A little more than the viewport, so panning a little asks for nothing; the margin
        // gives way to the caps and to the page's own edges.
        let window = pdf_crop_window(box_, visible)?;
        Some((
            CropRequest {
                page: view.page,
                rotate: view.rotate,
                zoom: self.zoom.doc,
                box_,
                window,
            },
            visible,
        ))
    }

    /// Asks for a window render of the page; the whole-page image stays up meanwhile.
    fn request_pdf_crop(&mut self, want: CropRequest, cx: &mut Context<Self>) {
        let generation = self.preview_gen;
        let Some(preview) = self.preview.as_mut() else {
            return;
        };
        let path = preview.path.clone();
        let PreviewBody::Pdf(view) = &mut preview.body else {
            return;
        };
        view.crop_pending = Some(want.clone());
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("pdf-crop", move || {
            let image = shell
                .render_pdf_window(&path, want.page, want.box_, want.window, want.rotate)
                .ok()
                .and_then(|render| crate::media::to_render_image(render.image));
            let _ = tx.send(AppEvent::PdfCrop(RenderedCrop {
                generation,
                request: want,
                image,
            }));
        });
        cx.notify();
    }

    /// A window render landed: take it only while it is still the one asked for.
    pub(super) fn handle_pdf_crop(&mut self, crop: RenderedCrop, cx: &mut Context<Self>) {
        if crop.generation != self.preview_gen {
            return;
        }
        let Some(PreviewBody::Pdf(view)) = self.preview.as_mut().map(|p| &mut p.body) else {
            return;
        };
        if view.crop_pending.as_ref() != Some(&crop.request) {
            return;
        }
        view.crop_pending = None;
        match crop.image {
            Some(image) => {
                if let Some(old) = view.crop.replace(PdfCrop {
                    page: crop.request.page,
                    rotate: crop.request.rotate,
                    zoom: crop.request.zoom,
                    box_: crop.request.box_,
                    window: crop.request.window,
                    image,
                }) {
                    crate::media::drop_image_later(old.image, cx);
                }
            }
            // The engine refused or failed: don't ask again for this very window.
            None => view.crop_denied = Some(crop.request),
        }
        cx.notify();
    }

    /// Quick Look's deep zoom for drawings: past 100 %, asks for a window render of what the
    /// stage shows, from the drawing's geometry at the zoom's own scale, so text and strokes stay
    /// crisp instead of being enlarged from the whole-drawing bitmap. Runs on every render; it
    /// only asks when the window on hand no longer covers the viewport.
    fn sync_cad_crop(&mut self, cx: &mut Context<Self>) {
        if !self.quick_look || !self.zoom.on {
            self.clear_cad_crop(cx);
            return;
        }
        let Some((drawing, base, rotation)) =
            self.preview
                .as_ref()
                .and_then(|preview| match &preview.body {
                    PreviewBody::Image {
                        width,
                        height,
                        rotation,
                        cad: Some(drawing),
                        ..
                    } => Some((Arc::clone(drawing), (*width, *height), *rotation)),
                    _ => None,
                })
        else {
            self.clear_cad_crop(cx);
            return;
        };
        // A turned bitmap has another frame and a window would not line up; stay on the bitmap.
        if rotation != 0 {
            self.clear_cad_crop(cx);
            return;
        }
        let view = self.zoom.view.get().size;
        let zoom = self.zoom.scale;
        if f32::from(view.width) < 1. || f32::from(view.height) < 1. || zoom <= 1.1 {
            self.clear_cad_crop(cx);
            return;
        }
        // Logical pixels per whole-drawing bitmap pixel. The zoom scale is device pixels per
        // bitmap pixel, so the window can be laid out and drawn without knowing the screen's
        // scale factor twice.
        let factor = self.screen.1.max(1.);
        let k = zoom / factor;
        let pan_x = f32::from(self.zoom.pan.x);
        let pan_y = f32::from(self.zoom.pan.y);
        let (view_w, view_h) = (f32::from(view.width), f32::from(view.height));
        let visible = [
            (-pan_x / k).max(0.),
            (-pan_y / k).max(0.),
            ((-pan_x + view_w) / k).min(base.0 as f32),
            ((-pan_y + view_h) / k).min(base.1 as f32),
        ];
        let Some(window) = cad_crop_window(base, visible) else {
            return;
        };
        let want = CadCropRequest {
            base,
            window,
            zoom: zoom.to_bits(),
        };
        if self.zoom.cad_crop.as_ref().is_some_and(|crop| {
            (f32::from_bits(crop.request.zoom) / zoom - 1.).abs() <= CAD_CROP_ZOOM_SLACK
                && crop.request.base == base
                && cad_crop_covers(crop.request.window, base, visible)
        }) {
            return;
        }
        if self.zoom.cad_denied.as_ref() == Some(&want) || self.zoom.cad_pending.is_some() {
            return;
        }
        self.request_cad_crop(drawing, want, cx);
    }

    /// Asks for a window render of a drawing; the whole-drawing bitmap stays up meanwhile.
    fn request_cad_crop(
        &mut self,
        drawing: Arc<arke_core::cad::Drawing>,
        want: CadCropRequest,
        cx: &mut Context<Self>,
    ) {
        let zoom = f32::from_bits(want.zoom);
        self.zoom.cad_pending = Some(want.clone());
        let renderer = cx.svg_renderer();
        let tx = self.events_tx.clone();
        let generation = self.preview_gen;
        spawn_thread("cad-window", move || {
            let image = cad::render_window(&drawing, &renderer, want.window, zoom);
            let _ = tx.send(AppEvent::CadWindow(RenderedCadWindow {
                generation,
                request: want,
                image,
            }));
        });
        cx.notify();
    }

    /// A drawing window render landed: take it only while it is still the one asked for.
    pub(super) fn handle_cad_window(&mut self, window: RenderedCadWindow, cx: &mut Context<Self>) {
        if window.generation != self.preview_gen {
            return;
        }
        if self.zoom.cad_pending.as_ref() != Some(&window.request) {
            return;
        }
        self.zoom.cad_pending = None;
        match window.image {
            Some(image) => {
                if let Some(old) = self.zoom.cad_crop.replace(CadCrop {
                    request: window.request,
                    image,
                }) {
                    crate::media::drop_image_later(old.image, cx);
                }
            }
            // The renderer failed: don't ask again for this very window.
            None => self.zoom.cad_denied = Some(window.request),
        }
        cx.notify();
    }

    /// Drops the sharp window of a zoomed drawing and anything asked for.
    fn clear_cad_crop(&mut self, cx: &mut Context<Self>) {
        self.zoom.cad_pending = None;
        self.zoom.cad_denied = None;
        if let Some(crop) = self.zoom.cad_crop.take() {
            crate::media::drop_image_later(crop.image, cx);
        }
    }

    /// Shows `entry` as loading and reads it in the background. A result of an earlier read (an
    /// older generation) is dropped when it arrives.
    #[allow(
        clippy::too_many_lines,
        reason = "the PDF cache, cloud placeholders and the background read belong together"
    )]
    pub(super) fn start_preview(
        &mut self,
        path: PathBuf,
        entry: Entry,
        pdf_target: (u32, u32),
        cx: &mut Context<Self>,
    ) {
        self.preview_gen += 1;
        let generation = self.preview_gen;
        // A video or PDF preview whose plugin is turned off shows the large icon and details
        // instead, without reading the file or starting an engine pack download.
        let kind = file_kind(&entry);
        let (video_plugin, pdf_plugin) = {
            let store = crate::settings::SettingsStore::global(cx);
            let settings = &store.read(cx).settings;
            (
                crate::plugins::enabled(crate::plugins::PluginId::VideoPreview, settings),
                crate::plugins::enabled(crate::plugins::PluginId::PdfPreview, settings),
            )
        };
        if (kind == FileKind::Video && !video_plugin) || (kind == FileKind::Pdf && !pdf_plugin) {
            self.set_preview(
                Some(Preview {
                    path,
                    entry,
                    body: PreviewBody::Nothing,
                }),
                cx,
            );
            return;
        }
        let show_hidden = self.show_hidden;
        let sort = self.sort;
        let custom_text = self.custom_text_extensions.clone();
        let target = entry.clone();
        if file_kind(&entry) == FileKind::Pdf
            && !entry.is_cloud_placeholder()
            && let Some(render) = self
                .pdf_cache
                .get(&PdfKey::new(&path, &entry, 0, pdf_target, 0))
        {
            self.set_preview(
                Some(Preview {
                    path,
                    entry,
                    body: PreviewBody::Pdf(PdfView {
                        page: 0,
                        render,
                        target: pdf_target,
                        pending: None,
                        rotate: 0,
                        crop: None,
                        crop_pending: None,
                        crop_denied: None,
                        pane: pdf_pane::PanePages::default(),
                        selection: None,
                        find_matches: Vec::new(),
                        bounds: Rc::new(Cell::new(Bounds::default())),
                        outline_open: false,
                    }),
                }),
                cx,
            );
            return;
        }
        if entry.is_cloud_placeholder() {
            // OneDrive online-only: downloading on cursor hover would be alarming, so only on open.
            self.set_preview(
                Some(Preview {
                    path,
                    entry,
                    body: PreviewBody::Cloud,
                }),
                cx,
            );
            return;
        }
        self.set_preview(
            Some(Preview {
                path: path.clone(),
                entry,
                body: PreviewBody::Loading(std::time::Instant::now()),
            }),
            cx,
        );
        // If reading takes long, redraw when the grace period ends to show the skeleton.
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LOADING_GRACE).await;
            let _ = this.update(cx, |this, cx| {
                if this.preview_gen == generation
                    && matches!(
                        this.preview.as_ref().map(|p| &p.body),
                        Some(PreviewBody::Loading(_))
                    )
                {
                    cx.notify();
                }
            });
        })
        .detach();
        let fs = Arc::clone(&self.services.fs);
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        let svg = cx.svg_renderer();
        // 插件预览提供者：`override` 优先于原生；`fallback` 仅在原生为 `Nothing` 时兜底。
        let plugin_preview = crate::plugins::PluginService::global(cx)
            .and_then(|service| service.preview_provider_for(&path));
        // 切文件即取消上一轮插件预览（WASM epoch 中断），旧结果由 generation 丢弃。
        if let Some(previous) = self.plugin_preview_cancel.take() {
            previous.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let preview_cancel = Arc::new(std::sync::atomic::AtomicBool::new(false));
        self.plugin_preview_cancel = Some(Arc::clone(&preview_cancel));
        self.preview_task = Some(cx.spawn(async move |this, cx| {
            if !PREVIEW_DELAY.is_zero() {
                cx.background_executor().timer(PREVIEW_DELAY).await;
            }
            let still = this
                .read_with(cx, |this, _| this.preview_gen == generation)
                .unwrap_or(false);
            if !still {
                return;
            }
            spawn_thread("preview", move || {
                // Search hits come without a creation time; a local stat is cheap, a server
                // round trip isn't worth it for one row.
                if target.created.is_none()
                    && !arke_core::remote::is_remote(&path)
                    && let Some(created) = fs.stat(&path).ok().and_then(|e| e.created)
                {
                    let _ = tx.send(AppEvent::PreviewCreated {
                        generation,
                        created,
                    });
                }
                let data = match &plugin_preview {
                    Some((provider_id, provider, true, cap)) => run_plugin_preview(
                        provider_id,
                        provider,
                        cap,
                        &path,
                        &svg,
                        &preview_cancel,
                    ),
                    fallback => {
                        let native = load(
                            fs.as_ref(),
                            shell.as_ref(),
                            &path,
                            &target,
                            &custom_text,
                            show_hidden,
                            sort,
                            pdf_target,
                            &svg,
                        );
                        match (&native, fallback) {
                            (PreviewData::Nothing, Some((provider_id, provider, _, cap))) => {
                                run_plugin_preview(
                                    provider_id,
                                    provider,
                                    cap,
                                    &path,
                                    &svg,
                                    &preview_cancel,
                                )
                            }
                            _ => native,
                        }
                    }
                };
                let _ = tx.send(AppEvent::Preview { generation, data });
            });
        }));
    }

    /// Replace the preview and drop the old image from the GPU atlas so memory doesn't grow while
    /// browsing images.
    fn set_preview(&mut self, preview: Option<Preview>, cx: &mut Context<Self>) {
        if preview.is_none() {
            self.pdf_find = None;
        }
        // The menu is about the picture on screen; another item's menu would copy the wrong one.
        self.close_image_copy_menu(cx);
        // The item on screen is about to go: where its video stopped goes with it.
        self.remember_video_stop(cx);
        match self.preview.take() {
            Some(Preview {
                body: PreviewBody::Image { image, .. },
                ..
            }) => crate::media::drop_image_later(image, cx),
            // The cache keeps the pixels; only the GPU copy goes.
            Some(Preview {
                body: PreviewBody::Pdf(view),
                ..
            }) => {
                view.pane.release(cx);
                crate::media::drop_image_later(view.render.image, cx);
            }
            Some(Preview {
                body: PreviewBody::Workbook(view),
                ..
            }) => view.drop_images(cx),
            Some(Preview {
                body: PreviewBody::Document(view),
                ..
            }) => view.drop_images(cx),
            Some(Preview {
                body: PreviewBody::Slides(view),
                ..
            }) => view.drop_thumb(cx),
            Some(Preview {
                body: PreviewBody::Video(view),
                ..
            }) => view.drop_images(cx),
            _ => {}
        }
        // Different item: scroll back to the top.
        if self.preview.as_ref().map(|p| &p.path) != preview.as_ref().map(|p| &p.path) {
            self.preview_scroll.set_offset(point(px(0.), px(0.)));
            self.look_scroll.set_offset(point(px(0.), px(0.)));
            // The video controls belong to the item that just went.
            self.video_controls.hovered = false;
            self.video_controls.bar_hovered = false;
            self.video_controls.stage_hovered = false;
            self.release_video_cursor(cx);
            // The text state belonged to the document that just went.
            self.look_text_edit = false;
            self.look_text_sel = None;
            self.look_text_drag = None;
            self.look_text_saving = false;
            self.text_marked = None;
            self.text_find = None;
            // The rich page follows the new document too.
            self.reset_rich();
        }
        self.preview = preview;
        // Playing stops with the item it was started for (and starts for the next video, if Quick
        // Look is open on one).
        self.sync_video_session(cx);
    }

    pub(super) fn handle_preview(
        &mut self,
        generation: u64,
        data: PreviewData,
        cx: &mut Context<Self>,
    ) {
        if generation != self.preview_gen {
            match data {
                PreviewData::Image { image, .. }
                | PreviewData::VideoPoster {
                    poster: Some(image),
                    ..
                } => crate::media::drop_image_later(image, cx),
                PreviewData::Plugin(PluginPreviewData::Image { image, .. }) => {
                    crate::media::drop_image_later(image, cx);
                }
                PreviewData::Document(view) => view.drop_images(cx),
                PreviewData::Workbook(loaded) => office::drop_image_set(loaded.images, cx),
                PreviewData::Slides { thumb, images, .. } => {
                    office::drop_slide_images(thumb, images, cx);
                }
                _ => {}
            }
            return;
        }
        // A page that was already being rendered when the PDF plugin was turned off must not
        // bring the PDF preview back.
        if matches!(&data, PreviewData::Pdf { .. }) {
            let pdf_on = crate::plugins::enabled(
                crate::plugins::PluginId::PdfPreview,
                &crate::settings::SettingsStore::global(cx).read(cx).settings,
            );
            if !pdf_on {
                return;
            }
        }
        if let PreviewData::VideoPoster { poster } = data {
            self.handle_video_poster(poster, cx);
            return;
        }
        if self.handle_pdf_page(&data, cx) {
            return;
        }
        let Some(data) = self.handle_sheet(data, cx) else {
            return;
        };
        if let Some(preview) = self.preview.as_mut() {
            preview.body = match data {
                PreviewData::Image {
                    image,
                    width,
                    height,
                    info,
                    cad,
                } => PreviewBody::Image {
                    image,
                    width,
                    height,
                    info,
                    rotation: 0,
                    cad,
                },
                PreviewData::Text(head) => PreviewBody::Text {
                    encoding: head.encoding,
                    doc: Rc::new(TextDoc::new(
                        generation,
                        head,
                        Some(Reader {
                            fs: Arc::clone(&self.services.fs),
                            shell: Arc::clone(&self.services.shell),
                            tx: self.events_tx.clone(),
                        }),
                    )),
                    inner: None,
                },
                PreviewData::Gzip { inner, text } => match text {
                    Some((lines, encoding)) => PreviewBody::Text {
                        doc: Rc::new(TextDoc::new(
                            generation,
                            TextHead {
                                lines,
                                head_len: 0,
                                encoding,
                                source: None,
                                bom: false,
                                eol: text::Eol::Lf,
                            },
                            None,
                        )),
                        encoding,
                        inner: Some(inner),
                    },
                    None => PreviewBody::Gzip(inner),
                },
                PreviewData::Pdf {
                    page,
                    target,
                    rotate,
                    render,
                } => {
                    self.pdf_cache.put(
                        PdfKey::new(&preview.path, &preview.entry, page, target, rotate),
                        render.clone(),
                    );
                    PreviewBody::Pdf(PdfView {
                        page,
                        render,
                        target,
                        pending: None,
                        rotate,
                        crop: None,
                        crop_pending: None,
                        crop_denied: None,
                        pane: pdf_pane::PanePages::default(),
                        selection: None,
                        find_matches: Vec::new(),
                        bounds: Rc::new(Cell::new(Bounds::default())),
                        outline_open: false,
                    })
                }
                PreviewData::Markdown { doc, head } => PreviewBody::Markdown {
                    doc: Arc::new(doc),
                    text: Rc::new(TextDoc::new(
                        generation,
                        head,
                        Some(Reader {
                            fs: Arc::clone(&self.services.fs),
                            shell: Arc::clone(&self.services.shell),
                            tx: self.events_tx.clone(),
                        }),
                    )),
                },
                PreviewData::Archive(listing) => PreviewBody::Archive(Arc::new(listing)),
                PreviewData::Folder { entries, total } => PreviewBody::Folder {
                    entries: Arc::new(entries),
                    total,
                },
                PreviewData::Document(doc) => PreviewBody::Document(Arc::new(doc)),
                PreviewData::Mail(view) => PreviewBody::Mail(Arc::new(view)),
                PreviewData::Workbook(loaded) => {
                    PreviewBody::Workbook(WorkbookView::new(loaded.book, loaded.images))
                }
                PreviewData::Slides {
                    deck,
                    thumb,
                    images,
                } => PreviewBody::Slides(SlidesView::new(deck, thumb, images)),
                PreviewData::Unreadable(reason) => PreviewBody::Unreadable(reason.into()),
                // 插件预览：文本类落成 Text / Markdown body，位图类落成 Image body。
                PreviewData::Plugin(plugin) => match plugin {
                    PluginPreviewData::Image {
                        image,
                        width,
                        height,
                    } => PreviewBody::Image {
                        image,
                        width,
                        height,
                        info: None,
                        rotation: 0,
                        cad: None,
                    },
                    PluginPreviewData::Text {
                        text,
                        lang,
                        markdown,
                    } => {
                        let marks =
                            lang.map_or_default(|lang| arke_core::highlight::highlight(&text, lang));
                        let encoding = TextEncoding::Utf8;
                        let head = TextHead {
                            lines: split_lines(&text, &marks),
                            head_len: 0,
                            encoding,
                            source: None,
                            bom: false,
                            eol: text::eol_of(&text),
                        };
                        if markdown {
                            PreviewBody::Markdown {
                                doc: Arc::new(markdown_doc(&text)),
                                text: Rc::new(TextDoc::new(generation, head, None)),
                            }
                        } else {
                            PreviewBody::Text {
                                doc: Rc::new(TextDoc::new(generation, head, None)),
                                encoding,
                                inner: None,
                            }
                        }
                    }
                },
                // Merged above: the poster must not clobber a live frame, the metadata or the
                // playback state.
                PreviewData::VideoPoster { .. } => return,
                PreviewData::Nothing => PreviewBody::Nothing,
            };
            cx.notify();
        }
    }

    /// More of the text on screen, read by its document's reader thread.
    pub(super) fn handle_preview_text(
        &mut self,
        generation: u64,
        update: TextUpdate,
        cx: &mut Context<Self>,
    ) {
        let Some(Preview { body, .. }) = &self.preview else {
            return;
        };
        let doc = match body {
            PreviewBody::Text { doc, .. } => doc,
            PreviewBody::Markdown { text, .. } => text,
            _ => return,
        };
        if doc.generation != generation {
            return;
        }
        match update {
            TextUpdate::Found { id, hits } => self.text_find_found(id, hits, cx),
            TextUpdate::EditReady { .. } => {
                doc.apply(update);
                self.text_edit_began(cx);
                cx.notify();
            }
            TextUpdate::EditFailed => {
                doc.apply(update);
                self.notice = Some(t!("preview.edit_unavailable").into_owned());
                cx.notify();
            }
            update => {
                doc.apply(update);
                cx.notify();
            }
        }
    }

    // ───────────────────────── Quick Look video ─────────────────────────

    /// Windows' frame of the video landed: it stands in for the picture until the player's frames
    /// come, and never replaces one that is already there.
    fn handle_video_poster(&mut self, poster: Option<Arc<RenderImage>>, cx: &mut Context<Self>) {
        if !self.preview_plugins.0 {
            if let Some(poster) = poster {
                crate::media::drop_image_later(poster, cx);
            }
            return;
        }
        let Some(preview) = self.preview.as_mut() else {
            if let Some(poster) = poster {
                crate::media::drop_image_later(poster, cx);
            }
            return;
        };
        if let PreviewBody::Video(view) = &mut preview.body {
            if view.poster.is_none() {
                view.poster = poster;
            } else if let Some(poster) = poster {
                crate::media::drop_image_later(poster, cx);
            }
        } else {
            let PreviewBody::Loading(since) = &preview.body else {
                if let Some(poster) = poster {
                    crate::media::drop_image_later(poster, cx);
                }
                return;
            };
            preview.body = PreviewBody::Video(VideoView::new(poster, *since));
        }
        cx.notify();
        // Quick Look may have opened while the frame was being read.
        self.sync_video_session(cx);
    }

    /// Turning the video or PDF preview plugin on or off re-reads the item on screen: a
    /// disabled plugin's preview gives way to the icon and details at once (and back when
    /// enabled), and a running video player stops.
    pub(super) fn sync_preview_plugins(
        &mut self,
        settings: &crate::settings::Settings,
        cx: &mut Context<Self>,
    ) {
        let preview_plugins = (
            crate::plugins::enabled(crate::plugins::PluginId::VideoPreview, settings),
            crate::plugins::enabled(crate::plugins::PluginId::PdfPreview, settings),
        );
        if preview_plugins == self.preview_plugins {
            return;
        }
        self.preview_plugins = preview_plugins;
        let current = self
            .preview
            .as_ref()
            .map(|preview| (preview.path.clone(), preview.entry.clone()));
        if let Some((path, entry)) = current
            && matches!(
                arke_core::filetype::file_kind(&entry),
                arke_core::filetype::FileKind::Video | arke_core::filetype::FileKind::Pdf
            )
        {
            let pdf_target = self.pdf_target();
            self.start_preview(path, entry, pdf_target, cx);
        }
        self.sync_video_session(cx);
    }

    /// Starts or stops the player for the item on screen. The one place playback begins and ends:
    /// Quick Look open on a playable video has a player, anything else has none.
    pub(super) fn sync_video_session(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.video_target() else {
            self.stop_video_session(cx);
            return;
        };
        if self.video_session.as_ref().is_some_and(|s| s.path == path) {
            return;
        }
        self.stop_video_session(cx);
        self.start_video_session(path, None, None, cx);
    }

    /// Starts the player for `path`, resuming at `resume_ms` when the session is a re-open (a
    /// bigger stage) rather than a new item; `carry` restores pause and track choices that belong
    /// to the same media across the host change.
    fn start_video_session(
        &mut self,
        path: PathBuf,
        resume_ms: Option<u64>,
        carry: Option<VideoCarry>,
        cx: &mut Context<Self>,
    ) {
        self.video_gen += 1;
        let generation = self.video_gen;
        let rate = crate::prefs::video_rate();
        let (max_w, max_h) = self.video_frame_size();
        let carry = carry.unwrap_or_default();
        self.video_session = Some(VideoSession {
            generation,
            path: path.clone(),
            player: None,
            rate,
            open_box: (max_w, max_h),
            resume_ms,
            subtitle_picker: None,
            next_picker_request: 0,
            paused: carry.paused,
            ended_handled: false,
            audio_pick: carry.audio.clone(),
            subtitle_pick: carry.subtitle.clone(),
            attached_subtitles: carry.attachments,
            restore_audio: carry.audio,
            restore_subtitle: match carry.subtitle {
                Some(SubtitlePick::Track(name)) => Some(name),
                _ => None,
            },
            resume_notice: None,
        });
        // Track ids and revisions belong to one host, even when the path stays the same.
        if let Some(view) = self.video_view(&path) {
            view.tracks = VideoTrackList::default();
            view.track_error = None;
            // A replacement player has not resumed anywhere yet; its `Ready` decides.
            view.resumed_from = None;
        }
        let options = VideoOpenOptions {
            max_w,
            max_h,
            // Opened still: `Ready` decides where to start (see `handle_video_event`), so a video
            // resumed from where it stopped never shows its first frames first.
            autoplay: false,
            volume: crate::prefs::video_volume(),
            muted: crate::prefs::video_muted(),
            // The speed the last video was left at: a new one opens at it, not at normal speed.
            rate,
        };
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("video-session", move || {
            let player = shell.open_video_player(&path, options);
            let _ = tx.send(AppEvent::VideoStarted {
                generation,
                path,
                player,
            });
        });
        cx.notify();
    }

    /// The viewport changed while a video may be open: wait until the size stops changing, then
    /// re-open once for the settled stage. Every call replaces the previous timer, so a resize drag
    /// never restarts playback per pixel; mode changes call [`Self::refresh_video_frame_size`]
    /// directly and cancel this timer instead.
    pub(super) fn schedule_video_frame_size_refresh(&mut self, cx: &mut Context<Self>) {
        self.video_resize_task = None;
        if self.video_session.is_none() {
            return;
        }
        self.video_resize_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(VIDEO_RESIZE_SETTLE).await;
            let _ = this.update(cx, |this, cx| {
                this.video_resize_task = None;
                this.refresh_video_frame_size(cx);
            });
        }));
    }

    /// The stage changed size and now needs more pixels than the open box decodes: open the same
    /// file again with the new box, at the picture the user was watching, with pause and track
    /// choices preserved. Any growth re-opens (an upscaled picture is never kept); a smaller
    /// stage waits for the next open instead of paying a re-open on every shrink.
    pub(super) fn refresh_video_frame_size(&mut self, cx: &mut Context<Self>) {
        // A mode change or the settle timer lands here: either way no older resize is pending.
        self.video_resize_task = None;
        let Some(session) = self.video_session.as_ref() else {
            return;
        };
        let (want_w, want_h) = self.video_frame_size();
        let (have_w, have_h) = session.open_box;
        let want = f64::from(want_w.max(want_h));
        let have = f64::from(have_w.max(have_h));
        if want <= have || have >= f64::from(crate::video_host::MAX_W) {
            return;
        }
        let resume = self
            .preview
            .as_ref()
            .and_then(|p| match &p.body {
                PreviewBody::Video(view) if view.state != VideoUiState::Ended => {
                    Some(view.position_ms)
                }
                _ => None,
            })
            .or(session.resume_ms)
            .filter(|ms| *ms > 0);
        let carry = VideoCarry {
            paused: session.paused,
            audio: session.audio_pick.clone(),
            subtitle: session.subtitle_pick.clone(),
            attachments: session.attached_subtitles.clone(),
        };
        let path = session.path.clone();
        log::info!(
            "video: the stage grew to {want_w}x{want_h}; opening the picture again at {resume:?} ms"
        );
        // A resize re-opens the same picture; a click still waiting to become play/pause belongs to
        // that picture, not to the player instance being replaced. `stop_video_session` drops it,
        // so carry it across the swap.
        let pending_click = self.video_click.take();
        self.stop_video_session(cx);
        self.video_click = pending_click;
        self.start_video_session(path, resume, Some(carry), cx);
    }

    /// Stops playback at once (Close silences the audio) and lets the player go. Does nothing when
    /// none is running.
    fn stop_video_session(&mut self, cx: &mut Context<Self>) {
        // No re-open may outlive the session it was waiting for.
        self.video_resize_task = None;
        // A hidden pointer belongs to the playing video, never to the window it leaves.
        self.video_controls.hide_task = None;
        self.release_video_cursor(cx);
        self.remember_video_stop(cx);
        // A drag can end without its release when Quick Look closes; the next video starts clean.
        self.video_seek_drag.set(false);
        self.video_seek_target.set(None);
        self.video_seek_sent.set(None);
        self.video_seek_sample.set(None);
        self.video_seek_ask.set(None);
        self.video_key_seek_pending.set(None);
        self.video_key_seek_inflight.set(None);
        self.video_key_seek_at.set(None);
        self.video_key_seek_flush = None;
        self.video_volume_drag.set(false);
        // A click still waiting to become a play/pause goes with the video.
        self.video_click = None;
        // The volume panel (and the timers keeping it) belongs to the controls that are going.
        self.video_controls.volume = VolumePanel::default();
        self.video_controls.volume_osd = None;
        self.video_controls.volume_osd_task = None;
        self.video_controls.stage_wheel = 0.;
        // The speed menu is about the player that is going (another item may not be a video).
        self.close_video_rate_menu(cx);
        if let Some(mut session) = self.video_session.take()
            && let Some(mut player) = session.player.take()
        {
            player.close();
        }
    }

    /// Where the video that was playing stopped, for the next time it's opened. Called before the
    /// item goes away ([`Self::set_preview`] takes the preview first) and before the player is
    /// closed. Only the video the player was started for: once the preview has moved on, there's
    /// nothing to read for it and the next video's state must not be taken for it.
    fn remember_video_stop(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.video_session.as_ref().map(|s| s.path.clone()) else {
            return;
        };
        let Some(preview) = self.preview.as_ref().filter(|p| p.path == path) else {
            return;
        };
        let PreviewBody::Video(view) = &preview.body else {
            return;
        };
        crate::video_positions::VideoPositions::record(
            &path,
            view.position_ms,
            view.meta.map(|meta| meta.duration_ms),
            view.state == VideoUiState::Ended,
            cx,
        );
    }

    /// The item Quick Look should play: a video with content on this device or a share. A server
    /// file or a cloud placeholder would have to come down whole first.
    fn video_target(&self) -> Option<PathBuf> {
        if !self.quick_look || !self.preview_plugins.0 {
            return None;
        }
        let preview = self.preview.as_ref()?;
        // Only a video the preview can show: one that failed to play keeps its body for the
        // notice, but must never start another player (a reopen would retry it forever).
        if matches!(
            &preview.body,
            PreviewBody::Video(view) if view.state == VideoUiState::Unsupported
        ) || !matches!(
            preview.body,
            PreviewBody::Loading(_) | PreviewBody::Video(_)
        ) {
            return None;
        }
        playable_video(&preview.path, &preview.entry).then(|| preview.path.clone())
    }

    /// The box frames are fitted inside, in device pixels: the stage's long side on both axes. The
    /// video's orientation isn't known when the player starts, and the host keeps the ratio and
    /// never scales up, so a landscape video is still bounded by the stage's width in practice and
    /// a portrait one by its height.
    ///
    /// The stage is the one the current mode shows ([`Self::look_area`]): theater and fullscreen
    /// fill the window, so the picture is decoded for that size instead of being upscaled from the
    /// normal card's smaller box.
    fn video_frame_size(&self) -> (u32, u32) {
        let stage = self.look_area();
        let scale = self.screen.1.max(1.);
        let long = (f32::from(stage.width.max(stage.height)) * scale)
            .round()
            .max(1.) as u32;
        (long, long)
    }

    /// The player for `generation` started, or could not. A player for an older generation is let
    /// go of at once: the item it was started for is gone.
    pub(super) fn handle_video_started(
        &mut self,
        generation: u64,
        path: PathBuf,
        player: Result<
            (Box<dyn VideoPlayerHandle>, flume::Receiver<VideoEvent>),
            crate::shell::ShellError,
        >,
        cx: &mut Context<Self>,
    ) {
        let current = self
            .video_session
            .as_mut()
            .is_some_and(|s| s.generation == generation && s.path == path);
        if !current {
            drop(player);
            return;
        }
        match player {
            Ok((handle, events)) => {
                if let Some(session) = self.video_session.as_mut() {
                    session.player = Some(handle);
                }
                Self::consume_video_events(generation, events, cx);
            }
            Err(err) => {
                log::info!(
                    "the video player did not start for {}: {err}",
                    path.display()
                );
                self.video_failed(&path, cx);
            }
        }
    }

    /// Listens to the player's events until it stops or its session is replaced.
    fn consume_video_events(
        generation: u64,
        events: flume::Receiver<VideoEvent>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this, cx| {
            // Events handled together: a long video's frames arrive faster than the window paints
            // when it is behind, and every frame handled is a whole picture copied out of the
            // shared memory and uploaded to the GPU. Only the newest one can still be seen, so
            // the rest of a burst is let go before any of it is built.
            let mut batch: Vec<VideoEvent> = Vec::new();
            while let Ok(first) = events.recv_async().await {
                batch.push(first);
                while let Ok(event) = events.try_recv() {
                    batch.push(event);
                }
                let batch = std::mem::take(&mut batch);
                let keep = this
                    .update(cx, |this, cx| {
                        let newest = batch
                            .iter()
                            .rposition(|event| matches!(event, VideoEvent::Frame { .. }));
                        let mut keep = true;
                        for (index, event) in batch.into_iter().enumerate() {
                            if Some(index) != newest && matches!(event, VideoEvent::Frame { .. }) {
                                // Replaced before it was ever painted.
                                if let VideoEvent::Frame { image, .. } = event {
                                    crate::media::drop_image_later(image, cx);
                                }
                                continue;
                            }
                            keep = this.handle_video_event(generation, event, cx);
                            if !keep {
                                break;
                            }
                        }
                        keep
                    })
                    .unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    /// One thing the player reported. Returns whether to keep listening.
    #[allow(
        clippy::too_many_lines,
        reason = "one arm per player event: keeping them together shows the state machine at once"
    )]
    fn handle_video_event(
        &mut self,
        generation: u64,
        event: VideoEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(path) = self
            .video_session
            .as_ref()
            .filter(|s| s.generation == generation)
            .map(|s| s.path.clone())
        else {
            if let VideoEvent::Frame { image, .. } = event {
                crate::media::drop_image_later(image, cx);
            }
            return false;
        };
        // The thumb follows the pointer while it is dragged: the player's own reports must not
        // pull it back to where the sampled seeks happen to be.
        let scrubbing = self.video_seek_drag.get();
        match event {
            VideoEvent::Ready(meta) => {
                let mut started = false;
                if let Some(view) = self.video_view(&path) {
                    view.meta = Some(meta);
                    if view.state == VideoUiState::Starting {
                        view.state = VideoUiState::Playing;
                        started = true;
                    }
                }
                // The player was opened still; start where this one stopped last time, if that's
                // somewhere worth going back to (and still inside the file: it may have been
                // replaced by a shorter one). The bar shows that spot at once, before the first
                // state report.
                // A re-open for a bigger stage resumes at the picture the user was watching; a
                // new item resumes at the spot it stopped at last time, if that is worth going
                // back to (and still inside the file: it may have been replaced by a shorter one).
                let explicit = self
                    .video_session
                    .as_mut()
                    .filter(|s| s.generation == generation)
                    .and_then(|s| s.resume_ms.take());
                // A re-open of the same media resumes exactly at the picture the user was on,
                // even close to the end; the historical "not worth resuming" rule only applies
                // to a fresh item's remembered spot.
                let remembered = explicit.is_none().then(|| {
                    crate::video_positions::VideoPositions::resume_at(&path, cx)
                        .filter(|p| *p < meta.duration_ms.saturating_sub(RESUME_MIN_MS))
                });
                let remembered = remembered.flatten();
                let resume = explicit.filter(|p| *p < meta.duration_ms).or(remembered);
                if let Some(view) = self.video_view(&path) {
                    if let Some(p) = resume {
                        view.position_ms = p;
                    }
                    // Only a spot remembered from an earlier visit is worth saying out loud; a
                    // re-open for a bigger stage is the same viewing carrying on, and clears a
                    // pill the replaced session may have left.
                    view.resumed_from = match (remembered, resume) {
                        (Some(spot), Some(at)) if spot == at => Some(spot),
                        _ => None,
                    };
                }
                if let Some(p) = remembered {
                    self.show_resume_notice(generation, &path, p, cx);
                }
                // The speed was changed while the host was still opening the file: send it now,
                // before playback starts, so the video never runs at the speed it opened at.
                let wanted = crate::prefs::video_rate();
                let opened_at = self.video_session.as_ref().map_or(wanted, |s| s.rate);
                let resend = (wanted - opened_at).abs() > RATE_EPS;
                if resend && let Some(session) = self.video_session.as_mut() {
                    session.rate = wanted;
                }
                // A re-open restores what the same media was doing: pause, re-attached external
                // subtitles and an explicit "off" (track names resolve on the snapshots below).
                let (paused, attachments, subtitle_off) = self
                    .video_session
                    .as_ref()
                    .filter(|s| s.generation == generation)
                    .map_or((false, Vec::new(), false), |s| {
                        (
                            s.paused,
                            s.attached_subtitles.clone(),
                            s.subtitle_pick == Some(SubtitlePick::Off),
                        )
                    });
                if let Some(player) = self.video_player() {
                    if resend {
                        player.control(VideoCommand::SetRate(wanted));
                    }
                    if let Some(p) = resume {
                        player.control(VideoCommand::Seek(p));
                    }
                    player.control(VideoCommand::Play);
                    if paused {
                        player.control(VideoCommand::Pause);
                    }
                    for subtitle in attachments {
                        player.control(VideoCommand::AttachSubtitle(subtitle));
                    }
                    if subtitle_off {
                        player.control(VideoCommand::SelectSubtitle(None));
                    }
                }
                if started && self.video_controls.stage_hovered {
                    self.restart_idle_countdown(cx);
                }
            }
            VideoEvent::State {
                playing,
                ended,
                position_ms,
            } => {
                let was_playing = self.current_video_state() == Some(VideoUiState::Playing);
                let holding = self
                    .video_seek_ask
                    .get()
                    .is_some_and(|(_, at)| at.elapsed() < SEEK_TARGET_HOLD);
                if self.video_seek_ask.get().is_some() && !holding {
                    self.video_seek_ask.set(None);
                }
                let looping = ended && self.video_loop;
                let mut restart = false;
                let mut advance = false;
                if let Some(session) = self
                    .video_session
                    .as_mut()
                    .filter(|s| s.generation == generation)
                {
                    if ended {
                        if !session.ended_handled {
                            session.ended_handled = true;
                            restart = looping;
                            advance = !looping && self.video_autoplay_next;
                        }
                    } else {
                        session.ended_handled = false;
                    }
                    session.paused = !playing && !looping;
                }
                if let Some(view) = self.video_view(&path) {
                    view.state = if ended {
                        if looping {
                            VideoUiState::Playing
                        } else {
                            VideoUiState::Ended
                        }
                    } else if playing {
                        VideoUiState::Playing
                    } else {
                        VideoUiState::Paused
                    };
                    if looping {
                        view.position_ms = 0;
                    } else if !scrubbing && !holding {
                        view.position_ms = position_ms;
                    }
                }
                if restart {
                    if let Some(player) = self.video_player() {
                        player.control(VideoCommand::Seek(0));
                        player.control(VideoCommand::Play);
                    }
                } else if advance {
                    self.advance_to_next_video(cx);
                }
                if self.current_video_state() == Some(VideoUiState::Playing) {
                    if !was_playing && self.video_controls.stage_hovered {
                        self.restart_idle_countdown(cx);
                    }
                } else {
                    self.release_video_cursor(cx);
                }
            }
            VideoEvent::Frame { image, position_ms } => {
                // A picture landed on the sampled seek's target: the drag may send the next one.
                if let Some(target) = self.video_seek_sample.get()
                    && position_ms.abs_diff(target) <= SEEK_LANDED_MS
                {
                    self.video_seek_sample.set(None);
                }
                // The spot the bar asked for is the truth until its own picture lands; the
                // player's sampled position can still be the pre-seek one.
                let ask = self
                    .video_seek_ask
                    .get()
                    .filter(|(_, at)| at.elapsed() < SEEK_TARGET_HOLD);
                if self.video_seek_ask.get().is_some() && ask.is_none() {
                    self.video_seek_ask.set(None);
                }
                let landed =
                    ask.is_some_and(|(target, _)| position_ms.abs_diff(target) <= SEEK_LANDED_MS);
                if landed {
                    self.video_seek_ask.set(None);
                }
                if let Some((target, _)) = self.video_key_seek_inflight.get()
                    && position_ms.abs_diff(target) <= SEEK_LANDED_MS
                {
                    self.video_key_seek_inflight.set(None);
                    if self.video_key_seek_pending.get() == Some(target) {
                        self.video_key_seek_pending.set(None);
                    }
                }
                let old = if let Some(view) = self.video_view(&path) {
                    if !scrubbing && (ask.is_none() || landed) {
                        view.position_ms = position_ms;
                    }
                    if view.state == VideoUiState::Starting {
                        view.state = VideoUiState::Playing;
                    }
                    // One frame back is kept alive on purpose (see `VideoView::previous`): only
                    // the frame before that is let go here.
                    let replaced = view.live.replace(image);
                    std::mem::replace(&mut view.previous, replaced)
                } else {
                    crate::media::drop_image_later(image, cx);
                    None
                };
                if let Some(old) = old {
                    crate::media::drop_image_later(old, cx);
                }
            }
            VideoEvent::Error(reason) => {
                log::info!("the video player stopped for {}: {reason}", path.display());
                self.video_failed(&path, cx);
                return false;
            }
            VideoEvent::Rate(rate) => {
                if let Some(view) = self.video_view(&path) {
                    view.rate = rate;
                }
            }
            VideoEvent::Tracks(tracks) => {
                let accepted = if let Some(view) = self.video_view(&path) {
                    // The engine's snapshot replaces the old one; a later revision never loses to
                    // an older one that arrived late.
                    if tracks.revision >= view.tracks.revision {
                        view.tracks = tracks.clone();
                        view.track_error = None;
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if accepted {
                    self.restore_track_choices(generation, &tracks);
                }
            }
            VideoEvent::TrackError { subtitle, reason } => {
                log::info!(
                    "the video engine refused a track for {}: {reason}",
                    path.display()
                );
                if subtitle && let Some(view) = self.video_view(&path) {
                    // Playback and the confirmed selection carry on: this is a notice, not a stop.
                    view.track_error = Some(reason);
                }
            }
        }
        cx.notify();
        true
    }

    /// Applies a re-open's saved audio/subtitle choices to the new host by track description;
    /// raw engine ids from the old host are never reused.
    fn restore_track_choices(&mut self, generation: u64, tracks: &VideoTrackList) {
        let mut commands = Vec::new();
        if let Some(session) = self
            .video_session
            .as_mut()
            .filter(|s| s.generation == generation)
        {
            if let Some(name) = session.restore_audio.clone()
                && let Some(track) = tracks.audio.iter().find(|t| t.name == name)
            {
                commands.push(VideoCommand::SelectAudio(track.id));
                session.restore_audio = None;
            }
            if let Some(name) = session.restore_subtitle.clone()
                && let Some(track) = tracks.subtitles.iter().find(|t| t.name == name)
            {
                commands.push(VideoCommand::SelectSubtitle(Some(track.id)));
                session.restore_subtitle = None;
            }
        }
        if let Some(player) = self.video_player() {
            for command in commands {
                player.control(command);
            }
        }
    }

    /// The pill over a video that opened at a remembered spot. It goes on its own after
    /// [`RESUME_PILL`]; a play, a seek, a frame step, a click or "Start over" takes it away
    /// sooner ([`Self::dismiss_video_resume`]).
    fn show_resume_notice(
        &mut self,
        generation: u64,
        path: &Path,
        spot: u64,
        cx: &mut Context<Self>,
    ) {
        let path = path.to_path_buf();
        let task = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(RESUME_PILL).await;
            let _ = this.update(cx, |this, cx| {
                let same = this.video_session.as_ref().is_some_and(|session| {
                    session.generation == generation && session.path == path
                });
                if !same {
                    return;
                }
                if let Some(view) = this.video_view(&path)
                    && view.resumed_from == Some(spot)
                {
                    view.resumed_from = None;
                    cx.notify();
                }
            });
        });
        if let Some(session) = self
            .video_session
            .as_mut()
            .filter(|session| session.generation == generation)
        {
            session.resume_notice = Some(task);
        }
    }

    /// Playback moved on: the "resumed at …" pill has said its part.
    fn dismiss_video_resume(&mut self, cx: &mut Context<Self>) {
        if let Some(session) = self.video_session.as_mut() {
            session.resume_notice = None;
        }
        if let Some(view) = self.current_video_mut()
            && view.resumed_from.take().is_some()
        {
            cx.notify();
        }
    }

    /// The pill's "Start over": back to 0:00, still playing.
    fn start_video_over(&mut self, cx: &mut Context<Self>) {
        self.dismiss_video_resume(cx);
        self.seek_video_to(0, cx);
        if matches!(
            self.current_video_state(),
            Some(VideoUiState::Paused | VideoUiState::Ended)
        ) && let Some(player) = self.video_player()
        {
            player.control(VideoCommand::Play);
        }
        self.touch_controls(cx);
    }

    /// The video view of the item at `path`, made from the loading body when the player's first
    /// events beat Windows' frame.
    fn video_view(&mut self, path: &Path) -> Option<&mut VideoView> {
        let preview = self.preview.as_mut().filter(|p| p.path == path)?;
        if let PreviewBody::Loading(since) = &preview.body {
            let since = *since;
            preview.body = PreviewBody::Video(VideoView::new(None, since));
        }
        match &mut preview.body {
            PreviewBody::Video(view) => Some(view),
            _ => None,
        }
    }

    /// The video the preview shows, for the controls (which act on what is on screen).
    fn current_video_mut(&mut self) -> Option<&mut VideoView> {
        match self.preview.as_mut().map(|p| &mut p.body) {
            Some(PreviewBody::Video(view)) => Some(view),
            _ => None,
        }
    }

    /// The tracks the engine reports for the video on screen (empty before the first snapshot).
    pub(crate) fn current_video_tracks(&self) -> VideoTrackList {
        match self.preview.as_ref().map(|p| &p.body) {
            Some(PreviewBody::Video(view)) => view.tracks.clone(),
            _ => VideoTrackList::default(),
        }
    }

    fn current_video_state(&self) -> Option<VideoUiState> {
        match self.preview.as_ref().map(|p| &p.body) {
            Some(PreviewBody::Video(view)) => Some(view.state),
            _ => None,
        }
    }

    /// The speed the player on screen reported, or the one a video about to open will use.
    fn current_video_rate(&self) -> f64 {
        match self.preview.as_ref().map(|p| &p.body) {
            Some(PreviewBody::Video(view)) => view.rate,
            _ => crate::prefs::video_rate(),
        }
    }

    fn video_player(&self) -> Option<&dyn VideoPlayerHandle> {
        self.video_session.as_ref()?.player.as_deref()
    }

    /// Quick Look is open on a video that has a player (not one that failed to play).
    pub(super) fn has_active_video_preview(&self) -> bool {
        self.video_session.is_some()
            && matches!(
                self.preview.as_ref().map(|p| &p.body),
                Some(PreviewBody::Video(view)) if view.state != VideoUiState::Unsupported
            )
    }

    /// Quick Look is on a video that is playing, or about to: its player is running, though it may
    /// still be opening the file or waiting for Windows' frame of it. Switching to another window
    /// leaves that Quick Look open, and playback goes on.
    pub(super) fn quick_look_is_playing_video(&self) -> bool {
        self.video_session.is_some()
            && match self.preview.as_ref().map(|p| &p.body) {
                // Windows' frame of the file isn't in yet: the player is starting behind it.
                Some(PreviewBody::Loading(_)) => true,
                Some(PreviewBody::Video(view)) => {
                    matches!(view.state, VideoUiState::Starting | VideoUiState::Playing)
                }
                _ => false,
            }
    }

    /// Playback stopped for good: the video keeps its body (and its last picture, if any) under a
    /// notice that the format can't be played here. A failure before the poster/first frame still
    /// becomes a video view, so the item never falls back to a bare icon with no explanation.
    fn video_failed(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.stop_video_session(cx);
        let Some(view) = self.video_view(path) else {
            return;
        };
        view.state = VideoUiState::Unsupported;
        view.track_error = None;
        cx.notify();
    }

    /// Play, pause, or play again from the start once the end was reached.
    pub(super) fn toggle_video_playback(&mut self, cx: &mut Context<Self>) {
        let Some(state) = self.current_video_state() else {
            return;
        };
        let commands: &[VideoCommand] = match state {
            VideoUiState::Playing => &[VideoCommand::Pause],
            VideoUiState::Paused | VideoUiState::Starting => &[VideoCommand::Play],
            VideoUiState::Ended => &[VideoCommand::Seek(0), VideoCommand::Play],
            VideoUiState::Unsupported => return,
        };
        self.dismiss_video_resume(cx);
        let mut commands = commands.to_vec();
        if let Some(view) = self.current_video_mut() {
            if state == VideoUiState::Ended {
                view.position_ms = 0;
            }
            view.state = if state == VideoUiState::Playing {
                VideoUiState::Paused
            } else {
                VideoUiState::Playing
            };
        }
        if let Some(player) = self.video_player() {
            for command in commands.drain(..) {
                player.control(command);
            }
        }
        self.touch_controls(cx);
        cx.notify();
    }

    /// Steps the picture one frame forward (`.`) or backward (`,`), pausing first. libVLC 3 has
    /// only a next-frame call, so the backward step is a seek of one frame's own duration.
    /// Returns whether Quick Look was on a video that could step.
    pub(super) fn step_video_frame(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        let Some((state, position_ms, frame_ms)) =
            self.preview.as_ref().and_then(|p| match &p.body {
                PreviewBody::Video(view) if view.state != VideoUiState::Unsupported => Some((
                    view.state,
                    view.position_ms,
                    view.meta.map_or(33, |meta| meta.frame_ms.max(1)),
                )),
                _ => None,
            })
        else {
            return false;
        };
        // The end is a still picture already and the start has no picture yet; stepping there
        // would be a seek or a no-op with no frame to show. Play is the way back.
        if !matches!(state, VideoUiState::Playing | VideoUiState::Paused) {
            return false;
        }
        self.dismiss_video_resume(cx);
        let frame_ms = u64::from(frame_ms);
        // Stepping must not ask for a spot past the end: the bar and the seek would disagree with
        // the engine, which stops on its last frame.
        let end = self
            .preview
            .as_ref()
            .and_then(|p| match &p.body {
                PreviewBody::Video(view) => Some(view.meta.map_or(u64::MAX, |m| m.duration_ms)),
                _ => None,
            })
            .unwrap_or(u64::MAX);
        let target = if forward {
            position_ms.saturating_add(frame_ms)
        } else {
            position_ms.saturating_sub(frame_ms)
        }
        .min(end);
        if let Some(view) = self.current_video_mut() {
            view.position_ms = target;
            if view.state != VideoUiState::Paused {
                view.state = VideoUiState::Paused;
            }
        }
        if let Some(player) = self.video_player() {
            if state != VideoUiState::Paused {
                player.control(VideoCommand::Pause);
            }
            if forward {
                player.control(VideoCommand::NextFrame);
            } else {
                player.control(VideoCommand::Seek(target));
            }
        }
        // The next frame lands on `target` for the forward step, and the seek's picture for the
        // backward one; until then the bar keeps the spot the key asked for.
        self.video_seek_ask
            .set(Some((target, std::time::Instant::now())));
        self.touch_controls(cx);
        cx.notify();
        true
    }

    /// Steps the speed one preset slower (`[`) or faster (`]`); at either end nothing is sent.
    pub(super) fn step_video_rate(&mut self, faster: bool, cx: &mut Context<Self>) -> bool {
        if !self.has_active_video_preview() {
            return false;
        }
        // Step from the speed last chosen, not the engine's report: a rapid second key must not
        // repeat the first preset while the engine is still answering.
        let current = crate::prefs::video_rate();
        let Some(ix) = VIDEO_RATE_PRESETS
            .iter()
            .position(|rate| (rate - current).abs() <= RATE_EPS)
            .or_else(|| {
                // An engine-corrected speed between presets: pick the nearest one to step from.
                VIDEO_RATE_PRESETS
                    .iter()
                    .enumerate()
                    .min_by(|(_, a), (_, b)| (*a - current).abs().total_cmp(&(*b - current).abs()))
                    .map(|(ix, _)| ix)
            })
        else {
            return false;
        };
        let next = if faster {
            ix.checked_add(1)
        } else {
            ix.checked_sub(1)
        };
        let Some(rate) = next.and_then(|ix| VIDEO_RATE_PRESETS.get(ix)).copied() else {
            return false;
        };
        self.set_video_rate(rate, cx);
        true
    }

    /// The video menu's loop row and `L`: keep this file playing when it ends. The next video opens
    /// with the same choice.
    pub(super) fn toggle_video_loop(&mut self, cx: &mut Context<Self>) {
        self.video_loop = !self.video_loop;
        self.touch_controls(cx);
        cx.notify();
    }

    /// Seeks the video on screen (clamped to its length, once known) and shows where it went.
    fn seek_video_to(&mut self, position_ms: u64, cx: &mut Context<Self>) {
        let Some(view) = self.current_video_mut() else {
            return;
        };
        let end = view.meta.map_or(u64::MAX, |meta| meta.duration_ms);
        let position_ms = position_ms.min(end);
        let ended = view.state == VideoUiState::Ended;
        view.position_ms = position_ms;
        if ended {
            view.state = VideoUiState::Paused;
        }
        // The bar and the picture were asked for this spot; the player's reports may still say
        // where it was before the seek, so keep the ask until a picture lands there.
        self.video_seek_ask
            .set(Some((position_ms, std::time::Instant::now())));
        // A seek that lands is the end of a drag's sampled ones: the next drag starts unsampled.
        self.video_seek_sent.set(None);
        self.video_seek_sample.set(None);
        if let Some(player) = self.video_player() {
            player.control(VideoCommand::Seek(position_ms));
        }
        self.touch_controls(cx);
        cx.notify();
    }

    /// The seek bar's thumb was dragged: the time follows it, and so does the picture, in seeks
    /// sampled every [`SEEK_SAMPLE`] since each one flushes the decoder. The player's own reports
    /// are ignored until the bar is let go ([`Self::flush_video_seek`] sends the exact spot).
    fn scrub_video_to(&mut self, position_ms: u64, cx: &mut Context<Self>) {
        let Some(view) = self.current_video_mut() else {
            return;
        };
        let end = view.meta.map_or(u64::MAX, |meta| meta.duration_ms);
        let position_ms = position_ms.min(end);
        view.position_ms = position_ms;
        // A seek flushes the decoder, so the picture follows in samples: one at most every
        // [`SEEK_SAMPLE`], and none while the last one still waits for its picture (unless the
        // wait outlasts [`SEEK_SETTLE`]). Sampling faster than the decoder would only throw away
        // pictures that were about to be shown, which is what stutters.
        let sent = self.video_seek_sent.get();
        let due = sent.is_none_or(|sent| sent.elapsed() >= SEEK_SAMPLE);
        let stalled = sent.is_some_and(|sent| sent.elapsed() >= SEEK_SETTLE);
        let clear = self.video_seek_sample.get().is_none() || stalled;
        // Only a running player can follow: one that is still opening is seeked when it reports
        // `Ready`, and a drag that got this far has no other player to talk to.
        if due
            && clear
            && self
                .video_session
                .as_ref()
                .is_some_and(|s| s.player.is_some())
        {
            self.video_seek_sent.set(Some(std::time::Instant::now()));
            self.video_seek_sample.set(Some(position_ms));
            if let Some(player) = self.video_player() {
                player.control(VideoCommand::Seek(position_ms));
            }
        }
        cx.notify();
    }

    /// ← and →: seek the video Quick Look plays by `delta_ms`, without moving the list's cursor.
    /// Returns whether the key was used.
    pub(super) fn seek_quick_look_video(&mut self, delta_ms: i64, cx: &mut Context<Self>) -> bool {
        if !self.quick_look || self.video_session.is_none() {
            return false;
        }
        self.dismiss_video_resume(cx);
        let Some(view) = self.current_video_mut() else {
            return false;
        };
        let by = delta_ms.unsigned_abs();
        let end = view.meta.map_or(u64::MAX, |meta| meta.duration_ms);
        let target = if delta_ms < 0 {
            view.position_ms.saturating_sub(by)
        } else {
            view.position_ms.saturating_add(by).min(end)
        }
        .min(end);
        let ended = view.state == VideoUiState::Ended;
        view.position_ms = target;
        if ended {
            view.state = VideoUiState::Paused;
        }
        let now = std::time::Instant::now();
        // One seek per interval, whatever the pictures do in between: a fast backward seek can
        // land between two key repeats, and reopening the gate on its frame would put the
        // command rate back at the keyboard's.
        let busy = self
            .video_key_seek_at
            .get()
            .is_some_and(|at| now.duration_since(at) < KEY_SEEK_INTERVAL);
        if busy {
            self.video_seek_ask.set(Some((target, now)));
            self.video_key_seek_pending.set(Some(target));
            self.schedule_video_key_seek_flush(cx);
        } else {
            self.video_key_seek_pending.set(None);
            self.video_key_seek_flush = None;
            self.seek_video_to(target, cx);
            self.video_key_seek_at.set(Some(now));
            self.video_key_seek_inflight.set(Some((target, now)));
        }
        self.touch_controls(cx);
        cx.notify();
        true
    }

    /// Sends the newest coalesced arrow target once the key stream has stopped, so a held key's
    /// last step is not lost.
    fn schedule_video_key_seek_flush(&mut self, cx: &mut Context<Self>) {
        self.video_key_seek_flush = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(KEY_SEEK_TRAIL).await;
            let _ = this.update(cx, super::Explorer::flush_video_key_seek);
        }));
    }

    fn flush_video_key_seek(&mut self, cx: &mut Context<Self>) {
        let Some(target) = self.video_key_seek_pending.take() else {
            return;
        };
        if self.video_seek_drag.get() || !self.quick_look || self.video_session.is_none() {
            self.video_seek_ask.set(None);
            self.video_key_seek_inflight.set(None);
            return;
        }
        let Some(view) = self.current_video_mut() else {
            self.video_seek_ask.set(None);
            self.video_key_seek_inflight.set(None);
            return;
        };
        let end = view.meta.map_or(u64::MAX, |meta| meta.duration_ms);
        let target = target.min(end);
        let ended = view.state == VideoUiState::Ended;
        view.position_ms = target;
        if ended {
            view.state = VideoUiState::Paused;
        }
        self.seek_video_to(target, cx);
        let now = std::time::Instant::now();
        self.video_key_seek_at.set(Some(now));
        self.video_key_seek_inflight.set(Some((target, now)));
        self.touch_controls(cx);
        cx.notify();
    }

    /// The volume slider: kept for the next video too, and applied to the one playing. A volume
    /// the user can hear lifts a mute: turning it up while muted is a request to hear it.
    fn set_video_volume(&mut self, volume: f32, cx: &mut Context<Self>) {
        crate::prefs::set_video_volume(volume);
        let volume = crate::prefs::video_volume();
        let unmute = volume > 0. && crate::prefs::video_muted();
        if unmute {
            crate::prefs::set_video_muted(false);
        }
        if let Some(player) = self.video_player() {
            player.control(VideoCommand::SetVolume(volume));
            if unmute {
                player.control(VideoCommand::SetMuted(false));
            }
        }
        cx.notify();
    }

    /// M, or a click on the speaker: silencing remembers the volume to come back to, and from
    /// silence (a mute, or a volume dragged to 0) the speaker restores that volume and unmutes
    /// (`set_video_volume` lifts the mute, after the volume it restores is heard).
    pub(super) fn toggle_video_mute(&mut self, cx: &mut Context<Self>) {
        let muted = crate::prefs::video_muted();
        let volume = crate::prefs::video_volume();
        if muted || volume == 0. {
            self.set_video_volume(crate::prefs::video_last_nonzero(), cx);
        } else {
            crate::prefs::set_video_last_nonzero(volume);
            crate::prefs::set_video_muted(true);
            if let Some(player) = self.video_player() {
                player.control(VideoCommand::SetMuted(true));
            }
        }
        self.touch_controls(cx);
        cx.notify();
    }

    /// The pointer came onto or left the speaker: a moment on it opens the volume panel above,
    /// a moment away from both closes it.
    fn volume_icon_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.video_controls.volume.icon_hovered = hovered;
        if hovered {
            self.release_video_cursor(cx);
            self.video_controls.volume.close_task = None;
            self.video_controls.volume.fade_task = None;
            if self.video_controls.volume.closing {
                self.video_controls.volume.closing = false;
                self.video_controls.volume.open = true;
                cx.notify();
            } else if !self.video_controls.volume.open
                && self.video_controls.volume.open_task.is_none()
            {
                self.video_controls.volume.open_task = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(VOLUME_OPEN_DELAY).await;
                    let _ = this.update(cx, |this, cx| {
                        let volume = &mut this.video_controls.volume;
                        volume.open_task = None;
                        if volume.icon_hovered && !volume.open {
                            volume.open = true;
                            cx.notify();
                        }
                    });
                }));
            }
        } else {
            self.video_controls.volume.open_task = None;
            self.schedule_volume_close(cx);
        }
    }

    /// The pointer came onto or left the panel: on it the close waits, off it the countdown runs.
    fn volume_panel_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.video_controls.volume.panel_hovered = hovered;
        if hovered {
            self.release_video_cursor(cx);
            self.video_controls.volume.close_task = None;
            if self.video_controls.volume.closing {
                self.video_controls.volume.closing = false;
                self.video_controls.volume.open = true;
                cx.notify();
            }
        } else {
            self.schedule_volume_close(cx);
        }
    }

    /// The close countdown starts unless the pointer is on the speaker or the panel, or the
    /// slider is being held: a drag never closes the panel.
    fn schedule_volume_close(&mut self, cx: &mut Context<Self>) {
        let drag = self.video_volume_drag.get();
        let volume = &mut self.video_controls.volume;
        if volume.icon_hovered || volume.panel_hovered || drag || !volume.open {
            return;
        }
        volume.close_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(VOLUME_CLOSE_DELAY).await;
            let _ = this.update(cx, Self::begin_closing_volume_panel);
        }));
    }

    /// The countdown ran out and nothing keeps the panel: it fades, or goes at once when motion
    /// is off. While it fades the panel is a ghost that ignores the pointer.
    fn begin_closing_volume_panel(&mut self, cx: &mut Context<Self>) {
        let drag = self.video_volume_drag.get();
        self.video_controls.volume.close_task = None;
        if self.video_controls.volume.icon_hovered
            || self.video_controls.volume.panel_hovered
            || drag
            || !self.video_controls.volume.open
        {
            return;
        }
        self.video_controls.volume.open = false;
        if !crate::motion::enabled() {
            self.video_controls.volume.closing = false;
            // The panel kept the bar alive; now the pointer (wherever it is) decides again.
            self.restart_idle_countdown(cx);
            cx.notify();
            return;
        }
        self.video_controls.volume.closing = true;
        cx.notify();
        self.video_controls.volume.fade_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(crate::motion::EXIT).await;
            let _ = this.update(cx, |this, cx| {
                if this.video_controls.volume.closing {
                    this.video_controls.volume.closing = false;
                    this.restart_idle_countdown(cx);
                    cx.notify();
                }
            });
        }));
    }

    /// The volume slider was let go of: the controls stay a moment, and the panel closes after
    /// its countdown when the pointer is elsewhere.
    fn volume_slider_released(&mut self, cx: &mut Context<Self>) {
        self.touch_controls(cx);
        self.schedule_volume_close(cx);
    }

    /// The wheel over the speaker or the panel: one notch is one [`crate::prefs::VOLUME_STEP`],
    /// up for louder. Pixel wheels send fractions, kept until they make a whole notch.
    fn volume_wheel(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let notches = match event.delta {
            ScrollDelta::Lines(delta) => delta.y,
            ScrollDelta::Pixels(delta) => f32::from(delta.y) / 48.,
        };
        self.video_controls.volume.wheel += notches;
        let whole = self.video_controls.volume.wheel.trunc();
        if whole != 0. {
            self.video_controls.volume.wheel -= whole;
            let step = whole.clamp(-20., 20.) * crate::prefs::VOLUME_STEP;
            let volume = (crate::prefs::video_volume() + step).clamp(0., 1.);
            self.set_video_volume(volume, cx);
        }
        self.touch_controls(cx);
        cx.stop_propagation();
    }

    /// The wheel over the picture: the volume, a notch a step, with the percentage over the
    /// picture for a moment. The most common gesture on a video, and it must never scroll the list
    /// under the card. A pixel wheel's fractions add up until they make a whole notch.
    fn video_stage_wheel(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        let notches = match event.delta {
            ScrollDelta::Lines(delta) => delta.y,
            ScrollDelta::Pixels(delta) => f32::from(delta.y) / 48.,
        };
        self.video_controls.stage_wheel += notches;
        let whole = self.video_controls.stage_wheel.trunc();
        if whole != 0. {
            self.video_controls.stage_wheel -= whole;
            let step = whole.clamp(-20., 20.) * crate::prefs::VOLUME_STEP;
            let volume = (crate::prefs::video_volume() + step).clamp(0., 1.);
            self.set_video_volume(volume, cx);
            self.show_volume_osd(cx);
            self.touch_controls(cx);
        }
        cx.stop_propagation();
    }

    /// The percentage pill over the picture: every notch replaces it, and it goes after
    /// [`VOLUME_OSD`].
    fn show_volume_osd(&mut self, cx: &mut Context<Self>) {
        self.video_controls.volume_osd = Some(crate::prefs::video_volume());
        self.video_controls.volume_osd_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(VOLUME_OSD).await;
            let _ = this.update(cx, |this, cx| {
                this.video_controls.volume_osd_task = None;
                if this.video_controls.volume_osd.take().is_some() {
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// The percentage the wheel put the volume at, over the middle of the picture for a moment.
    /// It lets the wheel through (another notch must reach the stage) but a click only puts the
    /// pill away, never plays or pauses.
    fn volume_osd(volume: f32, cx: &mut Context<Self>) -> AnyElement {
        let percent = (volume * 100.).round() as i32;
        let (icon, _) = volume_icon();
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .id("ql-video-volume-osd")
                    .debug_selector(|| "ql-video-volume-osd".into())
                    .a11y_text(move || {
                        t!("preview.video_volume_pct", percent = percent).into_owned()
                    })
                    .block_mouse_except_scroll()
                    .h(theme::h_ctl() + theme::s_4())
                    .px(theme::s_12())
                    .flex()
                    .items_center()
                    .gap(theme::s_6())
                    .rounded(theme::R_FULL)
                    .bg(theme::overlay())
                    .shadow(theme::elev_float())
                    .text_size(theme::fs_12())
                    .text_color(theme::text())
                    .child(
                        gpui::svg()
                            .path(icon.path())
                            .size(theme::icon())
                            .text_color(theme::text_muted()),
                    )
                    .child(format!("{percent}%"))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.hide_volume_osd(cx);
                        cx.stop_propagation();
                    })),
            )
            .into_any_element()
    }

    /// Puts the percentage pill away now (a click on it, or the next notch's timer).
    fn hide_volume_osd(&mut self, cx: &mut Context<Self>) {
        self.video_controls.volume_osd_task = None;
        if self.video_controls.volume_osd.take().is_some() {
            cx.notify();
        }
    }

    /// The speed menu chose `rate`: kept for the next video and sent to the one playing, which
    /// reports the speed it settled on back (the chip and the check wait for that).
    fn set_video_rate(&mut self, rate: f64, cx: &mut Context<Self>) {
        crate::prefs::set_video_rate(rate);
        let rate = crate::prefs::video_rate();
        if let Some(player) = self.video_player() {
            player.control(VideoCommand::SetRate(rate));
        }
        // A speed chosen while the host is still opening the file is sent at `Ready` instead.
        if let Some(session) = self.video_session.as_mut().filter(|s| s.player.is_some()) {
            session.rate = rate;
        }
        self.close_video_rate_menu(cx);
        self.touch_controls(cx);
    }

    /// The menu chose an audio track: sent to the player, whose own snapshot is what the check
    /// mark follows. A rejected selection keeps the picture and sound as they are. The track's
    /// description is remembered so a same-media re-open can pick it again on the new host.
    fn select_video_audio(&mut self, id: i64, cx: &mut Context<Self>) {
        let name = self
            .current_video_tracks()
            .audio
            .iter()
            .find(|track| track.id == id)
            .map(|track| track.name.clone());
        if let Some(session) = self.video_session.as_mut() {
            session.audio_pick = name;
            session.restore_audio = None;
        }
        if let Some(player) = self.video_player() {
            player.control(VideoCommand::SelectAudio(id));
        }
        self.close_video_rate_menu(cx);
        self.touch_controls(cx);
    }

    /// The menu chose a subtitle track, or "Off" (`None`); remembered by description for a
    /// same-media re-open.
    fn select_video_subtitle(&mut self, id: Option<i64>, cx: &mut Context<Self>) {
        let pick = match id {
            None => Some(SubtitlePick::Off),
            Some(id) => self
                .current_video_tracks()
                .subtitles
                .iter()
                .find(|track| track.id == id)
                .map(|track| SubtitlePick::Track(track.name.clone())),
        };
        if let Some(session) = self.video_session.as_mut() {
            session.subtitle_pick = pick;
            session.restore_subtitle = None;
        }
        if let Some(player) = self.video_player() {
            player.control(VideoCommand::SelectSubtitle(id));
        }
        if let Some(view) = self.current_video_mut() {
            // The engine confirms through `Tracks`; this only clears a stale notice.
            view.track_error = None;
        }
        self.close_video_rate_menu(cx);
        self.touch_controls(cx);
    }

    /// "Load subtitle…": Windows' file picker on a background thread, then the player attaches
    /// what came back. Cancelling changes nothing; a file the engine refuses keeps the picture,
    /// the sound and the subtitle that was showing, and says so over the picture.
    fn load_video_subtitle(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(session) = self
            .video_session
            .as_mut()
            .filter(|s| s.player.is_some() && s.subtitle_picker.is_none())
        else {
            return;
        };
        session.next_picker_request += 1;
        let scope = SubtitlePicker {
            generation: session.generation,
            path: session.path.clone(),
            request: session.next_picker_request,
        };
        session.subtitle_picker = Some(scope.clone());
        let request = crate::shell::PickRequest {
            title: t!("preview.video_subtitle_load").into_owned(),
            filter_name: t!("preview.video_subtitle_files").into_owned(),
            patterns: "*.srt;*.ass;*.ssa".to_owned(),
            folder: scope.path.parent().map(Path::to_path_buf),
            target: crate::shell::PickTarget::SingleFile,
        };
        // Dismiss this menu before the native dialog deactivates its owner. Completion must not
        // dismiss a menu opened later, or restore focus to a replaced session.
        self.close_video_rate_menu(cx);
        let shell = Arc::clone(&self.services.shell);
        let owner = Self::owner_from(window);
        let (tx, rx) = flume::bounded(1);
        if let Err(error) = std::thread::Builder::new()
            .name("ql-video-pick-subtitle".into())
            .spawn(move || {
                let _ = tx.send(shell.pick_file(&request, owner));
            })
        {
            self.finish_video_subtitle_picker(&scope, Err(error.to_string()), cx);
            return;
        }
        cx.spawn(async move |this, cx| {
            let picked = match rx.recv_async().await {
                Ok(result) => result.map_err(|error| error.to_string()),
                Err(error) => Err(error.to_string()),
            };
            // A weak owner is intentional: releasing the tab also releases its picker scope.
            let _ = this.update(cx, |this, cx| {
                this.finish_video_subtitle_picker(&scope, picked, cx);
            });
        })
        .detach();
    }

    fn finish_video_subtitle_picker(
        &mut self,
        scope: &SubtitlePicker,
        picked: Result<Vec<PathBuf>, String>,
        cx: &mut Context<Self>,
    ) {
        #[cfg(test)]
        {
            self.video_controls.picker_completions += 1;
        }
        let Some(session) = self.video_session.as_mut().filter(|session| {
            session.generation == scope.generation
                && session.path == scope.path
                && session.subtitle_picker.as_ref() == Some(scope)
        }) else {
            return;
        };
        session.subtitle_picker = None;
        match picked {
            Ok(paths) => {
                if let Some(subtitle) = paths.into_iter().next() {
                    // The attach selects the file; remembered so a re-open re-attaches it, and any
                    // earlier explicit choice is superseded.
                    session.attached_subtitles.push(subtitle.clone());
                    session.subtitle_pick = None;
                    session.restore_subtitle = None;
                    if let Some(player) = session.player.as_ref() {
                        player.control(VideoCommand::AttachSubtitle(subtitle));
                    }
                }
            }
            Err(reason) => {
                log::info!(
                    "the subtitle picker failed for {}: {reason}",
                    scope.path.display()
                );
                if let Some(view) = self.video_view(&scope.path) {
                    view.track_error = Some(reason);
                }
            }
        }
        cx.notify();
    }

    pub(super) fn video_subtitle_picker_active(&self) -> bool {
        self.quick_look
            && self.video_session.as_ref().is_some_and(|session| {
                session.subtitle_picker.as_ref().is_some_and(|scope| {
                    scope.generation == session.generation
                        && scope.path == session.path
                        && self
                            .preview
                            .as_ref()
                            .is_some_and(|preview| preview.path == scope.path)
                })
            })
    }

    /// Opens the video menu at `position`: a right-click on the picture, or the speed, subtitle or
    /// audio chip.
    fn open_video_rate_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.quick_look {
            return;
        }
        let Some(PreviewBody::Video(view)) = self.preview.as_ref().map(|p| &p.body) else {
            return;
        };
        // Nothing to play: no speeds to choose either.
        if view.state == VideoUiState::Unsupported {
            return;
        }
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.video_controls.menu = Some(RateMenu {
            position,
            popup: crate::popup::Single::new(),
            focus,
            owner: window.window_handle(),
            highlighted: None,
            scroll: gpui::ScrollHandle::new(),
        });
        self.touch_controls(cx);
        cx.notify();
    }

    /// Closes the speed menu; whether it was open. The controls then go a moment after the pointer
    /// leaves the card, as before the menu kept them.
    pub(super) fn close_video_rate_menu(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(menu) = self.video_controls.menu.take() else {
            return false;
        };
        let focus = self.list_focus.clone();
        let menu_focus = menu.focus.clone();
        gpui::App::defer(cx, move |cx| {
            let _ = menu.owner.update(cx, |_, window, cx| {
                if menu_focus.is_focused(window) {
                    window.focus(&focus, cx);
                }
            });
        });
        if self.video_controls.hovered {
            self.restart_idle_countdown(cx);
        } else {
            self.start_hide_countdown(cx);
        }
        cx.notify();
        true
    }

    /// Right-click on Quick Look's picture: the menu offers to copy the picture itself.
    fn open_image_copy_menu(
        &mut self,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.quick_look
            || !matches!(
                self.preview.as_ref().map(|preview| &preview.body),
                Some(PreviewBody::Image { .. })
            )
        {
            return;
        }
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        self.image_menu = Some(ImageCopyMenu {
            position,
            popup: crate::popup::Single::new(),
            focus,
            owner: window.window_handle(),
        });
        cx.notify();
    }

    /// Closes the picture menu; whether it was open.
    pub(super) fn close_image_copy_menu(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(menu) = self.image_menu.take() else {
            return false;
        };
        let focus = self.list_focus.clone();
        let menu_focus = menu.focus.clone();
        gpui::App::defer(cx, move |cx| {
            let _ = menu.owner.update(cx, |_, window, cx| {
                if menu_focus.is_focused(window) {
                    window.focus(&focus, cx);
                }
            });
        });
        cx.notify();
        true
    }

    /// Copies the picture on Quick Look's stage: its decoded preview pixels, turned as shown,
    /// encoded to PNG on a background thread and put on the clipboard as an image. The platform
    /// writer also puts the CF_DIB that Excel pastes from on the clipboard.
    fn copy_look_image(&mut self, cx: &mut Context<Self>) {
        let Some(PreviewBody::Image { image, .. }) = self.preview.as_ref().map(|p| &p.body) else {
            return;
        };
        let Some(bgra) = image.as_bytes(0) else {
            return;
        };
        let size = image.size(0);
        let (Ok(width), Ok(height)) = (u32::try_from(size.width.0), u32::try_from(size.height.0))
        else {
            return;
        };
        let bgra = bgra.to_vec();
        cx.spawn(async move |_this, cx| {
            let png = cx
                .background_spawn(async move { crate::media::bgra_to_png(&bgra, width, height) })
                .await;
            let Some(png) = png else {
                return;
            };
            cx.update(|cx| {
                cx.write_to_clipboard(gpui::ClipboardItem::new_image(&gpui::Image::from_bytes(
                    gpui::ImageFormat::Png,
                    png,
                )));
            });
        })
        .detach();
    }
    /// The seek bar was let go of: send where it was let go. While it is dragged, the picture and
    /// the time follow the thumb (in sampled seeks), and the release lands on the exact spot.
    pub(super) fn flush_video_seek(&mut self, cx: &mut Context<Self>) {
        if self.video_seek_drag.get() {
            return;
        }
        // A release supersedes a held arrow's pending sample.
        self.video_key_seek_pending.set(None);
        self.video_key_seek_inflight.set(None);
        self.video_key_seek_at.set(None);
        self.video_key_seek_flush = None;
        self.video_seek_sent.set(None);
        self.video_seek_sample.set(None);
        if let Some(position_ms) = self.video_seek_target.take() {
            self.seek_video_to(position_ms, cx);
        }
    }

    #[cfg(test)]
    pub(crate) fn load_video_subtitle_for_test(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.load_video_subtitle(window, cx);
    }

    #[cfg(test)]
    pub(crate) fn video_picker_active_for_test(&self) -> bool {
        self.video_subtitle_picker_active()
    }

    #[cfg(test)]
    pub(crate) fn reopen_video_for_test(&mut self, cx: &mut Context<Self>) -> u64 {
        let session = self.video_session.as_ref().expect("video session");
        let generation = session.generation;
        let path = session.path.clone();
        self.stop_video_session(cx);
        self.start_video_session(path, None, None, cx);
        generation
    }

    #[cfg(test)]
    pub(crate) fn refresh_video_frame_size_for_test(&mut self, cx: &mut Context<Self>) {
        self.refresh_video_frame_size(cx);
    }

    /// A viewport change in a test: schedule the settle timer the way `before_render` does.
    #[cfg(test)]
    pub(crate) fn schedule_video_resize_for_test(&mut self, cx: &mut Context<Self>) {
        self.schedule_video_frame_size_refresh(cx);
    }

    #[cfg(test)]
    pub(crate) fn video_frame_size_for_test(&self) -> (u32, u32) {
        self.video_frame_size()
    }

    #[cfg(test)]
    pub(crate) fn video_resize_pending_for_test(&self) -> bool {
        self.video_resize_task.is_some()
    }

    #[cfg(test)]
    pub(crate) fn video_open_box_for_test(&self) -> Option<(u32, u32)> {
        self.video_session.as_ref().map(|session| session.open_box)
    }

    #[cfg(test)]
    pub(crate) fn video_click_pending_for_test(&self) -> bool {
        self.video_click.is_some()
    }

    #[cfg(test)]
    pub(crate) fn video_event_for_test(
        &mut self,
        generation: u64,
        event: VideoEvent,
        cx: &mut Context<Self>,
    ) -> bool {
        self.handle_video_event(generation, event, cx)
    }

    #[cfg(test)]
    pub(crate) fn video_menu_scroll_for_test(
        &self,
    ) -> Option<(usize, Option<usize>, Point<Pixels>)> {
        let menu = self.video_controls.menu.as_ref()?;
        Some((
            self.video_menu_rows().len(),
            menu.highlighted,
            menu.scroll.offset(),
        ))
    }

    /// Tests: the player for the item on screen has started, so commands reach it.
    #[cfg(test)]
    pub(crate) fn video_player_ready_for_test(&self) -> bool {
        self.video_session
            .as_ref()
            .is_some_and(|session| session.player.is_some())
    }

    /// Tests: show `entry` as loading since `since`, and drop any load in flight.
    #[cfg(test)]
    pub(crate) fn show_loading_for_test(
        &mut self,
        path: PathBuf,
        entry: Entry,
        since: std::time::Instant,
        cx: &mut Context<Self>,
    ) {
        self.preview_gen += 1;
        self.preview_task = None;
        self.preview = Some(Preview {
            path,
            entry,
            body: PreviewBody::Loading(since),
        });
        cx.notify();
    }

    /// Tests: the preview pane's scroll position and how far it can scroll each way.
    #[cfg(test)]
    pub(crate) fn preview_scroll_for_test(&self) -> (Point<Pixels>, Point<Pixels>) {
        (
            self.preview_scroll.offset(),
            self.preview_scroll.max_offset(),
        )
    }

    /// Tests: the Info list's rows (label, value) for the item on screen.
    #[cfg(test)]
    pub(crate) fn preview_info_for_test(&self) -> Vec<(String, String)> {
        self.preview
            .as_ref()
            .map_or_default(|p| self.preview_details(p))
    }

    /// Tests: image zoom (whether actual size is shown, its scale), the image's pan, and the
    /// image area's size.
    #[cfg(test)]
    pub(crate) fn image_zoom_for_test(&self) -> (bool, f32, Point<Pixels>, gpui::Size<Pixels>) {
        (
            self.zoom.on,
            self.zoom.scale,
            self.zoom.pan,
            self.zoom.view.get().size,
        )
    }

    /// Tests: the picture menu is open (right-click on a Quick Look image).
    #[cfg(test)]
    pub(crate) const fn image_copy_menu_open_for_test(&self) -> bool {
        self.image_menu.is_some()
    }

    /// Tests: the sharp window of a zoomed drawing — the whole-sheet bitmap size and the window
    /// inside it, in its pixels.
    #[cfg(test)]
    pub(crate) fn cad_crop_for_test(&self) -> Option<((u32, u32), [u32; 4])> {
        self.zoom
            .cad_crop
            .as_ref()
            .map(|crop| (crop.request.base, crop.request.window))
    }

    /// Tests: the PDF's quarter turns, or 0 when something else is previewed.
    #[cfg(test)]
    pub(crate) fn pdf_rotate_for_test(&self) -> u8 {
        match self.preview.as_ref().map(|p| &p.body) {
            Some(PreviewBody::Pdf(view)) => view.rotate,
            _ => 0,
        }
    }

    /// Tests: Quick Look's details line for the item on screen.
    #[cfg(test)]
    pub(crate) fn look_meta_for_test(&self) -> String {
        self.preview
            .as_ref()
            .map_or_default(|preview| self.look_meta(preview))
    }

    /// Quick Look's plain card for the window (what anything but a portrait video gets) and the
    /// least width a portrait card has, for the tests that check the card's shape.
    #[cfg(test)]
    pub(crate) fn look_card_for_test(&self) -> (gpui::Size<Pixels>, Pixels) {
        (look_card(self.screen.0), look_hints_min_w())
    }

    /// Tests: the controls bar's fixed size, to check it against what was drawn.
    #[cfg(test)]
    pub(crate) fn video_controls_size_for_test() -> gpui::Size<Pixels> {
        video_controls_size()
    }

    /// Tests: the speed menu's rows (speed, whether checked), or `None` while it is closed.
    #[cfg(test)]
    pub(crate) fn video_rate_menu_rows_for_test(&self) -> Option<Vec<(f64, bool)>> {
        self.video_controls.menu.as_ref()?;
        let rate = self.current_video_rate();
        Some(
            VIDEO_RATE_PRESETS
                .into_iter()
                .map(|preset| (preset, (rate - preset).abs() < RATE_EPS))
                .collect(),
        )
    }

    /// Tests: the text the speed chip draws for the video on screen.
    #[cfg(test)]
    pub(crate) fn video_rate_chip_text_for_test(&self) -> String {
        format_rate(self.current_video_rate())
    }

    pub(super) fn handle_preview_created(
        &mut self,
        generation: u64,
        created: std::time::SystemTime,
        cx: &mut Context<Self>,
    ) {
        if generation != self.preview_gen {
            return;
        }
        if let Some(preview) = self.preview.as_mut() {
            preview.entry.created = Some(created);
            cx.notify();
        }
    }

    /// Space: the external preview program when that setting is set (it toggles its own preview,
    /// so Space again closes it, as QuickLook does), otherwise Arke's Quick Look. The setting is a
    /// command line, or a line for a named pipe with a command line as its fallback
    /// (`external.rs`). When neither works (exe gone, a pipe that isn't there and no fallback, a
    /// setting it can't read), Arke's Quick Look opens instead.
    pub(super) fn space_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let program = crate::external::Preview::parse(
            &crate::settings::SettingsStore::global(cx)
                .read(cx)
                .settings
                .external_preview,
        );
        // Servers (SFTP, WebDAV) are Arke's own; another program can't read them.
        let item = (program.is_some() && !self.quick_look)
            .then(|| self.item_target(true))
            .flatten()
            .filter(|(path, _)| !arke_core::remote::is_remote(path));
        let (Some(program), Some((item, _))) = (program, item) else {
            self.toggle_quick_look(window, cx);
            return;
        };
        let program = match program {
            Ok(program) => program,
            Err(err) => {
                log::info!("the external preview program setting can't be used, Quick Look: {err}");
                self.toggle_quick_look(window, cx);
                return;
            }
        };
        let shell = Arc::clone(&self.services.shell);
        let (tx, rx) = flume::bounded(1);
        spawn_thread("external-preview", move || {
            let _ = tx.send(program.open(&*shell, &item));
        });
        cx.spawn(async move |this, cx| {
            let Ok(Err(err)) = rx.recv_async().await else {
                return;
            };
            log::info!("the external preview program did not start, Quick Look: {err}");
            let _ = this.update(cx, |this, cx| {
                if !this.quick_look {
                    this.toggle_quick_look_now(cx);
                }
            });
        })
        .detach();
    }

    /// Space: toggle Quick Look. Closing fades the card out; the item (and zoom) stay until the
    /// fade is over so the ghost doesn't change under it. Unsaved text asks before it is thrown
    /// away.
    pub(super) fn toggle_quick_look(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.quick_look && self.text_has_unsaved() {
            self.ask(
                t!("preview.unsaved_title").into_owned(),
                t!("preview.unsaved_body").into_owned(),
                t!("preview.discard").into_owned(),
                true,
                super::confirm::ConfirmAction::DiscardTextEdit,
                window,
                cx,
            );
            return;
        }
        self.toggle_quick_look_now(cx);
    }

    /// [`Self::toggle_quick_look`] without the unsaved-text question.
    pub(super) fn toggle_quick_look_now(&mut self, cx: &mut Context<Self>) {
        self.quick_look = !self.quick_look;
        if !self.quick_look {
            // The card is going: its picture menu goes with it.
            self.close_image_copy_menu(cx);
        }
        // The card is gone: a rename in its title has no box to be drawn in anymore.
        if !self.quick_look && self.renaming.as_ref().is_some_and(|r| r.look) {
            self.renaming = None;
        }
        if !self.quick_look {
            self.look_rename_pending = None;
            // A shelf item's turn ends with the card: the list's item takes over again.
            self.look_shelf = None;
        }
        // Playback starts and stops here, ahead of the fade: closing silences the audio at once and
        // the last frame stays for the ghost to fade with.
        self.sync_video_session(cx);
        if self.quick_look {
            self.closing_quick_look = None;
        } else {
            crate::motion::Leaving::start(self, (), |this| &mut this.closing_quick_look, cx);
            if self.closing_quick_look.is_some() {
                cx.spawn(async move |this, cx| {
                    cx.background_executor()
                        .timer(crate::motion::EXIT + std::time::Duration::from_millis(40))
                        .await;
                    let _ = this.update(cx, |this, cx| {
                        if !this.quick_look {
                            this.after_quick_look(cx);
                        }
                    });
                })
                .detach();
            } else {
                self.after_quick_look(cx);
            }
        }
        cx.notify();
    }

    /// Quick Look is closed (and done fading): back to normal zoom, and drop the item unless the
    /// preview pane shows it. A mode it was in ends here too; a fullscreen window is left after
    /// the fade, where a render has the window ([`Self::before_render`]).
    fn after_quick_look(&mut self, cx: &mut Context<Self>) {
        self.video_controls.hovered = false;
        self.video_controls.bar_hovered = false;
        self.video_controls.stage_hovered = false;
        self.release_video_cursor(cx);
        if self.look_mode.immersive() {
            let was_fullscreen = matches!(self.look_mode, LookMode::Fullscreen { .. });
            self.look_mode = LookMode::Normal;
            self.look_exit_pending = was_fullscreen;
            cx.notify();
        }
        self.reset_zoom(cx);
        self.zoom.doc = DOC_ZOOM_NORMAL;
        self.zoom.wheel = 0.;
        if !self.preview_pane {
            self.set_preview(None, cx);
            return;
        }
        // The pane keeps the still (Windows' frame, else the last one played) and the details the
        // player reported; only the frame being played goes.
        if let Some(PreviewBody::Video(view)) = self.preview.as_mut().map(|p| &mut p.body) {
            match view.live.take() {
                Some(last) if view.poster.is_none() => view.poster = Some(last),
                Some(last) => crate::media::drop_image_later(last, cx),
                None => {}
            }
        }
    }

    /// Closes Quick Look if it's open (navigation, window deactivation while no video plays,
    /// nothing left to show).
    pub(super) fn close_quick_look(&mut self, cx: &mut Context<Self>) {
        if self.quick_look {
            // Unsaved text keeps the card up: the notice says how to save or leave.
            if self.text_has_unsaved() {
                self.notice = Some(t!("preview.save_first").into_owned());
                cx.notify();
                return;
            }
            self.toggle_quick_look_now(cx);
        }
    }

    /// Drops a rename in Quick Look's title without committing it, giving the keyboard back to the
    /// list: for closing the card, opening the item and moving to another one, which leave the box
    /// no place to be.
    fn end_look_rename(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.renaming.as_ref().is_some_and(|r| r.look) {
            self.renaming = None;
            window.focus(&self.list_focus, cx);
            cx.notify();
            true
        } else {
            false
        }
    }

    /// T or the theater button: the card takes the whole window, or gives it back. From
    /// fullscreen it comes back to the window, still filled.
    pub(super) fn toggle_look_theater(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.quick_look {
            return;
        }
        self.look_mode = match self.look_mode {
            LookMode::Normal => LookMode::Theater,
            LookMode::Theater => LookMode::Normal,
            LookMode::Fullscreen { .. } => {
                if window.is_fullscreen() {
                    window.toggle_fullscreen();
                }
                LookMode::Theater
            }
        };
        self.screen = (window.viewport_size(), window.scale_factor());
        self.refresh_video_frame_size(cx);
        self.video_controls.bar_hovered = false;
        self.touch_controls(cx);
        cx.notify();
    }

    /// F, F11 or the fullscreen button: the window goes fullscreen over the card, and back to
    /// the mode it came from (normal or theater). The window's own state says which way; a
    /// fullscreen left behind by another tab's preview is only ever left.
    pub(super) fn toggle_look_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.quick_look {
            return;
        }
        match self.look_mode {
            LookMode::Fullscreen { from_theater } => {
                if window.is_fullscreen() {
                    window.toggle_fullscreen();
                }
                self.look_mode = if from_theater {
                    LookMode::Theater
                } else {
                    LookMode::Normal
                };
            }
            mode => {
                if !window.is_fullscreen() {
                    window.toggle_fullscreen();
                }
                self.look_mode = LookMode::Fullscreen {
                    from_theater: mode == LookMode::Theater,
                };
            }
        }
        self.screen = (window.viewport_size(), window.scale_factor());
        self.refresh_video_frame_size(cx);
        // The bar under the pointer before the mode change is not the bar after it: let the
        // fullscreen controls start their own countdown instead of waiting on a stale hover.
        self.video_controls.bar_hovered = false;
        self.touch_controls(cx);
        cx.notify();
    }

    /// F11, from the pane, its title row or anywhere else in the Explorer context: fullscreen
    /// for a video's Quick Look, or out of a fullscreen left behind by another tab's preview.
    pub(super) fn on_toggle_look_fullscreen_action(
        &mut self,
        _: &super::ToggleLookFullscreen,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.quick_look
            && (self.has_active_video_preview()
                || matches!(self.look_mode, LookMode::Fullscreen { .. }))
        {
            self.toggle_look_fullscreen(window, cx);
        } else if window.is_fullscreen() {
            window.toggle_fullscreen();
        }
    }

    /// Esc in an immersive mode: out of fullscreen to where it started, out of theater to the
    /// normal card. False at the normal card (Esc goes on to close Quick Look).
    pub(super) fn unwind_look_mode(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let unwound = self.unwind_look_mode_inner(window, cx);
        if unwound {
            self.screen = (window.viewport_size(), window.scale_factor());
            self.refresh_video_frame_size(cx);
            self.release_video_cursor(cx);
        }
        unwound
    }

    fn unwind_look_mode_inner(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match self.look_mode {
            _ if !self.quick_look => false,
            LookMode::Fullscreen { from_theater } => {
                if window.is_fullscreen() {
                    window.toggle_fullscreen();
                }
                self.look_mode = if from_theater {
                    LookMode::Theater
                } else {
                    LookMode::Normal
                };
                self.video_controls.bar_hovered = false;
                self.touch_controls(cx);
                cx.notify();
                true
            }
            LookMode::Theater => {
                self.look_mode = LookMode::Normal;
                cx.notify();
                true
            }
            LookMode::Normal => false,
        }
    }

    // ───────────────────────── PDF pages ─────────────────────────

    /// Box (device pixels) a PDF page is rendered for: Quick Look's page area, or the pane's
    /// page frame.
    pub(super) fn pdf_target(&self) -> (u32, u32) {
        let scale = self.screen.1;
        let area = if self.quick_look {
            self.look_pdf_box(scale)
        } else {
            let w = self.pane_frame_w();
            gpui::size(w, self.pdf_frame_h(w))
        };
        let device = |v: Pixels| (f32::from(v) * scale).round().max(1.) as u32;
        (device(area.width), device(area.height))
    }

    /// Width of the pane's preview frame (the pane minus its padding).
    fn pane_frame_w(&self) -> Pixels {
        (self.preview_w() - theme::s_16() * 2.).max(px(1.))
    }

    /// Width of the side preview this pane draws into: its own, or the split tab's shared one.
    fn preview_w(&self) -> Pixels {
        match self.pane.preview_host {
            Some(shared) if self.hosts_shared_preview() => shared.width,
            _ => self.fit.preview_w,
        }
    }

    /// Split tab: the tab's shared preview shows this pane's item. A column view showing its
    /// own last column keeps the item there instead, so it isn't drawn twice.
    pub(super) fn hosts_shared_preview(&self) -> bool {
        self.pane.preview_host.is_some() && !self.preview_shown()
    }

    /// Takes the workspace's layout info for this pane. A side that stops being the shared
    /// preview's host drops its preview and any read still on the way, so a late result from
    /// the side left behind can't land anywhere and its images leave the GPU.
    pub(crate) fn set_pane_info(&mut self, info: super::PaneInfo, cx: &mut Context<Self>) {
        if self.pane == info {
            return;
        }
        let lost_host = self.pane.preview_host.is_some() && info.preview_host.is_none();
        self.pane = info;
        if lost_host && !self.quick_look && !self.preview_shown() {
            self.preview_gen += 1;
            self.preview_task = None;
            self.set_preview(None, cx);
        }
    }

    /// Height of the pane's frame for a PDF: page-shaped, but leaving room for the details below.
    fn pdf_frame_h(&self, width: Pixels) -> Pixels {
        (width * PDF_FRAME_RATIO).min(self.screen.0.height * 0.55)
    }

    /// Pixel size of what the body draws as one picture (images, SVG, video thumbnails, a
    /// single-page PDF); `None` for everything else, which fills its frame.
    const fn content_size(body: &PreviewBody) -> Option<(u32, u32)> {
        match body {
            PreviewBody::Image { width, height, .. } => Some((*width, *height)),
            PreviewBody::Pdf(view) if view.render.pages <= 1 => {
                Some((view.render.width, view.render.height))
            }
            _ => None,
        }
    }

    /// Height of the pane's frame for images and text: the image ratio, but in a pane dragged
    /// wide it stops growing so the name and details stay on screen.
    fn image_frame_h(&self, width: Pixels) -> Pixels {
        (width / PANE_IMAGE_RATIO).min(self.screen.0.height * 0.45)
    }

    /// Shows page `page` of the PDF on screen: from the cache, or rendered in the background
    /// while the current page stays up.
    fn request_pdf_page(&mut self, page: u32, cx: &mut Context<Self>) {
        if !self.preview_plugins.1 {
            return;
        }
        // The page under a drag is going away; the next press starts from where the new one is.
        self.zoom.pdf_press = None;
        let target = self.pdf_target();
        let generation = self.preview_gen;
        let Some(preview) = self.preview.as_mut() else {
            return;
        };
        let PreviewBody::Pdf(view) = &mut preview.body else {
            return;
        };
        // A new page (or a new box) has nothing in common with the old window.
        Self::clear_pdf_crop(view, cx);
        let rotate = view.rotate;
        if let Some(render) = self.pdf_cache.get(&PdfKey::new(
            &preview.path,
            &preview.entry,
            page,
            target,
            rotate,
        )) {
            let old = std::mem::replace(&mut view.render, render);
            view.page = page;
            view.target = target;
            view.pending = None;
            view.selection = None;
            view.find_matches.clear();
            crate::media::drop_image_later(old.image, cx);
            cx.notify();
            self.pdf_find_refresh(cx);
            return;
        }
        view.pending = Some((page, target, rotate));
        let path = preview.path.clone();
        let shell = Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        spawn_thread("pdf-page", move || {
            let data = load_pdf(shell.as_ref(), &path, page, target, rotate);
            let _ = tx.send(AppEvent::Preview { generation, data });
        });
        cx.notify();
    }

    /// Drops the window render of a zoomed page (and anything asked for): a page turn, a new
    /// box, a rotation or closing Quick Look has nothing in common with it.
    fn clear_pdf_crop(view: &mut PdfView, cx: &mut Context<Self>) {
        if let Some(crop) = view.crop.take() {
            crate::media::drop_image_later(crop.image, cx);
        }
        view.crop_pending = None;
        view.crop_denied = None;
    }

    /// A page rendered for the PDF already on screen (page turn or new size). Returns whether
    /// `data` was that.
    fn handle_pdf_page(&mut self, data: &PreviewData, cx: &mut Context<Self>) -> bool {
        let Some(preview) = self.preview.as_mut() else {
            return false;
        };
        let PreviewBody::Pdf(view) = &mut preview.body else {
            return false;
        };
        match data {
            PreviewData::Pdf {
                page,
                target,
                rotate,
                render,
            } => {
                self.pdf_cache.put(
                    PdfKey::new(&preview.path, &preview.entry, *page, *target, *rotate),
                    render.clone(),
                );
                if view.pending == Some((*page, *target, *rotate)) {
                    let old = std::mem::replace(&mut view.render, render.clone());
                    view.page = *page;
                    view.target = *target;
                    view.rotate = *rotate;
                    view.pending = None;
                    view.selection = None;
                    view.find_matches.clear();
                    Self::clear_pdf_crop(view, cx);
                    crate::media::drop_image_later(old.image, cx);
                    cx.notify();
                    self.pdf_find_refresh(cx);
                }
            }
            // A page that failed to render: stay on the current one.
            _ => view.pending = None,
        }
        true
    }

    /// Quick Look on a PDF with several pages (or a presentation with several slides): turn
    /// pages. Returns whether the key was used (otherwise it moves through the list as usual).
    pub(super) fn turn_pdf_page(&mut self, turn: PageTurn, cx: &mut Context<Self>) -> bool {
        if !self.quick_look {
            return false;
        }
        if let Some(used) = self.turn_slide(turn, cx) {
            return used;
        }
        let Some(PreviewBody::Pdf(view)) = self.preview.as_ref().map(|p| &p.body) else {
            return false;
        };
        if view.render.pages < 2 {
            return false;
        }
        let from = view.pending.map_or(view.page, |(page, _, _)| page);
        if let Some(page) = turned(from, view.render.pages, turn) {
            self.request_pdf_page(page, cx);
        }
        true
    }

    /// The PDF page on screen, centered in `area` (logical pixels): with a hairline edge in the
    /// pane, `raised` like a sheet on Quick Look's stage.
    fn pdf_page_view(render: &PdfPage, area: gpui::Size<Pixels>, raised: bool) -> AnyElement {
        let fit = fit_rect(
            Bounds::new(Point::default(), area),
            render.width,
            render.height,
        );
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(
                div()
                    .w(fit.size.width)
                    .h(fit.size.height)
                    .flex_none()
                    .rounded(theme::r_4())
                    .overflow_hidden()
                    .when(raised, |d| d.shadow(theme::elev_float()))
                    .when(!raised, |d| d.border_1().border_color(theme::line()))
                    .child(
                        img(Arc::clone(&render.image))
                            .size_full()
                            .object_fit(ObjectFit::Contain),
                    ),
            )
            .into_any_element()
    }

    // ───────────────────────── Rendering ─────────────────────────

    /// Under the preview, like File Explorer's details pane: the kind's icon and the name on the
    /// left, the item's actions as icon buttons on the right. The row wraps: when the name and the
    /// actions don't fit side by side (a narrow pane, a long name), the actions move to a line of
    /// their own and the name gets the whole width, wrapping instead of being cut. A click on the
    /// name turns it into the rename box: the same one a row gets, drawn here.
    fn pane_title(&self, preview: &Preview, cx: &mut Context<Self>) -> AnyElement {
        // The one box, when this is the item renamed from here.
        let renaming = self
            .renaming
            .as_ref()
            .filter(|r| r.pane && *r.name == *preview.entry.name);
        // Where the list could rename it too: not in search results, and only an item in the view
        // (not one left over from another folder or the shelf).
        let editable = renaming.is_none()
            && !self.search_mode
            && self
                .view()
                .is_some_and(|view| view.iter().any(|e| e.name == preview.entry.name));
        let clicked = Arc::clone(&preview.entry.name);
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(theme::s_12())
            .gap_y(theme::s_6())
            .child(
                // Grows from the name's own width (not `flex_1`'s zero basis), so a name too wide
                // to sit next to the actions pushes them to the next line.
                div()
                    .flex_grow_1()
                    .flex_shrink_1()
                    .min_w_0()
                    .flex()
                    .items_start()
                    .gap(theme::s_12())
                    .child(
                        div()
                            .flex_none()
                            .child(kind_icon(file_kind(&preview.entry), theme::icon_lg())),
                    )
                    .child({
                        let name = div()
                            .debug_selector(|| "pane-name".into())
                            .min_w_0()
                            .font_weight(theme::FW_STRONG)
                            .text_size(theme::fs_15());
                        if let Some(renaming) = renaming {
                            name.flex_1().child(Self::pane_rename_box(
                                renaming.input.clone(),
                                renaming.problem,
                            ))
                        } else {
                            let shown = SharedString::from(
                                arke_core::tree::leaf(&preview.entry.name).to_owned(),
                            );
                            name.child(shown).when(editable, |d| {
                                // An I-beam over the name says it can be edited, as Explorer's
                                // slow second click does.
                                d.cursor(gpui::CursorStyle::IBeam)
                                    .hover(|s| s.bg(theme::wash()))
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                            this.start_pane_rename(
                                                Arc::clone(&clicked),
                                                window,
                                                cx,
                                            );
                                        }),
                                    )
                            })
                        }
                    }),
            )
            .child(
                div()
                    .debug_selector(|| "pane-actions".into())
                    .ml_auto()
                    .child(Self::pane_actions(preview, cx)),
            )
            .into_any_element()
    }

    /// The rename box in the side preview's title: a row's box at the title's size, with the
    /// reason under it when the typed name can't be used.
    fn pane_rename_box(input: Entity<TextInput>, problem: Option<NameError>) -> AnyElement {
        div()
            .debug_selector(|| "pane-rename-box".to_owned())
            // Tab and Shift+Tab here go to the next and previous item, as in a row's box.
            .key_context("RenameBox")
            // Presses stay in the box: the title's click would start the rename again.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .flex()
            .flex_col()
            .min_w_0()
            .gap(theme::s_4())
            .child(
                div()
                    .h(theme::s_24())
                    .px(theme::s_4())
                    .flex()
                    .items_center()
                    .rounded(theme::r_4())
                    .bg(theme::surface())
                    .border_1()
                    .border_color(if problem.is_some() {
                        theme::danger()
                    } else {
                        theme::signal_line()
                    })
                    // Screen readers name the box "Rename".
                    .when(crate::a11y::active(), |d| {
                        d.child(crate::a11y::label_scope(t!("menu.rename").into_owned().into()))
                    })
                    .child(input)
                    .when(crate::a11y::active(), |d| {
                        d.child(crate::a11y::end_label_scope())
                    }),
            )
            .when_some(problem, |d, problem| {
                d.child(
                    div()
                        .text_size(theme::fs_12())
                        .text_color(theme::danger())
                        .whitespace_normal()
                        .child(problem.to_string()),
                )
            })
            .into_any_element()
    }

    /// Open, Open with, Copy path, Properties: what the context menu offers most for one item. Quiet
    /// on purpose (small, with a light hover), so the preview stays the thing to look at.
    fn pane_actions(preview: &Preview, cx: &mut Context<Self>) -> AnyElement {
        let is_dir = preview.entry.is_dir_like();
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_2())
            .child(quiet_button(
                "pane-open",
                crate::assets::Icon::External,
                true,
                t!("menu.open"),
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    let Some((path, is_dir)) = this
                        .preview
                        .as_ref()
                        .map(|p| (p.path.clone(), p.entry.is_dir_like()))
                    else {
                        return;
                    };
                    if is_dir {
                        this.navigate(path, arke_core::NavKind::New, cx);
                    } else {
                        this.open_file(path, cx);
                    }
                }),
            ))
            .when(!is_dir, |d| {
                d.child(quiet_button(
                    "pane-open-with",
                    crate::assets::Icon::OpenWith,
                    true,
                    t!("menu.choose_app"),
                    cx.listener(|this, _: &ClickEvent, window, _| {
                        if let Some(path) = this.preview.as_ref().map(|p| p.path.clone()) {
                            this.choose_app(path, window);
                        }
                    }),
                ))
            })
            .child(quiet_button(
                "pane-copy-path",
                crate::assets::Icon::CopyPath,
                true,
                t!("menu.copy_path"),
                cx.listener(|this, _: &ClickEvent, _, _| {
                    if let Some(p) = this.preview.as_ref() {
                        this.copy_paths(&[(p.path.clone(), p.entry.is_dir_like())]);
                    }
                }),
            ))
            .child(quiet_button(
                "pane-properties",
                crate::assets::Icon::Info,
                true,
                t!("menu.properties"),
                cx.listener(|this, _: &ClickEvent, _, cx| {
                    if let Some(p) = this.preview.as_ref() {
                        this.open_properties(vec![(p.path.clone(), p.entry.is_dir_like())], cx);
                    }
                }),
            ))
            .into_any_element()
    }

    /// The details as a titled list: label on the left, value on the right, grouped by spacing
    /// rather than lines. Values wrap instead of being cut, so a narrow pane still shows all of
    /// them. `raised`: drawn on Quick Look's card, which needs the stronger subtle text.
    fn pane_info(&self, preview: &Preview, raised: bool, cx: &mut Context<Self>) -> AnyElement {
        let location = t!("col.location").into_owned();
        let dates = [
            (t!("col.created").into_owned(), preview.entry.created),
            (t!("col.modified").into_owned(), preview.entry.modified),
        ];
        let subtle = if raised {
            theme::text_subtle_raised()
        } else {
            theme::text_subtle()
        };
        // In search results the item's folder isn't the one on screen: its location goes there.
        let reveal = self.search_mode;
        let rows = self.preview_details(preview);
        div()
            .flex()
            .flex_col()
            .text_size(theme::fs_12())
            .gap(theme::s_6())
            .child(
                div()
                    .pb(theme::s_2())
                    .text_color(subtle)
                    .child(t!("preview.info").into_owned()),
            )
            .children(rows.into_iter().enumerate().map(|(ix, (key, value))| {
                let icon = detail_icon(&key);
                let link = reveal && key == location;
                let date = dates
                    .iter()
                    .find(|(label, _)| *label == key)
                    .and_then(|(_, time)| *time);
                let value = div()
                    .debug_selector(move || format!("pane-info-value-{ix}"))
                    .min_w_0()
                    .text_color(theme::text_muted())
                    // A path wraps at its separators, so all of it shows.
                    .map(|d| {
                        if let Some(time) = date {
                            // Once: the list's short form, or the full one with "full dates".
                            d.child(self.date_text(Some(time), crate::prefs::full_dates()))
                        } else if key == location {
                            d.child(wrappable_path(&value))
                        } else {
                            d.child(value)
                        }
                    });
                // A label column of fixed width with the value right after it, so the eye doesn't
                // cross the pane to pair them.
                div()
                    .flex()
                    .items_start()
                    .gap(theme::s_12())
                    .child(
                        div()
                            .w(detail_label_w())
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(theme::s_6())
                            .text_color(subtle)
                            .children(icon.map(|icon| {
                                gpui::svg()
                                    .path(icon.path())
                                    .size(crate::theme::scaled_px(14.))
                                    .flex_none()
                                    .text_color(subtle)
                            }))
                            .child(key),
                    )
                    .child(div().flex_1().min_w_0().map(|d| {
                        if link {
                            d.child(
                                value
                                    .id("pane-location")
                                    .cursor_pointer()
                                    .hover(|s| s.text_color(theme::text()).underline())
                                    .on_click(cx.listener(|this, _: &ClickEvent, _, _| {
                                        if let Some(path) =
                                            this.preview.as_ref().map(|p| p.path.clone())
                                        {
                                            let _ = this.events_tx.send(AppEvent::RevealPath(path));
                                        }
                                    }))
                                    .tooltip(crate::workspace::tooltip(t!(
                                        "menu.open_file_location"
                                    ))),
                            )
                        } else {
                            d.child(value)
                        }
                    }))
            }))
            .into_any_element()
    }

    fn preview_details(&self, preview: &Preview) -> Vec<(String, String)> {
        let shell = &self.services.shell;
        let mut rows = vec![(t!("col.type").to_string(), type_label(&preview.entry))];
        if !preview.entry.is_dir_like() {
            rows.push((t!("col.size").to_string(), format_size(preview.entry.size)));
        }
        if let PreviewBody::Image {
            width,
            height,
            info,
            rotation,
            ..
        } = &preview.body
            && file_kind(&preview.entry) != FileKind::Video
            && file_kind(&preview.entry) != FileKind::Cad
            // A drawing has no pixel size of its own; the render's is not its.
            && preview.entry.extension() != "svg"
        {
            let (width, height) = if rotation % 2 == 1 {
                (height, width)
            } else {
                (width, height)
            };
            rows.push((
                t!("preview.dimensions").to_string(),
                format!("{width} × {height}"),
            ));
            if let Some(info) = info {
                for (key, value) in [
                    ("preview.taken", &info.taken),
                    ("preview.camera", &info.camera),
                    ("preview.lens", &info.lens),
                    ("preview.exposure", &info.exposure),
                ] {
                    if let Some(value) = value {
                        rows.push((t!(key).into_owned(), value.clone()));
                    }
                }
            }
        }
        if let PreviewBody::Gzip(inner)
        | PreviewBody::Text {
            inner: Some(inner), ..
        } = &preview.body
        {
            rows.push((t!("preview.gzip_name").to_string(), inner.name.clone()));
            if let Some(size) = inner.size {
                rows.push((t!("preview.gzip_size").to_string(), format_size(size)));
            }
        }
        if let PreviewBody::Text { encoding, .. } = &preview.body {
            rows.push((
                t!("preview.encoding").to_string(),
                match encoding {
                    TextEncoding::Legacy => t!("preview.encoding_legacy").into_owned(),
                    other => other.label().to_owned(),
                },
            ));
        }
        if let Some(t) = preview.entry.created {
            rows.push((t!("col.created").to_string(), shell.format_time(t)));
        }
        if let Some(t) = preview.entry.modified {
            rows.push((t!("col.modified").to_string(), shell.format_time(t)));
        }
        if let PreviewBody::Pdf(view) = &preview.body {
            rows.push((
                t!("preview.pages").to_string(),
                arke_core::format::format_count(view.render.pages as usize),
            ));
        }
        // Only what the player reported: the size of Windows' frame is not the video's.
        if let PreviewBody::Video(view) = &preview.body
            && let Some(meta) = view.meta
        {
            if meta.width > 0 && meta.height > 0 {
                rows.push((
                    t!("preview.dimensions").to_string(),
                    format!("{} × {}", meta.width, meta.height),
                ));
            }
            rows.push((
                t!("preview.duration").to_string(),
                format_duration(meta.duration_ms),
            ));
        }
        rows.extend(office::details(&preview.body));
        rows.extend(mail_view::details(&preview.body));
        rows.push((
            t!("col.location").to_string(),
            preview
                .path
                .parent()
                .map_or_default(|p| p.display().to_string()),
        ));
        rows
    }

    /// Scrollable content (text, Markdown, folders, archives) gets a scrollbar overlay.
    const fn scrolls(body: &PreviewBody) -> bool {
        matches!(
            body,
            PreviewBody::Text { .. }
                | PreviewBody::Markdown { .. }
                | PreviewBody::Archive(_)
                | PreviewBody::Folder { .. }
                | PreviewBody::Document(_)
                | PreviewBody::Mail(_)
        )
    }

    /// Text that is a table (CSV, TSV): lines stay whole and the preview scrolls sideways instead
    /// of wrapping, so the columns stay lined up.
    fn is_table_text(preview: &Preview) -> bool {
        matches!(preview.body, PreviewBody::Text { .. })
            && std::path::Path::new(preview.entry.name.as_ref())
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("csv") || e.eq_ignore_ascii_case("tsv"))
    }

    /// Stack scrollable content with its scrollbar on the right.
    pub(super) fn with_preview_scrollbar(
        body: AnyElement,
        scroll: &gpui::ScrollHandle,
        drag: &crate::scrollbar::ScrollbarDrag,
    ) -> AnyElement {
        Self::with_preview_scrollbars(body, scroll, drag, None)
    }

    /// [`Self::with_preview_scrollbar`], plus a sideways bar along the bottom for content that can
    /// be wider than its frame.
    fn with_preview_scrollbars(
        body: AnyElement,
        scroll: &gpui::ScrollHandle,
        drag: &crate::scrollbar::ScrollbarDrag,
        hdrag: Option<&crate::scrollbar::ScrollbarDrag>,
    ) -> AnyElement {
        div()
            .relative()
            .size_full()
            .child(body)
            .child(crate::scrollbar::scrollbar(scroll.clone(), Rc::clone(drag)))
            .when_some(hdrag, |d, hdrag| {
                d.child(crate::scrollbar::hscrollbar(
                    scroll.clone(),
                    Rc::clone(hdrag),
                ))
            })
            .into_any_element()
    }

    /// `frame_ratio`: width over height of the frame the body is drawn in.
    #[allow(clippy::too_many_lines, reason = "one short arm per preview body kind")]
    fn preview_body(
        preview: &Preview,
        scroll: &gpui::ScrollHandle,
        bars: office::SheetBars,
        frame_ratio: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        match &preview.body {
            // Give the element the frame's aspect ratio; otherwise GPUI sizes by the image's own
            // ratio and portrait photos overflow (and a frame hugging a wide picture would cut
            // it off).
            PreviewBody::Image { image, .. } => img(Arc::clone(image))
                .size_full()
                .aspect_ratio(frame_ratio)
                .object_fit(ObjectFit::Contain)
                .rounded(theme::r_8())
                .into_any_element(),
            PreviewBody::Pdf(view) => img(Arc::clone(&view.render.image))
                .size_full()
                .object_fit(ObjectFit::Contain)
                .into_any_element(),
            // The pane shows the still, never playback: Windows' frame of the file, else the last
            // one played.
            PreviewBody::Video(view) => match view.image() {
                Some(image) => img(Arc::clone(image))
                    .size_full()
                    .aspect_ratio(frame_ratio)
                    .object_fit(ObjectFit::Contain)
                    .rounded(theme::r_8())
                    .into_any_element(),
                None => div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(kind_icon(
                        file_kind(&preview.entry),
                        crate::theme::scaled_px(64.),
                    ))
                    .into_any_element(),
            },
            PreviewBody::Text { doc, .. } => {
                text::code_view(doc, None, !Self::is_table_text(preview), scroll, None)
            }
            PreviewBody::Archive(listing) => Self::archive_list(listing, scroll),
            PreviewBody::Gzip(inner) => div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(theme::s_8())
                .px(theme::s_12())
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(kind_icon(
                    file_kind(&preview.entry),
                    crate::theme::scaled_px(64.),
                ))
                .child(div().text_center().child(gzip_summary(inner)))
                .into_any_element(),
            PreviewBody::Markdown { doc, .. } => div()
                .id("preview-markdown")
                .size_full()
                .overflow_y_scroll()
                .track_scroll(scroll)
                .p(theme::s_12())
                .map(theme::preview_sheet)
                .child(super::markdown_view::markdown(doc, false))
                .into_any_element(),
            PreviewBody::Folder { entries, total } => {
                Self::folder_list(&preview.path, entries, *total, scroll, None)
            }
            PreviewBody::Document(doc) => office::document_body(doc, false, scroll),
            PreviewBody::Mail(view) => mail_view::mail_body(view, scroll),
            PreviewBody::Workbook(view) => {
                office::workbook_pane(view, false, scroll, Some(bars), cx)
            }
            PreviewBody::Slides(view) => office::slides_pane(view),
            PreviewBody::Loading(since) if media_loading(&preview.entry) => {
                media_placeholder(*since, &preview.entry)
            }
            PreviewBody::Loading(since) => loading_skeleton(*since),
            PreviewBody::Cloud => div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(theme::s_8())
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(
                    gpui::svg()
                        .path(crate::assets::Icon::Cloud.path())
                        .size(crate::theme::scaled_px(32.))
                        .text_color(theme::text_subtle()),
                )
                .child(t!("preview.cloud").to_string())
                .into_any_element(),
            PreviewBody::Unreadable(reason) => div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(theme::s_8())
                .px(theme::s_12())
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(kind_icon(
                    file_kind(&preview.entry),
                    crate::theme::scaled_px(32.),
                ))
                .child(div().text_center().child(reason.clone()))
                .into_any_element(),
            PreviewBody::Nothing => div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .child(kind_icon(
                    file_kind(&preview.entry),
                    crate::theme::scaled_px(64.),
                ))
                .into_any_element(),
        }
    }

    /// Folder contents. With `cx` the entries are clickable: enter that folder and select the
    /// clicked item.
    fn folder_list(
        dir: &Path,
        entries: &Arc<Vec<Entry>>,
        total: usize,
        scroll: &gpui::ScrollHandle,
        cx: Option<&mut Context<Self>>,
    ) -> AnyElement {
        Self::folder_list_at(dir, entries, total, None, scroll, cx)
    }

    /// [`folder_list`](Self::folder_list); `zoom` is Quick Look's text scale (`None` in the
    /// pane, which keeps the text size around it).
    fn folder_list_at(
        dir: &Path,
        entries: &Arc<Vec<Entry>>,
        total: usize,
        zoom: Option<f32>,
        scroll: &gpui::ScrollHandle,
        mut cx: Option<&mut Context<Self>>,
    ) -> AnyElement {
        let scale = zoom.unwrap_or(1.);
        if entries.is_empty() {
            return div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(t!("list.empty").into_owned())
                .into_any_element();
        }
        let rows: Vec<AnyElement> = entries
            .iter()
            .enumerate()
            .map(|(ix, entry)| {
                let row = div()
                    .id(("preview-row", ix))
                    .h((theme::s_24() + theme::s_4()) * scale)
                    .px(theme::s_8())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(theme::s_8())
                    .rounded(theme::r_8())
                    .when(entry.is_hidden(), |d| d.text_color(theme::text_subtle()))
                    .child(kind_icon(file_kind(entry), theme::icon() * scale))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .child(SharedString::from(Arc::clone(&entry.name))),
                    );
                match cx.as_deref_mut() {
                    Some(cx) => {
                        let dir = dir.to_path_buf();
                        let name = Arc::clone(&entry.name);
                        row.cursor_pointer()
                            .hover(|s| s.bg(theme::wash()))
                            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                                this.navigate_selecting(
                                    dir.clone(),
                                    arke_core::NavKind::New,
                                    Some(Arc::clone(&name)),
                                    cx,
                                );
                            }))
                            .into_any_element()
                    }
                    None => row.into_any_element(),
                }
            })
            .collect();
        let more = total.saturating_sub(entries.len());
        div()
            .id("preview-folder")
            .size_full()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(scroll)
            .when_some(zoom, |d, zoom| d.text_size(theme::fs_14() * zoom))
            .children(rows)
            .when(more > 0, |d| {
                d.child(
                    div()
                        .px(theme::s_8() * scale)
                        .py(theme::s_4() * scale)
                        .text_size(theme::fs_12() * scale)
                        .text_color(theme::text_subtle())
                        .child(
                            t!(
                                "preview.more_items",
                                count = arke_core::format::format_count(more)
                            )
                            .into_owned(),
                        ),
                )
            })
            .into_any_element()
    }

    /// Archive contents: dimmed parent folder, name, size.
    fn archive_list(listing: &ArchiveListing, scroll: &gpui::ScrollHandle) -> AnyElement {
        Self::archive_list_at(listing, None, scroll)
    }

    /// [`archive_list`](Self::archive_list); `zoom` is Quick Look's text scale (`None` in the
    /// pane, which keeps the text size around it).
    fn archive_list_at(
        listing: &ArchiveListing,
        zoom: Option<f32>,
        scroll: &gpui::ScrollHandle,
    ) -> AnyElement {
        let scale = zoom.unwrap_or(1.);
        let rows: Vec<AnyElement> = listing
            .items
            .iter()
            .enumerate()
            .map(|(ix, item)| {
                let (dir, name) = match item.path.rsplit_once('/') {
                    Some((dir, name)) => (Some(format!("{dir}/")), name.to_owned()),
                    None => (None, item.path.clone()),
                };
                let kind = if item.is_dir {
                    FileKind::Folder
                } else {
                    file_kind(&Entry::new(
                        name.as_str(),
                        arke_core::EntryKind::File,
                        item.size,
                        None,
                        0,
                    ))
                };
                div()
                    .id(("archive-row", ix))
                    .h((theme::s_24() + theme::s_4()) * scale)
                    .px(theme::s_8())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(theme::s_8())
                    .child(kind_icon(kind, theme::icon() * scale))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .children(dir.map(|d| {
                                div()
                                    .flex_shrink(1.)
                                    .min_w_0()
                                    .text_ellipsis_start()
                                    .overflow_hidden()
                                    .text_color(theme::text_subtle())
                                    .child(d)
                            }))
                            .child(div().flex_none().child(name)),
                    )
                    .when(!item.is_dir, |d| {
                        d.child(
                            div()
                                .flex_none()
                                .text_size(theme::fs_12() * scale)
                                .text_color(theme::text_subtle())
                                .child(format_size(item.size)),
                        )
                    })
                    .into_any_element()
            })
            .collect();
        let shown = listing.items.len();
        let more = (listing.files + listing.dirs).saturating_sub(shown);
        div()
            .id("preview-archive")
            .size_full()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .track_scroll(scroll)
            .when_some(zoom, |d, zoom| d.text_size(theme::fs_14() * zoom))
            .children(rows)
            .when(more > 0 || !listing.complete, |d| {
                d.child(
                    div()
                        .px(theme::s_8() * scale)
                        .py(theme::s_4() * scale)
                        .text_size(theme::fs_12() * scale)
                        .text_color(theme::text_subtle())
                        .child(if listing.complete {
                            t!(
                                "preview.more_items",
                                count = arke_core::format::format_count(more)
                            )
                            .into_owned()
                        } else {
                            t!("preview.more_unknown").into_owned()
                        }),
                )
            })
            .into_any_element()
    }

    fn details_grid(rows: Vec<(String, String)>) -> impl IntoElement {
        div()
            .flex()
            .flex_col()
            .gap(theme::s_6())
            .children(rows.into_iter().map(|(k, v)| {
                div()
                    .flex()
                    .gap(theme::s_12())
                    .text_size(theme::fs_12())
                    .child(
                        div()
                            .w(crate::theme::scaled_px(64.))
                            .flex_none()
                            .text_color(theme::text_subtle())
                            .child(k),
                    )
                    .child(
                        // Keep the end of long paths (the levels nearest the file).
                        div()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis_start()
                            .text_color(theme::text_muted())
                            .child(v),
                    )
            }))
    }

    /// Divider on the preview pane's left edge: drag to resize the pane (app-wide), double click
    /// to go back to the automatic width. Same feel as the Details column dividers. In the column
    /// view it is the current folder column's divider instead (drag to size that column, double
    /// click to fit it to its names; the preview takes the rest).
    /// `in_gap`: a split tab's shared preview, whose edge is the gap left of its paper.
    pub(super) fn preview_resize_handle(
        &self,
        in_gap: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let gap = super::layout::shared_gap();
        // Centered on the gap, and no narrower than the pane's own edge when the gap is thin
        // (compact density): the rest reaches over the preview's edge.
        let hit_w = gap.max(theme::s_8());
        let hit = div()
            .absolute()
            .top_0()
            .bottom_0()
            // Starts on the border and covers the pane's padding: the list's scrollbar stops at
            // the border, so both stay easy to grab.
            .when(!in_gap, |d| d.left_0().w(theme::s_8()))
            // The gap lies over the right pane's box: keep the press from reaching that pane,
            // which would make it the active side and hand the preview (and this drag) over.
            .when(in_gap, |d| d.left(-(gap + hit_w) / 2.).w(hit_w).occlude());
        let line = div()
            .absolute()
            .top(if in_gap { theme::r_paper() } else { px(0.) })
            .bottom(if in_gap { theme::r_paper() } else { px(0.) })
            .left(if in_gap { hit_w / 2. - px(1.) } else { px(0.) })
            .w(px(2.))
            .when(in_gap, |d| d.rounded(theme::R_FULL));
        Splitter::new("preview-resize", gpui::CursorStyle::ResizeColumn)
            .round(in_gap)
            .dragging(self.preview_drag_start.is_some())
            // Where the press started and the width then: the drag moves the edge by as much as
            // the cursor moved, so it neither jumps to the cursor nor lags behind it.
            .on_start(cx.listener(move |this, e: &MouseDownEvent, window, cx| {
                this.pressed_preview(window, cx);
                this.preview_drag_start = Some((e.position.x, this.preview_w()));
                // In the column view this edge is the current folder column's divider.
                this.view_column_drag = (this.columns_active() && !in_gap).then(|| {
                    let current = crate::prefs::ViewColumn::Current;
                    (current, e.position.x, this.view_column_shown_width(current))
                });
            }))
            .on_double_click(cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                this.pressed_preview(window, cx);
                if this.columns_active() && !in_gap {
                    this.fit_view_column(crate::prefs::ViewColumn::Current, window, cx);
                } else {
                    crate::prefs::set_preview_width(None);
                    this.preview_resized = true;
                    this.save_preview_width(cx);
                }
            }))
            .on_drag(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                this.drag_preview_edge(e.position.x, cx);
            }))
            .on_end(cx.listener(|this, _: &DragEnd, _, cx| {
                if this.preview_drag_start.take().is_some() {
                    this.view_column_drag = None;
                    this.save_view_column_widths(cx);
                    this.save_preview_width(cx);
                    cx.notify();
                }
            }))
            .render(hit, line)
    }

    /// A press on the preview's dividers, which go no further: what a press anywhere in the
    /// preview does (it leaves the path and filter boxes), and in split view the side becomes
    /// the active one.
    fn pressed_preview(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_on_press(cx);
        self.cancel_path_edit(window, cx);
    }

    /// The preview's edge moved during a drag, to `x`. The preview is anchored to the right edge:
    /// dragging left widens it by as much as the cursor moved since the press.
    fn drag_preview_edge(&mut self, x: Pixels, cx: &mut Context<Self>) {
        if let Some((col, from, start)) = self.view_column_drag {
            self.drag_view_column(col, start + x - from, cx);
            return;
        }
        let Some((from, start)) = self.preview_drag_start else {
            return;
        };
        let room = match self.pane.preview_host {
            Some(shared) if self.hosts_shared_preview() => shared.room,
            _ => {
                super::layout::preview_room(&self.fit_input(self.paper_width, self.screen.0.width))
            }
        };
        let width = (start + from - x).clamp(super::layout::preview_min(), room);
        crate::prefs::set_preview_width(Some(width));
        self.preview_resized = true;
        cx.notify();
    }

    /// After dragging the preview pane's edge: save its width to settings (shared by all windows).
    pub(super) fn save_preview_width(&mut self, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.preview_resized) {
            return;
        }
        let width = crate::prefs::stored_preview_width();
        log::info!("preview pane width: {width:?}");
        crate::settings::SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(|st| st.preview_width = width, cx);
        });
        cx.notify();
    }

    /// The frame height from the share the user dragged the boundary to (`None`: automatic, or the
    /// column isn't measured yet).
    fn dragged_frame_h(&self) -> Option<Pixels> {
        let share = crate::prefs::preview_split()?;
        let column = self.pane_split.get().column;
        (column > px(0.)).then(|| (column * share).max(pane_frame_min_h()))
    }

    /// A strip along the bottom of the preview content: drag it to give the content more or less
    /// of the pane's height (kept as a share of it, app-wide), double click for the automatic
    /// height again.
    fn preview_split_handle(&self, cx: &mut Context<Self>) -> impl IntoElement {
        // Its own row between the frame and the title, taking no height: the negative margin
        // cancels the column's gap above it. It lies in the gap under the frame, so it never
        // covers the content's scrollbars at the frame's bottom edge.
        div()
            .h_0()
            .mt(-theme::s_12())
            .relative()
            .child(self.preview_split_strip(cx))
    }

    fn preview_split_strip(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let hit = div().absolute().left_0().right_0().top_0().h(theme::s_12());
        let line = div().absolute().left_0().right_0().top_0().h(px(2.));
        Splitter::new("preview-split", gpui::CursorStyle::ResizeRow)
            .dragging(self.pane_split.get().held)
            // Where the press landed relative to the frame's bottom edge: the drag then moves the
            // edge by as much as the cursor moved.
            .on_start(cx.listener(|this, e: &MouseDownEvent, window, cx| {
                this.pressed_preview(window, cx);
                let mut split = this.pane_split.get();
                let bottom = split.top + this.pane_frame_h.get().unwrap_or_default();
                split.grab = e.position.y - bottom;
                split.held = true;
                this.pane_split.set(split);
            }))
            .on_double_click(cx.listener(|this, _: &MouseDownEvent, window, cx| {
                this.pressed_preview(window, cx);
                crate::prefs::set_preview_split(None);
                let mut split = this.pane_split.get();
                split.unsaved = true;
                this.pane_split.set(split);
                this.save_preview_split(cx);
            }))
            .on_drag(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                this.drag_preview_split(e.position.y, cx);
            }))
            .on_end(cx.listener(|this, _: &DragEnd, _, cx| {
                let mut split = this.pane_split.get();
                if std::mem::take(&mut split.held) {
                    this.pane_split.set(split);
                    this.save_preview_split(cx);
                    cx.notify();
                }
            }))
            .render(hit, line)
    }

    /// The boundary moved during a drag, to `y`: the frame's bottom edge follows the cursor, kept
    /// as a share of the pane's height within the limits in `prefs`.
    fn drag_preview_split(&mut self, y: Pixels, cx: &mut Context<Self>) {
        let mut split = self.pane_split.get();
        if !split.held || split.column <= px(0.) {
            return;
        }
        let height = y - split.grab - split.top;
        crate::prefs::set_preview_split(Some(f32::from(height) / f32::from(split.column)));
        split.unsaved = true;
        self.pane_split.set(split);
        cx.notify();
    }

    /// Tests: whether a divider of this pane (a Details column's, the column view's, the
    /// preview's edge or its boundary) is being dragged.
    #[cfg(test)]
    pub(crate) fn divider_drag_for_test(&self) -> bool {
        self.column_drag.is_some()
            || self.view_column_drag.is_some()
            || self.preview_drag_start.is_some()
            || self.pane_split.get().held
    }

    /// After dragging the boundary (or resetting it): save the share to settings (all windows).
    pub(super) fn save_preview_split(&mut self, cx: &mut Context<Self>) {
        let mut split = self.pane_split.get();
        if !std::mem::take(&mut split.unsaved) {
            return;
        }
        self.pane_split.set(split);
        let share = crate::prefs::stored_preview_split();
        log::info!("preview split: {share:?}");
        crate::settings::SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(|st| st.preview_split = share, cx);
        });
        cx.notify();
    }

    /// The side preview (pane or the column view's last column) is on and fits at this width.
    pub(super) fn preview_shown(&self) -> bool {
        (self.preview_pane || self.columns_active()) && self.fit.preview
    }

    /// Side preview pane (inside the paper, right of the list).
    /// What the preview pane shows, for screen readers: the item's name and details.
    pub(super) fn preview_a11y_description(&self) -> Option<String> {
        if self.selection.len() > 1 && !self.search_mode {
            return Some(tn!("preview.selected", self.selection.len()).into_owned());
        }
        let preview = self.preview.as_ref()?;
        let details: Vec<String> = self
            .preview_details(preview)
            .into_iter()
            .map(|(key, value)| format!("{key}: {value}"))
            .collect();
        Some(crate::a11y::item_label(&preview.entry.name, &details))
    }

    pub(super) fn render_preview_pane(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.preview_shown() || self.quick_look {
            return None;
        }
        Some(
            self.preview_column(
                Self::preview_frame(self.fit.preview_w)
                    .border_l_1()
                    .border_color(theme::line()),
                cx,
            ),
        )
    }

    /// The side preview's box, `width` wide.
    pub(super) fn preview_frame(width: Pixels) -> gpui::Div {
        div()
            .w(width)
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .gap(theme::s_12())
            .p(theme::s_16())
    }

    /// What the side preview shows in `pane` (from [`Self::preview_frame`]): the item, a
    /// summary of a multiple selection, or a note that nothing is selected.
    #[allow(
        clippy::too_many_lines,
        reason = "Layouts for each kind (no selection, archive, folder, other) are kept together for easy comparison"
    )]
    pub(super) fn preview_column(&self, pane: gpui::Div, cx: &mut Context<Self>) -> AnyElement {
        // Several selected: previewing the cursor item means little, show a summary instead.
        if self.selection.len() > 1 && !self.search_mode {
            return self.selection_summary(pane);
        }
        let Some(preview) = &self.preview else {
            return pane
                .items_center()
                .justify_center()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(t!("preview.nothing_selected").to_string())
                .into_any_element();
        };
        // Folders and archives: name and summary, the contents filling the column, and the same
        // details as a file's below. Loading has the same layout, so nothing jumps or disappears
        // when the contents come in (#290).
        let contents = match &preview.body {
            PreviewBody::Archive(_) | PreviewBody::Folder { .. } => true,
            PreviewBody::Loading(_) => {
                preview.entry.is_dir_like() || archive_kind(&preview.entry.name).is_some()
            }
            _ => false,
        };
        if contents {
            let summary = match &preview.body {
                PreviewBody::Archive(listing) => archive_summary(listing),
                PreviewBody::Folder { total, .. } => tn!("info.items", *total).into_owned(),
                // Keeps the line, so the list doesn't move up and back.
                _ => "\u{a0}".to_owned(),
            };
            let (scroll, drag) = (
                self.preview_scroll.clone(),
                Rc::clone(&self.preview_scrollbar),
            );
            let list = match &preview.body {
                PreviewBody::Archive(listing) => Self::with_preview_scrollbar(
                    Self::archive_list(listing, &scroll),
                    &scroll,
                    &drag,
                ),
                PreviewBody::Folder { entries, total } => Self::with_preview_scrollbar(
                    Self::folder_list(&preview.path, entries, *total, &scroll, Some(cx)),
                    &scroll,
                    &drag,
                ),
                PreviewBody::Loading(since) => loading_skeleton(*since),
                _ => div().into_any_element(),
            };
            return pane
                .child(
                    div()
                        .flex()
                        .items_start()
                        .gap(theme::s_8())
                        .child(div().flex_none().child(kind_icon(
                            file_kind(&preview.entry),
                            crate::theme::scaled_px(20.),
                        )))
                        .child(
                            // Wraps like a file's name, so a narrow pane shows all of it.
                            div()
                                .flex_1()
                                .min_w_0()
                                .font_weight(theme::FW_STRONG)
                                .text_size(theme::fs_15())
                                .child(SharedString::from(
                                    arke_core::tree::leaf(&preview.entry.name).to_owned(),
                                )),
                        ),
                )
                .child(
                    div()
                        .text_size(theme::fs_12())
                        .text_color(theme::text_subtle())
                        .child(summary),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h(crate::theme::scaled_px(96.))
                        .child(list),
                )
                .child(self.pane_info_block(preview, cx))
                .into_any_element();
        }
        // The pane's width follows the window or the user's drag, so the frame keeps the image
        // ratio instead of a fixed height (a fixed 200 px let wide panes push the image over the
        // name).
        let frame_w = self.pane_frame_w();
        // PDFs get a page-shaped frame from the start, so the layout doesn't jump once it renders.
        let paged = (file_kind(&preview.entry) == FileKind::Pdf && self.preview_plugins.1)
            || office::page_shaped(&preview.entry);
        let auto_h = if paged && !matches!(preview.body, PreviewBody::Cloud) {
            self.pdf_frame_h(frame_w)
        } else {
            self.image_frame_h(frame_w)
        };
        // The height the user dragged the boundary to replaces the automatic one.
        let dragged = self.dragged_frame_h();
        // A picture with a known shape doesn't get a frame taller than it is at this width, so
        // the boundary handle sits right under it.
        let frame_h = hugged_frame_h(
            dragged.unwrap_or(auto_h),
            frame_w,
            Self::content_size(&preview.body),
        );
        // The frame takes up to `frame_h` and gives height back in a short window, so the name and
        // details below it stay on screen. PDF pages fit the height it got (measured at the last
        // layout; drawn once more when that changes).
        let shown = gpui::size(
            frame_w,
            self.pane_frame_h
                .get()
                .map_or(frame_h, |h| h.clamp(pane_frame_min_h(), frame_h)),
        );
        let measured = std::rc::Rc::clone(&self.pane_frame_h);
        let frame_split = Rc::clone(&self.pane_split);
        let measure = gpui::canvas(
            move |bounds, _, _| {
                measured.set(Some(bounds.size.height));
                let mut split = frame_split.get();
                split.top = bounds.origin.y;
                frame_split.set(split);
            },
            move |bounds, (), window, _| {
                if bounds.size.height.clamp(pane_frame_min_h(), frame_h) != shown.height {
                    window.refresh();
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        // The whole column's height, which the dragged share is of. It is known only after the
        // first layout and changes with the window: draw again when it differs from the one used.
        let used_column = self.pane_split.get().column;
        let column_split = Rc::clone(&self.pane_split);
        let share_set = crate::prefs::preview_split().is_some();
        let column_measure = gpui::canvas(
            move |bounds, _, _| {
                let mut split = column_split.get();
                split.column = bounds.size.height;
                column_split.set(split);
            },
            move |bounds, (), window, _| {
                if share_set && bounds.size.height != used_column {
                    window.refresh();
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();
        pane.relative()
            .child(column_measure)
            .child(
                div()
                    .relative()
                    .min_h(pane_frame_min_h())
                    .overflow_hidden()
                    .debug_selector(|| "preview-frame".into())
                    .map(|d| {
                        if dragged.is_some() {
                            // The dragged height, giving way first when the window is too short.
                            d.h(frame_h).flex_shrink(1.)
                        } else {
                            d.flex_1().max_h(frame_h)
                        }
                    })
                    .child(measure)
                    .child({
                        if let PreviewBody::Pdf(view) = &preview.body {
                            if view.render.pages > 1 {
                                self.pane_pdf_pages(view, shown, cx)
                            } else {
                                Self::pdf_page_view(&view.render, shown, false)
                            }
                        } else if let PreviewBody::Slides(view) = &preview.body
                            && view.deck.slides.len() > 1
                        {
                            Self::with_preview_scrollbar(
                                office::slides_list(view, frame_w, &self.preview_scroll),
                                &self.preview_scroll,
                                &self.preview_scrollbar,
                            )
                        } else {
                            let body = Self::preview_body(
                                preview,
                                &self.preview_scroll,
                                (
                                    Rc::clone(&self.preview_scrollbar),
                                    Rc::clone(&self.preview_hscrollbar),
                                ),
                                f32::from(shown.width) / f32::from(shown.height).max(1.),
                                cx,
                            );
                            if Self::scrolls(&preview.body) {
                                // A table reaches past the frame sideways: its own bar.
                                Self::with_preview_scrollbars(
                                    body,
                                    &self.preview_scroll,
                                    &self.preview_scrollbar,
                                    Self::is_table_text(preview)
                                        .then_some(&self.preview_hscrollbar),
                                )
                            } else {
                                body
                            }
                        }
                    }),
            )
            .child(self.preview_split_handle(cx))
            .child(div().flex_none().child(self.pane_title(preview, cx)))
            .child(self.pane_info_block(preview, cx))
            .into_any_element()
    }

    /// The details under the preview. Only in a window too short for the rest: they scroll.
    fn pane_info_block(&self, preview: &Preview, cx: &mut Context<Self>) -> AnyElement {
        div()
            .relative()
            .flex()
            .flex_col()
            .flex_shrink(1.)
            .min_h_0()
            .child(
                div()
                    .id("pane-info-scroll")
                    .flex_initial()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.pane_info_scroll.0)
                    .child(self.pane_info(preview, false, cx)),
            )
            .child(crate::scrollbar::scrollbar(
                self.pane_info_scroll.0.clone(),
                Rc::clone(&self.pane_info_scroll.1),
            ))
            .into_any_element()
    }

    /// Whether Quick Look is showing a video over the whole screen ([`LookMode::Fullscreen`]): its
    /// stage is the screen itself, with no title row or hairlines around it, and the title bar
    /// floats over the picture with the controls. Other previews and the theater keep the title
    /// bar in the layout.
    fn video_fills_screen(&self) -> bool {
        matches!(self.look_mode, LookMode::Fullscreen { .. })
            && matches!(
                self.preview.as_ref().map(|preview| &preview.body),
                Some(PreviewBody::Video(_))
            )
    }

    /// Whether Quick Look's card is the whole window ([`LookMode::immersive`]) with a card up: an
    /// opaque layer over the pane's paper, the tab strip and the frame's sidebar. Drawn as it is,
    /// a playing video repaints the window at the video's frame rate with everything under the
    /// card rebuilt first — the file list most of all — which is what makes a long video drag the
    /// whole window down. What the card covers and nothing else needs is skipped while this
    /// holds: the list's rows ([`crate::explorer`]) and the preview pane, not the shells they sit
    /// in (see `Explorer::list_body`).
    pub(crate) const fn look_fills_window(&self) -> bool {
        // While the card is on its way out the veil fades to the list behind it, so the list has
        // to be there: `quick_look` is already false then, and `closing_quick_look` is what marks
        // the fade.
        self.quick_look && self.preview.is_some() && self.look_mode.immersive()
    }

    /// Quick Look: a large card over the dimmed window. Images and PDFs sit edge to edge on a
    /// stage; the title bar names the item and holds its actions; the bottom bar shows the keys
    /// and where the item is in the list. Arrow keys still move the cursor and the card follows.
    pub(super) fn render_quick_look(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let leaving = match &self.closing_quick_look {
            _ if self.quick_look => None,
            Some(ghost) => Some(ghost.id("quick-look-leave")),
            None => return None,
        };
        let preview = self.preview.as_ref()?;
        let viewport = window.viewport_size();
        // Theater and fullscreen: the card is the window, squared off and without the key-hint
        // strip; otherwise a video's card follows the picture's ratio once the player has
        // reported its size, and everything else (and the time before it) takes the plain one.
        let fill = self.look_mode.immersive();
        let fit = (!fill).then(|| video_fit(&preview.body)).flatten();
        let size = if fill {
            viewport
        } else {
            look_card_for(viewport, fit)
        };
        let video_fills_screen = self.video_fills_screen();
        let card = div()
            .id("quick-look")
            .debug_selector(|| "quick-look".into())
            .a11y_lazy(gpui::Role::Dialog, || preview.entry.name.to_string())
            .relative()
            .w(size.width)
            .h(size.height)
            .flex()
            .flex_col()
            .when(!fill, |d| {
                d.rounded(theme::r_12()).shadow(theme::elev_3())
            })
            .bg(theme::overlay())
            .overflow_hidden()
            .ui_font()
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .on_click(|_, _, cx| cx.stop_propagation())
            // The video controls follow the pointer: away for a moment, they fade. Moving
            // anywhere on the card, the fullscreen header included, brings them back.
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.controls_hovered(*hovered, cx);
            }))
            .on_mouse_move(cx.listener(|this, _: &MouseMoveEvent, _, cx| {
                this.video_pointer_moved(cx);
            }))
            // A fullscreen video's header floats over the picture (see
            // `fullscreen_video_header`) instead of taking a row at the top: the picture runs
            // from the top edge of the screen to the bottom.
            .when(!video_fills_screen, |d| {
                d.child(self.quick_look_header(preview, cx))
            })
            .child(self.quick_look_middle(preview, window, cx))
            .when(video_fills_screen, |d| {
                d.children(self.fullscreen_video_header(preview, cx))
            })
            .when(!fill, |d| {
                d.child(self.quick_look_footer(preview, size.width, window, cx))
            });
        if let Some(id) = leaving {
            // Dismissed: veil and card fade out together. The veil lets clicks through to the list
            // at once; only the card is covered.
            let veil = div()
                .w(viewport.width)
                .h(viewport.height)
                .flex()
                .items_center()
                .justify_center()
                .bg(theme::scrim_strong())
                .child(crate::motion::inert(card));
            return Some(
                deferred(anchored().position(point(px(0.), px(0.))).child(
                    gpui::AnimationExt::with_animation(veil, id, crate::motion::exit(), |el, t| {
                        crate::motion::slide_out(el, t, 0., 0.)
                    }),
                ))
                .with_priority(2)
                .into_any_element(),
            );
        }
        // The veil covers the whole window (sidebar and title bar too) and occludes everything
        // under it, so neither the wheel nor clicks reach the list behind.
        let veil = div()
            .id("quick-look-veil")
            .occlude()
            .w(viewport.width)
            .h(viewport.height)
            .flex()
            .items_center()
            .justify_center()
            .bg(theme::scrim_strong())
            // The wheel belongs to Quick Look (it scrolls documents and zooms images); the list
            // must not scroll underneath.
            .on_scroll(|_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                // Dismissing the card ends an edit in its title; the name is not committed.
                this.end_look_rename(window, cx);
                this.close_quick_look(cx);
            }))
            .child(crate::motion::appear(
                card,
                "quick-look-card",
                0.,
                crate::motion::SLIDE_LG,
            ));
        Some(
            deferred(
                anchored()
                    .position(point(px(0.), px(0.)))
                    .child(crate::motion::appear(veil, "quick-look-veil", 0., 0.)),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    /// Between Quick Look's bars: the stage, all of the card's width (the preview is what Quick
    /// Look is for; the details stay one line in the title bar).
    fn quick_look_middle(
        &self,
        preview: &Preview,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .debug_selector(|| "ql-stage".into())
            .flex_1()
            .min_h_0()
            .relative()
            // A fullscreen video's stage is the whole screen: no hairline eating its top edge.
            .when(!self.video_fills_screen(), |d| {
                d.border_y_1().border_color(theme::line())
            })
            .bg(look_backdrop(preview, self.text_editing()))
            .child(self.quick_look_body(preview, window, cx))
            .children(self.doc_zoom_chip(preview, cx))
            .child(Self::look_wheel_capture(cx))
    }

    /// Document zoom chip ("150%"), shown only while zoomed; a click goes back to 100%. Images
    /// have their own.
    fn doc_zoom_chip(&self, preview: &Preview, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.zoom.doc == DOC_ZOOM_NORMAL
            || matches!(
                preview.body,
                PreviewBody::Image { .. }
                    | PreviewBody::Video(_)
                    | PreviewBody::Loading(_)
                    | PreviewBody::Nothing
                    | PreviewBody::Gzip(_)
            )
        {
            return None;
        }
        let tip = SharedString::from(t!("preview.doc_zoom_tip").into_owned());
        Some(floating(
            div().id("ql-doc-zoom-pill").child(
                div()
                    .id("ql-doc-zoom")
                    .debug_selector(|| "ql-doc-zoom".into())
                    .a11y_button(tip.clone())
                    .h(theme::h_ctl())
                    .px(theme::s_12())
                    .flex()
                    .items_center()
                    .rounded(theme::R_FULL)
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::wash_strong()).text_color(theme::text()))
                    .tooltip(super::tooltip(tip))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.reset_doc_zoom(cx);
                    }))
                    .child(format!("{:.0}%", self.doc_zoom() * 100.)),
            ),
            true,
        ))
    }

    /// The crop to draw over this page, when it still belongs to the page on screen, this
    /// rotation, this zoom step and this page box.
    fn pdf_crop_shown<'a>(&self, view: &'a PdfView) -> Option<&'a PdfCrop> {
        let crop = view.crop.as_ref()?;
        (crop.page == view.page
            && crop.rotate == view.rotate
            && crop.zoom == self.zoom.doc
            && close_enough(
                crop.box_,
                pdf_page_box(
                    (view.render.width, view.render.height),
                    self.look_pdf_area(),
                ),
            ))
        .then_some(crop)
    }

    /// Quick Look's PDF page on the stage, with the page control. Zoomed past fitting, the page
    /// sits in a scroll view: the wheel scrolls it, a drag pans it, then the wheel turns the page.
    fn pdf_look(&self, view: &PdfView, cx: &mut Context<Self>) -> AnyElement {
        let controls = (view.render.pages > 1).then(|| Self::page_controls(view, cx));
        if self.doc_zoom() <= 1. {
            return div()
                .relative()
                .size_full()
                .pt(pdf_pad())
                .px(pdf_pad())
                .pb(pdf_pad_bottom())
                .child(self.pdf_stage_page(view, self.look_pdf_area(), true, cx))
                .children(controls)
                .child(self.pdf_find_bar(cx))
                .child(self.pdf_outline_panel(view, cx))
                .into_any_element();
        }
        let page = fit_rect(
            Bounds::new(Point::default(), self.look_pdf_area()),
            view.render.width,
            view.render.height,
        )
        .size;
        let sheet = self.pdf_page_sheet(view, page, true, self.pdf_crop_shown(view), cx);
        // Sized explicitly: centered while narrower than the stage, scrolling sideways when wider.
        let width = (page.width + pdf_pad() * 2.).max(self.look_area().width);
        let panning = self.zoom.pdf_press.is_some();
        let scroller = div()
            .id("ql-pdf-scroll")
            .size_full()
            .overflow_scroll()
            .track_scroll(&self.look_scroll)
            // A hand over the zoomed page (closed while dragging), as over a zoomed picture.
            .cursor(if panning {
                gpui::CursorStyle::ClosedHand
            } else {
                gpui::CursorStyle::OpenHand
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    this.zoom.pdf_press = Some((e.position, this.look_scroll.offset()));
                    cx.notify();
                    cx.stop_propagation();
                }),
            )
            // The page follows the pointer, so what was pushed out of view comes back in. The
            // scroll handle clamps at the page's edges when it is drawn.
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, _, cx| {
                let Some((start, offset)) = this.zoom.pdf_press else {
                    return;
                };
                if e.pressed_button != Some(MouseButton::Left) {
                    this.zoom.pdf_press = None;
                    cx.notify();
                    return;
                }
                this.look_scroll.set_offset(offset + (e.position - start));
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    if this.zoom.pdf_press.take().is_some() {
                        cx.notify();
                        cx.stop_propagation();
                    }
                }),
            )
            // Let go of outside the page (over the page control, the scrollbar or the window):
            // the drag is over, so a later press doesn't pan from where this one started.
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    if this.zoom.pdf_press.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            .child(
                div()
                    .w(width)
                    .flex()
                    .justify_center()
                    .pt(pdf_pad())
                    .px(pdf_pad())
                    .pb(pdf_pad_bottom())
                    .child(sheet),
            )
            .into_any_element();
        div()
            .relative()
            .size_full()
            .child(Self::with_preview_scrollbar(
                scroller,
                &self.look_scroll,
                &self.look_scrollbar,
            ))
            .children(controls)
            .child(self.pdf_find_bar(cx))
            .child(self.pdf_outline_panel(view, cx))
            .into_any_element()
    }

    /// The bookmarks panel over a PDF page: one row per outline item, indented by depth, each
    /// turning to its destination page. Only drawn while the outline button is on.
    fn pdf_outline_panel(&self, view: &PdfView, cx: &mut Context<Self>) -> AnyElement {
        if !view.outline_open || view.render.outline.is_empty() {
            return div().into_any_element();
        }
        let mut rows = Vec::new();
        pdf_outline_rows(&view.render.outline, 0, &mut rows);
        let mut list = div()
            .id("ql-pdf-outline-list")
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .max_h(crate::theme::scaled_px(360.));
        for (ix, (title, page, depth)) in rows.into_iter().enumerate() {
            let row = div()
                .id(("ql-pdf-outline-item", ix))
                .w_full()
                .px(theme::s_2())
                .py(theme::s_2())
                .pl(theme::s_2() + crate::theme::scaled_px(depth as f32 * 14.))
                .text_sm()
                .text_color(theme::text())
                .cursor_pointer()
                .hover(|d| d.bg(theme::wash()))
                .child(title)
                .when(page.is_some(), |d| d.cursor_pointer());
            if let Some(page) = page {
                list = list.child(
                    row.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                        this.pdf_outline_go(page, cx);
                    })),
                );
            } else {
                list = list.child(row.text_color(theme::text_muted()));
            }
        }
        div()
            .id("ql-pdf-outline")
            .debug_selector(|| "ql-pdf-outline".into())
            .absolute()
            .left(theme::s_12())
            .bottom(theme::s_24())
            .w(crate::theme::scaled_px(280.))
            .flex()
            .flex_col()
            .occlude()
            .bg(theme::overlay())
            .border_1()
            .border_color(theme::line())
            .rounded(theme::r_8())
            .shadow(theme::elev_float())
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .px(theme::s_2())
                    .py(theme::s_2())
                    .border_b_1()
                    .border_color(theme::line())
                    .child(
                        div()
                            .text_sm()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(theme::text())
                            .child(t!("preview.pdf_contents").into_owned()),
                    )
                    .child(super::ghost_button(
                        "ql-pdf-outline-close",
                        crate::assets::Icon::Close,
                        true,
                        t!("preview.pdf_contents_close").into_owned(),
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.toggle_pdf_outline(cx);
                        }),
                    )),
            )
            .child(list)
            .into_any_element()
    }

    /// The page fitted into the stage, centered: the Quick Look path that carries the text layer.
    fn pdf_stage_page(
        &self,
        view: &PdfView,
        area: gpui::Size<Pixels>,
        raised: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let fit = fit_rect(
            Bounds::new(Point::default(), area),
            view.render.width,
            view.render.height,
        );
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(self.pdf_page_sheet(view, fit.size, raised, None, cx))
            .into_any_element()
    }

    /// One PDF page as a sheet: the picture, selection highlights from the text layer, and the
    /// pointer handling that turns a drag into a character range. `crop` is a sharper window of
    /// the page drawn over the whole-page picture (Quick Look's deep zoom).
    fn pdf_page_sheet(
        &self,
        view: &PdfView,
        size: gpui::Size<Pixels>,
        raised: bool,
        crop: Option<&PdfCrop>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let bounds = Rc::clone(&view.bounds);
        let capture = canvas(move |measured, _, _| bounds.set(measured), |_, (), _, _| {})
            .absolute()
            .size_full();
        let highlights = pdf_selection_highlights(view, size);
        let interactive = view.render.text.is_some();
        let crop = crop.map(|crop| {
            // The window is placed by its share of the page's box, so rounding between the box
            // and the sheet's size cannot shift it.
            let fx = f32::from(size.width) / crop.box_.0.max(1) as f32;
            let fy = f32::from(size.height) / crop.box_.1.max(1) as f32;
            let [x, y, w, h] = crop.window;
            div()
                .absolute()
                .left(px(x as f32 * fx))
                .top(px(y as f32 * fy))
                .w(px(w as f32 * fx))
                .h(px(h as f32 * fy))
                .child(
                    img(Arc::clone(&crop.image))
                        .size_full()
                        // Its div has the image's shape; fill anyway so rounding can never
                        // letterbox the window inside it.
                        .object_fit(ObjectFit::Fill),
                )
        });
        div()
            .relative()
            .w(size.width)
            .h(size.height)
            .flex_none()
            .rounded(theme::r_4())
            .overflow_hidden()
            .when(raised, |d| d.shadow(theme::elev_float()))
            .when(!raised, |d| d.border_1().border_color(theme::line()))
            .child(capture)
            .child(
                img(Arc::clone(&view.render.image))
                    .size_full()
                    .object_fit(ObjectFit::Contain),
            )
            .children(crop)
            .children(highlights)
            .when(interactive, |d| {
                d.on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, _, cx| {
                        if this.pdf_text_down(event, cx) {
                            cx.stop_propagation();
                        }
                    }),
                )
                .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                    if this.pdf_text_drag(event, cx) {
                        cx.stop_propagation();
                    }
                }))
                .on_mouse_up(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseUpEvent, _, cx| {
                        this.pdf_text_up(cx);
                    }),
                )
                .on_mouse_up_out(
                    MouseButton::Left,
                    cx.listener(|this, _: &MouseUpEvent, _, cx| {
                        this.pdf_text_up(cx);
                    }),
                )
            })
            .into_any_element()
    }

    /// Starts a text selection at the character under the pointer. `false` when the page has no
    /// text layer or the point is outside it.
    fn pdf_text_down(&mut self, event: &MouseDownEvent, cx: &mut Context<Self>) -> bool {
        if !self.quick_look {
            return false;
        }
        // A zoomed page keeps the hand: dragging pans it, as it did before the text layer.
        // Text selection is the 100 % gesture.
        if self.doc_zoom() > 1. {
            return false;
        }
        let Some(PreviewBody::Pdf(view)) = self.preview.as_ref().map(|preview| &preview.body)
        else {
            return false;
        };
        let Some(text) = view.render.text.as_deref() else {
            return false;
        };
        let Some(index) = pdf_char_at(text, view.bounds.get(), event.position) else {
            return false;
        };
        if let Some(PreviewBody::Pdf(view)) = self.preview.as_mut().map(|preview| &mut preview.body)
        {
            view.selection = Some(PdfTextSelection {
                anchor: index,
                focus: index,
            });
        }
        cx.notify();
        true
    }

    /// Extends the selection while the left button is held.
    fn pdf_text_drag(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) -> bool {
        if !self.quick_look || event.pressed_button != Some(MouseButton::Left) {
            return false;
        }
        let Some(view) = self.preview.as_ref().map(|preview| &preview.body) else {
            return false;
        };
        let PreviewBody::Pdf(view) = view else {
            return false;
        };
        if view.selection.is_none() {
            return false;
        }
        let Some(text) = view.render.text.as_deref() else {
            return false;
        };
        let Some(index) = pdf_char_at(text, view.bounds.get(), event.position) else {
            return false;
        };
        if let Some(PreviewBody::Pdf(view)) = self.preview.as_mut().map(|preview| &mut preview.body)
        {
            if let Some(selection) = view.selection.as_mut() {
                if selection.focus != index {
                    selection.focus = index;
                    cx.notify();
                }
            }
        }
        true
    }

    fn pdf_text_up(&mut self, cx: &mut Context<Self>) {
        if self.quick_look
            && self
                .preview
                .as_ref()
                .is_some_and(|preview| matches!(&preview.body, PreviewBody::Pdf(_)))
        {
            cx.notify();
        }
    }

    /// Ctrl+A while Quick Look shows a PDF with text: selects the whole page. Returns whether it
    /// took the key.
    pub(super) fn pdf_select_all(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.quick_look {
            return false;
        }
        let Some(PreviewBody::Pdf(view)) = self.preview.as_mut().map(|preview| &mut preview.body)
        else {
            return false;
        };
        let Some(text) = view.render.text.as_deref() else {
            return false;
        };
        if text.chars.is_empty() {
            return false;
        }
        view.selection = Some(PdfTextSelection {
            anchor: 0,
            focus: text.chars.len() - 1,
        });
        cx.notify();
        true
    }

    /// Ctrl+C while text is selected: puts the selected characters on the clipboard instead of
    /// copying the file. Returns whether it took the key.
    pub(super) fn pdf_copy_selection(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.quick_look {
            return false;
        }
        let Some(PreviewBody::Pdf(view)) = self.preview.as_ref().map(|preview| &preview.body)
        else {
            return false;
        };
        let Some(selection) = view.selection else {
            return false;
        };
        let Some(text) = view.render.text.as_deref() else {
            return false;
        };
        let copied = pdf_selection_text(text, selection);
        if copied.is_empty() {
            return false;
        }
        if let Err(error) = self.services.shell.set_clipboard_text(&copied) {
            log::warn!("copying selected PDF text failed: {error}");
        }
        cx.notify();
        true
    }

    /// Clears a PDF text selection (Esc); returns whether there was one.
    pub(super) fn clear_pdf_selection(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(PreviewBody::Pdf(view)) = self.preview.as_mut().map(|preview| &mut preview.body)
        else {
            return false;
        };
        if view.selection.take().is_some() {
            cx.notify();
            true
        } else {
            false
        }
    }

    // ───────────────────────── Quick Look text ─────────────────────────

    /// The document Quick Look shows as text: it, whether its lines wrap, and the file's size.
    /// Markdown's source is its document too; the parsed page is what `PreviewBody::Markdown.doc`
    /// holds.
    pub(super) fn text_target(&self) -> Option<(&std::rc::Rc<text::TextDoc>, bool, u64)> {
        if !self.quick_look {
            return None;
        }
        let preview = self.preview.as_ref()?;
        match &preview.body {
            PreviewBody::Text {
                doc, inner: None, ..
            } => Some((doc, !Self::is_table_text(preview), preview.entry.size)),
            PreviewBody::Markdown { text, .. } => Some((text, true, preview.entry.size)),
            _ => None,
        }
    }

    /// Whether Quick Look shows text that can be selected or edited.
    pub(super) fn text_preview_open(&self) -> bool {
        self.text_target().is_some()
    }

    /// Whether Quick Look shows a Markdown page that is only being read (its source is not
    /// being edited): Ctrl+F has nothing to find there.
    pub(super) fn markdown_page_open(&self) -> bool {
        self.quick_look
            && matches!(
                self.preview.as_ref().map(|preview| &preview.body),
                Some(PreviewBody::Markdown { .. })
            )
            && !self.text_editing()
    }

    /// Whether Ctrl+F can search what is on screen: text, or Markdown while it is being edited
    /// (the rendered page has no find).
    pub(super) fn text_findable(&self) -> bool {
        if self.text_target().is_none() {
            return false;
        }
        match self.preview.as_ref().map(|preview| &preview.body) {
            Some(PreviewBody::Markdown { .. }) => self.text_editing(),
            _ => true,
        }
    }

    /// The Quick Look text document, when there is one.
    fn text_doc(&self) -> Option<&std::rc::Rc<text::TextDoc>> {
        self.text_target().map(|(doc, _, _)| doc)
    }

    /// Whether the platform's text input should go to the Quick Look editor this frame.
    pub(crate) fn text_can_type(&self) -> bool {
        self.text_editing() && self.text_find.is_none()
    }

    /// The platform's text input: replaces `range` (the marked range, or the selection) with
    /// `new_text`; `mark` keeps the new text as the composition the next update replaces.
    pub(super) fn text_ime_replace(
        &mut self,
        range_utf16: Option<std::ops::Range<usize>>,
        new_text: &str,
        mark: bool,
        cx: &mut Context<Self>,
    ) {
        if !self.text_editing() {
            return;
        }
        let Some(doc) = self.text_doc().cloned() else {
            return;
        };
        let (a, b) = if let Some(range) = range_utf16 {
            (doc.utf16_to_pos(range.start), doc.utf16_to_pos(range.end))
        } else if let Some(marked) = self.text_marked.clone() {
            (doc.utf16_to_pos(marked.start), doc.utf16_to_pos(marked.end))
        } else {
            let Some(sel) = self.look_text_sel else {
                return;
            };
            sel.ordered()
        };
        let Some(caret) = doc.edit_replace(a, b, new_text) else {
            return;
        };
        self.look_text_sel = Some(text::TextSel::caret(caret));
        if mark && !new_text.is_empty() {
            let start = doc.pos_to_utf16(a);
            self.text_marked = Some(start..start + new_text.encode_utf16().count());
        } else {
            self.text_marked = None;
        }
        self.text_reveal(caret.line, cx);
        cx.notify();
    }

    /// Whether the text buffer is being edited.
    pub(super) fn text_editing(&self) -> bool {
        self.look_text_edit && self.text_target().is_some_and(|(doc, _, _)| doc.editing())
    }

    /// Whether a text selection (not just a caret) is showing.
    pub(crate) fn text_has_selection(&self) -> bool {
        self.look_text_sel.is_some_and(|sel| !sel.is_empty())
    }

    /// Arrow Up/Down while editing: moves the caret instead of the list cursor.
    pub(super) fn text_key_vertical(
        &mut self,
        dy: i32,
        extend: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.text_editing() {
            return false;
        }
        self.text_move_vertical(dy, extend, cx);
        true
    }

    /// Page Up/Down while editing: a screen of lines, two rows short of a jump.
    pub(super) fn text_key_page(
        &mut self,
        down: bool,
        extend: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.text_editing() {
            return false;
        }
        let line_h = text::text_row_height(self.doc_zoom());
        let rows = (self.look_scroll.bounds().size.height / line_h).floor() as i32 - 2;
        let rows = rows.max(1);
        self.text_move_vertical(if down { rows } else { -rows }, extend, cx);
        true
    }

    /// Home / End (with `whole`: Ctrl+Home / Ctrl+End, the ends of the text).
    pub(super) fn text_key_edge(
        &mut self,
        end: bool,
        whole: bool,
        extend: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.text_editing() {
            return false;
        }
        self.text_move_edge(end, whole, extend, cx);
        true
    }

    /// Left / Right (with `word`: Ctrl+Left / Ctrl+Right).
    pub(super) fn text_key_horizontal(
        &mut self,
        dx: i32,
        word: bool,
        extend: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.text_editing() {
            return false;
        }
        self.text_move_horizontal(dx, word, extend, cx);
        true
    }

    /// Esc over Quick Look's text: the caret goes first, then the selection; `false` when there
    /// is nothing left for Esc to clear here.
    pub(super) fn text_key_escape(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.text_preview_open() {
            return false;
        }
        if self.text_editing() {
            self.look_text_edit = false;
            self.look_text_drag = None;
            self.leave_markdown_edit();
            cx.notify();
            return true;
        }
        if self.look_text_sel.take().is_some() {
            self.look_text_drag = None;
            cx.notify();
            return true;
        }
        false
    }

    /// Keys while editing that the list's bindings don't take: Shift+arrows and Shift+Home/End,
    /// Delete, word jumps and deletes with Ctrl, Shift+Enter, and the typed characters.
    pub(super) fn text_key_edit(&mut self, ks: &gpui::Keystroke, cx: &mut Context<Self>) {
        let key = ks.key.as_str();
        let shift = ks.modifiers.shift;
        if ks.modifiers.control {
            match key {
                "backspace" => {
                    self.text_backspace(true, cx);
                }
                "delete" => {
                    self.text_delete(true, cx);
                }
                "left" => self.text_move_horizontal(-1, true, shift, cx),
                "right" => self.text_move_horizontal(1, true, shift, cx),
                "home" => self.text_move_edge(false, true, shift, cx),
                "end" => self.text_move_edge(true, true, shift, cx),
                // Ctrl+A, C, F, S, Z and Y are bound actions.
                _ => {}
            }
            return;
        }
        match key {
            "left" if shift => self.text_move_horizontal(-1, false, true, cx),
            "right" if shift => self.text_move_horizontal(1, false, true, cx),
            "home" if shift => self.text_move_edge(false, false, true, cx),
            "end" if shift => self.text_move_edge(true, false, true, cx),
            "delete" => {
                self.text_delete(false, cx);
            }
            "enter" if shift => {
                self.text_insert("\n", cx);
            }
            // Focus moves on: Tab is not a character here.
            "tab" => {}
            // Plain Enter, Backspace, the arrows, Home/End and Esc come in as actions.
            "enter" | "backspace" | "left" | "right" | "up" | "down" | "home" | "end"
            | "escape" | "pageup" | "pagedown" => {}
            _ => {
                if let Some(text) = ks.key_char.as_deref()
                    && !text.is_empty()
                    && !text.chars().any(char::is_control)
                {
                    self.text_insert(text, cx);
                }
            }
        }
    }

    /// Places the selection or caret and repaints.
    pub(super) fn text_set_selection(&mut self, sel: text::TextSel, cx: &mut Context<Self>) {
        self.look_text_sel = Some(sel);
        self.text_reveal(sel.head.line, cx);
        cx.notify();
    }

    /// Scrolls the view so `line` is visible, with two rows of context around it.
    fn text_reveal(&mut self, line: usize, cx: &mut Context<Self>) {
        if self.rich_ready() {
            self.rich_reveal(line, cx);
            return;
        }
        let Some((doc, wrap, _)) = self.text_target() else {
            return;
        };
        let zoom = self.doc_zoom();
        let row = text::text_row_of(doc, zoom, wrap, line);
        let line_h = text::text_row_height(zoom);
        let top = text::text_pad(zoom) + line_h * row as f32;
        let view = self.look_scroll.bounds();
        if view.size.height <= Pixels::ZERO {
            return;
        }
        let offset = self.look_scroll.offset();
        let shown = -offset.y;
        let margin = line_h * 2.;
        let want = if top - margin < shown {
            top - margin
        } else if top + line_h + margin > shown + view.size.height {
            top + line_h + margin - view.size.height
        } else {
            return;
        };
        // The text's own scroll range, not the stage's: the stage is the viewport, so its height
        // says nothing about how far the text can scroll.
        let max = self.look_scroll.max_offset().y.max(Pixels::ZERO);
        self.look_scroll
            .set_offset(point(offset.x, (-want).clamp(-max, Pixels::ZERO)));
        cx.notify();
    }

    /// A click in the text: place the caret, select a word (double) or a line (triple), or extend
    /// the selection with Shift. `false` when the point is outside the text.
    pub(super) fn text_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((doc, wrap, _)) = self.text_target() else {
            return false;
        };
        let doc = std::rc::Rc::clone(doc);
        let zoom = self.doc_zoom();
        let Some(pos) =
            text::text_pos_at(&doc, zoom, wrap, &self.look_scroll, window, event.position)
        else {
            return false;
        };
        let mut sel = match event.click_count {
            0 | 1 => text::TextSel::caret(pos),
            2 => {
                let len = doc.loaded_len(pos.line).unwrap_or(0);
                let body = doc.line_text(pos.line).unwrap_or_default();
                let (start, end) = text::word_at(&body, pos.col.min(len));
                text::TextSel {
                    anchor: text::TextPos::new(pos.line, start),
                    head: text::TextPos::new(pos.line, end),
                }
            }
            _ => {
                let next = (pos.line + 1).min(doc.count().saturating_sub(1));
                text::TextSel {
                    anchor: text::TextPos::new(pos.line, 0),
                    head: text::TextPos::new(next, if next == pos.line { usize::MAX } else { 0 }),
                }
            }
        };
        if event.modifiers.shift
            && let Some(old) = self.look_text_sel
        {
            sel.anchor = old.anchor;
        }
        self.look_text_drag = Some(sel);
        self.text_set_selection(sel, cx);
        true
    }

    /// Extends the selection while the left button is held.
    pub(super) fn text_mouse_drag(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if event.pressed_button != Some(MouseButton::Left) {
            return false;
        }
        let Some(anchor) = self.look_text_drag.map(|drag| drag.anchor) else {
            return false;
        };
        let Some((doc, wrap, _)) = self.text_target() else {
            return false;
        };
        let doc = std::rc::Rc::clone(doc);
        let zoom = self.doc_zoom();
        let Some(pos) =
            text::text_pos_at(&doc, zoom, wrap, &self.look_scroll, window, event.position)
        else {
            return false;
        };
        if self.look_text_sel == Some(text::TextSel { anchor, head: pos }) {
            return true;
        }
        self.look_text_sel = Some(text::TextSel { anchor, head: pos });
        cx.notify();
        true
    }

    /// The button was released: the drag is over (the selection stays).
    pub(super) fn text_mouse_up(&mut self) {
        self.look_text_drag = None;
    }

    /// Ctrl+A: selects the whole text.
    pub(super) fn text_select_all(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((doc, _, _)) = self.text_target() else {
            return false;
        };
        let count = doc.count();
        if count == 0 {
            return false;
        }
        let sel = text::TextSel {
            anchor: text::TextPos::new(0, 0),
            head: text::TextPos::new(count - 1, usize::MAX),
        };
        self.look_text_drag = None;
        self.look_text_sel = Some(sel);
        cx.notify();
        true
    }

    /// Ctrl+C with text selected: puts the characters on the clipboard instead of copying the
    /// file. `false` when there is no selection to copy.
    pub(super) fn text_copy_selection(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.text_has_selection() {
            return false;
        }
        let Some((doc, _, _)) = self.text_target() else {
            return false;
        };
        let Some(sel) = self.look_text_sel else {
            return false;
        };
        let (a, b) = sel.ordered();
        if a == b {
            return false;
        }
        let doc = std::rc::Rc::clone(doc);
        match doc.text_in(a, b) {
            Some(text) if !text.is_empty() => {
                let text = text.replace('\n', "\r\n");
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
                true
            }
            Some(_) => true,
            None => {
                // Part of the selection hasn't been read yet: read the file and copy what it
                // holds when the read lands.
                self.text_copy_async(a, b, cx);
                true
            }
        }
    }

    /// Reads the selected lines in the background (a selection past the blocks in memory) and
    /// copies them when they arrive.
    fn text_copy_async(&mut self, a: text::TextPos, b: text::TextPos, cx: &mut Context<Self>) {
        let Some(preview) = self.preview.as_ref() else {
            return;
        };
        let path = preview.path.clone();
        let generation = match &preview.body {
            PreviewBody::Text { doc, .. } | PreviewBody::Markdown { text: doc, .. } => {
                doc.generation
            }
            _ => return,
        };
        let token = self.look_text_copy.wrapping_add(1);
        self.look_text_copy = token;
        let fs = std::sync::Arc::clone(&self.services.fs);
        let shell = std::sync::Arc::clone(&self.services.shell);
        let tx = self.events_tx.clone();
        text::copy_in_background(text::CopyJob {
            path,
            fs,
            shell,
            tx,
            generation,
            token,
            start: a,
            end: b,
        });
        let _ = cx;
    }

    /// Ctrl+V: pastes the clipboard's text at the caret, one line break style.
    pub(super) fn text_paste(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.text_editing() {
            return false;
        }
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else {
            return true;
        };
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        self.text_insert(&text, cx);
        true
    }

    /// Ctrl+E: starts or leaves editing the text in Quick Look.
    pub(super) fn text_toggle_edit(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.text_preview_open() {
            return false;
        }
        if self.look_text_edit {
            self.look_text_edit = false;
            self.leave_markdown_edit();
            cx.notify();
            return true;
        }
        if self
            .preview
            .as_ref()
            .is_some_and(|preview| arke_core::remote::is_remote(&preview.path))
        {
            self.notice = Some(t!("preview.edit_remote").into_owned());
            cx.notify();
            return true;
        }
        let Some((doc, _, size)) = self.text_target() else {
            return false;
        };
        let doc = std::rc::Rc::clone(doc);
        match doc.begin_edit(size) {
            text::EditStart::Ready => {
                self.text_edit_began(cx);
                let markdown = self
                    .preview
                    .as_ref()
                    .is_some_and(|preview| matches!(&preview.body, PreviewBody::Markdown { .. }));
                if markdown && !self.rich_ready() {
                    self.notice = Some(t!("preview.rich_unavailable").into_owned());
                }
            }
            text::EditStart::Loading => {
                self.notice = Some(t!("preview.edit_loading").into_owned());
                cx.notify();
            }
            text::EditStart::TooBig => {
                self.notice = Some(t!("preview.edit_too_big").into_owned());
                cx.notify();
            }
            text::EditStart::Unavailable => {
                self.notice = Some(t!("preview.edit_unavailable").into_owned());
                cx.notify();
            }
        }
        true
    }

    /// The whole file is in memory: show the caret and start taking keys.
    pub(super) fn text_edit_began(&mut self, cx: &mut Context<Self>) {
        self.look_text_edit = true;
        let caret = self
            .look_text_sel
            .map_or(text::TextPos::new(0, 0), |sel| sel.head);
        self.look_text_sel = Some(text::TextSel::caret(caret));
        self.text_reveal(caret.line, cx);
        cx.notify();
    }

    /// The caret (or selection head) and the line it is on.
    fn text_caret(&self) -> Option<text::TextPos> {
        self.look_text_sel.map(|sel| sel.head)
    }

    pub(super) fn text_line(&self, line: usize) -> (String, usize) {
        let Some((doc, _, _)) = self.text_target() else {
            return (String::new(), 0);
        };
        let text = doc.line_text(line).unwrap_or_default();
        let len = text.len();
        (text, len)
    }

    /// Moves the caret by `dx` characters on its line, or by words when `word`.
    fn text_move_horizontal(&mut self, dx: i32, word: bool, extend: bool, cx: &mut Context<Self>) {
        let Some(caret) = self.text_caret() else {
            return;
        };
        let (text, len) = self.text_line(caret.line);
        let col = caret.col.min(len);
        let col = if word {
            if dx < 0 {
                text::prev_word(&text, col)
            } else {
                text::next_word(&text, col)
            }
        } else if dx < 0 {
            text::prev_char(&text, col)
        } else {
            text::next_char(&text, col)
        };
        self.text_move_to(text::TextPos::new(caret.line, col), extend, cx);
    }

    /// Moves the caret a line up or down, keeping its column where the line is that long.
    fn text_move_vertical(&mut self, dy: i32, extend: bool, cx: &mut Context<Self>) {
        let Some(caret) = self.text_caret() else {
            return;
        };
        let count = self.text_target().map_or(0, |(doc, _, _)| doc.count());
        if count == 0 {
            return;
        }
        let line = if dy < 0 {
            caret.line.saturating_sub(1)
        } else {
            (caret.line + 1).min(count - 1)
        };
        let (_, len) = self.text_line(line);
        self.text_move_to(text::TextPos::new(line, caret.col.min(len)), extend, cx);
    }

    fn text_move_to(&mut self, pos: text::TextPos, extend: bool, cx: &mut Context<Self>) {
        let anchor = if extend {
            self.look_text_sel.map_or(pos, |sel| sel.anchor)
        } else {
            pos
        };
        self.look_text_sel = Some(text::TextSel { anchor, head: pos });
        self.text_reveal(pos.line, cx);
        cx.notify();
    }

    /// Home / End (Ctrl goes to the start or end of the text).
    fn text_move_edge(&mut self, end: bool, whole: bool, extend: bool, cx: &mut Context<Self>) {
        let Some(caret) = self.text_caret() else {
            return;
        };
        let count = self.text_target().map_or(0, |(doc, _, _)| doc.count());
        let (line, col) = if whole {
            let line = if end { count.saturating_sub(1) } else { 0 };
            (line, if end { usize::MAX } else { 0 })
        } else {
            (caret.line, if end { usize::MAX } else { 0 })
        };
        self.text_move_to(text::TextPos::new(line, col), extend, cx);
    }

    /// Replaces the selection with `text` (typing, Enter, a paste). `false` when not editing.
    pub(super) fn text_insert(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        if !self.text_editing() {
            return false;
        }
        let Some(sel) = self.look_text_sel else {
            return false;
        };
        let Some((doc, _, _)) = self.text_target() else {
            return false;
        };
        let doc = std::rc::Rc::clone(doc);
        let (a, b) = sel.ordered();
        let Some(caret) = doc.edit_replace(a, b, text) else {
            return false;
        };
        self.look_text_sel = Some(text::TextSel::caret(caret));
        self.text_reveal(caret.line, cx);
        cx.notify();
        true
    }

    /// Backspace: deletes the selection, or the character (word) before the caret.
    pub(super) fn text_backspace(&mut self, word: bool, cx: &mut Context<Self>) -> bool {
        if !self.text_editing() {
            return false;
        }
        let Some(sel) = self.look_text_sel else {
            return false;
        };
        let (a, b) = sel.ordered();
        if a != b {
            return self.text_insert("", cx);
        }
        let Some(caret) = self.text_caret() else {
            return false;
        };
        if caret.line == 0 && caret.col == 0 {
            return false;
        }
        let (text, len) = self.text_line(caret.line);
        if caret.col == 0 {
            // Join with the line above at its end.
            let (above, above_len) = self.text_line(caret.line - 1);
            let _ = text;
            self.text_replace(
                text::TextPos::new(caret.line - 1, above_len),
                text::TextPos::new(caret.line, 0),
                "",
                cx,
            );
            let _ = above;
            return true;
        }
        let col = caret.col.min(len);
        let from = if word {
            text::prev_word(&text, col)
        } else {
            text::prev_char(&text, col)
        };
        self.text_replace(
            text::TextPos::new(caret.line, from),
            text::TextPos::new(caret.line, col),
            "",
            cx,
        )
    }

    /// Delete: deletes the selection, or the character after the caret.
    pub(super) fn text_delete(&mut self, word: bool, cx: &mut Context<Self>) -> bool {
        if !self.text_editing() {
            return false;
        }
        let Some(sel) = self.look_text_sel else {
            return false;
        };
        let (a, b) = sel.ordered();
        if a != b {
            return self.text_insert("", cx);
        }
        let Some(caret) = self.text_caret() else {
            return false;
        };
        let (text, len) = self.text_line(caret.line);
        let count = self.text_target().map_or(0, |(doc, _, _)| doc.count());
        if caret.col >= len && caret.line + 1 >= count {
            return false;
        }
        let to = if caret.col >= len {
            text::TextPos::new(caret.line + 1, 0)
        } else {
            let to = if word {
                text::next_word(&text, caret.col)
            } else {
                text::next_char(&text, caret.col)
            };
            text::TextPos::new(caret.line, to)
        };
        self.text_replace(
            text::TextPos::new(caret.line, caret.col.min(len)),
            to,
            "",
            cx,
        )
    }

    fn text_replace(
        &mut self,
        a: text::TextPos,
        b: text::TextPos,
        text: &str,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((doc, _, _)) = self.text_target() else {
            return false;
        };
        let doc = std::rc::Rc::clone(doc);
        let Some(caret) = doc.edit_replace(a, b, text) else {
            return false;
        };
        self.look_text_sel = Some(text::TextSel::caret(caret));
        self.text_reveal(caret.line, cx);
        cx.notify();
        true
    }

    /// Ctrl+Z / Ctrl+Y.
    pub(super) fn text_undo(&mut self, redo: bool, cx: &mut Context<Self>) -> bool {
        if !self.text_editing() {
            return false;
        }
        let Some((doc, _, _)) = self.text_target() else {
            return false;
        };
        let doc = std::rc::Rc::clone(doc);
        let caret = if redo {
            doc.edit_redo()
        } else {
            doc.edit_undo()
        };
        let Some(caret) = caret else {
            return true;
        };
        self.look_text_sel = Some(text::TextSel::caret(caret));
        self.text_reveal(caret.line, cx);
        cx.notify();
        true
    }

    /// Ctrl+S: writes the buffer back in the file's own encoding.
    pub(super) fn text_save(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.text_editing() || self.look_text_saving {
            return false;
        }
        let Some(preview) = self.preview.as_ref() else {
            return false;
        };
        let (path, generation, body) = match &preview.body {
            PreviewBody::Text { doc, .. } | PreviewBody::Markdown { text: doc, .. } => (
                preview.path.clone(),
                doc.generation,
                doc.edit_bytes(self.services.shell.as_ref()),
            ),
            _ => return false,
        };
        let Some(bytes) = body else {
            return false;
        };
        let fs = std::sync::Arc::clone(&self.services.fs);
        let tx = self.events_tx.clone();
        self.look_text_saving = true;
        text::save_in_background(fs, path, bytes, generation, tx);
        cx.notify();
        true
    }

    /// The save came back: clear the modified mark, or say why it failed.
    pub(super) fn handle_text_saved(
        &mut self,
        generation: u64,
        result: Result<(), String>,
        cx: &mut Context<Self>,
    ) {
        self.look_text_saving = false;
        let Some(preview) = self.preview.as_mut() else {
            return;
        };
        // Which page the buffer backs, so a saved Markdown file can be re-rendered below.
        let markdown = match &preview.body {
            PreviewBody::Text { doc, .. } if doc.generation == generation => {
                doc.edit_saved();
                false
            }
            PreviewBody::Markdown { text, .. } if text.generation == generation => {
                text.edit_saved();
                true
            }
            _ => return,
        };
        match result {
            Ok(()) => {
                self.notice = Some(t!("preview.saved").into_owned());
                if markdown {
                    self.markdown_rerender_from_buffer();
                }
            }
            Err(error) => {
                self.error = Some(t!("preview.save_failed", error = error).into_owned());
            }
        }
        cx.notify();
    }

    /// Saves nothing but has unsaved text: the close guard asks before Quick Look goes.
    pub(crate) fn text_has_unsaved(&self) -> bool {
        self.text_target()
            .is_some_and(|(doc, _, _)| doc.editing() && doc.edit_dirty())
    }

    /// Throws the edit buffer away (the preview is closing).
    pub(super) fn text_discard_edit(&mut self) {
        if let Some((doc, _, _)) = self.text_target() {
            doc.edit_discard();
        }
        self.look_text_edit = false;
        self.look_text_sel = None;
        self.look_text_drag = None;
    }

    /// Leaving Markdown's source view: the find bar belonged to the source, and the page follows
    /// the buffer.
    fn leave_markdown_edit(&mut self) {
        if matches!(
            self.preview.as_ref().map(|preview| &preview.body),
            Some(PreviewBody::Markdown { .. })
        ) {
            self.drop_text_find();
        }
        self.reset_rich();
        self.markdown_rerender_from_buffer();
    }

    /// Drops the find bar without moving focus (the editor keeps it).
    fn drop_text_find(&mut self) {
        if let Some(find) = self.text_find.take() {
            find.cancel
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// The page follows the source buffer when editing ends or the file is saved: re-parse what
    /// the buffer holds, so the reading view shows the text the user just saw. The file itself is
    /// untouched until Ctrl+S.
    fn markdown_rerender_from_buffer(&mut self) {
        let Some(preview) = self.preview.as_mut() else {
            return;
        };
        let PreviewBody::Markdown { doc, text } = &mut preview.body else {
            return;
        };
        if !text.editing() {
            return;
        }
        let count = text.count().min(TEXT_LINES);
        let mut lines = Vec::with_capacity(count);
        for line in 0..count {
            let Some(text) = text.line_text(line) else {
                return;
            };
            lines.push(text);
        }
        *doc = Arc::new(markdown_doc(&lines.join("\n")));
    }

    // ───────────────────────── Quick Look text find ─────────────────────────

    /// Ctrl+F over a text preview: opens the find bar (or focuses it again).
    pub(super) fn open_text_find(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.text_findable() {
            return false;
        }
        if let Some(find) = self.text_find.as_ref() {
            let focus = find.input.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
            cx.notify();
            return true;
        }
        let input = cx.new(|cx| crate::text_input::TextInput::new(t!("preview.find_in"), cx));
        let focus = input.read(cx).focus_handle(cx);
        let subscription = cx.subscribe_in(
            &input,
            window,
            |this, _, event: &crate::text_input::InputEvent, window, cx| match event {
                crate::text_input::InputEvent::Changed => this.text_find_changed(true, cx),
                crate::text_input::InputEvent::Confirm => this.text_find_step(true, cx),
                crate::text_input::InputEvent::Cancel => this.close_text_find(window, cx),
            },
        );
        self.text_find = Some(TextFind {
            input,
            query: String::new(),
            hits: Vec::new(),
            current: 0,
            scan: 0,
            cancel: std::sync::Arc::default(),
            _subscriptions: vec![subscription],
        });
        window.focus(&focus, cx);
        cx.notify();
        true
    }

    /// The query changed: find it again (in the buffer while editing, in the file when reading).
    fn text_find_changed(&mut self, select_first: bool, cx: &mut Context<Self>) {
        let query = self
            .text_find
            .as_ref()
            .map(|find| find.input.read(cx).text().trim().to_string())
            .unwrap_or_default();
        let Some(find) = self.text_find.as_mut() else {
            return;
        };
        find.query.clone_from(&query);
        find.current = 0;
        find.cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        find.cancel = std::sync::Arc::default();
        find.scan = find.scan.wrapping_add(1);
        find.hits.clear();
        let scan = find.scan;
        let cancel = std::sync::Arc::clone(&find.cancel);
        if query.is_empty() {
            cx.notify();
            return;
        }
        if let Some((doc, _, _)) = self.text_target()
            && doc.editing()
        {
            let hits = doc.find_in_buffer(&query).unwrap_or_default();
            if let Some(find) = self.text_find.as_mut() {
                find.hits = hits;
            }
            if select_first {
                self.text_find_select_current(cx);
            }
            cx.notify();
            return;
        }
        let Some(preview) = self.preview.as_ref() else {
            return;
        };
        let path = preview.path.clone();
        let generation = match &preview.body {
            PreviewBody::Text { doc, .. } | PreviewBody::Markdown { text: doc, .. } => {
                doc.generation
            }
            _ => return,
        };
        let job = text::FindJob {
            path,
            fs: std::sync::Arc::clone(&self.services.fs),
            shell: std::sync::Arc::clone(&self.services.shell),
            tx: self.events_tx.clone(),
            generation,
            id: scan,
            query,
            cancel,
        };
        text::find_in_background(job);
        cx.notify();
    }

    /// Hits for the current query landed (from the background scan).
    pub(super) fn text_find_found(
        &mut self,
        id: u64,
        hits: Vec<text::TextHit>,
        cx: &mut Context<Self>,
    ) {
        let Some(find) = self.text_find.as_mut() else {
            return;
        };
        if find.scan != id {
            return;
        }
        find.hits = hits;
        find.current = 0;
        self.text_find_select_current(cx);
        cx.notify();
    }

    /// Selects the hit the find bar is on and scrolls it into view.
    fn text_find_select_current(&mut self, cx: &mut Context<Self>) {
        let Some(find) = self.text_find.as_ref() else {
            return;
        };
        let Some(hit) = find.hits.get(find.current).copied() else {
            return;
        };
        self.look_text_sel = Some(text::TextSel {
            anchor: text::TextPos::new(hit.line, hit.start),
            head: text::TextPos::new(hit.line, hit.end),
        });
        self.text_reveal(hit.line, cx);
        cx.notify();
    }

    /// Enter, Shift+Enter or the arrows: step through the hits, wrapping.
    fn text_find_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(find) = self.text_find.as_mut() else {
            return;
        };
        if find.hits.is_empty() {
            return;
        }
        let len = find.hits.len();
        find.current = if forward {
            (find.current + 1) % len
        } else {
            (find.current + len - 1) % len
        };
        self.text_find_select_current(cx);
    }

    /// Esc or the close button: the bar and its highlights go.
    pub(super) fn close_text_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(find) = self.text_find.take() {
            find.cancel
                .store(true, std::sync::atomic::Ordering::Relaxed);
            self.look_text_sel = None;
            self.look_text_drag = None;
            window.focus(&self.list_focus, cx);
            cx.notify();
        }
    }

    /// The find bar floating over the text.
    pub(super) fn text_find_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(find) = self.text_find.as_ref() else {
            return div().into_any_element();
        };
        let total = find.hits.len();
        let position = if total == 0 {
            if find.query.is_empty() {
                String::new()
            } else {
                t!("preview.no_matches").into_owned()
            }
        } else {
            format!("{} / {total}", find.current + 1)
        };
        div()
            .absolute()
            .top(px(10.))
            .left(px(0.))
            .right(px(0.))
            .flex()
            .justify_center()
            .child(
                div()
                    .debug_selector(|| "ql-text-find".into())
                    .flex()
                    .items_center()
                    .gap(theme::s_6())
                    .px(theme::s_8())
                    .py(theme::s_4())
                    .rounded(theme::R_FULL)
                    .bg(theme::card())
                    .shadow(theme::elev_float())
                    .child(div().w(px(220.)).child(find.input.clone()))
                    .child(
                        div()
                            .min_w(px(52.))
                            .text_size(theme::fs_12())
                            .text_color(theme::text_muted())
                            .child(position),
                    )
                    .child(Self::pdf_find_button(
                        "ql-text-find-prev",
                        "↑",
                        cx,
                        |this, cx| this.text_find_step(false, cx),
                    ))
                    .child(Self::pdf_find_button(
                        "ql-text-find-next",
                        "↓",
                        cx,
                        |this, cx| this.text_find_step(true, cx),
                    ))
                    .child(
                        div()
                            .id("ql-text-find-close")
                            .size(px(22.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .rounded(theme::R_FULL)
                            .cursor_pointer()
                            .hover(|style| style.bg(theme::wash_strong()))
                            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.close_text_find(window, cx);
                            }))
                            .child("×"),
                    ),
            )
            .into_any_element()
    }

    /// Closes the outline panel (Esc); returns whether it was open.
    pub(super) fn close_pdf_outline(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(PreviewBody::Pdf(view)) = self.preview.as_ref().map(|preview| &preview.body)
        else {
            return false;
        };
        if !view.outline_open {
            return false;
        }
        if let Some(PreviewBody::Pdf(view)) = self.preview.as_mut().map(|preview| &mut preview.body)
        {
            view.outline_open = false;
        }
        cx.notify();
        true
    }

    /// Shows or hides the outline panel over a PDF that has bookmarks.
    pub(super) fn toggle_pdf_outline(&mut self, cx: &mut Context<Self>) {
        let Some(PreviewBody::Pdf(view)) = self.preview.as_mut().map(|preview| &mut preview.body)
        else {
            return;
        };
        if view.render.outline.is_empty() {
            return;
        }
        view.outline_open = !view.outline_open;
        cx.notify();
    }

    /// Follows a bookmark: turns to its page and closes the outline.
    fn pdf_outline_go(&mut self, page: u32, cx: &mut Context<Self>) {
        if let Some(PreviewBody::Pdf(view)) = self.preview.as_mut().map(|preview| &mut preview.body)
        {
            view.outline_open = false;
        }
        self.request_pdf_page(page, cx);
    }

    /// Ctrl+F while Quick Look shows a PDF: opens the find bar (or focuses it). `false` when the
    /// key should still go to the list filter.
    pub(super) fn open_pdf_find(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.quick_look {
            return;
        }
        let has_text = self.preview.as_ref().is_some_and(
            |preview| matches!(&preview.body, PreviewBody::Pdf(view) if view.render.text.is_some()),
        );
        if !has_text {
            return;
        }
        if let Some(find) = self.pdf_find.as_ref() {
            let focus = find.input.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
            cx.notify();
            return;
        }
        let input = cx.new(|cx| crate::text_input::TextInput::new("Find in page", cx));
        let focus = input.read(cx).focus_handle(cx);
        let subscription = cx.subscribe_in(
            &input,
            window,
            |this, _, event: &crate::text_input::InputEvent, window, cx| match event {
                crate::text_input::InputEvent::Changed => this.pdf_find_changed(cx),
                crate::text_input::InputEvent::Confirm => this.pdf_find_step(true, cx),
                crate::text_input::InputEvent::Cancel => this.close_pdf_find(window, cx),
            },
        );
        self.pdf_find = Some(PdfFind {
            input,
            query: String::new(),
            matches: Vec::new(),
            current: 0,
            _subscriptions: vec![subscription],
        });
        window.focus(&focus, cx);
        cx.notify();
    }

    /// The find query changed: recompute hits on the page and select the first.
    fn pdf_find_changed(&mut self, cx: &mut Context<Self>) {
        let query = self
            .pdf_find
            .as_ref()
            .map(|find| find.input.read(cx).text().trim().to_string())
            .unwrap_or_default();
        let matches = self.pdf_page_find(&query);
        if let Some(find) = self.pdf_find.as_mut() {
            find.query = query;
            find.matches.clone_from(&matches);
            find.current = 0;
        }
        if let Some(PreviewBody::Pdf(view)) = self.preview.as_mut().map(|preview| &mut preview.body)
        {
            view.find_matches.clone_from(&matches);
            view.selection = matches.first().copied();
        }
        cx.notify();
    }

    fn pdf_page_find(&self, query: &str) -> Vec<PdfTextSelection> {
        let Some(PreviewBody::Pdf(view)) = self.preview.as_ref().map(|preview| &preview.body)
        else {
            return Vec::new();
        };
        let Some(text) = view.render.text.as_deref() else {
            return Vec::new();
        };
        pdf_find_matches(text, query)
    }

    /// Enter or the next/previous buttons: step through this page's hits, wrapping.
    fn pdf_find_step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let Some(find) = self.pdf_find.as_ref() else {
            return;
        };
        if find.matches.is_empty() {
            return;
        }
        let len = find.matches.len();
        let current = if forward {
            (find.current + 1) % len
        } else {
            (find.current + len - 1) % len
        };
        let selection = find.matches[current];
        if let Some(find) = self.pdf_find.as_mut() {
            find.current = current;
        }
        if let Some(PreviewBody::Pdf(view)) = self.preview.as_mut().map(|preview| &mut preview.body)
        {
            view.selection = Some(selection);
        }
        cx.notify();
    }

    pub(super) fn close_pdf_find(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.pdf_find.take().is_some() {
            if let Some(PreviewBody::Pdf(view)) =
                self.preview.as_mut().map(|preview| &mut preview.body)
            {
                view.find_matches.clear();
                view.selection = None;
            }
            cx.notify();
        }
    }

    /// A new page arrived while the find bar is open: run the query on its text layer.
    fn pdf_find_refresh(&mut self, cx: &mut Context<Self>) {
        if self.pdf_find.is_none() {
            return;
        }
        self.pdf_find_changed(cx);
    }

    /// The find bar floating over the stage, above the page.
    fn pdf_find_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(find) = self.pdf_find.as_ref() else {
            return div().into_any_element();
        };
        let total = find.matches.len();
        let position = if total == 0 {
            if find.query.is_empty() {
                String::new()
            } else {
                "No matches".to_string()
            }
        } else {
            format!("{} of {}", find.current + 1, total)
        };
        div()
            .absolute()
            .top(px(10.))
            .left(px(0.))
            .right(px(0.))
            .flex()
            .justify_center()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_6())
                    .px(theme::s_8())
                    .py(theme::s_4())
                    .rounded(theme::R_FULL)
                    .bg(theme::card())
                    .shadow(theme::elev_float())
                    .child(div().w(px(220.)).child(find.input.clone()))
                    .child(
                        div()
                            .min_w(px(52.))
                            .text_size(theme::fs_12())
                            .text_color(theme::text_muted())
                            .child(position),
                    )
                    .child(Self::pdf_find_button(
                        "ql-find-prev",
                        "↑",
                        cx,
                        |this, cx| {
                            this.pdf_find_step(false, cx);
                        },
                    ))
                    .child(Self::pdf_find_button(
                        "ql-find-next",
                        "↓",
                        cx,
                        |this, cx| {
                            this.pdf_find_step(true, cx);
                        },
                    ))
                    .child(Self::pdf_find_button(
                        "ql-find-close",
                        "×",
                        cx,
                        |this, cx| {
                            this.pdf_find.take();
                            if let Some(PreviewBody::Pdf(view)) =
                                this.preview.as_mut().map(|preview| &mut preview.body)
                            {
                                view.find_matches.clear();
                                view.selection = None;
                            }
                            cx.notify();
                        },
                    )),
            )
            .into_any_element()
    }

    fn pdf_find_button(
        id: &'static str,
        label: &'static str,
        cx: &mut Context<Self>,
        action: fn(&mut Self, &mut Context<Self>),
    ) -> AnyElement {
        div()
            .id(id)
            .size(px(22.))
            .flex()
            .items_center()
            .justify_center()
            .rounded(theme::R_FULL)
            .cursor_pointer()
            .hover(|style| style.bg(theme::wash_strong()))
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| action(this, cx)))
            .child(label)
            .into_any_element()
    }

    /// Floating page control over a multi-page PDF: previous, "Page 2 of 14", next.
    fn page_controls(view: &PdfView, cx: &mut Context<Self>) -> AnyElement {
        let page = view.pending.map_or(view.page, |(page, _, _)| page);
        let pages = view.render.pages;
        let label = view
            .render
            .labels
            .get(page as usize)
            .filter(|label| !label.is_empty())
            .cloned()
            .unwrap_or_else(|| arke_core::format::format_count(page as usize + 1));
        Self::page_pill(
            t!(
                "preview.page_of",
                page = label,
                pages = arke_core::format::format_count(pages as usize)
            )
            .into_owned(),
            (page > 0, page + 1 < pages),
            [
                ("ql-prev-page", t!("preview.prev_page").into_owned()),
                ("ql-next-page", t!("preview.next_page").into_owned()),
            ],
            !view.render.outline.is_empty(),
            cx,
        )
    }

    /// Floating previous / `label` / next pill at the bottom of the stage; the buttons turn pages
    /// like ← and →. `can` enables previous and next, `buttons` gives their ids and tooltips.
    /// `contents` adds the outline button when the document has bookmarks.
    pub(super) fn page_pill(
        label: String,
        can: (bool, bool),
        buttons: [(&'static str, String); 2],
        contents: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let [(prev_id, prev_tip), (next_id, next_tip)] = buttons;
        floating(
            div()
                .id("ql-pages")
                .child(super::ghost_button(
                    prev_id,
                    crate::assets::Icon::ArrowLeft,
                    can.0,
                    prev_tip,
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.turn_pdf_page(PageTurn::Prev, cx);
                    }),
                ))
                .child(
                    div()
                        .min_w(crate::theme::scaled_px(96.))
                        .px(theme::s_4())
                        .flex()
                        .justify_center()
                        .child(label),
                )
                .when(contents, |pill| {
                    pill.child(super::ghost_button(
                        "ql-pdf-outline",
                        crate::assets::Icon::ViewList,
                        true,
                        t!("preview.pdf_contents").into_owned(),
                        cx.listener(|this, _: &ClickEvent, _, cx| {
                            this.toggle_pdf_outline(cx);
                        }),
                    ))
                })
                .child(super::ghost_button(
                    next_id,
                    crate::assets::Icon::ArrowRight,
                    can.1,
                    next_tip,
                    cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.turn_pdf_page(PageTurn::Next, cx);
                    }),
                )),
            false,
        )
    }

    /// Quick Look's video on the stage: the player's frame, else Windows' frame of the file, else a
    /// pulsing frame, fitted centered, with the controls over it. A click on the picture plays,
    /// pauses or plays again from the start; the picture itself never zooms. In a portrait card
    /// ([`look_card_for`]) the picture has the stage above a strip the controls sit in, so they never
    /// cover it; in the plain one they float over the stage's bottom.
    /// "Resumed at 12:34 · Start over": what a video that opened at a remembered spot says. The
    /// pill occludes, so a press on it never plays or pauses; `Start over` seeks to 0:00.
    fn resume_pill(spot: u64, cx: &mut Context<Self>) -> AnyElement {
        let start_over = t!("preview.video_start_over").into_owned();
        div()
            .id("ql-video-resume")
            .debug_selector(|| "ql-video-resume".into())
            .occlude()
            .h(theme::h_ctl() + theme::s_4())
            .pl(theme::s_16())
            .pr(theme::s_4())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .rounded(theme::R_FULL)
            .bg(theme::alpha(theme::overlay(), 0.94))
            .shadow(theme::elev_2())
            .text_size(theme::fs_12())
            .text_color(theme::text())
            .child(t!("preview.video_resumed", time = format_duration(spot)).into_owned())
            .child(
                div()
                    .id("ql-video-start-over")
                    .debug_selector(|| "ql-video-start-over".into())
                    .a11y_button(start_over.clone())
                    .h(theme::h_ctl())
                    .px(theme::s_12())
                    .flex()
                    .items_center()
                    .rounded(theme::R_FULL)
                    .cursor_pointer()
                    .text_color(theme::signal())
                    .hover(|s| s.bg(theme::wash_strong()))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.start_video_over(cx);
                        cx.stop_propagation();
                    }))
                    .child(start_over),
            )
            .into_any_element()
    }

    /// The pills over the picture's top edge: a resume said out loud, and a subtitle the engine
    /// refused; `None` when the video has nothing to say.
    fn video_notices(view: &VideoView, cx: &mut Context<Self>) -> Option<AnyElement> {
        if view.resumed_from.is_none() && view.track_error.is_none() {
            return None;
        }
        let mut notices = div()
            .absolute()
            .top(theme::s_8())
            .left_0()
            .right_0()
            .flex()
            .flex_col()
            .items_center()
            .gap(theme::s_6());
        if let Some(spot) = view.resumed_from {
            notices = notices.child(Self::resume_pill(spot, cx));
        }
        if view.track_error.is_some() {
            notices = notices.child(
                div()
                    .debug_selector(|| "ql-video-subtitle-notice".into())
                    .max_w(crate::theme::scaled_px(420.))
                    .px(theme::s_12())
                    .py(theme::s_6())
                    .rounded(theme::r_8())
                    .bg(theme::alpha(theme::overlay(), 0.94))
                    .shadow(theme::elev_2())
                    .text_size(theme::fs_12())
                    .text_color(theme::text())
                    .child(t!("preview.video_subtitle_failed").into_owned()),
            );
        }
        Some(notices.into_any_element())
    }

    /// The box the video's picture may take: the stage, or in a portrait card the strip above
    /// the controls.
    fn video_picture_area(&self, portrait: bool) -> gpui::Size<Pixels> {
        let mut area = self.look_area();
        if portrait {
            area.height = (area.height - video_bar_room()).max(px(1.));
        }
        area
    }

    /// The picture fitted whole inside `area`, else the waiting placeholder. GPUI's img sizes
    /// itself by the picture's own ratio — its height too — which in theater or fullscreen, where
    /// the stage has a shape of its own, would push the bottom of a taller picture past the
    /// stage's and cut it off. The fitted rect is computed here, as for the zoomed image, so the
    /// whole picture shows with bars where the ratios differ.
    fn video_picture(view: &VideoView, preview: &Preview, area: gpui::Size<Pixels>) -> AnyElement {
        let Some(image) = view.image() else {
            return div()
                .size_full()
                .p(theme::s_8())
                .child(media_placeholder(view.since, &preview.entry))
                .into_any_element();
        };
        let frame = image.size(0);
        let fit = fit_rect(
            Bounds::new(Point::default(), area),
            u32::try_from(frame.width.0).unwrap_or(1).max(1),
            u32::try_from(frame.height.0).unwrap_or(1).max(1),
        );
        div()
            .debug_selector(|| "ql-video-fit".into())
            .absolute()
            .left(fit.origin.x)
            .top(fit.origin.y)
            .w(fit.size.width)
            .h(fit.size.height)
            .child(
                img(Arc::clone(image))
                    .size_full()
                    .object_fit(ObjectFit::Contain),
            )
            .into_any_element()
    }

    fn video_look(
        &self,
        preview: &Preview,
        view: &VideoView,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // A portrait video keeps its control strip on the windowed card; on the full screen it
        // fills the stage like any other picture and its controls float and fade.
        let portrait = !matches!(self.look_mode, LookMode::Fullscreen { .. })
            && portrait_fit(&preview.body).is_some();
        let picture = Self::video_picture(view, preview, self.video_picture_area(portrait));
        let mut stage = div()
            .id("ql-video")
            .debug_selector(|| "ql-video".into())
            .relative()
            .size_full()
            .on_mouse_move(cx.listener(|this, _: &MouseMoveEvent, _, cx| {
                this.video_pointer_moved(cx);
            }))
            // The visible picture, for the idle cursor fade: unlike the card's hover it keeps
            // following the physical pointer when keyboard input suppresses hover styles.
            .hover_listener_mode(HoverListenerMode::InputModalityIndependent)
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.video_stage_hovered(*hovered, cx);
            }))
            // The wheel over the picture is the volume, not the list's: the veil keeps the list
            // from scrolling anyway, and this is where a player's hand expects it.
            .on_scroll(cx.listener(|this, e: &ScrollEvent, _, cx| {
                this.video_stage_wheel(e, cx);
            }));
        if view.state == VideoUiState::Unsupported {
            // Over a video that can't be played there's nothing to control: the picture stays
            // with the notice on it.
            return stage
                .child(picture)
                .child(video_notice())
                .into_any_element();
        }
        // The controls go in before the click handler so the bar's own clicks stay its.
        if portrait {
            stage = stage
                .flex()
                .flex_col()
                .child(
                    div()
                        .debug_selector(|| "ql-video-picture".into())
                        .relative()
                        .flex_1()
                        .min_h_0()
                        .child(picture),
                )
                .child(
                    div()
                        .debug_selector(|| "ql-video-bar".into())
                        .flex_none()
                        .h(video_bar_room())
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(self.video_controls(view, cx, false)),
                );
        } else {
            stage = stage.child(picture);
            // Hidden: nothing drawn, so nothing eats the click that plays or pauses. Hiding: the
            // same bar fading over `FAST`.
            match self.video_controls.shown {
                Shown::Hidden => {}
                Shown::Visible => stage = stage.child(self.video_controls(view, cx, true)),
                Shown::Hiding => {
                    stage = stage.child(
                        gpui::AnimationExt::with_animation(
                            div().id("ql-video-controls-fade"),
                            "ql-video-controls-fade",
                            crate::motion::fast(),
                            |el, t| el.opacity(1. - t),
                        )
                        .child(self.video_controls(view, cx, true)),
                    );
                }
            }
            // The bar is dragged on the stage (see `controls_drag_on_stage`).
            stage = self.controls_drag_on_stage(stage, cx);
        }
        // The wheel's answer: the percentage it put the volume at, over the picture's middle.
        if let Some(volume) = self.video_controls.volume_osd {
            stage = stage.child(Self::volume_osd(volume, cx));
        }
        // Notices over the picture's top edge: a resume said out loud, and a subtitle the engine
        // refused. Neither takes the press that plays or pauses (the pills occlude, the strips
        // do not), and they never overlap each other.
        if let Some(notices) = Self::video_notices(view, cx) {
            stage = stage.child(notices);
        }
        stage
            .cursor_pointer()
            // A right-click on the picture offers the speeds; the bar keeps its own presses (it
            // occludes), so this is the picture, portrait or not.
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    this.open_video_rate_menu(e.position, window, cx);
                    cx.stop_propagation();
                }),
            )
            .on_click(cx.listener(|this, e: &ClickEvent, window, cx| {
                this.video_picture_clicked(e, window, cx);
            }))
            .into_any_element()
    }

    /// One click on the picture plays or pauses, but only after [`PICTURE_CLICK_DELAY`]: a second
    /// click within it is a double click and switches fullscreen instead, as in a standalone
    /// player. A slow double click, whose first click already played or paused, takes that back,
    /// so only the mode changes.
    fn video_picture_clicked(
        &mut self,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.dismiss_video_resume(cx);
        let double = matches!(event, ClickEvent::Mouse(click) if click.down.click_count >= 2);
        if double {
            if self.video_click.take().is_none() {
                self.toggle_video_playback(cx);
            }
            self.toggle_look_fullscreen(window, cx);
            return;
        }
        self.video_click = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(PICTURE_CLICK_DELAY).await;
            let _ = this.update(cx, |this, cx| {
                this.video_click = None;
                this.toggle_video_playback(cx);
            });
        }));
    }

    /// Draw order of the speed menu's scrim (the menu is one above): over Quick Look's veil, which
    /// would otherwise close the card under a press meant for the menu.
    const RATE_MENU_PRIORITY: usize = 10;

    /// The speed menu over Quick Look: a menu in a window of its own (`popup.rs`), a row per speed
    /// with the one playing checked. What stays here is the scrim that closes it.
    pub(super) fn render_video_rate_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.video_controls.menu.as_mut()?;
        let at = crate::popup::to_screen(window, menu.position);
        menu.popup.ensure(
            || crate::popup::Anchor::At(at.0, at.1),
            |this: &mut Self| this.video_controls.menu.as_mut().map(|m| &mut m.popup),
            |this, max_h, window, cx| {
                Some(
                    gpui::AnimationExt::with_animation(
                        this.video_menu_panel(max_h, window, cx),
                        "ql-video-rate-menu-appear",
                        crate::motion::menu_enter(),
                        crate::motion::fade_in,
                    )
                    .into_any_element(),
                )
            },
            |this, _, cx| {
                this.close_video_rate_menu(cx);
            },
            window,
            cx,
        );
        let viewport = window.viewport_size();
        // A press anywhere else only closes the menu: Quick Look stays as it is.
        let scrim = deferred(
            anchored().position(point(px(0.), px(0.))).child(
                div()
                    .id("ql-video-rate-menu-scrim")
                    .key_context("ContextMenu")
                    .track_focus(&self.video_controls.menu.as_ref()?.focus)
                    .on_action(cx.listener(|this, _: &super::menu::MenuUp, _, cx| {
                        this.move_video_menu_highlight(false, false, cx);
                    }))
                    .on_action(cx.listener(|this, _: &super::menu::MenuDown, _, cx| {
                        this.move_video_menu_highlight(true, false, cx);
                    }))
                    .on_action(cx.listener(|this, _: &super::menu::MenuHome, _, cx| {
                        this.move_video_menu_highlight(false, true, cx);
                    }))
                    .on_action(cx.listener(|this, _: &super::menu::MenuEnd, _, cx| {
                        this.move_video_menu_highlight(true, true, cx);
                    }))
                    .on_action(
                        cx.listener(|this, _: &super::menu::MenuConfirm, window, cx| {
                            let action = this
                                .video_controls
                                .menu
                                .as_ref()
                                .and_then(|menu| menu.highlighted)
                                .and_then(|ix| {
                                    this.video_menu_rows().get(ix).map(|row| row.action)
                                });
                            if let Some(action) = action {
                                this.run_video_menu_action(action, window, cx);
                            }
                        }),
                    )
                    .on_action(cx.listener(|this, _: &super::menu::MenuDismiss, _, cx| {
                        this.close_video_rate_menu(cx);
                    }))
                    .w(viewport.width)
                    .h(viewport.height)
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.close_video_rate_menu(cx);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, _: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.close_video_rate_menu(cx);
                        }),
                    ),
            ),
        )
        .with_priority(Self::RATE_MENU_PRIORITY);
        Some(scrim.into_any_element())
    }

    /// The picture menu over Quick Look: one row, `复制`, in a window of its own. A press anywhere
    /// else only closes the menu; the card stays as it is.
    pub(super) fn render_image_copy_menu(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.image_menu.as_mut()?;
        let at = crate::popup::to_screen(window, menu.position);
        menu.popup.ensure(
            || crate::popup::Anchor::At(at.0, at.1),
            |this: &mut Self| this.image_menu.as_mut().map(|m| &mut m.popup),
            |this, _, _, cx| {
                Some(
                    gpui::AnimationExt::with_animation(
                        this.image_copy_menu_panel(cx),
                        "ql-image-copy-menu-appear",
                        crate::motion::menu_enter(),
                        crate::motion::fade_in,
                    )
                    .into_any_element(),
                )
            },
            |this, _, cx| {
                this.close_image_copy_menu(cx);
            },
            window,
            cx,
        );
        let viewport = window.viewport_size();
        let scrim = deferred(
            anchored().position(point(px(0.), px(0.))).child(
                div()
                    .id("ql-image-copy-menu-scrim")
                    .key_context("ContextMenu")
                    .track_focus(&self.image_menu.as_ref()?.focus)
                    .on_action(cx.listener(|this, _: &super::menu::MenuConfirm, _, cx| {
                        this.copy_look_image(cx);
                        this.close_image_copy_menu(cx);
                    }))
                    .on_action(cx.listener(|this, _: &super::menu::MenuDismiss, _, cx| {
                        this.close_image_copy_menu(cx);
                    }))
                    .w(viewport.width)
                    .h(viewport.height)
                    .occlude()
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.close_image_copy_menu(cx);
                        }),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(|this, _: &MouseDownEvent, _, cx| {
                            cx.stop_propagation();
                            this.close_image_copy_menu(cx);
                        }),
                    ),
            ),
        )
        .with_priority(Self::RATE_MENU_PRIORITY);
        Some(scrim.into_any_element())
    }

    fn image_copy_menu_panel(&self, cx: &mut Context<Self>) -> gpui::Stateful<gpui::Div> {
        let Some(menu) = self.image_menu.as_ref() else {
            // The menu was closed between the popup's frame and this render.
            return div().id("ql-image-copy-menu");
        };
        let owner = menu.popup.owner();
        let label: SharedString = t!("preview.copy_image").into_owned().into();
        div()
            .id("ql-image-copy-menu")
            .debug_selector(|| "ql-image-copy-menu".into())
            .role(gpui::Role::Menu)
            .occlude()
            .min_w(theme::scaled_px(180.))
            .py(theme::s_4())
            .rounded(theme::r_12())
            .bg(theme::overlay())
            .shadow(theme::elev_menu())
            .ui_font()
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .child(
                div()
                    .id("ql-image-copy")
                    .debug_selector(|| "ql-image-copy".into())
                    .a11y_menu_item(label.clone(), true, false, false)
                    .h(theme::h_ctl_sm() + theme::s_4())
                    .mx(theme::s_4())
                    .px(theme::s_8())
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .rounded(theme::r_8())
                    .cursor_pointer()
                    .hover(|this| this.bg(theme::wash()))
                    .on_click(crate::popup::listener_in(
                        owner,
                        cx,
                        move |this, _: &ClickEvent, _, cx| {
                            this.copy_look_image(cx);
                            this.close_image_copy_menu(cx);
                        },
                    ))
                    .child(
                        gpui::svg()
                            .path(crate::assets::Icon::Copy.path())
                            .size(theme::icon())
                            .text_color(theme::text_muted()),
                    )
                    .child(div().flex_1().min_w_0().truncate().child(label)),
            )
    }

    /// The menu's rows: the speeds, then the audio tracks, then the subtitles with Off and
    /// "Load subtitle…". Every check mark and every "Off" follows the engine's own snapshot; the
    /// rows are only how a choice is asked for.
    fn video_menu_panel(
        &self,
        max_h: Pixels,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let Some(menu) = self.video_controls.menu.as_ref() else {
            // The menu was closed between the popup's frame and this render.
            return div().id("ql-video-rate-menu");
        };
        let tracks = self.current_video_tracks();
        let mut rows: Vec<AnyElement> = self
            .video_menu_rows()
            .into_iter()
            .enumerate()
            .map(|(ix, row)| {
                let heading = if ix == VIDEO_MENU_TOGGLES {
                    Some((
                        t!("preview.video_speed").into_owned(),
                        &["[", "]"][..],
                        Some("ql-video-speed-keys"),
                    ))
                } else if ix == VIDEO_MENU_TOGGLES + VIDEO_RATE_PRESETS.len()
                    && !tracks.audio.is_empty()
                {
                    Some((t!("preview.video_audio_track").into_owned(), &[][..], None))
                } else if ix == VIDEO_MENU_TOGGLES + VIDEO_RATE_PRESETS.len() + tracks.audio.len() {
                    Some((
                        t!("preview.video_subtitle_track").into_owned(),
                        &[][..],
                        None,
                    ))
                } else {
                    None
                };
                div()
                    .flex_none()
                    .when_some(heading, |d, (text, keys, selector)| {
                        d.child(menu_separator())
                            .child(menu_heading(text, keys, selector))
                    })
                    .child(self.video_menu_row(ix, row, cx))
                    // The frame-step keys under the speed presets; a static line, not a row.
                    .when(ix == VIDEO_MENU_TOGGLES + VIDEO_RATE_PRESETS.len() - 1, |d| {
                        d.child(video_frame_step_hint())
                    })
                    .into_any_element()
            })
            .collect();
        // As in the Explorer menu, each scrolling child is one selectable row; section labels
        // travel with their first row. Off and Load stay visible in the fixed footer.
        let footer = rows.split_off(rows.len() - 2);
        div()
            .id("ql-video-rate-menu")
            .debug_selector(|| "ql-video-rate-menu".into())
            .role(gpui::Role::Menu)
            .occlude()
            .min_w(theme::scaled_px(160.))
            .max_w(theme::scaled_px(420.))
            .max_h(max_h)
            .flex()
            .flex_col()
            .py(theme::s_4())
            .rounded(theme::r_12())
            .bg(theme::overlay())
            .shadow(theme::elev_menu())
            .ui_font()
            .text_size(theme::fs_14())
            .text_color(theme::text())
            .child(
                div()
                    .id("ql-video-menu-rows")
                    .debug_selector(|| "ql-video-menu-rows".into())
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&menu.scroll)
                    .children(rows),
            )
            .child(div().flex_none().children(footer))
    }

    fn video_menu_rows(&self) -> Vec<VideoMenuRow> {
        let rate = self.current_video_rate();
        let tracks = self.current_video_tracks();
        let mut rows = vec![
            VideoMenuRow {
                action: VideoMenuAction::Loop(!self.video_loop),
                label: t!("preview.video_loop").into_owned().into(),
                selector: "ql-video-loop".into(),
                checked: self.video_loop,
                hint: Some(&["L"]),
            },
            VideoMenuRow {
                action: VideoMenuAction::AutoNext(!self.video_autoplay_next),
                label: t!("preview.video_autoplay_next").into_owned().into(),
                selector: "ql-video-auto-next".into(),
                checked: self.video_autoplay_next,
                hint: None,
            },
        ];
        rows.extend(VIDEO_RATE_PRESETS.into_iter().map(|preset| VideoMenuRow {
            action: VideoMenuAction::Rate(preset),
            label: format_rate(preset).into(),
            selector: format!("ql-video-rate-{}", format_speed(preset)),
            checked: (rate - preset).abs() < RATE_EPS,
            hint: None,
        }));
        rows.extend(tracks.audio.iter().map(|track| VideoMenuRow {
            action: VideoMenuAction::Audio(track.id),
            label: track.name.clone().into(),
            selector: format!("ql-video-audio-{}", track.id),
            checked: track.selected,
            hint: None,
        }));
        rows.extend(tracks.subtitles.iter().map(|track| VideoMenuRow {
            action: VideoMenuAction::Subtitle(Some(track.id)),
            label: track.name.clone().into(),
            selector: format!("ql-video-subtitle-{}", track.id),
            checked: track.selected,
            hint: None,
        }));
        rows.push(VideoMenuRow {
            action: VideoMenuAction::Subtitle(None),
            label: t!("preview.video_subtitle_off").into_owned().into(),
            selector: "ql-video-subtitle-off".into(),
            checked: tracks.selected_subtitle().is_none(),
            hint: None,
        });
        rows.push(VideoMenuRow {
            action: VideoMenuAction::LoadSubtitle,
            label: t!("preview.video_subtitle_load").into_owned().into(),
            selector: "ql-video-subtitle-load".into(),
            checked: false,
            hint: None,
        });
        rows
    }

    fn move_video_menu_highlight(&mut self, forward: bool, edge: bool, cx: &mut Context<Self>) {
        let len = self.video_menu_rows().len();
        let Some(menu) = self.video_controls.menu.as_mut() else {
            return;
        };
        let ix = match (edge, forward, menu.highlighted.filter(|ix| *ix < len)) {
            (true, true, _) | (_, false, None) => len - 1,
            (true, false, _) | (_, true, None) => 0,
            (_, true, Some(ix)) => (ix + 1) % len,
            (_, false, Some(ix)) => (ix + len - 1) % len,
        };
        menu.highlighted = Some(ix);
        if ix < len - 2 {
            menu.scroll.scroll_to_item(ix);
        }
        cx.notify();
    }

    fn run_video_menu_action(
        &mut self,
        action: VideoMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            VideoMenuAction::Loop(on) => {
                self.video_loop = on;
                self.close_video_rate_menu(cx);
                self.touch_controls(cx);
                cx.notify();
            }
            VideoMenuAction::AutoNext(on) => {
                self.video_autoplay_next = on;
                self.close_video_rate_menu(cx);
                self.touch_controls(cx);
                cx.notify();
            }
            VideoMenuAction::Rate(rate) => self.set_video_rate(rate, cx),
            VideoMenuAction::Audio(id) => self.select_video_audio(id, cx),
            VideoMenuAction::Subtitle(id) => self.select_video_subtitle(id, cx),
            VideoMenuAction::LoadSubtitle => self.load_video_subtitle(window, cx),
        }
    }

    fn video_menu_row(&self, ix: usize, row: VideoMenuRow, cx: &mut Context<Self>) -> AnyElement {
        let Some(menu) = self.video_controls.menu.as_ref() else {
            return div().into_any_element();
        };
        let VideoMenuRow {
            action,
            label,
            selector,
            checked,
            hint,
        } = row;
        let keys_selector = format!("{selector}-keys");
        div()
            .id(("ql-video-menu-row", ix))
            .debug_selector(move || selector)
            .a11y_menu_item(label.clone(), true, checked, false)
            .h(theme::h_ctl_sm() + theme::s_4())
            .mx(theme::s_4())
            .px(theme::s_8())
            .flex()
            .items_center()
            .gap(theme::s_8())
            .rounded(theme::r_8())
            .cursor_pointer()
            .when(menu.highlighted == Some(ix), |d| d.bg(theme::wash()))
            .hover(|s| s.bg(theme::wash()))
            .on_mouse_move(cx.listener(move |this, _: &MouseMoveEvent, _, cx| {
                if let Some(menu) = this.video_controls.menu.as_mut()
                    && menu.highlighted != Some(ix)
                {
                    menu.highlighted = Some(ix);
                    cx.notify();
                }
            }))
            .on_click(crate::popup::listener_in(
                menu.popup.owner(),
                cx,
                move |this, _: &ClickEvent, window, cx| {
                    this.run_video_menu_action(action, window, cx);
                },
            ))
            .child(
                div()
                    .size(theme::icon())
                    .flex_none()
                    .children(checked.then(|| {
                        gpui::svg()
                            .path(crate::assets::Icon::Check.path())
                            .size(theme::icon())
                            .text_color(theme::text_muted())
                    })),
            )
            .child(div().flex_1().min_w_0().truncate().child(label))
            .when_some(hint, |d, keys| {
                d.child(
                    div()
                        .debug_selector(move || keys_selector)
                        .flex_none()
                        .flex()
                        .items_center()
                        .gap(theme::s_4())
                        .children(keys.iter().copied().map(key_cap)),
                )
            })
            .into_any_element()
    }

    // ───────────────────── Video controls: fading and dragging ─────────────────────

    /// The pointer came onto or left the card. Leaving starts the countdown; coming back ends it
    /// and shows the controls at once, even from the middle of a fade. Resting still on the picture
    /// does not keep them forever: the idle countdown starts now.
    fn controls_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.video_controls.hovered = hovered;
        if hovered {
            self.show_controls_now(cx);
            self.restart_idle_countdown(cx);
        } else {
            self.release_video_cursor(cx);
            self.start_hide_countdown(cx);
        }
    }

    /// The pointer came onto or left the video picture (the stage, bar included). Leaving it puts
    /// a hidden pointer back; in a portrait card's strip it also starts the idle countdown, since
    /// the bar itself never fades there.
    fn video_stage_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.video_controls.stage_hovered = hovered;
        if hovered {
            if self.video_controls_strip()
                && self.current_video_state() == Some(VideoUiState::Playing)
                && !self.video_controls.bar_hovered
            {
                self.restart_idle_countdown(cx);
            }
        } else {
            self.release_video_cursor(cx);
        }
    }

    /// Hides the pointer once the idle countdown runs out while the video plays and the pointer
    /// rests on the picture; anything that asks for the controls calls [`Self::release_video_cursor`].
    fn hide_video_cursor_if_idle(&mut self, cx: &mut Context<Self>) {
        let playing = self.current_video_state() == Some(VideoUiState::Playing);
        let has_player = self
            .video_session
            .as_ref()
            .is_some_and(|session| session.player.is_some());
        if self.quick_look
            && playing
            && has_player
            && self.video_controls.stage_hovered
            && !self.video_controls.bar_hovered
            && !self.controls_are_busy()
        {
            self.video_controls.cursor_hidden = true;
            cx.hide_cursor_until_mouse_moves();
        }
    }

    /// Shows the pointer again if the video hid it.
    fn release_video_cursor(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.video_controls.cursor_hidden) {
            cx.show_cursor();
        }
    }

    /// The pointer moved over the card (the picture, or the header in fullscreen). A hidden bar
    /// comes back at once; the idle countdown starts again, so a moving pointer keeps the
    /// controls and a resting one lets them go. Only a playable video has controls to show.
    fn video_pointer_moved(&mut self, cx: &mut Context<Self>) {
        let playable = matches!(
            self.preview.as_ref().map(|p| &p.body),
            Some(PreviewBody::Video(view)) if view.state != VideoUiState::Unsupported
        );
        if !playable {
            return;
        }
        self.show_controls_now(cx);
        self.restart_idle_countdown(cx);
    }

    /// The pointer came onto or left the floating bar. Over the bar (and its volume panel) the
    /// controls stay; leaving it back onto the picture starts the idle countdown again.
    fn controls_bar_hovered(&mut self, hovered: bool, cx: &mut Context<Self>) {
        self.video_controls.bar_hovered = hovered;
        if hovered {
            self.show_controls_now(cx);
        } else if self.video_controls.hovered {
            self.restart_idle_countdown(cx);
        } else {
            self.start_hide_countdown(cx);
        }
    }

    /// A portrait card in the window keeps its bar in the strip under the picture: it is always
    /// drawn and never fades, so none of the timers below applies. On the full screen there is no
    /// strip: the picture fills the stage and the bar floats and fades as for a landscape video.
    fn video_controls_strip(&self) -> bool {
        !matches!(self.look_mode, LookMode::Fullscreen { .. })
            && self
                .preview
                .as_ref()
                .is_some_and(|preview| portrait_fit(&preview.body).is_some())
    }

    /// Whether the controls have a reason to stay: a pause, the start or the end (the user likely
    /// wants them), a slider or the bar itself being dragged, the speed menu, or the volume panel
    /// open/fading.
    fn controls_are_busy(&self) -> bool {
        matches!(
            self.current_video_state(),
            Some(VideoUiState::Paused | VideoUiState::Starting | VideoUiState::Ended)
        ) || self.video_seek_drag.get()
            || self.video_volume_drag.get()
            || self.video_controls.drag.is_some()
            || self.video_controls.menu.is_some()
            || self.video_controls.volume.open
            || self.video_controls.volume.closing
    }

    /// The pointer left the card: the controls go [`CONTROLS_LINGER`] from now, unless they have a
    /// reason to stay. A key or a slider release starts the same countdown.
    fn start_hide_countdown(&mut self, cx: &mut Context<Self>) {
        if self.video_controls_strip()
            || self.video_controls.bar_hovered
            || self.controls_are_busy()
        {
            return;
        }
        self.video_controls.hide_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CONTROLS_LINGER).await;
            let _ = this.update(cx, Self::begin_hiding_controls);
        }));
    }

    /// The pointer is resting on the picture: the controls go [`CONTROLS_IDLE`] from now. Every
    /// movement replaces this timer, so a still pointer lets them fade even while hovered.
    fn restart_idle_countdown(&mut self, cx: &mut Context<Self>) {
        self.video_controls.hide_task = None;
        if self.video_controls.bar_hovered || self.controls_are_busy() {
            return;
        }
        if self.video_controls_strip()
            && !(self.video_controls.stage_hovered
                && self.current_video_state() == Some(VideoUiState::Playing))
        {
            return;
        }
        self.video_controls.hide_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(CONTROLS_IDLE).await;
            let _ = this.update(cx, Self::begin_hiding_controls);
        }));
    }

    /// The countdown ran out and nothing keeps the controls: they fade, or go at once when motion
    /// is off. A playing video whose pointer rests on the picture hides the pointer as well.
    fn begin_hiding_controls(&mut self, cx: &mut Context<Self>) {
        if self.video_controls.bar_hovered || self.controls_are_busy() {
            return;
        }
        if self.video_controls_strip() {
            self.hide_video_cursor_if_idle(cx);
            return;
        }
        self.hide_video_cursor_if_idle(cx);
        // The bar (and the volume panel over it) is about to go: nothing may wait on it.
        self.video_controls.volume = VolumePanel::default();
        if !crate::motion::enabled() {
            self.video_controls.shown = Shown::Hidden;
            cx.notify();
            return;
        }
        self.video_controls.shown = Shown::Hiding;
        self.video_controls.fade_task = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(crate::motion::FAST).await;
            let _ = this.update(cx, |this, cx| {
                if this.video_controls.shown == Shown::Hiding {
                    this.video_controls.shown = Shown::Hidden;
                    cx.notify();
                }
            });
        }));
        cx.notify();
    }

    /// The controls come back and stay: the countdown and the fade are called off.
    fn show_controls_now(&mut self, cx: &mut Context<Self>) {
        self.release_video_cursor(cx);
        self.video_controls.hide_task = None;
        self.video_controls.fade_task = None;
        if self.video_controls.shown != Shown::Visible {
            self.video_controls.shown = Shown::Visible;
            cx.notify();
        }
    }

    /// A key or a slider release: the controls show, and the countdown starts again from now — the
    /// idle one while the pointer rests on the picture, the leave one while it is away.
    fn touch_controls(&mut self, cx: &mut Context<Self>) {
        self.show_controls_now(cx);
        if self.video_controls.hovered {
            self.restart_idle_countdown(cx);
        } else {
            self.start_hide_countdown(cx);
        }
    }

    /// The bar over the video: play, pause or replay, where playback is and how long it runs around
    /// the seek bar, then mute, the volume bar and the speed chip. The seek follows the thumb while
    /// it is dragged (sampled, see [`Self::scrub_video_to`]) and lands on the release (see
    /// [`Self::flush_video_seek`]). Floating over the stage's bottom with `float`, else placed by
    /// the caller (a portrait card's strip).
    #[allow(
        clippy::too_many_lines,
        reason = "one short builder call per control in the bar"
    )]
    fn video_controls(&self, view: &VideoView, cx: &mut Context<Self>, float: bool) -> AnyElement {
        let (icon, tip) = match view.state {
            VideoUiState::Playing => (
                crate::assets::Icon::Pause,
                t!("preview.video_pause").into_owned(),
            ),
            VideoUiState::Ended => (
                crate::assets::Icon::Refresh,
                t!("preview.video_replay").into_owned(),
            ),
            _ => (
                crate::assets::Icon::Play,
                t!("preview.video_play").into_owned(),
            ),
        };
        let (mute_icon, mute_tip) = volume_icon();
        let immersive = self.look_mode.immersive();
        let (theater_icon, theater_tip) = if immersive {
            (
                crate::assets::Icon::TheaterExit,
                t!("preview.video_theater_exit").into_owned(),
            )
        } else {
            (
                crate::assets::Icon::Theater,
                t!("preview.video_theater").into_owned(),
            )
        };
        let (full_icon, full_tip) = if matches!(self.look_mode, LookMode::Fullscreen { .. }) {
            (
                crate::assets::Icon::FullscreenExit,
                t!("preview.video_fullscreen_exit").into_owned(),
            )
        } else {
            (
                crate::assets::Icon::Fullscreen,
                t!("preview.video_fullscreen").into_owned(),
            )
        };
        let rate_tip = SharedString::from(t!("preview.video_speed").into_owned());
        let length = view.meta.map(|meta| meta.duration_ms).filter(|ms| *ms > 0);
        let (shown, total) = match length {
            Some(length) => (
                format_duration(view.position_ms.min(length)),
                format_duration(length),
            ),
            None => (String::from("--:--"), String::from("--:--")),
        };
        let seekable = length.unwrap_or(0);
        let this = cx.entity().downgrade();
        let seek_target = Rc::clone(&self.video_seek_target);
        let on_seek: crate::slider::OnSlide = Rc::new(move |fraction, _, cx| {
            if seekable == 0 {
                return;
            }
            let position_ms = (f64::from(fraction) * seekable as f64).round() as u64;
            seek_target.set(Some(position_ms));
            let _ = this.update(cx, |this, cx| this.scrub_video_to(position_ms, cx));
        });
        let this = cx.entity().downgrade();
        let on_seek_release: crate::slider::OnRelease = Rc::new(move |_, cx| {
            let _ = this.update(cx, Self::flush_video_seek);
        });
        // The panel goes above the speaker, or under it when the bar is too near the stage's top
        // for it to fit: the card clips what leaves its bounds.
        let below = float && self.current_controls_origin(cx).y < volume_panel_room();
        let time = |text: String, end: bool| {
            div()
                .min_w(crate::theme::scaled_px(38.))
                .flex_none()
                .flex()
                .when(end, gpui::Styled::justify_end)
                .child(text)
        };
        let bar = div()
                .id("ql-video-controls")
                .debug_selector(|| "ql-video-controls".into())
                .child(super::ghost_button(
                    "ql-video-play",
                    icon,
                    true,
                    tip,
                    cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_video_playback(cx)),
                ))
                .child(time(shown, true))
                .child(
                    div()
                        .id("ql-video-seek")
                        .debug_selector(|| "ql-video-seek".into())
                        .w(crate::theme::scaled_px(200.))
                        .flex_none()
                        .child(crate::slider::slider_with_release(
                            view.position_ms as f32 / seekable.max(1) as f32,
                            Rc::clone(&self.video_seek_drag),
                            on_seek,
                            on_seek_release,
                        )),
                )
                .child(time(total, false))
                .child(self.volume_control(mute_icon, mute_tip, below, cx))
                // The speed, always shown (1× included): where the feature is found. A click on it
                // opens the same menu as a right-click on the picture.
                .child(
                    div()
                        .id("ql-video-rate-chip")
                        .debug_selector(|| "ql-video-rate-chip".into())
                        .a11y_button(rate_tip.clone())
                        .h(theme::h_ctl_sm())
                        .px(theme::s_8())
                        .flex()
                        .flex_none()
                        .items_center()
                        .rounded(theme::R_FULL)
                        .cursor_pointer()
                        .hover(|s| s.bg(theme::wash_strong()).text_color(theme::text()))
                        .tooltip(super::tooltip(rate_tip))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, e: &MouseDownEvent, window, cx| {
                                this.open_video_rate_menu(e.position, window, cx);
                                cx.stop_propagation();
                            }),
                        )
                        .child(format_rate(view.rate)),
                )
                // Subtitles: the chip says whether the engine has one selected, and opens the
                // menu that chooses one, turns them off or loads a file. Always there for a video
                // that plays: it is where the feature is found.
                .child(Self::video_subtitle_chip(view, cx))
                // The two ways out of the card: the whole window, then the whole screen.
                .child(super::ghost_button(
                    "ql-video-theater",
                    theater_icon,
                    true,
                    theater_tip,
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.toggle_look_theater(window, cx);
                    }),
                ))
                .child(super::ghost_button(
                    "ql-video-fullscreen",
                    full_icon,
                    true,
                    full_tip,
                    cx.listener(|this, _: &ClickEvent, window, cx| {
                        this.toggle_look_fullscreen(window, cx);
                    }),
                ));
        // The bar sits over the picture, where subtitles are: a little of it shows through.
        let bar = pill_on(bar, theme::alpha(theme::overlay(), VIDEO_CONTROLS_ALPHA)).on_hover(
            cx.listener(|this, hovered: &bool, _, cx| {
                this.controls_bar_hovered(*hovered, cx);
            }),
        );
        if float {
            self.floating_controls(bar, cx)
        } else {
            bar.into_any_element()
        }
    }

    /// The subtitle chip: "CC", emphasized while the engine has a subtitle selected. A click opens
    /// the same menu as a right-click on the picture.
    fn video_subtitle_chip(view: &VideoView, cx: &mut Context<Self>) -> AnyElement {
        let on = view.tracks.selected_subtitle().is_some();
        let tip: SharedString = t!("preview.video_subtitle_chip").into_owned().into();
        div()
            .id("ql-video-subtitle-chip")
            .debug_selector(|| "ql-video-subtitle-chip".into())
            .a11y_button(tip.clone())
            .h(theme::h_ctl_sm())
            .px(theme::s_6())
            .flex()
            .flex_none()
            .items_center()
            .rounded(theme::R_FULL)
            .cursor_pointer()
            .when(on, |el| el.text_color(theme::signal()).bg(theme::wash()))
            .hover(|s| s.bg(theme::wash_strong()).text_color(theme::text()))
            .tooltip(super::tooltip(tip))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    this.open_video_rate_menu(e.position, window, cx);
                    cx.stop_propagation();
                }),
            )
            .child("CC")
            .into_any_element()
    }

    /// The speaker: always in the bar, click to silence or come back, the wheel turning the volume
    /// up or down, and above it the volume panel once the pointer rests on it (or under it when
    /// `below`). The panel floats: it takes no room in the bar, which is what the icon was made
    /// for (the bar is narrower than with the old sideways slider).
    fn volume_control(
        &self,
        icon: crate::assets::Icon,
        tip: String,
        below: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let panel = (self.video_controls.volume.open || self.video_controls.volume.closing)
            .then(|| self.volume_panel(below, cx));
        div()
            .id("ql-video-volume")
            .debug_selector(|| "ql-video-volume".into())
            .relative()
            .size(theme::h_ctl())
            .flex_none()
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.volume_icon_hovered(*hovered, cx);
            }))
            .on_scroll(cx.listener(|this, e: &ScrollEvent, _, cx| this.volume_wheel(e, cx)))
            .child(super::ghost_button(
                "ql-video-mute",
                icon,
                true,
                tip,
                cx.listener(|this, _: &ClickEvent, _, cx| this.toggle_video_mute(cx)),
            ))
            .children(panel)
            .into_any_element()
    }

    /// The volume panel: the percentage while the slider is held, then the vertical slider. It
    /// rises from the speaker when it opens ([`crate::motion::appear`]) and leaves as a ghost
    /// that takes no pointer ([`crate::motion::leave`]); `live` is false on that ghost, so the
    /// slider under it ignores the mouse.
    fn volume_panel(&self, below: bool, cx: &mut Context<Self>) -> AnyElement {
        let live = self.video_controls.volume.open;
        let dragging = self.video_volume_drag.get();
        let volume = crate::prefs::video_volume();
        let percent: SharedString = if dragging {
            format!("{:.0}%", volume * 100.).into()
        } else {
            SharedString::default()
        };
        let this = cx.entity().downgrade();
        let on_volume: crate::slider::OnSlide = Rc::new(move |fraction, _, cx| {
            let _ = this.update(cx, |this, cx| this.set_video_volume(fraction, cx));
        });
        let this = cx.entity().downgrade();
        let on_release: crate::slider::OnRelease = Rc::new(move |_, cx| {
            let _ = this.update(cx, Self::volume_slider_released);
        });
        let width = volume_panel_width();
        let panel = div()
            .id("ql-video-volume-panel")
            .debug_selector(|| "ql-video-volume-panel".into())
            .w(width)
            .pt(theme::s_4())
            .pb(theme::s_6())
            .flex()
            .flex_col()
            .items_center()
            .rounded(theme::r_8())
            .border_1()
            .border_color(theme::line())
            .bg(theme::alpha(theme::overlay(), 0.94))
            .shadow(theme::elev_2())
            .on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                this.volume_panel_hovered(*hovered, cx);
            }))
            .on_scroll(cx.listener(|this, e: &ScrollEvent, _, cx| this.volume_wheel(e, cx)))
            .child(
                div()
                    .debug_selector(|| "ql-video-volume-pct".into())
                    .h(theme::scaled_px(18.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(theme::fs_11())
                    .text_color(theme::text_muted())
                    .child(percent),
            )
            .child(
                div()
                    .debug_selector(|| "ql-video-volume-slider".into())
                    .w_full()
                    .child(crate::slider::volume_slider(
                        volume,
                        live,
                        Rc::clone(&self.video_volume_drag),
                        on_volume,
                        on_release,
                    )),
            );
        // Toward the speaker when leaving, away from it when arriving.
        let nudge = crate::motion::NUDGE;
        let nudge = if below { -nudge } else { nudge };
        let panel = if live {
            crate::motion::appear(panel, "ql-video-volume-panel-appear", 0., nudge)
        } else {
            crate::motion::leave(panel, "ql-video-volume-panel-leave", 0., nudge)
        };
        div()
            .absolute()
            .when(below, |d| d.top(theme::h_ctl() + theme::s_6()))
            .when(!below, |d| d.bottom(theme::h_ctl() + theme::s_6()))
            .left((theme::h_ctl() - width) * 0.5)
            .w(width)
            .child(panel)
            .into_any_element()
    }

    /// The controls bar over a landscape picture, placed where they were last put (the settings, a
    /// drag in this session, or bottom center) and draggable by their empty space: the sliders and
    /// buttons take a press on themselves first, so the bar only sees one between them.
    fn floating_controls(
        &self,
        bar: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let size = video_controls_size();
        let origin = self.current_controls_origin(cx);
        let dragging = self.video_controls.drag.is_some();
        div()
            .absolute()
            .left(origin.x)
            .top(origin.y)
            .w(size.width)
            .child(
                bar.cursor(if dragging {
                    gpui::CursorStyle::ClosedHand
                } else {
                    gpui::CursorStyle::OpenHand
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, e: &MouseDownEvent, _, cx| {
                        if e.click_count == 2 {
                            this.reset_video_controls(cx);
                        } else {
                            this.video_controls.placed = origin;
                            this.video_controls.drag = Some((e.position, origin));
                            this.touch_controls(cx);
                        }
                        cx.stop_propagation();
                    }),
                ),
            )
            .into_any_element()
    }

    /// Where the floating bar's top-left goes: where it was dragged to, else the settings' spot,
    /// else bottom center.
    fn current_controls_origin(&self, cx: &mut Context<Self>) -> Point<Pixels> {
        let at = self
            .video_controls
            .dragged
            .or_else(|| {
                crate::settings::SettingsStore::try_global(cx).and_then(|store| {
                    let store = store.read(cx);
                    store
                        .settings
                        .video_controls_pos
                        .map(|[x, y]| (f32::from(x) / 1000., f32::from(y) / 1000.))
                })
            })
            .unwrap_or((0.5, 1.));
        controls_placement(self.look_area(), video_controls_size(), at)
    }

    /// The drag of the controls bar, followed on the stage: the bar is small and the pointer
    /// leaves it at once, so the stage (the whole room the bar has) is what tracks the move and
    /// the release, and only while a drag is on.
    fn controls_drag_on_stage(
        &self,
        stage: gpui::Stateful<gpui::Div>,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let (size, area) = (video_controls_size(), self.look_area());
        stage
            .on_mouse_move(cx.listener(move |this, e: &MouseMoveEvent, _, cx| {
                let Some((start, bar_start)) = this.video_controls.drag else {
                    return;
                };
                if e.pressed_button != Some(MouseButton::Left) {
                    this.drop_video_controls(cx);
                    return;
                }
                let moved = bar_start + (e.position - start);
                let (fx, fy) = controls_share(area, size, moved);
                this.video_controls.dragged = Some((fx, fy));
                cx.notify();
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| this.drop_video_controls(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| this.drop_video_controls(cx)),
            )
    }

    /// The drag ended (or lost the button): the bar stays where it was put, and that is remembered.
    fn drop_video_controls(&mut self, cx: &mut Context<Self>) {
        if self.video_controls.drag.take().is_some() {
            self.save_video_controls_pos(cx);
            cx.notify();
        }
    }

    /// Remembers where the bar was dragged to, for the next time; `None` puts it back at the
    /// bottom center.
    fn save_video_controls_pos(&mut self, cx: &mut Context<Self>) {
        let pos = self
            .video_controls
            .dragged
            .map(|(x, y)| [(x * 1000.).round() as u16, (y * 1000.).round() as u16]);
        crate::settings::SettingsStore::global(cx).update(cx, |store, cx| {
            store.update(|settings| settings.video_controls_pos = pos, cx);
        });
    }

    /// A double click on the bar's empty space: back to the bottom center, and forgotten.
    fn reset_video_controls(&mut self, cx: &mut Context<Self>) {
        self.video_controls.drag = None;
        self.video_controls.dragged = None;
        self.save_video_controls_pos(cx);
        cx.notify();
    }

    /// Image zoom chip: "Fit · 38%" or the zoom level; a click switches between fit and actual
    /// size, like a click on the image.
    fn zoom_chip(&self, width: u32, height: u32, scale: f32, cx: &mut Context<Self>) -> AnyElement {
        let actual = actual_size(width, height, scale);
        let label = if self.zoom.on {
            format!("{:.0}%", self.zoom.scale * 100.)
        } else {
            let shown = shown_rect(
                Bounds::new(Point::default(), self.look_area()),
                width,
                height,
                scale,
            );
            let percent = shown.size.width / actual.width * 100.;
            if percent >= 99.5 {
                "100%".to_owned()
            } else {
                format!("{} · {percent:.0}%", t!("preview.zoom_fit"))
            }
        };
        let tip = SharedString::from(t!("preview.zoom_tip").into_owned());
        floating(
            div().id("ql-zoom-pill").child(
                div()
                    .id("ql-zoom")
                    .a11y_button(tip.clone())
                    .h(theme::h_ctl())
                    .px(theme::s_12())
                    .flex()
                    .items_center()
                    .rounded(theme::R_FULL)
                    .cursor_pointer()
                    .hover(|s| s.bg(theme::wash_strong()).text_color(theme::text()))
                    .tooltip(super::tooltip(tip))
                    .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                        let view = this.zoom.view.get();
                        this.toggle_zoom(view.center(), window.scale_factor(), cx);
                    }))
                    .child(label),
            ),
            true,
        )
    }

    /// The title bar over a fullscreen video: not a row in the card (the picture runs from the
    /// top edge of the screen), drawn over the picture and shown and hidden with the video's
    /// controls. A video that can't be played has no controls to follow, so its header is always
    /// shown as the way to close the card or move to another item.
    fn fullscreen_video_header(
        &self,
        preview: &Preview,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let playable = matches!(
            &preview.body,
            PreviewBody::Video(view) if view.state != VideoUiState::Unsupported
        );
        let shown = if playable {
            self.video_controls.shown
        } else {
            Shown::Visible
        };
        if shown == Shown::Hidden {
            return None;
        }
        let overlay = div()
            .id("ql-header-overlay")
            .debug_selector(|| "ql-header-overlay".into())
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            .bg(theme::alpha(theme::overlay(), VIDEO_HEADER_ALPHA))
            .when(playable, |d| {
                // Over the header, as over the floating bar, the controls stay: aiming at a
                // button in it must not make it fade away first.
                d.on_hover(cx.listener(|this, hovered: &bool, _, cx| {
                    this.controls_bar_hovered(*hovered, cx);
                }))
            })
            .child(self.quick_look_header(preview, cx));
        Some(match shown {
            Shown::Visible => overlay.into_any_element(),
            Shown::Hiding => gpui::AnimationExt::with_animation(
                overlay,
                "ql-header-overlay-fade",
                crate::motion::fast(),
                |el, t| el.opacity(1. - t),
            )
            .into_any_element(),
            Shown::Hidden => unreachable!("hidden returned above"),
        })
    }

    /// Quick Look title bar: kind icon, name over a details line (type, size, modified...), then
    /// Open, Open with, Show in folder (search results) and Close. A name too long for the bar
    /// shows whole on hover. The empty half beside the name drags the window, and in theater the
    /// header's title part ([`Self::quick_look_title`]) is the window's caption. Over a fullscreen
    /// video the bar floats over the picture (see [`Self::fullscreen_video_header`]).
    fn quick_look_header(&self, preview: &Preview, cx: &mut Context<Self>) -> impl IntoElement {
        let name = SharedString::from(arke_core::tree::leaf(&preview.entry.name).to_owned());
        let is_dir = preview.entry.is_dir_like();
        div()
            .debug_selector(|| "ql-header".into())
            .h(theme::h_bar())
            .flex_none()
            .flex()
            .items_center()
            .gap(theme::s_12())
            .pr(theme::s_8())
            .child(self.quick_look_title(name, preview, cx))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(theme::s_4())
                    // Immersive modes have no footer, so the header carries the way to the
                    // neighbouring items there; the normal card keeps the footer's.
                    .when(self.look_mode.immersive(), |d| {
                        let (index, total) = self.look_position();
                        let up = -std::f32::consts::FRAC_PI_2;
                        d.child(super::view::ghost_button_turned(
                            "ql-header-prev",
                            crate::assets::Icon::ChevronRight,
                            up,
                            index.is_some_and(|i| i > 0),
                            format!("{} (↑)", t!("preview.prev_item")),
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.look_step(false, window, cx);
                            }),
                        ))
                        .child(super::view::ghost_button_turned(
                            "ql-header-next",
                            crate::assets::Icon::ChevronRight,
                            -up,
                            index.is_some_and(|i| i + 1 < total),
                            format!("{} (↓)", t!("preview.next_item")),
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.look_step(true, window, cx);
                            }),
                        ))
                    })
                    .child(open_button(
                        "ql-open",
                        false,
                        cx.listener(|this, _: &ClickEvent, window, cx| this.look_open(window, cx)),
                    ))
                    .when(!is_dir, |d| {
                        d.child(super::ghost_button(
                            "ql-open-with",
                            crate::assets::Icon::OpenWith,
                            true,
                            t!("menu.choose_app"),
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                // The edit ends here: the app is about to open the item.
                                this.end_look_rename(window, cx);
                                if let Some(path) = this.preview.as_ref().map(|p| p.path.clone()) {
                                    this.choose_app(path, window);
                                }
                                cx.stop_propagation();
                            }),
                        ))
                    })
                    // In the folder itself the item is already selected behind the card; in search
                    // results and on a shelf item, go to it.
                    .when(self.search_mode || self.look_shelf.is_some(), |d| {
                        d.child(super::ghost_button(
                            "ql-reveal",
                            crate::assets::Icon::Folder,
                            true,
                            t!("menu.open_file_location"),
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.end_look_rename(window, cx);
                                if let Some(path) = this.preview.as_ref().map(|p| p.path.clone()) {
                                    let _ = this.events_tx.send(AppEvent::RevealPath(path));
                                }
                            }),
                        ))
                    })
                    .child(
                        div()
                            .w(px(1.))
                            .h(theme::s_16())
                            .mx(theme::s_4())
                            .bg(theme::line()),
                    )
                    .child(super::ghost_button(
                        "quick-look-close",
                        crate::assets::Icon::Close,
                        true,
                        format!("{} (Esc)", t!("toast.close")),
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.end_look_rename(window, cx);
                            this.close_quick_look(cx);
                        }),
                    )),
            )
    }

    /// The header's left part: the kind icon, the name over its details line. In theater the card
    /// is the window and this is its title bar, so the part drags the window as the top bar's
    /// empty space does (the veil puts the top bar's own drag areas out of reach). The buttons
    /// stay outside it, as siblings: the platform answers with the first caption area under the
    /// pointer, so an ancestor would take their clicks. A click on the name turns it into the
    /// rename box, drawn here: the same one a row gets.
    fn quick_look_title(
        &self,
        name: SharedString,
        preview: &Preview,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        // `WindowControlArea::Drag` is the app's caption mechanism; in fullscreen the platform
        // ignores it, and in the normal card only the empty half beside the name takes it (the
        // name's half must keep its presses: a click there renames).
        let theater = self.look_mode == LookMode::Theater;
        // The one box, when this is the item renamed from here.
        let renaming = self
            .renaming
            .as_ref()
            .filter(|r| r.look && *r.name == *preview.entry.name);
        // Where the list could rename it too: not in search results, not a shelf item (the tab
        // may show another folder with the same name), and only an item in the view. In theater
        // the title part is the window's caption, so a press there drags the window rather than
        // reaching us.
        let editable = renaming.is_none()
            && !theater
            && !self.search_mode
            && self.look_shelf.is_none()
            && self
                .view()
                .is_some_and(|view| view.iter().any(|e| e.name == preview.entry.name));
        let clicked = Arc::clone(&preview.entry.name);
        let details = |problem: Option<NameError>| match problem {
            Some(problem) => div()
                .id("ql-name-problem")
                .debug_selector(|| "ql-name-problem".into())
                .truncate()
                .text_size(theme::fs_12())
                .text_color(theme::danger())
                .tooltip(super::tooltip(SharedString::from(problem.to_string())))
                .child(problem.to_string())
                .into_any_element(),
            None => div()
                .truncate()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle_raised())
                .child(self.look_meta(preview))
                .into_any_element(),
        };
        // The title's left half, half the width: what is left of the part is the frame that
        // drags the window ([`Self::look_frame`]).
        let name_part = match renaming {
            Some(renaming) => div()
                .flex_1()
                .max_w(relative(0.5))
                .min_w_0()
                .flex()
                .flex_col()
                .child(Self::look_rename_box(
                    renaming.input.clone(),
                    renaming.problem,
                ))
                .child(details(renaming.problem)),
            None => div()
                .flex_1()
                .max_w(relative(0.5))
                .min_w_0()
                .flex()
                .flex_col()
                .child(
                    div()
                        .id("ql-name")
                        .debug_selector(|| "ql-name".into())
                        .truncate()
                        .font_weight(theme::FW_STRONG)
                        .tooltip(super::tooltip(name.clone()))
                        .when(editable, |d| {
                            // An I-beam over the name says it can be edited, as the side
                            // preview's title does.
                            d.cursor(gpui::CursorStyle::IBeam)
                                .hover(|s| s.bg(theme::wash()))
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                        this.start_look_rename(Arc::clone(&clicked), window, cx);
                                        // The press belongs to the name, not to the card.
                                        cx.stop_propagation();
                                    }),
                                )
                        })
                        .child(name),
                )
                .child(details(None)),
        };
        div()
            .id("ql-header-drag")
            .flex_1()
            .min_w_0()
            .h_full()
            .flex()
            .items_center()
            .gap(theme::s_12())
            .pl(theme::s_16())
            .debug_selector(move || {
                if theater {
                    "ql-header-drag".to_owned()
                } else {
                    "ql-header-static".to_owned()
                }
            })
            .when(theater, |d| d.window_control_area(WindowControlArea::Drag))
            .child(kind_icon(file_kind(&preview.entry), theme::icon_lg()))
            .child(name_part)
            // In theater the whole part is the caption and fullscreen is the window's content;
            // in the plain card the empty half beside the name takes the window's drag, so a
            // press on the bar moves the window.
            .when(self.look_mode == LookMode::Normal, |d| {
                d.child(Self::look_frame("ql-header-frame"))
            })
    }

    /// The card's empty frame — the half beside the title and the footer's middle — as the
    /// window's caption: Windows asks the app for the topmost control area under the pointer
    /// (`WM_NCHITTEST`), so holding the pointer there moves the window and a double-click
    /// maximizes it, as the app's title bar does. It is a sibling of the controls and never
    /// covers one: an area around a control would take its clicks.
    fn look_frame(id: &'static str) -> impl IntoElement {
        div()
            .id(id)
            .debug_selector(move || id.to_owned())
            .flex_1()
            .h_full()
            .window_control_area(WindowControlArea::Drag)
    }

    /// The rename box in Quick Look's title: a row's box at the header's height, across the
    /// title's left half ([`Self::quick_look_title`] keeps the name to that half). The reason a
    /// typed name can't be used goes on the details line below, not under the box, so the card's
    /// title bar keeps its height.
    fn look_rename_box(input: Entity<TextInput>, problem: Option<NameError>) -> AnyElement {
        div()
            .debug_selector(|| "ql-rename-box".to_owned())
            // Tab and Shift+Tab here go to the next and previous item, as in a row's box.
            .key_context("RenameBox")
            // Presses stay in the box: the header's own handlers would take them.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
            .h(theme::s_24())
            .px(theme::s_4())
            .flex()
            .items_center()
            .rounded(theme::r_4())
            .bg(theme::surface())
            .border_1()
            .border_color(if problem.is_some() {
                theme::danger()
            } else {
                theme::signal_line()
            })
            // Screen readers name the box "Rename".
            .when(crate::a11y::active(), |d| {
                d.child(crate::a11y::label_scope(t!("menu.rename").into_owned().into()))
            })
            .child(input)
            .when(crate::a11y::active(), |d| {
                d.child(crate::a11y::end_label_scope())
            })
            .into_any_element()
    }

    /// The details line under the name: kind, size and what matters for this kind (dimensions,
    /// pages, item count, encoding), then the modified date.
    fn look_meta(&self, preview: &Preview) -> String {
        let entry = &preview.entry;
        let mut parts = vec![type_label(entry)];
        match &preview.body {
            PreviewBody::Folder { total, .. } => {
                parts.push(tn!("info.items", *total).into_owned());
            }
            PreviewBody::Archive(listing) => parts.push(archive_summary(listing)),
            _ if entry.is_dir_like() => {}
            body => {
                parts.push(format_size(entry.size));
                match body {
                    PreviewBody::Image {
                        width,
                        height,
                        rotation,
                        ..
                    } if file_kind(entry) != FileKind::Video
                        && file_kind(entry) != FileKind::Cad =>
                    {
                        let (width, height) = if rotation % 2 == 1 {
                            (height, width)
                        } else {
                            (width, height)
                        };
                        parts.push(format!("{width} × {height}"));
                    }
                    PreviewBody::Pdf(view) => {
                        parts.push(tn!("preview.pages_n", view.render.pages as usize).into_owned());
                    }
                    PreviewBody::Slides(view) => {
                        parts.push(tn!("preview.slides_n", view.deck.count).into_owned());
                    }
                    PreviewBody::Video(view) => {
                        if let Some(meta) = view.meta {
                            if meta.width > 0 && meta.height > 0 {
                                parts.push(format!("{} × {}", meta.width, meta.height));
                            }
                            parts.push(format_duration(meta.duration_ms));
                        }
                    }
                    PreviewBody::Workbook(view) => {
                        parts.push(tn!("preview.sheets_n", view.book.names.len()).into_owned());
                    }
                    PreviewBody::Text { encoding, .. } => parts.push(match encoding {
                        TextEncoding::Legacy => t!("preview.encoding_legacy").into_owned(),
                        other => other.label().to_owned(),
                    }),
                    _ => {}
                }
            }
        }
        if let Some(time) = entry.modified {
            parts.push(self.services.shell.format_time(time));
        }
        parts.join(" · ")
    }

    /// Quick Look bottom bar: key hints on the left (when there's room), the item's position with
    /// previous / next on the right, and the empty middle that drags the window between them.
    fn quick_look_footer(
        &self,
        preview: &Preview,
        width: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let (index, total) = self.look_position();
        let pages = match &preview.body {
            PreviewBody::Pdf(view) => view.render.pages > 1,
            PreviewBody::Slides(view) => view.deck.slides.len() > 1,
            _ => false,
        };
        // A video's ← and → seek, so their hint shows for every video, one page or many.
        let video = matches!(&preview.body, PreviewBody::Video(_));
        // Pictures and PDF pages can be turned; nothing else has a view to turn.
        let rotate = matches!(
            &preview.body,
            PreviewBody::Image { .. } | PreviewBody::Pdf(_)
        );
        let up = -std::f32::consts::FRAC_PI_2;
        let markdown = matches!(&preview.body, PreviewBody::Markdown { .. });
        let text = matches!(&preview.body, PreviewBody::Text { inner: None, .. }) || markdown;
        let editing = text && self.text_editing();
        // Markdown's page has no find; its source does.
        let find = text && (!markdown || editing);
        let text = text.then_some(LookTextHints { editing, find });
        let hints = (width >= look_hints_min_w())
            .then(|| {
                Self::look_hints(
                    (index, total),
                    video,
                    pages,
                    rotate,
                    text,
                    width,
                    window,
                    cx,
                )
            })
            .flatten();
        div()
            .debug_selector(|| "ql-footer".into())
            .h(theme::h_ctx())
            .flex_none()
            .flex()
            .items_center()
            .gap(theme::s_16())
            .pl(theme::s_16())
            .pr(theme::s_8())
            .text_size(theme::fs_12())
            .text_color(theme::text_subtle_raised())
            .children(hints)
            .child(Self::look_frame("ql-footer-frame"))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(theme::s_2())
                    .child(super::view::ghost_button_turned(
                        "ql-prev-item",
                        crate::assets::Icon::ChevronRight,
                        up,
                        index.is_some_and(|i| i > 0),
                        format!("{} (↑)", t!("preview.prev_item")),
                        cx.listener(|this, _: &ClickEvent, window, cx| {
                            this.look_step(false, window, cx);
                        }),
                    ))
                    .child(
                        div()
                            .min_w(crate::theme::scaled_px(56.))
                            .flex()
                            .justify_center()
                            .text_color(theme::text_muted())
                            .child(
                                t!(
                                    "preview.position",
                                    index =
                                        arke_core::format::format_count(index.map_or(0, |i| i + 1)),
                                    total = arke_core::format::format_count(total)
                                )
                                .into_owned(),
                            ),
                    )
                    .child(div().debug_selector(|| "ql-next-item".into()).child(
                        super::view::ghost_button_turned(
                            "ql-next-item",
                            crate::assets::Icon::ChevronRight,
                            -up,
                            index.is_some_and(|i| i + 1 < total),
                            format!("{} (↓)", t!("preview.next_item")),
                            cx.listener(|this, _: &ClickEvent, window, cx| {
                                this.look_step(true, window, cx);
                            }),
                        ),
                    )),
            )
    }

    /// The footer's clickable key hints, fitted to `width`: the base four whenever they fit, and
    /// the preview's own hints only while they fit beside the position and its step buttons, so no
    /// language is ever clipped.
    fn look_hints(
        position: (Option<usize>, usize),
        video: bool,
        pages: bool,
        rotate: bool,
        text: Option<LookTextHints>,
        width: Pixels,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let (index, total) = position;
        let available = width - theme::s_16() - theme::s_8() - look_hints_right_w() - theme::s_16();
        let group_w = |group: &[LookHint]| {
            group
                .iter()
                .map(|hint| hint_w(window, *hint))
                .sum::<Pixels>()
                + theme::s_2() * (group.len() as f32 - 1.)
        };
        // Quick Look's text offers Ctrl+E, and Ctrl+F wherever there is a find. Markdown's page
        // has no find until its source is being edited.
        let text_group: Option<&[LookHint]> = text.map(|text| {
            if text.editing {
                &HINT_TEXT_EDIT[..]
            } else if text.find {
                &HINT_TEXT_READ[..]
            } else {
                &HINT_TEXT_EDIT_ONLY[..]
            }
        });
        let base = group_w(&HINT_MOVE)
            + group_w(&HINT_OPEN)
            + group_w(&HINT_CLOSE)
            + theme::s_8() * 2.
            + text_group.map_or(Pixels::ZERO, |group| theme::s_8() + group_w(group));
        if base > available {
            return None;
        }
        // A video's ← and → seek, so they come with play; a PDF or slide deck turns pages; a
        // picture or PDF turns. All only while the row still fits.
        let mut candidates: Vec<&[LookHint]> = Vec::new();
        if video {
            candidates.push(&HINT_PLAY);
            candidates.push(&HINT_SEEK);
        }
        if pages {
            candidates.push(&HINT_PAGES);
        }
        if rotate {
            candidates.push(&HINT_ROTATE);
        }
        let mut used = base;
        let mut extras: Vec<&[LookHint]> = Vec::new();
        for group in candidates {
            let next = used + theme::s_8() + group_w(group);
            if next > available {
                break;
            }
            used = next;
            extras.push(group);
        }
        let mut shown: Vec<&[LookHint]> = vec![&HINT_MOVE];
        if let Some(group) = text_group {
            shown.push(group);
        }
        shown.extend(extras);
        shown.push(&HINT_OPEN);
        shown.push(&HINT_CLOSE);
        let mut row = div()
            .debug_selector(|| "ql-hints".into())
            .flex()
            .flex_none()
            .items_center()
            .gap(theme::s_8());
        for group in shown {
            row = row.child(
                div().flex().items_center().gap(theme::s_2()).children(
                    group
                        .iter()
                        .map(|hint| hint_button(*hint, hint.enabled(index, total), cx)),
                ),
            );
        }
        Some(row.into_any_element())
    }

    /// A footer hint was clicked: the same action its key runs.
    fn look_hint(&mut self, hint: LookHint, window: &mut Window, cx: &mut Context<Self>) {
        match hint {
            LookHint::PrevItem => self.look_step(false, window, cx),
            LookHint::NextItem => self.look_step(true, window, cx),
            LookHint::Play => self.toggle_video_playback(cx),
            LookHint::SeekBack => {
                self.seek_quick_look_video(-SEEK_STEP_MS, cx);
            }
            LookHint::SeekForward => {
                self.seek_quick_look_video(SEEK_STEP_MS, cx);
            }
            LookHint::PagePrev => {
                self.turn_pdf_page(PageTurn::Prev, cx);
            }
            LookHint::PageNext => {
                self.turn_pdf_page(PageTurn::Next, cx);
            }
            LookHint::RotateRight => {
                self.rotate_look(true, window.scale_factor(), cx);
            }
            LookHint::RotateLeft => {
                self.rotate_look(false, window.scale_factor(), cx);
            }
            LookHint::TextEdit => {
                self.text_toggle_edit(cx);
            }
            LookHint::TextSave => {
                self.text_save(cx);
            }
            LookHint::TextFind => {
                self.open_text_find(window, cx);
            }
            LookHint::Open => self.look_open(window, cx),
            LookHint::Close => {
                self.end_look_rename(window, cx);
                self.close_quick_look(cx);
            }
        }
    }

    /// Quick Look's Open: enter a folder, or open a file with its default app; either way Quick
    /// Look closes.
    fn look_open(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // An edit in the title ends here: the path about to open is the one on disk.
        self.end_look_rename(window, cx);
        let Some((path, is_dir)) = self
            .preview
            .as_ref()
            .map(|p| (p.path.clone(), p.entry.is_dir_like()))
        else {
            return;
        };
        self.close_quick_look(cx);
        if is_dir {
            self.navigate(path, arke_core::NavKind::New, cx);
        } else {
            self.open_file(path, cx);
        }
    }

    /// Quick Look's previous / next buttons: the item before or after the cursor, as ↑ and ↓ do
    /// in a list. On a shelf item they walk the shelf instead (`look_shelf_step`).
    fn look_step(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.look_shelf_step(forward, cx) {
            return;
        }
        // Moving to another item leaves the box behind: the edit ends, uncommitted.
        self.end_look_rename(window, cx);
        self.cancel_typeahead();
        let Some(cursor) = self.current_cursor() else {
            return;
        };
        let next = if forward {
            cursor + 1
        } else if let Some(prev) = cursor.checked_sub(1) {
            prev
        } else {
            return;
        };
        if next < self.list_len() {
            self.select_index(next, cx);
        }
    }

    /// The shelf's files that can be previewed, in the shelf's own order (folders and items that
    /// are gone have nothing to show).
    fn shelf_look_paths(cx: &gpui::App) -> Vec<PathBuf> {
        crate::shelf::ShelfStore::global_ref(cx).map_or_default(|store| {
            store
                .shelf()
                .items()
                .iter()
                .filter(|item| !item.missing && !item.is_dir)
                .map(|item| item.path.clone())
                .collect()
        })
    }

    /// Opens Quick Look on a shelf item without going to its folder: the tab keeps the folder it
    /// shows (a shelf item's double click). The item's details are read off the UI thread, since
    /// its folder isn't listed here; the card follows the shelf with ↑/↓ from there.
    pub(crate) fn look_shelf_item(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        if self.text_has_unsaved() {
            self.notice = Some(t!("preview.save_first").into_owned());
            cx.notify();
            return;
        }
        let mut paths = Self::shelf_look_paths(cx);
        let key = crate::folder_views::folder_key(&path);
        let ix = paths
            .iter()
            .position(|other| crate::folder_views::folder_key(other) == key);
        let ix = match ix {
            Some(ix) => ix,
            // Not on the shelf any more (or a folder): just this item, so the card still opens.
            None => {
                paths = vec![path.clone()];
                0
            }
        };
        self.open_shelf_look(paths, ix, cx);
    }

    /// Shows `paths[ix]` as a shelf item: the shelf list Quick Look steps through and the item to
    /// read. Replacing whatever the card showed before.
    fn open_shelf_look(&mut self, paths: Vec<PathBuf>, ix: usize, cx: &mut Context<Self>) {
        let Some(path) = paths.get(ix).cloned() else {
            return;
        };
        self.end_shelf_look_rename(cx);
        self.look_shelf = Some(ShelfLook { paths, ix });
        self.look_shelf_gen += 1;
        let generation = self.look_shelf_gen;
        // The card opens on the item: the old one stays up (a step between items) until the new
        // item's details land.
        if !self.quick_look {
            self.toggle_quick_look_now(cx);
        }
        let fs = Arc::clone(&self.services.fs);
        let tx = self.events_tx.clone();
        let stat_path = path.clone();
        spawn_thread("shelf-look-stat", move || {
            let entry = fs.stat(&stat_path).ok();
            let _ = tx.send(AppEvent::ShelfLookEntry {
                generation,
                path: stat_path,
                entry: entry.map(Box::new),
            });
        });
        cx.notify();
    }

    /// A shelf item's details landed: the card reads it. Dropped when another item was asked for
    /// meanwhile, or the card closed.
    pub(super) fn handle_shelf_look_entry(
        &mut self,
        generation: u64,
        path: PathBuf,
        entry: Option<Entry>,
        cx: &mut Context<Self>,
    ) {
        if generation != self.look_shelf_gen || self.look_shelf.is_none() {
            return;
        }
        let Some(entry) = entry else {
            // Gone from its folder: nothing to show, and the shelf's next check marks it.
            let fs = Arc::clone(&self.services.fs);
            crate::shelf::ShelfStore::global(cx).update(cx, |s, cx| s.recheck(fs, cx));
            self.notice = Some(t!("shelf.missing", path = path.display()).into_owned());
            self.set_preview(None, cx);
            self.close_quick_look(cx);
            cx.notify();
            return;
        };
        let target = self.pdf_target();
        self.start_preview(path, entry, target, cx);
    }

    /// ↑/↓ and the card's previous / next buttons on a shelf item: the shelf's next file, the
    /// folder shown staying as it is. `false` when the card isn't on a shelf item (the list's
    /// cursor moves instead), or at the shelf's ends.
    pub(super) fn look_shelf_step(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        let Some(look) = self.look_shelf.as_ref() else {
            return false;
        };
        // The shelf may have changed since the card opened (items removed): step from where the
        // item on screen is now.
        let paths = Self::shelf_look_paths(cx);
        let here = self
            .preview
            .as_ref()
            .map(|preview| crate::folder_views::folder_key(&preview.path));
        let current = here
            .and_then(|key| {
                paths
                    .iter()
                    .position(|path| crate::folder_views::folder_key(path) == key)
            })
            .or(Some(look.ix));
        let Some(current) = current.filter(|ix| *ix < paths.len()) else {
            return true;
        };
        let next = if forward {
            current + 1
        } else {
            match current.checked_sub(1) {
                Some(prev) => prev,
                None => return true,
            }
        };
        if next >= paths.len() {
            return true;
        }
        self.end_shelf_look_rename(cx);
        self.cancel_typeahead();
        self.open_shelf_look(paths, next, cx);
        true
    }

    /// A name being edited in the card's title belongs to the list; a shelf item's title has no
    /// box to be in, so an edit left over from before the card moved to the shelf ends here.
    fn end_shelf_look_rename(&mut self, cx: &mut Context<Self>) {
        if self.renaming.as_ref().is_some_and(|r| r.look) {
            self.renaming = None;
            cx.notify();
        }
    }

    /// The item the card is on and how many the card steps through: the shelf's, while it shows a
    /// shelf item, else the list's cursor in the list.
    fn look_position(&self) -> (Option<usize>, usize) {
        match &self.look_shelf {
            Some(look) => (Some(look.ix), look.paths.len()),
            None => (self.current_cursor(), self.list_len()),
        }
    }

    /// Auto-next: opened the first playable video after the cursor in the listing. Text, folders,
    /// remote and cloud placeholders are skipped; `false` when there is nothing to open (the
    /// ended frame stays). A title edit in progress wins: auto-next never moves the item under it.
    fn advance_to_next_video(&mut self, cx: &mut Context<Self>) -> bool {
        // Quick Look on a shelf item: the next video there is the shelf's next file, which the
        // step itself only opens when it is one (`sync_video_session` decides whether it plays).
        if self.look_shelf.is_some() {
            return self.look_shelf_step(true, cx);
        }
        if self.search_mode || self.renaming.as_ref().is_some_and(|r| r.look) {
            return false;
        }
        let Some(cursor) = self.current_cursor() else {
            return false;
        };
        let Some(dir) = self.model.as_ref().map(|m| m.path.clone()) else {
            return false;
        };
        let Some(entries) = self.view() else {
            return false;
        };
        let next = (cursor + 1..entries.len()).find(|&ix| {
            let entry = &entries[ix];
            playable_video(&dir.join(&*entry.name), entry)
        });
        let Some(ix) = next else {
            return false;
        };
        self.select_index(ix, cx);
        true
    }
}

/// Quick Look card size for a window, shaped for a video of `fit` (width, height): the card hugs
/// the picture's own ratio so the whole frame shows without the stage's extra background. A
/// portrait picture keeps the plain card's height and takes the picture's width plus room on both
/// sides; a landscape or square one is fitted inside the plain card's stage, then the title bar,
/// the key-hint strip and the two hairlines are added back around it.
///
/// The plain card is most of the window, keeping a margin on every side, and no larger than
/// [`theme::ql_max_w()`] × [`theme::ql_max_h()`] on big screens. Anything that isn't a video, a
/// size without both sides, or a window too narrow for the hints gets the plain card (or a card
/// clamped to the hints' width); a picture narrower than that keeps its background on both sides
/// rather than being cropped.
pub(crate) fn look_card_for(
    viewport: gpui::Size<Pixels>,
    fit: Option<(u32, u32)>,
) -> gpui::Size<Pixels> {
    let side = |total: Pixels, max: Pixels| {
        let margin = (total * (1. - LOOK_SHARE) / 2.).max(theme::ql_margin());
        (total - margin * 2.).min(max).max(px(1.))
    };
    let plain = gpui::size(
        side(viewport.width, theme::ql_max_w()),
        side(viewport.height, theme::ql_max_h()),
    );
    let Some((width, height)) = fit.filter(|(w, h)| *w > 0 && *h > 0) else {
        return plain;
    };
    let stage = look_stage(viewport);
    if height > width {
        // Portrait: the plain card's height, the picture's width plus room on both sides.
        let picture_h = (stage.height - video_bar_room()).max(px(1.));
        let picture_w = picture_h * width as f32 / height as f32;
        return gpui::size(
            (picture_w + pdf_pad() * 2.)
                .max(look_hints_min_w())
                .min(plain.width)
                .max(px(1.)),
            plain.height,
        );
    }
    // Landscape or square: the picture fitted in the plain stage, the bars around it.
    let picture = fit_rect(Bounds::new(Point::default(), stage), width, height).size;
    gpui::size(
        picture
            .width
            .max(look_hints_min_w())
            .min(plain.width)
            .max(px(1.)),
        (picture.height + theme::h_bar() + theme::h_ctx() + px(2.))
            .min(plain.height)
            .max(px(1.)),
    )
}

/// Quick Look's plain card size for a window: most of it, keeping a margin on every side, and no
/// larger than [`theme::ql_max_w()`] × [`theme::ql_max_h()`] on big screens; tests compare the
/// fitted card against it.
#[cfg(test)]
pub(crate) fn look_card(viewport: gpui::Size<Pixels>) -> gpui::Size<Pixels> {
    look_card_for(viewport, None)
}

/// (Width, height) of the video Quick Look shows, once the player reported them; `None` for
/// anything but a video, one whose size isn't known yet, and a size without both sides.
fn video_fit(body: &PreviewBody) -> Option<(u32, u32)> {
    let PreviewBody::Video(view) = body else {
        return None;
    };
    view.meta
        .map(|meta| (meta.width, meta.height))
        .filter(|(w, h)| *w > 0 && *h > 0)
}

/// [`video_fit`] when the picture is portrait, which is the card shape whose picture sits above
/// the control bar's strip; `None` for a landscape or square video.
fn portrait_fit(body: &PreviewBody) -> Option<(u32, u32)> {
    video_fit(body).filter(|(w, h)| *h > *w)
}

/// Quick Look's stage (between the title and bottom bars and their hairlines) for a window, when
/// the card is shaped for a video of `fit` (see [`look_card_for`]).
fn look_stage_for(viewport: gpui::Size<Pixels>, fit: Option<(u32, u32)>) -> gpui::Size<Pixels> {
    let card = look_card_for(viewport, fit);
    gpui::size(
        card.width,
        (card.height - theme::h_bar() - theme::h_ctx() - px(2.)).max(px(1.)),
    )
}

/// Quick Look's plain stage (between the title and bottom bars and their hairlines) for a window.
fn look_stage(viewport: gpui::Size<Pixels>) -> gpui::Size<Pixels> {
    look_stage_for(viewport, None)
}

/// The stage when the card is the whole window (theater, fullscreen): the title bar above it and
/// the stage's own two hairlines, and no key-hint strip below.
fn look_stage_fill(viewport: gpui::Size<Pixels>) -> gpui::Size<Pixels> {
    gpui::size(
        viewport.width,
        (viewport.height - theme::h_bar() - px(2.)).max(px(1.)),
    )
}

/// Width of the label column in the preview pane's Info list (the icon and the longest label).
fn detail_label_w() -> gpui::Pixels {
    crate::theme::scaled_px(96.)
}

/// A path that may wrap after each separator: the line breaker doesn't break after a backslash by
/// itself, so a zero-width space after every one gives it the place to. Spaces inside names become
/// no-break spaces, so a name like "Project 2026" isn't split at its space.
fn wrappable_path(path: &str) -> String {
    path.replace(' ', "\u{a0}").replace('\\', "\\\u{200b}")
}

/// The small icon in front of a detail in the preview pane's Info list, by the detail's (translated)
/// label.
fn detail_icon(key: &str) -> Option<crate::assets::Icon> {
    use crate::assets::Icon;
    // One icon per row, so no two rows of one item look alike.
    let icons = [
        ("col.type", Icon::FileExt),
        ("col.size", Icon::Drive),
        ("col.created", Icon::Calendar),
        ("col.modified", Icon::Clock),
        ("col.location", Icon::Folder),
        ("preview.dimensions", Icon::Dimensions),
        ("preview.duration", Icon::History),
        ("preview.taken", Icon::Image),
        ("preview.camera", Icon::Camera),
        ("preview.lens", Icon::Lens),
        ("preview.exposure", Icon::Sun),
        ("preview.encoding", Icon::Font),
        ("preview.gzip_name", Icon::FtArchive),
        ("preview.gzip_size", Icon::Zip),
        ("preview.pages", Icon::PageLine),
        ("preview.sheets", Icon::FtSheet),
        ("preview.slides", Icon::FtSlides),
    ];
    icons
        .into_iter()
        .find(|(label, _)| t!(*label) == key)
        .map(|(_, icon)| icon)
}

/// A small icon button for actions next to content (the preview pane's title row): its icon
/// lights up on a light wash under the mouse, where toolbars' `ghost_button` uses the stronger
/// pressed wash.
fn quiet_button(
    id: &'static str,
    icon: crate::assets::Icon,
    enabled: bool,
    tip: impl std::fmt::Display,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    use crate::a11y::A11yExt as _;
    use crate::workspace::TooltipBelowExt as _;
    let tip = SharedString::from(tip.to_string());
    div()
        .id(id)
        .group(id)
        .a11y_button(tip.clone())
        .a11y_disabled(!enabled)
        .size(theme::h_ctl_sm())
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(theme::r_8())
        .when(enabled, |d| {
            d.cursor_pointer()
                .hover(|s| s.bg(theme::wash()))
                .on_click(on_click)
        })
        .child(
            gpui::svg()
                .path(icon.path())
                .size(theme::icon())
                .text_color(theme::text_muted())
                .when(enabled, |s| {
                    s.group_hover(id, |s| s.text_color(theme::text()))
                }),
        )
        .tooltip_below(tip)
}

/// What sits behind Quick Look's content: the darker stage for images, PDFs and pages to read (so
/// they read edge to edge, or as a sheet), paper for text and code, the card itself for lists and
/// empty states.
fn look_backdrop(preview: &Preview, editing: bool) -> gpui::Rgba {
    match &preview.body {
        // Markdown's source is paper, like text; its page sits on the stage as a sheet.
        PreviewBody::Markdown { .. } if editing => theme::surface(),
        // Pages to read sit on the stage too, as a sheet (see the Markdown and document bodies).
        PreviewBody::Image { .. }
        | PreviewBody::Pdf(_)
        | PreviewBody::Slides(_)
        | PreviewBody::Video(_)
        | PreviewBody::Markdown { .. }
        | PreviewBody::Document(_)
        | PreviewBody::Mail(_) => theme::stage(),
        PreviewBody::Loading(_) if media_loading(&preview.entry) => theme::stage(),
        PreviewBody::Text { .. } => theme::surface(),
        _ => theme::overlay(),
    }
}

/// Kinds Quick Look shows on the darker stage (images, PDF pages, slides).
fn on_stage(entry: &Entry) -> bool {
    matches!(
        file_kind(entry),
        FileKind::Image | FileKind::Pdf | FileKind::Cad
    ) || arke_core::office::office_kind(&entry.name)
        == Some(arke_core::office::OfficeKind::Presentation)
}

/// Media that waits behind a picture-shaped placeholder: what lands on the stage as a picture
/// (images, PDF pages, slides) and a video, which lands as its frame.
fn media_loading(entry: &Entry) -> bool {
    on_stage(entry) || file_kind(entry) == FileKind::Video
}

/// Whether Quick Look plays this item in place: a video with content on this device or on a
/// share. A cloud placeholder or a server file would have to come down whole first.
fn playable_video(path: &Path, entry: &Entry) -> bool {
    arke_core::filetype::can_video_thumbnail(entry) && !arke_core::remote::is_remote(path)
}

/// A pill floating at the bottom of Quick Look's stage (page control, zoom). It occludes, so
/// clicks on it don't reach the image underneath.
/// `end` puts it in the bottom-right corner instead of the middle.
fn floating(pill: gpui::Stateful<gpui::Div>, end: bool) -> AnyElement {
    floating_styled(self::pill(pill), end)
}

/// Flattens an outline into rows `(title, destination page, depth)`, in document order.
fn pdf_outline_rows(
    items: &[crate::pdfium::OutlineItem],
    depth: usize,
    rows: &mut Vec<(String, Option<u32>, usize)>,
) {
    for item in items {
        if rows.len() >= 200 {
            return;
        }
        rows.push((item.title.clone(), item.page, depth));
        pdf_outline_rows(&item.children, depth + 1, rows);
    }
}

/// [`floating`] for a pill already styled ([`pill_on`]): the placement only.
fn floating_styled(pill: gpui::Stateful<gpui::Div>, end: bool) -> AnyElement {
    div()
        .absolute()
        .bottom(theme::s_12())
        .left_0()
        .right_0()
        .px(theme::s_12())
        .flex()
        .when(end, gpui::Styled::justify_end)
        .when(!end, gpui::Styled::justify_center)
        .child(pill)
        .into_any_element()
}

/// The pill itself, whatever places it: it occludes, so clicks on it don't reach what's behind.
fn pill(pill: gpui::Stateful<gpui::Div>) -> gpui::Stateful<gpui::Div> {
    pill_on(pill, theme::overlay())
}

/// [`pill`] on a given background: the video controls' lets a little of the picture through, since
/// they sit over it and a subtitle may be under them.
fn pill_on(pill: gpui::Stateful<gpui::Div>, bg: gpui::Rgba) -> gpui::Stateful<gpui::Div> {
    pill.occlude()
        .h(theme::h_ctl() + theme::s_4())
        .p(theme::s_2())
        .flex()
        .items_center()
        .gap(theme::s_2())
        .rounded(theme::R_FULL)
        .bg(bg)
        .shadow(theme::elev_float())
        .text_size(theme::fs_12())
        .text_color(theme::text_muted())
}

/// Over a video that can't be played here: the picture stays, with a pill saying why it doesn't
/// move.
fn video_notice() -> AnyElement {
    div()
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .child(
            div()
                .id("ql-video-unsupported")
                .debug_selector(|| "ql-video-unsupported".into())
                .occlude()
                .h(theme::h_ctl() + theme::s_4())
                .px(theme::s_16())
                .flex()
                .items_center()
                .rounded(theme::R_FULL)
                .bg(theme::overlay())
                .shadow(theme::elev_float())
                .text_size(theme::fs_12())
                .text_color(theme::text_muted())
                .child(t!("preview.video_unsupported").into_owned()),
        )
        .into_any_element()
}

/// "Open" text button (Quick Look's title bar and its empty states); `primary` fills it with the
/// accent.
fn open_button(
    id: &'static str,
    primary: bool,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let label = SharedString::from(t!("menu.open").into_owned());
    div()
        .id(id)
        .debug_selector(move || id.to_owned())
        .a11y_button(label.clone())
        .h(if primary {
            theme::h_ctl()
        } else {
            theme::h_ctl_sm()
        })
        .px(if primary {
            theme::s_16()
        } else {
            theme::s_12()
        })
        .flex()
        .flex_none()
        .items_center()
        .rounded(theme::r_8())
        .cursor_pointer()
        .text_size(if primary {
            theme::fs_14()
        } else {
            theme::fs_12()
        })
        .when(primary, |d| {
            d.bg(theme::signal())
                .text_color(theme::on_signal())
                .hover(|s| s.opacity(0.9))
        })
        .when(!primary, |d| {
            d.border_1()
                .border_color(theme::line_strong())
                .hover(|s| s.bg(theme::wash()))
        })
        .on_click(on_click)
        .child(label)
}

/// Quick Look's empty states: the kind icon large, a title, an optional detail line, and an Open
/// button.
fn look_empty(icon: AnyElement, detail: Option<SharedString>, open: AnyElement) -> AnyElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(theme::s_8())
        .px(theme::s_24())
        .child(div().mb(theme::s_8()).child(icon))
        .child(
            div()
                .text_size(theme::fs_15())
                .font_weight(theme::FW_STRONG)
                .child(t!("preview.no_preview").into_owned()),
        )
        .children(detail.map(|detail| {
            div()
                .max_w(theme::tooltip_max_w())
                .text_center()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle_raised())
                .child(detail)
        }))
        .child(div().mt(theme::s_12()).child(open))
        .into_any_element()
}

/// A key in Quick Look's hints, like the toolbar's shortcut badges but legible on the card.
fn key_cap(key: &'static str) -> impl IntoElement {
    div()
        .min_w(theme::s_16())
        .px(theme::s_4())
        .flex()
        .justify_center()
        .rounded(theme::r_4())
        .border_1()
        .border_color(theme::line_strong())
        .text_size(theme::fs_11())
        .child(key)
}

/// Smallest card width that still shows the key hints next to the position.
fn look_hints_min_w() -> gpui::Pixels {
    crate::theme::scaled_px(640.)
}

/// Room the position and its two step buttons take at the right of the footer, leaving nothing
/// for the hints to overlap.
fn look_hints_right_w() -> gpui::Pixels {
    theme::h_ctl() * 2. + crate::theme::scaled_px(56.) + theme::s_2() * 2.
}

/// How far ← and → (and their footer hints) move a video.
pub(super) const SEEK_STEP_MS: i64 = 5_000;

/// One clickable key hint in Quick Look's footer: the keys that do it, the verb it shows, and the
/// action a click runs.
#[derive(Clone, Copy)]
enum LookHint {
    PrevItem,
    NextItem,
    Play,
    SeekBack,
    SeekForward,
    PagePrev,
    PageNext,
    RotateRight,
    RotateLeft,
    TextEdit,
    TextSave,
    TextFind,
    Open,
    Close,
}

impl LookHint {
    /// The element id suffix, and the `ql-hint-*` selector tests click.
    const fn slug(self) -> &'static str {
        match self {
            Self::PrevItem => "prev",
            Self::NextItem => "next",
            Self::Play => "play",
            Self::SeekBack => "seek-back",
            Self::SeekForward => "seek-forward",
            Self::PagePrev => "page-prev",
            Self::PageNext => "page-next",
            Self::RotateRight => "rotate-right",
            Self::RotateLeft => "rotate-left",
            Self::TextEdit => "edit",
            Self::TextSave => "save",
            Self::TextFind => "find",
            Self::Open => "open",
            Self::Close => "close",
        }
    }

    /// The keys that do this, as drawn in the caps.
    const fn keys(self) -> &'static [&'static str] {
        match self {
            Self::PrevItem => &["↑"],
            Self::NextItem => &["↓"],
            Self::Play => &["P", "K"],
            // A video's ← and → seek, a PDF's or a slide deck's turn pages: the same keys.
            Self::SeekBack | Self::PagePrev => &["←"],
            Self::SeekForward | Self::PageNext => &["→"],
            Self::RotateRight => &["Ctrl+Shift", "+"],
            Self::RotateLeft => &["Ctrl+Shift", "-"],
            Self::TextEdit => &["Ctrl", "E"],
            Self::TextSave => &["Ctrl", "S"],
            Self::TextFind => &["Ctrl", "F"],
            Self::Open => &["Enter"],
            Self::Close => &["Esc"],
        }
    }

    /// Whether the hint is drawn as a compact glyph button (its keys live in the tooltip),
    /// because two key-and-verb buttons would not fit beside a PDF's page hints.
    const fn compact(self) -> bool {
        matches!(self, Self::RotateRight | Self::RotateLeft)
    }

    /// The glyph a compact hint draws.
    const fn glyph(self) -> &'static str {
        match self {
            Self::RotateRight => "↻",
            Self::RotateLeft => "↺",
            _ => "",
        }
    }

    /// The verb, from the locales.
    fn label(self) -> String {
        match self {
            Self::PrevItem => t!("preview.ql_hint_prev").into_owned(),
            Self::NextItem => t!("preview.ql_hint_next").into_owned(),
            Self::Play => t!("preview.ql_key_play").into_owned(),
            Self::SeekBack => t!("preview.ql_hint_seek_back").into_owned(),
            Self::SeekForward => t!("preview.ql_hint_seek_forward").into_owned(),
            Self::PagePrev => t!("preview.prev_page").into_owned(),
            Self::PageNext => t!("preview.next_page").into_owned(),
            Self::RotateRight => t!("preview.ql_hint_rotate_right").into_owned(),
            Self::RotateLeft => t!("preview.ql_hint_rotate_left").into_owned(),
            Self::TextEdit => t!("preview.ql_hint_edit").into_owned(),
            Self::TextSave => t!("preview.ql_hint_save").into_owned(),
            Self::TextFind => t!("preview.ql_hint_find").into_owned(),
            Self::Open => t!("menu.open").into_owned(),
            Self::Close => t!("toast.close").into_owned(),
        }
    }

    /// Whether the hint can act now: the same edge guards ↑ and ↓ have, so a click at the first or
    /// last item does nothing.
    fn enabled(self, index: Option<usize>, total: usize) -> bool {
        match self {
            Self::PrevItem => index.is_some_and(|i| i > 0),
            Self::NextItem => index.is_some_and(|i| i + 1 < total),
            _ => true,
        }
    }
}

const HINT_MOVE: [LookHint; 2] = [LookHint::PrevItem, LookHint::NextItem];
const HINT_PLAY: [LookHint; 1] = [LookHint::Play];
const HINT_SEEK: [LookHint; 2] = [LookHint::SeekBack, LookHint::SeekForward];
const HINT_PAGES: [LookHint; 2] = [LookHint::PagePrev, LookHint::PageNext];
const HINT_ROTATE: [LookHint; 2] = [LookHint::RotateRight, LookHint::RotateLeft];
const HINT_TEXT_EDIT_ONLY: [LookHint; 1] = [LookHint::TextEdit];
const HINT_TEXT_READ: [LookHint; 2] = [LookHint::TextEdit, LookHint::TextFind];
const HINT_TEXT_EDIT: [LookHint; 2] = [LookHint::TextSave, LookHint::TextFind];

/// What the footer's text hints offer: whether the source is being edited, and whether Ctrl+F can
/// search what is on screen.
#[derive(Clone, Copy)]
struct LookTextHints {
    editing: bool,
    find: bool,
}
const HINT_OPEN: [LookHint; 1] = [LookHint::Open];
const HINT_CLOSE: [LookHint; 1] = [LookHint::Close];

/// A footer hint as a button: its key caps, its verb, and the action its key does.
fn hint_button(hint: LookHint, enabled: bool, cx: &mut Context<Explorer>) -> AnyElement {
    let name = SharedString::from(format!("{} ({})", hint.label(), hint.keys().join(" ")));
    let label = hint.label();
    let compact = hint.compact();
    let content = if compact {
        div()
            .flex()
            .items_center()
            .justify_center()
            .text_size(theme::fs_14())
            .child(hint.glyph())
            .into_any_element()
    } else {
        div()
            .flex()
            .items_center()
            .gap(theme::s_4())
            .children(hint.keys().iter().copied().map(key_cap))
            .child(div().ml(theme::s_2()).child(label))
            .into_any_element()
    };
    div()
        .id(SharedString::from(format!("ql-hint-{}", hint.slug())))
        .debug_selector(move || format!("ql-hint-{}", hint.slug()))
        .a11y_button(name.clone())
        .a11y_disabled(!enabled)
        .h(theme::h_ctl_sm())
        .flex()
        .flex_none()
        .items_center()
        .gap(theme::s_4())
        .rounded(theme::r_4())
        .when(compact, |d| {
            d.w(theme::h_ctl_sm())
                .justify_center()
                .tooltip(super::tooltip(name))
        })
        .when(!compact, |d| d.px(theme::s_4()))
        .when(enabled, |d| {
            d.cursor_pointer()
                .hover(|s| s.bg(theme::wash_strong()).text_color(theme::text()))
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                    this.look_hint(hint, window, cx);
                }))
        })
        .when(!enabled, |d| d.text_color(theme::text_disabled()))
        .child(content)
        .into_any_element()
}

/// Width of the footer hint `hint` as a button.
fn hint_w(window: &Window, hint: LookHint) -> Pixels {
    if hint.compact() {
        return theme::h_ctl_sm();
    }
    let keys = hint.keys();
    let caps = keys.iter().map(|key| cap_w(window, key)).sum::<Pixels>()
        + theme::s_4() * (keys.len() as f32 - 1.);
    caps + theme::s_4()
        + theme::s_2()
        + text_w(window, &hint.label(), theme::fs_12())
        + theme::s_4() * 2.
}

/// Width of one key cap, as [`key_cap`] draws it: the key, its padding and the hairline border.
fn cap_w(window: &Window, key: &str) -> Pixels {
    (text_w(window, key, theme::fs_11()) + theme::s_4() * 2. + px(2.)).max(theme::s_16())
}

/// Width of `text` in the UI font at `size`.
fn text_w(window: &Window, text: &str, size: Pixels) -> Pixels {
    super::top_bar::text_width(text, size, gpui::FontWeight::NORMAL, window)
}
/// Share of the window Quick Look takes (before the margin and size caps).
const LOOK_SHARE: f32 = 0.88;
/// Room around a PDF page on the stage; below it the floating page control sits clear of the page.
fn pdf_pad() -> gpui::Pixels {
    theme::s_24()
}
fn pdf_pad_bottom() -> gpui::Pixels {
    crate::theme::scaled_px(56.)
}
/// The strip a portrait video's control bar sits in, below the picture. The card's width leaves
/// this much of the stage's height to the picture ([`look_card_for`]), and the stage draws the bar
/// in exactly this much ([`Explorer::video_look`]), so the two must agree. Not `pdf_pad_bottom`:
/// that one is the page control's room, close by coincidence.
fn video_bar_room() -> gpui::Pixels {
    theme::h_ctl() + theme::s_4() + theme::s_8()
}
/// How much of the video controls' background is opaque: they sit over the picture, subtitles
/// included, so a little of it shows through.
const VIDEO_CONTROLS_ALPHA: f32 = 0.92;
/// How much of the picture shows through the title bar floating over a fullscreen video.
const VIDEO_HEADER_ALPHA: f32 = 0.88;
/// The controls bar's size: play, time, seek, time, the speaker, speed, theater, fullscreen, with
/// the pill's padding. Fixed, so the bar can be placed and dragged before it is measured. The
/// speed's share fits its widest label (`0.75×`, `1.25×`) beside the chip's padding; the volume is
/// a panel over the speaker, not a slider in the bar.
fn video_controls_size() -> gpui::Size<Pixels> {
    gpui::size(
        theme::s_2() * 2.
            + theme::h_ctl() * 4.
            + crate::theme::scaled_px(38. + 200. + 38. + 56. + 30.)
            + theme::s_2() * 8.,
        theme::h_ctl() + theme::s_4(),
    )
}
/// The speaker's icon and tip for the volume now: waves for how loud it is, none for silence,
/// crossed when muted. From either silence the click brings the last volume back.
fn volume_icon() -> (crate::assets::Icon, String) {
    let muted = crate::prefs::video_muted();
    let volume = crate::prefs::video_volume();
    let icon = if muted {
        crate::assets::Icon::VolumeMute
    } else if volume <= 0. {
        crate::assets::Icon::VolumeOff
    } else if volume < 0.5 {
        crate::assets::Icon::VolumeLow
    } else {
        crate::assets::Icon::Volume
    };
    let tip = if muted || volume <= 0. {
        t!("preview.video_unmute").into_owned()
    } else {
        t!("preview.video_mute").into_owned()
    };
    (icon, tip)
}
/// The volume panel's width; the slider's hit area on the speaker's line.
fn volume_panel_width() -> Pixels {
    crate::theme::scaled_px(28.)
}
/// How much room the volume panel needs above the speaker: its padding, the percentage line, the
/// slider (its own height lives in `slider::volume_slider`), and the gap to the speaker.
fn volume_panel_room() -> Pixels {
    theme::s_4()
        + crate::theme::scaled_px(18.)
        + crate::theme::scaled_px(88.)
        + theme::s_6()
        + theme::s_6()
}
/// The room the bar has on the stage: the stage minus the bar, less a margin all round.
fn controls_room(stage: gpui::Size<Pixels>, bar: gpui::Size<Pixels>) -> gpui::Size<Pixels> {
    gpui::size(
        (stage.width - bar.width - theme::s_8() * 2.).max(px(0.)),
        (stage.height - bar.height - theme::s_8() * 2.).max(px(0.)),
    )
}
/// Where the bar's top-left goes for a share `(x, y)` of the room it has: `(0.5, 1.)` is bottom
/// center, the default.
fn controls_placement(
    stage: gpui::Size<Pixels>,
    bar: gpui::Size<Pixels>,
    at: (f32, f32),
) -> Point<Pixels> {
    let room = controls_room(stage, bar);
    point(
        theme::s_8() + room.width * at.0.clamp(0., 1.),
        theme::s_8() + room.height * at.1.clamp(0., 1.),
    )
}
/// The share of the room a top-left `origin` is at: the inverse of [`controls_placement`].
fn controls_share(
    stage: gpui::Size<Pixels>,
    bar: gpui::Size<Pixels>,
    origin: Point<Pixels>,
) -> (f32, f32) {
    let room = controls_room(stage, bar);
    let share = |offset: Pixels, room: Pixels| {
        if room <= px(0.) {
            0.5
        } else {
            ((offset - theme::s_8()) / room).clamp(0., 1.)
        }
    };
    (share(origin.x, room.width), share(origin.y, room.height))
}

/// Quick Look zoom: fit to window by default; the wheel zooms around the pointer, a click toggles
/// actual size (one image pixel per screen pixel), and a drag pans. A PDF page zoomed past fitting
/// is panned by dragging too. Everything else (text, documents, listings) zooms in steps with
/// Ctrl+wheel, kept from item to item until Quick Look closes.
pub(crate) struct Zoom {
    /// Step in [`DOC_ZOOMS`] for everything but images
    doc: usize,
    /// Wheel notches not yet turned into a document zoom step or a page turn (touchpads send
    /// fractions)
    wheel: f32,
    on: bool,
    /// Displayed size relative to actual size (1.0 = 100%) while `on`.
    scale: f32,
    /// Full-resolution image (long side up to [`ZOOM_SIDE`]); until loaded, the preview image is
    /// scaled up
    full: Option<Arc<RenderImage>>,
    generation: u64,
    /// Image top-left relative to the image area's top-left
    pan: Point<Pixels>,
    /// Press position and last position; releasing without much movement counts as a click
    press: Option<(Point<Pixels>, Point<Pixels>)>,
    /// Press position and the scroll offset at the press, while a zoomed PDF page is dragged
    pdf_press: Option<(Point<Pixels>, Point<Pixels>)>,
    /// Image area bounds, known after paint
    view: Rc<Cell<Bounds<Pixels>>>,
    /// A sharper window of the zoomed drawing (CAD), over the whole-drawing bitmap.
    cad_crop: Option<CadCrop>,
    /// The drawing window on its way, exactly as it was asked for.
    cad_pending: Option<CadCropRequest>,
    /// A drawing window the renderer failed on: not asked for again while it is the same request.
    cad_denied: Option<CadCropRequest>,
}

impl Default for Zoom {
    fn default() -> Self {
        Self {
            doc: DOC_ZOOM_NORMAL,
            wheel: 0.,
            on: false,
            scale: 0.,
            full: None,
            generation: 0,
            pan: Point::default(),
            press: None,
            pdf_press: None,
            view: Rc::default(),
            cad_crop: None,
            cad_pending: None,
            cad_denied: None,
        }
    }
}

/// Quick Look's document zoom steps (text size, or PDF page size relative to fitting the stage).
const DOC_ZOOMS: [f32; 10] = [0.75, 0.9, 1., 1.1, 1.25, 1.5, 1.75, 2., 2.5, 3.];
const DOC_ZOOM_NORMAL: usize = 2;
/// PDFs zoom further than text: past the whole-page budget a window render keeps the visible
/// part of the page sharp, so these steps stay usable at 800 % on any size of stage.
const PDF_ZOOMS: [f32; 14] = [
    0.75, 0.9, 1., 1.1, 1.25, 1.5, 1.75, 2., 2.5, 3., 4., 5., 6., 8.,
];
/// Longest side (device pixels) a zoomed PDF page is rendered at; past it the page is scaled up
/// (a full-screen page at 300 % would otherwise be a 100 MB bitmap). Past this line Quick Look
/// asks for a window render of what is on screen instead.
const PDF_ZOOM_SIDE: f32 = 4096.;
/// Largest side a window render may have, and the most pixels it may hold (96 MB BGRA).
const PDF_WINDOW_SIDE: f32 = 8192.;
const PDF_WINDOW_PIXELS: f32 = 24. * 1024. * 1024.;
/// How much of the viewport a window render covers beyond what is visible, each side.
const PDF_WINDOW_MARGIN: f32 = 0.25;
/// A window must still contain what is visible when the pointer is this far inside it (share of
/// the viewport), so panning a little does not ask for a new render.
const PDF_WINDOW_SLACK: f32 = 0.1;
/// How much of the viewport a drawing window covers beyond what is visible, each side.
const CAD_CROP_MARGIN: f32 = 0.25;
/// A drawing window must still contain what is visible when the view moves this share of the
/// viewport, so panning a little does not ask for a new render.
const CAD_CROP_SLACK: f32 = 0.1;
/// A drawing window rendered at another zoom is reused while the two scales are this close.
const CAD_CROP_ZOOM_SLACK: f32 = 0.1;

/// Preview pane frame ratio: pane width minus 32 padding, to height
const PANE_IMAGE_RATIO: f32 = 268. / 200.;

/// Where the side preview was drawn at the last layout, and the drag of the boundary between its
/// content frame and its details. Measured while drawing and read by the drag, which works from
/// the cursor's position, so it is a `Cell` shared with the drawing callbacks.
#[derive(Clone, Copy, Default)]
pub(crate) struct PaneSplit {
    /// Window y of the frame's top edge.
    top: Pixels,
    /// Height of the whole pane column, padding included.
    column: Pixels,
    /// How far below the frame's bottom edge the press landed, so the edge doesn't jump to the
    /// cursor.
    grab: Pixels,
    /// Dragged or reset but not saved yet (saved when the mouse is released).
    unsaved: bool,
    /// Pressed on the boundary and not released yet: a drag is under way.
    held: bool,
}
/// Pane frame for PDFs: height to width, a little squatter than A4 so details still fit
const PDF_FRAME_RATIO: f32 = 1.3;
/// The least height the side preview's frame keeps when the window is short (it gives up the rest
/// so the name and details stay on screen).
fn pane_frame_min_h() -> gpui::Pixels {
    crate::theme::scaled_px(96.)
}
/// The frame height for a picture of `content` pixels (`None`: not a picture): `frame_h`, or less
/// when the picture fitted to `frame_w` is shorter, but never below the smallest frame.
fn hugged_frame_h(
    frame_h: gpui::Pixels,
    frame_w: gpui::Pixels,
    content: Option<(u32, u32)>,
) -> gpui::Pixels {
    match content {
        Some((w, h)) if w > 0 && h > 0 => {
            let fitted = frame_w * (h as f32 / w as f32);
            frame_h.min(fitted).max(pane_frame_min_h().min(frame_h))
        }
        _ => frame_h,
    }
}
/// Long side of the high-res image for "actual size" (4096² × 4 ≈ 64 MB)
const ZOOM_SIDE: u32 = 4096;
/// Zoom change per wheel notch
const ZOOM_STEP: f32 = 1.2;
/// Largest zoom (relative to actual size)
const ZOOM_MAX: f32 = 16.;
/// Max items counted for the multi-select summary (beyond that only the count is shown)
const SUMMARY_MAX: usize = 5_000;
/// Number of kinds listed in the multi-select summary
const KINDS_SHOWN: usize = 6;

/// Unrotated PDF page box (MediaBox) plus its inherent `/Rotate`, enough to map text coordinates
/// onto the picture PDFium rendered.
#[derive(Clone, Copy)]
struct PdfGeometry {
    left: f32,
    bottom: f32,
    width: f32,
    height: f32,
    rotation: i32,
}

impl PdfGeometry {
    fn of(text: &crate::pdf_session::PageText) -> Self {
        let [left, bottom, right, top] = text.page.media;
        let width = (right - left).max(1.);
        let height = (top - bottom).max(1.);
        Self {
            left,
            bottom,
            width,
            height,
            rotation: text.page.rotation.rem_euclid(360),
        }
    }
}

/// Unrotated page point (PDF user space, y up) to normalized display coordinates (0..1, y down).
fn pdf_norm_point(geometry: PdfGeometry, x: f32, y: f32) -> (f32, f32) {
    let x = ((x - geometry.left) / geometry.width).clamp(0., 1.);
    let y = ((y - geometry.bottom) / geometry.height).clamp(0., 1.);
    match geometry.rotation {
        90 => (y, x),
        180 => (1. - x, y),
        270 => (1. - y, 1. - x),
        _ => (x, 1. - y),
    }
}

/// Normalized display point back to the unrotated page point, for hit-testing a click.
fn pdf_page_point(geometry: PdfGeometry, nx: f32, ny: f32) -> (f32, f32) {
    let nx = nx.clamp(0., 1.);
    let ny = ny.clamp(0., 1.);
    let (x, y) = match geometry.rotation {
        90 => (ny, nx),
        180 => (1. - nx, ny),
        270 => (1. - ny, 1. - nx),
        _ => (nx, 1. - ny),
    };
    (
        geometry.left + x * geometry.width,
        geometry.bottom + y * geometry.height,
    )
}

/// The display-space box of one character, normalized to the sheet.
fn pdf_char_norm(
    geometry: PdfGeometry,
    item: &crate::pdf_session::CharBox,
) -> (f32, f32, f32, f32) {
    let (l, r) = (item.l.min(item.r), item.l.max(item.r));
    let (b, t) = (item.b.min(item.t), item.b.max(item.t));
    let (x0, y0) = pdf_norm_point(geometry, l, t);
    let (x1, y1) = pdf_norm_point(geometry, r, t);
    let (x2, y2) = pdf_norm_point(geometry, l, b);
    let (x3, y3) = pdf_norm_point(geometry, r, b);
    (
        x0.min(x1).min(x2).min(x3),
        y0.min(y1).min(y2).min(y3),
        x0.max(x1).max(x2).max(x3),
        y0.max(y1).max(y2).max(y3),
    )
}

/// The character under a window point on the page, or the nearest one inside the sheet.
fn pdf_char_at(
    text: &crate::pdf_session::PageText,
    bounds: Bounds<Pixels>,
    position: Point<Pixels>,
) -> Option<usize> {
    if bounds.size.width <= px(0.) || bounds.size.height <= px(0.) || text.chars.is_empty() {
        return None;
    }
    let nx = ((position.x - bounds.left()) / bounds.size.width).clamp(0., 0.999);
    let ny = ((position.y - bounds.top()) / bounds.size.height).clamp(0., 0.999);
    if position.x < bounds.left() || position.y < bounds.top() {
        return None;
    }
    if position.x > bounds.right() || position.y > bounds.bottom() {
        return None;
    }
    let geometry = PdfGeometry::of(text);
    let (x, y) = pdf_page_point(geometry, nx, ny);
    let mut nearest = None;
    let mut nearest_distance = f32::INFINITY;
    for (index, item) in text.chars.iter().enumerate() {
        let (l, r) = (item.l.min(item.r), item.l.max(item.r));
        let (b, t) = (item.b.min(item.t), item.b.max(item.t));
        let inside = x >= l && x <= r && y >= b && y <= t;
        let cx = (l + r) * 0.5;
        let cy = (b + t) * 0.5;
        let distance = (x - cx).powi(2) + (y - cy).powi(2);
        if inside {
            return Some(index);
        }
        if distance < nearest_distance {
            nearest_distance = distance;
            nearest = Some(index);
        }
    }
    // A click in the margin still starts at the closest glyph.
    nearest
}

/// Selected characters joined as text. Surrogate pairs are combined; missing glyphs are skipped.
fn pdf_selection_text(text: &crate::pdf_session::PageText, selection: PdfTextSelection) -> String {
    let (start, end) = selection.range();
    let end = end.min(text.chars.len());
    let mut out = String::new();
    let mut high_surrogate: Option<u32> = None;
    for item in &text.chars[start.min(end)..end] {
        let unit = item.u;
        if (0xD800..0xDC00).contains(&unit) {
            high_surrogate = Some(unit);
            continue;
        }
        let scalar = if (0xDC00..0xE000).contains(&unit) {
            high_surrogate.take().and_then(|high| {
                char::from_u32(0x1_0000 + ((high - 0xD800) << 10) + (unit - 0xDC00))
            })
        } else {
            char::from_u32(unit)
        };
        if let Some(scalar) = scalar {
            out.push(scalar);
        }
    }
    out
}

/// The page's characters as a string, with each scalar's index in `text.chars`.
fn pdf_char_string(text: &crate::pdf_session::PageText) -> (String, Vec<usize>) {
    let mut out = String::new();
    let mut map = Vec::new();
    let mut high: Option<(u32, usize)> = None;
    for (index, item) in text.chars.iter().enumerate() {
        let unit = item.u;
        if (0xD800..0xDC00).contains(&unit) {
            high = Some((unit, index));
            continue;
        }
        let (scalar, at) = if (0xDC00..0xE000).contains(&unit) {
            let Some((high_unit, high_index)) = high.take() else {
                continue;
            };
            (
                char::from_u32(0x1_0000 + ((high_unit - 0xD800) << 10) + (unit - 0xDC00)),
                high_index,
            )
        } else {
            (char::from_u32(unit), index)
        };
        if let Some(scalar) = scalar {
            out.push(scalar);
            map.push(at);
        }
    }
    (out, map)
}

/// ASCII case-insensitive substring hits, as character ranges in the page's text layer.
fn pdf_find_matches(text: &crate::pdf_session::PageText, query: &str) -> Vec<PdfTextSelection> {
    let needle: Vec<char> = query.trim().to_ascii_lowercase().chars().collect();
    if needle.is_empty() {
        return Vec::new();
    }
    let (haystack, map) = pdf_char_string(text);
    let hay: Vec<char> = haystack.chars().collect();
    let mut hits = Vec::new();
    if needle.len() > hay.len() {
        return hits;
    }
    for start in 0..=hay.len() - needle.len() {
        let equal = hay[start..start + needle.len()]
            .iter()
            .zip(needle.iter())
            .all(|(a, b)| a.to_ascii_lowercase() == *b);
        if !equal {
            continue;
        }
        let first = map[start];
        let last = map[start + needle.len() - 1];
        if last >= first {
            hits.push(PdfTextSelection {
                anchor: first,
                focus: last,
            });
        }
    }
    hits
}

/// Highlight rectangles for the selected characters, merged into one box per line run.
fn pdf_selection_runs(
    text: &crate::pdf_session::PageText,
    selection: PdfTextSelection,
) -> Vec<(f32, f32, f32, f32)> {
    let (start, end) = selection.range();
    let end = end.min(text.chars.len());
    let geometry = PdfGeometry::of(text);
    let mut runs: Vec<(f32, f32, f32, f32)> = Vec::new();
    for item in &text.chars[start.min(end)..end] {
        let (x0, y0, x1, y1) = pdf_char_norm(geometry, item);
        if x1 - x0 <= f32::EPSILON || y1 - y0 <= f32::EPSILON {
            continue;
        }
        if let Some(last) = runs.last_mut() {
            let line = (y1 - y0) * 0.5;
            let overlaps_vertically = y0 < last.3 && y1 > last.1;
            let close_horizontally = x0 >= last.0 && x0 - last.2 <= line;
            if overlaps_vertically && close_horizontally {
                last.2 = last.2.max(x1);
                last.3 = last.3.max(y1);
                last.1 = last.1.min(y0);
                continue;
            }
        }
        runs.push((x0, y0, x1, y1));
    }
    runs
}

/// The sheet's selection highlight layer. Empty without text or selection.
fn pdf_selection_highlights(view: &PdfView, size: gpui::Size<Pixels>) -> Vec<AnyElement> {
    let Some(text) = view.render.text.as_deref() else {
        return Vec::new();
    };
    let mut selections = view.find_matches.clone();
    if let Some(active) = view.selection
        && !selections.contains(&active)
    {
        selections.push(active);
    }
    if selections.is_empty() {
        return Vec::new();
    }
    let (width, height) = (f32::from(size.width), f32::from(size.height));
    selections
        .into_iter()
        .flat_map(|selection| pdf_selection_runs(text, selection))
        .filter_map(|(x0, y0, x1, y1)| {
            let w = (x1 - x0) * width;
            let h = (y1 - y0) * height;
            (w > 0.5 && h > 0.5).then(|| {
                div()
                    .absolute()
                    .left(px(x0 * width))
                    .top(px(y0 * height))
                    .w(px(w))
                    .h(px(h))
                    .bg(theme::text_selection())
                    .rounded(px(1.))
                    .into_any_element()
            })
        })
        .collect()
}

/// Fit-to-window rect of the image within the image area (centered, aspect kept).
fn fit_rect(view: Bounds<Pixels>, width: u32, height: u32) -> Bounds<Pixels> {
    let aspect = width as f32 / height.max(1) as f32;
    let (vw, vh) = (view.size.width, view.size.height);
    let fw = vw.min(vh * aspect);
    let fh = fw / aspect;
    Bounds::new(
        point(
            view.origin.x + (vw - fw) / 2.,
            view.origin.y + (vh - fh) / 2.,
        ),
        gpui::size(fw, fh),
    )
}

/// Image size at 100% (logical pixels).
fn actual_size(width: u32, height: u32, scale: f32) -> gpui::Size<Pixels> {
    gpui::size(px(width as f32 / scale), px(height as f32 / scale))
}

/// Where Quick Look draws the image when not zoomed: fitted to the area, but never enlarged past
/// its actual size (`scale` is the window's scale factor). A small image stays sharp at 1:1 in
/// the middle instead of being blown up into a blur; the wheel still zooms past that.
fn shown_rect(view: Bounds<Pixels>, width: u32, height: u32, scale: f32) -> Bounds<Pixels> {
    let fit = fit_rect(view, width, height);
    let actual = actual_size(width, height, scale);
    if fit.size.width <= actual.width {
        return fit;
    }
    Bounds::new(
        point(
            view.origin.x + (view.size.width - actual.width) / 2.,
            view.origin.y + (view.size.height - actual.height) / 2.,
        ),
        actual,
    )
}

/// An image larger than the area can't be dragged past its edges; a smaller one stays centered.
fn clamp_pan(
    pan: Point<Pixels>,
    content: gpui::Size<Pixels>,
    view: gpui::Size<Pixels>,
) -> Point<Pixels> {
    let axis = |p: Pixels, c: Pixels, v: Pixels| {
        if c > v {
            p.max(v - c).min(px(0.))
        } else {
            (v - c) / 2.
        }
    };
    point(
        axis(pan.x, content.width, view.width),
        axis(pan.y, content.height, view.height),
    )
}

impl Explorer {
    /// Rotate the Quick Look picture or PDF a quarter turn. `false` when the preview is neither,
    /// or the picture could not be turned.
    pub(super) fn rotate_look(
        &mut self,
        clockwise: bool,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.quick_look {
            return false;
        }
        match self.preview.as_ref().map(|p| &p.body) {
            Some(PreviewBody::Image { .. }) => self.rotate_image_look(clockwise, scale, cx),
            Some(PreviewBody::Pdf(_)) => self.rotate_pdf_look(clockwise, cx),
            _ => false,
        }
    }

    fn rotate_image_look(&mut self, clockwise: bool, scale: f32, cx: &mut Context<Self>) -> bool {
        let Some(Preview {
            body:
                PreviewBody::Image {
                    image,
                    width,
                    height,
                    rotation,
                    ..
                },
            ..
        }) = self.preview.as_mut()
        else {
            return false;
        };
        let Some(turned) = crate::media::rotate_quarter(image, clockwise) else {
            return false;
        };
        let old = std::mem::replace(image, turned);
        crate::media::drop_image_later(old, cx);
        std::mem::swap(width, height);
        *rotation = if clockwise {
            (*rotation + 1) % 4
        } else {
            (*rotation + 3) % 4
        };
        let (width, height) = (*width, *height);

        // The high-resolution copy must turn with the body, or zoomed-in it would snap back.
        if let Some(full) = self.zoom.full.take() {
            match crate::media::rotate_quarter(&full, clockwise) {
                Some(turned) => {
                    self.zoom.full = Some(turned);
                    crate::media::drop_image_later(full, cx);
                }
                None => self.zoom.full = Some(full),
            }
        }
        if self.zoom.on {
            let view = self.zoom.view.get();
            let content = self.zoomed_size(width, height, scale);
            self.zoom.pan = clamp_pan(self.zoom.pan, content, view.size);
        }
        cx.notify();
        true
    }

    fn rotate_pdf_look(&mut self, clockwise: bool, cx: &mut Context<Self>) -> bool {
        let Some(preview) = self.preview.as_mut() else {
            return false;
        };
        let PreviewBody::Pdf(view) = &mut preview.body else {
            return false;
        };
        let page = view.pending.map_or(view.page, |(page, _, _)| page);
        view.rotate = if clockwise {
            (view.rotate + 1) % 4
        } else {
            (view.rotate + 3) % 4
        };
        // The old picture stays until the host returns the turned one.
        self.request_pdf_page(page, cx);
        true
    }

    /// The body's quarter turns, for turning a newly loaded full image to match.
    fn body_rotation(&self) -> u8 {
        match self.preview.as_ref().map(|p| &p.body) {
            Some(PreviewBody::Image { rotation, .. }) => *rotation,
            _ => 0,
        }
    }

    /// `image` turned to the body's rotation. The loader always decodes the file unrotated
    /// (EXIF only), so this lands the full copy the way the Quick Look picture is drawn.
    fn turn_for_body(&self, image: Arc<RenderImage>) -> Arc<RenderImage> {
        let mut image = image;
        for _ in 0..self.body_rotation() {
            let Some(turned) = crate::media::rotate_quarter(&image, true) else {
                break;
            };
            image = turned;
        }
        image
    }

    /// Back to fit-to-window, dropping the high-res image.
    pub(super) fn reset_zoom(&mut self, cx: &mut Context<Self>) {
        if let Some(image) = self.zoom.full.take() {
            crate::media::drop_image_later(image, cx);
        }
        self.clear_cad_crop(cx);
        self.zoom.on = false;
        self.zoom.press = None;
        self.zoom.pdf_press = None;
        self.zoom.generation += 1;
    }

    pub(super) fn handle_zoom_image(
        &mut self,
        generation: u64,
        image: Option<Arc<RenderImage>>,
        cx: &mut Context<Self>,
    ) {
        match image {
            Some(image) if generation == self.zoom.generation && self.zoom.on => {
                let image = self.turn_for_body(image);
                if let Some(old) = self.zoom.full.replace(image) {
                    crate::media::drop_image_later(old, cx);
                }
                cx.notify();
            }
            Some(image) => crate::media::drop_image_later(image, cx),
            None => {}
        }
    }

    /// Click toggles fit and actual size. When zooming in, the clicked point stays centered.
    fn toggle_zoom(&mut self, at: Point<Pixels>, scale: f32, cx: &mut Context<Self>) {
        let Some(Preview {
            path,
            body: PreviewBody::Image { width, height, .. },
            ..
        }) = &self.preview
        else {
            return;
        };
        let (width, height, path) = (*width, *height, path.clone());
        if self.zoom.on {
            self.zoom.on = false;
            cx.notify();
            return;
        }
        let view = self.zoom.view.get();
        let fit = shown_rect(view, width, height, scale);
        let fx = ((at.x - fit.origin.x) / fit.size.width).clamp(0., 1.);
        let fy = ((at.y - fit.origin.y) / fit.size.height).clamp(0., 1.);
        let content = actual_size(width, height, scale);
        let pan = point(
            view.size.width / 2. - content.width * fx,
            view.size.height / 2. - content.height * fy,
        );
        self.zoom.pan = clamp_pan(pan, content, view.size);
        self.zoom.on = true;
        self.zoom.scale = 1.;
        self.load_full_image(path, width, height);
        cx.notify();
    }

    /// Wheel over the image: zoom in or out by `notches` (positive = in), keeping the image point
    /// under the pointer `at` in place. Zooming out past fit-to-window goes back to fit.
    fn wheel_zoom(&mut self, at: Point<Pixels>, notches: f32, scale: f32, cx: &mut Context<Self>) {
        let Some(Preview {
            path,
            body: PreviewBody::Image { width, height, .. },
            ..
        }) = &self.preview
        else {
            return;
        };
        let (width, height, path) = (*width, *height, path.clone());
        let view = self.zoom.view.get();
        if view.size.width <= px(0.) || notches == 0. {
            return;
        }
        let actual = actual_size(width, height, scale);
        // Everything below is relative to the image area's top-left.
        let fit = shown_rect(
            Bounds::new(Point::default(), view.size),
            width,
            height,
            scale,
        );
        let fit_scale = fit.size.width / actual.width;
        let (current, pan) = if self.zoom.on {
            (self.zoom.scale, self.zoom.pan)
        } else {
            (fit_scale, fit.origin)
        };
        let next = (current * ZOOM_STEP.powf(notches)).min(ZOOM_MAX);
        if next <= fit_scale {
            self.zoom.on = false;
            cx.notify();
            return;
        }
        let pointer = at - view.origin;
        let shown = gpui::size(actual.width * current, actual.height * current);
        let fx = (pointer.x - pan.x) / shown.width;
        let fy = (pointer.y - pan.y) / shown.height;
        let content = gpui::size(actual.width * next, actual.height * next);
        let pan = point(
            pointer.x - content.width * fx,
            pointer.y - content.height * fy,
        );
        self.zoom.pan = clamp_pan(pan, content, view.size);
        self.zoom.scale = next;
        self.zoom.on = true;
        self.load_full_image(path, width, height);
        cx.notify();
    }

    /// The preview image is at most `IMAGE_SIDE` on the long side; when zoomed, load a sharp one
    /// in the background if the original is larger.
    fn load_full_image(&mut self, path: PathBuf, width: u32, height: u32) {
        // A CAD preview is already a bitmap of the drawing; the file itself isn't an image.
        let drawing = path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                extension.eq_ignore_ascii_case("dwg") || extension.eq_ignore_ascii_case("dxf")
            });
        if !drawing && self.zoom.full.is_none() && width.max(height) > IMAGE_SIDE {
            self.zoom.generation += 1;
            let generation = self.zoom.generation;
            let fs = Arc::clone(&self.services.fs);
            let tx = self.events_tx.clone();
            spawn_thread("zoom-image", move || {
                let image = fs
                    .read(&path, arke_core::filetype::MAX_THUMBNAIL_SOURCE)
                    .ok()
                    .and_then(|bytes| arke_core::thumbs::decode_photo(&bytes, ZOOM_SIDE).ok())
                    .and_then(|photo| crate::media::to_render_image(photo.image));
                let _ = tx.send(AppEvent::ZoomImage { generation, image });
            });
        }
    }

    /// Displayed image size while zoomed.
    fn zoomed_size(&self, width: u32, height: u32, scale: f32) -> gpui::Size<Pixels> {
        let actual = actual_size(width, height, scale);
        gpui::size(
            actual.width * self.zoom.scale,
            actual.height * self.zoom.scale,
        )
    }

    fn pan_zoom(&mut self, delta: Point<Pixels>, scale: f32, cx: &mut Context<Self>) {
        let Some(PreviewBody::Image { width, height, .. }) = self.preview.as_ref().map(|p| &p.body)
        else {
            return;
        };
        let content = self.zoomed_size(*width, *height, scale);
        self.zoom.pan = clamp_pan(self.zoom.pan + delta, content, self.zoom.view.get().size);
        cx.notify();
    }

    /// Quick Look's image area: the stage between the title and bottom bars (no bottom bar in
    /// theater or fullscreen). Computed from the window rather than measured, so the first frame
    /// and the PDF render size already match. A video's card follows its picture once the player
    /// has reported the size, so the area the controls and the picture have is the fitted stage.
    fn look_area(&self) -> gpui::Size<Pixels> {
        if self.video_fills_screen() {
            self.screen.0
        } else if self.look_mode.immersive() {
            look_stage_fill(self.screen.0)
        } else {
            let fit = self
                .preview
                .as_ref()
                .and_then(|preview| video_fit(&preview.body));
            look_stage_for(self.screen.0, fit)
        }
    }

    /// Box a PDF page fits in on the stage (inside the room around it).
    fn look_page_area(&self) -> gpui::Size<Pixels> {
        let stage = self.look_area();
        gpui::size(
            (stage.width - pdf_pad() * 2.).max(px(1.)),
            (stage.height - pdf_pad() - pdf_pad_bottom()).max(px(1.)),
        )
    }

    /// Box a PDF page is drawn in at the document zoom: the page area scaled.
    fn look_pdf_area(&self) -> gpui::Size<Pixels> {
        let area = self.look_page_area();
        let zoom = self.doc_zoom();
        gpui::size(area.width * zoom, area.height * zoom)
    }

    /// Box a Quick Look PDF page is rendered for (logical pixels): the zoomed page area, no
    /// larger than [`PDF_ZOOM_SIDE`] device pixels on its long side (`scale` is the window's).
    fn look_pdf_box(&self, scale: f32) -> gpui::Size<Pixels> {
        let area = self.look_pdf_area();
        let long = f32::from(area.width.max(area.height)) * scale;
        let shrink = (PDF_ZOOM_SIDE / long.max(1.)).min(1.);
        gpui::size(area.width * shrink, area.height * shrink)
    }

    /// The zoom ladder the body on screen steps through: PDFs go deeper than text, since a
    /// window render keeps a zoomed page sharp where a whole-page bitmap could not.
    fn doc_zooms(&self) -> &'static [f32] {
        match self.preview.as_ref().map(|preview| &preview.body) {
            Some(PreviewBody::Pdf(_)) => &PDF_ZOOMS,
            _ => &DOC_ZOOMS,
        }
    }

    /// Quick Look's document zoom (1.0 = normal).
    pub(crate) fn doc_zoom(&self) -> f32 {
        let zooms = self.doc_zooms();
        zooms[self.zoom.doc.min(zooms.len() - 1)]
    }

    /// The window render on screen: its page, the page box it belongs to and `[x, y, w, h]`
    /// (tests).
    #[cfg(test)]
    pub(crate) fn pdf_crop_for_test(&self) -> Option<(u32, (u32, u32), [u32; 4])> {
        match self.preview.as_ref().map(|preview| &preview.body) {
            Some(PreviewBody::Pdf(view)) => view
                .crop
                .as_ref()
                .map(|crop| (crop.page, crop.box_, crop.window)),
            _ => None,
        }
    }

    /// The page's own box, the sheet the window must be laid out in (tests).
    #[cfg(test)]
    pub(crate) fn pdf_sheet_box_for_test(&self) -> Option<(u32, u32)> {
        let PreviewBody::Pdf(view) = self.preview.as_ref().map(|preview| &preview.body)? else {
            return None;
        };
        Some(pdf_page_box(
            (view.render.width, view.render.height),
            self.look_pdf_area(),
        ))
    }

    /// The PDF page's sheet on the stage: its top-left relative to the stage and its size, at
    /// the current zoom (tests).
    #[cfg(test)]
    pub(crate) fn pdf_page_origin_for_test(&self) -> Option<(Point<Pixels>, gpui::Size<Pixels>)> {
        let PreviewBody::Pdf(view) = self.preview.as_ref().map(|preview| &preview.body)? else {
            return None;
        };
        let stage = self.look_area();
        let area = self.look_page_area();
        let page = fit_rect(
            Bounds::new(Point::default(), self.look_pdf_area()),
            view.render.width,
            view.render.height,
        )
        .size;
        let origin = if self.doc_zoom() > 1. {
            let offset = self.look_scroll.offset();
            let content_w = (page.width + pdf_pad() * 2.).max(stage.width);
            point(
                offset.x + (content_w - page.width) / 2.,
                offset.y + pdf_pad(),
            )
        } else {
            point(
                pdf_pad() + (area.width - page.width) / 2.,
                pdf_pad() + (area.height - page.height) / 2.,
            )
        };
        Some((origin, page))
    }

    /// Ctrl+wheel in Quick Look: `notches` (positive = in) zoom an image around `at` (window
    /// coordinates), or step the document zoom once per whole notch. A PDF page zooms around the
    /// page point under the pointer, `at` relative to the stage.
    fn look_zoom_wheel(
        &mut self,
        at: Point<Pixels>,
        stage: Bounds<Pixels>,
        notches: f32,
        scale: f32,
        cx: &mut Context<Self>,
    ) {
        if matches!(
            self.preview.as_ref().map(|p| &p.body),
            Some(PreviewBody::Video(_))
        ) {
            return;
        }
        if matches!(
            self.preview.as_ref().map(|p| &p.body),
            Some(PreviewBody::Image { .. })
        ) {
            self.wheel_zoom(at, notches, scale, cx);
            return;
        }
        self.zoom.wheel += notches;
        let whole = self.zoom.wheel.trunc();
        if whole != 0. {
            self.zoom.wheel -= whole;
            // A wheel never sends anywhere near i32's range; the steps are clamped anyway.
            let at = at - stage.origin;
            self.step_doc_zoom(whole.clamp(-16., 16.) as i32, at, cx);
        }
    }

    /// Moves the document zoom `steps` steps (clamped to the body's ladder, [`DOC_ZOOMS`] or
    /// [`PDF_ZOOMS`]). A PDF page keeps the page point under `at` (relative to the stage) in
    /// place, so the wheel zooms around the pointer rather than the page's top-left corner.
    fn step_doc_zoom(&mut self, steps: i32, at: Point<Pixels>, cx: &mut Context<Self>) {
        let last = self.doc_zooms().len() - 1;
        let next = self
            .zoom
            .doc
            .saturating_add_signed(steps as isize)
            .min(last);
        if next == self.zoom.doc {
            return;
        }
        let page_px = match self.preview.as_ref().map(|p| &p.body) {
            Some(PreviewBody::Pdf(view)) => Some((view.render.width, view.render.height)),
            _ => None,
        };
        if let Some((width, height)) = page_px {
            let stage = self.look_area();
            let area = gpui::size(
                (stage.width - pdf_pad() * 2.).max(px(1.)),
                (stage.height - pdf_pad() - pdf_pad_bottom()).max(px(1.)),
            );
            let page = |zoom: f32| {
                fit_rect(
                    Bounds::new(
                        Point::default(),
                        gpui::size(area.width * zoom, area.height * zoom),
                    ),
                    width,
                    height,
                )
                .size
            };
            let before = page(self.doc_zoom());
            // The page's top-left on the stage before the step: centered while fitted (at
            // 100% or below), in the scroll view above it.
            let origin = if self.doc_zoom() > 1. {
                let offset = self.look_scroll.offset();
                let content_w = (before.width + pdf_pad() * 2.).max(stage.width);
                point(
                    offset.x + (content_w - before.width) / 2.,
                    offset.y + pdf_pad(),
                )
            } else {
                point(
                    pdf_pad() + (area.width - before.width) / 2.,
                    pdf_pad() + (area.height - before.height) / 2.,
                )
            };
            let fx = ((at.x - origin.x) / before.width.max(px(1.))).clamp(0., 1.);
            let fy = ((at.y - origin.y) / before.height.max(px(1.))).clamp(0., 1.);
            let after = page(self.doc_zooms()[next]);
            if self.doc_zooms()[next] > 1. {
                let content_w = (after.width + pdf_pad() * 2.).max(stage.width);
                let content_h = after.height + pdf_pad() + pdf_pad_bottom();
                let max = point(
                    (content_w - stage.width).max(px(0.)),
                    (content_h - stage.height).max(px(0.)),
                );
                let offset = point(
                    (at.x - after.width * fx - (content_w - after.width) / 2.)
                        .clamp(-max.x, px(0.)),
                    (at.y - after.height * fy - pdf_pad()).clamp(-max.y, px(0.)),
                );
                self.look_scroll.set_offset(offset);
            } else {
                // Back at fit the page is centered; any scroll position is gone.
                self.look_scroll.set_offset(point(px(0.), px(0.)));
            }
        }
        self.zoom.doc = next;
        cx.notify();
    }

    /// Ctrl+= / Ctrl+- (`Some(±1)`) and Ctrl+0 (`None`) while Quick Look is open; otherwise the
    /// keys pass on.
    pub(super) fn look_zoom_key(
        &mut self,
        steps: Option<i32>,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if !self.quick_look {
            cx.propagate();
            return;
        }
        // A video has no document to zoom.
        if matches!(
            self.preview.as_ref().map(|p| &p.body),
            Some(PreviewBody::Video(_))
        ) {
            return;
        }
        let image = matches!(
            self.preview.as_ref().map(|p| &p.body),
            Some(PreviewBody::Image { .. })
        );
        match steps {
            Some(steps) if image => {
                let center = self.zoom.view.get().center();
                self.wheel_zoom(center, steps as f32, window.scale_factor(), cx);
            }
            Some(steps) => {
                let stage = self.look_area();
                let at = point(stage.width / 2., stage.height / 2.);
                self.step_doc_zoom(steps, at, cx);
            }
            None if image => {
                self.zoom.on = false;
                cx.notify();
            }
            None => self.reset_doc_zoom(cx),
        }
    }

    /// Document zoom back to 100%.
    fn reset_doc_zoom(&mut self, cx: &mut Context<Self>) {
        if self.zoom.doc != DOC_ZOOM_NORMAL {
            self.zoom.doc = DOC_ZOOM_NORMAL;
            cx.notify();
        }
    }

    /// Plain wheel over a PDF or slides in Quick Look: scrolls the page while it can (zoomed in),
    /// then turns to the next or previous one, landing on its top or bottom so reading flows on.
    /// Returns whether the wheel was used for a page turn.
    fn look_wheel_pages(&mut self, delta: Point<Pixels>, cx: &mut Context<Self>) -> bool {
        let (pages, scrolls) = match self.preview.as_ref().map(|p| &p.body) {
            // The fitted page isn't in a scroll view; only a zoomed one is.
            Some(PreviewBody::Pdf(view)) => (view.render.pages, self.doc_zoom() > 1.),
            Some(PreviewBody::Slides(view)) => (
                u32::try_from(view.deck.slides.len()).unwrap_or(u32::MAX),
                true,
            ),
            _ => return false,
        };
        if pages < 2 || delta.y == px(0.) {
            return false;
        }
        let down = delta.y < px(0.);
        if scrolls {
            let (offset, max) = (self.look_scroll.offset().y, self.look_scroll.max_offset().y);
            let at_edge = if down {
                offset <= -max + px(0.5)
            } else {
                offset >= px(-0.5)
            };
            if !at_edge {
                self.zoom.wheel = 0.;
                return false;
            }
        }
        let line = crate::theme::scaled_px(20.);
        self.zoom.wheel += delta.y / (line * 3.);
        if self.zoom.wheel.abs() < 1. {
            return true;
        }
        self.zoom.wheel = 0.;
        let turn = if down { PageTurn::Next } else { PageTurn::Prev };
        let x = self.look_scroll.offset().x;
        let before = self.look_page();
        self.turn_pdf_page(turn, cx);
        // At the first or last page nothing turns and the page stays where it is.
        if self.look_page() != before {
            self.look_scroll.set_offset(point(x, px(0.)));
            if !down {
                // Going back lands at the page's end.
                self.look_scroll.scroll_to_bottom();
            }
        }
        true
    }

    /// The PDF page or slide Quick Look shows (or is about to).
    fn look_page(&self) -> Option<usize> {
        match self.preview.as_ref().map(|p| &p.body) {
            Some(PreviewBody::Pdf(view)) => {
                Some(view.pending.map_or(view.page, |(page, _, _)| page) as usize)
            }
            Some(PreviewBody::Slides(view)) => Some(view.page),
            _ => None,
        }
    }

    /// Invisible layer over Quick Look's stage taking Ctrl+wheel (zoom) and, on PDFs and slides,
    /// the wheel at a page's end (page turns) before the content scrolls (capture phase).
    fn look_wheel_capture(cx: &mut Context<Self>) -> AnyElement {
        let this = cx.entity();
        canvas(
            |bounds, _, _| bounds,
            move |_, bounds, window, _| {
                window.on_mouse_event(move |e: &ScrollEvent, phase, window, cx| {
                    if phase != DispatchPhase::Capture || !bounds.contains(&e.position) {
                        return;
                    }
                    let line = crate::theme::scaled_px(20.);
                    let delta = e.delta.pixel_delta(line);
                    let scale = window.scale_factor();
                    let used = this.update(cx, |this, cx| {
                        if !this.quick_look {
                            return false;
                        }
                        if e.modifiers.control {
                            this.look_zoom_wheel(
                                e.position,
                                bounds,
                                delta.y / (line * 3.),
                                scale,
                                cx,
                            );
                            return true;
                        }
                        this.look_wheel_pages(delta, cx)
                    });
                    if used {
                        cx.stop_propagation();
                    }
                });
            },
        )
        // Pinned to the corner: without insets an absolute box sits where it would flow, below
        // the stage's content.
        .absolute()
        .top_0()
        .left_0()
        .size_full()
        .into_any_element()
    }

    /// A sharper window of a zoomed drawing, drawn over the whole-drawing bitmap at the place it
    /// covers. Its own pixels are at the zoom's scale, so it lands one bitmap pixel per device
    /// pixel no matter how far the picture is enlarged.
    fn cad_crop_picture(&self, width: u32, height: u32, scale: f32) -> Option<AnyElement> {
        if !self.zoom.on {
            return None;
        }
        let crop = self.zoom.cad_crop.as_ref()?;
        if crop.request.base != (width, height) {
            return None;
        }
        let per_bitmap = self.zoom.scale / scale.max(1.);
        let [x, y, w, h] = crop.request.window;
        Some(
            div()
                .id("ql-cad-window")
                .debug_selector(|| "ql-cad-window".into())
                .absolute()
                .left(self.zoom.pan.x + px(x as f32 * per_bitmap))
                .top(self.zoom.pan.y + px(y as f32 * per_bitmap))
                .w(px(w as f32 * per_bitmap))
                .h(px(h as f32 * per_bitmap))
                .child(
                    img(Arc::clone(&crop.image))
                        .size_full()
                        // Its box has the image's shape; fill anyway so rounding can never
                        // letterbox the window inside it.
                        .object_fit(ObjectFit::Fill),
                )
                .into_any_element(),
        )
    }

    /// Quick Look's text: the code view with its selection and caret, the pointer handlers that
    /// read the pointer against it, the IME input and the find bar. Shared by text files and
    /// Markdown's source, which edits the same document.
    fn look_text_body(
        &self,
        preview: &Preview,
        doc: &Rc<TextDoc>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let zoom = self.doc_zoom();
        let wrap = !Self::is_table_text(preview);
        let hits = self
            .text_find
            .as_ref()
            .map_or(&[][..], |find| find.hits.as_slice());
        let decor = text::TextDecor {
            sel: self.look_text_sel,
            hits,
            current_hit: self
                .text_find
                .as_ref()
                .filter(|find| !find.hits.is_empty())
                .map(|find| find.current),
            caret: self.look_text_edit && doc.editing(),
        };
        // The handlers read the pointer in window space against the scroll view's bounds,
        // so they sit on the view's own box, inside the scrollbars.
        let body = div()
            .relative()
            .size_full()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    if this.text_mouse_down(event, window, cx) {
                        cx.stop_propagation();
                    }
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, window, cx| {
                if this.text_mouse_drag(event, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    this.text_mouse_up();
                    cx.notify();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    this.text_mouse_up();
                    cx.notify();
                }),
            )
            .child(text::code_view(
                doc,
                Some(zoom),
                wrap,
                &self.look_scroll,
                Some(&decor),
            ))
            // The editor takes the platform's text input, so IME compositions (Chinese,
            // Japanese, Korean) write into the buffer. Registered in prepaint, as GPUI
            // asks; the find bar has its own field and registers its own.
            .when(self.text_can_type(), |d| {
                let input = cx.entity();
                let focus = self.list_focus.clone();
                d.child(
                    gpui::canvas(
                        |_, _, _| {},
                        move |bounds, _, window, cx| {
                            window.handle_input(
                                &focus,
                                gpui::ElementInputHandler::new(bounds, input.clone()),
                                cx,
                            );
                        },
                    )
                    .absolute()
                    .inset_0(),
                )
            });
        let scrolled = Self::with_preview_scrollbars(
            body.into_any_element(),
            &self.look_scroll,
            &self.look_scrollbar,
            (!wrap).then_some(&self.look_hscrollbar),
        );
        let editor = div()
            .relative()
            .size_full()
            .child(scrolled)
            .child(self.text_find_bar(cx))
            .into_any_element();
        editor
    }

    /// A Markdown page: the sheet on the stage, scrolled by `scroll`.
    fn markdown_page(
        &self,
        doc: &Arc<arke_core::markdown::Doc>,
        scroll: &gpui::ScrollHandle,
        id: &'static str,
    ) -> AnyElement {
        let zoom = self.doc_zoom();
        div()
            .id(id)
            .size_full()
            .flex()
            .flex_col()
            .items_center()
            .overflow_y_scroll()
            .track_scroll(scroll)
            .p(theme::s_24())
            .child(
                div()
                    .w_full()
                    // Zoomed text keeps as many words per line, up to the stage's width.
                    .max_w(theme::markdown_w() * zoom)
                    .px(theme::s_32())
                    .py(theme::s_24())
                    .map(theme::preview_sheet)
                    .rounded(theme::r_12())
                    .child(super::markdown_view::markdown_at(doc, true, zoom)),
            )
            .into_any_element()
    }

    /// Quick Look body: images fill the stage and zoom with the wheel, toggle actual size on click
    /// and pan by drag; PDF pages sit on the stage with a page control; text reads like an editor;
    /// items without a preview get a large icon and an Open button.
    #[allow(
        clippy::too_many_lines,
        reason = "The image's mouse handling is one chain; the other kinds return early above it"
    )]
    fn quick_look_body(
        &self,
        preview: &Preview,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let open = || {
            open_button(
                "ql-empty-open",
                true,
                cx.listener(|this, _: &ClickEvent, window, cx| this.look_open(window, cx)),
            )
            .into_any_element()
        };
        let kind = file_kind(&preview.entry);
        let zoom = self.doc_zoom();
        let (width, height, image) = match &preview.body {
            PreviewBody::Image {
                image,
                width,
                height,
                ..
            } => (*width, *height, image),
            PreviewBody::Pdf(view) => return self.pdf_look(view, cx),
            PreviewBody::Video(view) => return self.video_look(preview, view, cx),
            PreviewBody::Text { doc, .. } => return self.look_text_body(preview, doc, cx),
            PreviewBody::Markdown { doc, text } => {
                if self.text_editing() {
                    if self.rich_ready() {
                        return self.rich_body(text, window, cx);
                    }
                    return self.look_text_body(preview, text, cx);
                }
                let page = self.markdown_page(doc, &self.look_scroll, "preview-markdown");
                return Self::with_preview_scrollbar(page, &self.look_scroll, &self.look_scrollbar);
            }
            PreviewBody::Gzip(inner) => {
                let detail = format!(
                    "{} · {} · {}",
                    type_label(&preview.entry),
                    format_size(preview.entry.size),
                    gzip_summary(inner)
                );
                return look_empty(
                    kind_icon(kind, theme::icon_hero()),
                    Some(detail.into()),
                    open(),
                );
            }
            PreviewBody::Nothing => {
                let mut detail = type_label(&preview.entry);
                if !preview.entry.is_dir_like() {
                    detail = format!("{detail} · {}", format_size(preview.entry.size));
                }
                return look_empty(
                    kind_icon(kind, theme::icon_hero()),
                    Some(detail.into()),
                    open(),
                );
            }
            PreviewBody::Cloud => {
                return look_empty(
                    gpui::svg()
                        .path(crate::assets::Icon::Cloud.path())
                        .size(theme::icon_hero() / 2.)
                        .text_color(theme::text_subtle())
                        .into_any_element(),
                    Some(t!("preview.cloud").into_owned().into()),
                    open(),
                );
            }
            PreviewBody::Unreadable(reason) => {
                return look_empty(
                    kind_icon(kind, theme::icon_hero()),
                    Some(reason.clone()),
                    open(),
                );
            }
            PreviewBody::Document(doc) => {
                return Self::with_preview_scrollbar(
                    office::document_at(doc, Some(zoom), &self.look_scroll),
                    &self.look_scroll,
                    &self.look_scrollbar,
                );
            }
            PreviewBody::Mail(view) => {
                return Self::with_preview_scrollbar(
                    mail_view::mail_at(view, Some(zoom), &self.look_scroll),
                    &self.look_scroll,
                    &self.look_scrollbar,
                );
            }
            PreviewBody::Workbook(view) => {
                return div()
                    .size_full()
                    .p(theme::s_8())
                    .child(self.workbook_look(view, cx))
                    .into_any_element();
            }
            PreviewBody::Slides(view) => return self.slides_look(view, cx),
            // Pictures, video frames, PDFs and slides wait on the stage with the same pulsing
            // frame as the side pane: bars would flash where the picture lands.
            PreviewBody::Loading(since) if media_loading(&preview.entry) => {
                return div()
                    .size_full()
                    .p(theme::s_8())
                    .child(media_placeholder(*since, &preview.entry))
                    .into_any_element();
            }
            PreviewBody::Loading(_) | PreviewBody::Folder { .. } | PreviewBody::Archive(_) => {
                let body = match &preview.body {
                    PreviewBody::Archive(listing) => {
                        Self::archive_list_at(listing, Some(zoom), &self.look_scroll)
                    }
                    PreviewBody::Folder { entries, total } => Self::folder_list_at(
                        &preview.path,
                        entries,
                        *total,
                        Some(zoom),
                        &self.look_scroll,
                        None,
                    ),
                    _ => Self::preview_body(
                        preview,
                        &self.look_scroll,
                        (
                            Rc::clone(&self.look_scrollbar),
                            Rc::clone(&self.look_hscrollbar),
                        ),
                        PANE_IMAGE_RATIO,
                        cx,
                    ),
                };
                let body = if Self::scrolls(&preview.body) {
                    Self::with_preview_scrollbar(body, &self.look_scroll, &self.look_scrollbar)
                } else {
                    body
                };
                return div()
                    .size_full()
                    .p(theme::s_8())
                    .child(body)
                    .into_any_element();
            }
        };
        let view = Rc::clone(&self.zoom.view);
        let capture = canvas(move |bounds, _, _| view.set(bounds), |_, (), _, _| {})
            .absolute()
            .size_full();
        let picture = if self.zoom.on {
            let content = self.zoomed_size(width, height, window.scale_factor());
            let source = self.zoom.full.clone().unwrap_or_else(|| Arc::clone(image));
            img(source)
                .absolute()
                .left(self.zoom.pan.x)
                .top(self.zoom.pan.y)
                .w(content.width)
                .h(content.height)
                .into_any_element()
        } else {
            // Compute the fit rect ourselves; GPUI's img sizes by the image ratio and crops
            // portrait photos.
            let area = Bounds::new(Point::default(), self.look_area());
            let fit = shown_rect(area, width, height, window.scale_factor());
            img(Arc::clone(image))
                .absolute()
                .left(fit.origin.x)
                .top(fit.origin.y)
                .w(fit.size.width)
                .h(fit.size.height)
                .into_any_element()
        };
        let stage = div()
            .id("ql-image")
            .debug_selector(|| "ql-image".into())
            .relative()
            .size_full()
            .overflow_hidden()
            // A hand over the zoomed picture, closed while it is dragged (like image viewers);
            // at fit, a click switches to actual size.
            .when(self.zoom.on, |d| {
                let hand = if self.zoom.press.is_some() {
                    gpui::CursorStyle::ClosedHand
                } else {
                    gpui::CursorStyle::OpenHand
                };
                d.cursor(hand)
            })
            .when(!self.zoom.on, |d| d.cursor(gpui::CursorStyle::PointingHand))
            .child(capture)
            .child(picture)
            .children(self.cad_crop_picture(width, height, window.scale_factor()))
            // The picture itself: copy it (the menu's one row). The left press is the zoom/pan
            // chain below; the two never see each other's button.
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, e: &MouseDownEvent, window, cx| {
                    this.open_image_copy_menu(e.position, window, cx);
                    cx.stop_propagation();
                }),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, e: &MouseDownEvent, _, cx| {
                    this.zoom.press = Some((e.position, e.position));
                    cx.notify();
                    cx.stop_propagation();
                }),
            )
            .on_mouse_move(cx.listener(|this, e: &MouseMoveEvent, window, cx| {
                let Some((start, last)) = this.zoom.press else {
                    return;
                };
                if e.pressed_button != Some(MouseButton::Left) {
                    this.zoom.press = None;
                    cx.notify();
                    return;
                }
                if this.zoom.on {
                    this.pan_zoom(e.position - last, window.scale_factor(), cx);
                }
                this.zoom.press = Some((start, e.position));
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, e: &MouseUpEvent, window, cx| {
                    let Some((start, _)) = this.zoom.press.take() else {
                        return;
                    };
                    let moved = e.position - start;
                    if moved.x.abs() < crate::theme::scaled_px(4.) && moved.y.abs() < crate::theme::scaled_px(4.) {
                        this.toggle_zoom(e.position, window.scale_factor(), cx);
                    }
                    cx.notify();
                    cx.stop_propagation();
                }),
            )
            // Let go of outside the picture (over the zoom chip or the window edge): the drag is
            // over, so a later press doesn't pan from where this one started.
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| {
                    if this.zoom.press.take().is_some() {
                        cx.notify();
                    }
                }),
            )
            // Wheel zooms around the pointer (like image viewers). Windows reports a wheel notch as
            // three lines by default, so three lines (or the same distance in touchpad pixels)
            // make one zoom step.
            .on_scroll(cx.listener(|this, e: &ScrollEvent, window, cx| {
                let line = crate::theme::scaled_px(20.);
                let notches = e.delta.pixel_delta(line).y / (line * 3.);
                this.wheel_zoom(e.position, notches, window.scale_factor(), cx);
                cx.stop_propagation();
            }));
        div()
            .relative()
            .size_full()
            .child(stage)
            .child(self.zoom_chip(width, height, window.scale_factor(), cx))
            .into_any_element()
    }

    /// Modified-date range of the selection (a single value if all share the same minute).
    fn modified_range(&self, entries: &[&Entry]) -> Option<String> {
        let times: Vec<std::time::SystemTime> = entries.iter().filter_map(|e| e.modified).collect();
        let (first, last) = (times.iter().min()?, times.iter().max()?);
        let shell = &self.services.shell;
        let (a, b) = (shell.format_time(*first), shell.format_time(*last));
        Some(if a == b {
            a
        } else {
            t!("preview.range", from = a, to = b).into_owned()
        })
    }

    /// Multi-select summary: count, files and folders, total size, modified range, counts by kind.
    fn selection_summary(&self, pane: gpui::Div) -> AnyElement {
        let count = self.selection.len();
        let subtle = |text: String| {
            div()
                .text_size(theme::fs_12())
                .text_color(theme::text_subtle())
                .child(text)
        };
        let pane = pane.child(
            div()
                .font_weight(theme::FW_STRONG)
                .text_size(theme::fs_15())
                .child(tn!("preview.selected", count).into_owned()),
        );
        // The list on screen, so items in expanded tree folders count too.
        let Some(view) = self.view() else {
            return pane.into_any_element();
        };
        if count > SUMMARY_MAX {
            return pane
                .child(subtle(t!("preview.too_many").into_owned()))
                .into_any_element();
        }
        let entries: Vec<&Entry> = view
            .iter()
            .filter(|e| self.selection.contains(&e.name))
            .collect();
        let dirs = entries.iter().filter(|e| e.is_dir_like()).count();
        let files = entries.len() - dirs;
        let mut rows: Vec<(String, String)> = Vec::new();
        if files > 0 {
            let size = format_size(self.selected_size().unwrap_or(0));
            rows.push((
                t!("preview.total_size").into_owned(),
                if dirs > 0 {
                    t!("preview.total_size_files", size = size).into_owned()
                } else {
                    size
                },
            ));
        }
        if let Some(range) = self.modified_range(&entries) {
            rows.push((t!("preview.modified_range").into_owned(), range));
        }
        let kinds = kind_counts(&entries);
        let other: usize = kinds.iter().skip(KINDS_SHOWN).map(|k| k.2).sum();
        // Don't write "0 files" when there are only files or only folders.
        let parts = match (files, dirs) {
            (_, 0) => tn!("preview.files_only", files),
            (0, _) => tn!("preview.dirs_only", dirs),
            _ => t!(
                "preview.selected_parts",
                files = tn!("preview.files_only", files),
                dirs = tn!("preview.dirs_only", dirs)
            ),
        };
        pane.child(subtle(parts.into_owned()))
            .child(Self::details_grid(rows))
            .child(
                div()
                    .mt(theme::s_8())
                    .child(subtle(t!("preview.by_type").into_owned())),
            )
            .children(kinds.iter().take(KINDS_SHOWN).map(|(label, kind, n)| {
                div()
                    .flex()
                    .items_center()
                    .gap(theme::s_8())
                    .text_size(theme::fs_12())
                    .child(kind_icon(*kind, theme::icon()))
                    .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                    .child(
                        div()
                            .text_color(theme::text_subtle())
                            .child(arke_core::format::format_count(*n)),
                    )
            }))
            .when(other > 0, |d| {
                d.child(subtle(
                    t!(
                        "preview.other_types",
                        count = arke_core::format::format_count(other)
                    )
                    .into_owned(),
                ))
            })
            .into_any_element()
    }
}

/// Counts by kind, largest first (ties by name).
fn kind_counts(entries: &[&Entry]) -> Vec<(String, FileKind, usize)> {
    let mut kinds: Vec<(String, FileKind, usize)> = Vec::new();
    for entry in entries {
        let label = type_label(entry);
        match kinds.iter_mut().find(|k| k.0 == label) {
            Some(k) => k.2 += 1,
            None => kinds.push((label, file_kind(entry), 1)),
        }
    }
    kinds.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(&b.0)));
    kinds
}

/// The platform's text input for Quick Look's editor: typed text, and IME composition (Chinese,
/// Japanese, Korean) which arrives here rather than as key presses.
impl gpui::EntityInputHandler for Explorer {
    fn text_for_range(
        &mut self,
        range_utf16: std::ops::Range<usize>,
        actual_range: &mut Option<std::ops::Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let doc = self.text_doc()?;
        let end = doc.utf16_len();
        let start = range_utf16.start.min(end);
        let stop = range_utf16.end.min(end).max(start);
        actual_range.replace(start..stop);
        doc.text_in(doc.utf16_to_pos(start), doc.utf16_to_pos(stop))
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<gpui::UTF16Selection> {
        let doc = self.text_doc()?;
        let sel = self.look_text_sel?;
        let (a, b) = sel.ordered();
        Some(gpui::UTF16Selection {
            range: doc.pos_to_utf16(a)..doc.pos_to_utf16(b),
            reversed: sel.head < sel.anchor,
        })
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: std::ops::Range<usize>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(doc) = self.text_doc().cloned() else {
            return;
        };
        let sel = text::TextSel {
            anchor: doc.utf16_to_pos(range_utf16.start),
            head: doc.utf16_to_pos(range_utf16.end),
        };
        self.look_text_sel = Some(sel);
        cx.notify();
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        self.text_doc().map(|doc| doc.utf16_len())
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        self.text_marked.clone()
    }

    fn unmark_text(&mut self, _window: &mut Window, cx: &mut Context<Self>) {
        if self.text_marked.take().is_some() {
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<std::ops::Range<usize>>,
        new_text: &str,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.text_marked = None;
        self.text_ime_replace(range_utf16, new_text, false, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<std::ops::Range<usize>>,
        new_text: &str,
        _new_selected_range_utf16: Option<std::ops::Range<usize>>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.text_ime_replace(range_utf16, new_text, true, cx);
    }

    fn bounds_for_range(
        &mut self,
        _range_utf16: std::ops::Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        // The candidate window sits under the text area (its line is not measured here).
        Some(bounds)
    }

    fn character_index_for_point(
        &mut self,
        _point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

#[cfg(test)]
mod pdf_tests {
    use super::*;

    #[test]
    fn page_turns_stop_at_the_ends() {
        assert_eq!(turned(0, 3, PageTurn::Next), Some(1));
        assert_eq!(turned(2, 3, PageTurn::Next), None);
        assert_eq!(turned(0, 3, PageTurn::Prev), None);
        assert_eq!(turned(2, 3, PageTurn::Prev), Some(1));
        assert_eq!(turned(1, 3, PageTurn::First), Some(0));
        assert_eq!(turned(1, 3, PageTurn::Last), Some(2));
        assert_eq!(turned(2, 3, PageTurn::Last), None);
        assert_eq!(turned(0, 1, PageTurn::Next), None);
        assert_eq!(turned(0, 0, PageTurn::Last), None);
    }

    #[test]
    fn outline_rows_flatten_depth_first_with_their_pages() {
        let outline = vec![crate::pdfium::OutlineItem {
            title: "One".into(),
            page: Some(0),
            children: vec![
                crate::pdfium::OutlineItem {
                    title: "One A".into(),
                    page: Some(2),
                    children: Vec::new(),
                },
                crate::pdfium::OutlineItem {
                    title: "One B".into(),
                    page: None,
                    children: vec![crate::pdfium::OutlineItem {
                        title: "One B i".into(),
                        page: Some(5),
                        children: Vec::new(),
                    }],
                },
            ],
        }];
        let mut rows = Vec::new();
        pdf_outline_rows(&outline, 0, &mut rows);
        assert_eq!(
            rows,
            vec![
                ("One".to_owned(), Some(0), 0),
                ("One A".to_owned(), Some(2), 1),
                ("One B".to_owned(), None, 1),
                ("One B i".to_owned(), Some(5), 2),
            ]
        );
    }

    #[test]
    fn sizes_within_ten_percent_are_close_enough() {
        assert!(close_enough((1000, 800), (1000, 800)));
        assert!(close_enough((950, 800), (1000, 820)));
        assert!(!close_enough((500, 400), (1000, 800)));
        assert!(!close_enough((1000, 800), (1000, 1000)));
    }

    #[test]
    fn cache_keeps_the_most_recent_pages() {
        let mut cache = PdfCache;
        let entry = Entry::new("a.pdf", arke_core::EntryKind::File, 10, None, 0);
        let image = crate::media::to_render_image(arke_core::thumbs::Thumbnail {
            width: 1,
            height: 1,
            rgba: vec![255; 4],
        })
        .unwrap();
        let page = PdfPage {
            image,
            width: 1,
            height: 1,
            pages: 40,
            text: None,
            labels: Arc::new(Vec::new()),
            outline: Arc::new(Vec::new()),
        };
        let key = |n| PdfKey::new(Path::new(r"C:.pdf"), &entry, n, (100, 100), 0);
        for n in 0..30 {
            cache.put(key(n), page.clone());
        }
        assert!(cache.get(&key(0)).is_none(), "oldest pages are dropped");
        assert!(cache.get(&key(19)).is_some());
        // A different size or an edited file is a different page.
        let mut other = key(19);
        other.target = (200, 200);
        assert!(cache.get(&other).is_none());
        other.target = (98, 101);
        assert!(cache.get(&other).is_some(), "a nearly equal box is fine");
        other = key(19);
        other.size = 11;
        assert!(cache.get(&other).is_none());
        // A page turned by Quick Look is a different picture.
        other = key(19);
        other.rotate = 1;
        assert!(cache.get(&other).is_none());
    }

    /// All tabs share one cache with a byte limit: big pages push older ones out well before the
    /// page count does, and the page just rendered always stays.
    #[test]
    fn cache_holds_at_most_its_bytes() {
        let page = |side: u32| PdfPage {
            image: crate::media::to_render_image(arke_core::thumbs::Thumbnail {
                width: 1,
                height: 1,
                rgba: vec![255; 4],
            })
            .unwrap(),
            width: side,
            height: side,
            pages: 40,
            text: None,
            labels: Arc::new(Vec::new()),
            outline: Arc::new(Vec::new()),
        };
        let entry = Entry::new("big.pdf", arke_core::EntryKind::File, 10, None, 0);
        let key = |n| PdfKey::new(Path::new(r"C:big.pdf"), &entry, n, (100, 100), 0);
        // About 30 MB each: three fit in 96 MB, a fourth pushes the oldest out.
        let (mut one, mut two) = (PdfCache, PdfCache);
        for n in 0..4 {
            one.put(key(n), page(2800));
        }
        assert!(two.get(&key(0)).is_none(), "the oldest went, for every tab");
        assert!(two.get(&key(3)).is_some(), "shared by the tabs");
        // One page bigger than the whole budget is still kept.
        one.put(key(9), page(6000));
        assert!(two.get(&key(9)).is_some());
        assert!(two.get(&key(3)).is_none());
    }

    fn sample_page(rotation: i32) -> crate::pdf_session::PageText {
        let chars = ["H", "i"]
            .into_iter()
            .enumerate()
            .map(|(index, text)| crate::pdf_session::CharBox {
                i: index as i32,
                u: text.chars().next().unwrap() as u32,
                l: index as f32 * 10.,
                t: 100.,
                r: index as f32 * 10. + 8.,
                b: 90.,
                s: 10.,
            })
            .collect();
        crate::pdf_session::PageText {
            text: "Hi".into(),
            chars,
            page: crate::pdf_session::PageSize {
                width: 100.,
                height: 100.,
                rotation,
                media: [0., 0., 100., 100.],
            },
        }
    }

    #[test]
    fn text_coordinates_follow_page_rotation() {
        let upright = sample_page(0);
        let geometry = PdfGeometry::of(&upright);
        assert_eq!(pdf_norm_point(geometry, 0., 100.), (0., 0.));
        assert_eq!(pdf_norm_point(geometry, 100., 0.), (1., 1.));
        let (x, y) = pdf_page_point(geometry, 0.25, 0.5);
        assert!((x - 25.).abs() < 0.01 && (y - 50.).abs() < 0.01);

        let quarter = sample_page(90);
        let geometry = PdfGeometry::of(&quarter);
        // The top-left of the unrotated page is the top-right of the rotated picture.
        assert_eq!(pdf_norm_point(geometry, 0., 100.), (1., 0.));
        assert_eq!(pdf_norm_point(geometry, 100., 0.), (0., 1.));
        let (x, y) = pdf_page_point(geometry, 0.5, 0.25);
        assert!((x - 25.).abs() < 0.01 && (y - 50.).abs() < 0.01);
    }

    #[test]
    fn a_click_finds_the_character_under_it() {
        let text = sample_page(0);
        let bounds = Bounds::new(point(px(10.), px(20.)), gpui::size(px(100.), px(100.)));
        // 2 %, 2 % into the sheet: inside the first glyph's box (x 0..8, y 90..100).
        let index = pdf_char_at(&text, bounds, point(px(12.), px(22.)));
        assert_eq!(index, Some(0));
        // 15 %, 15 %: the second glyph.
        let index = pdf_char_at(&text, bounds, point(px(25.), px(35.)));
        assert_eq!(index, Some(1));
        assert_eq!(
            pdf_char_at(&text, bounds, point(px(5.), px(5.))),
            None,
            "outside the sheet"
        );
    }

    #[test]
    fn selection_and_find_work_on_the_text_layer() {
        let text = sample_page(0);
        let all = pdf_selection_text(
            &text,
            PdfTextSelection {
                anchor: 0,
                focus: 1,
            },
        );
        assert_eq!(all, "Hi");
        assert_eq!(pdf_find_matches(&text, "hi").len(), 1);
        assert_eq!(pdf_find_matches(&text, "").len(), 0);
        let hit = pdf_find_matches(&text, "Hi")[0];
        assert_eq!(hit.range(), (0, 2));
        assert_eq!(pdf_find_matches(&text, "H").len(), 1);
    }
}

#[cfg(test)]
mod zoom_tests {
    use super::*;

    #[test]
    fn fit_and_clamp() {
        let view = Bounds::new(
            point(crate::theme::scaled_px(10.), crate::theme::scaled_px(20.)),
            gpui::size(crate::theme::scaled_px(400.), crate::theme::scaled_px(300.)),
        );
        // Wide image: fills the width with space above and below.
        let fit = fit_rect(view, 800, 200);
        assert_eq!(
            fit.size,
            gpui::size(crate::theme::scaled_px(400.), crate::theme::scaled_px(100.))
        );
        assert_eq!(
            fit.origin,
            point(crate::theme::scaled_px(10.), crate::theme::scaled_px(120.))
        );
        // Larger than the view: can't drag past the edges. Smaller: centered.
        let content = gpui::size(
            crate::theme::scaled_px(1000.),
            crate::theme::scaled_px(200.),
        );
        let p = clamp_pan(
            point(crate::theme::scaled_px(50.), px(-80.)),
            content,
            view.size,
        );
        assert_eq!(p, point(px(0.), crate::theme::scaled_px(50.)));
        let p = clamp_pan(point(px(-900.), px(0.)), content, view.size);
        assert_eq!(p.x, px(-600.));
    }

    /// Fit mode shrinks large images but leaves small ones at actual size, centered.
    #[test]
    fn small_images_are_not_enlarged() {
        let view = Bounds::new(
            point(crate::theme::scaled_px(10.), crate::theme::scaled_px(20.)),
            gpui::size(crate::theme::scaled_px(400.), crate::theme::scaled_px(300.)),
        );
        // 64 × 48 at 100 %: drawn 64 × 48 in the middle, not stretched to 400 × 300.
        let shown = shown_rect(view, 64, 48, 1.);
        assert_eq!(
            shown.size,
            gpui::size(crate::theme::scaled_px(64.), crate::theme::scaled_px(48.))
        );
        assert_eq!(shown.origin, point(px(10. + 168.), px(20. + 126.)));
        // At 200 % scaling its actual size is half that in logical pixels.
        assert_eq!(
            shown_rect(view, 64, 48, 2.).size,
            gpui::size(crate::theme::scaled_px(32.), crate::theme::scaled_px(24.))
        );
        // Larger than the view: same as fit.
        assert_eq!(shown_rect(view, 800, 200, 1.), fit_rect(view, 800, 200));
    }

    /// Quick Look takes most of the window, keeps a margin on small windows and stops growing on
    /// big screens; the stage is what's left under the title bar and above the bottom bar.
    #[test]
    fn quick_look_card_follows_the_window() {
        let card = look_card(gpui::size(
            crate::theme::scaled_px(1280.),
            crate::theme::scaled_px(800.),
        ));
        assert!(
            card.width > crate::theme::scaled_px(1100.)
                && card.width <= crate::theme::scaled_px(1280.) - theme::ql_margin() * 2.
        );
        assert!(
            card.height > crate::theme::scaled_px(680.)
                && card.height <= crate::theme::scaled_px(800.) - theme::ql_margin() * 2.
        );
        let small = look_card(gpui::size(
            crate::theme::scaled_px(300.),
            crate::theme::scaled_px(300.),
        ));
        assert_eq!(
            small,
            gpui::size(crate::theme::scaled_px(252.), crate::theme::scaled_px(252.))
        );
        let huge = look_card(gpui::size(
            crate::theme::scaled_px(3840.),
            crate::theme::scaled_px(2160.),
        ));
        assert_eq!(huge, gpui::size(theme::ql_max_w(), theme::ql_max_h()));
        let stage = look_stage(gpui::size(
            crate::theme::scaled_px(3840.),
            crate::theme::scaled_px(2160.),
        ));
        assert_eq!(
            stage.height,
            theme::ql_max_h() - theme::h_bar() - theme::h_ctx() - px(2.)
        );
        // The stage takes the card's whole width.
        assert_eq!(stage.width, theme::ql_max_w());
        // A window too small for a card still gets a positive size.
        let tiny = look_stage(gpui::size(
            crate::theme::scaled_px(10.),
            crate::theme::scaled_px(10.),
        ));
        assert!(tiny.width > px(0.) && tiny.height > px(0.));
    }

    /// A portrait video gets a card as tall as the plain one and only as wide as its picture plus
    /// room on both sides, but at least wide enough for the controls and the key hints, and never
    /// wider than the plain card. A landscape or square video, an unknown size, and a tiny window
    /// all get the plain card.
    #[test]
    fn a_portrait_video_gets_a_tall_card() {
        let viewport = gpui::size(
            crate::theme::scaled_px(1280.),
            crate::theme::scaled_px(800.),
        );
        let plain = look_card(viewport);
        let tall = look_card_for(viewport, Some((1080, 1920)));
        assert_eq!(tall.height, plain.height, "as tall as the plain card");
        assert!(
            look_hints_min_w() <= tall.width && tall.width < plain.width,
            "narrower than the plain card, wide enough for the controls: {:?}",
            tall.width
        );
        // The picture gets the stage minus the control bar's strip. A 9:16 one at that height is
        // narrower than the hints' minimum width, so the card stops at that width and the picture
        // sits in the middle with room on both sides (as it does on every screen: even the tallest
        // card leaves a 9:16 picture under 640 wide).
        let stage_h = plain.height - theme::h_bar() - theme::h_ctx() - px(2.);
        let picture_h = stage_h - video_bar_room();
        assert_eq!(
            tall.width,
            look_hints_min_w(),
            "stopped at the hints' width"
        );
        let picture_w = picture_h * 9. / 16.;
        assert!(
            picture_w + pdf_pad() * 2. <= tall.width,
            "the 9:16 picture fits with room on both sides: {picture_w:?} in {:?}",
            tall.width
        );
        // A squarer portrait shapes the card by its width once that is past the hints' minimum:
        // on a big screen (the card at its cap) a 3:4 picture is, and the card is its width plus
        // the room on both sides, to the pixel; on the small window above it isn't, and the card
        // stops at 640 like the 9:16 one.
        let big = gpui::size(
            crate::theme::scaled_px(1920.),
            crate::theme::scaled_px(1200.),
        );
        let plain_big = look_card(big);
        let big_picture_h =
            plain_big.height - theme::h_bar() - theme::h_ctx() - px(2.) - video_bar_room();
        let three_four = look_card_for(big, Some((1080, 1440)));
        assert_eq!(three_four.height, plain_big.height);
        let expected_w = big_picture_h * 3. / 4. + pdf_pad() * 2.;
        assert!(
            (three_four.width - expected_w).abs() < px(0.5)
                && three_four.width > look_hints_min_w(),
            "3:4 shapes the card on a big screen: {:?} (expected {expected_w:?})",
            three_four.width
        );
        assert_eq!(
            look_card_for(viewport, Some((1080, 1440))),
            tall,
            "not on the small one"
        );
        // A size without both sides, or none, is the plain card.
        assert_eq!(
            look_card_for(viewport, Some((0, 1920))),
            plain,
            "no width yet"
        );
        assert_eq!(look_card_for(viewport, None), plain);
        // A window too narrow for the hints still gets a card that fits it.
        let small = gpui::size(crate::theme::scaled_px(300.), crate::theme::scaled_px(300.));
        let plain_small = look_card(small);
        assert_eq!(
            look_card_for(small, Some((1080, 1920))),
            plain_small,
            "the plain card is already too narrow to shrink"
        );
    }

    /// A landscape or square video's card hugs its picture too: the picture is fitted in the
    /// plain stage and the title bar and key-hint strip go back around it, so 16:9 loses the
    /// stage's extra width, 4:3 is narrower still, 21:9 is shorter, and 1:1 is as wide as the
    /// stage is tall (or the hints' minimum when that is narrower). The picture itself is never
    /// cropped: the card's stage keeps its ratio.
    #[test]
    fn a_landscape_video_gets_a_card_that_follows_its_picture() {
        let viewport = gpui::size(
            crate::theme::scaled_px(1280.),
            crate::theme::scaled_px(800.),
        );
        let plain = look_card(viewport);
        let stage = look_stage(viewport);
        let bars = theme::h_bar() + theme::h_ctx() + px(2.);
        let expected = |w, h| {
            let picture = fit_rect(Bounds::new(Point::default(), stage), w, h).size;
            gpui::size(
                picture.width.max(look_hints_min_w()).min(plain.width),
                (picture.height + bars).min(plain.height),
            )
        };
        let card = |w, h| look_card_for(viewport, Some((w, h)));

        let wide = card(1920, 1080);
        assert_eq!(wide, expected(1920, 1080));
        assert_eq!(wide.height, plain.height, "16:9 fills the 4:3-ish stage");
        assert!(wide.width < plain.width, "the stage's extra width is gone");

        let four_three = card(1440, 1080);
        assert_eq!(four_three, expected(1440, 1080));
        assert_eq!(four_three.height, plain.height);
        assert!(four_three.width < wide.width, "4:3 is narrower than 16:9");

        let ultra = card(2560, 1080);
        assert_eq!(ultra, expected(2560, 1080));
        assert_eq!(ultra.width, plain.width, "21:9 runs out of width");
        assert!(
            ultra.height < plain.height,
            "and is shorter than the plain card"
        );

        let square = card(1440, 1440);
        assert_eq!(square, expected(1440, 1440));
        assert_eq!(square.height, plain.height);
        assert_eq!(
            square.width,
            look_hints_min_w(),
            "the stage's height is under the hints' minimum here"
        );
        assert!(square.width < plain.width);

        // The card's stage keeps the picture's ratio, so the frame is shown whole, not cropped.
        for (w, h) in [(1920, 1080), (1440, 1080), (2560, 1080), (1440, 1440)] {
            let size = card(w, h);
            let ratio = size.width / (size.height - bars);
            assert!(
                (ratio - w as f32 / h as f32).abs() < 0.01
                    || size.width == look_hints_min_w()
                    || size.width == plain.width,
                "{w}x{h} card {size:?} keeps the picture's ratio"
            );
        }
    }
}

#[cfg(test)]
mod rate_tests {
    use super::{VIDEO_RATE_PRESETS, format_rate};

    #[test]
    fn speeds_are_shown_as_the_menu_lists_them() {
        assert_eq!(format_rate(0.5), "0.5\u{d7}");
        assert_eq!(format_rate(0.75), "0.75\u{d7}");
        assert_eq!(format_rate(1.0), "1\u{d7}");
        assert_eq!(format_rate(1.25), "1.25\u{d7}");
        assert_eq!(format_rate(1.5), "1.5\u{d7}");
        assert_eq!(format_rate(2.0), "2\u{d7}");
    }

    /// The engine reports floats: a speed a hair off the one asked for still reads as it.
    #[test]
    fn a_speed_the_engine_tweaked_reads_as_the_one_chosen() {
        assert_eq!(format_rate(0.999_999_9), "1\u{d7}");
        assert_eq!(format_rate(1.500_000_1), "1.5\u{d7}");
        assert_eq!(
            VIDEO_RATE_PRESETS.map(format_rate),
            [
                "0.25\u{d7}",
                "0.5\u{d7}",
                "0.75\u{d7}",
                "1\u{d7}",
                "1.25\u{d7}",
                "1.5\u{d7}",
                "1.75\u{d7}",
                "2\u{d7}",
            ]
        );
    }
}

/// "12 files, 3 folders · 4.2 MB unpacked"
fn archive_summary(listing: &ArchiveListing) -> String {
    let mut text = t!(
        "preview.archive_summary",
        files = tn!("preview.files_only", listing.files),
        dirs = tn!("preview.dirs_only", listing.dirs),
        size = format_size(listing.size)
    )
    .into_owned();
    if !listing.complete {
        text.push_str(&t!("preview.archive_partial"));
    }
    text
}

#[cfg(test)]
impl PreviewBody {
    /// Tests: text preview content, as far as it was read with the head (lines joined by
    /// newlines).
    pub(crate) fn text(&self) -> Option<String> {
        match self {
            Self::Text { doc, .. } => Some(doc.head_text()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod code_tests {
    use super::*;

    #[test]
    fn marks_are_split_per_line() {
        let text = "let a = 1; /* x\ny */ let";
        let lang = arke_core::highlight::lang_for("rs").unwrap();
        let marks = arke_core::highlight::highlight(text, lang);
        let lines = split_lines(text, &marks);
        assert_eq!(lines.len(), 2);
        let first: Vec<_> = lines[0]
            .marks
            .iter()
            .map(|(r, t)| (&lines[0].text[r.clone()], *t))
            .collect();
        assert_eq!(
            first,
            [
                ("let", Token::Keyword),
                ("1", Token::Number),
                ("/* x", Token::Comment)
            ]
        );
        let second: Vec<_> = lines[1]
            .marks
            .iter()
            .map(|(r, t)| (&lines[1].text[r.clone()], *t))
            .collect();
        assert_eq!(second, [("y */", Token::Comment), ("let", Token::Keyword)]);
    }

    /// A long location wraps between folders, not inside a name.
    #[test]
    fn paths_may_wrap_after_each_separator() {
        assert_eq!(
            wrappable_path(r"C:\Users\me\專案"),
            "C:\\\u{200b}Users\\\u{200b}me\\\u{200b}專案"
        );
        assert_eq!(wrappable_path("plain"), "plain");
        assert_eq!(wrappable_path(r"D:\My Files"), "D:\\\u{200b}My\u{a0}Files");
    }

    /// Markdown saved with lone CRs previewed empty (one line with a CR per paragraph), and a
    /// paragraph with form feeds vanished; both now split like text does.
    #[test]
    fn markdown_lines_end_at_every_hard_break() {
        assert_eq!(
            markdown_lines("# Title\r\rtext\r- item\r\nlast"),
            "# Title\n\ntext\n- item\nlast"
        );
        assert_eq!(markdown_lines("a\u{c}b\u{c}c"), "a\nb\nc");
        let long = "line\r".repeat(TEXT_LINES + 10);
        assert_eq!(markdown_lines(&long).lines().count(), TEXT_LINES);
    }

    /// A CSV saved with lone CRs (old Mac Excel), or with CRs, VTs, FFs or NELs inside its fields,
    /// used to preview empty: the line reached DirectWrite with more breaks than GPUI reads.
    #[test]
    fn every_hard_break_ends_a_line() {
        let text = "a,1\rb,2\rc,3\rd,4\re,5\r\nf\u{b}g\u{c}h\u{85}i\u{2028}j\u{2029}k\n";
        let lines: Vec<_> = split_lines(text, &[])
            .into_iter()
            .map(|l| l.text.to_string())
            .collect();
        assert_eq!(
            lines,
            [
                "a,1", "b,2", "c,3", "d,4", "e,5", "f", "g", "h", "i", "j", "k", ""
            ]
        );
        let lang = arke_core::highlight::lang_for("rs").unwrap();
        let text = "let\r/* x */\rlet";
        let lines = split_lines(text, &arke_core::highlight::highlight(text, lang));
        assert_eq!(lines[1].marks, [(0..7, Token::Comment)]);
        assert_eq!(lines[2].marks, [(0..3, Token::Keyword)]);
    }

    #[test]
    fn crlf_lines_keep_marks_inside_the_text() {
        let text = "// a
let
";
        let lang = arke_core::highlight::lang_for("rs").unwrap();
        let lines = split_lines(text, &arke_core::highlight::highlight(text, lang));
        assert_eq!(lines[0].text.as_ref(), "// a");
        assert_eq!(lines[0].marks, [(0..4, Token::Comment)]);
        assert_eq!(lines[1].text.as_ref(), "let");
        assert_eq!(lines[1].marks, [(0..3, Token::Keyword)]);
    }
}

/// Loading: draw nothing for the first moment (most loads finish by then), then a few pulsing gray
/// bars. Quieter than a "Loading…" line. No pulse when system animations are off.
fn loading_skeleton(since: std::time::Instant) -> AnyElement {
    const WIDTHS: [f32; 7] = [0.82, 0.64, 0.9, 0.55, 0.74, 0.6, 0.86];
    if since.elapsed() < LOADING_GRACE {
        return div().size_full().into_any_element();
    }
    let bars = div()
        .id("preview-skeleton")
        .size_full()
        .flex()
        .flex_col()
        .gap(theme::s_12())
        .p(theme::s_8())
        .children(WIDTHS.iter().map(|w| {
            div()
                .flex()
                .items_center()
                .gap(theme::s_8())
                .child(
                    div()
                        .size(crate::theme::scaled_px(14.))
                        .flex_none()
                        .rounded(theme::r_4())
                        .bg(theme::wash_strong()),
                )
                .child(
                    div()
                        .h(crate::theme::scaled_px(10.))
                        .w(gpui::relative(*w))
                        .rounded(theme::r_4())
                        .bg(theme::wash_strong()),
                )
        }));
    pulsing(bars, "preview-skeleton-pulse")
}

/// Loading a picture or a video frame: draw nothing for the first moment, then a blank pulsing
/// frame that fills the media area, so the picture replaces it in place. A faint icon of the
/// kind sits in the middle. No text.
fn media_placeholder(since: std::time::Instant, entry: &Entry) -> AnyElement {
    if since.elapsed() < LOADING_GRACE {
        return div().size_full().into_any_element();
    }
    // A first use of the video or PDF engine downloads its pack: say so, with the bytes so far,
    // instead of pulsing a placeholder that looks stuck.
    let pack = match file_kind(entry) {
        FileKind::Video => Some((
            crate::packs::PackId::Vlc,
            t!("preview.video_engine_downloading").into_owned(),
        )),
        FileKind::Pdf => Some((
            crate::packs::PackId::Pdfium,
            t!("preview.pdf_engine_downloading").into_owned(),
        )),
        _ => None,
    };
    if let Some((id, label)) = pack
        && let Some((done, total)) = crate::packs::snapshot(id)
    {
        return pack_download_placeholder(label, done, total, id);
    }
    let kind = match file_kind(entry) {
        FileKind::Video => FileKind::Video,
        FileKind::Image => FileKind::Image,
        _ => FileKind::Pdf,
    };
    let frame = div()
        .id("media-placeholder")
        .debug_selector(|| "media-placeholder".into())
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .rounded(theme::r_8())
        .border_1()
        .border_color(theme::line())
        .bg(theme::wash())
        .child(
            div()
                .id("media-placeholder-icon")
                .debug_selector(|| "media-placeholder-icon".into())
                .opacity(0.45)
                .child(kind_icon(kind, crate::theme::scaled_px(40.))),
        );
    pulsing(frame, "media-placeholder-pulse")
}

/// First use of an engine: the pack is downloading, so Quick Look shows what it is waiting for,
/// the bytes so far and a way to stop the transfer (the partial file resumes next time).
fn pack_download_placeholder(
    label: String,
    done: u64,
    total: u64,
    id: crate::packs::PackId,
) -> AnyElement {
    let fraction = if total == 0 {
        0.
    } else {
        (done as f32 / total as f32).clamp(0., 1.)
    };
    let text = format!(
        "{label} {} / {}",
        arke_core::format::format_size(done),
        arke_core::format::format_size(total)
    );
    let bar = div()
        .id("pack-download-bar")
        .debug_selector(|| "pack-download-bar".into())
        .w(gpui::relative(0.55))
        .h(crate::theme::scaled_px(6.))
        .rounded(theme::r_4())
        .bg(theme::wash_strong())
        .child(
            div()
                .h_full()
                .w(gpui::relative(fraction))
                .rounded(theme::r_4())
                .bg(theme::accent_default()),
        );
    let cancel = div()
        .id("pack-download-cancel")
        .debug_selector(|| "pack-download-cancel".into())
        .cursor_pointer()
        .text_size(crate::theme::scaled_px(12.))
        .text_color(theme::text_muted())
        .child(t!("preview.pack_cancel").into_owned())
        .on_click(move |_, _, _| crate::packs::cancel(id));
    div()
        .id("pack-download")
        .debug_selector(|| "pack-download".into())
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(theme::s_12())
        .child(
            div()
                .text_size(crate::theme::scaled_px(13.))
                .text_color(theme::text_muted())
                .child(text),
        )
        // The pulse keeps frames coming, so the bytes and the bar move while it downloads.
        .child(pulsing(bar, "pack-download-bar-pulse"))
        .child(cancel)
        .into_any_element()
}

/// `el` pulsing gently while something loads (still with animations off).
pub(super) fn pulsing<E>(el: E, id: impl Into<gpui::ElementId>) -> AnyElement
where
    E: Styled + IntoElement + 'static,
{
    if !crate::motion::enabled() {
        return el.into_any_element();
    }
    gpui::AnimationExt::with_animation(
        el,
        id,
        gpui::Animation::new(SKELETON_PULSE).repeat(),
        |d, t| {
            // Smooth 0 -> 1 -> 0 wave
            let pulse = (1. - (t * std::f32::consts::TAU).cos()) / 2.;
            d.opacity(0.45 + 0.55 * pulse)
        },
    )
    .into_any_element()
}

#[cfg(test)]
mod svg_guard_tests {
    use super::svg_is_self_contained as ok;

    #[test]
    fn external_images_are_refused() {
        assert!(ok(
            b"<svg><rect/><image href=\"data:image/png;base64,AAAA\"/></svg>"
        ));
        assert!(ok(
            b"<svg><image xlink:href='#other'/><a href=\"https://x\"/></svg>"
        ));
        assert!(!ok(b"<svg><image href=\"C:\\Users\\a\\b.png\"/></svg>"));
        assert!(!ok(b"<svg><image xlink:href = 'photo.png'/></svg>"));
        assert!(!ok(b"<svg><feImage href=\"..\\x.png\"/></svg>"));
        assert!(!ok(b"<svg><image id=\">\" href=\"x.png\"/></svg>"));
        assert!(!ok(b"<svg><image href=\"&h;\"/></svg>"));
        // A namespace prefix is the same tag.
        assert!(!ok(
            b"<svg xmlns:s=\"http://www.w3.org/2000/svg\"><s:image href=\"x.png\"/></svg>"
        ));
        assert!(!ok(b"<svg><svg:feImage href=\"x.png\"/></svg>"));
        assert!(ok(b"<svg><imageset/><s:images href=\"x\"/></svg>"));
    }

    #[test]
    fn absurdly_many_tags_are_refused() {
        let many = "<g/>".repeat(super::SVG_MAX_TAGS + 1);
        assert!(!ok(format!("<svg>{many}</svg>").as_bytes()));
        assert!(ok(b"<svg><g/></svg>"));
    }
}
